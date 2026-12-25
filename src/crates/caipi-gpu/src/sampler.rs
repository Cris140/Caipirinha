//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use windows::Win32::Graphics::Direct3D12::*;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    /// What [`UpscalerBias`] takes of the secondary bias; 0: `bias` alone.
    second: f32,
    border: [f32; 4],
    /// Word 0, the flags.
    flags: u32,
}

/// Flag bit 4: the LOD bias is added after the LOD is clamped to the
/// minimum and maximum, not before.
const BIAS_AFTER_CLAMP: u32 = 1 << 4;
/// Flag bits that change the image and have no host equivalent: texel
/// coordinates (0), the two coordinate truncations (1, 2) and no cube
/// wrapping at the edges (5). They are logged, once per value.
const UNMATCHED_FLAGS: u32 = 1 | 1 << 1 | 1 << 2 | 1 << 5;

impl Fields {
    /// `follow`: the console's words the host can follow are followed
    /// (`CAIPI_SAMPLER_MODES`): the address modes 6 to 8 take
    /// the nearest host mode, the bias is kept in the host's range and flag
    /// bit 4 (the bias after the clamp) moves the LOD bounds. Off, the
    /// description is the old one, the words passed as they come.
    /// `point_mip`: an anisotropic sampler keeps the console's point mips or
    /// none ([`aniso_point_mip`]).
    fn host(&self, follow: bool, point_mip: bool) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            // Anisotropic with linear mips (0x55), the one the host always
            // has; with point mips (0x54) where the console asks for point
            // mips or none, with `point_mip`.
            0x54 | u32::from(self.mip == 2 || !point_mip)
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        // Without a mip filter the console samples mip 0 only.
        let (mut min_lod, mut max_lod) = (self.min_lod, if self.mip == 0 { self.min_lod } else { self.max_lod });
        let mut bias = self.bias;
        if follow {
            bias = if bias.is_nan() { 0.0 } else { bias.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX) };
            min_lod = finite_lod(min_lod, 0.0);
            max_lod = finite_lod(max_lod, min_lod).max(min_lod);
            // clamp(x, a, b) + c = clamp(x + c, a + c, b + c): the bias added
            // after the clamp is the host's bias with both bounds moved by it.
            if self.flags & BIAS_AFTER_CLAMP != 0 {
                (min_lod, max_lod) = (finite_lod(min_lod + bias, min_lod), finite_lod(max_lod + bias, max_lod));
            }
        }
        // After the bounds: flag bit 4 is taken to speak of the first bias alone.
        if self.second != 0.0 {
            let first = if bias.is_finite() { bias } else { 0.0 };
            bias = (first + self.second).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
        }
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: address_mode(self.address[0], follow),
            AddressV: address_mode(self.address[1], follow),
            AddressW: address_mode(self.address[2], follow),
            MipLODBias: bias,
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.compare.max(1) as i32),
            BorderColor: self.border,
            MinLOD: min_lod,
            MaxLOD: max_lod,
        }
    }
}

/// A console address mode as a host one. The shared modes 1 to 5 are the
/// host's. With `follow`, the modes only the console has take the nearest
/// host mode: 6 (half border) the border, 7 (mirror once, then border) and
/// 8 (mirror once, then half border) mirror once (the closest, not equal:
/// the filtered edge texel differs), and anything else is `CLAMP`, never a
/// value the host does not define. Off, the mode is passed as it comes.
fn address_mode(mode: u32, follow: bool) -> D3D12_TEXTURE_ADDRESS_MODE {
    if !follow {
        return D3D12_TEXTURE_ADDRESS_MODE(mode as i32);
    }
    match mode {
        1..=5 => D3D12_TEXTURE_ADDRESS_MODE(mode as i32),
        6 => D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        7 | 8 => D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
        _ => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
    }
}

/// An LOD bound the host takes: `fallback` for `NaN`, infinities clamped.
fn finite_lod(value: f32, fallback: f32) -> f32 {
    if value.is_nan() { fallback } else { value.clamp(-f32::MAX, f32::MAX) }
}

/// `CAIPI_SAMPLER_MODES`, on unless `0`/`off`: read once.
fn follow_words() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("CAIPI_SAMPLER_MODES")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("sampler: console sampler words passed as they come (CAIPI_SAMPLER_MODES=0)");
        }
        !off
    })
}

