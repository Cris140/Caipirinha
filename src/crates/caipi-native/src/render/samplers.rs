//! The engine's samplers (`docs/PC_RENDER.md`, "The device").
//!
//! It describes one in the console's words, which name the fields of the card there, and has 16 bytes for it, into which a description of the PC's
//! does not fit. So what is written there is a number: which one of those made so far it is.
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

use super::records::Numbers;

const TAG: u32 = u32::from_le_bytes(*b"smPC");
/// Room for as many as differ. (The engine has 128 at a time.)
const ROOM: usize = 4096;

/// A sampler's record.
pub(super) type Record = [u32; 4];
/// `D3D12_SAMPLER_DESC` as words.
pub(super) type Desc = [u32; 13];

pub(super) struct Samplers {
    numbers: Numbers<Desc>,
    /// Texels an anisotropic sampler takes at least, and whether those that only mix two levels become such ones.
    finer: (u32, bool),
    point_mip: bool,
    upscaled: Upscaled,
}

impl Samplers {
    pub(super) fn new() -> Samplers {
        Samplers { numbers: Numbers::new(ROOM), finer: finer(), point_mip: point_mip(), upscaled: Upscaled::asked() }
    }

    /// What the engine keeps for the sampler it describes. `None`: there is no room for another one.
    pub(super) fn record(&self, described: &[u32; 27]) -> Option<Record> {
        let d = self.upscaled.on(sharpened(plain(described, self.point_mip), self.finer), f32::from_bits(described[12]));
        // SAFETY: 52 bytes of numbers.
        let words = unsafe { (&raw const d).cast::<Desc>().read() };
        Some([TAG, self.numbers.number(&words)?.into(), 0, 0])
    }

    /// What a record says.
    pub(super) fn read(&self, r: &Record) -> Option<&Desc> {
        (r[0] == TAG).then(|| self.numbers.at(r[1] as usize)).flatten()
    }
}

/// `CAIPI_ANISO`: 16 texels unless it says otherwise (0: as the engine wants it, which is one). `CAIPI_ANISO_ALL=0`: only samplers already asking for anisotropy.
/// Adapted from Tequila (50267a52) and Darner (261a761, GPL-3.0-or-later).
fn finer() -> (u32, bool) {
    static SAID: OnceLock<(u32, bool)> = OnceLock::new();
    *SAID.get_or_init(|| {
        let var = |name| std::env::var(name).ok();
        let texels = var("CAIPI_ANISO").and_then(|v| v.trim().parse::<u32>().ok()).map_or(16, |n| n.min(16));
        (texels, var("CAIPI_ANISO_ALL").is_none_or(|v| v.trim() != "0"))
    })
}

/// `CAIPI_ANISO_POINT_MIP`: anisotropic samplers whose mip filter is point or none keep point mips (`0x54`) where supported (on by default).
fn point_mip() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let wanted = !std::env::var("CAIPI_ANISO_POINT_MIP")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if !wanted {
            return false;
        }
        let supported = super::card::get().is_some_and(|c| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
            // SAFETY: plain feature query into our own structure.
            unsafe {
                c.device
                    .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS19, (&raw mut options).cast(), size_of_val(&options) as u32)
                    .is_ok()
                    && options.AnisoFilterWithPointMipSupported.as_bool()
            }
        });
        tracing::info!(supported, "PC renderer: anisotropic point mips (CAIPI_ANISO_POINT_MIP)");
        supported
    })
}

/// The engine's description as the PC has it. Its words: flags; how it mixes texels when it magnifies and when it shrinks (0 not, 1 four of them,
/// 2 and 3 the same with several samples), levels (0: there is only the first, 1 not, 2 two of them) and depth; what it makes of the texels (0 their mix,
/// 1 the least, 2 the greatest); how it goes on past the edges, three words; the least and the greatest level and what is added to it (decimals);
/// another such; samples; two words on those; the comparison; the colour past the edges, four words; the rest is the console's.
fn plain(w: &[u32; 27], point_mip: bool) -> D3D12_SAMPLER_DESC {
    const COMPARES: std::ops::RangeInclusive<u32> = 2..=7;
    let number = |i: usize| f32::from_bits(w[i]);
    let mixes = |f: u32| u32::from(f == 1 || f == 3);
    let several = w[1] >= 2 || w[2] >= 2;
    // (There the instruction says that it compares, and the sampler only how. Here a sampler that compares is another one.)
    let makes = match w[5] {
        1 => 2,
        2 => 3,
        _ => u32::from(COMPARES.contains(&w[16])),
    };
    let filter = if several {
        0x54 | u32::from(w[3] == 2 || !point_mip)
    } else {
        mixes(w[2]) << 4 | mixes(w[1]) << 2 | u32::from(w[3] == 2)
    };
    let past = |i: usize| D3D12_TEXTURE_ADDRESS_MODE(w[i] as i32);
    D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER((makes << 7 | filter) as i32),
        AddressU: past(6),
        AddressV: past(7),
        AddressW: past(8),
        MipLODBias: number(11),
        MaxAnisotropy: if several { w[13].clamp(1, 16) } else { 1 },
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[16].max(1) as i32),
        BorderColor: [17, 18, 19, 20].map(number),
        MinLOD: number(9),
        MaxLOD: number(if w[3] == 0 { 9 } else { 10 }),
    }
}

