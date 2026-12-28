//! The decoded-result store: the bytes a BCPack request with a file source
//! decoded to, kept across runs so that the same request again is a read
//! of the store and a copy, with no inflate and no BCPack decode.
//!
//! An entry is keyed by what decides its bytes: the file as the title
//! opened it (its path, size and modification time), the source offset and
//! size, the size between the zlib and BCPack stages (with zlib), the
//! options' decoding bits and the destination size. A request from a
//! memory source is never served, and a decode that failed is never
//! stored.
//!
//! Two files in `dstorage` of the cache: `data.bin`, records appended one
//! after another (magic, path length, key, path, decoded bytes), and
//! `index.bin`, one fixed record per entry (key, where its data record
//! starts, its lengths, the decoded bytes' CRC-32, the record's own CRC-32),
//! written after the data record. Both start with the store's identity: a
//! magic and the BLAKE3 of the store's format, the BCPack decoder's source
//! and tables, and this module's sources; another identity empties both.
//! At the start the index is read whole: a record whose CRC fails or that
//! points past the data is ignored, a torn record at the end and data no
//! record names (a run killed while writing) are cut off. A hit reads the
//! record and checks its magic, key and path before it is served, and the
//! CRC of its bytes for a zlib entry (for every entry with
//! `CAIPI_DSTORAGE_CACHE_VERIFY=1`); one that fails is dropped from the
//! index and decoded again.
//!
//! Entries are written by one thread from a queue of at most 256 MiB of
//! decoded bytes; a result that does not fit is not stored (counted). The
//! store stops taking entries at `CAIPI_DSTORAGE_CACHE_GB` of data
//! (256 by default), or sooner when storing more would leave its drive
//! with less than [`KEEP_FREE`] free ([`Room`]).
//!
//! `CAIPI_DSTORAGE_CACHE_ZLIB=<GB>` (unset or 0: off, as before) keeps zlib
//! requests without BCPack as well, up to that many GB of their own records
//! (counted apart from the BCPack ones, which do not take from it): the
//! same keys, files and checks, the inflated bytes in place of the decoded
//! ones. A hit is a read of the store instead of a read of the source and
//! its inflate. Its progress is said in the log every 2 GB stored or served.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};

use super::{BCPACK, MEMORY_SOURCE, Request, ZLIB};

/// `CAIPI_DSTORAGE_CACHE_CHECK=1`, diagnostics builds: a hit is decoded
/// as well and the two compared.
pub(crate) fn check() -> bool {
    static CHECK: OnceLock<bool> = OnceLock::new();
    cfg!(feature = "diagnostics")
        && *CHECK.get_or_init(|| std::env::var_os("CAIPI_DSTORAGE_CACHE_CHECK").is_some_and(|v| v == "1"))
}

const MAGIC: &[u8; 16] = b"caipi dstorage\0\0";
/// The magic of this program's versions before it had this name: the same two
/// files otherwise, and tens of GB that a PC took hours to decode. They are read
/// and added to as they are.
/// (Its FNV-1a: the magic itself is not needed to know it.)
const EARLIER: u64 = 0xc7c5ec6e2e8ab35b;
/// And their identity: that of the decoder of this version, whose code and tables are the same ones (the identity goes by the source's text, and the name
/// stands in that). When the decoder changes for good, this goes.
const EARLIER_IDENTITY: [u8; 32] = [
    0x82, 0x2f, 0x38, 0x15, 0xa8, 0x6d, 0x1d, 0x9f, 0x3c, 0x90, 0xfe, 0xe1, 0xd2, 0x76, 0x53, 0xb1, 0x55, 0xf3, 0x3d, 0x5c, 0x56, 0xb3, 0xf2, 0x3e, 0x70, 0x02,
    0x26, 0xfb, 0x6f, 0xfa, 0x8d, 0xaa,
];
/// The layout of the two files.
const FORMAT: u32 = 1;
/// Magic and identity.
const HEADER: u64 = 48;
const KEY: usize = 48;
/// Key, data offset, path length, decoded length, decoded CRC, own CRC.
const INDEX_RECORD: usize = KEY + 8 + 4 + 4 + 4 + 4;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"LDSR");
/// Magic, path length, key.
const RECORD_HEAD: usize = 4 + 4 + KEY;
/// Decoded bytes waiting for the writer.
const QUEUE_BYTES: u64 = 256 << 20;
const DEFAULT_CAP_GB: u64 = 256;
/// What the store leaves free on its drive: the rest of the cache, the
/// logs and a page file on the same drive need room too, and a full drive
/// fails far from the store.
const KEEP_FREE: u64 = 10 << 30;
/// Bytes stored between two looks at the drive's free space.
const LOOK_EVERY: u64 = 256 << 20;
/// Largest thread-local read/write scratch buffer retained between requests.
const SCRATCH_RETAIN_CAP: usize = 8 << 20;
/// Payloads up to this size are merged with their record header into one write.
const WRITE_MERGE_MAX: usize = 16 << 10;
/// Records read per chunk when loading `index.bin` at startup (~64 KiB).
const INDEX_CHUNK_RECORDS: usize = 910;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

/// Not opened yet, being read, serving, or failed to open or closed again
/// (nothing served or stored).
const OFF: u8 = 0;
const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;
static STATE: AtomicU8 = AtomicU8::new(OFF);
/// Cleared when a write fails or the cap is reached: nothing more is stored.
static WRITING: AtomicBool = AtomicBool::new(true);
static FULL: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicU64 = AtomicU64::new(0);

// Counts since the last report (the last two are the store's size).
static HITS: AtomicU64 = AtomicU64::new(0);
static HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static BAD: AtomicU64 = AtomicU64::new(0);
static MEMORY: AtomicU64 = AtomicU64::new(0);
static UNREADY: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_FILE: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static STORED_BYTES: AtomicU64 = AtomicU64::new(0);
static DUPLICATES: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static OVER_CAP: AtomicU64 = AtomicU64::new(0);
static CHECKED: AtomicU64 = AtomicU64::new(0);
static DIFFERENT: AtomicU64 = AtomicU64::new(0);
static ENTRIES: AtomicU64 = AtomicU64::new(0);
static DATA_END: AtomicU64 = AtomicU64::new(0);

// zlib requests (`CAIPI_DSTORAGE_CACHE_ZLIB`), this run, for the log.
static ZLIB_STORED: AtomicU64 = AtomicU64::new(0);
static ZLIB_SERVED: AtomicU64 = AtomicU64::new(0);
static ZLIB_HITS: AtomicU64 = AtomicU64::new(0);
static ZLIB_MISSES: AtomicU64 = AtomicU64::new(0);
static ZLIB_DROPPED: AtomicU64 = AtomicU64::new(0);
static ZLIB_OVER_CAP: AtomicU64 = AtomicU64::new(0);
/// The log line's step: every 2 GB stored or served.
const ZLIB_STEP_SHIFT: u32 = 31;

#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

type IndexMap = HashMap<Key, Loc, BuildHasherDefault<KeyHasher>>;

struct Store {
    data: PathBuf,
    cap: u64,
    /// By the exact 48-byte request key: where the entry's data record is.
    index: RwLock<IndexMap>,
    queue: Mutex<VecDeque<Entry>>,
    wake: Condvar,
    /// The most bytes of zlib-only records (0: such requests are not kept).
    zlib_cap: u64,
    /// The bytes of zlib-only records in the store.
    zlib_bytes: AtomicU64,
    /// Set when a zlib-only record would pass `zlib_cap`: none more is kept.
    zlib_full: AtomicBool,
}

impl Store {
    fn new(dir: &Path, cap: u64) -> Self {
        Self {
            data: dir.join("data.bin"),
            cap,
            index: RwLock::new(IndexMap::default()),
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            zlib_cap: 0,
            zlib_bytes: AtomicU64::new(0),
            zlib_full: AtomicBool::new(false),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Loc {
    offset: u64,
    path_len: u32,
    len: u32,
    crc: u32,
}

impl Loc {
    fn record_len(&self) -> u64 {
        (RECORD_HEAD + self.path_len as usize + self.len as usize) as u64
    }
}

struct Entry {
    key: Key,
    path: Box<str>,
    bytes: Kept,
}

static STORE: OnceLock<Store> = OnceLock::new();
/// The thread that reads the store and then writes it: it has the two files.
static THREAD: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

fn parse_cap_bytes(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_GB)
        .saturating_mul(1 << 30)
}

/// `CAIPI_DSTORAGE_CACHE_ZLIB`'s GB as bytes; unset or not a number: 0 (off).
fn parse_zlib_cap_bytes(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0)
        .saturating_mul(1 << 30)
}

/// Keeps decoded results in `dir` (a folder of the cache) across runs. The
/// store is read on a thread of its own; until it is, nothing is served.
pub(crate) fn open(dir: PathBuf) {
    let cap = parse_cap_bytes(std::env::var("CAIPI_DSTORAGE_CACHE_GB").ok().as_deref());
    let mut store = Store::new(&dir, cap);
    store.zlib_cap = parse_zlib_cap_bytes(std::env::var("CAIPI_DSTORAGE_CACHE_ZLIB").ok().as_deref());
    if STORE.set(store).is_err() {
        return;
    }
    STATE.store(LOADING, Release);
    let started = std::thread::Builder::new()
        .name("dstorage store".into())
        .spawn(move || {
            let Some(store) = STORE.get() else { return };
            match load(store, &dir) {
                Ok(files) => {
                    STATE.store(READY, Release);
                    write(store, files);
                }
                Err(error) => {
                    STATE.store(FAILED, Release);
                    tracing::warn!(dir = %dir.display(), %error, "dstorage store: cannot be opened; nothing is stored or served");
                }
            }
        });
    match started {
        Ok(thread) => *THREAD.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread),
        Err(_) => STATE.store(FAILED, Release),
    }
}

