//! `keep`: thirteen of the title's own hints bring their line into L2 too.
//!
//! The title asks for what it walks next with PREFETCHNTA, which on Zen puts
//! the line in L1 only and marks it to be thrown out without a stay in L2: by
//! the time the loop is there other lines may have pushed it out, and the wait
//! is for L3 or memory again. PREFETCHT0 is the same instruction but for one
//! bit and fills L2 on its way. Nothing else changes: neither faults, writes a
//! register or a flag.
//!
//! The bytes are changed once, before the title runs, so this one cannot turn
//! off and on while it does: it is on in both turns of an `alternate` run.
//! `CAIPI_TITLE_TASKS_WITHOUT=keep` leaves the title's hints as they are.
//!
//! Adapted from GPL-3.0 code of another project.

/// Where each hint is, and its bytes: `0F 18 /0`, two of the bases R8 and up.
const HINTS: [(usize, &[u8]); 13] = [
    (0x0009_6909, &[0x41, 0x0f, 0x18, 0x40, 0x28]),
    (0x0011_100a, &[0x41, 0x0f, 0x18, 0x07]),
    (0x0011_11ce, &[0x41, 0x0f, 0x18, 0x07]),
    (0x0221_c283, &[0x0f, 0x18, 0x01]),
    (0x0257_0be0, &[0x0f, 0x18, 0x01]),
    (0x0262_8180, &[0x41, 0x0f, 0x18, 0x41, 0x20]),
    (0x0267_868e, &[0x0f, 0x18, 0x40, 0x20]),
    (0x035b_726d, &[0x41, 0x0f, 0x18, 0x00]),
    (0x04e2_9753, &[0x0f, 0x18, 0x00]),
    (0x04e2_975a, &[0x0f, 0x18, 0x00]),
    (0x04e6_6dd2, &[0x0f, 0x18, 0x01]),
    (0x04e6_7c26, &[0x0f, 0x18, 0x00]),
    (0x0546_c7ed, &[0x0f, 0x18, 0x00]),
];

/// The hint `old` as PREFETCHT0: `0F 18 /1`.
fn kept(old: &[u8]) -> Vec<u8> {
    let mut new = old.to_vec();
    let operand = usize::from(old[0] & 0xf0 == 0x40) + 2;
    new[operand] |= 0x08;
    new
}

/// Changes every hint, or none if one is not as it was. The byte at `flag` is
/// not looked at: this is chosen once.
///
/// # Safety
/// `base` is where the title's image is mapped, and no title thread runs yet.
pub(super) unsafe fn install(base: usize, _flag: usize) -> Result<(), String> {
    let changes: Vec<_> = HINTS
        .iter()
        .map(|&(rva, old)| caipi_loader::Change { at: base + rva, old: old.to_vec(), new: kept(old) })
        .collect();
    // SAFETY: mapped code by contract; each is one whole instruction, as long
    // as the one it stands for, and does the same but for the cache.
    unsafe { caipi_loader::patch_all(&changes) }.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_x86::{Code, Decoder, DecoderOptions};

    fn decoded(bytes: &[u8]) -> iced_x86::Instruction {
        let mut decoder = Decoder::new(64, bytes, DecoderOptions::NONE);
        let instruction = decoder.decode();
        assert_eq!(decoder.position(), bytes.len(), "one whole instruction");
        instruction
    }

    #[test]
    fn a_kept_hint_names_the_same_byte() {
        for (rva, old) in HINTS {
            let (was, is) = (decoded(old), decoded(&kept(old)));
            assert_eq!((was.code(), is.code()), (Code::Prefetchnta_m8, Code::Prefetcht0_m8), "{rva:#x}");
            assert_eq!(
                (was.memory_base(), was.memory_index(), was.memory_displacement64()),
                (is.memory_base(), is.memory_index(), is.memory_displacement64()),
            );
        }
    }
}
