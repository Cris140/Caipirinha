//! Opus packets decoded once for every stream that plays them (`opus` of
//! `CAIPI_TITLE_TASKS`): a sound the title plays again gives its decoder the
//! same packets again, from the first one on. Adapted from GPL-3.0 code of
//! another project.
//!
//! What a packet decodes to depends on every packet the decoder had since it
//! was made or reset. So a decoded packet is kept ([`Packet`]) with the one
//! before it, and is given to a stream only if the stream was given that very
//! one before and its own packet has the same bytes. By induction the stream
//! had the same packets from its start, and the sound is the one its own
//! decoder would have made, bit for bit.
//!
//! A stream that is given sound leaves its decoder behind. When its next packet
//! is not a kept one (another sound, a packet left out, a place gone to, the
//! end of what is kept), the decoder is brought there first: it takes the state
//! kept with one packet in [`STATE_EVERY`] and decodes the few packets after it
//! again ([`catch_up`]). The original decodes the clip again from its start
//! there, up to 500 packets at once: some 10 ms on a thread whose sounds the
//! title mixes every 5.3 ms.
//!
//! Other differences: the packets are kept for all decoder threads together,
//! not once for each, since a sound played again is decoded by whichever
//! thread its stream belongs to; they branch where two sounds part, however
//! many begin alike (silence begins many); and once the room is used up, only
//! what was met before is kept, so that long sounds played once do not push
//! out short ones played often.
//!
//! **Room.** [`BUDGET`] bytes at most ([`Room`] counts every packet from its
//! making to its freeing, those only a stream still holds too), and one packet
//! more for each decoder thread. When that is used up, the packets met longest
//! ago go; if none can, the new one is not kept and its stream decodes alone.
//!
//! **The switch** is asked at each packet. Turned off in the middle of a clip,
//! the stream's decoder catches up at its next packet and decodes alone from
//! there; turned on, a stream goes on alone until the title activates or
//! resets it, since what its decoder remembers is not known.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use caipi_gpu::title_tasks::{self, Check, Count, Item, Level};
use caipi_opus::{Decoder, State};

use super::MAX_FRAMES;

/// The bytes the kept packets take at most: the original's 32 MiB for each of
/// the four decoder threads.
const BUDGET: usize = 128 << 20;
/// How many packets are kept at most, whatever their size: the tables that
/// find them are made for as many and never grow.
const MOST: usize = 1 << 16;
/// How far into a sound packets are kept: 10 s of the
/// usual 20 ms.
const LONGEST: u32 = 500;
/// One packet in this many is kept with the decoder's state after it: a
/// stream that leaves what is kept decodes fewer than this again.
const STATE_EVERY: u32 = 16;
/// How many packets may go to make room for one. A packet is freed only when
/// those kept after it, up to the next with a state, are gone too.
const MOST_GONE: usize = 4 * STATE_EVERY as usize;
/// The places of [`Met`]: about 4 million packets, 16 MiB.
const MET: usize = 1 << 22;

static ITEM: Item = Item::new("opus");
static PACKETS: Count = Count::new("Opus packets");
static REPEATED: Count = Count::new("of them decoded before");
static SERVED: Count = Count::new("given from the kept ones");
static ACROSS: Count = Count::new("which another decoder thread had met");
static CAUGHT_UP: Count = Count::new("streams that left what is kept");
static AGAIN: Count = Count::new("packets decoded again for them");
static HELD: Level = Level::new("Opus packets kept, KiB");
static CHECK: Check = Check::new("opus", 1);

/// Whether the item is on at any time of the run: the packets are counted
/// then, whatever the switch says.
pub(super) fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| title_tasks::asked("opus"))
}

/// The packets kept for the run. The first call makes the tables: before any
/// sound plays.
pub(super) fn clips() -> &'static Clips {
    static CLIPS: OnceLock<Clips> = OnceLock::new();
    CLIPS.get_or_init(|| Clips::new(BUDGET, MET))
}

/// The bytes the packets alive take.
#[derive(Default)]
struct Room(AtomicUsize);

/// One packet decoded, after all those before it.
struct Packet {
    /// No two are alike in a run, and none is below [`FIRST_ID`].
    id: u64,
    /// The one before it, or what a sound's first has for it ([`start_id`]).
    after: u64,
    /// That one itself, unless `state` or the start of the sound makes it
    /// unneeded to bring a decoder here.
    before: Option<Arc<Packet>>,
    /// Which of its sound it is, from 1.
    nth: u32,
    data: Box<[u8]>,
    /// Interleaved, every frame of it.
    pcm: Box<[f32]>,
    /// The decoder's after this packet.
    state: Option<State>,
    /// The decoder threads that decoded or gave it, a bit each.
    threads: AtomicU32,
    room: Arc<Room>,
    bytes: usize,
}