/// Lets go of the two files, which one process at a time can have: back from
/// here, another one can open them. This one serves and stores nothing more,
/// and what still waits for the writer is not stored.
pub(crate) fn close() {
    let Some(thread) = THREAD.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    if let Some(store) = STORE.get() {
        // Under the queue's lock: the writer looks there before it waits.
        let queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
        WRITING.store(false, Release);
        drop(queue);
        store.wake.notify_all();
    }
    // (A store still being read is read to its end first.)
    let _ = thread.join();
    STATE.store(FAILED, Release);
}

/// The store's identity: its format and the decoder (its source and
/// tables), which fix an entry's bytes. A change to what a key means or
/// to the stages before the decoder (`super::unpacked_source`) raises
/// [`FORMAT`].
fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&FORMAT.to_le_bytes());
    for part in caipi_formats::bcpack::IDENTITY {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    // the A/B switch changes what the decoder writes for BC7
    hash.update(&[u8::from(caipi_formats::bcpack::old_bc7_reading())]);
    *hash.finalize().as_bytes()
}

/// The open data and index files and where each ends.
struct Files {
    data: std::fs::File,
    index: std::fs::File,
    data_end: u64,
    index_end: u64,
}

/// How far the data may grow and still leave [`KEEP_FREE`] on the drive,
/// as of the last look at its free space; looked at again once
/// [`LOOK_EVERY`] more is stored. A drive whose free space cannot be
/// asked takes nothing more.
struct Room {
    /// Where the data may end.
    limit: u64,
    /// Where the data ends when the free space is looked at again.
    look_at: u64,
}

impl Room {
    /// Nothing looked at yet: the first entry looks.
    fn new() -> Self {
        Self { limit: 0, look_at: 0 }
    }

    /// Whether `len` more bytes after `end` leave the drive [`KEEP_FREE`],
    /// with `free` asked when it is time to look.
    fn allows(&mut self, end: u64, len: u64, free: impl FnOnce() -> Option<u64>) -> bool {
        let after = end.saturating_add(len);
        if after > self.look_at {
            self.limit = free().map_or(end, |free| end.saturating_add(free.saturating_sub(KEEP_FREE)));
            self.look_at = end.saturating_add(LOOK_EVERY);
        }
        after <= self.limit
    }
}

fn read_all_at(file: &std::fs::File, mut out: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !out.is_empty() {
        match file.seek_read(out, at)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                out = &mut out[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn write_all_at(file: &std::fs::File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &b| (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// Whether this header is one of [`EARLIER`]'s that this version reads. (Not with the other way to read BC7, which that identity does not name.)
fn earlier(header: &[u8; HEADER as usize]) -> bool {
    fnv1a(&header[..16]) == EARLIER && header[16..] == EARLIER_IDENTITY[..] && !caipi_formats::bcpack::old_bc7_reading()
}

/// The header this version writes.
fn own_header() -> [u8; HEADER as usize] {
    let mut header = [0u8; HEADER as usize];
    header[..16].copy_from_slice(MAGIC);
    header[16..].copy_from_slice(&identity());
    header
}

/// How many entries the store in `dir` has if this version reads it, looked at without changing it: one that it does not read would be emptied by
/// opening it ([`load`]), which is for the program's own directory and not for another version's that somebody points at.
pub fn entries_that_fit(dir: &Path) -> Option<u64> {
    let own = own_header();
    let fits = |name: &str| {
        let file = std::fs::File::open(dir.join(name)).ok()?;
        let mut found = [0u8; HEADER as usize];
        read_all_at(&file, &mut found, 0).ok()?;
        (found == own || earlier(&found)).then(|| file.metadata().map_or(0, |m| m.len()))
    };
    fits("data.bin")?;
    Some((fits("index.bin")? - HEADER) / INDEX_RECORD as u64)
}

/// Opens the two files (emptied if another identity made them) and reads
/// the index.
fn load(store: &Store, dir: &Path) -> std::io::Result<Files> {
    let open = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            // A second process does not write the same store.
            .share_mode(FILE_SHARE_READ)
            .open(dir.join(name))
    };
    let (data, index) = (open("data.bin")?, open("index.bin")?);
    let header = own_header();
    let ours = |file: &std::fs::File| {
        let mut found = [0u8; HEADER as usize];
        read_all_at(file, &mut found, 0).is_ok() && (found == header || earlier(&found))
    };
    if !(ours(&data) && ours(&index)) {
        let had = data.metadata()?.len();
        data.set_len(0)?;
        index.set_len(0)?;
        write_all_at(&data, &header, 0)?;
        write_all_at(&index, &header, 0)?;
        tracing::info!(
            dir = %dir.display(),
            emptied_mb = had >> 20,
            "dstorage store: new (another decoder, format or none before)"
        );
        return Ok(Files {
            data,
            index,
            data_end: HEADER,
            index_end: HEADER,
        });
    }
    let data_len = data.metadata()?.len();
    let index_len = index.metadata()?.len();
    let whole = (index_len - HEADER) as usize / INDEX_RECORD;
    let mut map = IndexMap::with_capacity_and_hasher(whole, Default::default());
    let (mut data_end, mut bad) = (HEADER, 0u64);
    let mut chunk = vec![0u8; INDEX_CHUNK_RECORDS.min(whole.max(1)) * INDEX_RECORD];
    let mut remaining = whole;
    let mut at = HEADER;
    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let bytes = take * INDEX_RECORD;
        read_all_at(&index, &mut chunk[..bytes], at)?;
        for record in chunk[..bytes].chunks_exact(INDEX_RECORD) {
            let word = |off: usize| u32::from_le_bytes(record[off..off + 4].try_into().unwrap_or_default());
            let own = word(INDEX_RECORD - 4);
            let loc = Loc {
                offset: u64::from_le_bytes(record[KEY..KEY + 8].try_into().unwrap_or_default()),
                path_len: word(KEY + 8),
                len: word(KEY + 12),
                crc: word(KEY + 16),
            };
            if zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]) != own
                || loc.offset < HEADER
                || loc.offset.saturating_add(loc.record_len()) > data_len
            {
                bad += 1;
                continue;
            }
            let key = Key(record[..KEY].try_into().unwrap_or([0; KEY]));
            // A later record of a key (one stored again after a bad read) wins.
            map.insert(key, loc);
            data_end = data_end.max(loc.offset + loc.record_len());
        }
        remaining -= take;
        at += bytes as u64;
    }
    let index_end = HEADER + (whole * INDEX_RECORD) as u64;
    if index_len > index_end {
        index.set_len(index_end)?;
    }
    if data_len > data_end {
        data.set_len(data_end)?;
    }
    let zlib: u64 = map
        .iter()
        .filter(|(key, _)| key.zlib_only())
        .map(|(_, loc)| loc.record_len())
        .sum();
    store.zlib_bytes.store(zlib, Relaxed);
    ENTRIES.store(map.len() as u64, Relaxed);
    DATA_END.store(data_end, Relaxed);
    tracing::info!(
        dir = %dir.display(),
        entries = map.len(),
        mb = data_end >> 20,
        cap_gb = store.cap >> 30,
        zlib_mb = zlib >> 20,
        zlib_cap_gb = store.zlib_cap >> 30,
        bad_records = bad,
        torn_index_bytes = index_len - index_end,
        unindexed_data_bytes = data_len - data_end,
        "dstorage store: read"
    );
    *store.index.write().unwrap_or_else(|e| e.into_inner()) = map;
    Ok(Files {
        data,
        index,
        data_end,
        index_end,
    })
}

enum WriteOutcome {
    Stored,
    Duplicate,
    OverCap,
    /// A zlib-only record past `zlib_cap` (the store still takes BCPack).
    ZlibOverCap,
    Oversized,
}

/// Appends one entry to `files` and publishes it into `store.index`, reusing
/// `write_buf` across calls to avoid per-entry heap allocations and extra
/// `seek_write` syscalls.
fn append_entry(
    store: &Store,
    files: &mut Files,
    entry: &Entry,
    write_buf: &mut Vec<u8>,
) -> std::io::Result<WriteOutcome> {
    if store.index.read().unwrap_or_else(|e| e.into_inner()).contains_key(&entry.key) {
        return Ok(WriteOutcome::Duplicate);
    }
    let bytes = &entry.bytes.0;
    let (Ok(path_len), Ok(len)) = (u32::try_from(entry.path.len()), u32::try_from(bytes.len())) else {
        return Ok(WriteOutcome::Oversized);
    };
    let loc = Loc {
        offset: files.data_end,
        path_len,
        len,
        crc: zlib_rs::crc32::crc32(0, bytes),
    };
    if files.data_end.saturating_add(loc.record_len()) > store.cap {
        return Ok(WriteOutcome::OverCap);
    }
    let zlib = entry.key.zlib_only();
    if zlib && store.zlib_bytes.load(Relaxed).saturating_add(loc.record_len()) > store.zlib_cap {
        return Ok(WriteOutcome::ZlibOverCap);
    }
    let head_len = RECORD_HEAD + entry.path.len();
    let merge = bytes.len() <= WRITE_MERGE_MAX;
    write_buf.clear();
    write_buf.reserve(if merge { head_len + bytes.len() } else { head_len });
    write_buf.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
    write_buf.extend_from_slice(&loc.path_len.to_le_bytes());
    write_buf.extend_from_slice(&entry.key.0);
    write_buf.extend_from_slice(entry.path.as_bytes());
    if merge {
        write_buf.extend_from_slice(bytes);
    }
    let mut record = [0u8; INDEX_RECORD];
    record[..KEY].copy_from_slice(&entry.key.0);
    record[KEY..KEY + 8].copy_from_slice(&loc.offset.to_le_bytes());
    record[KEY + 8..KEY + 12].copy_from_slice(&loc.path_len.to_le_bytes());
    record[KEY + 12..KEY + 16].copy_from_slice(&loc.len.to_le_bytes());
    record[KEY + 16..KEY + 20].copy_from_slice(&loc.crc.to_le_bytes());
    let own = zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]);
    record[INDEX_RECORD - 4..].copy_from_slice(&own.to_le_bytes());

    if merge {
        write_all_at(&files.data, write_buf, loc.offset)?;
    } else {
        write_all_at(&files.data, write_buf, loc.offset)?;
        write_all_at(&files.data, bytes, loc.offset + head_len as u64)?;
    }
    write_all_at(&files.index, &record, files.index_end)?;
    if write_buf.capacity() > SCRATCH_RETAIN_CAP {
        *write_buf = Vec::new();
    }
    files.data_end += loc.record_len();
    files.index_end += INDEX_RECORD as u64;
    let entries = {
        let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
        index.insert(entry.key, loc);
        index.len()
    };
    STORED.fetch_add(1, Relaxed);
    STORED_BYTES.fetch_add(u64::from(loc.len), Relaxed);
    ENTRIES.store(entries as u64, Relaxed);
    DATA_END.store(files.data_end, Relaxed);
    if zlib {
        store.zlib_bytes.fetch_add(loc.record_len(), Relaxed);
        zlib_step(&ZLIB_STORED, u64::from(loc.len), store);
    }
    Ok(WriteOutcome::Stored)
}

