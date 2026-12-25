//! CS_ShadowTileBalanceRTCost's tile loop bounded by its own array (`CAIPI_TILE_BALANCE_CLAMP`,
//! the entries of `by_hash::SWITCHED_CODE`).
//!
//! The tests that need the program read it from `CAIPI_TEST_SHADERS`, a folder of the title's
//! containers as `CAIPI_SHADER_SAVE` writes them (`<hash>.<stage>.cdxil`); without it they say
//! so and pass. Containers are the title's: they are not in the tree.

use super::by_hash::{self, SWITCHED_CODE, Switch};
use super::{TEST_TILE_BALANCE_CLAMP, lower};
use crate::dxbc::{Container, FourCC};
use crate::gfx10;
use crate::ir::{self, Reg};
use crate::native::{HwStage, NativeProgram};

const HASH: &str = "7b2c3c1db2298f44";
/// The program's code: its length and FNV-1a, the key of the rule.
const LEN: usize = 11_648;
const FNV: u64 = 0xeb7c_72a6_9ce3_49c3;
/// The title's words the rule writes over: the loop's entry test, and the move that writes
/// v42's 0 again.
const ENTRY_TEST: (usize, u32) = (0x114c, 0x7d88_3b1c);
const SPARE: (usize, u32) = (0x116c, 0x7e54_0320);
/// `v_min_u32 v29, 11, v29`.
const CLAMP: u32 = 0x263a_3a8b;
const S_NOP: u32 = 0xbf80_0000;
const S_ENDPGM: u32 = 0xbf81_0000;
const VCC: [Reg; 2] = [Reg::S(ir::VCC), Reg::S(ir::VCC + 1)];
const EXEC: [Reg; 2] = [Reg::S(ir::EXEC), Reg::S(ir::EXEC + 1)];

/// `f` with the rule on or off on this thread, whatever the switch says.
fn with_clamp<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_TILE_BALANCE_CLAMP.set(self.0);
        }
    }
    let _reset = Reset(TEST_TILE_BALANCE_CLAMP.replace(Some(on)));
    f()
}

/// `f` on this thread as on a host of 32-lane waves or of 64.
fn with_wave32<R>(wave32: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            lower::TEST_HOST_WAVE32.set(self.0);
        }
    }
    let _reset = Reset(lower::TEST_HOST_WAVE32.replace(Some(wave32)));
    f()
}

fn words_to_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn word(code: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(code[at..at + 4].try_into().unwrap())
}

/// The instruction a word is, in SP3 syntax.
fn text(word: u32) -> String {
    gfx10::decode(&words_to_bytes(&[word, S_ENDPGM])).unwrap()[0].text(true)
}

/// The instructions of `code` at `from..to`, a line each: offset and SP3 text.
fn listing(code: &[u8], from: usize, to: usize) -> Vec<String> {
    gfx10::decode(code)
        .unwrap()
        .iter()
        .filter(|i| (from..to).contains(&i.offset))
        .map(|i| format!("{:04x} {}", i.offset, i.text(true)))
        .collect()
}

/// The folder of `CAIPI_TEST_SHADERS`, if set.
fn folder() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("CAIPI_TEST_SHADERS");
    if dir.is_none() {
        eprintln!(
            "CAIPI_TEST_SHADERS is not set: the tests of the title's own program pass without it"
        );
    }
    dir.map(Into::into)
}

/// The program's container and its compute program, if the folder has it.
fn program() -> Option<(Vec<u8>, NativeProgram)> {
    let path = folder()?.join(format!("{HASH}.compute.cdxil"));
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!(
            "{} is not there: the tests of the title's own program pass without it",
            path.display()
        );
        return None;
    };
    let c = Container::parse(&bytes).unwrap();
    let native = crate::native_programs(c.part(FourCC::DXIL).unwrap().data)
        .unwrap()
        .into_iter()
        .find(|p| p.stage == HwStage::Cs)
        .unwrap();
    Some((bytes, native))
}

