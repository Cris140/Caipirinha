//! Which pipelines are finished for this program (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! What [`super::compiled`] keeps is the first half of the compiler's work. The other half, the code the card runs, the driver gives to Windows, which keeps
//! it in a folder that belongs to the path of the program ([`Place`]) and says nowhere what it has. So the names of those that are finished are written
//! down here, one file for each such folder. It begins with the card, its driver and the time Windows' file was made: if somebody empties the folder,
//! as Windows offers when it tidies up, there is another file afterwards, and everything is finished once more.
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use super::compiled::{HEAD, Name};
use super::driver::Place;

const TAG: &[u8; 8] = b"HPCDONE1";
const EACH: usize = size_of::<Name>();

/// See the module.
pub(super) struct Finished {
    /// The file, written at its end only, and what stands in it.
    known: Mutex<(File, HashSet<Name>)>,
}

impl Finished {
    /// `folder`: where the first halves are kept, `head`: what theirs begin with ([`super::compiled::card`]).
    pub(super) fn open(folder: &Path, head: &[u8; HEAD], place: &Place) -> std::io::Result<Finished> {
        let begins = [&TAG[..], head, &place.made.to_le_bytes()].concat();
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(folder.join(format!("finished-{}.bin", place.name)))?;
        let (mut have, mut known) = (Vec::new(), HashSet::new());
        file.read_to_end(&mut have)?;
        if let Some(names) = have.strip_prefix(&begins[..]) {
            known.extend(names.as_chunks::<EACH>().0.iter().map(|name| Name::from_le_bytes(*name)));
            // (The last one may have been cut short.)
            let whole = (begins.len() + names.len() / EACH * EACH) as u64;
            file.set_len(whole)?;
            file.seek(SeekFrom::Start(whole))?;
        } else {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&begins)?;
        }
        Ok(Finished { known: Mutex::new((file, known)) })
    }

    pub(super) fn has(&self, name: Name) -> bool {
        self.known.lock().unwrap_or_else(PoisonError::into_inner).1.contains(&name)
    }

    /// The driver has finished it. (If that cannot be written down, it is done once more at another start.)
    pub(super) fn add(&self, name: Name) {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.1.insert(name) {
            let _ = known.0.write_all(&name.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::compiled::tests::folder;

    #[test]
    fn what_is_finished_is_known_the_next_time_for_the_same_driver_and_place() {
        let at = folder("finished");
        std::fs::create_dir_all(&at).unwrap();
        let place = |name: &str, made| Place { name: name.into(), made, bytes: 0 };
        let open = |head: u8, place: &Place| Finished::open(&at, &[head; HEAD], place).unwrap();
        let here = place("5b2c", 100);
        let first = open(1, &here);
        assert!(!first.has(7));
        [7, 8, 7, u128::MAX].into_iter().for_each(|name| first.add(name));
        assert!(first.has(7) && first.has(u128::MAX) && !first.has(9));
        drop(first);
        let file = at.join("finished-5b2c.bin");
        let len = || std::fs::metadata(&file).unwrap().len();
        assert_eq!(len() as usize, 8 + HEAD + 8 + 3 * EACH, "each once");
        // Another program's are its own.
        assert!(!open(1, &place("77", 100)).has(7));
        // Killed while it wrote the last one.
        OpenOptions::new().write(true).open(&file).unwrap().set_len(len() - 1).unwrap();
        let again = open(1, &here);
        assert!(again.has(7) && again.has(8) && !again.has(u128::MAX));
        again.add(9);
        drop(again);
        let again = open(1, &here);
        assert!(again.has(8) && again.has(9));
        drop(again);
        // Another driver, or the folder was emptied: nothing is.
        assert!(!open(2, &here).has(7));
        open(2, &here).add(7);
        assert!(open(2, &here).has(7) && !open(2, &place("5b2c", 101)).has(7));
        let _ = std::fs::remove_dir_all(&at);
    }
}