/// `CAIPI_SECONDARY_MIP_BIAS` (`off` unless asked): what becomes of the bias the
/// title sets for its upscaler, the second LOD bias of its samplers (word 12).
///
/// The title leaves the first bias (word 11) at 0 and writes
/// `log2(render / output) - 1` into word 12 of its material samplers, whichever
/// the upscaler, and makes them again when the render scale changes; the
/// samplers of its post-processing carry 0. Without it, materials are sampled
/// for the render size and look soft once upscaled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpscalerBias {
    /// Word 12 as the title gives it: one level sharper than the output size
    /// alone calls for.
    Sharp,
    /// One level softer and never above 0, the level the output size calls
    /// for: fine repeating textures (gratings, fabric) shimmer less.
    Soft,
    /// Word 12 ignored, as before.
    Off,
}

impl UpscalerBias {
    /// The mode a value names, on and off words included; `None`: no mode.
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "sharp" | "1" | "on" | "true" | "yes" => Some(Self::Sharp),
            "soft" => Some(Self::Soft),
            "" | "off" | "0" | "false" | "no" => Some(Self::Off),
            _ => None,
        }
    }

    /// What this mode makes of word 12, within the console field's signed 1.4
    /// range. Only a negative value is the upscaler's: a positive one is a
    /// sampler's own blur, and is taken whole unless off.
    fn of(self, secondary: f32) -> f32 {
        let given = if secondary.is_finite() { secondary } else { 0.0 };
        let taken = match self {
            Self::Off => return 0.0,
            // Before the clamp, so that Ultra Performance (-2.585) gives
            // log2(1/3) and not -1.
            Self::Soft if given < 0.0 => (given + 1.0).min(0.0),
            Self::Sharp | Self::Soft => given,
        };
        taken.clamp(-2.0, 31.0 / 16.0)
    }
}

/// `CAIPI_SECONDARY_MIP_BIAS`, read once.
fn upscaler_bias() -> UpscalerBias {
    static MODE: std::sync::OnceLock<UpscalerBias> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("CAIPI_SECONDARY_MIP_BIAS").unwrap_or_default();
        let mode = UpscalerBias::parse(&value).unwrap_or_else(|| {
            tracing::warn!("CAIPI_SECONDARY_MIP_BIAS: {value:?} is none of sharp, soft and off, read as off");
            UpscalerBias::Off
        });
        tracing::info!(?mode, "sampler: the title's upscaler LOD bias (CAIPI_SECONDARY_MIP_BIAS)");
        mode
    })
}

/// Says each distinct word 12 the title gives once, with what is made of it:
/// a change of the render scale brings a new one.
fn note_secondary(words: &[u32; 27], mode: UpscalerBias, desc: &D3D12_SAMPLER_DESC) {
    const MOST: usize = 32;
    static SEEN: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
    let secondary = f32::from_bits(words[12]);
    if secondary == 0.0 {
        return;
    }
    let mut seen = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.len() < MOST && !seen.contains(&words[12]) {
        seen.push(words[12]);
        tracing::info!(
            first = f32::from_bits(words[11]),
            secondary,
            ?mode,
            result = desc.MipLODBias,
            "sampler: the title gave a secondary LOD bias (word 12)"
        );
    }
}

/// `CAIPI_ANISO_16` (off unless `1`/`on`): the samplers the title makes while it
/// runs filter at 16x where it asked for less ([`ratio`]). Not the static
/// samplers its shaders name: those are part of the root signatures, and with
/// them of the pipelines' names. Read once.
fn aniso_16() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = caipi_core::switch::on("CAIPI_ANISO_16");
        if on {
            tracing::info!("sampler: the title's own samplers filter anisotropically at 16x, not its static ones (CAIPI_ANISO_16)");
        }
        on
    })
}

/// The anisotropy of a sampler of `words` made as `desc`, at 16x: 16 for every
/// one that filters anisotropically, with linear mips (0x55) or point ones
/// (0x54, [`aniso_point_mip`]). The others keep theirs: point, linear,
/// comparison, minimum and maximum ones, and an anisotropic point sampler with
/// one tap, which reads one texel on the console.
fn ratio(words: &[u32; 27], desc: &D3D12_SAMPLER_DESC) -> u32 {
    let one_tap = words[1] == 2 && words[2] == 2 && words[13] <= 1;
    if matches!(desc.Filter.0, 0x54 | 0x55) && !one_tap { 16 } else { desc.MaxAnisotropy }
}

