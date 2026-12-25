use std::cell::RefCell;
use std::fs;

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

use super::*;

const PSO: &str = "0123456789abcdef0123456789abcdef";
const A: WindowsIdentity = WindowsIdentity {
    adapter: [0xA1; 32],
    driver: 10,
    pix: false,
};
const BLOB_A: &[u8] = b"driver blob made by A";
const BLOB_B: &[u8] = b"driver blob made by B";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("caipi-pso-test-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Call<T> {
    Accepted(T),
    Rejected(T),
    Compiled,
}

#[derive(Default)]
struct Driver(RefCell<Vec<Call<Vec<u8>>>>);

impl Driver {
    fn request(&self, store: &Store, own: &[u8], warmup: bool) -> bool {
        let (result, skipped) = unless_on_disk(warmup, || {
            pipeline_in(
                Some(store),
                PSO,
                "graphics",
                |cached| {
                    let mut calls = self.0.borrow_mut();
                    match cached {
                        Some(cached) if cached == own => {
                            calls.push(Call::Accepted(cached.to_vec()))
                        }
                        Some(cached) => {
                            calls.push(Call::Rejected(cached.to_vec()));
                            return Err(E_INVALIDARG.into());
                        }
                        None => calls.push(Call::Compiled),
                    }
                    Ok(Arc::<[u8]>::from(own))
                },
                |pso| Ok(pso.clone()),
            )
        });
        if skipped {
            assert_eq!(result.unwrap_err().code(), E_ABORT);
        } else {
            assert_eq!(&*result.unwrap(), own);
        }
        skipped
    }

