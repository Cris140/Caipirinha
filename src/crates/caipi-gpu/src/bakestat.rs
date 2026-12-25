//! `CAIPI_BAKE_STAT=1` (a measurement, off): which compute passes are asked for with the same
//! constants as the last time they wrote the same place. One that reads nothing but constants
//! and is asked again with the same ones writes what is there already (its tables of colour, of
//! splines, of the sky): leaving it out would change nothing.
//!
//! Every dispatch's constants are copied and compared, so frames are longer with it: the counts
//! are the result, not the frame time. Said every [`EVERY`].

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(20);
/// The most bytes of one block of constants that are compared.
pub(crate) const BLOCK: usize = 4096;
/// The places kept, and the changed words named of a program.
const PLACES: usize = 8192;
const WORDS: usize = 24;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("CAIPI_BAKE_STAT").is_ok_and(|v| v.trim() == "1"))
}

/// What one dispatch was asked with.
#[derive(Default)]
pub(crate) struct Asked {
    /// The resources and addresses it writes.
    pub writes: Vec<u64>,
    /// The shader views and buffers it names, and whether something it reads could not be told.
    pub reads: u32,
    pub unknown: bool,
    /// Its constants: where (root slot << 16 | the entry's dword), and the bytes.
    pub blocks: Vec<(u32, Vec<u8>)>,
}

#[derive(Default, Clone)]
struct Tally {
    asked: u64,
    /// Asked before for the same place, and then with the same constants.
    again: u64,
    same: u64,
    reads: u32,
    unknown: bool,
    bytes: usize,
    /// The words that changed (where, byte) and how often.
    changed: BTreeMap<(u32, u32), u32>,
}

#[derive(Default)]
struct State {
    began: Option<Instant>,
    frame: u64,
    last: HashMap<(u64, Vec<u64>), Vec<(u32, Vec<u8>)>>,
    by_program: HashMap<u64, Tally>,
}

/// The words that differ between two sets of blocks; none where the blocks themselves do.
fn differ(before: &[(u32, Vec<u8>)], now: &[(u32, Vec<u8>)]) -> Option<Vec<(u32, u32)>> {
    if before.len() != now.len() {
        return None;
    }
    let mut out = Vec::new();
    for (a, b) in before.iter().zip(now) {
        if a.0 != b.0 || a.1.len() != b.1.len() {
            return None;
        }
        let words = a.1.chunks(4).zip(b.1.chunks(4)).enumerate();
        out.extend(words.filter(|(_, (x, y))| x != y).map(|(i, _)| (a.0, i as u32 * 4)));
    }
    Some(out)
}

impl State {
    fn note(&mut self, hash: u64, asked: Asked) {
        let tally = self.by_program.entry(hash).or_default();
        tally.asked += 1;
        tally.reads = tally.reads.max(asked.reads);
        tally.unknown |= asked.unknown;
        tally.bytes = tally.bytes.max(asked.blocks.iter().map(|b| b.1.len()).sum());
        let place = (hash, asked.writes);
        if let Some(before) = self.last.get_mut(&place) {
            tally.again += 1;
            match differ(before, &asked.blocks) {
                Some(words) if words.is_empty() => tally.same += 1,
                Some(words) => {
                    for word in words {
                        if tally.changed.len() < WORDS || tally.changed.contains_key(&word) {
                            *tally.changed.entry(word).or_default() += 1;
                        }
                    }
                }
                None => {}
            }
            *before = asked.blocks;
        } else if self.last.len() < PLACES {
            self.last.insert(place, asked.blocks);
        }
    }

    fn lines(&self, frames: u64) -> Vec<String> {
        let mut all: Vec<_> = self.by_program.iter().collect();
        // The ones that read constants only first, then by how often the constants repeat.
        all.sort_by_key(|(hash, t)| (t.reads, std::cmp::Reverse(t.same * 1000 / t.asked.max(1)), **hash));
        let line = |(hash, t): (&u64, &Tally)| {
            let words: Vec<String> =
                t.changed.iter().map(|((at, byte), n)| format!("{}.{}+{byte}:{n}", at >> 16, at & 0xFFFF)).collect();
            format!(
                "bake {hash:016x}: {:.2} a frame, same place again {}, same constants {} ({} bytes), reads {}{}; changed {}",
                t.asked as f64 / frames.max(1) as f64,
                t.again,
                t.same,
                t.bytes,
                t.reads,
                if t.unknown { ", some not told" } else { "" },
                words.join(" ")
            )
        };
        all.into_iter().map(line).collect()
    }
}

/// A dispatch of the program `hash` is recorded.
pub(crate) fn note(hash: u64, asked: Asked) {
    static STATE: Mutex<Option<State>> = Mutex::new(None);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = state.get_or_insert_with(State::default);
    let began = *s.began.get_or_insert_with(Instant::now);
    s.note(hash, asked);
    if began.elapsed() < EVERY {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(s.frame);
    let lines = s.lines(frames);
    tracing::info!(frames, programs = lines.len(), "constants of the compute passes against the last time");
    for line in lines {
        tracing::info!("{line}");
    }
    s.by_program.clear();
    s.began = Some(Instant::now());
    s.frame = frame;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(place: u64, words: [u8; 8]) -> Asked {
        Asked { writes: vec![place], reads: 0, unknown: false, blocks: vec![(1 << 16, words.to_vec())] }
    }

    #[test]
    fn a_repeat_is_counted_by_the_place_written() {
        let mut s = State::default();
        s.note(7, asked(1, [0; 8]));
        s.note(7, asked(2, [1; 8]));
        s.note(7, asked(1, [0; 8]));
        s.note(7, asked(2, [1, 1, 1, 1, 2, 1, 1, 1]));
        let t = &s.by_program[&7];
        assert_eq!((t.asked, t.again, t.same), (4, 2, 1));
        assert_eq!(t.changed.iter().map(|(k, n)| (*k, *n)).collect::<Vec<_>>(), [((1 << 16, 4), 1)]);
    }

    #[test]
    fn other_blocks_are_not_the_same() {
        assert_eq!(differ(&[(1, vec![0; 4])], &[(1, vec![0; 8])]), None);
        assert_eq!(differ(&[(1, vec![0; 4])], &[(2, vec![0; 4])]), None);
        assert_eq!(differ(&[(1, vec![0; 4])], &[(1, vec![0; 4])]), Some(vec![]));
    }

    #[test]
    fn programs_that_read_only_constants_are_said_first() {
        let mut s = State::default();
        s.note(9, Asked { reads: 2, ..asked(1, [0; 8]) });
        s.note(8, asked(1, [0; 8]));
        s.note(8, asked(1, [0; 8]));
        let lines = s.lines(2);
        assert!(lines[0].starts_with("bake 0000000000000008: 1.00 a frame, same place again 1, same constants 1 (8 bytes)"));
        assert!(lines[1].contains("reads 2"));
    }
}