/// `CAIPI_ANISO_POINT_MIP` (off unless `1`/`on`) and the host device
/// filters anisotropically with point mips
/// (`D3D12_OPTIONS19::AnisoFilterWithPointMipSupported`; older runtimes do
/// not know the query, which means no): read and asked once. Off, every
/// anisotropic sampler takes linear mips, as before.
pub(crate) fn aniso_point_mip(device: &ID3D12Device) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if !caipi_core::switch::on("CAIPI_ANISO_POINT_MIP") {
            return false;
        }
        let supported = query_aniso_point_mip(device);
        if supported {
            tracing::info!("sampler: anisotropic samplers keep the console's point mips (CAIPI_ANISO_POINT_MIP)");
        } else {
            tracing::info!(
                "sampler: the host device has no anisotropic filter with point mips, linear mips kept \
                 (CAIPI_ANISO_POINT_MIP)"
            );
        }
        supported
    })
}

/// The device's `D3D12_OPTIONS19::AnisoFilterWithPointMipSupported`.
fn query_aniso_point_mip(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    // SAFETY: writes `options` of the given size; a runtime that does not
    // know the query fails it.
    unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS19, (&raw mut options).cast(), size_of_val(&options) as u32)
    }
    .is_ok()
        && options.AnisoFilterWithPointMipSupported.as_bool()
}

/// Says, once per value, what of a description the host does not follow:
/// the address modes 6 to 8 and the flag bits it cannot match.
fn report(words: &[u32; 27]) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static MODES: AtomicU32 = AtomicU32::new(0);
    static FLAGS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
    for (axis, &mode) in words[6..9].iter().enumerate() {
        if (6..=8).contains(&mode) && MODES.fetch_or(1 << mode, Ordering::Relaxed) & (1 << mode) == 0 {
            tracing::info!(mode, axis, "console sampler address mode with no host equivalent, nearest host mode used");
        }
    }
    let flags = words[0] & (UNMATCHED_FLAGS | BIAS_AFTER_CLAMP);
    if flags != 0 {
        let mut seen = FLAGS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !seen.contains(&flags) {
            seen.push(flags);
            tracing::info!(flags = format_args!("{flags:#x}"), "console sampler flags the host cannot match (bit 4 is emulated)");
        }
    }
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
/// `point_mip`: as [`aniso_point_mip`] says.
pub(crate) fn console(words: &[u32; 27], point_mip: bool) -> D3D12_SAMPLER_DESC {
    let follow = follow_words();
    if follow {
        report(words);
    }
    let mode = upscaler_bias();
    let mut desc = console_biased(words, follow, point_mip, mode);
    note_secondary(words, mode, &desc);
    if aniso_16() {
        desc.MaxAnisotropy = ratio(words, &desc);
    }
    if point_mip && desc.Filter.0 & 0x7F == 0x54 {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::info!(
                filter = format_args!("{:#x}", desc.Filter.0),
                "sampler: the title's first anisotropic sampler with point mips (CAIPI_ANISO_POINT_MIP)"
            );
        }
    }
    desc
}

/// [`console`] without the switches.
#[cfg(test)]
fn console_with(words: &[u32; 27], follow: bool, point_mip: bool) -> D3D12_SAMPLER_DESC {
    console_biased(words, follow, point_mip, UpscalerBias::Off)
}