    fn assert_calls(&self, expected: &[Call<&[u8]>]) {
        let calls = self.0.take();
        let actual: Vec<_> = calls
            .iter()
            .map(|call| match call {
                Call::Accepted(blob) => Call::Accepted(blob.as_slice()),
                Call::Rejected(blob) => Call::Rejected(blob.as_slice()),
                Call::Compiled => Call::Compiled,
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

/// The in-process retention cap tests give their stores: the default's,
/// whatever `CAIPI_PIPELINE_BLOBS_MEMORY_MB` says in the environment.
const CAP: u64 = RETAINED_MB_DEFAULT << 20;

fn disk(root: &Path, identity: WindowsIdentity) -> Store {
    Store::new(root, Scope::NativeWindows(Some(identity)), CAP)
}

fn entry(store: &Store) -> PathBuf {
    path_of(store.entries.as_deref().unwrap(), PSO)
}

fn await_persistence(store: &Store, blob: &[u8]) {
    let path = entry(store);
    let bytes = [header(blob).as_slice(), blob].concat();
    let began = Instant::now();
    loop {
        if fs::read(&path).is_ok_and(|actual| actual == bytes) {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "entry did not reach disk: {path:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips() {
    use super::super::make::Pending;

    let scratch = Scratch::new();
    let driver = Driver::default();
    let first_run = disk(&scratch.0, A);
    assert!(!driver.request(&first_run, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&first_run, BLOB_A);
    drop(first_run);

    let store = disk(&scratch.0, A);
    let default = Pending::new(Vec::new(), None);
    assert!(driver.request(&store, BLOB_A, default.needs_blob_only(false)));
    driver.assert_calls(&[]);
    assert!(default.release_if_unasked(false));

    let resident = Pending::new(Vec::new(), None);
    assert!(!driver.request(&store, BLOB_A, resident.needs_blob_only(true)));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert!(!resident.release_if_unasked(true));
}

fn a_b_a(identity_b: WindowsIdentity) {
    let scratch = Scratch::new();
    let driver = Driver::default();

    let a = disk(&scratch.0, A);
    assert!(
        !driver.request(&a, BLOB_A, true),
        "A's initial warmup must miss"
    );
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let b = disk(&scratch.0, identity_b);
    assert!(
        !b.on_disk(PSO),
        "A's on-disk blob must not be a warmup hit for B"
    );
    assert!(!driver.request(&b, BLOB_B, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&b, BLOB_B);
    drop(b);

    // Reopen with empty in-memory queues. Both entries must survive on disk.
    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    for (store, blob) in [(&a, BLOB_A), (&b, BLOB_B)] {
        assert!(
            driver.request(store, blob, true),
            "warmup must find this configuration's file"
        );
        driver.assert_calls(&[]);
        assert!(!driver.request(store, blob, false));
        driver.assert_calls(&[Call::Accepted(blob)]);
    }
}

#[test]
fn adapter_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity {
        adapter: [0xB2; 32],
        ..A
    });
}

#[test]
fn driver_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { driver: 20, ..A });
}

#[test]
fn pix_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { pix: true, ..A });
}

#[test]
fn legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let legacy_blobs = [
        ("blobs", b"legacy default blob".as_slice()),
        ("blobs-pix", b"legacy PIX blob".as_slice()),
    ];
    for (folder, blob) in legacy_blobs {
        write(&scratch.0.join(folder), PSO, blob, false);
    }

    let memory = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(memory.entries.is_none());
    assert!(!driver.request(&memory, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(driver.request(&memory, BLOB_A, true));
    assert!(!driver.request(&memory, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(memory);

    let next_process = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(!next_process.on_disk(PSO));
    assert_eq!(
        fs::read_dir(&scratch.0).unwrap().count(),
        legacy_blobs.len()
    );
    assert!(!driver.request(&next_process, BLOB_B, false));
    driver.assert_calls(&[Call::Compiled]);

    for pix in [false, true] {
        let store = disk(&scratch.0, WindowsIdentity { pix, ..A });
        assert!(!driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, BLOB_A);
    }
    for (folder, blob) in legacy_blobs {
        assert_eq!(
            fs::read(path_of(&scratch.0.join(folder), PSO)).unwrap(),
            [header(blob).as_slice(), blob].concat()
        );
    }
}

#[test]
fn corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let identity_b = WindowsIdentity { driver: 20, ..A };
    for (identity, blob) in [(A, BLOB_A), (identity_b, BLOB_B)] {
        let store = disk(&scratch.0, identity);
        driver.request(&store, blob, false);
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, blob);
    }

    let a = disk(&scratch.0, A);
    let path = entry(&a);
    let mut broken = fs::read(&path).unwrap();
    broken[HEADER] ^= 1;
    fs::write(&path, broken).unwrap();
    assert!(
        a.on_disk(PSO),
        "prewarm stat still sees a file of the expected size"
    );
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Compiled]); // The failed checksum stopped the driver call.
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);

    let incompatible = b"intact blob the test driver will reject";
    write(a.entries.as_deref().unwrap(), PSO, incompatible, true);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    driver.request(&a, BLOB_A, false);
    driver.request(&b, BLOB_B, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_B)]);
}

/// A store with the index of its entries (`CAIPI_BLOB_INDEX`), read now.
fn indexed(root: &Path, identity: WindowsIdentity) -> Store {
    Store::open(root, Scope::NativeWindows(Some(identity)), CAP, true)
}