/// The switch is read as the other translator switches are, on unless `0`/`off`, and the
/// shader cache keys on it.
#[test]
fn the_switch_is_on_unless_off_and_keyed() {
    for (value, on) in [
        (None, true),
        (Some("1"), true),
        (Some("on"), true),
        (Some("x"), true),
        (Some("0"), false),
        (Some(" OFF "), false),
    ] {
        assert_eq!(super::parse_bool_switch(value, true), on, "{value:?}");
    }
    assert!(crate::SWITCHES.contains(&"CAIPI_TILE_BALANCE_CLAMP"));
    assert!(crate::SWITCHES.is_sorted(), "{:?}", crate::SWITCHES);
    assert!(with_clamp(true, super::tile_balance_clamp));
    assert!(!with_clamp(false, super::tile_balance_clamp));
}

/// The rule is two words of the program, each where the comment says, on every host.
#[test]
fn the_rule_is_two_words_of_the_program() {
    let rules: Vec<&(Switch, by_hash::Code)> = SWITCHED_CODE
        .iter()
        .filter(|(_, r)| r.len == LEN && r.fnv == FNV)
        .collect();
    assert_eq!(rules.len(), 2);
    for (switch, rule) in &rules {
        assert_eq!(*switch, Switch::TileBalanceClamp);
        assert!(rule.every_host);
        assert_eq!(rule.to - rule.from, 4 * rule.words.len());
    }
    assert_eq!(
        (rules[0].1.from, rules[0].1.words),
        (ENTRY_TEST.0, &[CLAMP][..])
    );
    assert_eq!(
        (rules[1].1.from, rules[1].1.words),
        (SPARE.0, &[ENTRY_TEST.1][..])
    );
    // the bound, the title's entry test (moved), and the move it takes the place of
    assert_eq!(text(CLAMP), "v_min_u32 v29, 11, v29");
    assert_eq!(text(ENTRY_TEST.1), "v_cmp_gt_u32 vcc, v28, v29");
    assert_eq!(text(SPARE.1), "v_mov_b32 v42, v32");
}

/// Code that is not the program's, to the byte, is left as it is: here code of the program's
/// length with the title's words in both places, with the switch on.
#[test]
fn other_code_is_left_as_it_is() {
    let mut words = vec![S_NOP; LEN / 4];
    *words.last_mut().unwrap() = S_ENDPGM;
    words[ENTRY_TEST.0 / 4] = ENTRY_TEST.1;
    words[SPARE.0 / 4] = SPARE.1;
    for wave32 in [false, true] {
        let mut code = words_to_bytes(&words);
        with_wave32(wave32, || {
            with_clamp(true, || by_hash::replace_code(&mut code))
        });
        assert_eq!(code, words_to_bytes(&words), "wave32 {wave32}");
    }
}

