//! `slim.pack`: mesh programs that hand on only what the pixel program behind them takes, and those pixel programs taking only that.
//!
//! The card keeps room for every value a mesh program declares, for all the corners it may make, whether anybody reads it or not; the more
//! that is, the fewer groups of a mesh run side by side (some 48 KB for each of its shader units: with 128 corners two groups at up to 47
//! values a corner, three at 31, four at 23). The pack's mesh programs hand on all that any pixel program takes. So for each pair of a
//! mesh and a pixel program of the game with which more groups fit, this file has both once more, the same but for the values left out.
//! D3D12 wants what is handed on and what is taken to have the same components, therefore both.
//!
//! The file is made beside this program, offline, all numbers little endian: `CAIPSLM1`,
//! the number of pairs and that of codes (u32); the pairs, sorted: the mesh and the pixel program's hash (u64, nought: none), the numbers
//! of the codes of the mesh, the pixel and the quad mask's pixel program (u32, [`NONE`]), nought (u32); the codes: the place in the file
//! (u64), the length (u32), nought (u32), and the sum of the container it was made of (16 bytes). One whose sum is not that of the program
//! the pack has is not used: then the pair is as if it were not in the file.
//!
//! `CAIPI_PC_SLIM=0`: nobody looks for the file.
//!
//! `slim16.pack`, of the same form, has pairs that also send two values of sixteen bits in the place of one: a
//! mesh program hands on both as one whole number, and the pixel program takes that of all three corners and mixes them itself, by its place in
//! the triangle. What the game itself makes in sixteen bits comes out as it was. Its pairs go before those of the other file.
//! `CAIPI_PC_SLIM16=0`: nobody looks for it; `1,0`: the two ways take turns ([`ByTurns`]).
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use super::by_turns::ByTurns;
use super::desc::Stage;
use super::pack::{Code, Map};

const TAG: &[u8; 8] = b"CAIPSLM1";
const HEAD: usize = 16;
const PAIR: usize = 32;
const CODE: usize = 32;
const NONE: u32 = u32::MAX;

pub(super) struct Slim {
    map: Arc<Map>,
    pairs: usize,
    codes: usize,
}

/// The file beside the pack `programs`, if there is one and it is wanted.
pub(super) fn beside(programs: &Path) -> Option<PathBuf> {
    let wanted = !std::env::var("CAIPI_PC_SLIM").is_ok_and(|v| v.trim() == "0");
    Some(programs.with_file_name("slim.pack")).filter(|file| wanted && file.is_file())
}

/// Whether pairs with values of sixteen bits side by side are drawn with now.
pub(super) static NARROW: LazyLock<ByTurns> = LazyLock::new(|| ByTurns::of("CAIPI_PC_SLIM16"));

/// The file of those, if there is one and it is wanted.
pub(super) fn narrow_beside(programs: &Path) -> Option<PathBuf> {
    Some(programs.with_file_name("slim16.pack")).filter(|file| (NARROW.on() || NARROW.takes_turns()) && file.is_file())
}

/// What tells a container from every other: the sum in it of all the rest.
fn sum(code: &[u8]) -> Option<&[u8]> {
    code.get(4..20).filter(|sum| code.starts_with(b"DXBC") && sum.iter().any(|&b| b != 0))
}

impl Slim {
    pub(super) fn open(path: &Path) -> Result<Slim, String> {
        let map = Map::of(path)?;
        let (pairs, codes) = check(map.bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Slim { map: Arc::new(map), pairs, codes })
    }

    /// How many pairs it has.
    pub(super) fn pairs(&self) -> usize {
        self.pairs
    }