/// The picture setting of every game on the PC: surfaces seen at a slant are read with up to `texels` samples. (Not where a sampler compares, or takes
/// the least or greatest, or reads one level alone: those are for calculations.)
fn sharpened(mut d: D3D12_SAMPLER_DESC, (texels, all): (u32, bool)) -> D3D12_SAMPLER_DESC {
    let filter = d.Filter.0;
    let looks = filter >> 7 == 0 && d.ComparisonFunc.0 <= 1 && d.MinLOD < d.MaxLOD;
    let (several, two_levels) = (filter & 0x40 != 0, filter & 0x15 == 0x15);
    if texels >= 2 && looks && (several || two_levels && all) {
        if !several {
            d.Filter = D3D12_FILTER_ANISOTROPIC;
        }
        d.MaxAnisotropy = d.MaxAnisotropy.max(texels).min(16);
    }
    d
}

/// `CAIPI_SECONDARY_MIP_BIAS`, as `caipi-gpu`'s `sampler.rs` has it: what becomes of the second number that is added to a sampler's
/// level. The engine writes `log2(drawn size / shown size) - 1` into that of its materials' samplers, whichever the upscaler, and makes them again
/// when that changes. Without it materials are read for the size they are drawn at, and look soft once they are upscaled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Upscaled {
    /// As the engine wants it, which is one level sharper than the shown size alone asks for.
    Sharp,
    /// For the shown size: fine patterns shimmer less.
    Soft,
    /// Not at all.
    Off,
}

impl Upscaled {
    fn asked() -> Upscaled {
        let upscaled = Self::named(&std::env::var("CAIPI_SECONDARY_MIP_BIAS").unwrap_or_default());
        tracing::info!(?upscaled, "PC renderer: the levels of textures that are upscaled (CAIPI_SECONDARY_MIP_BIAS)");
        upscaled
    }

    fn named(text: &str) -> Upscaled {
        match text.trim().to_ascii_lowercase().as_str() {
            "sharp" | "1" | "on" | "true" | "yes" => Upscaled::Sharp,
            "soft" => Upscaled::Soft,
            _ => Upscaled::Off,
        }
    }

    /// What is added for `second`, in the range the console's field has.
    fn of(self, second: f32) -> f32 {
        let second = if second.is_finite() { second } else { 0.0 };
        let taken = match self {
            Upscaled::Off => return 0.0,
            // (One that is not below nought is no upscaler's.)
            Upscaled::Soft if second < 0.0 => (second + 1.0).min(0.0),
            Upscaled::Sharp | Upscaled::Soft => second,
        };
        taken.clamp(-2.0, 31.0 / 16.0)
    }

    fn on(self, mut d: D3D12_SAMPLER_DESC, second: f32) -> D3D12_SAMPLER_DESC {
        let more = self.of(second);
        if more != 0.0 {
            let first = if d.MipLODBias.is_finite() { d.MipLODBias } else { 0.0 };
            d.MipLODBias = (first + more).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::textures::as_desc;

    fn described(filters: [u32; 3], makes: u32, compares: u32) -> [u32; 27] {
        let mut w = [0; 27];
        w[1..4].copy_from_slice(&filters);
        (w[5], w[16]) = (makes, compares);
        w[6..9].copy_from_slice(&[1, 2, 3]);
        (w[9], w[10], w[11], w[13]) = (0, 8f32.to_bits(), (-0.5f32).to_bits(), 1);
        w[17..21].copy_from_slice(&[1f32, 0.5, 0.25, 1.0].map(f32::to_bits));
        w
    }

    #[test]
    fn a_sampler_is_the_same_on_the_pc() {
        let filter = |filters, makes, compares| plain(&described(filters, makes, compares), false).Filter;
        assert_eq!(filter([0, 0, 1], 0, 0), D3D12_FILTER_MIN_MAG_MIP_POINT);
        assert_eq!(filter([1, 1, 2], 0, 0), D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([1, 0, 1], 0, 0), D3D12_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 4), D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 8), D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT, "always is no comparison");
        assert_eq!(filter([1, 1, 2], 1, 0), D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([0, 0, 1], 2, 0), D3D12_FILTER_MAXIMUM_MIN_MAG_MIP_POINT);
        assert_eq!(filter([3, 3, 2], 0, 0), D3D12_FILTER_ANISOTROPIC);
        assert_eq!(plain(&described([3, 3, 1], 0, 0), true).Filter.0, 0x54, "point mip aniso");
        assert_eq!(plain(&described([3, 3, 2], 0, 0), true).Filter.0, 0x55, "linear mip aniso");
        let d = plain(&described([3, 3, 2], 0, 0), false);
        assert_eq!((d.AddressU.0, d.AddressV.0, d.AddressW.0, d.MaxAnisotropy, d.ComparisonFunc.0), (1, 2, 3, 1, 1));
        assert_eq!((d.MipLODBias, d.MinLOD, d.MaxLOD, d.BorderColor), (-0.5, 0.0, 8.0, [1.0, 0.5, 0.25, 1.0]));
        assert_eq!(plain(&described([1, 1, 0], 0, 0), false).MaxLOD, 0.0, "only the first level");
    }