/// The title's code where the rule's reasoning reads it (the entry's comment in
/// `by_hash/switched_code.rs`), and what the rule makes of it: the two words, with the switch
/// on only; a copy of the code with any other byte changed is left as it is.
#[test]
fn the_program_is_bounded_with_the_switch_on_only() {
    let Some((_, native)) = program() else { return };
    assert_eq!(
        (native.stage, native.wave64, native.code.len()),
        (HwStage::Cs, true, LEN)
    );
    assert_eq!(by_hash::code_key(&native.code), FNV);
    assert_eq!(
        (
            word(&native.code, ENTRY_TEST.0),
            word(&native.code, SPARE.0)
        ),
        (ENTRY_TEST.1, SPARE.1)
    );

    let title = [
        "1118 v_mov_b32 v32, 0",
        "111c v_min_u32 v28, v28, v27 src1_sel:WORD_0",
        "1124 v_log_f32 v27, v39",
        "1128 v_max_u32 v29, v29, v50",
        "112c v_mov_b32 v42, v32",
        "1130 v_mov_b32 v39, v32",
        "1134 v_lshl_or_b32 v48, v29, 16, v28",
        "113c v_cmpx_ne_u32 exec, -1, v48",
        "1140 s_cbranch_execz label_2C20",
        "1144 v_cvt_f32_u32 v32, v0",
        "1148 v_cvt_f32_u32 v39, v1",
        "114c v_cmp_gt_u32 vcc, v28, v29",
        "1150 v_cmp_le_f32 s[2:3], s40, v32",
        "1158 v_cmp_le_f32 s[0:1], s41, v39",
        "1160 v_mov_b32 v32, 0",
        "1164 s_or_b64 s[0:1], s[2:3], s[0:1]",
        "1168 v_mov_b32 v39, v32",
        "116c v_mov_b32 v42, v32",
        "1170 s_or_b64 s[0:1], s[0:1], vcc",
        "1174 s_xor_b64 s[0:1], s[0:1], -1",
        "1178 s_and_saveexec_b64 s[54:55], s[0:1]",
    ];
    assert_eq!(listing(&native.code, 0x1118, 0x117c), title);
    // the loop: entry i read, then i += 1 and the lanes with i > hi leave
    assert_eq!(
        listing(&native.code, 0x14e4, 0x14e8),
        ["14e4 v_movrels_b32 v56, v11"]
    );
    assert_eq!(
        listing(&native.code, 0x2c0c, 0x2c20),
        [
            "2c0c v_add_nc_u32 v28, 1, v28",
            "2c10 s_mov_b64 s[0:1], exec",
            "2c14 v_cmpx_gt_u32 exec, v28, v29",
            "2c18 s_andn2_b64 s[50:51], s[50:51], exec",
            "2c1c s_cbranch_scc1 label_14C0",
        ]
    );

    // with the switch off the code is the title's
    assert_eq!(with_clamp(false, || native.patched_code()), native.code);
    // with it on, the two words and no other
    let bounded = with_clamp(true, || native.patched_code());
    let changed: Vec<usize> = (0..LEN)
        .step_by(4)
        .filter(|&at| word(&bounded, at) != word(&native.code, at))
        .collect();
    assert_eq!(changed, [ENTRY_TEST.0, SPARE.0]);
    let mut want: Vec<String> = title.iter().map(|s| (*s).to_owned()).collect();
    want[11] = "114c v_min_u32 v29, 11, v29".into();
    want[17] = "116c v_cmp_gt_u32 vcc, v28, v29".into();
    assert_eq!(listing(&bounded, 0x1118, 0x117c), want);
    // any other byte changed, here the payload of the `s_nop` at 0x14c4: left as it is
    let mut other = native.clone();
    assert_eq!(word(&other.code, 0x14c4), S_NOP);
    other.code[0x14c4] = 1;
    assert_eq!(with_clamp(true, || other.patched_code()), other.code);
}

/// What the rule relies on, read from the title's code: no way into the stretch but from its
/// top (0x1118), v42 left alone where the spare move stood, nothing between the two places
/// that the moved compare could see differently, and the loop's own test the only read of the
/// bounded v29.
#[test]
fn what_the_rule_relies_on_holds_in_the_program() {
    let Some((_, native)) = program() else { return };
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let insts: Vec<&ir::Inst> = p.blocks.iter().flat_map(|b| &b.insts).collect();
    let at = |from: usize, to: usize| {
        insts
            .iter()
            .copied()
            .filter(move |i| (from..to).contains(&i.machine.offset))
    };
    let reads = |i: &ir::Inst, r: Reg| i.read(r).is_some();
    let writes = |i: &ir::Inst, r: Reg| i.write(r).is_some();

    // entered only from its top: every block that starts inside 0x1118..0x2c20 (the stretch
    // and the loop, up to its exit) is reached from blocks inside it. (The code from 0x2c20 on
    // is reached from elsewhere too, 0x2c70 from 0x970, but reads no v29 before 0x2c7c.)
    let first = p
        .blocks
        .iter()
        .filter(|b| b.offset <= 0x1118)
        .map(|b| b.offset)
        .max()
        .unwrap();
    for b in p
        .blocks
        .iter()
        .filter(|b| (0x1119..0x2c20).contains(&b.offset))
    {
        for &q in &b.preds {
            let from = p.blocks[q].offset;
            assert!(
                (first..0x2c20).contains(&from),
                "block {:#x} entered from {from:#x}",
                b.offset
            );
        }
    }
    // v32 is 0 where 0x112c copies it into v42, and v42 keeps that 0 to 0x116c
    assert!(at(0x111c, 0x112c).all(|i| !writes(i, Reg::V(32))));
    assert!(at(0x1130, 0x116c).all(|i| !reads(i, Reg::V(42)) && !writes(i, Reg::V(42))));
    // EXEC at 0x116c is a part of EXEC at 0x112c: only the `v_cmpx` at 0x113c writes it
    let exec: Vec<usize> = at(0x1130, 0x116c)
        .filter(|i| EXEC.iter().any(|&r| writes(i, r)))
        .map(|i| i.machine.offset)
        .collect();
    assert_eq!(exec, [0x113c]);
    // between the two places: no read of v29, no write of v28 or EXEC, VCC untouched
    for i in at(0x1150, 0x116c) {
        let o = i.machine.offset;
        assert!(!reads(i, Reg::V(29)) && !writes(i, Reg::V(28)), "{o:#x}");
        assert!(EXEC.iter().all(|&r| !writes(i, r)), "{o:#x}");
        assert!(VCC.iter().all(|&r| !reads(i, r) && !writes(i, r)), "{o:#x}");
    }
    // the compare's VCC is read first at 0x1170
    let vcc = at(0x1170, 0x1174).next().unwrap();
    assert!(VCC.iter().all(|&r| reads(vcc, r)));
    // after the compare, until 0x2c7c writes it again, v29 is read by the loop's test, and by
    // the entry read at 0x14e4 only as entry 18 (v11 + i), past the array: the IR counts
    // every register an M0-relative read may name
    let v29: Vec<usize> = at(0x1170, 0x2c7c)
        .filter(|i| reads(i, Reg::V(29)))
        .map(|i| i.machine.offset)
        .collect();
    assert_eq!(v29, [0x14e4, 0x2c14]);
    assert_eq!(at(0x14e4, 0x14e8).next().unwrap().name(), "v_movrels_b32");
    assert!(at(0x1170, 0x2c7c).all(|i| !writes(i, Reg::V(29))));
    // and i (v28) changes in the loop by its i += 1 alone, so a lane goes round at most
    // min(hi, 11) - lo + 1 times
    let v28: Vec<usize> = at(0x1170, 0x2c20)
        .filter(|i| writes(i, Reg::V(28)))
        .map(|i| i.machine.offset)
        .collect();
    assert_eq!(v28, [0x2c0c]);
    let again: Vec<&ir::Inst> = at(0x2c7c, 0x2c80).collect();
    assert!(!again.is_empty() && again.iter().all(|i| writes(i, Reg::V(29))));
}