/// Adds `bytes` to one of the zlib counts and says the zlib line when that
/// count passes a step.
fn zlib_step(count: &AtomicU64, bytes: u64, store: &Store) {
    let before = count.fetch_add(bytes, Relaxed);
    if before >> ZLIB_STEP_SHIFT != (before + bytes) >> ZLIB_STEP_SHIFT {
        zlib_line(store, "dstorage store: zlib");
    }
}

/// zlib-only requests this run: stored, served from the store, and what
/// was not stored.
fn zlib_line(store: &Store, what: &str) {
    let gb = |b: u64| format!("{:.2}", b as f64 / 1e9);
    tracing::info!(
        stored_gb = gb(ZLIB_STORED.load(Relaxed)),
        served_gb = gb(ZLIB_SERVED.load(Relaxed)),
        served = ZLIB_HITS.load(Relaxed),
        not_found = ZLIB_MISSES.load(Relaxed),
        not_stored_queue_full = ZLIB_DROPPED.load(Relaxed),
        not_stored_over_cap = ZLIB_OVER_CAP.load(Relaxed),
        in_store_gb = gb(store.zlib_bytes.load(Relaxed)),
        cap_gb = store.zlib_cap >> 30,
        "{what} (this run)"
    );
}

/// The writer: appends each queued entry not already stored, data record
/// first, then its index record, then makes it visible. Stops cleanly after
/// any write error so late-enqueued entries do not overwrite or spam logs.
fn write(store: &Store, mut files: Files) {
    let mut write_buf = Vec::new();
    let mut room = Room::new();
    let dir = store.data.parent().map(Path::to_path_buf).unwrap_or_default();
    loop {
        let entry = {
            let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if !WRITING.load(Acquire) {
                    queue.clear();
                    return;
                }
                match queue.pop_front() {
                    Some(entry) => break entry,
                    None => queue = store.wake.wait(queue).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        let len = (RECORD_HEAD + entry.path.len() + entry.bytes.0.len()) as u64;
        if !room.allows(files.data_end, len, || crate::modules::storage::disk_free(&dir)) {
            if !FULL.swap(true, Relaxed) {
                tracing::warn!(
                    dir = %dir.display(),
                    gb = files.data_end >> 30,
                    keep_free_gb = KEEP_FREE >> 30,
                    "dstorage store: its drive is nearly full; nothing more is stored"
                );
            }
            OVER_CAP.fetch_add(1, Relaxed);
            continue;
        }
        match append_entry(store, &mut files, &entry, &mut write_buf) {
            Ok(WriteOutcome::Stored) => {}
            Ok(WriteOutcome::Duplicate) => {
                DUPLICATES.fetch_add(1, Relaxed);
            }
            Ok(WriteOutcome::OverCap) => {
                if !FULL.swap(true, Relaxed) {
                    tracing::debug!(
                        cap_gb = store.cap >> 30,
                        "dstorage store: full (CAIPI_DSTORAGE_CACHE_GB); nothing more is stored"
                    );
                }
                OVER_CAP.fetch_add(1, Relaxed);
            }
            Ok(WriteOutcome::ZlibOverCap) => {
                ZLIB_OVER_CAP.fetch_add(1, Relaxed);
                if !store.zlib_full.swap(true, Relaxed) {
                    zlib_line(store, "dstorage store: zlib full (CAIPI_DSTORAGE_CACHE_ZLIB); no more zlib is stored");
                }
            }
            Ok(WriteOutcome::Oversized) => {
                DROPPED.fetch_add(1, Relaxed);
            }
            Err(error) => {
                tracing::warn!(%error, "dstorage store: a write failed; nothing more is stored in this run");
                let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
                WRITING.store(false, Release);
                queue.clear();
                return;
            }
        }
    }
}

/// A file the title opened, as the store tells it apart: its path as the
/// title gave it (lower case), its size and its modification time.
pub(crate) struct FileId {
    path: Box<str>,
    path_hash: u64,
    size: u64,
    time: u64,
}

impl FileId {
    pub(crate) fn of(path: &str, file: &std::fs::File) -> Option<FileId> {
        let meta = file.metadata().ok()?;
        let path: Box<str> = path.to_lowercase().into();
        Some(FileId {
            path_hash: fnv(path.as_bytes()),
            path,
            size: meta.file_size(),
            time: meta.last_write_time(),
        })
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// What decides a request's decoded bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; KEY]);

impl Hash for Key {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        for chunk in self.0.chunks_exact(8) {
            state.write_u64(u64::from_le_bytes(chunk.try_into().unwrap_or_default()));
        }
    }
}

impl Key {
    /// A zlib request without BCPack (its decoding bits are `ZLIB` alone).
    fn zlib_only(&self) -> bool {
        u32::from_le_bytes(self.0[44..48].try_into().unwrap_or_default()) == ZLIB as u32
    }

    fn of(file: &FileId, request: &Request) -> Key {
        let mut key = [0u8; KEY];
        let decoding = request.options & (ZLIB | BCPACK);
        let intermediate = if decoding & ZLIB != 0 { request.intermediate_size } else { 0 };
        let words = [file.path_hash, file.size, file.time, request.offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let small = [request.source_size, intermediate, request.destination_size, decoding as u32];
        for (i, w) in small.iter().enumerate() {
            key[32 + i * 4..36 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        Key(key)
    }
}

/// A request the store could serve or keep.
pub(crate) struct Wanted<'a> {
    key: Key,
    file: &'a FileId,
}

/// The store's interest in a request: a BCPack request (with or without
/// zlib) from a file the store can tell apart, while the store is open.
/// zlib alone only with `CAIPI_DSTORAGE_CACHE_ZLIB`: a hit reads more bytes
/// than the source it saves, for the inflate it saves (in the opening's
/// scenes ~400 MB/s of it).
pub(crate) fn wanted<'a>(request: &Request, file: Option<&'a FileId>) -> Option<Wanted<'a>> {
    if request.options & BCPACK == 0
        && !(request.options & ZLIB != 0 && STORE.get().is_some_and(|s| s.zlib_cap > 0))
    {
        return None;
    }
    match STATE.load(Acquire) {
        LOADING | READY => {}
        _ => return None,
    }
    if request.options & MEMORY_SOURCE != 0 {
        MEMORY.fetch_add(1, Relaxed);
        return None;
    }
    let Some(file) = file else {
        UNKNOWN_FILE.fetch_add(1, Relaxed);
        return None;
    };
    Some(Wanted {
        key: Key::of(file, request),
        file,
    })
}

/// Whether a record of [`DIRECT_FROM`] bytes or more is read past the
/// system's file cache. Through it each read makes room there and copies out
/// of it, 0.2 processors driving fast (measured 12/23), for bytes that are
/// seldom read again while they would still be there.
static DIRECT: caipi_gpu::pack::Own = caipi_gpu::pack::Own::new("CAIPI_STREAM_DIRECT", caipi_gpu::pack::Part::Stream);
const DIRECT_FROM: usize = 64 << 10;
/// What such a read's place in the file, its size and its buffer are
/// multiples of (the largest sector of today's drives).
const SECTOR: usize = 4096;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
/// Reads past the cache that failed and went through it.
static DIRECT_FAILED: AtomicU64 = AtomicU64::new(0);

/// Per-thread reader handle and reusable scratch buffer for cache hits.
struct Reader {
    open: Option<(PathBuf, std::fs::File)>,
    /// The same file past the system's cache ([`DIRECT`]).
    direct: Option<(PathBuf, std::fs::File)>,
    scratch: Vec<u8>,
}

impl Reader {
    const fn new() -> Self {
        Self {
            open: None,
            direct: None,
            scratch: Vec::new(),
        }
    }

    fn file_for(&mut self, path: &Path) -> Option<&std::fs::File> {
        Self::handle(&mut self.open, path, 0)
    }

    /// The handle in `held` on the file at `path`, opened with `flags` at
    /// its first use.
    fn handle<'a>(held: &'a mut Option<(PathBuf, std::fs::File)>, path: &Path, flags: u32) -> Option<&'a std::fs::File> {
        let matches = held.as_ref().is_some_and(|(p, _)| p == path);
        if !matches {
            *held = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(flags)
                .open(path)
                .ok()
                .map(|file| (path.to_path_buf(), file));
        }
        held.as_ref().map(|(_, file)| file)
    }

    /// The `need` bytes at `offset` of the file read past the system's
    /// cache into `record`: where they begin in it, if they could be.
    fn read_direct(&mut self, path: &Path, record: &mut Vec<u8>, need: usize, offset: u64) -> Option<usize> {
        let file = Self::handle(&mut self.direct, path, FILE_FLAG_NO_BUFFERING)?;
        let head = (offset % SECTOR as u64) as usize;
        let len = (head + need).next_multiple_of(SECTOR);
        if record.len() < len + SECTOR {
            record.resize(len + SECTOR, 0);
        }
        let pad = record.as_ptr().align_offset(SECTOR);
        let into = record.get_mut(pad..pad + len)?;
        let mut done = 0;
        // (The file's last sector may come short, and ends the reading.)
        while done < head + need {
            match file.seek_read(&mut into[done..], offset - head as u64 + done as u64) {
                Ok(n) if n > 0 => done += n,
                _ => return None,
            }
            if done < head + need && !done.is_multiple_of(SECTOR) {
                return None;
            }
        }
        Some(pad + head)
    }

    fn return_scratch(&mut self, buf: Vec<u8>) {
        if buf.capacity() <= SCRATCH_RETAIN_CAP && buf.capacity() > self.scratch.capacity() {
            self.scratch = buf;
        }
    }
}

thread_local! {
    static READER: RefCell<Reader> = const { RefCell::new(Reader::new()) };
}

/// A stored result read back: the thread-local scratch buffer returned on
/// drop, and the slice of decoded bytes inside it.
pub(crate) struct Stored {
    record: Vec<u8>,
    start: usize,
    end: usize,
}

impl Stored {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.record[self.start..self.end]
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.record);
        if buf.capacity() <= SCRATCH_RETAIN_CAP && !buf.is_empty() {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut() {
                    reader.return_scratch(buf);
                }
            });
        }
    }
}