/// Waits until the writer has let [`PSO`] go from the store's queue.
fn await_written(store: &Store) {
    let began = Instant::now();
    while store.pending.lock().unwrap().contains_key(PSO) {
        assert!(began.elapsed() < Duration::from_secs(5), "the writer kept the entry queued");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A file of `len` bytes under `name` in `dir`.
fn raw(dir: &Path, name: &str, len: usize) {
    let path = path_of(dir, name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![0u8; len]).unwrap();
}

#[test]
fn the_index_lists_entries_longer_than_a_header_and_follows_writes() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("index-scan");
    let short = "ef0123456789abcdef0123456789abcd";
    let other = "cd0123456789abcdef0123456789abcd";
    write(&dir, PSO, BLOB_A, false);
    // A file no longer than a header, a writer's temporary file, a name
    // that is no entry's and a folder of no prefix: none is listed.
    raw(&dir, short, HEADER);
    fs::write(path_of(&dir, PSO).with_extension("123.tmp"), BLOB_A).unwrap();
    fs::write(dir.join("01").join("not an entry"), BLOB_A).unwrap();
    raw(&dir.join("zz"), PSO, HEADER + 1);
    let index = DiskIndex::scan(&dir);
    assert_eq!(index.len(), 1);
    assert!(index.contains(&name_key(PSO).unwrap()));
    assert!(!index.contains(&name_key(short).unwrap()));

    let key = name_key(other).unwrap();
    write_indexed(&dir, Some(&index), other, BLOB_B, false, false);
    assert!(index.contains(&key));
    index.remove(&key);
    assert!(!index.contains(&key));
    // One found there already, and not replaced, is listed again.
    write_indexed(&dir, Some(&index), other, BLOB_A, false, false);
    assert!(index.contains(&key));
    // A short one found there is not.
    write_indexed(&dir, Some(&index), short, BLOB_A, false, false);
    assert!(!index.contains(&name_key(short).unwrap()));

    assert_eq!(name_key("0123"), None);
    assert_eq!(name_key("g123456789abcdef0123456789abcdef"), None);
    assert_eq!(name_key(PSO).map(|k| k[0]), Some(0x01));
    // A missing folder: an empty index.
    assert_eq!(DiskIndex::scan(&scratch.0.join("none")).len(), 0);
}

#[test]
fn an_indexed_store_answers_as_the_folder_does() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let plain = disk(&scratch.0, A);
    assert!(!driver.request(&plain, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&plain, BLOB_A);
    let dir = plain.entries.clone().unwrap();
    drop(plain);
    let short = "ef0123456789abcdef0123456789abcd";
    let absent = "cd0123456789abcdef0123456789abcd";
    raw(&dir, short, HEADER);

    let (plain, index) = (disk(&scratch.0, A), indexed(&scratch.0, A));
    assert!(plain.index.is_none() && index.index.is_some());
    for name in [PSO, short, absent, "not a name"] {
        assert_eq!(index.on_disk(name), plain.on_disk(name), "{name}");
    }
    assert!(driver.request(&index, BLOB_A, true));
    driver.assert_calls(&[]);
    assert!(!driver.request(&index, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    // Another driver's folder has its own entries.
    assert!(!indexed(&scratch.0, WindowsIdentity { driver: 20, ..A }).on_disk(PSO));
    // No index for blobs kept in process, nor under Wine.
    assert!(Store::open(&scratch.0, Scope::NativeWindows(None), CAP, true).index.is_none());
    assert!(Store::open(&scratch.0, Scope::Wine { pix: false, vkd3d: None }, CAP, true).index.is_none());
}

#[test]
fn an_indexed_store_drops_a_damaged_or_missing_entry_and_lists_its_repair() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let store = disk(&scratch.0, A);
    assert!(!driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&store, BLOB_A);
    drop(store);

    let store = indexed(&scratch.0, A);
    let key = name_key(PSO).unwrap();
    let path = entry(&store);
    let mut broken = fs::read(&path).unwrap();
    broken[HEADER] ^= 1;
    fs::write(&path, broken).unwrap();
    // Listed by its size, so passed over while warming, as before...
    assert!(driver.request(&store, BLOB_A, true));
    driver.assert_calls(&[]);
    // ...until a read finds it damaged: made, written again and listed.
    assert!(!driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&store, BLOB_A);
    await_written(&store);
    assert!(store.index.as_ref().unwrap().contains(&key));

    // Gone behind the index's back: listed until a read finds it absent.
    fs::remove_file(&path).unwrap();
    assert!(store.on_disk(PSO));
    assert!(!driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&store, BLOB_A);
    await_written(&store);
    assert!(store.index.as_ref().unwrap().contains(&key));

    // Refused by the host: made again, and its replacement listed.
    let incompatible = b"intact blob the test driver will reject";
    write(store.entries.as_deref().unwrap(), PSO, incompatible, true);
    assert!(!driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_persistence(&store, BLOB_A);
    await_written(&store);
    assert!(store.index.as_ref().unwrap().contains(&key));
    drop(store);

    let store = indexed(&scratch.0, A);
    assert!(driver.request(&store, BLOB_A, true));
    driver.assert_calls(&[]);
    assert!(!driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn wine_preserves_existing_blob_paths_and_reads() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let build = "0123456789abcdef";
    for (pix, vkd3d, folder) in [
        (false, None, "blobs"),
        (false, Some(build), "blobs-0123456789abcdef"),
        (true, Some(build), "blobs-pix"),
    ] {
        let legacy = scratch.0.join(folder);
        write(&legacy, PSO, BLOB_A, false);
        let store = Store::new(&scratch.0, Scope::Wine { pix, vkd3d }, CAP);
        assert_eq!(store.entries.as_deref(), Some(legacy.as_path()));
        assert!(driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[]);
        driver.request(&store, BLOB_A, false);
        driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    }
}

fn retained_names(retained: &Retained) -> Vec<&str> {
    retained.order.iter().map(|(name, _)| name.as_str()).collect()
}

/// The ledger matches the map: the same names, and bytes the sum of both.
fn assert_ledger(map: &HashMap<String, Arc<[u8]>>, retained: &Retained) {
    let mut names = retained_names(retained);
    names.sort_unstable();
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(names, keys);
    let ledger: u64 = retained.order.iter().map(|(_, len)| *len as u64).sum();
    let held: u64 = map.values().map(|blob| blob.len() as u64).sum();
    assert_eq!(retained.bytes, ledger);
    assert_eq!(retained.bytes, held);
}

fn blob(len: usize) -> Arc<[u8]> {
    vec![0xAB; len].into()
}

#[test]
fn retained_blobs_evict_oldest_first_within_the_cap() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "b"]);
    assert_eq!(retained.bytes, 8);
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["b", "c"]);
    assert!(!map.contains_key("a"));
    assert_ledger(&map, &retained);
    // Exactly at the cap stays.
    retain(&mut map, &mut retained, "d", blob(2), 10);
    assert_eq!(retained_names(&retained), ["b", "c", "d"]);
    assert_eq!(retained.bytes, 10);
    // One that needs two evicted.
    retain(&mut map, &mut retained, "e", blob(7), 10);
    assert_eq!(retained_names(&retained), ["d", "e"]);
    assert_eq!(retained.bytes, 9);
    assert_ledger(&map, &retained);
}