/// The program translates with the rule on and off, on hosts of both wave widths, to
/// different DXIL that validates; its cache key differs by the rule.
#[test]
fn the_program_translates_both_ways() {
    let Some((container, _)) = program() else {
        return;
    };
    let mut validator =
        super::validator::Validator::load(super::validator::Validator::default_path().as_deref());
    if let Err(e) = &validator {
        eprintln!("no DXIL validator ({e}): the translations are not validated");
    }
    for wave32 in [false, true] {
        let [on, off] = [true, false].map(|clamp| {
            with_wave32(wave32, || {
                with_clamp(clamp, || {
                    (super::translate(&container), super::rules_for(&container))
                })
            })
        });
        let (on, on_key) = (
            on.0.unwrap_or_else(|e| panic!("wave32 {wave32}, bounded: {e}")),
            on.1,
        );
        let (off, off_key) = (
            off.0
                .unwrap_or_else(|e| panic!("wave32 {wave32}, as it was: {e}")),
            off.1,
        );
        assert_ne!(on.dxil, off.dxil, "wave32 {wave32}");
        assert_ne!(on_key, off_key, "wave32 {wave32}");
        if let Ok(v) = &mut validator {
            for (name, shader) in [("bounded", &on), ("as it was", &off)] {
                let mut dxil = shader.dxil.clone();
                v.validate(&mut dxil)
                    .unwrap_or_else(|e| panic!("wave32 {wave32}, {name}: {e}"));
            }
        }
    }
}

/// Every other program of the folder translates to the same bytes, with the same cache key,
/// with the rule on and off.
#[test]
fn other_programs_translate_the_same() {
    let Some(dir) = folder() else { return };
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".cdxil") && !p.to_string_lossy().contains(HASH))
        .collect();
    paths.sort();
    for path in &paths {
        let bytes = std::fs::read(path).unwrap();
        let [on, off] = [true, false].map(|clamp| {
            with_clamp(clamp, || {
                (
                    super::translate(&bytes).map(|s| s.dxil),
                    super::rules_for(&bytes),
                )
            })
        });
        assert!(on == off, "{}: differs with the rule on", path.display());
    }
    eprintln!("{} other programs the same", paths.len());
}
