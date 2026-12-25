//! Typed buffer accesses as the console's buffer unit makes them:
//!
//! - Normalized buffer codes load as the float nearest their quotient
//!   (`lower.rs` `norm_quotient`, `exact_norm`). The
//!   method itself is checked for every code of every width it takes, on
//!   the CPU, by a model of the emitted arithmetic (`u32` integers,
//!   conversions of integers below 2^24 to `f32`).
//! - d16 data through a typed view of an integer format the program picks
//!   from the view heap keeps its 16 bits (`lower.rs` `integer_view`,
//!   `shader.rs` `VIEW_INTEGER`).
//!
//! On Windows, synthetic console programs are translated and run on the
//! host GPU and on WARP, their results compared bit for bit.

/// `(Q, r)`: `Q = floor(a * 2^32 / d)` as the translation computes it in
/// 32 bits, `d = 2^w - 1`, and the remainder of `a * (2^32 mod d)` by `d`.
fn quotient(a: u32, w: u32) -> (u32, u32) {
    let d = (1u64 << w) - 1;
    let (kk, r) = ((1u64 << 32) / d, (1u64 << 32) % d);
    let mut q = a.wrapping_mul(kk as u32);
    let mut rem = a;
    if r != 1 {
        let t = a.wrapping_mul(r as u32);
        q = q.wrapping_add(t / d as u32);
        rem = t % d as u32;
    }
    (q, rem)
}

/// A model of `Lower::norm_quotient` (widths but 11 and 12).
fn model_quotient(a: u32, w: u32) -> u32 {
    let (q, _) = quotient(a, w);
    let top = ((q >> 8) as f32).to_bits();
    let e = top >> 23;
    let shift = if q < 1 << 24 { 0 } else { e.wrapping_sub(127 + 15) };
    let up = (q << 1) >> shift & 1;
    let m = (q >> shift) + up;
    let scale = f32::from_bits((shift + 127 - 32) << 23);
    (m as f32 * scale).to_bits()
}

/// A model of `Lower::exact_norm`.
fn model_exact(a: u32, w: u32) -> u32 {
    let d = (1u64 << w) - 1;
    let kk = (1u64 << 32) / d;
    let (mut q, mut rem) = quotient(a, w);
    let mut bias = 127 + 23 - 32u32;
    if kk < 1 << 24 && q < 1 << 24 {
        let t = rem << 8;
        q = (q << 8) | (t / d as u32);
        rem = t % d as u32;
        bias = 127 + 23 - 40;
    }
    let shift = 1 + (25..32).filter(|&bit| q >= 1 << bit).count() as u32;
    let mant = q >> shift;
    let half = q >> (shift - 1) & 1;
    let rest = (q & ((1 << (shift - 1)) - 1)) | rem;
    let up = half & if rest != 0 { 1 } else { mant & 1 };
    let mant = mant + up;
    let carry = mant >> 24;
    let mant = mant >> carry;
    let bits = (bias + shift + carry) << 23 | (mant & 0x7F_FFFF);
    if a == 0 { 0 } else { bits }
}

/// The bits of the float nearest to `a / d`, ties to even, by exact
/// integer comparison of the candidates around the host's quotient.
fn nearest(a: u32, d: u32) -> u32 {
    if a == 0 {
        return 0;
    }
    let f = (f64::from(a) / f64::from(d)) as f32;
    // |m * 2^e * d - a| as an exact rational over 2^-e: compare
    // |m * d - a * 2^-e| at a common scale (the floats here lie in (0, 1)).
    let error = |bits: u32| -> u128 {
        let (exp, frac) = (bits >> 23 & 0xFF, bits & 0x7F_FFFF);
        let m = u128::from(frac | 0x80_0000);
        let k = 150 - exp; // value = m / 2^k
        let lhs = m * u128::from(d);
        let rhs = u128::from(a) << k;
        lhs.abs_diff(rhs)
    };
    let b = f.to_bits();
    let mut best = b;
    for c in [b - 1, b + 1] {
        let (ec, eb) = (error(c), error(best));
        if ec < eb || (ec == eb && c & 1 == 0) {
            best = c;
        }
    }
    best
}

/// The bits of the float nearest `a / d`, ties to even, by integer
/// division alone (an oracle independent of [`nearest`]).
fn nearest_by_division(a: u32, d: u32) -> u32 {
    if a == 0 {
        return 0;
    }
    let mut shift = d.ilog2() - a.ilog2();
    if a << shift < d {
        shift += 1;
    }
    let scaled = u64::from(a) << (23 + shift);
    let den = u64::from(d);
    let significand = scaled / den;
    let twice_remainder = (scaled % den) * 2;
    let up = twice_remainder > den || (twice_remainder == den && significand & 1 != 0);
    ((127 - shift) << 23) + (significand as u32 + u32::from(up) - (1 << 23))
}

/// `norm_quotient` with `CAIPI_EXACT_FOLDS`: `x * 2^-w + x
/// * lo` gives the nearest float for every code of every width from 1 to
/// 16, both ends included, separated and with either product contracted
/// into the add (the host may fuse one), against two oracles.
#[test]
fn normalized_scales_are_nearest_for_every_code() {
    for w in 1..=16u32 {
        let n = 1u32 << w;
        let (hi, lo) = super::lower::norm_scales(w);
        for a in 0..n {
            let x = a as f32;
            let want = nearest_by_division(a, n - 1);
            if a < n - 1 && w >= 2 {
                assert_eq!(want, nearest(a, n - 1), "the oracles: {w}-bit code {a}");
            }
            let separated = x * hi + x * lo;
            assert_eq!(separated.to_bits(), want, "{w}-bit code {a}");
            assert_eq!(x.mul_add(lo, x * hi).to_bits(), want, "{w}-bit code {a}, fused low");
            assert_eq!(x.mul_add(hi, x * lo).to_bits(), want, "{w}-bit code {a}, fused high");
        }
    }
}

/// Every code of every width from 2 to 16 gives the nearest float by the
/// method `norm_quotient` takes for its width, and by `exact_norm` for any.
#[test]
fn normalized_quotients_are_nearest_for_every_code() {
    for w in 2..=16u32 {
        let d = (1u32 << w) - 1;
        for a in 0..d {
            let want = nearest(a, d);
            let exact = model_exact(a, w);
            assert_eq!(exact, want, "exact_norm: {w}-bit code {a}: {exact:#010x}, want {want:#010x}");
            if !matches!(w, 11 | 12) {
                let got = model_quotient(a, w);
                assert_eq!(got, want, "norm_quotient: {w}-bit code {a}: {got:#010x}, want {want:#010x}");
            }
        }
    }
}