/// Above every [`start_id`].
const FIRST_ID: u64 = 1 << 20;

/// What stands before the first packet of a sound: the number of channels it
/// is decoded to, and the thread's float mode. The decoder threads take
/// denormals as zero, a title thread that decodes with no such thread may
/// not, and a sound's last bits go by it.
fn start_id(channels: usize) -> u64 {
    #[expect(deprecated, reason = "the control bits are only read")]
    // SAFETY: every x86-64 processor has the register.
    let mode = unsafe { std::arch::x86_64::_mm_getcsr() } & 0xffc0;
    channels as u64 | u64::from(mode) << 4
}

impl Drop for Packet {
    fn drop(&mut self) {
        self.room.0.fetch_sub(self.bytes, Relaxed);
    }
}

/// The bit of the calling thread in [`Packet::threads`].
fn thread_bit() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    thread_local!(static BIT: u32 = 1 << (NEXT.fetch_add(1, Relaxed) % 32));
    BIT.with(|bit| *bit)
}

/// The packets found by what they follow, in the order they were last met.
struct Kept {
    by_link: HashMap<u64, u32>,
    slots: Vec<Slot>,
    free: Vec<u32>,
    newest: u32,
    oldest: u32,
}

struct Slot {
    link: u64,
    packet: Option<Arc<Packet>>,
    newer: u32,
    older: u32,
}

const NONE: u32 = u32::MAX;

impl Kept {
    fn new() -> Kept {
        Kept {
            by_link: HashMap::with_capacity(MOST),
            slots: Vec::with_capacity(MOST),
            free: Vec::with_capacity(MOST),
            newest: NONE,
            oldest: NONE,
        }
    }

    fn unlink(&mut self, at: u32) {
        let Slot { newer, older, .. } = self.slots[at as usize];
        match newer {
            NONE => self.newest = older,
            n => self.slots[n as usize].older = older,
        }
        match older {
            NONE => self.oldest = newer,
            o => self.slots[o as usize].newer = newer,
        }
    }

    fn put_newest(&mut self, at: u32) {
        let was = std::mem::replace(&mut self.newest, at);
        let slot = &mut self.slots[at as usize];
        (slot.newer, slot.older) = (NONE, was);
        match was {
            NONE => self.oldest = at,
            w => self.slots[w as usize].newer = at,
        }
    }

    /// The packet `data` after the packet `after`, now the one last met.
    fn find(&mut self, link: u64, after: u64, data: &[u8]) -> Option<Arc<Packet>> {
        let at = *self.by_link.get(&link)?;
        let packet = self.slots[at as usize].packet.as_ref()?;
        if packet.after != after || *packet.data != *data {
            return None;
        }
        let packet = Arc::clone(packet);
        self.unlink(at);
        self.put_newest(at);
        Some(packet)
    }

    /// Takes out the packet met longest ago.
    fn drop_oldest(&mut self) -> bool {
        let at = self.oldest;
        if at == NONE {
            return false;
        }
        self.unlink(at);
        let slot = &mut self.slots[at as usize];
        slot.packet = None;
        let link = slot.link;
        self.by_link.remove(&link);
        self.free.push(at);
        true
    }

    /// Keeps `packet` under `link`, in place of one there that follows a
    /// packet no longer kept.
    fn put(&mut self, link: u64, packet: Arc<Packet>) {
        if let Some(&at) = self.by_link.get(&link) {
            self.unlink(at);
            self.slots[at as usize].packet = Some(packet);
            self.put_newest(at);
            return;
        }
        if self.free.is_empty() && self.slots.len() == MOST {
            self.drop_oldest();
        }
        let slot = Slot { link, packet: Some(packet), newer: NONE, older: NONE };
        let at = match self.free.pop() {
            Some(at) => {
                self.slots[at as usize] = slot;
                at
            }
            None => {
                self.slots.push(slot);
                self.slots.len() as u32 - 1
            }
        };
        self.by_link.insert(link, at);
        self.put_newest(at);
    }
}

/// Which packets were met since their place was last taken: half of the hash
/// of each with all those before it in its sound, at the place the other half
/// gives.
struct Met(Box<[AtomicU32]>);