/// Why a stored result was not served: this thread has no handle on the
/// data file, or the record did not check (dropped from the index).
enum Unread {
    NoReader,
    Bad,
}

/// Decoded bytes held for the writer; their room in its queue is given
/// back when they are dropped.
pub(crate) struct Kept(Vec<u8>);

impl Drop for Kept {
    fn drop(&mut self) {
        PENDING.fetch_sub(self.0.len() as u64, Relaxed);
    }
}

impl Wanted<'_> {
    /// The stored result, checked, if there is one.
    pub(crate) fn get(&self) -> Option<Stored> {
        if STATE.load(Acquire) != READY {
            UNREADY.fetch_add(1, Relaxed);
            return None;
        }
        let store = STORE.get()?;
        self.get_from(store)
    }

    fn get_from(&self, store: &Store) -> Option<Stored> {
        let zlib = self.key.zlib_only();
        let Some(loc) = store.index.read().unwrap_or_else(|e| e.into_inner()).get(&self.key).copied() else {
            MISSES.fetch_add(1, Relaxed);
            if zlib {
                ZLIB_MISSES.fetch_add(1, Relaxed);
            }
            return None;
        };
        match self.read(store, loc) {
            Ok(stored) => {
                HITS.fetch_add(1, Relaxed);
                HIT_BYTES.fetch_add(u64::from(loc.len), Relaxed);
                if zlib {
                    ZLIB_HITS.fetch_add(1, Relaxed);
                    zlib_step(&ZLIB_SERVED, u64::from(loc.len), store);
                }
                Some(stored)
            }
            Err(Unread::NoReader) => {
                UNREADY.fetch_add(1, Relaxed);
                None
            }
            Err(Unread::Bad) => {
                BAD.fetch_add(1, Relaxed);
                let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
                if index.get(&self.key) == Some(&loc) {
                    index.remove(&self.key);
                }
                None
            }
        }
    }

    /// Reads and checks the record at `loc`, through this thread's own
    /// handle on the data file and reusable scratch buffer.
    fn read(&self, store: &Store, loc: Loc) -> Result<Stored, Unread> {
        let need = loc.record_len() as usize;
        let (mut record, read) = READER.with(|cell| {
            let mut reader = cell.borrow_mut();
            let mut record = std::mem::take(&mut reader.scratch);
            if need >= DIRECT_FROM && DIRECT.on() {
                if let Some(at) = reader.read_direct(&store.data, &mut record, need, loc.offset) {
                    return (record, Some((at, true)));
                }
                if DIRECT_FAILED.fetch_add(1, Relaxed) == 0 {
                    tracing::warn!("dstorage store: a read past the system's cache failed; read through it instead");
                }
            }
            let Some(file) = reader.file_for(&store.data) else {
                reader.return_scratch(record);
                return (Vec::new(), None);
            };
            if record.len() < need {
                record.resize(need, 0);
            }
            let ok = read_all_at(file, &mut record[..need], loc.offset).is_ok();
            (record, Some((0, ok)))
        });
        let Some((at, read)) = read else {
            return Err(Unread::NoReader);
        };
        let start = RECORD_HEAD + loc.path_len as usize;
        let slice = &record[at..at + need];
        let check_crc = match verify_hit_crc_mode() {
            0 => false,
            1 => true,
            _ => self.key.zlib_only(),
        };
        let ok = read
            && slice[..4] == RECORD_MAGIC.to_le_bytes()
            && slice[4..8] == loc.path_len.to_le_bytes()
            && slice[8..RECORD_HEAD] == self.key.0
            && slice[RECORD_HEAD..start] == *self.file.path.as_bytes()
            && (!check_crc || zlib_rs::crc32::crc32(0, &slice[start..]) == loc.crc);
        if ok {
            Ok(Stored { record, start: at + start, end: at + need })
        } else {
            READER.with(|cell| cell.borrow_mut().return_scratch(std::mem::take(&mut record)));
            Err(Unread::Bad)
        }
    }

    /// A copy of `bytes` for the writer, if its queue has room for them.
    pub(crate) fn keep(&self, bytes: &[u8]) -> Option<Kept> {
        if !WRITING.load(Acquire) || STATE.load(Acquire) == FAILED {
            return None;
        }
        if FULL.load(Relaxed) {
            OVER_CAP.fetch_add(1, Relaxed);
            return None;
        }
        let zlib = self.key.zlib_only();
        if zlib && STORE.get().is_some_and(|s| s.zlib_full.load(Relaxed)) {
            ZLIB_OVER_CAP.fetch_add(1, Relaxed);
            return None;
        }
        let n = bytes.len() as u64;
        if PENDING.fetch_add(n, Relaxed) + n > QUEUE_BYTES {
            PENDING.fetch_sub(n, Relaxed);
            DROPPED.fetch_add(1, Relaxed);
            if zlib {
                ZLIB_DROPPED.fetch_add(1, Relaxed);
            }
            return None;
        }
        Some(Kept(bytes.to_vec()))
    }

    /// Hands a request's decoded bytes (its decode and destination done) to
    /// the writer.
    pub(crate) fn put(self, bytes: Kept) {
        let Some(store) = STORE.get() else { return };
        let entry = Entry {
            key: self.key,
            path: self.file.path.clone(),
            bytes,
        };
        let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
        if !WRITING.load(Acquire) {
            return;
        }
        queue.push_back(entry);
        drop(queue);
        store.wake.notify_one();
    }

    /// The check's result: the stored bytes against a decode of the same
    /// request (`None`: the decode failed). The first mismatches are said.
    pub(crate) fn checked(&self, request: &Request, stored: &[u8], decoded: Option<&[u8]>) {
        CHECKED.fetch_add(1, Relaxed);
        if decoded == Some(stored) {
            return;
        }
        let n = DIFFERENT.fetch_add(1, Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            let first = decoded.map(|d| d.iter().zip(stored).position(|(a, b)| a != b));
            tracing::warn!(
                mismatches = n,
                path = &*self.file.path,
                offset = request.offset,
                source_size = request.source_size,
                destination_size = request.destination_size,
                options = format_args!("{:#x}", request.options),
                stored = stored.len(),
                decoded = ?decoded.map(<[u8]>::len),
                first_difference = ?first,
                "dstorage store: a stored result differs from its decode"
            );
        }
    }
}