#[test]
fn a_retained_blob_replaced_is_counted_once_and_as_the_newest() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    let replacement = blob(3);
    retain(&mut map, &mut retained, "a", replacement.clone(), 10);
    assert_eq!(retained_names(&retained), ["b", "a"]);
    assert_eq!(retained.bytes, 7);
    assert!(Arc::ptr_eq(&map["a"], &replacement));
    assert_ledger(&map, &retained);
    // The oldest is now "b", not the replaced "a".
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_ledger(&map, &retained);
    // The same name again and again never drifts.
    for len in [1, 5, 2, 6] {
        retain(&mut map, &mut retained, "c", blob(len), 10);
        assert_ledger(&map, &retained);
    }
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_eq!(retained.bytes, 9);
}

#[test]
fn a_blob_over_the_cap_is_not_retained_and_drops_the_one_it_replaces() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "big", blob(11), 10);
    assert_eq!(retained_names(&retained), ["a"]);
    assert!(!map.contains_key("big"));
    // A refused blob's replacement too large: the refused one goes as well.
    retain(&mut map, &mut retained, "a", blob(11), 10);
    assert!(map.is_empty());
    assert_eq!(retained.bytes, 0);
    assert_ledger(&map, &retained);
}

#[test]
fn a_cap_of_zero_retains_nothing() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 0);
    retain(&mut map, &mut retained, "empty", blob(0), 0);
    assert!(map.is_empty());
    assert!(retained.order.is_empty());
    assert_eq!(retained.bytes, 0);
}