    /// The two programs of a pair, for the mesh program and the pixel program (none: a mesh program alone) with these codes of the pack's.
    /// `quad`: the pixel program is in its form for the quad mask.
    pub(super) fn pair(&self, mesh: (u64, &[u8]), pixel: Option<(u64, Stage, &[u8])>) -> Option<(Code, Option<Code>)> {
        let file = self.map.bytes();
        let key = (mesh.0, pixel.map_or(0, |p| p.0));
        let of = |i: usize| (u64_at(file, HEAD + PAIR * i), u64_at(file, HEAD + PAIR * i + 8));
        let (mut from, mut to) = (0, self.pairs);
        while from < to {
            let mid = (from + to) / 2;
            if of(mid) < key { from = mid + 1 } else { to = mid }
        }
        if from == self.pairs || of(from) != key {
            return None;
        }
        let at = HEAD + PAIR * from + 16;
        let first = self.code(u32_at(file, at), mesh.1)?;
        let Some((_, stage, code)) = pixel else { return Some((first, None)) };
        let number = u32_at(file, at + if stage == Stage::Quad { 8 } else { 4 });
        Some((first, Some(self.code(number, code)?)))
    }

    /// Code `number`, if it was made of the program `from`.
    fn code(&self, number: u32, from: &[u8]) -> Option<Code> {
        let file = self.map.bytes();
        let at = HEAD + PAIR * self.pairs + CODE * (number as usize);
        if number as usize >= self.codes || sum(from)? != &file[at + 16..at + 32] {
            return None;
        }
        Some(Code::of(self.map.clone(), u64_at(file, at) as usize, u32_at(file, at + 8) as usize))
    }
}

fn u32_at(file: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(file[at..at + 4].try_into().expect("four bytes"))
}

fn u64_at(file: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(file[at..at + 8].try_into().expect("eight bytes"))
}