/// The store's line of the diagnostics report.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let take = |a: &AtomicU64| a.swap(0, Relaxed);
    let state = match STATE.load(Acquire) {
        OFF => "off",
        LOADING => "being read",
        READY if FULL.load(Relaxed) => "full",
        READY if !WRITING.load(Acquire) => "on, not writing",
        READY => "on",
        _ => "failed",
    };
    let mb = |b: u64| b as f64 / 1e6;
    tracing::debug!(
        "dstorage store ({state}): requests served {} ({:.1} MB), not found {}, bad entries {}, \
         not looked up: memory source {}, store not read yet {}, file not known {}; stored {} ({:.1} MB), \
         already stored {}, not stored: writer's queue full {}, over the cap {}; in the store {} entries, \
         {:.2} GB; checked {}, different {}",
        take(&HITS),
        mb(take(&HIT_BYTES)),
        take(&MISSES),
        take(&BAD),
        take(&MEMORY),
        take(&UNREADY),
        take(&UNKNOWN_FILE),
        take(&STORED),
        mb(take(&STORED_BYTES)),
        take(&DUPLICATES),
        take(&DROPPED),
        take(&OVER_CAP),
        ENTRIES.load(Relaxed),
        DATA_END.load(Relaxed) as f64 / 1e9,
        take(&CHECKED),
        take(&DIFFERENT),
    );
}


/// `CAIPI_DSTORAGE_CACHE_VERIFY`:
/// - `1` / `on`: recompute full payload CRC-32 on every hit (BCPack + zlib).
/// - `0` / `off`: skip payload CRC-32 on all hits (faster zlib cache hits; header magic/key/path still verified).
/// - unset (default): verify zlib hits, skip BCPack hits.
fn verify_hit_crc_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("CAIPI_DSTORAGE_CACHE_VERIFY").as_deref().map(str::trim) {
        Ok("0" | "off" | "OFF" | "false") => 0,
        Ok("1" | "on" | "ON" | "true") => 1,
        _ => 2,
    })
}