/// The cap a store is given is the one it keeps to, whatever the
/// environment says (`retained_cap_now` is read only for the run's store):
/// with 0, a store without a folder reuses nothing, and with room, the same
/// store reuses its blob.
#[test]
fn a_process_store_keeps_to_the_cap_it_is_given() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let none = Store::new(&scratch.0, Scope::NativeWindows(None), 0);
    assert!(none.entries.is_none());
    for _ in 0..2 {
        assert!(!driver.request(&none, BLOB_A, true), "nothing retained to pass over for");
        driver.assert_calls(&[Call::Compiled]);
        assert!(!none.on_disk(PSO));
    }
    assert!(none.pending.lock().unwrap().is_empty());

    let room = Store::new(&scratch.0, Scope::NativeWindows(None), BLOB_A.len() as u64);
    assert!(!driver.request(&room, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(room.on_disk(PSO));
    assert!(driver.request(&room, BLOB_A, true), "retained: passed over");
    assert!(!driver.request(&room, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn retained_cap_reads_megabytes_with_a_default() {
    assert_eq!(retained_cap(None), RETAINED_MB_DEFAULT << 20);
    assert_eq!(retained_cap(Some("not a number")), RETAINED_MB_DEFAULT << 20);
    assert_eq!(retained_cap(Some(" 16 ")), 16 << 20);
    assert_eq!(retained_cap(Some("0")), 0);
    assert_eq!(retained_cap(Some(&u64::MAX.to_string())), u64::MAX);
}

#[test]
fn pipeline_blobs_switch_turns_off_only_on_zero_or_off() {
    assert!(blobs_switch(None));
    assert!(blobs_switch(Some("1")));
    assert!(blobs_switch(Some("")));
    assert!(!blobs_switch(Some("0")));
    assert!(!blobs_switch(Some(" 0 ")));
    assert!(!blobs_switch(Some("OFF")));
}

/// A name of bucket `i`, spread over the rest.
fn spread_name(i: u8) -> String {
    format!("{i:02x}{:030x}", u64::from(i).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// Waits until `store` has no entry queued for its writers.
fn await_all_written(store: &Store) {
    let began = Instant::now();
    while !store.pending.lock().unwrap().is_empty() {
        assert!(began.elapsed() < Duration::from_secs(30), "the writers kept entries queued");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// No writer's temporary file is left in `dir`'s buckets.
fn assert_no_temporaries(dir: &Path) {
    for bucket in fs::read_dir(dir).unwrap() {
        let bucket = bucket.unwrap().path();
        if bucket.is_dir() {
            for file in fs::read_dir(&bucket).unwrap() {
                let path = file.unwrap().path();
                assert_ne!(path.extension().and_then(|e| e.to_str()), Some("tmp"), "{path:?}");
            }
        }
    }
}

#[test]
fn several_writers_write_every_entry_whole_and_leave_no_temporaries() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let dir = store.entries.clone().unwrap();
    let writers = Writers::start(4).unwrap();
    assert_eq!(writers.0.len(), 4);
    let entries: Vec<(String, Vec<u8>)> = (0u8..64)
        .map(|i| (spread_name(i), vec![i.wrapping_mul(31).wrapping_add(7); 64 + usize::from(i) * 17]))
        .collect();
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let (store, writers, entries) = (&store, &writers, &entries);
            scope.spawn(move || {
                for (name, blob) in entries.iter().skip(worker % 2) {
                    keep_with(store, name, Arc::from(blob.as_slice()), false, |job| writers.send(job));
                }
            });
        }
    });
    await_all_written(&store);
    for (name, blob) in &entries {
        assert_eq!(fs::read(path_of(&dir, name)).unwrap(), [header(blob).as_slice(), blob].concat());
    }
    assert_no_temporaries(&dir);
}

#[test]
fn one_names_entries_are_written_in_the_order_kept() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let dir = store.entries.clone().unwrap();
    let writers = Writers::start(3).unwrap();
    let big = vec![0x41u8; 64 * 1024];
    let names: Vec<String> = std::iter::once(PSO.to_owned()).chain((0u8..8).map(spread_name)).collect();
    for name in &names {
        keep_with(&store, name, Arc::from(big.as_slice()), false, |job| writers.send(job));
        keep_with(&store, name, Arc::from(BLOB_B), true, |job| writers.send(job));
    }
    await_all_written(&store);
    for name in &names {
        assert_eq!(fs::read(path_of(&dir, name)).unwrap(), [header(BLOB_B).as_slice(), BLOB_B].concat());
    }
}

#[test]
fn an_entry_goes_to_the_same_writer_every_time() {
    for count in 1..=4 {
        for i in 0u8..32 {
            let name = spread_name(i);
            let writer = shard(&name, count);
            assert!(writer < count);
            assert_eq!(shard(&name, count), writer);
        }
    }
    // Spread over the writers, not all to one.
    let used: HashSet<usize> = (0u8..64).map(|i| shard(&spread_name(i), 4)).collect();
    assert!(used.len() > 1);
}

#[test]
fn a_pooled_write_makes_its_folder_again_if_it_went_away() {
    let scratch = Scratch::new();
    let root = scratch.0.join("blobs-folder-again");
    write_indexed(&root, None, PSO, BLOB_A, false, true);
    let folder = path_of(&root, PSO).parent().unwrap().to_path_buf();
    fs::remove_dir_all(&folder).unwrap();
    write_indexed(&root, None, PSO, BLOB_B, true, true);
    assert_eq!(fs::read(path_of(&root, PSO)).unwrap(), [header(BLOB_B).as_slice(), BLOB_B].concat());
}

#[test]
fn a_failed_pooled_write_leaves_no_temporary() {
    let scratch = Scratch::new();
    let root = scratch.0.join("blobs-failed-rename");
    // A folder in the entry's place: the rename fails.
    let target = path_of(&root, PSO);
    fs::create_dir_all(&target).unwrap();
    write_indexed(&root, None, PSO, BLOB_A, true, true);
    assert!(target.is_dir());
    assert_no_temporaries(&root);
}

#[test]
fn a_writers_buffer_keeps_at_most_a_mebibyte_after_a_big_blob() {
    let mut small = Vec::with_capacity(64 * 1024);
    small.extend_from_slice(BLOB_A);
    let capacity = small.capacity();
    trim_buffer(&mut small);
    assert!(small.is_empty());
    assert_eq!(small.capacity(), capacity);

    let mut big = vec![0x5Au8; (4 << 20) + 1024];
    trim_buffer(&mut big);
    assert!(big.is_empty());
    assert!(big.capacity() <= 1 << 20, "{}", big.capacity());
}

/// The only user of [`in_play`] among the tests, so no other test writes
/// these counters.
#[test]
fn in_play_splits_creations_from_their_blob_and_compiled() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let driver = Driver::default();
    let (before_from_blob, before_compiled) = in_play_counts();

    // No entry yet: compiled without one, its blob kept for the next.
    in_play(|| driver.request(&store, BLOB_A, false));
    // The kept blob: created from it.
    in_play(|| driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled, Call::Accepted(BLOB_A)]);

    let (from_blob, compiled) = in_play_counts();
    assert_eq!(compiled.n, before_compiled.n + 1);
    assert_eq!(from_blob.n, before_from_blob.n + 1);
    assert!(compiled.total_ms >= before_compiled.total_ms);
    assert!(from_blob.total_ms >= before_from_blob.total_ms);

    // Outside `in_play` a creation is not counted.
    driver.request(&store, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert_eq!(in_play_counts(), (from_blob, compiled));
}