impl Met {
    fn new(places: usize) -> Met {
        assert!(places.is_power_of_two());
        Met((0..places).map(|_| AtomicU32::new(0)).collect())
    }

    /// Whether it was met before; from now on it was.
    fn before(&self, link: u64) -> bool {
        let half = (link >> 32) as u32 | 1;
        self.0[link as usize & (self.0.len() - 1)].swap(half, Relaxed) == half
    }
}

pub(super) struct Clips {
    kept: Mutex<Kept>,
    room: Arc<Room>,
    budget: usize,
    next: AtomicU64,
    met: Met,
}

impl Clips {
    fn new(budget: usize, met: usize) -> Clips {
        Clips {
            kept: Mutex::new(Kept::new()),
            room: Arc::default(),
            budget,
            next: AtomicU64::new(FIRST_ID),
            met: Met::new(met),
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn held(&self) -> usize {
        self.room.0.load(Relaxed)
    }

    /// Keeps `data`, which `decoder` just decoded into `pcm` after the packet
    /// `after`, or gives the same one another thread kept meanwhile. None if
    /// there is no room for it.
    fn keep(
        &self,
        link: u64,
        after: Option<&Arc<Packet>>,
        data: &[u8],
        pcm: &[f32],
        decoder: &Decoder,
        met: bool,
    ) -> Option<Arc<Packet>> {
        /// What a packet takes beside its bytes and sound: itself, its places
        /// in [`Kept`] and what the allocator adds.
        const BESIDE: usize = size_of::<Packet>() + 160;
        let nth = after.map_or(0, |p| p.nth) + 1;
        let state = nth.is_multiple_of(STATE_EVERY).then(|| decoder.state());
        let bytes = BESIDE + data.len() + size_of_val(pcm) + state.as_ref().map_or(0, State::bytes);
        if !met && self.held() + bytes > self.budget {
            return None;
        }
        self.room.0.fetch_add(bytes, Relaxed);
        let packet = Arc::new(Packet {
            id: self.next.fetch_add(1, Relaxed),
            after: after_id(after, decoder.channels()),
            before: if state.is_some() { None } else { after.cloned() },
            nth,
            data: data.into(),
            pcm: pcm.into(),
            state,
            threads: AtomicU32::new(thread_bit()),
            room: Arc::clone(&self.room),
            bytes,
        });
        let mut kept = self.kept();
        if let Some(there) = kept.find(link, packet.after, data) {
            return Some(there);
        }
        for _ in 0..MOST_GONE {
            if self.held() <= self.budget || !kept.drop_oldest() {
                break;
            }
        }
        if self.held() > self.budget {
            return None;
        }
        kept.put(link, Arc::clone(&packet));
        Some(packet)
    }
}

/// What a packet kept after `after` has for it: its id, or the start of the
/// sound it begins.
fn after_id(after: Option<&Arc<Packet>>, channels: usize) -> u64 {
    after.map_or_else(|| start_id(channels), |p| p.id)
}

/// Where in the kept packets a stream is.
enum Place {
    /// Activated or reset, with no packet since.
    Start,
    /// It had the packet and all before it. `caught_up`: from its own
    /// decoder, which is there; else the decoder is behind.
    At { packet: Arc<Packet>, caught_up: bool },
    /// Its own decoder alone knows.
    Alone,
}

/// A stream's packets since it was activated or reset.
pub(super) struct Heard {
    place: Place,
    /// The hash of them all, with what stands before them ([`start_id`]).
    link: u64,
    /// `CAIPI_TITLE_TASKS_CHECK=1`: a decoder given every packet.
    check: Option<Box<(Decoder, Vec<f32>)>>,
}

impl Heard {
    pub(super) fn new() -> Heard {
        Heard { place: Place::Start, link: 0, check: None }
    }

    /// The stream's decoder was reset.
    pub(super) fn reset(&mut self) {
        *self = Heard::new();
    }

    /// What `data`, the stream's next packet, decodes to: every frame of it,
    /// interleaved, in `pcm` or in the packet kept. None if it is not one the
    /// decoder takes. `decoder` is the stream's, reset when it was last
    /// activated or reset and touched by nothing else since.
    pub(super) fn decode<'a>(
        &'a mut self,
        clips: &Clips,
        on: bool,
        decoder: &mut Decoder,
        data: &[u8],
        pcm: &'a mut Vec<f32>,
    ) -> Option<&'a [f32]> {
        if title_tasks::checking() && matches!(self.place, Place::Start) {
            self.check = Decoder::new(48_000, decoder.channels()).ok().map(|d| Box::new((d, Vec::new())));
        }
        let sound = step(&mut self.place, &mut self.link, clips, on, decoder, data, pcm);
        if let Some(check) = &mut self.check
            && CHECK.due()
        {
            let (own, scratch) = &mut **check;
            let alone = decoded(own, data, scratch);
            let same = match (sound, alone) {
                (Some(a), Some(b)) => same_bits(a, b),
                (a, b) => a.is_none() && b.is_none(),
            };
            CHECK.found(same, || {
                format!("({} bytes, {:?} samples, {:?} alone)", data.len(), sound.map(<[f32]>::len), alone.map(<[f32]>::len))
            });
        }
        sound
    }
}