fn console_biased(words: &[u32; 27], follow: bool, point_mip: bool, mode: UpscalerBias) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    Fields {
        flags: words[0],
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: f(11),
        second: mode.of(f(12)),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host(follow, point_mip)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three address modes only the console has take the nearest host
    /// mode; values the host does not define are `CLAMP`; off, as they come.
    #[test]
    fn console_only_address_modes_take_the_nearest_host_mode() {
        let mut w = [0u32; 27];
        w[6..9].copy_from_slice(&[6, 7, 8]);
        let d = console_with(&w, true, false);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [D3D12_TEXTURE_ADDRESS_MODE_BORDER, D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE, D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE]
        );
        let d = console_with(&w, false, false);
        assert_eq!([d.AddressU.0, d.AddressV.0, d.AddressW.0], [6, 7, 8]);
        w[6..9].copy_from_slice(&[9, 0, 5]);
        let d = console_with(&w, true, false);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [D3D12_TEXTURE_ADDRESS_MODE_CLAMP, D3D12_TEXTURE_ADDRESS_MODE_CLAMP, D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE]
        );
    }

    /// The bias stays in the host's range; `NaN` is none.
    #[test]
    fn bias_stays_in_host_bounds() {
        let mut w = [0u32; 27];
        w[3] = 2;
        w[10] = 8.0f32.to_bits();
        w[11] = 24.0f32.to_bits();
        assert_eq!(console_with(&w, true, false).MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(console_with(&w, false, false).MipLODBias, 24.0);
        w[11] = f32::NAN.to_bits();
        assert_eq!(console_with(&w, true, false).MipLODBias, 0.0);
        w[10] = f32::INFINITY.to_bits();
        w[11] = 0;
        assert_eq!(console_with(&w, true, false).MaxLOD, f32::MAX);
    }

    /// Flag bit 4 adds the bias after the LOD clamp: the host's bias stays
    /// and both bounds move by it. The other bits change nothing.
    #[test]
    fn flag_bit_four_moves_the_lod_bounds_by_the_bias() {
        let mut w = [0u32; 27];
        w[3] = 2; // linear mips
        w[9] = 1.0f32.to_bits();
        w[10] = 6.0f32.to_bits();
        w[11] = 0.5f32.to_bits();
        let plain = console_with(&w, true, false);
        assert_eq!((plain.MinLOD, plain.MaxLOD, plain.MipLODBias), (1.0, 6.0, 0.5));
        w[0] = BIAS_AFTER_CLAMP;
        let d = console_with(&w, true, false);
        assert_eq!((d.MinLOD, d.MaxLOD, d.MipLODBias), (1.5, 6.5, 0.5));
        let d = console_with(&w, false, false);
        assert_eq!((d.MinLOD, d.MaxLOD), (1.0, 6.0));
        // Without a mip filter the one LOD moves too.
        w[3] = 0;
        let d = console_with(&w, true, false);
        assert_eq!((d.MinLOD, d.MaxLOD), (1.5, 1.5));
        w[3] = 2;
        w[11] = (-2.0f32).to_bits();
        let d = console_with(&w, true, false);
        assert_eq!((d.MinLOD, d.MaxLOD, d.MipLODBias), (-1.0, 4.0, -2.0));
        for bit in [0, 1, 2, 3, 5, 8] {
            w[0] = 1 << bit;
            assert_eq!(format!("{:?}", console_with(&w, true, false)), format!("{:?}", { let mut v = w; v[0] = 0; console_with(&v, true, false) }), "bit {bit}");
        }
    }

    const MODES: [UpscalerBias; 3] = [UpscalerBias::Sharp, UpscalerBias::Soft, UpscalerBias::Off];

    /// Sharp adds word 12 to word 11, soft one level less of it, and off keeps
    /// word 11 alone, to the bit.
    #[test]
    fn the_second_bias_adds_to_the_first_as_the_mode_says() {
        let mut w = [0u32; 27];
        w[10] = 8.0f32.to_bits();
        for (first, second, sharp, soft, off) in [
            (0.0f32, -1.5f32, -1.5f32, -0.5f32, 0.0f32),
            (-0.25, -2.0, -2.25, -1.25, -0.25),
            (-0.0, -0.0, -0.0, -0.0, -0.0),
            // A positive one is not the upscaler's.
            (1.0, 3.0, 2.9375, 2.9375, 1.0),
            (f32::NAN, -4.0, -2.0, -2.0, 0.0),
            (0.5, f32::INFINITY, 0.5, 0.5, 0.5),
            (-15.0, -2.0, D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MIN, -15.0),
        ] {
            (w[11], w[12]) = (first.to_bits(), second.to_bits());
            for (mode, expected) in MODES.into_iter().zip([sharp, soft, off]) {
                let bias = console_biased(&w, true, false, mode).MipLODBias;
                assert_eq!(bias.to_bits(), expected.to_bits(), "{mode:?} {first} {second}: {bias}");
            }
        }
    }

    /// The bias at each upscaler mode, from the word 12 the title writes there.
    #[test]
    fn each_mode_follows_the_render_scale() {
        for (scale, sharp, soft) in [
            (1.0f32, -1.0f32, 0.0f32),
            (2.0 / 3.0, -1.585, -0.585),
            (0.5, -2.0, -1.0),
            (1.0 / 3.0, -2.0, -1.585), // the end of the console's field
        ] {
            for (mode, expected) in MODES.into_iter().zip([sharp, soft, 0.0]) {
                let bias = mode.of(scale.log2() - 1.0);
                assert!((bias - expected).abs() < 1e-3, "{mode:?} at {scale}: {bias}");
            }
        }
    }

    /// Flag bit 4 moves the LOD bounds by the first bias alone.
    #[test]
    fn the_second_bias_leaves_the_lod_bounds() {
        let mut w = [0u32; 27];
        w[0] = BIAS_AFTER_CLAMP;
        w[3] = 2;
        (w[9], w[10]) = (1.0f32.to_bits(), 6.0f32.to_bits());
        (w[11], w[12]) = (0.5f32.to_bits(), (-1.5f32).to_bits());
        let d = console_biased(&w, true, false, UpscalerBias::Sharp);
        assert_eq!((d.MinLOD, d.MaxLOD, d.MipLODBias), (1.5, 6.5, -1.0));
    }

    #[test]
    fn the_bias_switch_takes_its_modes_and_the_on_and_off_words() {
        for (words, mode) in [
            (&["sharp", " Sharp ", "1", "on"][..], Some(UpscalerBias::Sharp)),
            (&["soft", "SOFT\r"][..], Some(UpscalerBias::Soft)),
            (&["off", "0", "", " no "][..], Some(UpscalerBias::Off)),
            (&["2", "-0.5", "auto", "softer"][..], None),
        ] {
            for word in words {
                assert_eq!(UpscalerBias::parse(word), mode, "{word:?}");
            }
        }
    }

    /// 16x for what filters anisotropically, with either mip filter, and for
    /// nothing else.
    #[test]
    fn sixteen_taps_reach_both_anisotropic_filters_alone() {
        fn ratio_of((mag, min, mip): (u32, u32, u32), own: u32, change: impl FnOnce(&mut [u32; 27])) -> u32 {
            let mut w = [0u32; 27];
            (w[1], w[2], w[3], w[13]) = (mag, min, mip, own);
            change(&mut w);
            ratio(&w, &console_with(&w, true, true))
        }
        for own in [1, 2, 4, 8, 16] {
            assert_eq!(ratio_of((3, 3, 2), own, |_| ()), 16, "linear mips, {own}");
            assert_eq!(ratio_of((3, 3, 1), own, |_| ()), 16, "point mips, {own}");
        }
        assert_eq!(ratio_of((1, 1, 2), 4, |_| ()), 1, "trilinear");
        assert_eq!(ratio_of((0, 0, 1), 4, |_| ()), 1, "point");
        assert_eq!(ratio_of((2, 2, 1), 1, |_| ()), 1, "anisotropic point with one tap");
        assert_eq!(ratio_of((3, 3, 2), 4, |w| w[16] = 4), 4, "comparison");
        assert_eq!(ratio_of((3, 3, 2), 4, |w| w[5] = 1), 4, "minimum");
        assert_eq!(ratio_of((3, 3, 2), 4, |w| w[5] = 2), 4, "maximum");
    }

    /// Off, the description is the old one for ordinary words.
    #[test]
    fn ordinary_words_are_the_same_either_way() {
        let mut w = [0u32; 27];
        w[1] = 1;
        w[2] = 1;
        w[3] = 2;
        w[6..9].copy_from_slice(&[1, 3, 4]);
        w[10] = 13.0f32.to_bits();
        w[11] = (-0.5f32).to_bits();
        w[13] = 8;
        w[16] = 4;
        assert_eq!(format!("{:?}", console_with(&w, true, false)), format!("{:?}", console_with(&w, false, false)));
    }

    /// With point mips on, an anisotropic sampler keeps the console's point
    /// mips (or none) as 0x54, with the reduction above it; linear mips stay
    /// 0x55, and so does everything off. Non-anisotropic filters do not
    /// change.
    #[test]
    fn anisotropic_samplers_keep_point_mips_with_point_mip_on() {
        let mut w = [0u32; 27];
        w[1] = 3; // anisotropic bilinear magnification
        w[2] = 3; // and minification
        w[13] = 8;
        for (mip, on, filter) in [(1, true, 0x54), (1, false, 0x55), (2, true, 0x55), (2, false, 0x55), (0, true, 0x54), (0, false, 0x55)] {
            w[3] = mip;
            let d = console_with(&w, true, on);
            assert_eq!(d.Filter.0, filter, "mip filter {mip}, point mips {on}");
            assert_eq!(d.MaxAnisotropy, 8);
        }
        w[3] = 1;
        w[16] = 4; // less or equal: a comparison sampler
        assert_eq!(console_with(&w, true, true).Filter.0, 0xd4);
        assert_eq!(console_with(&w, true, false).Filter.0, 0xd5);
        w[16] = 0;
        w[5] = 2; // maximum reduction
        assert_eq!(console_with(&w, true, true).Filter.0, 0x1d4);
        assert_eq!(console_with(&w, true, false).Filter.0, 0x1d5);
        w[5] = 1; // minimum reduction
        assert_eq!(console_with(&w, true, true).Filter.0, 0x154);
        assert_eq!(console_with(&w, true, false).Filter.0, 0x155);
        // Not anisotropic: the same either way.
        w[5] = 0;
        (w[1], w[2]) = (1, 1);
        assert_eq!(format!("{:?}", console_with(&w, true, true)), format!("{:?}", console_with(&w, true, false)));
    }
}
