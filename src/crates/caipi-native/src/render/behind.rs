//! What the title's processor reads of a frame's textures, on its way there behind the frame (`CAIPI_PC_ROWS_BEHIND`).
//!
//! At a frame's end some thirty textures that the card wrote go row by row into the title's memory ([`super::transfer`], `rows_in_place`): 8 to 10 MiB over
//! the bus, half a millisecond in which the card's queue for graphics does nothing else. Here that queue copies them into memory of the card's own, which
//! takes it some microseconds, and a queue for copies carries them over the bus while the next frame begins.
//!
//! The engine must not find a frame through whose rows are not there: the end of the batch is told to it when both queues have come so far
//! ([`super::submit`], `Landing`). That also keeps the memory on both sides from being used for anything else meanwhile.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::by_turns::ByTurns;
use super::rays::own_buffer;
use crate::d3d::err;

/// So many frames may be on their way. (The third is there for one that the bus took long for.)
const ROOMS: usize = 3;
/// Where a texture's rows may begin in a buffer.
const ALIGN: u64 = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;
/// Room is made in steps of this.
const STEP: u64 = 4 << 20;

/// Memory for a frame's rows, and the list that carries them.
#[derive(Default)]
struct Room {
    memory: Option<(ID3D12Resource, u64)>,
    list: Option<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)>,
    /// The number of the last frame it was used for.
    used: u64,
}

/// See the module.
pub(crate) struct Behind {
    queue: ID3D12CommandQueue,
    /// The number of the last frame that is there.
    done: ID3D12Fence,
    rooms: Mutex<([Room; ROOMS], u64)>,
    turns: ByTurns,
    frames: AtomicU64,
    bytes: AtomicU64,
    /// Frames for which no room was free, and rows with a gap behind them.
    busy: AtomicU64,
    gaps: AtomicU64,
}

/// A frame's rows, as they are gathered.
pub(crate) struct Load {
    number: u64,
    memory: ID3D12Resource,
    room: u64,
    used: u64,
    list: ID3D12GraphicsCommandList,
    gaps: u64,
}

/// A frame's rows, which the queue for copies carries once the queue for graphics is through with the batch.
pub(crate) struct Carry {
    /// What [`Behind::done`] says when they are there.
    pub(crate) number: u64,
    list: ID3D12CommandList,
}

impl Behind {
    pub(crate) fn new(device: &ID3D12Device, turns: ByTurns) -> Result<Behind, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
        // SAFETY: plain creations.
        let (queue, done) = unsafe {
            let queue = device.CreateCommandQueue(&desc).map_err(err("a queue for rows"))?;
            (queue, device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a fence for rows"))?)
        };
        let zero = AtomicU64::default;
        Ok(Behind { queue, done, rooms: Mutex::default(), turns, frames: zero(), bytes: zero(), busy: zero(), gaps: zero() })
    }

    /// As the switch says: on unless turned off (`CAIPI_PC_ROWS_BEHIND=0`).
    pub(crate) fn asked() -> ByTurns {
        ByTurns::says(Some(std::env::var("CAIPI_PC_ROWS_BEHIND").as_deref().unwrap_or("1")))
    }

    pub(crate) fn done(&self) -> &ID3D12Fence {
        &self.done
    }