fn same_bits(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits())
}

/// The item's switch as it is now.
pub(super) fn on() -> bool {
    ITEM.on()
}

/// `data` through `decoder` alone, into `pcm`.
fn decoded<'a>(decoder: &mut Decoder, data: &[u8], pcm: &'a mut Vec<f32>) -> Option<&'a [f32]> {
    let channels = decoder.channels();
    let needed = MAX_FRAMES * channels;
    if pcm.len() < needed {
        pcm.resize(needed, 0.0);
    }
    let frames = decoder.decode(data, MAX_FRAMES, &mut pcm[..needed]).ok()?;
    Some(&pcm[..frames * channels])
}

fn step<'a>(
    place: &'a mut Place,
    link: &mut u64,
    clips: &Clips,
    on: bool,
    decoder: &mut Decoder,
    data: &[u8],
    pcm: &'a mut Vec<f32>,
) -> Option<&'a [f32]> {
    let mut h = DefaultHasher::new();
    if matches!(place, Place::Start) {
        *link = start_id(decoder.channels());
    }
    (*link, data).hash(&mut h);
    *link = h.finish();
    let met = clips.met.before(*link);
    PACKETS.add(1);
    if met {
        REPEATED.add(1);
    }
    let nth = match place {
        Place::Start => 1,
        Place::At { packet, .. } => packet.nth + 1,
        Place::Alone => return decoded(decoder, data, pcm),
    };
    let follow = on && nth <= LONGEST;
    if follow {
        let after = match place {
            Place::At { packet, .. } => packet.id,
            _ => after_id(None, decoder.channels()),
        };
        let found = clips.kept().find(*link, after, data);
        if let Some(packet) = found {
            SERVED.add(1);
            let bit = thread_bit();
            if packet.threads.load(Relaxed) & bit == 0 {
                packet.threads.fetch_or(bit, Relaxed);
                ACROSS.add(1);
            }
            *place = Place::At { packet, caught_up: false };
            let Place::At { packet, .. } = place else { unreachable!() };
            return Some(&packet.pcm);
        }
    }
    let before = match std::mem::replace(place, Place::Alone) {
        Place::At { packet, caught_up } => {
            if !caught_up {
                CAUGHT_UP.add(1);
                AGAIN.add(catch_up(decoder, &packet, pcm));
            }
            Some(packet)
        }
        _ => None,
    };
    let sound = decoded(decoder, data, pcm)?;
    if follow && let Some(packet) = clips.keep(*link, before.as_ref(), data, sound, decoder, met) {
        *place = Place::At { packet, caught_up: true };
    }
    HELD.set((clips.held() >> 10) as u64);
    Some(sound)
}

/// Brings `decoder` to where it would be after `packet` and all those before
/// it, from the nearest state kept or from the start of the sound: the
/// packets it decoded for that.
fn catch_up(decoder: &mut Decoder, packet: &Arc<Packet>, pcm: &mut Vec<f32>) -> u64 {
    let mut again = Vec::with_capacity(STATE_EVERY as usize);
    let mut at = Some(packet);
    let state = loop {
        let Some(packet) = at else { break None };
        if packet.state.is_some() {
            break packet.state.as_ref();
        }
        again.push(packet);
        at = packet.before.as_ref();
    };
    // Neither fails: the state is of a decoder like it, by the channels every
    // sound's first packet is kept under, and a live decoder takes a reset.
    let taken = match state {
        Some(state) => decoder.set_state(state),
        None => decoder.reset_state(),
    };
    debug_assert_eq!(taken, Ok(()));
    for packet in again.iter().rev() {
        let sound = decoded(decoder, &packet.data, pcm);
        debug_assert!(sound.is_some_and(|sound| same_bits(sound, &packet.pcm)));
    }
    again.len() as u64
}

#[cfg(test)]
#[path = "clips/tests.rs"]
mod tests;