/// Offline pre-warmer for all BCPack chunks inside `.ttpf` (`RDS5`) archives.
pub fn prewarm(game_dir: &Path, cache_dir: &Path, jobs: Option<usize>) -> std::io::Result<()> {
    use std::sync::atomic::AtomicUsize;

    struct ChunkJob {
        file_idx: usize,
        offset: u64,
        source_size: u32,
        dest_size: u32,
        bc: u8,
        key: Key,
    }

    struct ArchiveFile {
        disk_path: PathBuf,
        virtual_path: Box<str>,
    }

    fn collect_ttpf(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                collect_ttpf(&path, out)?;
            } else if ft.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("ttpf"))
            {
                out.push(path);
            }
        }
        Ok(())
    }

    fn key_from_parts(file: &FileId, offset: u64, source_size: u32, dest_size: u32, decoding: u32) -> Key {
        let mut key = [0u8; KEY];
        let words = [file.path_hash, file.size, file.time, offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let dwords = [source_size, 0u32, dest_size, decoding];
        for (i, d) in dwords.iter().enumerate() {
            key[32 + i * 4..32 + i * 4 + 4].copy_from_slice(&d.to_le_bytes());
        }
        Key(key)
    }

    let dstorage_dir = cache_dir.join("dstorage");
    std::fs::create_dir_all(&dstorage_dir)?;

    let cap = std::env::var("CAIPI_DSTORAGE_CACHE_GB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_GB)
        << 30;
    let store = Store::new(&dstorage_dir, cap);
    let mut files = load(&store, &dstorage_dir)?;
    let mut existing = store.index.write().unwrap_or_else(|e| e.into_inner());
    let already = existing.len();

    let mut ttpf_paths = Vec::new();
    collect_ttpf(game_dir, &mut ttpf_paths)?;
    ttpf_paths.sort();

    let mut archives: Vec<ArchiveFile> = Vec::with_capacity(ttpf_paths.len());
    let mut todo: Vec<ChunkJob> = Vec::new();
    let mut total_bcpack = 0usize;
    let mut total_dst_bytes = 0u64;

    for disk_path in ttpf_paths {
        let rel = disk_path
            .strip_prefix(game_dir)
            .unwrap_or(&disk_path)
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        let virtual_path: Box<str> = if rel.starts_with("data\\") {
            format!("g:\\.\\{rel}").into()
        } else {
            format!("g:\\{rel}").into()
        };
        let file = std::fs::File::open(&disk_path)?;
        let Some(fid) = FileId::of(&virtual_path, &file) else {
            continue;
        };
        let mut hdr = [0u8; 24];
        if read_all_at(&file, &mut hdr, 0).is_err() || &hdr[0..4] != b"RDS5" {
            continue;
        }
        let count = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
        if count < 2 {
            continue;
        }
        let mut toc = vec![0u8; count * 8];
        read_all_at(&file, &mut toc, 24)?;
        let file_idx = archives.len();
        archives.push(ArchiveFile {
            disk_path,
            virtual_path,
        });
        for i in 0..count - 2 {
            let e = &toc[i * 8..(i + 1) * 8];
            let next = &toc[(i + 1) * 8..(i + 2) * 8];
            let is_zlib = (e[3] & 0x20) != 0;
            let bc = (e[3] >> 2) & 0x7;
            if is_zlib || bc == 0 || bc == 2 || bc > 7 {
                continue;
            }
            let off = (u64::from(e[0]) | (u64::from(e[1]) << 8) | (u64::from(e[2]) << 16)) << 8;
            let next_off =
                (u64::from(next[0]) | (u64::from(next[1]) << 8) | (u64::from(next[2]) << 16)) << 8;
            let pad = u64::from(u16::from_le_bytes([e[6], e[7]]) >> 4);
            if next_off <= off + pad {
                continue;
            }
            let source_size = (next_off - off - pad) as u32;
            let p0 = ((u64::from(e[6] & 0x0f)) << 18)
                | (u64::from(u16::from_le_bytes([e[4], e[5]])) << 2)
                | u64::from(e[3] >> 6);
            let p1 = ((u64::from(next[6] & 0x0f)) << 18)
                | (u64::from(u16::from_le_bytes([next[4], next[5]])) << 2)
                | u64::from(next[3] >> 6);
            if p1 <= p0 {
                continue;
            }
            let dest_size = ((p1 - p0) << 12) as u32;
            let decoding = u32::from(bc) << 1;
            let key = key_from_parts(&fid, off, source_size, dest_size, decoding);
            total_bcpack += 1;
            if !existing.contains_key(&key) {
                total_dst_bytes += u64::from(dest_size);
                todo.push(ChunkJob {
                    file_idx,
                    offset: off,
                    source_size,
                    dest_size,
                    bc,
                    key,
                });
            }
        }
    }

    println!(
        "dstorage prewarm: {} .ttpf archives, {} BCPack chunks total ({} already cached, {} to decode, {:.2} GiB output)",
        archives.len(),
        total_bcpack,
        already,
        todo.len(),
        total_dst_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
    );
    if todo.is_empty() {
        println!("dstorage prewarm: cache is already 100% complete!");
        return Ok(());
    }

    let tables = caipi_formats::bcpack::Tables::builtin()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    let workers = jobs
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()))
        .max(1);
    let started = std::time::Instant::now();
    let next_idx = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Key, Vec<u8>)>(workers * 4);

    let todo_ref = &todo;
    let archives_ref = &archives;
    let tables_ref = &tables;

    std::thread::scope(|s| -> std::io::Result<()> {
        for _ in 0..workers {
            let tx = tx.clone();
            let next_idx = &next_idx;
            let failed = &failed;
            s.spawn(move || {
                let mut open_files: Vec<Option<std::fs::File>> = (0..archives_ref.len()).map(|_| None).collect();
                let mut src_buf: Vec<u8> = Vec::new();
                loop {
                    let i = next_idx.fetch_add(1, Relaxed);
                    if i >= todo_ref.len() {
                        break;
                    }
                    let job = &todo_ref[i];
                    let file = match &open_files[job.file_idx] {
                        Some(f) => f,
                        None => match std::fs::File::open(&archives_ref[job.file_idx].disk_path) {
                            Ok(f) => {
                                open_files[job.file_idx] = Some(f);
                                open_files[job.file_idx].as_ref().unwrap()
                            }
                            Err(_) => {
                                failed.fetch_add(1, Relaxed);
                                continue;
                            }
                        },
                    };
                    src_buf.resize(job.source_size as usize, 0);
                    if read_all_at(file, &mut src_buf, job.offset).is_err() {
                        failed.fetch_add(1, Relaxed);
                        continue;
                    }
                    let mut dst = vec![0u8; job.dest_size as usize];
                    if caipi_formats::bcpack::decode(job.bc, &src_buf, &mut dst, tables_ref).is_err() {
                        failed.fetch_add(1, Relaxed);
                        continue;
                    }
                    if tx.send((job.file_idx, job.key, dst)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let mut written_count = 0usize;
        let mut written_bytes = 0u64;
        let mut head = Vec::with_capacity(256);
        let mut rec = Vec::with_capacity(INDEX_RECORD);
        for (file_idx, key, bytes) in rx {
            if existing.contains_key(&key) {
                continue;
            }
            let path = &archives_ref[file_idx].virtual_path;
            let loc = Loc {
                offset: files.data_end,
                path_len: path.len() as u32,
                len: bytes.len() as u32,
                crc: zlib_rs::crc32::crc32(0, &bytes),
            };
            if files.data_end + loc.record_len() > store.cap {
                println!(
                    "dstorage prewarm: reached cap ({} GiB), stopping at {} entries",
                    store.cap >> 30,
                    existing.len()
                );
                break;
            }
            head.clear();
            head.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
            head.extend_from_slice(&loc.path_len.to_le_bytes());
            head.extend_from_slice(&key.0);
            head.extend_from_slice(path.as_bytes());

            rec.clear();
            rec.extend_from_slice(&key.0);
            rec.extend_from_slice(&loc.offset.to_le_bytes());
            for word in [loc.path_len, loc.len, loc.crc] {
                rec.extend_from_slice(&word.to_le_bytes());
            }
            rec.extend_from_slice(&zlib_rs::crc32::crc32(0, &rec).to_le_bytes());

            write_all_at(&files.data, &head, loc.offset)?;
            write_all_at(&files.data, &bytes, loc.offset + head.len() as u64)?;
            write_all_at(&files.index, &rec, files.index_end)?;
            files.data_end += loc.record_len();
            files.index_end += INDEX_RECORD as u64;
            existing.insert(key, loc);
            written_count += 1;
            written_bytes += bytes.len() as u64;
            if written_count % 5000 == 0 || written_count == todo_ref.len() {
                let secs = started.elapsed().as_secs_f64().max(0.001);
                let gb = written_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                println!(
                    "  [{written_count}/{}] {:.2} GiB written ({:.1} MB/s, {:.0}s elapsed)",
                    todo_ref.len(),
                    gb,
                    written_bytes as f64 / 1e6 / secs,
                    secs,
                );
            }
        }
        Ok(())
    })?;

    println!(
        "dstorage prewarm DONE in {:.1}s: {} total entries in cache ({:.2} GiB), {} decode errors",
        started.elapsed().as_secs_f64(),
        existing.len(),
        files.data_end as f64 / (1024.0 * 1024.0 * 1024.0),
        failed.load(Relaxed),
    );
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn the_store_leaves_its_drive_keep_free() {
        // 12 GB free with 3 GB stored: 2 GB more may go, the rest stays free.
        let mut room = Room::new();
        assert!(room.allows(3 * GB, GB, || Some(12 * GB)));
        assert!(room.allows(3 * GB + (64 << 20), 128 << 20, || unreachable!("looked again too soon")));
        let mut room = Room::new();
        assert!(!room.allows(3 * GB, 2 * GB + 1, || Some(12 * GB)));
        // Already short of KEEP_FREE: nothing more.
        let mut room = Room::new();
        assert!(!room.allows(0, 1, || Some(KEEP_FREE - 1)));
    }

    #[test]
    fn free_space_is_looked_at_again_after_look_every() {
        let mut room = Room::new();
        let mut looks = 0;
        let mut free = |gb: u64| {
            looks += 1;
            Some(gb * GB)
        };
        assert!(room.allows(0, 1 << 20, || free(100)));
        // Within LOOK_EVERY of the last look: the limit then still holds.
        assert!(room.allows(LOOK_EVERY - (1 << 20), 1 << 20, || free(0)));
        // Past it: the drive has filled up from elsewhere since.
        assert!(!room.allows(LOOK_EVERY, 1 << 20, || free(KEEP_FREE / GB)));
        assert_eq!(looks, 2);
    }

    #[test]
    fn a_drive_whose_free_space_is_unknown_takes_nothing_more() {
        let mut room = Room::new();
        assert!(!room.allows(5 * GB, 1, || None));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "caipi-dstorage-store-{label}-{}-{stamp}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut()
                    && reader.open.as_ref().is_some_and(|(p, _)| p.starts_with(&self.0))
                {
                    reader.open = None;
                }
            });
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fake_file(path: &str) -> FileId {
        let lower: Box<str> = path.to_lowercase().into();
        FileId {
            path_hash: fnv(lower.as_bytes()),
            path: lower,
            size: 123_456,
            time: 789_012,
        }
    }

    fn fake_key(file: &FileId, offset: u64, len: u32) -> Key {
        let req = Request {
            options: BCPACK,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: len,
            source: std::ptr::null(),
            offset,
            source_size: len / 2,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        Key::of(file, &req)
    }

    fn make_entry(file: &FileId, offset: u64, payload: Vec<u8>) -> Entry {
        let key = fake_key(file, offset, payload.len() as u32);
        PENDING.fetch_add(payload.len() as u64, Relaxed);
        Entry {
            key,
            path: file.path.clone(),
            bytes: Kept(payload),
        }
    }

    fn zlib_entry(file: &FileId, offset: u64, payload: Vec<u8>) -> Entry {
        let req = Request {
            options: ZLIB,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: payload.len() as u32,
            source: std::ptr::null(),
            offset,
            source_size: payload.len() as u32 / 3,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        PENDING.fetch_add(payload.len() as u64, Relaxed);
        Entry {
            key: Key::of(file, &req),
            path: file.path.clone(),
            bytes: Kept(payload),
        }
    }

    #[test]
    fn zlib_entries_have_a_cap_of_their_own_and_are_counted_again_on_reload() {
        let dir = TempDir::new("zlib");
        let mut store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("G:\\data\\zlib.ttpf");
        let payload = vec![0x7Eu8; 64 << 10];

        // Off (cap 0): a zlib entry is not stored; BCPack still is.
        let z0 = zlib_entry(&file, 0x100, payload.clone());
        assert!(z0.key.zlib_only());
        let mut buf = Vec::new();
        assert!(matches!(append_entry(&store, &mut files, &z0, &mut buf).unwrap(), WriteOutcome::ZlibOverCap));

        // Room for two records of 64 KiB, not three.
        let record = (RECORD_HEAD + file.path.len() + payload.len()) as u64;
        store.zlib_cap = record * 2 + record / 2;
        let z1 = zlib_entry(&file, 0x100, payload.clone());
        let z2 = zlib_entry(&file, 0x200, payload.clone());
        let z3 = zlib_entry(&file, 0x300, payload.clone());
        assert!(matches!(append_entry(&store, &mut files, &z1, &mut buf).unwrap(), WriteOutcome::Stored));
        assert!(matches!(append_entry(&store, &mut files, &z2, &mut buf).unwrap(), WriteOutcome::Stored));
        assert!(matches!(append_entry(&store, &mut files, &z3, &mut buf).unwrap(), WriteOutcome::ZlibOverCap));
        let b = make_entry(&file, 0x400, payload.clone());
        assert!(!b.key.zlib_only());
        assert!(matches!(append_entry(&store, &mut files, &b, &mut buf).unwrap(), WriteOutcome::Stored));
        assert_eq!(store.zlib_bytes.load(Relaxed), record * 2);

        let w1 = Wanted { key: z1.key, file: &file };
        assert_eq!(w1.get_from(&store).expect("zlib hit").bytes(), payload.as_slice());
        // Another key than the BCPack request at the same offset and size.
        assert!(z1.key != fake_key(&file, 0x100, payload.len() as u32));

        drop(files);
        READER.with(|c| c.borrow_mut().open = None);
        let reloaded = Store::new(&dir.0, 64 << 20);
        let _files = load(&reloaded, &dir.0).expect("reload");
        assert_eq!(reloaded.zlib_bytes.load(Relaxed), record * 2);
        assert_eq!(w1.get_from(&reloaded).expect("zlib hit after reload").bytes(), payload.as_slice());
    }

    /// What a version of the earlier name decoded is read and added to as it is; another one's is not.
    #[test]
    fn a_store_of_the_earlier_name_goes_on() {
        let dir = TempDir::new("earlier");
        let file = fake_file("G:\\data\\earlier.ttpf");
        let (a, b) = (make_entry(&file, 0x10, vec![0x21u8; 4096]), make_entry(&file, 0x20, vec![0x22u8; 4096]));
        let mut buf = Vec::new();
        let headed = |files: &Files, header: [u8; HEADER as usize]| {
            write_all_at(&files.data, &header, 0).expect("the data's header");
            write_all_at(&files.index, &header, 0).expect("the index's header");
        };
        let mut old = [0u8; HEADER as usize];
        old[..16].copy_from_slice(&[0x6c, 0x61, 0x72, 0x70, 0x20, 0x64, 0x73, 0x74, 0x6f, 0x72, 0x61, 0x67, 0x65, 0, 0, 0]);
        old[16..].copy_from_slice(&EARLIER_IDENTITY);
        {
            let store = Store::new(&dir.0, 16 << 20);
            let mut files = load(&store, &dir.0).expect("a new store");
            append_entry(&store, &mut files, &a, &mut buf).expect("write a");
            headed(&files, old);
        }
        {
            let store = Store::new(&dir.0, 16 << 20);
            let mut files = load(&store, &dir.0).expect("the earlier one");
            assert!(store.index.read().unwrap().contains_key(&a.key));
            append_entry(&store, &mut files, &b, &mut buf).expect("write b");
            let mut found = [0u8; HEADER as usize];
            read_all_at(&files.data, &mut found, 0).expect("its header");
            assert_eq!(found, old, "the version with the earlier name still knows it");
        }
        {
            let store = Store::new(&dir.0, 16 << 20);
            let files = load(&store, &dir.0).expect("again");
            assert_eq!(store.index.read().unwrap().len(), 2);
            assert_eq!(entries_that_fit(&dir.0), Some(2));
            headed(&files, { old[20] ^= 1; old });
        }
        let length = || std::fs::metadata(dir.0.join("data.bin")).expect("the data").len();
        let before = length();
        assert_eq!(entries_that_fit(&dir.0), None, "of another decoder");
        assert_eq!(length(), before, "and looking at it changes nothing");
        let store = Store::new(&dir.0, 16 << 20);
        load(&store, &dir.0).expect("of another decoder");
        assert!(store.index.read().unwrap().is_empty());
    }

    #[test]
    fn a_corrupt_zlib_entry_is_dropped_on_its_crc() {
        let dir = TempDir::new("zlib-crc");
        let mut store = Store::new(&dir.0, 16 << 20);
        store.zlib_cap = 16 << 20;
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\zlib-crc.ttpf");
        let a = vec![0x44u8; 4096];
        let b = vec![0x55u8; 4096];
        let e_a = zlib_entry(&file, 0x10, a);
        let e_b = zlib_entry(&file, 0x20, b.clone());
        let mut buf = Vec::new();
        append_entry(&store, &mut files, &e_a, &mut buf).expect("write a");
        append_entry(&store, &mut files, &e_b, &mut buf).expect("write b");

        let loc_a = store.index.read().unwrap()[&e_a.key];
        let payload_at = loc_a.offset + (RECORD_HEAD + loc_a.path_len as usize) as u64;
        write_all_at(&files.data, &[0xFF], payload_at + 100).expect("corrupt a");

        let w_a = Wanted { key: e_a.key, file: &file };
        let w_b = Wanted { key: e_b.key, file: &file };
        assert!(w_a.get_from(&store).is_none(), "a zlib entry's CRC is checked on every hit");
        assert!(!store.index.read().unwrap().contains_key(&e_a.key));
        assert_eq!(w_b.get_from(&store).expect("b intact").bytes(), b.as_slice());
    }

    #[test]
    fn zlib_cap_parsing_is_off_unless_a_number() {
        assert_eq!(parse_zlib_cap_bytes(None), 0);
        assert_eq!(parse_zlib_cap_bytes(Some("0")), 0);
        assert_eq!(parse_zlib_cap_bytes(Some("on")), 0);
        assert_eq!(parse_zlib_cap_bytes(Some(" 40 ")), 40 << 30);
    }

    #[test]
    fn cap_parsing_saturates_without_overflow() {
        assert_eq!(parse_cap_bytes(None), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("0")), 0);
        assert_eq!(parse_cap_bytes(Some(" 64 ")), 64 << 30);
        assert_eq!(parse_cap_bytes(Some("not-a-number")), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("18446744073709551615")), u64::MAX);
    }

    /// The only test of the program's own store ([`STORE`]): it is opened once.
    #[test]
    fn a_closed_store_can_be_opened_by_another_process() {
        let dir = TempDir::new("closed");
        let opened = || load(&Store::new(&dir.0, 64 << 20), &dir.0).map(drop);
        open(dir.0.clone());
        while STATE.load(Acquire) == LOADING {
            std::thread::yield_now();
        }
        assert_eq!(STATE.load(Acquire), READY);
        // ERROR_SHARING_VIOLATION: what a second process met.
        assert_eq!(opened().expect_err("the store is taken").raw_os_error(), Some(32));
        close();
        opened().expect("the store is free");
        assert_eq!(STATE.load(Acquire), FAILED);
        // Nothing to let go of any more.
        close();
    }

    #[test]
    fn roundtrip_write_reload_and_read_small_and_large_entries() {
        let dir = TempDir::new("roundtrip");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("G:\\data\\textures.bin");

        let small: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(31) & 0xff) as u8).collect();
        let large: Vec<u8> = (0..(WRITE_MERGE_MAX + 8192))
            .map(|i| ((i * 17 + 3) & 0xff) as u8)
            .collect();

        let e_small = make_entry(&file, 0x1000, small.clone());
        let e_large = make_entry(&file, 0x2000, large.clone());
        let mut write_buf = Vec::new();
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("write small"),
            WriteOutcome::Stored
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("dup small"),
            WriteOutcome::Duplicate
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_large, &mut write_buf).expect("write large"),
            WriteOutcome::Stored
        ));

        let w_small = Wanted { key: e_small.key, file: &file };
        let w_large = Wanted { key: e_large.key, file: &file };
        assert_eq!(w_small.get_from(&store).expect("hit small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&store).expect("hit large").bytes(), large.as_slice());

        // Append torn trailing bytes to both files and verify reload truncates cleanly.
        write_all_at(&files.index, &[0xAB; 13], files.index_end).expect("torn index");
        write_all_at(&files.data, &[0xCD; 77], files.data_end).expect("unindexed data");
        let expected_index_end = files.index_end;
        let expected_data_end = files.data_end;
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let reloaded_files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded_files.index_end, expected_index_end);
        assert_eq!(reloaded_files.data_end, expected_data_end);
        assert_eq!(w_small.get_from(&reloaded).expect("reloaded small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&reloaded).expect("reloaded large").bytes(), large.as_slice());
    }

    #[test]
    fn reader_scratch_buffer_reused_and_outlier_not_retained() {
        let dir = TempDir::new("scratch");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\mips.bin");

        let normal = vec![0x5Au8; 256 << 10];
        let outlier = vec![0xA5u8; SCRATCH_RETAIN_CAP + 4096];
        let e_normal = make_entry(&file, 0x100, normal.clone());
        let e_outlier = make_entry(&file, 0x200, outlier.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_normal, &mut write_buf).expect("write normal");
        append_entry(&store, &mut files, &e_outlier, &mut write_buf).expect("write outlier");

        READER.with(|c| c.borrow_mut().scratch.clear());
        READER.with(|c| c.borrow_mut().scratch.shrink_to_fit());

        let w_normal = Wanted { key: e_normal.key, file: &file };
        let first_ptr = {
            let s = w_normal.get_from(&store).expect("first read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.record.as_ptr() as usize
        };
        let second_ptr = {
            let s = w_normal.get_from(&store).expect("second read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.record.as_ptr() as usize
        };
        assert_eq!(first_ptr, second_ptr, "steady-state cache hits must reuse the scratch buffer");

        let w_outlier = Wanted { key: e_outlier.key, file: &file };
        {
            let s = w_outlier.get_from(&store).expect("outlier read");
            assert_eq!(s.bytes(), outlier.as_slice());
            assert!(s.record.capacity() > SCRATCH_RETAIN_CAP);
        }
        let retained_cap = READER.with(|c| c.borrow().scratch.capacity());
        assert!(
            retained_cap <= SCRATCH_RETAIN_CAP,
            "oversized buffer ({retained_cap}) must not be retained in TLS"
        );
    }

    #[test]
    fn reader_recovers_after_transient_open_failure() {
        let dir = TempDir::new("recover");
        let store = Store::new(&dir.0, 16 << 20);
        let file = fake_file("G:\\data\\transient.bin");
        let payload = vec![0x33u8; 4096];
        let entry = make_entry(&file, 0x400, payload.clone());
        let wanted = Wanted { key: entry.key, file: &file };

        // Before `data.bin` exists, `read` returns `NoReader` without permanently
        // poisoning the thread-local reader handle.
        let dummy_loc = Loc {
            offset: HEADER,
            path_len: file.path.len() as u32,
            len: payload.len() as u32,
            crc: zlib_rs::crc32::crc32(0, &payload),
        };
        assert!(matches!(wanted.read(&store, dummy_loc), Err(Unread::NoReader)));

        // Once the store is created, the same thread immediately succeeds.
        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("write entry");
        let stored = wanted.get_from(&store).expect("reader must recover and hit");
        assert_eq!(stored.bytes(), payload.as_slice());
    }

    #[test]
    fn corrupt_record_evicted_without_affecting_other_keys() {
        let dir = TempDir::new("corrupt");
        let store = Store::new(&dir.0, 16 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\crc.bin");

        let a = vec![0x11u8; 1024];
        let b = vec![0x22u8; 1024];
        let e_a = make_entry(&file, 0x10, a);
        let e_b = make_entry(&file, 0x20, b.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_a, &mut write_buf).expect("write a");
        append_entry(&store, &mut files, &e_b, &mut write_buf).expect("write b");

        // Flip one byte inside `a`'s payload.
        let loc_a = store.index.read().unwrap()[&e_a.key];
        let payload_at = loc_a.offset + (RECORD_HEAD + loc_a.path_len as usize) as u64;
        write_all_at(&files.data, &[0xFF], payload_at).expect("corrupt a");

        let w_a = Wanted { key: e_a.key, file: &file };
        let w_b = Wanted { key: e_b.key, file: &file };
        assert!(w_a.get_from(&store).is_none());
        assert!(!store.index.read().unwrap().contains_key(&e_a.key));
        assert_eq!(w_b.get_from(&store).expect("b intact").bytes(), b.as_slice());
    }

    #[test]
    fn streaming_index_load_spans_multiple_chunks() {
        let dir = TempDir::new("chunks");
        let count = INDEX_CHUNK_RECORDS + 37;
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\many.bin");
        let mut write_buf = Vec::new();
        let mut keys = Vec::with_capacity(count);
        for i in 0..count {
            let payload = vec![(i & 0xff) as u8; 64];
            let entry = make_entry(&file, (i as u64) * 64, payload);
            keys.push(entry.key);
            append_entry(&store, &mut files, &entry, &mut write_buf).expect("write");
        }
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let _files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded.index.read().unwrap().len(), count);
        for &idx in &[0, INDEX_CHUNK_RECORDS - 1, INDEX_CHUNK_RECORDS, count - 1] {
            let w = Wanted { key: keys[idx], file: &file };
            let got = w.get_from(&reloaded).expect("entry present");
            assert_eq!(got.bytes(), vec![(idx & 0xff) as u8; 64].as_slice());
        }
    }

    #[test]
    fn a_read_past_the_cache_gives_the_same_bytes() {
        let dir = TempDir::new("direct");
        let path = dir.0.join("data.bin");
        let bytes: Vec<u8> = (0..300_001u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(&path, &bytes).expect("write");
        let (mut reader, mut record) = (Reader::new(), Vec::new());
        for offset in [0usize, 1, 64, 4095, 4096, 4097, 100_032, 290_000] {
            for need in [1usize, 4095, 4096, 4097, 70_000, 200_000, 300_001 - offset] {
                let at = reader.read_direct(&path, &mut record, need, offset as u64);
                if offset + need > bytes.len() {
                    assert_eq!(at, None, "{need} from {offset}: past the end");
                    continue;
                }
                let at = at.expect("read");
                assert!(record[at..at + need] == bytes[offset..offset + need], "{need} from {offset}");
            }
        }
        assert_eq!(reader.read_direct(&dir.0.join("none"), &mut record, 1, 0), None);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_read_and_write_throughput() {
        use std::time::Instant;

        let dir = TempDir::new("bench");
        let store = Store::new(&dir.0, 256 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\bench.bin");

        // 1. Read benchmark: 512 KiB entry, 1,000 hits (512 MiB total).
        let payload_len = 512 << 10;
        let payload: Vec<u8> = (0..payload_len).map(|i| ((i * 73 + 11) & 0xff) as u8).collect();
        let entry = make_entry(&file, 0x1000, payload);
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("seed");
        let loc = store.index.read().unwrap()[&entry.key];
        let wanted = Wanted { key: entry.key, file: &file };
        let iters = 1000usize;

        // Baseline read (old implementation: fresh `vec![0u8; need]` every hit).
        let reader_file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&store.data)
            .expect("open data");
        let start = RECORD_HEAD + loc.path_len as usize;
        let need = loc.record_len() as usize;
        let t0 = Instant::now();
        let mut sink = 0u64;
        for _ in 0..iters {
            let mut record = vec![0u8; need];
            read_all_at(&reader_file, &mut record, loc.offset).unwrap();
            assert_eq!(zlib_rs::crc32::crc32(0, &record[start..]), loc.crc);
            sink = sink.wrapping_add(u64::from(record[start]));
        }
        let old_read = t0.elapsed();

        // Optimized read (reused thread-local scratch buffer).
        let _ = wanted.get_from(&store).expect("warmup");
        let t1 = Instant::now();
        for _ in 0..iters {
            let s = wanted.get_from(&store).expect("hit");
            sink = sink.wrapping_add(u64::from(s.bytes()[0]));
        }
        let new_read = t1.elapsed();

        // 1b. Concurrent read benchmark: 8 worker threads x 250 hits x 512 KiB (1000 MiB total).
        let threads = 8usize;
        let per_thread = 250usize;
        let t_mt_old = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let f = OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                        .open(&store.data)
                        .expect("open data");
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let mut record = vec![0u8; need];
                        read_all_at(&f, &mut record, loc.offset).unwrap();
                        assert_eq!(zlib_rs::crc32::crc32(0, &record[start..]), loc.crc);
                        local = local.wrapping_add(u64::from(record[start]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let old_mt_read = t_mt_old.elapsed();

        let t_mt_new = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let w = Wanted { key: entry.key, file: &file };
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let st = w.get_from(&store).expect("hit");
                        local = local.wrapping_add(u64::from(st.bytes()[0]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let new_mt_read = t_mt_new.elapsed();

        // 2. Fair write benchmark (including index insert in both): 500 x 64 KiB + 1000 x 4 KiB.
        let run_write_bench = |label: &str, count: usize, bytes_len: usize| {
            let chunk = vec![0x42u8; bytes_len];
            let dir_old = TempDir::new(&format!("bench-old-{label}"));
            let store_old = Store::new(&dir_old.0, 256 << 20);
            let mut files_old = load(&store_old, &dir_old.0).expect("load old");
            let mut old_index: HashMap<u64, Loc> = HashMap::new();
            let t2 = Instant::now();
            for i in 0..count {
                let key = fake_key(&file, (i as u64 + 1) * 0x10000, chunk.len() as u32);
                let h = fnv(&key.0);
                let loc = Loc {
                    offset: files_old.data_end,
                    path_len: file.path.len() as u32,
                    len: chunk.len() as u32,
                    crc: zlib_rs::crc32::crc32(0, &chunk),
                };
                let mut head = Vec::with_capacity(RECORD_HEAD + file.path.len());
                head.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
                head.extend_from_slice(&loc.path_len.to_le_bytes());
                head.extend_from_slice(&key.0);
                head.extend_from_slice(file.path.as_bytes());
                let mut rec = Vec::with_capacity(INDEX_RECORD);
                rec.extend_from_slice(&key.0);
                rec.extend_from_slice(&loc.offset.to_le_bytes());
                for w in [loc.path_len, loc.len, loc.crc] {
                    rec.extend_from_slice(&w.to_le_bytes());
                }
                rec.extend_from_slice(&zlib_rs::crc32::crc32(0, &rec).to_le_bytes());
                write_all_at(&files_old.data, &head, loc.offset).unwrap();
                write_all_at(&files_old.data, &chunk, loc.offset + head.len() as u64).unwrap();
                write_all_at(&files_old.index, &rec, files_old.index_end).unwrap();
                files_old.data_end += loc.record_len();
                files_old.index_end += INDEX_RECORD as u64;
                old_index.insert(h, loc);
            }
            let old_write = t2.elapsed();

            let dir_new = TempDir::new(&format!("bench-new-{label}"));
            let store_new = Store::new(&dir_new.0, 256 << 20);
            let mut files_new = load(&store_new, &dir_new.0).expect("load new");
            let entries_new: Vec<Entry> = (0..count)
                .map(|i| make_entry(&file, (i as u64 + 1) * 0x10000, chunk.clone()))
                .collect();
            let mut wbuf = Vec::new();
            let t3 = Instant::now();
            for e in &entries_new {
                append_entry(&store_new, &mut files_new, e, &mut wbuf).unwrap();
            }
            let new_write = t3.elapsed();
            let mb = (count * bytes_len) as f64 / (1024.0 * 1024.0);
            eprintln!(
                "write {label} ({mb:.1} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
                old_write.as_secs_f64() * 1e3,
                mb / old_write.as_secs_f64(),
                new_write.as_secs_f64() * 1e3,
                mb / new_write.as_secs_f64(),
                old_write.as_secs_f64() / new_write.as_secs_f64(),
            );
        };

        let read_mb = (iters * payload_len) as f64 / (1024.0 * 1024.0);
        let mt_read_mb = (threads * per_thread * payload_len) as f64 / (1024.0 * 1024.0);
        eprintln!(
            "sink={sink}\n\
             read 1T ({read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x\n\
             read 8T ({mt_read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
            old_read.as_secs_f64() * 1e3,
            read_mb / old_read.as_secs_f64(),
            new_read.as_secs_f64() * 1e3,
            read_mb / new_read.as_secs_f64(),
            old_read.as_secs_f64() / new_read.as_secs_f64(),
            old_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / old_mt_read.as_secs_f64(),
            new_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / new_mt_read.as_secs_f64(),
            old_mt_read.as_secs_f64() / new_mt_read.as_secs_f64(),
        );
        run_write_bench("4K", 1000, 4 << 10);
        run_write_bench("64K", 500, 64 << 10);
    }
}