/// How many pairs and codes a file has, all of them inside it and the pairs sorted.
fn check(file: &[u8]) -> Result<(usize, usize), String> {
    if file.len() < HEAD || !file.starts_with(TAG) {
        return Err("not a file of slim programs".to_owned());
    }
    let (pairs, codes) = (u32_at(file, 8) as usize, u32_at(file, 12) as usize);
    let data = HEAD + PAIR * pairs + CODE * codes;
    if data > file.len() {
        return Err(format!("{pairs} pairs and {codes} codes in {} bytes", file.len()));
    }
    let mut before = None;
    for at in (HEAD..HEAD + PAIR * pairs).step_by(PAIR) {
        let key = (u64_at(file, at), u64_at(file, at + 8));
        if before.is_some_and(|b| b >= key) {
            return Err(format!("mesh program {:016x} with {:016x} is not in its place", key.0, key.1));
        }
        before = Some(key);
        if [16, 20, 24].iter().any(|n| u32_at(file, at + n) != NONE && u32_at(file, at + n) as usize >= codes) {
            return Err(format!("mesh program {:016x} with {:016x}: a code there is not", key.0, key.1));
        }
    }
    for (n, at) in (HEAD + PAIR * pairs..data).step_by(CODE).enumerate() {
        let (from, len) = (u64_at(file, at), u32_at(file, at + 8) as usize);
        let code = usize::try_from(from).ok().filter(|&from| from >= data).and_then(|from| file.get(from..from.checked_add(len)?));
        if !code.is_some_and(|c| sum(c).is_some() && len >= 32 && u32_at(c, 24) as usize == len) {
            return Err(format!("code {n} is no whole container"));
        }
    }
    Ok((pairs, codes))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A file of pairs (mesh, pixel, the numbers of the codes) and codes (each with the program it was made of).
    pub(in super::super) fn written(pairs: &[(u64, u64, [u32; 3])], codes: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut at = HEAD + PAIR * pairs.len() + CODE * codes.len();
        let mut out = TAG.to_vec();
        out.extend([pairs.len() as u32, codes.len() as u32].iter().flat_map(|n| n.to_le_bytes()));
        for (mesh, pixel, numbers) in pairs {
            out.extend([mesh, pixel].iter().flat_map(|h| h.to_le_bytes()));
            out.extend(numbers.iter().chain([&0]).flat_map(|n| n.to_le_bytes()));
        }
        for (code, from) in codes {
            out.extend((at as u64).to_le_bytes());
            out.extend([code.len() as u32, 0].iter().flat_map(|n| n.to_le_bytes()));
            out.extend(&from[4..20]);
            at += code.len();
        }
        codes.iter().for_each(|c| out.extend(&c.0));
        out
    }

    pub(in super::super) fn slim(name: &str, file: &[u8]) -> Slim {
        let path = std::env::temp_dir().join(format!("caipi_slim_{name}_{}.pack", std::process::id()));
        std::fs::write(&path, file).unwrap();
        let slim = Slim::open(&path).unwrap();
        // (Mapped, it is there for as long as anybody has it.)
        let _ = std::fs::remove_file(&path);
        slim
    }

    /// Something that looks like a container, with a sum of its own.
    fn container(n: u8) -> Vec<u8> {
        let mut c = b"DXBC".to_vec();
        c.extend([n; 16]);
        c.extend([1, 40].iter().flat_map(|w: &u32| w.to_le_bytes()));
        c.extend([n; 12]);
        c
    }

    fn some() -> Vec<u8> {
        let made = |n: u8| (container(100 + n), container(n));
        written(&[(3, 0, [0, NONE, NONE]), (3, 8, [1, 2, 3]), (5, 8, [4, 2, NONE])], &[made(1), made(1), made(2), made(3), made(4)])
    }

    #[test]
    fn a_pair_has_its_own_programs_and_no_other_has_them() {
        let slim = slim("pairs", &some());
        assert_eq!(slim.pairs(), 3);
        let c = container;
        let find = |mesh: u64, m: u8, pixel: Option<(u64, Stage, u8)>| {
            let pixel = pixel.map(|(h, stage, p)| (h, stage, c(p)));
            slim.pair((mesh, &c(m)), pixel.as_ref().map(|(h, stage, p)| (*h, *stage, &p[..]))).map(|(a, b)| (a.to_vec(), b.map(|b| b.to_vec())))
        };
        assert_eq!(find(3, 1, None), Some((c(101), None)));
        assert_eq!(find(3, 1, Some((8, Stage::Pixel, 2))), Some((c(101), Some(c(102)))));
        assert_eq!(find(3, 1, Some((8, Stage::Quad, 3))), Some((c(101), Some(c(103)))));
        assert_eq!(find(5, 4, Some((8, Stage::Pixel, 2))), Some((c(104), Some(c(102)))));
        // Without the form, another pair, and programs that are not those it was made of.
        assert_eq!(find(5, 4, Some((8, Stage::Quad, 3))), None);
        assert!([(3, 1, 9), (4, 1, 8), (9, 1, 8), (0, 1, 8)].iter().all(|&(m, code, p)| find(m, code, Some((p, Stage::Pixel, 2))).is_none()));
        assert_eq!((find(3, 2, None), find(3, 1, Some((8, Stage::Pixel, 3))), find(5, 4, None)), (None, None, None));
        // The code outlives it.
        let code = slim.pair((3, &c(1)), None).unwrap().0;
        drop(slim);
        assert_eq!(code.to_vec(), c(101));
    }

    #[test]
    fn a_file_that_is_not_whole_is_refused() {
        let good = some();
        assert_eq!(check(&good), Ok((3, 5)));
        for n in 0..good.len() {
            assert!(check(&good[..n]).is_err(), "cut at {n}");
        }
        let spoiled = |at: usize, by: u8| {
            let mut bad = good.clone();
            bad[at] ^= by;
            check(&bad).err()
        };
        assert!(spoiled(0, 1).unwrap().contains("not a file"));
        assert!(spoiled(11, 0x80).unwrap().contains("pairs"));
        assert!(spoiled(HEAD, 7).unwrap().contains("not in its place"));
        assert!(spoiled(HEAD + 16, 9).unwrap().contains("a code there is not"));
        for at in [0, 7, 8] {
            assert!(spoiled(HEAD + 3 * PAIR + at, 0x40).unwrap().contains("no whole container"), "{at}");
        }
        assert!(Slim::open(Path::new(r"C:\there is no such pack")).is_err());
    }
}
