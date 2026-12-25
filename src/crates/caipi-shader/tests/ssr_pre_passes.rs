//! The rule by hash of the screen-space reflections' ray pre-passes, read from
//! the data file as `emit::by_hash` reads it (`include!`).
//!
//! Here, not in `src/emit/by_hash.rs`: that file is among the translator's sources
//! (`caipi_shader::sources`), and a test added to it would change the key of every kept
//! translation. The data files are not.

/// The names the entries of `WHOLE` give their rule by (`by_hash::Rule`, which is the
/// crate's own).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    WaveWide,
    LanePairs,
    ConsoleBranches,
    WaveWideMade,
    LocalWaves,
}

/// The names the entries of `SWITCHED_WHOLE` give their switch by (`by_hash::Switch`).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Switch {
    TileBalanceClamp,
    ReflectionSquaresFix,
    ShadowPairs,
}

const WHOLE: &[(u64, Rule)] = include!("../src/emit/by_hash/whole.rs");
const SWITCHED_WHOLE: &[(Switch, u64, Rule)] = include!("../src/emit/by_hash/switched_whole.rs");

/// Their stripped forms leave 4x4 squares in the reflections on car paint and glass
/// on a host of 32-lane waves; wave-wide, every skip kept, they do not. Here the entries
/// are `CAIPI_REFLECTION_SQUARES_FIX`'s, and `WHOLE` does not name the programs too.
#[test]
fn ssr_ray_pre_passes_run_wave_wide() {
    let programs: [(u64, &str); 2] = [
        (0x7168dd781ca7efb9, "CS_RayPrePass_Opaque_SSR"),
        (0xd2b169b82f67ec5b, "CS_RayPrePass_Alpha"),
    ];
    for (hash, name) in programs {
        let entry = SWITCHED_WHOLE.iter().find(|e| e.1 == hash).map(|e| (e.0, e.2));
        assert_eq!(entry, Some((Switch::ReflectionSquaresFix, Rule::WaveWide)), "{name} ({hash:016x})");
        assert!(WHOLE.iter().all(|e| e.0 != hash), "{name} ({hash:016x}) is in WHOLE too");
    }
}