    pub(crate) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    /// Room for these many bytes of the frame that ends, if it goes this way. `None`: the queue for graphics carries them itself.
    pub(crate) fn load(&self, bytes: u64) -> Option<Load> {
        if !self.turns.on() || bytes == 0 {
            return None;
        }
        self.begun(bytes).unwrap_or_else(|why| {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!("PC renderer: rows behind the frame: {why}"));
            None
        })
    }

    fn begun(&self, bytes: u64) -> Result<Option<Load>, String> {
        let mut all = self.rooms.lock().unwrap_or_else(PoisonError::into_inner);
        let number = all.1 + 1;
        let room = &mut all.0[number as usize % ROOMS];
        // SAFETY: plain queries; what is made anew here the card is through with: its number is there.
        unsafe {
            let done = self.done.GetCompletedValue();
            // (All ones: the device is gone.)
            if done < room.used || done == u64::MAX {
                self.busy.fetch_add(1, Relaxed);
                return Ok(None);
            }
            let mut device: Option<ID3D12Device> = None;
            self.done.GetDevice(&mut device).map_err(err("the rows' device"))?;
            let device = device.ok_or("rows without a device")?;
            if room.memory.as_ref().is_none_or(|(_, has)| *has < bytes) {
                let size = bytes.next_multiple_of(STEP);
                room.memory = Some((own_buffer(&device, size)?, size));
            }
            let (allocator, list) = match room.list.take() {
                Some((allocator, list)) => {
                    allocator.Reset().map_err(err("the rows' memory again"))?;
                    list.Reset(&allocator, None).map_err(err("the rows' list again"))?;
                    (allocator, list)
                }
                None => {
                    let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).map_err(err("memory for the rows' list"))?;
                    let list = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None).map_err(err("the rows' list"))?;
                    (allocator, list)
                }
            };
            room.list = Some((allocator, list.clone()));
            room.used = number;
            let (memory, room) = room.memory.clone().expect("just made");
            all.1 = number;
            Ok(Some(Load { number, memory, room, used: 0, list, gaps: 0 }))
        }
    }

    /// That was all of them.
    pub(crate) fn full(&self, load: Load) -> Option<Carry> {
        // SAFETY: the list that was begun for them.
        let closed = unsafe { load.list.Close() }.map_err(err("the rows' list")).and_then(|()| load.list.cast::<ID3D12CommandList>().map_err(err("the rows' list")));
        self.frames.fetch_add(1, Relaxed);
        self.bytes.fetch_add(load.used, Relaxed);
        self.gaps.fetch_add(load.gaps, Relaxed);
        if closed.is_err() {
            self.never(load.number);
        }
        closed.ok().map(|list| Carry { number: load.number, list })
    }

    /// The batch it was for never ran: its room is free.
    pub(crate) fn lost(&self, carry: Carry) {
        self.never(carry.number);
    }

    fn never(&self, number: u64) {
        let mut all = self.rooms.lock().unwrap_or_else(PoisonError::into_inner);
        all.0.iter_mut().filter(|room| room.used == number).for_each(|room| room.used = 0);
    }

    /// They go as soon as `after` says `n`.
    pub(crate) fn go(&self, carry: Carry, after: &ID3D12Fence, n: u64) {
        // SAFETY: a closed list of the queue's kind; fences of the same device. (If one of these fails the device is gone, and the next call says it.)
        unsafe {
            let _ = self.queue.Wait(after, n);
            self.queue.ExecuteCommandLists(&[Some(carry.list)]);
            let _ = self.queue.Signal(&self.done, carry.number);
        }
    }

    pub(crate) fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "rows for the title's processor behind the frame: {}; {} frames with {} MiB, {} found no room free, {} rows went one by one",
            self.turns.next(),
            n(&self.frames),
            n(&self.bytes) >> 20,
            n(&self.busy),
            n(&self.gaps)
        )
    }
}

impl Load {
    /// What a load needs for rows of so many bytes, one texture after the other.
    pub(crate) fn needs(bytes: impl Iterator<Item = u64>) -> u64 {
        bytes.map(|b| b.next_multiple_of(ALIGN)).sum()
    }

    /// A place for a texture's rows, which go on to `at` in `to`: there are `rows` of them, `pitch` bytes apart, and `each` bytes of a row are the
    /// texture's. What lies between two rows there is left alone. Where the card puts them meanwhile; `None`: there is no room left.
    ///
    /// # Safety
    /// The rows lie inside `to`, a live buffer that the card may write.
    pub(crate) unsafe fn put(&mut self, to: &ID3D12Resource, at: u64, [rows, pitch, each]: [u64; 3]) -> Option<(ID3D12Resource, u64)> {
        let begin = self.used;
        let bytes = (rows * pitch).next_multiple_of(ALIGN);
        if rows == 0 || self.room - begin < bytes {
            return None;
        }
        self.used += bytes;
        // SAFETY: the caller's; a buffer of ours that has the room.
        unsafe {
            if each >= pitch {
                self.list.CopyBufferRegion(to, at, &self.memory, begin, rows * pitch);
            } else {
                self.gaps += rows;
                (0..rows).for_each(|y| self.list.CopyBufferRegion(to, at + y * pitch, &self.memory, begin + y * pitch, each));
            }
        }
        Some((self.memory.clone(), begin))
    }
}