    #[test]
    fn slanted_surfaces_are_read_with_more_texels() {
        let of = |filters, makes, compares, finer| {
            let d = sharpened(plain(&described(filters, makes, compares), false), finer);
            (d.Filter, d.MaxAnisotropy)
        };
        assert_eq!(of([3, 3, 2], 0, 0, (16, false)), (D3D12_FILTER_ANISOTROPIC, 16));
        assert_eq!(of([3, 3, 2], 0, 0, (0, false)), (D3D12_FILTER_ANISOTROPIC, 1));
        assert_eq!(of([1, 1, 2], 0, 0, (16, false)), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([1, 1, 2], 0, 0, (8, true)), (D3D12_FILTER_ANISOTROPIC, 8));
        assert_eq!(of([1, 1, 2], 0, 4, (8, true)), (D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([3, 3, 2], 2, 0, (8, true)), (D3D12_FILTER_MAXIMUM_ANISOTROPIC, 1));
        assert_eq!(of([3, 3, 0], 0, 0, (8, true)), (D3D12_FILTER_ANISOTROPIC, 1), "one level");
    }

    #[test]
    fn what_the_engine_adds_for_its_upscaler_counts_if_it_is_asked_for() {
        assert_eq!(["sharp", " Soft ", "off", "", "2"].map(Upscaled::named), [Upscaled::Sharp, Upscaled::Soft, Upscaled::Off, Upscaled::Off, Upscaled::Off]);
        // Drawn at two thirds of the shown size: log2(2/3) - 1.
        let quality = (2f32 / 3.0).log2() - 1.0;
        assert_eq!(Upscaled::Sharp.of(quality), quality);
        assert!((Upscaled::Soft.of(quality) - (2f32 / 3.0).log2()).abs() < 1e-6);
        assert_eq!((Upscaled::Soft.of(-0.5), Upscaled::Soft.of(0.5), Upscaled::Sharp.of(f32::NAN), Upscaled::Sharp.of(-9.0)), (0.0, 0.5, 0.0, -2.0));
        let mut w = described([3, 3, 2], 0, 0);
        w[12] = (-1f32).to_bits();
        let bias = |upscaled| {
            let all = Samplers { numbers: Numbers::new(1), finer: (16, false), point_mip: false, upscaled };
            let d: D3D12_SAMPLER_DESC = as_desc(all.read(&all.record(&w).unwrap()).unwrap());
            d.MipLODBias
        };
        assert_eq!((bias(Upscaled::Sharp), bias(Upscaled::Soft), bias(Upscaled::Off)), (-1.5, -0.5, -0.5));
    }

    #[test]
    fn a_record_says_which_sampler_it_is() {
        let all = Samplers { numbers: Numbers::new(2), finer: (16, false), point_mip: false, upscaled: Upscaled::Off };
        let (a, b) = (described([1, 1, 2], 0, 0), described([0, 0, 1], 0, 0));
        let (first, second) = (all.record(&a).unwrap(), all.record(&b).unwrap());
        assert_ne!(first, second);
        assert_eq!(all.record(&a), Some(first));
        let d: D3D12_SAMPLER_DESC = as_desc(all.read(&second).unwrap());
        assert_eq!((d.Filter, d.MaxLOD), (D3D12_FILTER_MIN_MAG_MIP_POINT, 8.0));
        assert!(all.record(&described([3, 3, 2], 0, 0)).is_none(), "there is no room");
        assert!(all.read(&[0; 4]).is_none() && all.read(&[TAG, 7, 0, 0]).is_none());
    }
}