/// Synthetic 1-thread GFX10 compute shader that stores the console 6+2 byte in
/// root constant `s0` to two 2D UAV descriptors from table `user_data = 5`,
/// `slot = 1`: dword 80 (Atlas A, `+0x140`) and dword 88 (Atlas B, `+0x160`),
/// at pixel `(s1, s2)`.
fn shadow_atlas_store_program() -> crate::native::NativeProgram {
    use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }
    const fn s_load_dwordx8(dst: u8, base: u8, byte_off: u32) -> [u32; 2] {
        [
            0x3D << 26 | 0x03 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | (byte_off & 0x1F_FFFF),
        ]
    }
    const fn v_mov_b32(vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | 0x001 << 9 | (src0 as u32 & 0x1FF)
    }
    const fn image_store_2d(vdata: u8, vaddr: u8, srsrc: u8) -> [u32; 2] {
        [
            0x3C << 26 | 0x08 << 18 | 1 << 12 | 0xF << 8 | 1 << 3,
            ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    let mut words = vec![
        s_mov_b32(6, 5),    // table base s5 -> even pair s[6:7]
        s_mov_b32(7, 0x80), // high word = 0
    ];
    words.extend_from_slice(&s_load_dwordx8(8, 6, 80 * 4)); // Atlas A (+0x140)
    words.extend_from_slice(&s_load_dwordx8(16, 6, 88 * 4)); // Atlas B (+0x160)
    for dst in 0..4u8 {
        words.push(v_mov_b32(dst, 0)); // v[0:3] = s0 (console 6+2 byte)
    }
    words.push(v_mov_b32(4, 1)); // v4 = s1 (coord x)
    words.push(v_mov_b32(5, 2)); // v5 = s2 (coord y)
    words.extend_from_slice(&image_store_2d(0, 4, 8)); // Atlas A
    words.extend_from_slice(&image_store_2d(0, 4, 16)); // Atlas B
    words.push(S_ENDPGM);

    let uav = |table_offset_dwords, lower_bound| UsedResource {
        kind: ResourceType::Uav,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound,
        stride: 4,
        dwords: 8,
        user_data: 5,
        slot: 1,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 5, slot: 1 },
        ],
        used: vec![uav(80, 43), uav(88, 44)],
        io: StageIo::Cs(ComputeIo { rsrc2: 6 << 1, threads: [1, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn lower_shadow_atlas_store(target: Option<(u8, u32)>) -> super::lower::Lowered {
    use super::by_hash::{Lowering, enter_lowering};
    use crate::{io, ir, resource, structure};

    let native = shadow_atlas_store_program();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let _lowering = enter_lowering(Lowering { linear_shadow_atlas_b: target, ..Lowering::default() });
    super::lower::lower(&super::lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower")
}

/// Only the targeted Atlas B table UAV (`user_data = 5`, dword `88`) is repacked to linear
/// visibility (`CAIPI_LINEAR_SHADOW_ATLAS`); Atlas A (dword `80`) and
/// other table places or user-data indices stay as they were, and the emitted IR evaluates
/// bit-exact over all 256 console 6+2 bytes.
#[test]
fn linear_shadow_atlas_b_repacks_only_matching_uav_slot() {
    let baseline = lower_shadow_atlas_store(None);
    assert!(baseline.shadow_atlas_b_repacks.is_empty());
    assert_eq!(baseline.texture_store_eval.len(), 2);
    for (vals, _) in &baseline.texture_store_eval {
        for b in 0..=255u32 {
            assert_eq!(vals[b as usize], b);
        }
    }

    let repacked = lower_shadow_atlas_store(Some((5, 88)));
    assert_eq!(repacked.shadow_atlas_b_repacks, vec![(5, 88)]);
    assert_ne!(repacked.dxil, baseline.dxil);
    assert_eq!(repacked.texture_store_eval.len(), 2);
    let (atlas_a, _) = &repacked.texture_store_eval[0];
    let (atlas_b, shared_b) = &repacked.texture_store_eval[1];
    assert!(*shared_b, "the four Atlas B channels share one repacked value");
    for b in 0..=255u32 {
        assert_eq!(atlas_a[b as usize], b, "Atlas A byte {b} modified");
        let s = b & 63;
        let want = (((s * s + 31) / 63) << 2) | ((b >> 6) & 3);
        assert_eq!(atlas_b[b as usize], want, "Atlas B byte {b:#04x}");
        // the nearest 6-bit code of v = (s / 63)^2
        let v = (s as f64 / 63.0).powi(2);
        assert_eq!(want >> 2, (63.0 * v).round() as u32, "Atlas B byte {b:#04x}");
    }
    // The lighting reads Atlas B as `byte / 255`: the class stays in the low bits, the
    // visibility rises with the console code.
    for cls in 0..4u32 {
        let mut prev = 0u32;
        for s in 0..=63u32 {
            let out = atlas_b[((cls << 6) | s) as usize];
            assert_eq!(out & 3, cls);
            assert!(out >= prev);
            prev = out;
        }
        assert!(atlas_b[(cls << 6) as usize] <= 3);
        assert!(atlas_b[((cls << 6) | 63) as usize] >= 252);
    }
    // Mid-penumbra v = 0.25 -> console sqrt code s = round(63 * 0.5) = 32: the linear
    // byte reads ~0.251 (against 0.502 with sqrt(v) kept in bits [7:2]).
    assert!((atlas_b[32] as f32 / 255.0 - 0.25).abs() < 0.01);
    #[cfg(windows)]
    if let Ok(mut v) = super::validator::Validator::load(super::validator::Validator::default_path().as_deref()) {
        let mut copy = repacked.dxil.clone();
        v.validate(&mut copy).expect("repacked DXIL validation failed");
    }

    for non_match in [Some((5, 84)), Some((4, 88))] {
        let other = lower_shadow_atlas_store(non_match);
        assert!(other.shadow_atlas_b_repacks.is_empty(), "unexpected repack for {non_match:?}");
        assert_eq!(other.dxil, baseline.dxil, "DXIL changed for non-matching {non_match:?}");
    }
}

#[cfg(windows)]
pub(super) mod gpu {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    use super::super::host::Host;
    use super::super::{HostShader, lower, validator};
    use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    /// SOP1 `s_mov_b32 sdst, src0`.
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0` (soffset = null).
    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
    }

    /// VOP1 `op vdst, src0` (`src0`: 0..105 = SGPR, 256..511 = VGPR).
    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    /// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0 offset:byte_off`.
    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    /// MTBUF `op vdata, off, s[srsrc:srsrc+3], 0 format:format` (at byte 0).
    const fn mtbuf(op: u8, vdata: u8, srsrc: u8, format: u8) -> [u32; 2] {
        [
            0x3A << 26 | (format as u32 & 0x7F) << 19 | (op as u32 & 7) << 16,
            0x80 << 24 | (op as u32 >> 3 & 1) << 21 | (srsrc as u32 >> 2 & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    const fn sgpr(n: u8) -> u16 {
        n as u16
    }

    const fn vgpr(n: u8) -> u16 {
        256 + n as u16
    }

    /// MUBUF `op vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen] offset:byte_off`
    /// (soffset the inline constant 0).
    const fn mubuf(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | (op as u32 >> 7 & 1) << 25 | (op as u32 & 0x7F) << 18 | (idxen as u32) << 13 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], s<soffset>`.
    const fn s_load_dwordx4_at(dst: u8, base: u8, soffset: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), (soffset as u32) << 25]
    }

    /// VOP2 `op vdst, src0, vsrc1` (`src0`: 0..105 = SGPR, 256..511 = VGPR).
    const fn vop2(op: u8, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
        (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    /// VOP3 `op vdst, src0, src1, src2` (sources as [`vop1`]'s `src0`).
    const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
        [
            0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
            (src2 as u32 & 0x1FF) << 18 | (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
        ]
    }

    /// A one-thread console compute program: 4 dwords of root constants in
    /// `s0..s3` (copied to `v1..v4`), the descriptor of a raw buffer from a
    /// table (user data `s4`) in `s[8:11]`; runs `body`, then stores `v0` to
    /// byte 0 of the buffer. Translated, and validated where `dxil.dll` is.
    fn build_valu_cs(body: &[u32]) -> HostShader {
        build_cs(body, false)
    }

    /// [`build_valu_cs`], with `heap` the view heap's address in `s6` (a
    /// `ResourceHeap` parameter; the body sets `s7`), for descriptors the
    /// body picks from it.
    fn build_cs(body: &[u32], heap: bool) -> HostShader {
        build_cs_full(body, heap, [1, 1, 1], false, false, None, |_| {})
    }

    /// [`build_cs`] for `threads`, a wave64 program with `wave64`; `emitted`: through
    /// [`super::super::emit`] (its retries included, such as taking per-lane branches
    /// wave-wide), else lowered once.
    fn build_cs_with(body: &[u32], heap: bool, threads: [u32; 3], wave64: bool, emitted: bool) -> HostShader {
        build_cs_full(body, heap, threads, wave64, emitted, None, |_| {})
    }

    fn build_cs_with_table_entry(
        body: &[u32],
        heap: bool,
        extra_view: Option<(u32, ResourceType)>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        build_cs_full(body, heap, [1, 1, 1], false, false, extra_view, check)
    }

    fn build_cs_full(
        body: &[u32],
        heap: bool,
        threads: [u32; 3],
        wave64: bool,
        emitted: bool,
        extra: Option<(u32, ResourceType)>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, sgpr(i)));
        }
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
                threads,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        if let Some((table_offset_dwords, kind)) = extra {
            native.used.push(UsedResource { table_offset_dwords, kind, ..native.used[0] });
        }
        if heap {
            native.layout.push(RootParam {
                root: RootType::ResourceHeap,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 6,
                slot: 2,
            });
            native.io = StageIo::Cs(ComputeIo {
                rsrc2: 8 << 1, // 8 user SGPRs: s0..s7
                threads,
            });
        }
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        if emitted {
            let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
            let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            return shader;
        }
        let l = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        check(&l);
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: l.dxil,
            user_data: l.user_data,
            static_samplers: Vec::new(),
            samplers: l.samplers,
            root_cbvs: l.root_cbvs,
            root_srvs: l.root_srvs,
            root_uavs: l.root_uavs,
            root_indexed_views: res.root_indexed_views.clone(),
            half_views: l.half_views,
            half_accesses: l.half_accesses,
            lds_meetings: l.lds_meetings,
            constant_reads: l.constant_reads,
            slot_views: l.slot_views,
            direct_constants: l.direct_constants,
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    /// Stores `v1` to the buffer, then reads it back into `v0` with the
    /// tbuffer load `op` in buffer format `format`.
    fn tbuffer_load_of_v1(op: u8, format: u8) -> HostShader {
        let mut body = buffer_store_dword(1, 8, 0).to_vec();
        body.extend(mtbuf(op, 0, 8, format));
        build_valu_cs(&body)
    }

    #[test]
    fn scalar_table_srv_reads_at_computed_offsets_take_a_bounded_view_by_hash() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let mut descriptor = s_load_dwordx4(12, 4);
        descriptor[1] |= 32; // table slot 1, entry 1
        // s_buffer_load_dwordx2 s[16:17], s[12:15], immediate 8 or register s0.
        for listed in [false, true] {
            let _lowering = enter_lowering(Lowering {
                bounded_scalar_reads: listed,
                ..Lowering::default()
            });
            for (offset, computed) in [((125 << 25) | 8, false), (0, true)] {
                let mut body = descriptor.to_vec();
                body.extend([0xf424_0406, offset]);
                body.push(vop1(0x001, 0, sgpr(17)));
                build_cs_with_table_entry(&body, false, Some((8, ResourceType::Srv)), |lowered| {
                    // Only a read the code places may pass the view's end, and only a
                    // program `by_hash` names is bound by it: every other keeps the heap form.
                    assert_eq!(
                        lowered.slot_views.contains(&(1, 1)),
                        listed && computed,
                        "listed {listed}, computed {computed}"
                    );
                });
                build_cs_with_table_entry(&body, false, Some((8, ResourceType::Cbv)), |lowered| {
                    assert!(!lowered.slot_views.contains(&(1, 1)));
                });
            }
        }
    }

    #[test]
    fn scalar_uint_table_uav_emits_integer_load_and_full_mask_store() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let _lowering = enter_lowering(Lowering {
            uint_buffer: Some((4, 480)),
            ..Lowering::default()
        });
        for (dword, format, ty) in [(480, 0x105, "i32"), (484, 0x409, "f32")] {
            let mut body = vec![vop1(0x001, 5, 128)]; // element 0
            let mut descriptor = s_load_dwordx4(12, 4);
            descriptor[1] |= dword * 4;
            body.extend(descriptor);
            body.extend(mubuf(0x07, 1, 5, 12, true, 0));
            body.extend(mubuf(0x00, 0, 5, 12, true, 0));
            // Put the next descriptor inside the same declared UAV range; it is not the UINT view.
            build_cs_with_table_entry(&body, false, Some((480, ResourceType::Uav)), |lowered| {
                assert_eq!(
                    lowered.typed_buffer_accesses,
                    [
                        (format!("dx.op.bufferStore.{ty}"), [0x100a, format], Some(15)),
                        (format!("dx.op.bufferLoad.{ty}"), [0x100a, format], None),
                    ],
                    "table dword {dword}"
                );
            });
        }
    }

    /// One GPU test at a time (several at once on WARP have hung or
    /// crashed the test process).
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn device(warp: bool) -> Result<Host, String> {
        let err = |e: windows::core::Error| e.message().to_string();
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                if let Some(made) = &device
                    && let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(made.GetAdapterLuid())
                    && let Ok(desc) = adapter.GetDesc1()
                    && (desc.Flags & 2 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c))
                {
                    return Err("the default device is the software adapter".to_owned());
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
            device
                .CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32)
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!("SM {:#x} only", sm.HighestShaderModel.0));
            }
            Ok(Host { device })
        }
    }

    fn buffer(device: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and out pointer.
        unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }
            .expect("CreateCommittedResource");
        r.expect("a buffer")
    }

    fn transition(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResource: unsafe { std::mem::transmute_copy(r) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from,
                    StateAfter: to,
                }),
            },
        }
    }

    /// What the view heap holds besides the raw view of the buffer at slot
    /// 0: at `slot`, a view of `format` (`view` says which), and the host's
    /// table of strides by slot ([`super::super::SLOT_STRIDES`]) its
    /// `stride` there.
    #[derive(Clone, Copy)]
    struct Typed {
        slot: u32,
        format: DXGI_FORMAT,
        stride: u32,
        view: TestView,
    }

    /// The view at [`Typed::slot`].
    #[derive(Clone, Copy)]
    enum TestView {
        /// An unordered view of 4 elements of the buffer from byte 64 (for
        /// stores; the translation reads a view the program picks from the
        /// heap and does not write as a shader resource).
        Store,
        /// A shader resource view of 4 elements of other memory whose first
        /// two dwords are these.
        Read([u32; 2]),
        /// A shader resource view of a one-row texture `width` wide at level
        /// 0, with `levels` levels, whose texel x holds x at every level (so a
        /// sample tells which texel it read).
        Texture { width: u32, levels: u16 },
    }

    /// Runs `shader` once per case (the case in its root constants) on
    /// `host`; the dword it stores, per case. The table's list (t252), the
    /// shifts (t253) and every other root view the translation declares
    /// read zeros (the table's descriptor is the raw view at heap slot 0),
    /// but the table of strides, which holds `typed`'s.
    fn run(host: &Host, shader: &HostShader, cases: &[[u32; 4]], typed: Option<Typed>) -> Result<Vec<u32>, String> {
        run_bound(host, shader, cases, typed, &Bound::default())
    }

    /// What [`run_bound`] binds besides [`run`]'s zeros: the table's list (t252) as
    /// these dwords, a raw view in the view heap (slot, bytes, the view's size in bytes),
    /// and root SRVs at these slots on these bytes.
    #[derive(Default)]
    struct Bound {
        list: Vec<u32>,
        raw: Option<(usize, Vec<u8>, u32)>,
        root_srvs: Vec<(u8, Vec<u8>)>,
        /// Words of the table of strides by slot (slot, word), written after [`Typed`]'s.
        strides: Vec<(u32, u32)>,
    }

    /// An upload buffer holding `bytes` (at least 256).
    fn uploaded(device: &ID3D12Device, bytes: &[u8]) -> Result<ID3D12Resource, String> {
        let b = buffer(device, (bytes.len() as u64).max(256), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut p = std::ptr::null_mut();
        // SAFETY: a mapped upload buffer at least `bytes.len()` long.
        unsafe {
            b.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            b.Unmap(0, None);
        }
        Ok(b)
    }

    /// [`run`] with `bound`'s list, heap view and root SRVs.
    fn run_bound(host: &Host, shader: &HostShader, cases: &[[u32; 4]], typed: Option<Typed>, bound: &Bound) -> Result<Vec<u32>, String> {
        run_and_read(host, shader, cases, typed, bound, 1)
    }

    pub(in crate::emit) fn wave_hosts(width: u32) -> Vec<(String, Host)> {
        let mut hosts = Vec::new();
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(Default::default()).unwrap();
            for index in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(index) else { break };
                let desc = adapter.GetDesc1().unwrap();
                if desc.Flags & 2 != 0 { continue; }
                let mut device: Option<ID3D12Device> = None;
                if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() { continue; }
                let device = device.unwrap();
                let mut caps = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
                if device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut caps).cast(), size_of_val(&caps) as u32).is_err()
                    || !caps.WaveOps.as_bool() || !(caps.WaveLaneCountMin..=caps.WaveLaneCountMax).contains(&width) { continue; }
                let end = desc.Description.iter().position(|&unit| unit == 0).unwrap_or(desc.Description.len());
                hosts.push((String::from_utf16_lossy(&desc.Description[..end]), Host { device }));
            }
        }
        hosts
    }

    pub(in crate::emit) fn run_words(host: &Host, shader: &HostShader, case: [u32; 4], words: usize) -> Result<Vec<u32>, String> {
        run_and_read(host, shader, &[case], None, &Bound::default(), words)
    }

    /// [`run_bound`], reading `words` dwords of what the program stores per case.
    fn run_and_read(host: &Host, shader: &HostShader, cases: &[[u32; 4]], typed: Option<Typed>, bound: &Bound, words: usize) -> Result<Vec<u32>, String> {
        assert!((1..=1024).contains(&words));
        let bytes = 4 * words as u64;
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let n = cases.len() as u64;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the
        // list's resources outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .map_err(|e| e.to_string())?;
            let target = buffer(device, bytes.max(256), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, bytes * n.max(1), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: words.max(64) as u32,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateUnorderedAccessView(&target, None, Some(&uav), cpu);
            for k in 1..16 {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            let mut kept = Vec::new();
            if let Some((slot, bytes, size)) = &bound.raw {
                let b = uploaded(device, bytes)?;
                let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: size / 4, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(&b, Some(&view), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + slot * step });
                kept.push(b);
            }
            let strides = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            strides.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            let mut _source = Vec::new();
            if let Some(t) = typed {
                p.cast::<u32>().add(t.slot as usize).write(t.stride);
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + t.slot as usize * step };
                match t.view {
                    TestView::Texture { width, levels } => {
                        let desc = D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(width),
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: levels,
                            Format: t.format,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            ..Default::default()
                        };
                        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                        let mut tex: Option<ID3D12Resource> = None;
                        device
                            .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut tex)
                            .map_err(|e| e.to_string())?;
                        let tex = tex.ok_or("a texture")?;
                        for mip in 0..levels {
                            let width = (width >> mip).max(1);
                            let pitch = (4 * width).next_multiple_of(256);
                            let up = buffer(device, u64::from(pitch), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                            let mut q = std::ptr::null_mut();
                            up.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                            for x in 0..width {
                                q.cast::<f32>().add(x as usize).write(x as f32);
                            }
                            up.Unmap(0, None);
                            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: t.format,
                                    Width: width,
                                    Height: 1,
                                    Depth: 1,
                                    RowPitch: pitch,
                                },
                            };
                            let src = D3D12_TEXTURE_COPY_LOCATION {
                                // SAFETY: borrowed pointers the copy never releases.
                                pResource: std::mem::transmute_copy(&up),
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                            };
                            let dst = D3D12_TEXTURE_COPY_LOCATION {
                                // SAFETY: as above.
                                pResource: std::mem::transmute_copy(&tex),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: mip.into() },
                            };
                            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                            _source.push(up);
                        }
                        list.ResourceBarrier(&[transition(
                            &tex,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        )]);
                        device.CreateShaderResourceView(&tex, None, at);
                        _source.push(tex);
                    }
                    TestView::Store => {
                        let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV { FirstElement: 8, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateUnorderedAccessView(&target, None, Some(&view), at);
                    }
                    TestView::Read(words) => {
                        let b = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut q = std::ptr::null_mut();
                        b.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                        std::ptr::write_bytes(q.cast::<u8>(), 0, 256);
                        std::ptr::copy_nonoverlapping(words.as_ptr(), q.cast::<u32>(), 2);
                        b.Unmap(0, None);
                        let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateShaderResourceView(&b, Some(&view), at);
                        _source.push(b);
                    }
                }
            }
            for &(slot, word) in &bound.strides {
                p.cast::<u32>().add(slot as usize).write(word);
            }
            strides.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            // Root views after the user data, by slot then kind, as
            // `Host::root_signature_for` declares them.
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_STRIDES => {
                        list.SetComputeRootShaderResourceView(param, strides.GetGPUVirtualAddress())
                    }
                    1 if slot == super::super::SLOT_TABLES && !bound.list.is_empty() => {
                        let words: Vec<u8> = bound.list.iter().flat_map(|w| w.to_le_bytes()).collect();
                        let b = uploaded(device, &words)?;
                        list.SetComputeRootShaderResourceView(param, b.GetGPUVirtualAddress());
                        kept.push(b);
                    }
                    1 if let Some((_, bytes)) = bound.root_srvs.iter().find(|r| r.0 == slot) => {
                        let b = uploaded(device, bytes)?;
                        list.SetComputeRootShaderResourceView(param, b.GetGPUVirtualAddress());
                        kept.push(b);
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            for (i, case) in cases.iter().enumerate() {
                let mut ud = vec![0u32; dwords];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) => case[u.dword as usize],
                        (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                        (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                        other => return Err(format!("unexpected user data {other:?}")),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, bytes * i as u64, &target, 0, bytes);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatches did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), words * cases.len()).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// [`run`] on the hardware adapter and WARP (those there are), checking
    /// each result with `check(backend, case, result)`.
    fn run_cases(shader: &HostShader, cases: &[[u32; 4]], check: impl FnMut(&str, [u32; 4], u32)) {
        run_cases_with(shader, cases, None, check);
    }

    /// [`run_cases`] with a typed view in the heap ([`Typed`]).
    fn run_cases_with(
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        mut check: impl FnMut(&str, [u32; 4], u32),
    ) {
        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            let got = run(&host, shader, cases, typed).unwrap_or_else(|e| panic!("{label}: {e}"));
            for (case, got) in cases.iter().zip(got) {
                check(label, *case, got);
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
    }

    /// Codes of the normalized formats sampled below: every code of up to
    /// 10 bits; for 16 bits a stride, the RX 6700 XT's division misses
    /// (257, 261, ...) and the ends.
    fn normalized_codes(bits: u32) -> Vec<u32> {
        if bits <= 10 {
            return (0..1 << bits).collect();
        }
        let edges = [1, 2, 3, 255, 256, 257, 261, 265, 269, 511, 512, 1000, 0x7FFF, 0x8000, 0x8001, 0xFFFE, 0xFFFF];
        (0..=0xFFFF).step_by(257).chain(edges).collect()
    }

    /// A normalized format's ends load as exactly 1.0 and -1.0, the signed
    /// formats' two lowest codes both -1.0.
    #[test]
    fn normalized_buffer_formats_load_their_ends_exactly() {
        // tbuffer_load_format_x; (format, dword stored, value loaded).
        let cases: &[(u8, u32, f32)] = &[
            (1, 0xFF, 1.0),   // 8_UNORM
            (7, 0xFFFF, 1.0), // 16_UNORM
            (2, 0x7F, 1.0),   // 8_SNORM: the top, the one above the lowest, the lowest
            (2, 0x81, -1.0),
            (2, 0x80, -1.0),
            (8, 0x7FFF, 1.0), // 16_SNORM
            (8, 0x8001, -1.0),
            (8, 0x8000, -1.0),
        ];
        for &(format, stored, want) in cases {
            let shader = tbuffer_load_of_v1(0, format);
            run_cases(&shader, &[[stored, 0, 0, 0]], |backend, _, got| {
                assert_eq!(got, want.to_bits(), "{backend}: format {format} of {stored:#x} = {got:#010x}, want {want}");
            });
        }
    }

    /// Every normalized code loads as the float nearest its exact quotient,
    /// as the console's buffer unit converts it, not as the host divides:
    /// unsigned and signed, 8, 10 (the x channel of 2_10_10_10) and 16
    /// bits, the signed formats' two lowest codes -1.0.
    #[test]
    fn normalized_buffer_formats_load_correctly_rounded_quotients() {
        // (format, bits, signed): 8_UNORM, 16_UNORM, 8_SNORM, 16_SNORM,
        // 2_10_10_10_UNORM and _SNORM.
        for (format, bits, signed) in [(1u8, 8u32, false), (7, 16, false), (2, 8, true), (8, 16, true), (50, 10, false), (51, 10, true)] {
            let shader = tbuffer_load_of_v1(0, format);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                // The magnitude's nearest quotient, its sign; the ends 1.0
                // and -1.0 (and the lowest code -1.0 too).
                let (m, d, negative) = if signed {
                    let top = (1i32 << (bits - 1)) - 1;
                    let s = (((a << (32 - bits)) as i32) >> (32 - bits)).max(-top);
                    (s.unsigned_abs(), top as u32, s < 0)
                } else {
                    (a, (1u32 << bits) - 1, false)
                };
                let q = if m == d { 1.0f32.to_bits() } else { super::nearest(m, d) };
                let want = if negative { q | 0x8000_0000 } else { q };
                let sign = if signed { "signed" } else { "unsigned" };
                assert_eq!(got, want, "{backend}: {bits}-bit {sign} normalized {a:#x} loads as {got:#010x}, want {want:#010x}");
            });
        }
    }

    /// A title truncates `x * (2^n - 1)` back to the code it stored (a
    /// material index read from a vertex colour's alpha, as
    /// `v_mul_legacy_f32` by 255.0 then `v_cvt_u32_f32`): every code comes
    /// back as itself, which a quotient one ulp low breaks.
    #[test]
    fn normalized_codes_truncate_back_to_themselves() {
        for (format, bits) in [(1u8, 8u32), (7, 16)] {
            let scale = (((1u32 << bits) - 1) as f32).to_bits();
            let mut body = buffer_store_dword(1, 8, 0).to_vec();
            body.extend(mtbuf(0, 0, 8, format));
            // v_mul_legacy_f32 v0, literal, v0; v_cvt_u32_f32 v0, v0.
            body.extend([0x07 << 25 | 0xFF, scale]);
            body.push(vop1(0x07, 0, vgpr(0)));
            let shader = build_valu_cs(&body);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                assert_eq!(got, a, "{backend}: {bits}-bit code {a} comes back as {got}");
            });
        }
    }

    /// `CAIPI_IEEE_MUL`: `v_mul_legacy_f32` lowers to the
    /// plain product, the same code as `v_mul_f32` of the same sources, and
    /// keeps its zero guard unless asked.
    #[test]
    fn ieee_mul_makes_the_legacy_multiply_the_plain_product() {
        struct Reset(Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                lower::set_test_ieee_mul(self.0);
            }
        }
        // VOP2 v_mul_legacy_f32 / v_mul_f32 v0, v1, v2.
        let legacy = [0x07u32 << 25 | 2 << 9 | vgpr(1) as u32];
        let plain = [0x08u32 << 25 | 2 << 9 | vgpr(1) as u32];
        let _reset = Reset(lower::set_test_ieee_mul(Some(false)));
        let guarded = build_valu_cs(&legacy).dxil;
        let plain_dxil = build_valu_cs(&plain).dxil;
        assert_ne!(guarded, plain_dxil, "the legacy multiply keeps its zero guard by default");
        lower::set_test_ieee_mul(Some(true));
        let ieee = build_valu_cs(&legacy).dxil;
        assert_eq!(ieee, plain_dxil, "CAIPI_IEEE_MUL makes v_mul_legacy_f32 the plain product");
    }

    /// f32 bit patterns for the f16 narrowing tests: a sweep over all of them, and per sign
    /// and exponent the mantissas at each bit edge (ties, the denormal and overflow edges).
    fn f16_cases() -> Vec<u32> {
        let mut xs: Vec<u32> = (0..=u32::MAX).step_by(65_521).collect();
        for sign in [0, 0x8000_0000] {
            for e in 0..=255u32 {
                for j in 0..23 {
                    for m in [1u32 << j, (1 << j) - 1, (1 << j) | 1, 3 << j, 0x7F_FFFF >> j, 0x7F_FFFF ^ (1 << j)] {
                        xs.push(sign | e << 23 | (m & 0x7F_FFFF));
                    }
                }
            }
        }
        xs
    }

    /// Whether the default (hardware) adapter is NVIDIA's.
    fn hardware_is_nvidia() -> bool {
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) else {
                return false;
            };
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                return false;
            }
            device
                .and_then(|d| factory.EnumAdapterByLuid::<IDXGIAdapter1>(d.GetAdapterLuid()).ok())
                .and_then(|a| a.GetDesc1().ok())
                .is_some_and(|d| d.VendorId == 0x10de)
        }
    }

    /// `CAIPI_F16_SHORT`: the short f16 narrowing (the default) gives the
    /// bits of the long form (`CAIPI_F16_SHORT=0`) on the hardware and WARP, for every class of
    /// f32 and both roundings: toward zero (`v_cvt_pkrtz_f16_f32`, two inputs a case) and to
    /// nearest even (`v_cvt_f16_f32` under MODE's default), both on the bits (no native f16, no
    /// native conversion toward zero).
    #[test]
    fn f16_short_form_matches_the_long_form() {
        let xs = f16_cases();
        let pairs: Vec<[u32; 4]> = xs.chunks(2).map(|p| [p[0], *p.get(1).unwrap_or(&0), 0, 0]).collect();
        let singles: Vec<[u32; 4]> = xs.iter().map(|&x| [x, 0, 0, 0]).collect();
        let host = (lower::TEST_HOST_NATIVE_F16.replace(Some(false)), lower::set_test_f16_rtz_native(Some(false)));
        // v_cvt_pkrtz_f16_f32 v0, v1, v2; v_cvt_f16_f32 v0, v1
        for (what, body, cases) in [
            ("toward zero", vop2(0x2F, 0, vgpr(1), 2), &pairs),
            ("to nearest even", vop1(0x0A, 0, vgpr(1)), &singles),
        ] {
            let was = lower::TEST_F16_SHORT.replace(Some(false));
            let long = build_valu_cs(&[body]);
            lower::TEST_F16_SHORT.set(Some(true));
            let short = build_valu_cs(&[body]);
            lower::TEST_F16_SHORT.set(was);
            assert_ne!(long.dxil, short.dxil, "{what}: the switch changes nothing");
            let mut want = std::collections::HashMap::new();
            run_cases(&long, cases, |backend, case, got| {
                want.insert((backend.to_owned(), case), got);
            });
            let (mut bad, mut mismatches, mut checked) = (Vec::new(), 0usize, 0usize);
            run_cases(&short, cases, |backend, case, got| {
                let w = want[&(backend.to_owned(), case)];
                checked += 1;
                if got != w {
                    mismatches += 1;
                }
                if got != w && bad.len() < 40 {
                    bad.push(format!("{backend}: {:#010x} {:#010x}: short {got:#010x}, long {w:#010x}", case[0], case[1]));
                }
            });
            assert_eq!(mismatches, 0, "{what}: {mismatches} mismatches:\n{}", bad.join("\n"));
            eprintln!("{what}: {} cases, {checked} results compared", cases.len());
        }
        lower::TEST_HOST_NATIVE_F16.set(host.0);
        lower::set_test_f16_rtz_native(host.1);
    }

    /// `CAIPI_F16_RTZ_NATIVE`: the host's `legacyF32ToF16` with the NaN put
    /// back gives the bits the narrowing on the bits gives toward zero (`v_cvt_pkrtz_f16_f32`),
    /// for every class of f32: on WARP, and on the hardware adapter where it is NVIDIA's (the
    /// hosts the switch is on for; another vendor's conversion may round to nearest).
    #[test]
    fn f16_rtz_native_matches_the_bit_path() {
        let body = [vop2(0x2F, 0, vgpr(1), 2)];
        let cases: Vec<[u32; 4]> = f16_cases().chunks(2).map(|p| [p[0], *p.get(1).unwrap_or(&0), 0, 0]).collect();
        let was = lower::set_test_f16_rtz_native(Some(false));
        let bits = build_valu_cs(&body);
        lower::set_test_f16_rtz_native(Some(true));
        let native = build_valu_cs(&body);
        lower::set_test_f16_rtz_native(was);
        assert_ne!(bits.dxil, native.dxil, "the switch changes nothing");
        let nvidia = hardware_is_nvidia();
        let compared = |backend: &str| backend == "warp" || nvidia;
        let mut want = std::collections::HashMap::new();
        run_cases(&bits, &cases, |backend, case, got| {
            if compared(backend) {
                want.insert((backend.to_owned(), case), got);
            }
        });
        let (mut bad, mut mismatches, mut checked) = (Vec::new(), 0usize, 0usize);
        run_cases(&native, &cases, |backend, case, got| {
            if !compared(backend) {
                return;
            }
            let w = want[&(backend.to_owned(), case)];
            for (half, x) in [(0, case[0]), (16, case[1])] {
                let (g, e) = (got >> half & 0xFFFF, w >> half & 0xFFFF);
                checked += 1;
                if g != e {
                    mismatches += 1;
                    if bad.len() < 40 {
                        bad.push(format!("{backend}: {x:#010x} ({}) native {g:#06x} bits {e:#06x}", f32::from_bits(x)));
                    }
                }
            }
        });
        assert_eq!(mismatches, 0, "{mismatches} mismatches:\n{}", bad.join("\n"));
        eprintln!("{checked} halves compared (hardware compared: {nvidia})");
    }

    /// `CAIPI_FLOAT_LITE`: each lite form gives the exact form's bits on the hardware and WARP
    /// but where its row in docs/environment-variables.md says: `v_max_f32` only for two
    /// zeros, `v_fract_f32` only where the exact form clamps below 1.0, `v_sin_f32` only where
    /// the exact form gives a zero or the angle is -0.
    #[test]
    fn float_lite_differs_only_where_documented() {
        let xs = f16_cases();
        let mut pairs: Vec<[u32; 4]> = xs.chunks(2).map(|p| [p[0], *p.get(1).unwrap_or(&0), 0, 0]).collect();
        for z in [0u32, 0x8000_0000] {
            for w in [0u32, 0x8000_0000, 1, 0x8000_0001] {
                pairs.push([z, w, 0, 0]);
            }
        }
        let singles: Vec<[u32; 4]> = xs.iter().map(|&x| [x, 0, 0, 0]).collect();
        type Allowed = fn(&[u32; 4], u32) -> bool;
        let cases: [(&str, u32, &Vec<[u32; 4]>, Allowed); 3] = [
            // v_max_f32 v0, v1, v2
            ("v_max_f32", vop2(0x10, 0, vgpr(1), 2), &pairs, |c, _| c[0] & 0x7FFF_FFFF == 0 && c[1] & 0x7FFF_FFFF == 0),
            // v_fract_f32 v0, v1
            ("v_fract_f32", vop1(0x20, 0, vgpr(1)), &singles, |_, exact| exact == 0x3F7F_FFFF),
            // v_sin_f32 v0, v1
            ("v_sin_f32", vop1(0x35, 0, vgpr(1)), &singles, |c, exact| exact & 0x7FFF_FFFF == 0 || c[0] == 0x8000_0000),
        ];
        for (what, body, cases, allowed) in cases {
            let was = lower::TEST_FLOAT_LITE.replace(Some(0));
            let exact = build_valu_cs(&[body]);
            lower::TEST_FLOAT_LITE.set(Some(lower::LITE_ALL));
            let lite = build_valu_cs(&[body]);
            lower::TEST_FLOAT_LITE.set(was);
            assert_ne!(exact.dxil, lite.dxil, "{what}: the switch changes nothing");
            let mut want = std::collections::HashMap::new();
            run_cases(&exact, cases, |backend, case, got| {
                want.insert((backend.to_owned(), case), got);
            });
            let (mut bad, mut documented) = (Vec::new(), 0usize);
            run_cases(&lite, cases, |backend, case, got| {
                let w = want[&(backend.to_owned(), case)];
                if got == w {
                    return;
                }
                if allowed(&case, w) {
                    documented += 1;
                } else if bad.len() < 40 {
                    bad.push(format!("{backend}: {:#010x} {:#010x}: lite {got:#010x}, exact {w:#010x}", case[0], case[1]));
                }
            });
            assert!(bad.is_empty(), "{what}: lite differs elsewhere:\n{}", bad.join("\n"));
            eprintln!("{what}: {} cases, {documented} documented differences", cases.len());
        }
    }

    /// `CAIPI_FLOAT_LITE` by parts: each part alone gives its operation the program the whole
    /// switch gives, and every other part together leaves it as with the switch off.
    #[test]
    fn float_lite_parts_change_only_their_own_operation() {
        let bodies: [(&str, lower::Lite, Vec<u32>); 5] = [
            // v_max_f32 v0, v1, v2
            ("v_max_f32", lower::Lite::MinMax, vec![vop2(0x10, 0, vgpr(1), 2)]),
            // v_med3_f32 v0, v1, v2, v3
            ("v_med3_f32", lower::Lite::Med3, vop3(0x157, 0, vgpr(1), vgpr(2), vgpr(3)).to_vec()),
            // v_fract_f32 v0, v1
            ("v_fract_f32", lower::Lite::Fract, vec![vop1(0x20, 0, vgpr(1))]),
            // v_sin_f32 v0, v1
            ("v_sin_f32", lower::Lite::Trig, vec![vop1(0x35, 0, vgpr(1))]),
            // v_cos_f32 v0, v1
            ("v_cos_f32", lower::Lite::Trig, vec![vop1(0x36, 0, vgpr(1))]),
        ];
        let was = lower::TEST_FLOAT_LITE.get();
        for (what, part, body) in &bodies {
            let with = |parts: u8| {
                lower::TEST_FLOAT_LITE.set(Some(parts));
                build_valu_cs(body).dxil
            };
            let (exact, all) = (with(0), with(lower::LITE_ALL));
            assert_ne!(exact, all, "{what}: the switch changes nothing");
            assert_eq!(with(*part as u8), all, "{what}: its own part alone is not the whole switch");
            assert_eq!(with(lower::LITE_ALL & !(*part as u8)), exact, "{what}: another part changes it");
        }
        lower::TEST_FLOAT_LITE.set(was);
    }

    /// `CAIPI_FMAD`: `v_madak_f32 v0, v1, v2, 1.0` as one FMad is within one unit in the last
    /// place of the product rounded and then the sum (the exact form) for factors in [0.5, 2),
    /// where the sum cannot cancel, on the hardware and WARP; how many differ is printed.
    #[test]
    fn fmad_is_within_a_last_place_of_the_rounded_product_and_sum() {
        let body = [vop2(0x21, 0, vgpr(1), 2), 1.0f32.to_bits()];
        let mut cases = Vec::new();
        let mut x = 0x1234_5678u32;
        for _ in 0..65_536 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let (a, b) = (0x3F00_0000 | (x & 0xFF_FFFF), 0x3F00_0000 | (x.rotate_left(11) & 0xFF_FFFF));
            cases.push([a, b, 0, 0]);
        }
        let was = lower::TEST_FMAD.replace(Some(false));
        let exact = build_valu_cs(&body);
        lower::TEST_FMAD.set(Some(true));
        let fused = build_valu_cs(&body);
        lower::TEST_FMAD.set(was);
        assert_ne!(exact.dxil, fused.dxil, "the switch changes nothing");
        let mut want = std::collections::HashMap::new();
        run_cases(&exact, &cases, |backend, case, got| {
            want.insert((backend.to_owned(), case), got);
        });
        let (mut bad, mut differ) = (Vec::new(), std::collections::BTreeMap::<String, usize>::new());
        run_cases(&fused, &cases, |backend, case, got| {
            let w = want[&(backend.to_owned(), case)];
            if got != w {
                *differ.entry(backend.to_owned()).or_default() += 1;
            }
            if got.abs_diff(w) > 1 && bad.len() < 40 {
                bad.push(format!("{backend}: {:#010x} {:#010x}: fused {got:#010x}, exact {w:#010x}", case[0], case[1]));
            }
        });
        assert!(bad.is_empty(), "more than a last place:\n{}", bad.join("\n"));
        eprintln!("{} cases; differing in the last place: {differ:?}", cases.len());
    }

    /// d16 data through a typed view the program picks from the view heap,
    /// as the face network keeps its tensors (`R16G16B16A16_UINT`): stored
    /// (`buffer_store_format_d16_xyzw` at element 0 of the unordered view at
    /// slot 1, then the memory read back raw) and loaded
    /// (`buffer_load_format_d16_xyzw` of the view at slot 2), each channel's
    /// 16 bits through a view of an integer format, unsigned or signed, as
    /// they are; through a float view (`R16G16B16A16_FLOAT`) halves, as
    /// before.
    #[test]
    fn d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits() {
        use super::super::{VIEW_INTEGER, VIEW_SIGNED};
        // s7 = 0, the heap address's high half; v_mov_b32 v5, 0: element 0;
        // s[12:15] the descriptor at byte s3 of the view heap.
        let program = |access: [u32; 2], out: [u32; 2]| {
            let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128)];
            body.extend(s_load_dwordx4_at(12, 6, 3));
            body.extend(access);
            body.extend(out);
            build_cs(&body, true)
        };
        // buffer_store_format_d16_xyzw v[1:2], v5, s[12:15] idxen, then
        // buffer_load_dword v0, off, s[8:11] offset:64 / 68.
        let store = mubuf(0x87, 1, 5, 12, true, 0);
        let stores = [mubuf(0x0C, 0, 0, 8, false, 64), mubuf(0x0C, 0, 0, 8, false, 68)];
        // buffer_load_format_d16_xyzw v[6:7], v5, s[12:15] idxen, then
        // v_mov_b32 v0, v6 / v7 (and once more, for two words).
        let load = mubuf(0x83, 6, 5, 12, true, 0);
        let loads = [6, 7].map(|r| [vop1(0x001, 0, vgpr(r)), vop1(0x001, 0, vgpr(r))]);
        // (format, the table's dword, two dwords of data)
        let views = [
            (DXGI_FORMAT_R16G16B16A16_UINT, 8 | VIEW_INTEGER, [0xBEEF_1234u32, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_SINT, 8 | VIEW_INTEGER | VIEW_SIGNED, [0xBEEF_1234, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8, [0x4000_3C00, 0x3555_C200]),
        ];
        let mut wrong = Vec::new();
        for (format, stride, data) in views {
            for k in 0..2 {
                for (what, slot, access, out, view) in [
                    ("stored", 1u32, store, stores[k], TestView::Store),
                    ("loaded", 2, load, loads[k], TestView::Read(data)),
                ] {
                    let typed = Typed { slot, format, stride, view };
                    let case = [data[0], data[1], 0, 32 * slot];
                    run_cases_with(&program(access, out), &[case], Some(typed), |backend, _, got| {
                        let want = data[k];
                        if got != want {
                            wrong.push(format!(
                                "{backend}: {format:?} ({stride:#x}), dword {k} {what}: {got:#010x}, want {want:#010x}"
                            ));
                        }
                    });
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// `CAIPI_HEAP_SLOT_GUARD`: a load from a buffer the program picks from
    /// the view heap reads the slot only where the host's table of strides says it holds a
    /// buffer. Heap slot 3 holds a raw view of 0xDEADBEEF. With its word a stride (1: raw), the
    /// scalar, dword and byte loads read it, the switch on as off. With its word 0 (a slot that
    /// holds no buffer) all three read zeros with the switch on; with the constant buffer mark the
    /// dword and byte loads do. Off, the vector loads read the slot whatever its word, as before.
    /// (The scalar load of a slot not marked a buffer with the switch off, and of the mark, reads
    /// the raw view's descriptor as a constant buffer: not checked.)
    #[test]
    fn heap_slot_guard_reads_a_heap_slot_only_where_it_holds_a_buffer() {
        use super::super::{SLOT_STRIDE_CBV, TEST_HEAP_SLOT_GUARD};
        struct Reset(Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_HEAP_SLOT_GUARD.set(self.0);
            }
        }
        let _reset = Reset(TEST_HEAP_SLOT_GUARD.get());
        const DATA: u32 = 0xDEAD_BEEF;
        // s7 = 0, the heap address's high half; s[12:15] = the descriptor at byte s3 of the
        // view heap; then the load into v0.
        let program = |load: &[u32], on: bool| {
            TEST_HEAP_SLOT_GUARD.set(Some(on));
            let mut body = vec![s_mov_b32(7, 0x80)];
            body.extend(s_load_dwordx4_at(12, 6, 3));
            body.extend_from_slice(load);
            build_cs(&body, true)
        };
        // s_buffer_load_dword s16, s[12:15], 0; v_mov_b32 v0, s16.
        let scalar = [0xF420_0406, 125 << 25, vop1(0x001, 0, sgpr(16))];
        // buffer_load_dword v0, off, s[12:15]; buffer_load_ubyte v0, off, s[12:15] offset:1.
        let dword = mubuf(0x0C, 0, 0, 12, false, 0);
        let byte = mubuf(0x08, 0, 0, 12, false, 1);
        let loads: [(&str, &[u32], u32); 3] =
            [("scalar", &scalar, DATA), ("dword", &dword, DATA), ("byte", &byte, (DATA >> 8) & 0xFF)];
        let shaders: Vec<_> = loads.iter().map(|&(_, load, _)| [program(load, false), program(load, true)]).collect();
        for ((what, ..), [off, on]) in loads.iter().zip(&shaders) {
            assert_ne!(off.dxil, on.dxil, "{what}: the switch changes nothing");
        }
        let mut bytes = DATA.to_le_bytes().to_vec();
        bytes.resize(256, 0);
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (mut ran, mut wrong) = (0, Vec::new());
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            ran += 1;
            for ((what, _, read), pair) in loads.iter().zip(&shaders) {
                for word in [1, 0, SLOT_STRIDE_CBV] {
                    for (on, shader) in [false, true].into_iter().zip(pair) {
                        let want = match (on, word, *what == "scalar") {
                            (_, 1, _) => *read,
                            (true, 0, _) | (true, SLOT_STRIDE_CBV, false) => 0,
                            (false, 0, false) => *read,
                            _ => continue,
                        };
                        let bound = Bound { raw: Some((3, bytes.clone(), 256)), strides: vec![(3, word)], ..Default::default() };
                        let got = run_bound(&host, shader, &[[0, 0, 0, 3 * 32]], None, &bound)
                            .unwrap_or_else(|e| panic!("{label}: {e}"))[0];
                        if got != want {
                            wrong.push(format!("{label}: {what} load, word {word:#x}, switch {on}: {got:#010x}, want {want:#010x}"));
                        }
                    }
                }
            }
        }
        assert!(ran > 0, "no SM 6.6 device");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// In a program `by_hash::ROUNDED_POINT_SAMPLES` names (the test stands in for one with
    /// an override), a point sample through an immediate sampler whose truncation bit is clear
    /// reads the texel a 1/256 grid of a texel rounds to (ties to even, then truncated): at
    /// u = n * (1 / w), the corners the title's shadow min/max mips read (the host read n - 1
    /// there for most n on NVIDIA), and below each edge by 1/1024 and 1/560 of a texel (texel
    /// n) and by 1/480 and 1/256 (texel n - 1). Any truncating host, WARP too, reads n - 1 at
    /// the first two without the move, and a step outside 1/560 to 1/480 misses one pair. Each
    /// at the level the host reads: named (`image_sample_l`) or 0 (`image_sample_lz`), with the
    /// sampler's bias, within the sampler's levels, and within a view of fewer levels.
    #[test]
    fn point_samples_on_a_texel_edge_read_the_texel_after_it() {
        use super::super::by_hash::{Lowering, set_test_lowering};

        struct Restore(Option<Lowering>);
        impl Drop for Restore {
            fn drop(&mut self) {
                set_test_lowering(self.0);
            }
        }
        let listed = Lowering { rounded_points: true, ..Lowering::default() };
        let _restore = Restore(set_test_lowering(Some(listed)));
        // A 1D row in a 2D texture. Its mips have widths 80, 40 and 20.
        let typed = Typed {
            slot: 1,
            format: DXGI_FORMAT_R32_FLOAT,
            stride: 0,
            view: TestView::Texture { width: 80, levels: 3 },
        };
        let mut wrong = Vec::new();
        // (`_lz`, named LOD, bias in 1/256 units, minimum mip, maximum mip, expected mip).
        for (lz, lod, bias, min_mip, max_mip, mip) in [
            (false, 0.0f32, 0, 0, 2, 0),
            (false, 2.0, 0, 0, 2, 2),
            (false, 0.5, 0, 0, 2, 1),
            (false, 0.0, 512, 0, 2, 2),
            (false, 0.0, 0, 2, 2, 2),
            (false, 2.0, 0, 0, 1, 1),
            (false, 8.0, 0, 0, 12, 2),
            (true, 0.0, 0, 0, 2, 0),
            (true, 0.0, 512, 0, 2, 2),
            (true, 0.0, 0, 2, 2, 2),
        ] {
            // Load the image from the heap, then sample at (v1, v2), level v3 unless `_lz`,
            // through an immediate clamp sampler with point filters.
            let mut body = vec![s_mov_b32(7, 0x80)];
            body.extend([0x3D << 26 | 0x03 << 18 | 12 << 6 | 6 >> 1, 3 << 25]);
            let words = [(20, 0x92), (21, min_mip << 8 | max_mip << 20), (22, 1 << 26 | bias)];
            for (reg, word) in words {
                body.extend([s_mov_b32(reg, 0xFF), word]);
            }
            body.push(s_mov_b32(23, 0x80));
            let op: u32 = if lz { 0x27 } else { 0x24 };
            body.extend([0x3C << 26 | op << 18 | 0x108, 1 | 3 << 16 | 5 << 21]);
            let shader = build_cs_full(&body, true, [1, 1, 1], false, true, None, |_| {});

            let width = (80 >> mip) as u32;
            let w = width as f32;
            let case = |u: f32| [u.to_bits(), 0.5f32.to_bits(), lod.to_bits(), 32];
            let below = [1024.0, 560.0, 480.0, 256.0];
            let cases: Vec<_> = (0..width)
                .map(|n| case(n as f32 * (1.0 / w)))
                .chain((1..width).flat_map(|n| below.map(|d| case((n as f32 - 1.0 / d) / w))))
                .collect();
            let name = if lz { "_lz" } else { "_l" };
            run_cases_with(&shader, &cases, Some(typed), |backend, [u, ..], got| {
                let u = f32::from_bits(u);
                let scaled = f64::from(u) * f64::from(width);
                let texel = ((scaled * 256.0).round_ties_even() / 256.0).floor() as f32;
                if got != texel.to_bits() {
                    let got = f32::from_bits(got);
                    wrong.push(format!(
                        "{backend}: image_sample{name} lod={lod} bias={bias}/256 \
                         range={min_mip}..{max_mip} mip={mip} u={u}: read {got}, expected {texel}"
                    ));
                }
            });
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;
    /// VOPC `v_cmp_eq_u32 vcc_lo, k, v0` (`k` an inline constant 0..=64; v0: the thread's id).
    const fn v_cmp_eq_v0(k: u32) -> u32 {
        0x7C00_0000 | 0xC2 << 17 | (128 + k)
    }
    /// SOP1 `s_and_saveexec_b32 s<sdst>, vcc_lo`.
    const fn s_and_saveexec_vcc(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO
    }
    /// SOP2 `s_or_b32 exec_lo, exec_lo, s<s>`.
    const fn s_or_exec(s: u32) -> u32 {
        0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }
    /// SOPP `s_cbranch_execz` `skip` dwords ahead of the next instruction.
    const fn s_cbranch_execz(skip: u32) -> u32 {
        0xBF80_0000 | 8 << 16 | skip
    }

    /// SOPP `s_barrier`.
    const S_BARRIER: u32 = 0xBF8A_0000;
    /// SOP1 `s_and_saveexec_b64 s[sdst:sdst+1], vcc`.
    const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC_LO
    }
    /// SOP2 `s_or_b64 exec, exec, s[s:s+1]`.
    const fn s_or_exec64(s: u32) -> u32 {
        0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }

    /// The heap handles (`(sampler, nonuniform)`) that translating `body` (a wave64 program
    /// with `wave64`) in a group of `threads` as `emit` does makes, and how many branches it
    /// took wave-wide. `host_wave32`: on a host whose widest wave is 32 lanes.
    fn translated(body: &[u32], threads: u32, wave64: bool, host_wave32: bool) -> (Vec<(bool, bool)>, usize) {
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
        build_cs_with(body, false, [threads, 1, 1], wave64, true);
        lower::TEST_HOST_WAVE32.set(was);
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        (handles, super::super::WIDENED.get())
    }

    /// The wave size range `PSV0` declares (its info block, offsets 16 and 20).
    fn wave_size_range(dxil: &[u8]) -> (u32, u32) {
        let psv = crate::Container::parse(dxil).expect("a DXBC container").part(crate::FourCC::PSV0).expect("PSV0").data;
        (u32::from_le_bytes(psv[20..24].try_into().unwrap()), u32::from_le_bytes(psv[24..28].try_into().unwrap()))
    }

    /// A wave64 program whose only lane reads are
    /// `v_permlane16_b32` / `v_permlanex16_b32` (no DPP row, no `v_readlane_b32`, no mask read
    /// as a number) asks for the console's lanes. On a host of 32-lane waves it runs as waves
    /// of 32, each host wave one half of a console wave; on a host of 64-lane waves as waves of
    /// 64. Without the classification it declares no wave size and its lane reads take the
    /// wrong lanes (a debug build stops at the cross-lane lowering's assert).
    #[test]
    fn a_permlane_only_wave64_program_declares_the_consoles_lanes() {
        let mut body = vec![vop1(0x01, 6, vgpr(0))]; // v_mov_b32 v6, v0
        body.extend_from_slice(&vop3(0x377, 7, vgpr(6), 128, 128)); // v_permlane16_b32 v7, v6, 0, 0
        body.extend_from_slice(&vop3(0x378, 8, vgpr(7), 128, 128)); // v_permlanex16_b32 v8, v7, 0, 0
        body.push(vop1(0x01, 0, vgpr(8))); // v_mov_b32 v0, v8
        let fix = super::super::TEST_PAIR_BALLOT_FIX.replace(Some(true));
        for (host_wave32, wave) in [(true, 32), (false, 64)] {
            let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
            let shader = build_cs_with(&body, false, [64, 1, 1], true, true);
            lower::TEST_HOST_WAVE32.set(was);
            assert_eq!(wave_size_range(&shader.dxil), (wave, wave), "host_wave32 {host_wave32}");
        }
        super::super::TEST_PAIR_BALLOT_FIX.set(fix);
    }

    /// [`translated`] for a wave32 program in a group of 32 threads.
    fn handles_of(body: &[u32]) -> (Vec<(bool, bool)>, usize) {
        translated(body, 32, false, false)
    }

    fn all_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| !nonuniform)
    }

    fn all_non_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| nonuniform)
    }

    /// A descriptor loaded again in a region that lanes skip on their own (`s_and_saveexec`
    /// of a per-lane compare, `s_cbranch_execz`), used after the join: a phi of two edges,
    /// the skip's and the region's.
    fn per_lane_skip() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        body
    }

    fn scalar_load_skip_body() -> [u32; 9] {
        [
            0xBE94_047E, // s_mov_b64 s[20:21], exec
            0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
            s_cbranch_execz(6),
            0x3D << 26 | 8 << 18 | 12 << 6 | 4, // s_buffer_load_dword s12, s[8:11], 0
            125 << 25,
            0x3D << 26 | 8 << 18 | 13 << 6 | 4, // s_buffer_load_dword s13, s[8:11], 4
            125 << 25 | 4,
            vop1(0x001, 0, sgpr(12)),
            0x08 << 25 | 13, // v_mul_f32 v0, s13, v0
        ]
    }

    fn emit_scalar_load_test(body: &[u32], enabled: bool) -> (HostShader, Vec<String>) {
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let setting = super::super::TEST_EXEC_LOAD_SKIPS.replace(Some(enabled));
        let result = super::super::shader::recording(|| build_cs_with(body, false, [64, 1, 1], true, true));
        super::super::TEST_EXEC_LOAD_SKIPS.set(setting);
        lower::TEST_HOST_WAVE32.set(was);
        result
    }

    #[test]
    fn scalar_load_skip_votes_and_keeps_the_store_after_restoring_exec() {
        let mut body = scalar_load_skip_body().to_vec();
        body.push(0xBEFE_0414); // s_mov_b64 exec, s[20:21]
        let (shader, ops) = emit_scalar_load_test(&body, true);
        let container = crate::Container::parse(&shader.dxil).unwrap();
        let sfi = container.part(crate::FourCC::SFI0).unwrap();
        let features = u64::from_le_bytes(sfi.data.try_into().unwrap());
        assert_ne!(features & 0x4000, 0, "the skip needs a wave vote");
        assert!(ops.iter().any(|op| op.contains("BufferStore") || op.starts_with("bufferStore")));
    }

    #[test]
    fn scalar_load_skip_off_is_the_original_and_unused_votes_need_no_lds() {
        let mut body = scalar_load_skip_body().to_vec();
        body.push(0xBEFE_0414);
        let (off, _) = emit_scalar_load_test(&body, false);
        let (fixed, ops) = emit_scalar_load_test(&body, true);
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let base = build_cs_with(&body, false, [64, 1, 1], true, false);
        lower::TEST_HOST_WAVE32.set(was);
        assert_eq!(off.dxil, base.dxil);
        assert_ne!(fixed.dxil, base.dxil);
        assert!(!ops.iter().any(|op| op.starts_with("lds:")), "{ops:?}");
        let base = crate::Container::parse(&base.dxil).unwrap();
        let fixed = crate::Container::parse(&fixed.dxil).unwrap();
        assert_eq!(
            fixed.part(crate::FourCC::PSV0).unwrap().data,
            base.part(crate::FourCC::PSV0).unwrap().data,
        );
    }

    #[test]
    fn scalar_load_live_after_the_exec_restore_rejects_even_a_partial_overlap() {
        for (opcode, live_reg) in [(8, 12), (9, 13), (10, 15)] {
            let words = [
                s_mov_b32(live_reg, 128),
                0xBE94_047E, // s_mov_b64 s[20:21], exec
                0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
                s_cbranch_execz(3),
                0x3D << 26 | opcode << 18 | 12 << 6 | 4,
                125 << 25,
                vop1(0x001, 0, sgpr(12)),
                0xBEFE_0414, // s_mov_b64 exec, s[20:21]
                vop1(0x001, 0, sgpr(live_reg)),
                S_ENDPGM,
            ];
            let code: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let p = ir::build(&code, true, 8).unwrap();
            assert!(p.blocks.iter().flat_map(|b| &b.phis).any(|phi| phi.reg == ir::Reg::S(live_reg)));
            assert!(ir::with_scalar_load_skips(|| ir::without_scalar_load_skips(&p)).is_none());
            let body = &words[..words.len() - 1];
            assert_eq!(emit_scalar_load_test(body, true).0.dxil, emit_scalar_load_test(body, false).0.dxil);
        }
    }

    #[test]
    fn scalar_load_skip_does_not_replace_a_wave_wide_rule() {
        use super::super::by_hash::{Rule, TEST_RULE};
        use super::super::WIDENED;

        let mut body = scalar_load_skip_body().to_vec();
        body.push(0xBEFE_0414);
        body.extend([
            0xBE94_047E, // s_mov_b64 s[20:21], exec
            0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
            s_cbranch_execz(3),
            0xD400_0000 | 0x360 << 16 | 14, // v_readlane_b32 s14, v0, 40
            256 | 168 << 9,
            vop1(0x001, 0, sgpr(14)),
            0xBEFE_0414,
        ]);
        let previous = TEST_RULE.replace(Some(Rule::WaveWide));
        let (off, _) = emit_scalar_load_test(&body, false);
        WIDENED.set(0);
        let (on, _) = emit_scalar_load_test(&body, true);
        TEST_RULE.set(previous);
        assert!(WIDENED.get() > 0);
        assert_eq!(on.dxil, off.dxil);
    }

    #[test]
    fn scalar_load_skip_to_a_final_exec_restore_is_not_an_early_out() {
        let mut body = scalar_load_skip_body().to_vec();
        body.extend([0xBEFE_0414, S_ENDPGM]);
        let code: Vec<_> = body.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = ir::build(&code, true, 8).unwrap();
        ir::with_scalar_load_skips(|| {
            let stripped = ir::without_scalar_load_skips(&p).expect("a proven scalar-load skip");
            let sites = ir::left(&stripped);
            assert_eq!(sites.len(), 1);
            let join = sites[0].to.unwrap();
            assert_eq!(stripped.blocks[join].exit, ir::Exit::End);
            assert!(!sites[0].ends);
        });
    }

    /// A program with `if (v0 < s0)` around an outer `vccz` loop of three
    /// rounds holding an inner scalar loop of two, each adding 1 to v4, after a
    /// `v_readfirstlane` outside the skip (which takes the program to 32-lane host waves);
    /// then lane 0 moves v4 + 0x12345600 to v0, which the program stores.
    fn trapped_loop_body() -> Vec<u32> {
        vec![
            0x7E1C_0500, //  0: v_readfirstlane_b32 s14, v0
            0x7E04_0280, //  1: v_mov_b32 v2, 0
            0x7E06_0282, //  2: v_mov_b32 v3, 2
            0x7E08_0280, //  3: v_mov_b32 v4, 0
            0x7D88_0000, //  4: v_cmp_gt_u32 vcc, s0, v0
            0xBE8C_246A, //  5: s_and_saveexec_b64 s[12:13], vcc
            0xBF88_000C, //  6: s_cbranch_execz +12 (-> 19)
            0xBE86_0380, //  7: s_mov_b32 s6, 0
            0xBE87_0380, //  8: outer: s_mov_b32 s7, 0
            0x8107_8107, //  9: inner: s_add_i32 s7, s7, 1
            0x4A08_0881, // 10: v_add_nc_u32 v4, 1, v4
            0xBF06_8207, // 11: s_cmp_eq_u32 s7, 2
            0xBF84_FFFC, // 12: s_cbranch_scc0 inner (-> 9)
            0x7D84_0606, // 13: v_cmp_eq_u32 vcc, s6, v3
            0xBF87_0002, // 14: s_cbranch_vccnz +2 (-> 17)
            0x8106_8106, // 15: s_add_i32 s6, s6, 1
            0xBF86_FFF7, // 16: s_cbranch_vccz outer (-> 8)
            0xBF80_0000, // 17: s_nop 0
            0xBF80_0000, // 18: s_nop 0
            0xBEFE_040C, // 19: s_mov_b64 exec, s[12:13]
            0x4A08_08FF, // 20: v_add_nc_u32 v4, 0x12345600, v4
            0x1234_5600,
            0x7D84_0080, // 22: v_cmp_eq_u32 vcc, 0, v0
            0xBE8C_246A, // 23: s_and_saveexec_b64 s[12:13], vcc
            vop1(0x001, 0, vgpr(4)), // 24: v_mov_b32 v0, v4
        ]
    }

    /// [`trapped_loop_body`] on 64 threads, a console wave64 program on a host of 32-lane
    /// waves, with `CAIPI_TRAPPED_SKIPS` on: the skip stays in front of the loops, so a wave or
    /// a half with no lane reaches the store instead of the loop limit. Run where an adapter
    /// has 32-lane waves. (This program lowers the same with
    /// the switch off, whose deep stripped form `emit` does not take for it; the IR test
    /// `a_skip_around_a_trapped_outer_vccz_loop_with_an_inner_scalar_loop_is_kept` tells the
    /// two apart.)
    #[test]
    fn skip_around_trapped_nested_vccz_loop_does_not_abort_when_empty() {
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let setting = super::super::TEST_TRAPPED_SKIPS.replace(Some(true));
        let shader = build_cs_with(&trapped_loop_body(), false, [64, 1, 1], true, true);
        super::super::TEST_TRAPPED_SKIPS.set(setting);
        lower::TEST_HOST_WAVE32.set(was);
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for (adapter, host) in wave_hosts(32) {
            let cases = [[0, 0, 0, 0], [1, 0, 0, 0], [40, 0, 0, 0], [64, 0, 0, 0]];
            let got = run(&host, &shader, &cases, None).unwrap_or_else(|e| panic!("{adapter}: {e}"));
            assert_eq!(got, [0x1234_5600, 0x1234_5606, 0x1234_5606, 0x1234_5606], "{adapter}");
            eprintln!("{adapter}: an empty wave and an empty half reached the store");
        }
    }

    /// [`per_lane_skip`] in wave64 form (`s_and_saveexec_b64`, `s_or_b64 exec`).
    fn per_lane_skip64() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec64(20));
        body
    }

    /// [`per_lane_skip`]: the descriptor phi joins the skip's edge and the region's. On the
    /// console the region's scalar load runs once for the wave; the lowering asks for the skip
    /// to be the wave's, the retry takes that one branch wave-wide, and the joined descriptor
    /// is the wave's one, a uniform handle.
    #[test]
    fn a_descriptor_joined_from_two_edges_after_a_per_lane_skip_takes_the_skip_wave_wide() {
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// Per-lane skips one inside the other, each loading the descriptor: both taken
    /// wave-wide, uniform.
    #[test]
    fn a_descriptor_joined_after_nested_per_lane_skips_takes_both_wave_wide() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(8)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([v_cmp_eq_v0(1), s_and_saveexec_vcc(21), s_cbranch_execz(2)]);
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_or_exec(21), s_or_exec(20)]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 2, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave32 program on a wave32 host in a group of one wave: the console wave is the
    /// host's, the skip is taken wave-wide.
    #[test]
    fn a_wave32_join_on_a_wave32_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip(), 32, false, true);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a host of 64-lane waves in a group of one wave: the console wave is
    /// the host's, the skip is taken wave-wide.
    #[test]
    fn a_wave64_join_on_a_wave64_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip64(), 64, true, false);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// The same joins in groups of several console waves (four of 32 lanes, on either host;
    /// two of 64 on a wave64 host): each wave would take the skip on its own, so it is not
    /// taken wave-wide. Each lane keeps its own descriptor (non-uniform), nothing is asked of
    /// the retry, and the program is still translated.
    #[test]
    fn a_join_in_a_group_of_several_waves_falls_back_to_non_uniform() {
        for (body, threads, wave64, host_wave32) in [
            (per_lane_skip(), 128, false, true),
            (per_lane_skip(), 128, false, false),
            (per_lane_skip64(), 128, true, false),
        ] {
            let (handles, widened) = translated(&body, threads, wave64, host_wave32);
            let case = format!("{threads} threads, wave64 {wave64}, wave32 host {host_wave32}");
            assert_eq!(widened, 0, "{case}: {handles:?}");
            assert!(all_non_uniform(&handles), "{case}: {handles:?}");
        }
    }

    /// [`per_lane_skip`] with a group barrier (`s_barrier`) in the skipped region, in a group of
    /// four waves: taking the skip wave-wide would leave the barrier to the waves with a lane
    /// in the region, and the group would wait for the others forever. Not widened: each
    /// lane's own descriptor, non-uniform, and still a translation.
    #[test]
    fn a_join_after_a_skip_holding_a_group_barrier_in_several_waves_falls_back_to_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([S_BARRIER, s_or_exec(20)]);
        for host_wave32 in [true, false] {
            let (handles, widened) = translated(&body, 128, false, host_wave32);
            assert_eq!(widened, 0, "wave32 host {host_wave32}: {handles:?}");
            assert!(all_non_uniform(&handles), "wave32 host {host_wave32}: {handles:?}");
        }
    }

    /// A panic inside [`lower::with_split_joins`] (caught, as a compile worker does) leaves the
    /// setting it found: the next program on the thread is widened again, and inside an outer
    /// `with_split_joins` it stays per-lane.
    #[test]
    fn a_panic_inside_with_split_joins_restores_the_setting_before() {
        let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
        assert!(caught.is_err());
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
        lower::with_split_joins(|| {
            let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
            assert!(caught.is_err());
            let (handles, widened) = handles_of(&per_lane_skip());
            assert_eq!(widened, 0, "{handles:?}");
            assert!(all_non_uniform(&handles), "{handles:?}");
        });
    }

    /// A console mesh program of one wave of 32 lanes with a raw buffer view in its table (user
    /// data 0, so `s8` after the 8 system SGPRs: [`HwStage::user_sgpr`]): `s[12:15]` holds the
    /// view's descriptor, the lane's number is in `v0`, then `body` runs and every lane stores
    /// `v0` through `s[12:15]`. It exports nothing. Translated as `emit` does, and validated
    /// where `dxil.dll` is. The heap handles it made.
    fn mesh_handles_of(body: &[u32]) -> Vec<(bool, bool)> {
        let handles = mesh_translated(body).1;
        assert!(!handles.is_empty(), "no heap handle made");
        handles
    }

    /// [`mesh_handles_of`]'s program, translated, and the heap handles it made.
    fn mesh_translated(body: &[u32]) -> (HostShader, Vec<(bool, bool)>) {
        mesh_translated_with(body, 32)
    }

    /// [`mesh_translated`] with a console group of `threads`.
    fn mesh_translated_with(body: &[u32], threads: u32) -> (HostShader, Vec<(bool, bool)>) {
        let mut words = vec![s_mov_b32(9, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(12, 8));
        // v_mbcnt_lo_u32_b32 v0, -1, 0
        words.extend([0xD765_0000, 193 | 128 << 9]);
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 12, 0));
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Ms(crate::native::MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads,
                max_vertices: 3,
                max_primitives: 1,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        assert_eq!(shader.stage, HwStage::Ms);
        assert_eq!(super::super::WIDENED.get(), 0, "a mesh program is not widened");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        (shader, handles)
    }

    /// The host group a mesh program is declared with (PSV0).
    fn declared_threads(dxil: &[u8]) -> Option<u32> {
        let c = crate::dxbc::Container::parse(dxil).expect("container");
        let psv = c.part(crate::dxbc::FourCC::PSV0).expect("PSV0").data;
        crate::dxbc::u32_at(psv, 4 + 36).ok()
    }

    /// Mesh programs in passes (`lower::mesh_group_of`): on an NVIDIA host of
    /// 32-lane waves, [`mesh_translated`]'s program with a console group of 128 is declared with
    /// 32 threads by default, each running 4 passes, and validates; `CAIPI_MESH_ONE_WAVE=0` gives
    /// the form with 128 threads. A console group of 32 keeps its form. On a host of 64-lane
    /// waves, and on a host of 32-lane waves that is not NVIDIA's, the default is the form of
    /// `CAIPI_MESH_ONE_WAVE=0`, byte for byte.
    #[test]
    fn a_mesh_group_of_128_runs_in_passes_of_32_host_threads() {
        let emit = |threads| mesh_translated_with(&[], threads).0.dxil;
        let was = (
            lower::TEST_HOST_WAVE32.replace(Some(true)),
            lower::TEST_MESH_GROUP.replace(None),
            lower::TEST_HOST_NVIDIA.replace(Some(true)),
        );
        let grouped = emit(128);
        assert_eq!(declared_threads(&grouped), Some(32));
        let plain32 = emit(32);
        lower::TEST_MESH_GROUP.set(Some(false));
        let off = emit(128);
        assert_eq!(declared_threads(&off), Some(128));
        assert_ne!(grouped, off);
        // a console group of 32: not more threads than the host group
        assert_eq!(emit(32), plain32);
        // a host of 64-lane waves: as with the switch off
        lower::TEST_HOST_WAVE32.set(Some(false));
        let wide_off = emit(128);
        lower::TEST_MESH_GROUP.set(None);
        let wide = emit(128);
        assert_eq!(wide, wide_off);
        assert_eq!(declared_threads(&wide), Some(128));
        // a host of 32-lane waves that is not NVIDIA's: as with the switch off
        lower::TEST_HOST_WAVE32.set(Some(true));
        lower::TEST_HOST_NVIDIA.set(Some(false));
        let other = emit(128);
        lower::TEST_MESH_GROUP.set(Some(false));
        assert_eq!(emit(128), other);
        assert_eq!(declared_threads(&other), Some(128));
        lower::TEST_HOST_WAVE32.set(was.0);
        lower::TEST_MESH_GROUP.set(was.1);
        lower::TEST_HOST_NVIDIA.set(was.2);
    }

    /// The hoist (`CAIPI_MESH_HOIST`, `bitcode::opt::HOIST`, `bitcode::hoist`)
    /// leaves a program that writes memory as it is: [`mesh_translated`]'s program (console group
    /// 128 on an NVIDIA host of 32-lane waves, in passes) stores to a buffer, and its translation
    /// is byte for byte the same with the hoist and without; a program not in passes is the same
    /// with it or without too. (What it moves in a program that writes nothing: `bitcode::hoist`'s
    /// tests.)
    #[test]
    fn hoisting_leaves_a_program_that_writes_memory_and_one_not_in_passes_as_they_are() {
        use super::super::shader::TEST_MESH_HOIST;
        let emit = || mesh_translated_with(&[], 128).0.dxil;
        let was = (
            lower::TEST_HOST_WAVE32.replace(Some(true)),
            lower::TEST_MESH_GROUP.replace(None),
            lower::TEST_HOST_NVIDIA.replace(Some(true)),
            TEST_MESH_HOIST.replace(Some(true)),
        );
        let with_hoist = emit();
        assert_eq!(declared_threads(&with_hoist), Some(32));
        TEST_MESH_HOIST.set(Some(false));
        assert_eq!(emit(), with_hoist, "a program that stores was hoisted");
        // not in passes: the hoist does nothing
        lower::TEST_MESH_GROUP.set(Some(false));
        let plain = emit();
        TEST_MESH_HOIST.set(Some(true));
        assert_eq!(emit(), plain);
        lower::TEST_HOST_WAVE32.set(was.0);
        lower::TEST_MESH_GROUP.set(was.1);
        lower::TEST_HOST_NVIDIA.set(was.2);
        TEST_MESH_HOIST.set(was.3);
    }

    /// What a translation of a title's mesh program came to: its declared group, the
    /// validator's word and the host's on its pipeline.
    struct MeshOutcome {
        threads: Option<u32>,
        valid: Result<(), String>,
        pipeline: Result<(), String>,
        dxil: Vec<u8>,
        /// The vertex output stores early stores moved.
        moved: usize,
    }

    fn mesh_outcome(
        shader: Result<HostShader, crate::ShaderError>,
        v: &mut Option<validator::Validator>,
        host: Option<&Host>,
        ps: &HostShader,
    ) -> Result<MeshOutcome, String> {
        let shader = shader.map_err(|e| e.to_string())?;
        let moved = super::super::shader::EARLY_STORES_MOVED.get();
        let threads = declared_threads(&shader.dxil);
        let pipeline = host.map_or(Err("no host".into()), |h| h.mesh_pipeline(&shader, ps).map(drop));
        let mut dxil = shader.dxil.clone();
        let valid = v.as_mut().map_or(Err("no dxil.dll".into()), |v| v.validate(&mut dxil));
        let first = |r: Result<(), String>| {
            r.map_err(|e| e.lines().find(|l| l.contains("error")).unwrap_or(e.lines().next().unwrap_or("")).to_owned())
        };
        Ok(MeshOutcome { threads, valid: first(valid), pipeline: first(pipeline), dxil: shader.dxil, moved })
    }

    /// The title's mesh programs in passes (`lower::mesh_group_of`), as on an NVIDIA host of
    /// 32-lane waves with native f16: every `*.mesh.cdxil` of `CAIPI_TEST_SHADERS` (containers as
    /// `CAIPI_SHADER_SAVE` writes them; the title's, not in the tree) translated with
    /// `CAIPI_MESH_ONE_WAVE` on and off, `CAIPI_MESH_EARLY_STORES` on and off, and in passes with
    /// `CAIPI_MESH_HOIST`, each translation validated where `dxil.dll` is and made into a mesh
    /// pipeline (with
    /// [`super::super::host::stub_ps`]) on the default adapter. Fails where a program that
    /// translates, validates or makes a pipeline with a host thread for each console thread does
    /// not in passes. Slow: `--ignored`, `CAIPI_TEST_JOBS` workers (8).
    #[test]
    #[ignore]
    fn title_mesh_programs_in_passes() {
        let Some(dir) = std::env::var_os("CAIPI_TEST_SHADERS") else {
            eprintln!("CAIPI_TEST_SHADERS is not set");
            return;
        };
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .expect("CAIPI_TEST_SHADERS")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.to_string_lossy().ends_with(".mesh.cdxil"))
            .collect();
        files.sort();
        let jobs: usize = std::env::var("CAIPI_TEST_JOBS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let lines = std::sync::Mutex::new(Vec::<String>::new());
        let bad = std::sync::Mutex::new(Vec::<String>::new());
        // [programs, translated plain, in passes, valid plain, valid passes, pipelines plain,
        //  pipelines passes, programs whose early stores moved plain, in passes, stores moved
        //  plain, in passes, programs the hoist changes, of them valid, of them pipelines]
        let counts = std::sync::Mutex::new([0usize; 14]);
        std::thread::scope(|s| {
            for _ in 0..jobs.max(1) {
                s.spawn(|| {
                    lower::TEST_HOST_WAVE32.set(Some(true));
                    lower::TEST_HOST_NVIDIA.set(Some(true));
                    lower::TEST_HOST_NATIVE_F16.set(Some(true));
                    let mut v = validator::Validator::load(validator::Validator::default_path().as_deref()).ok();
                    let host = Host::new().ok();
                    let ps = super::super::host::stub_ps();
                    while let Some(path) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let bytes = std::fs::read(path).expect("container");
                        let mut form = |group: bool, early: bool, hoist: bool| {
                            lower::TEST_MESH_GROUP.set(Some(group));
                            super::super::shader::TEST_MESH_EARLY_STORES.set(Some(early));
                            super::super::shader::TEST_MESH_HOIST.set(Some(hoist));
                            super::super::shader::EARLY_STORES_MOVED.set(0);
                            mesh_outcome(super::super::translate(&bytes), &mut v, host.as_ref(), &ps)
                        };
                        let (plain, grouped) = (form(false, true, false), form(true, true, false));
                        let (plain_late, grouped_late) = (form(false, false, false), form(true, false, false));
                        let hoisted = form(true, true, true);
                        let name = path.file_name().unwrap().to_string_lossy().into_owned();
                        let mut c = [0usize; 14];
                        c[0] = 1;
                        let show = |o: &Result<MeshOutcome, String>| match o {
                            Ok(o) => format!(
                                "{:?} valid {} pipeline {}",
                                o.threads,
                                o.valid.as_ref().map_or_else(|e| e.as_str(), |_| "ok"),
                                o.pipeline.as_ref().map_or_else(|e| e.as_str(), |_| "ok"),
                            ),
                            Err(e) => format!("not translated: {e}"),
                        };
                        if let Ok(p) = &plain {
                            c[1] = 1;
                            c[3] = usize::from(p.valid.is_ok());
                            c[5] = usize::from(p.pipeline.is_ok());
                            c[7] = usize::from(plain_late.as_ref().is_ok_and(|l| l.dxil != p.dxil));
                            c[9] = p.moved;
                        }
                        if let Ok(g) = &grouped
                            && g.threads == Some(32)
                        {
                            c[2] = 1;
                            c[4] = usize::from(g.valid.is_ok());
                            c[6] = usize::from(g.pipeline.is_ok());
                            c[8] = usize::from(grouped_late.as_ref().is_ok_and(|l| l.dxil != g.dxil));
                            c[10] = g.moved;
                            if let Ok(h) = &hoisted
                                && h.dxil != g.dxil
                            {
                                c[11] = 1;
                                c[12] = usize::from(h.valid.is_ok());
                                c[13] = usize::from(h.pipeline.is_ok());
                            }
                        }
                        let line = format!(
                            "{name}: plain {}; passes {}; early stores moved plain {} passes {}; hoist {}",
                            show(&plain),
                            show(&grouped),
                            c[9],
                            c[10],
                            if c[11] == 1 { show(&hoisted) } else { "no change".into() },
                        );
                        let worse_than = |a: &Result<MeshOutcome, String>, b: &Result<MeshOutcome, String>| {
                            a.is_ok() && b.is_err()
                                || matches!((a, b), (Ok(p), Ok(g)) if p.valid.is_ok() && g.valid.is_err() || p.pipeline.is_ok() && g.pipeline.is_err())
                        };
                        let worse = worse_than(&plain, &grouped) || worse_than(&grouped, &hoisted);
                        if worse {
                            bad.lock().unwrap().push(line.clone());
                        }
                        lines.lock().unwrap().push(line);
                        let mut all = counts.lock().unwrap();
                        for (a, b) in all.iter_mut().zip(c) {
                            *a += b;
                        }
                    }
                });
            }
        });
        let mut lines = lines.into_inner().unwrap();
        lines.sort();
        for l in &lines {
            eprintln!("{l}");
        }
        let c = counts.into_inner().unwrap();
        eprintln!(
            "{} mesh programs: translated {} with a host thread for each console thread, {} in passes of 32; \
             validated {} / {}; pipelines {} / {}; early stores in {} / {} programs, {} / {} stores moved; \
             the hoist changes {} (validated {}, pipelines {})",
            c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[9], c[10], c[11], c[12], c[13]
        );
        let bad = bad.into_inner().unwrap();
        assert!(bad.is_empty(), "worse in passes:\n{}", bad.join("\n"));
    }

    /// The translator's settings on the host this batch was made for (an RTX 3090: NVIDIA,
    /// 32-lane waves, native 16-bit ops, an f16 conversion that rounds toward zero), every
    /// switch at its default.
    fn rtx_3090_defaults() {
        lower::TEST_HOST_WAVE32.set(Some(true));
        lower::TEST_HOST_NVIDIA.set(Some(true));
        lower::TEST_HOST_NATIVE_F16.set(Some(true));
        lower::set_test_f16_rtz_native(Some(true));
        lower::TEST_F16_SHORT.set(None);
        lower::TEST_MESH_GROUP.set(None);
        super::super::shader::TEST_MESH_HOIST.set(None);
        super::super::shader::TEST_MESH_EARLY_STORES.set(None);
        lower::TEST_FIXED_CONSTANTS.set(None);
        lower::TEST_FLOAT_LITE.set(None);
        lower::TEST_FMAD.set(None);
    }

    /// A switch of the batch flipped from [`rtx_3090_defaults`]: its name, and what sets it
    /// (`false`: the default, `true`: flipped).
    const SWITCH_FORMS: &[(&str, fn(bool))] = &[
        ("CAIPI_MESH_ONE_WAVE=0", |flip| lower::TEST_MESH_GROUP.set(Some(!flip))),
        ("CAIPI_MESH_HOIST=1", |flip| super::super::shader::TEST_MESH_HOIST.set(Some(flip))),
        ("CAIPI_F16_RTZ_NATIVE=0", |flip| {
            lower::set_test_f16_rtz_native(Some(!flip));
        }),
        ("CAIPI_F16_SHORT=0", |flip| lower::TEST_F16_SHORT.set(Some(!flip))),
        ("CAIPI_F16_SHORT=0 without native f16 ops or conversion", |flip| {
            lower::TEST_HOST_NATIVE_F16.set(Some(false));
            lower::set_test_f16_rtz_native(Some(false));
            lower::TEST_F16_SHORT.set(Some(!flip));
        }),
        ("CAIPI_FIXED_CONSTANTS=1", |flip| lower::TEST_FIXED_CONSTANTS.set(Some(flip))),
        ("CAIPI_FLOAT_LITE=1", |flip| lower::TEST_FLOAT_LITE.set(Some(if flip { lower::LITE_ALL } else { 0 }))),
        ("CAIPI_FMAD=1", |flip| lower::TEST_FMAD.set(Some(flip))),
    ];

    /// What each switch of the batch changes in the title's programs: every `*.cdxil` of
    /// `CAIPI_TEST_SHADERS` (`<hash>.<stage>.cdxil`, the title's, not in the tree) translated
    /// with [`rtx_3090_defaults`] and with each of [`SWITCH_FORMS`] flipped; the programs whose
    /// DXIL differs are counted by stage, and validated where `dxil.dll` is. Slow: `--ignored`,
    /// `CAIPI_TEST_JOBS` workers (8); `CAIPI_TEST_FORMS` (comma-separated parts of their names)
    /// picks the forms.
    #[test]
    #[ignore]
    fn title_programs_by_switch() {
        let Some(dir) = std::env::var_os("CAIPI_TEST_SHADERS") else {
            eprintln!("CAIPI_TEST_SHADERS is not set");
            return;
        };
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .expect("CAIPI_TEST_SHADERS")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.to_string_lossy().ends_with(".cdxil"))
            .collect();
        files.sort();
        let stage_of = |p: &std::path::Path| -> String {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            name.rsplit('.').nth(1).unwrap_or("?").to_owned()
        };
        let jobs: usize = std::env::var("CAIPI_TEST_JOBS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        let forms = std::env::var("CAIPI_TEST_FORMS").unwrap_or_default();
        let picked = |name: &str| forms.is_empty() || forms.split(',').any(|f| name.contains(f.trim()));
        let next = std::sync::atomic::AtomicUsize::new(0);
        // (form, stage) -> [programs translated both ways, changed, changed and valid, not valid
        // flipped where valid by default]
        let counts = std::sync::Mutex::new(std::collections::BTreeMap::<(usize, String), [usize; 4]>::new());
        let lines = std::sync::Mutex::new(Vec::<String>::new());
        std::thread::scope(|s| {
            for _ in 0..jobs.max(1) {
                s.spawn(|| {
                    let mut v = validator::Validator::load(validator::Validator::default_path().as_deref()).ok();
                    let mut valid = |dxil: &[u8]| {
                        let mut copy = dxil.to_vec();
                        v.as_mut().is_some_and(|v| v.validate(&mut copy).is_ok())
                    };
                    while let Some(path) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let bytes = std::fs::read(path).expect("container");
                        let stage = stage_of(path);
                        for (n, (name, set)) in SWITCH_FORMS.iter().enumerate() {
                            if !picked(name) {
                                continue;
                            }
                            rtx_3090_defaults();
                            set(false);
                            let base = super::super::translate(&bytes);
                            rtx_3090_defaults();
                            set(true);
                            let flipped = super::super::translate(&bytes);
                            rtx_3090_defaults();
                            let (Ok(base), Ok(flipped)) = (base, flipped) else { continue };
                            let mut c = [1, 0, 0, 0];
                            if base.dxil != flipped.dxil {
                                c[1] = 1;
                                let ok = valid(&flipped.dxil);
                                c[2] = usize::from(ok);
                                if !ok && valid(&base.dxil) {
                                    c[3] = 1;
                                    lines.lock().unwrap().push(format!("{name}: {} validates only by default", path.display()));
                                }
                            }
                            let mut all = counts.lock().unwrap();
                            let e = all.entry((n, stage.clone())).or_default();
                            for (a, b) in e.iter_mut().zip(c) {
                                *a += b;
                            }
                        }
                    }
                });
            }
        });
        for l in lines.into_inner().unwrap() {
            eprintln!("{l}");
        }
        let counts = counts.into_inner().unwrap();
        let mut worse = 0;
        for (n, (name, _)) in SWITCH_FORMS.iter().enumerate().filter(|(_, (name, _))| picked(name)) {
            let by: Vec<String> = counts
                .iter()
                .filter(|((m, _), _)| *m == n)
                .map(|((_, stage), c)| {
                    worse += c[3];
                    format!("{stage} {} of {} ({} valid)", c[1], c[0], c[2])
                })
                .collect();
            eprintln!("{name}: changes {}", by.join(", "));
        }
        assert_eq!(worse, 0, "a switch made a valid program invalid");
    }

    /// [`per_lane_skip`] in a mesh program (the descriptor `s[12:15]`, loaded again in the
    /// region from the table at `s[8:9]`): only compute programs take a skip wave-wide, so each
    /// lane keeps its own descriptor (non-uniform) and the mesh program still translates.
    #[test]
    fn a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(12, 8));
        body.push(s_or_exec(20));
        let handles = mesh_handles_of(&body);
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The control for [`a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform`]:
    /// the same mesh program without the skip makes a uniform handle.
    #[test]
    fn a_descriptor_loaded_once_in_a_mesh_program_is_uniform() {
        let handles = mesh_handles_of(&[]);
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// SMEM `op s[dst..], s[base:base+1], offset` with SGPR `soffset` (125: none).
    const fn smem(op: u8, dst: u8, base: u8, offset: u32, soffset: u8) -> [u32; 2] {
        [0x3D << 26 | (op as u32) << 18 | (dst as u32) << 6 | (base as u32 >> 1), (soffset as u32) << 25 | (offset & 0x1F_FFFF)]
    }
    const S_LOAD_DWORDX4: u8 = 0x02;
    const S_BUFFER_LOAD_DWORD: u8 = 0x08;
    const S_BUFFER_LOAD_DWORDX4: u8 = 0x0A;
    const NO_SOFFSET: u8 = 125;

    /// [`build_cs_full`] (through `emit`) with a constant view at entry 1 of the table: the
    /// translation and how many heap handles it made (the stored-to view's is one).
    fn constants_cs(body: &[u32]) -> (HostShader, usize) {
        let shader = build_cs_full(body, false, [1, 1, 1], false, true, Some((8, ResourceType::Cbv)), |_| {});
        (shader, super::super::shader::HEAP_HANDLES.with(|h| h.take()).len())
    }

    /// The root signature dwords of `s`'s bindings ([`HostShader::root_dwords_bound`]).
    fn root_dwords(s: &HostShader) -> u32 {
        s.root_dwords_bound()
    }

    /// A table's constant view read only at offsets fixed in the code is read through a root
    /// SRV of its own at byte 0: no heap handle (no list word) is made for it.
    #[test]
    fn a_constant_view_read_at_fixed_offsets_is_a_root_srv_of_its_own() {
        // Root SRVs of constant views are CAIPI_DIRECT_CONSTANTS's: with it off they stay lists.
        if !crate::emit::direct_constants_on() {
            return;
        }
        use super::super::{DirectConstant, SLOT_DIRECT_BASE};
        // s[12:15] = entry 1's descriptor; s[16:19] = its bytes 16..32; v0 = s17.
        let mut body = smem(S_LOAD_DWORDX4, 12, 4, 32, NO_SOFFSET).to_vec();
        body.extend(smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 16, NO_SOFFSET));
        body.push(vop1(0x001, 0, sgpr(17)));
        let (shader, handles) = constants_cs(&body);
        assert_eq!(
            shader.direct_constants,
            [DirectConstant { root_slot: SLOT_DIRECT_BASE, table_param: 1, entry: 1, end: 32 }]
        );
        assert!(shader.root_srvs.contains(&SLOT_DIRECT_BASE), "{:?}", shader.root_srvs);
        assert_eq!(handles, 1, "the stored-to view's heap handle alone");
        // Read through the lists, as a replacement's interface has it.
        let (lists, handles) = lower::with_lists(|| constants_cs(&body));
        assert!(lists.direct_constants.is_empty() && !lists.root_srvs.contains(&SLOT_DIRECT_BASE));
        assert_eq!(handles, 2);
        // The quad mask variant too: its root SRVs must not push a pipeline that fit past 64
        // dwords, and its stage cannot fall back to the lists (`caipi-gpu`'s `host::bindings`).
        let (quad, handles) = lower::with_quad_mask(|| constants_cs(&body));
        assert!(quad.direct_constants.is_empty() && !quad.root_srvs.contains(&SLOT_DIRECT_BASE));
        assert_eq!(handles, 2);
    }

    /// A constant view read at an offset the code computes, read as a buffer too, or in a
    /// table the code also reads at a place it computes stays in the lists.
    #[test]
    fn a_constant_view_read_otherwise_stays_in_the_lists() {
        let load = smem(S_LOAD_DWORDX4, 12, 4, 32, NO_SOFFSET);
        // At s0, a root constant.
        let computed = [&load[..], &smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 0, 0), &[vop1(0x001, 0, sgpr(17))]].concat();
        // At 16, and as a buffer (`buffer_load_dword v0, off, s[12:15], 0`).
        let as_buffer = [&load[..], &smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 16, NO_SOFFSET), &mubuf(0x0C, 0, 0, 12, false, 0)].concat();
        // At 16, beside a descriptor of the table at s7 = s0 << 5 (`s_lshl_b32 s7, s0, 5`).
        let picked = [
            &load[..],
            &smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 16, NO_SOFFSET),
            &[0x8000_0000 | 0x1E << 23 | 7 << 16 | 133 << 8],
            &smem(S_LOAD_DWORDX4, 20, 4, 0, 7),
            &smem(S_BUFFER_LOAD_DWORD, 24, 20, 0, NO_SOFFSET),
            &[vop1(0x001, 0, sgpr(24))],
        ]
        .concat();
        for (what, body) in [("computed", computed), ("as a buffer", as_buffer), ("picked", picked)] {
            let (shader, handles) = constants_cs(&body);
            assert!(shader.direct_constants.is_empty(), "{what}: {:?}", shader.direct_constants);
            assert!(!shader.root_srvs.iter().any(|&s| super::super::is_direct_constant_slot(s)), "{what}");
            assert!(handles >= 2, "{what}: the view's heap handle too");
        }
    }

    /// A view read through a root SRV of its own that the code reads otherwise too (here as a
    /// buffer, which [`lower`]'s own search would not have taken) is read through the lists at
    /// the attempt after: the translation stands, with no root SRV of its own.
    #[test]
    fn a_root_srv_view_found_read_otherwise_goes_back_to_the_lists() {
        let mut body = smem(S_LOAD_DWORDX4, 12, 4, 32, NO_SOFFSET).to_vec();
        body.extend(smem(S_BUFFER_LOAD_DWORDX4, 16, 12, 16, NO_SOFFSET));
        body.extend(mubuf(0x0C, 0, 0, 12, false, 0));
        lower::FORCED_DIRECT.set(Some(((1, 1), 32, 1)));
        let (shader, handles) = constants_cs(&body);
        assert_eq!(lower::FORCED_DIRECT.take(), None, "taken");
        assert!(shader.direct_constants.is_empty(), "{:?}", shader.direct_constants);
        assert!(!shader.root_srvs.iter().any(|&s| super::super::is_direct_constant_slot(s)));
        assert!(handles >= 2);
    }

    /// Sixteen constant views, entry 16 read three times and entry 15 twice: a mesh program
    /// reads as many through root SRVs of their own as keep its bindings within 30 dwords,
    /// most read first, then by place; a compute program all sixteen, within 56.
    #[test]
    fn root_srvs_of_constant_views_keep_within_the_stages_budget() {
        // Root SRVs of constant views are CAIPI_DIRECT_CONSTANTS's: with it off they stay lists.
        if !crate::emit::direct_constants_on() {
            return;
        }
        let views = |table: u8| {
            let mut body = Vec::new();
            for entry in 1..=16u32 {
                body.extend(smem(S_LOAD_DWORDX4, 16, table, 32 * entry, NO_SOFFSET));
                for k in 0..entry.saturating_sub(13).max(1) {
                    body.extend(smem(S_BUFFER_LOAD_DWORD, 20 + k as u8, 16, 4 * k, NO_SOFFSET));
                }
            }
            body
        };
        let order = |s: &HostShader| s.direct_constants.iter().map(|d| (d.root_slot, d.entry)).collect::<Vec<_>>();
        let (mesh, _) = mesh_translated(&views(8));
        let kept = mesh.direct_constants.len();
        assert!((3..16).contains(&kept), "{:?}", order(&mesh));
        assert!(root_dwords(&mesh) <= super::super::DIRECT_BUDGET_GRAPHICS, "{} dwords: {:?}", root_dwords(&mesh), order(&mesh));
        let want: Vec<(u8, u32)> =
            [16, 15].into_iter().chain(1..).take(kept).enumerate().map(|(k, e)| (128 + k as u8, e)).collect();
        assert_eq!(order(&mesh), want);
        let compute = build_cs_full(&views(4), false, [1, 1, 1], false, true, None, |_| {});
        assert_eq!(compute.direct_constants.len(), 16, "{:?}", order(&compute));
        assert!(root_dwords(&compute) <= super::super::DIRECT_BUDGET_COMPUTE, "{} dwords", root_dwords(&compute));
    }

    /// The same program translated twice, its constant view through a root SRV of its own
    /// and through the lists, each bound as the host binds it, reads the same dword on the
    /// hardware and on WARP: for loads before, across and past the view's 256-byte rounding,
    /// over views of every size around them. Through the lists: the list's word for entry 1
    /// names heap slot 5, a raw view of the view's size rounded up to 256 bytes (`raw_at`,
    /// zeros past it). Through the root SRV: the bytes `direct_plan` binds, in place or the
    /// view's bytes then zeros. Bound in place, on to the buffer's end, some of them read
    /// other bytes: the test can fail.
    #[test]
    fn a_root_srv_of_a_constant_view_reads_what_the_lists_read() {
        // Root SRVs of constant views are CAIPI_DIRECT_CONSTANTS's: with it off they stay lists.
        if !crate::emit::direct_constants_on() {
            return;
        }
        use super::super::{DirectPlan, DirectSource, direct_plan};
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // The buffer the view's bytes lie in, no dword zero (fixed seed).
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let bytes: Vec<u8> = (0..1 << 16)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x as u8) | 1
            })
            .collect();
        let dword = |b: &[u8], at: u32| u32::from_le_bytes(b[at as usize..at as usize + 4].try_into().unwrap());
        let mut ran = 0;
        let mut head_differs = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            ran += 1;
            for offset in [0u32, 16, 224, 240, 256, 272, 496, 4080] {
                // s[12:15] = entry 1's descriptor; s[16:19] = its 16 bytes at `offset`; v0 = s19.
                let mut body = smem(S_LOAD_DWORDX4, 12, 4, 32, NO_SOFFSET).to_vec();
                body.extend(smem(S_BUFFER_LOAD_DWORDX4, 16, 12, offset, NO_SOFFSET));
                body.push(vop1(0x001, 0, sgpr(19)));
                let (direct, _) = constants_cs(&body);
                let d = *direct.direct_constants.first().expect("read through a root SRV of its own");
                let (lists, _) = lower::with_lists(|| constants_cs(&body));
                assert!(lists.direct_constants.is_empty());
                let read = offset + 12;
                let mut sizes = vec![4, 16, 252, 256, 260, 4096];
                sizes.extend([read, read + 4, d.end, d.end + 4].into_iter().map(|s| s.next_multiple_of(4)));
                for size in sizes {
                    let rounded = size.next_multiple_of(256);
                    let through_lists = Bound {
                        list: vec![0, 5],
                        raw: Some((5, bytes.clone(), rounded)),
                        ..Default::default()
                    };
                    let a = run_bound(&host, &lists, &[[0; 4]], None, &through_lists).unwrap_or_else(|e| panic!("{label}: {e}"))[0];
                    // What the list read: the view's dword, or zeros past its rounding.
                    let want = if read + 4 <= rounded { dword(&bytes, read) } else { 0 };
                    assert_eq!(a, want, "{label}: lists, offset {offset}, size {size}");
                    let bound = match direct_plan(DirectSource::Card, bytes.len() as u64, size, d.end) {
                        DirectPlan::InPlace => bytes.clone(),
                        DirectPlan::Padded { copy, .. } => {
                            let mut b = bytes[..copy as usize].to_vec();
                            b.resize(bytes.len(), 0);
                            b
                        }
                    };
                    let through_root = Bound { root_srvs: vec![(d.root_slot, bound)], ..Default::default() };
                    let b = run_bound(&host, &direct, &[[0; 4]], None, &through_root).unwrap_or_else(|e| panic!("{label}: {e}"))[0];
                    assert_eq!(b, a, "{label}: offset {offset}, size {size}, end {}", d.end);
                    // In place on to the buffer's end.
                    let head = Bound { root_srvs: vec![(d.root_slot, bytes.clone())], ..Default::default() };
                    let h = run_bound(&host, &direct, &[[0; 4]], None, &head).unwrap_or_else(|e| panic!("{label}: {e}"))[0];
                    head_differs += usize::from(h != a);
                }
            }
        }
        assert!(ran > 0, "no SM 6.6 device");
        assert!(head_differs > 0, "the test cannot tell the in-place binding from the list's");
    }

    /// A wave64 program on a wave32 host, in a group of one console wave and of two: each
    /// console wave is two host waves, and such programs go through the forms of their own
    /// (`emit_forms`), so the skip is not taken wave-wide. Each lane keeps its own descriptor
    /// (non-uniform), nothing is asked of the retry, and the program is still translated.
    #[test]
    fn a_wave64_join_split_across_wave32_halves_falls_back_to_non_uniform() {
        for threads in [64, 128] {
            let (handles, widened) = translated(&per_lane_skip64(), threads, true, true);
            assert_eq!(widened, 0, "{threads} threads: {handles:?}");
            assert!(all_non_uniform(&handles), "{threads} threads: {handles:?}");
        }
    }

    /// [`per_lane_skip`] where the skip is not taken wave-wide (the form after the retry
    /// failed): each lane's own descriptor, a non-uniform handle, and still a translation.
    #[test]
    fn a_descriptor_joined_after_a_skip_left_per_lane_falls_back_to_non_uniform() {
        let (handles, widened) = lower::with_split_joins(|| handles_of(&per_lane_skip()));
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The same join after a branch on SCC of a scalar compare: the whole wave goes one way;
    /// uniform, nothing asked.
    #[test]
    fn a_descriptor_joined_after_a_scalar_branch_stays_uniform() {
        let mut body = vec![
            // s_cmp_eq_u32 s0, 0
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            // s_cbranch_scc0 over the load
            0xBF80_0000 | 4 << 16 | 2,
        ];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] with another scalar the region writes (`s12`) read past the join: with
    /// the skip the wave's, every lane holds the wave's `s12` as on the console; uniform.
    #[test]
    fn a_descriptor_joined_beside_another_escaping_scalar_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![s_mov_b32(12, 128), v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_mov_b32(12, 133), s_or_exec(20), vop1(0x001, 0, sgpr(12))]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] taken by `s_cbranch_execnz` (the region runs only when no lane is left
    /// in the mask): wave-wide too, uniform.
    #[test]
    fn a_descriptor_joined_after_an_execnz_skip_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), 0xBF80_0000 | 9 << 16 | 2];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A one-group console compute program of 32 threads (wave32) with two raw buffer views in
    /// its table, at table bytes 0 and 32 (`s4` the table, `s0..s3` root constants): `s[8:11]`
    /// holds the first view's descriptor, then `body` runs. Translated as `emit` does, and
    /// validated where `dxil.dll` is.
    fn build_two_view_cs(body: &[u32]) -> HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        words.push(S_ENDPGM);
        let used = |at: u32| UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: at / 8,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
            ],
            used: vec![used(0), used(8)],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        // (as `emit` translates it, its retries included)
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    /// A device as [`device`] makes it, with the debug layer and GPU-based validation on when
    /// `CAIPI_TEST_GBV` is set: then an error if either cannot be turned on or the device has no
    /// info queue (no debug layer on it), rather than a device without them.
    fn checked_device(warp: bool) -> Result<Host, String> {
        let gbv = std::env::var_os("CAIPI_TEST_GBV").is_some();
        if gbv {
            // SAFETY: a plain D3D12 call with a valid out pointer, before any device is made.
            unsafe {
                let mut debug: Option<ID3D12Debug1> = None;
                D3D12GetDebugInterface(&mut debug)
                    .map_err(|e| format!("CAIPI_TEST_GBV: no debug interface: {}", e.message()))?;
                let d = debug.ok_or("CAIPI_TEST_GBV: no ID3D12Debug1 for GPU-based validation")?;
                d.EnableDebugLayer();
                d.SetEnableGPUBasedValidation(true);
            }
        }
        let host = device(warp)?;
        if gbv {
            host.device
                .cast::<ID3D12InfoQueue>()
                .map_err(|e| format!("CAIPI_TEST_GBV: the device has no info queue: {}", e.message()))?;
        }
        Ok(host)
    }

    /// Forgets the debug layer's stored messages on `host`'s device.
    fn clear_debug_messages(host: &Host) {
        if let Ok(queue) = host.device.cast::<ID3D12InfoQueue>() {
            // SAFETY: a plain call on a live info queue.
            unsafe { queue.ClearStoredMessages() };
        }
    }

    /// The debug layer's stored messages on `host`'s device (none without it), each with its
    /// severity (`D3D12_MESSAGE_SEVERITY`: 0 corruption, 1 error, 2 warning, 3 info, 4 message).
    /// An error if the device has no info queue (no debug layer).
    fn debug_messages(host: &Host) -> Result<Vec<(i32, String)>, String> {
        let queue = host.device.cast::<ID3D12InfoQueue>().map_err(|e| format!("no info queue: {}", e.message()))?;
        let mut out = Vec::new();
        // SAFETY: the message is read into a buffer of the length the queue reports.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = queue.GetMessage(i, None, &mut len);
                let mut buffer = vec![0u64; len.div_ceil(8)];
                let m = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(m), &mut len).is_ok() {
                    let m = &*m;
                    let b = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    out.push((m.Severity.0, String::from_utf8_lossy(b).into_owned()));
                }
            }
        }
        Ok(out)
    }

    /// Runs `shader` (from [`build_two_view_cs`]) as one group of 32 threads on `host`, the
    /// table's first view the raw buffer view of bytes 0..256 of a buffer (heap slot 0), the
    /// second that of bytes 256..512 (slot 1); the table's list (t252) names them. The buffer's
    /// 128 dwords after the run.
    fn run_two_views(host: &Host, shader: &HostShader) -> Result<Vec<u32>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the list's resources
        // outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
            let target = buffer(device, 512, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 512, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            // (the root signature indexes the sampler heap too: one must be bound)
            let samplers: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            for k in 0..2u64 {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 64 * k,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k as usize * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            // the table's list: the descriptor at table byte b is the view at the slot in dword b / 32
            let lists = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            lists.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
            p.cast::<u32>().add(1).write(1);
            lists.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => list.SetComputeRootShaderResourceView(param, lists.GetGPUVirtualAddress()),
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            let mut ud = vec![0u32; dwords];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) | (RootType::Table, 1) => 0,
                    (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                    other => return Err(format!("unexpected user data {other:?}")),
                };
            }
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &target, 0, 512);
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatch did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), 128).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// Lanes 0..7 of a wave of 32 load the table's second descriptor in a region the others
    /// skip (`s_and_saveexec` of `v_cmp_gt_u32 8, v0`, `s_cbranch_execz`), and after the join
    /// every lane stores 1 at byte `4 * (lane + 1)` through `s[8:11]`. On the console the
    /// region's scalar load runs once for the wave, so every lane stores through the second
    /// view. Per backend (hardware, WARP): the view each lane stored through. With
    /// `CAIPI_TEST_GBV` (the debug layer and GPU-based validation) the hardware backend must run
    /// and the debug layer must report no corruption, error or warning; WARP may refuse the
    /// console's wave size.
    #[test]
    fn lanes_that_skipped_a_region_store_through_the_descriptor_it_loaded() {
        let gbv = std::env::var_os("CAIPI_TEST_GBV").is_some();
        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let body = [
            // v_cmp_gt_u32 vcc_lo, 8, v0
            0x7C00_0000 | 0xC4 << 17 | (128 + 8),
            // s_mov_b32 s13, 32
            s_mov_b32(13, 128 + 32),
            // s_and_saveexec_b32 s20, vcc_lo
            0xBE80_0000 | 20 << 16 | 0x3C << 8 | VCC_LO,
            // s_cbranch_execz over the load
            0xBF80_0000 | 8 << 16 | 2,
            // s_load_dwordx4 s[8:11], s[4:5], s13 (the table's second descriptor)
            s_load_dwordx4_at(8, 4, 13)[0],
            s_load_dwordx4_at(8, 4, 13)[1],
            // s_or_b32 exec_lo, exec_lo, s20
            0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            // v_lshlrev_b32 v1, 2, v0; v_add_nc_u32 v1, 4, v1; v_mov_b32 v2, 1
            0x1A << 25 | 1 << 17 | (128 + 2), // (vsrc1 v0: 0 in bits 9..17)
            0x25 << 25 | 1 << 17 | 1 << 9 | (128 + 4),
            vop1(0x001, 2, 128 + 1),
            // buffer_store_dword v2, v1, s[8:11], 0 offen
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 2 << 8 | 1,
        ];
        let shader = build_two_view_cs(&body);
        let mut wrong = Vec::new();
        let mut ran = Vec::new();
        let mut skipped = Vec::new();
        for (backend, warp) in [("hardware", false), ("WARP", true)] {
            let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let host = match checked_device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("{backend}: no device: {e}");
                    skipped.push(format!("{backend}: no device: {e}"));
                    continue;
                }
            };
            // (what the debug layer said of making the device, such as CheckFeatureSupport being
            // superseded under the Agility SDK, is not this program's)
            clear_debug_messages(&host);
            // (WARP's waves are not of 32 lanes: a pipeline that keeps the console's wave of 32
            // is refused there)
            if let Err(e) = host.compute_pipeline(&shader) {
                eprintln!("{backend}: no pipeline: {e}");
                skipped.push(format!("{backend}: no pipeline: {e}"));
                continue;
            }
            let got = run_two_views(&host, &shader);
            let messages = match debug_messages(&host) {
                Ok(messages) => messages,
                Err(e) if gbv => panic!("{backend}: CAIPI_TEST_GBV: {e}"),
                Err(_) => Vec::new(),
            };
            for (severity, m) in messages {
                eprintln!("{backend} debug layer ({severity}): {m}");
                if gbv && severity <= 2 {
                    wrong.push(format!("{backend}: debug layer message of severity {severity}: {m}"));
                }
            }
            ran.push(backend);
            let words = match got {
                Ok(words) => words,
                Err(e) => panic!("{backend}: {e}"),
            };
            let by: Vec<char> = (0..32)
                .map(|lane| match (words[lane + 1], words[64 + lane + 1]) {
                    (0, 1) => 'B',
                    (1, 0) => 'A',
                    (0, 0) => '-',
                    _ => '?',
                })
                .collect();
            let by: String = by.into_iter().collect();
            eprintln!("{backend}: lanes 0..31 stored through {by}");
            if by != "B".repeat(32) {
                wrong.push(format!("{backend}: a lane that skipped the region stored through another view: {by}"));
            }
        }
        if gbv {
            assert!(ran.contains(&"hardware"), "CAIPI_TEST_GBV: the hardware backend did not run ({})", skipped.join("; "));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// MUBUF `buffer_atomic_add` (0x32) or `buffer_atomic_cmpswap` (0x31)
    /// `vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen]`, returning the memory's
    /// value with `glc`.
    const fn buffer_atomic(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, glc: bool) -> [u32; 2] {
        let [w0, w1] = mubuf(op, vdata, vaddr, srsrc, idxen, 0);
        [w0 | (glc as u32) << 14, w1]
    }

    /// A buffer atomic (`op`) through a view picked from the heap, at
    /// element 1 of the slot in root constant 3, or at byte 0 of the
    /// table's raw view (`heap` false): the `dx.op` calls and handles it
    /// emits.
    fn atomic_ops(op: u8, heap: bool) -> Vec<String> {
        // s7 = 0 (the heap's high dword), v5 = 1 (the element), v0 = 7, v1 = 3.
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 129), vop1(0x001, 0, 135), vop1(0x001, 1, 131)];
        let srsrc = if heap {
            body.extend(s_load_dwordx4_at(12, 6, 3));
            12
        } else {
            8
        };
        body.extend(buffer_atomic(op, 0, 5, srsrc, heap, true));
        let (_, ops) = super::super::shader::recording(|| build_cs(&body, heap));
        ops
    }

    fn after<'a>(ops: &'a [String], handle: &str) -> Vec<&'a str> {
        let at = ops.iter().position(|o| o == handle).unwrap_or_else(|| panic!("no {handle} in {ops:?}"));
        ops[at + 1..].iter().map(String::as_str).collect()
    }

    /// An atomic through a view the program picks from the heap is a typed
    /// one at the element where the host's table marks the slot's view as
    /// one of a 32-bit integer format (a typed view on the host, unsigned
    /// or signed as the table says), raw
    /// elsewhere; one through the table's view stays raw alone.
    #[test]
    fn heap_atomics_go_typed_through_integer_views_and_raw_elsewhere() {
        for (op, name) in [(0x32, "atomicBinOp.i32"), (0x31, "atomicCompareExchange.i32")] {
            let ops = atomic_ops(op, true);
            for handle in ["handle 0x100a 0x105", "handle 0x100a 0x104"] {
                let typed = after(&ops, handle);
                assert_eq!(typed.iter().find(|o| o.starts_with("atomic")), Some(&name), "{handle}: {ops:?}");
            }
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 3, "two typed and a raw {name}: {ops:?}");
            assert!(ops.iter().any(|o| o == "handle 0x100b 0x0"), "the raw handle: {ops:?}");

            let ops = atomic_ops(op, false);
            assert!(!ops.iter().any(|o| o.starts_with("handle 0x100a")), "no typed handle: {ops:?}");
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 1, "{ops:?}");
        }
    }

    #[test]
    fn scoped_reachability_witness() {
        let plain: Vec<u32> = Vec::new();
        let skip32 = per_lane_skip();
        let skip64 = per_lane_skip64();
        // `v_mbcnt_lo_u32_b32 v1, -1, 0`: crosses 32-lane halves so wave64>32 on a
        // wave32 host enters split-wave lowering and calls `own_bits::find`.
        let cross_half = [0xD765_0001u32, 193 | (128 << 9)];
        let mut saw_own_positive = false;
        for wave64 in [false, true] {
            let skip = if wave64 { &skip64 } else { &skip32 };
            let bodies: [(&str, &[u32]); 3] = [
                ("plain", &plain),
                ("per_lane_skip", skip),
                ("cross_half", &cross_half),
            ];
            for threads in [32u32, 64, 128] {
                for host_wave32 in [false, true] {
                    for (label, body) in bodies {
                        super::super::own_bits::FIND_HITS.set(0);
                        super::super::alike::FIND_HITS.set(0);
                        lower::rayquery::SYNTHETIC_HITS.set(0);
                        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
                        let _ = build_cs_with(body, false, [threads, 1, 1], wave64, true);
                        lower::TEST_HOST_WAVE32.set(was);

                        let program = NativeProgram {
                            stage: HwStage::Cs,
                            wave64,
                            vgprs: 8,
                            layout: Vec::new(),
                            used: Vec::new(),
                            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [threads, 1, 1] }),
                            code: Vec::new(),
                        };
                        let gate13 = super::super::by_hash::tag13_gate(&program, host_wave32);
                        let own_hits = super::super::own_bits::FIND_HITS.get();
                        let alike_hits = super::super::alike::FIND_HITS.get();
                        let syn_hits = lower::rayquery::SYNTHETIC_HITS.get();
                        assert!(
                            own_hits == 0 || gate13,
                            "own_bits ran without tag 13 gate ({label}, wave64={wave64}, threads={threads}, host32={host_wave32})"
                        );
                        if own_hits > 0 {
                            saw_own_positive = true;
                        }
                        assert_eq!(alike_hits, 0, "alike ran for unlisted shader");
                        assert_eq!(syn_hits, 0, "synthetic ran for unlisted shader");
                    }
                }
            }
        }
        assert!(saw_own_positive, "expected at least one wave64>32 on wave32-host case to run own_bits::find");
    }
}
