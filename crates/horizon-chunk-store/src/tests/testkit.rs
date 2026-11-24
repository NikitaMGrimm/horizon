//! Checks every store must pass: behaviour (`conformance`) and crash safety (`crash_check`).
//!
//! Both drive a store through [`RecordStore`] on a [`SimVfs`].
use crate::{
    Key, RecordStore,
    sim::{Crash, Rng, SimVfs},
    vfs::Vfs,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::{Arc, Mutex},
};

/// Opens (or creates) a store in a folder of a filesystem.
pub type Factory<'a> = &'a (dyn Fn(Arc<dyn Vfs>, &Path) -> io::Result<Box<dyn RecordStore>> + Sync);

/// A record that says what it is: key, version and length up front, then bytes that
/// follow from them. Any bytes a store returns can be checked against the versions
/// written, and a mix of two records never passes for one.
pub fn record(key: Key, version: u32, len: usize) -> Vec<u8> {
    let len = len.max(17);
    let mut out = Vec::with_capacity(len);
    out.push(key.kind);
    out.extend_from_slice(&key.x.to_le_bytes());
    out.extend_from_slice(&key.z.to_le_bytes());
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(len as u32).to_le_bytes());
    let mut rng = Rng::new(
        (key.kind as u64) << 56
            ^ (key.x as u32 as u64) << 28
            ^ (key.z as u32 as u64)
            ^ (version as u64) << 40,
    );
    while out.len() < len {
        let word = rng.next_u64().to_le_bytes();
        let take = (len - out.len()).min(8);
        // Half the bytes repeat, so compressing stores see compressible data.
        out.extend_from_slice(&word[..take.min(4)]);
        out.extend_from_slice(&[0x11; 4][..take.saturating_sub(4)]);
    }
    out
}

fn fail<T>(message: String) -> Result<T, String> {
    Err(message)
}
fn io_err<T>(what: &str, result: io::Result<T>) -> Result<T, String> {
    result.map_err(|e| format!("{what}: {e}"))
}

fn expect_read(
    store: &dyn RecordStore,
    key: Key,
    want: Option<&[u8]>,
    what: &str,
) -> Result<(), String> {
    let got = io_err(what, store.read(key))?;
    if got.as_deref() != want {
        return fail(format!(
            "{what}: {key:?} read {} bytes, expected {}",
            got.map_or("no".into(), |g| g.len().to_string()),
            want.map_or("no".into(), |w| w.len().to_string())
        ));
    }
    Ok(())
}

/// The behaviour of a store on a filesystem that does not crash. `kinds` are the record
/// kinds the store accepts.
pub fn conformance(factory: Factory, kinds: &[u8]) -> Result<(), String> {
    let vfs: Arc<SimVfs> = Arc::new(SimVfs::new());
    let root = Path::new("/world");
    let open = || io_err("open", factory(vfs.clone(), root));
    let store = open()?;
    let kind = kinds[0];

    // An empty store holds nothing.
    expect_read(&*store, Key::new(kind, 0, 0), None, "empty store")?;
    if !io_err("keys", store.keys(kind))?.is_empty() {
        return fail("empty store lists keys".into());
    }

    // Records at region edges and negative coordinates, of sizes around sector limits.
    let positions = [
        (0, 0),
        (31, 31),
        (32, 0),
        (-1, -1),
        (-32, -32),
        (-33, 5),
        (1000, -1000),
        (31, 0),
        (0, 31),
    ];
    let sizes = [17, 100, 507, 508, 4091, 4092, 4096, 9000, 70_000];
    let mut model: BTreeMap<Key, Vec<u8>> = BTreeMap::new();
    for (i, &(x, z)) in positions.iter().enumerate() {
        for &kind in kinds {
            let key = Key::new(kind, x, z);
            let value = record(key, 1, sizes[i % sizes.len()]);
            io_err("write", store.write(&[(key, Some(&value))]))?;
            model.insert(key, value);
        }
    }
    for (key, value) in &model {
        expect_read(&*store, *key, Some(value), "read back")?;
    }

    // Overwrites, smaller and larger; the last entry of a batch wins.
    let key = Key::new(kind, 0, 0);
    for (version, len) in [(2, 30_000), (3, 50), (4, 12_000)] {
        let value = record(key, version, len);
        io_err("overwrite", store.write(&[(key, Some(&value))]))?;
        expect_read(&*store, key, Some(&value), "overwrite")?;
        model.insert(key, value);
    }
    let (first, last) = (record(key, 5, 600), record(key, 6, 700));
    io_err(
        "batch",
        store.write(&[(key, Some(&first)), (key, Some(&last))]),
    )?;
    expect_read(&*store, key, Some(&last), "last write of a batch wins")?;
    model.insert(key, last);

    // A record larger than Anvil's 255-sector limit (1 MiB).
    let big_key = Key::new(kind, 5, 5);
    let big = record(big_key, 1, 1_300_000);
    io_err("big write", store.write(&[(big_key, Some(&big))]))?;
    expect_read(&*store, big_key, Some(&big), "record over 1 MiB")?;
    model.insert(big_key, big);
    // And back to a small one.
    let small = record(big_key, 2, 200);
    io_err("shrink", store.write(&[(big_key, Some(&small))]))?;
    expect_read(&*store, big_key, Some(&small), "big record replaced")?;
    model.insert(big_key, small);

    // Deletion, also of a record that is not there.
    let gone = Key::new(kind, 31, 31);
    io_err(
        "delete",
        store.write(&[(gone, None), (Key::new(kind, 77, 77), None)]),
    )?;
    expect_read(&*store, gone, None, "deleted record")?;
    model.remove(&gone);

    // Listing, per kind.
    for &kind in kinds {
        let listed: BTreeSet<Key> = io_err("keys", store.keys(kind))?.into_iter().collect();
        let expected: BTreeSet<Key> = model.keys().filter(|k| k.kind == kind).copied().collect();
        if listed != expected {
            return fail(format!(
                "keys({kind}) lists {} records, expected {}",
                listed.len(),
                expected.len()
            ));
        }
    }

    // A whole region, rewritten three times with changing sizes: the allocator's work.
    let mut rng = Rng::new(42);
    for round in 0..3u32 {
        let mut batch_values = Vec::new();
        for slot in 0..1024 {
            let key = Key::new(kind, 64 + slot % 32, 64 + slot / 32);
            let len = 200 + rng.below(9000) as usize;
            batch_values.push((key, record(key, round, len)));
        }
        let batch: Vec<_> = batch_values
            .iter()
            .map(|(k, v)| (*k, Some(v.as_slice())))
            .collect();
        // Half in one batch, half one at a time.
        io_err("region batch", store.write(&batch[..512]))?;
        for entry in &batch[512..] {
            io_err("region single", store.write(std::slice::from_ref(entry)))?;
        }
        for (key, value) in batch_values {
            model.insert(key, value);
        }
    }
    for (key, value) in &model {
        expect_read(&*store, *key, Some(value), "after region rewrites")?;
    }
    let stats = io_err("stats", store.stats())?;
    if stats.records != model.len() as u64 {
        return fail(format!(
            "stats count {} records, the store holds {}",
            stats.records,
            model.len()
        ));
    }

    // Everything is there after a clean close and reopen, with and without maintenance.
    io_err("sync", store.sync())?;
    drop(store);
    let store = open()?;
    for (key, value) in &model {
        expect_read(&*store, *key, Some(value), "after reopen")?;
    }
    while io_err("maintain", store.maintain(1 << 20))? > 0 {}
    for (key, value) in &model {
        expect_read(&*store, *key, Some(value), "after maintenance")?;
    }
    io_err("sync", store.sync())?;
    drop(store);
    let store = open()?;
    for (key, value) in &model {
        expect_read(&*store, *key, Some(value), "after maintenance and reopen")?;
    }

    // Readers run while a writer overwrites: each read is one whole version of its key.
    let keys: Vec<Key> = (0..64).map(|i| Key::new(kind, 200 + i, 200)).collect();
    let mut initial = Vec::with_capacity(keys.len());
    for &key in &keys {
        let value = record(key, 0, 3000);
        io_err("seed", store.write(&[(key, Some(&value))]))?;
        initial.push(vec![value]);
    }
    let submitted = Mutex::new(initial);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let result: Result<(), String> = std::thread::scope(|scope| {
        let readers: Vec<_> = (0..4)
            .map(|t| {
                let (store, keys, submitted, stop) = (&store, &keys, &submitted, &stop);
                scope.spawn(move || -> Result<(), String> {
                    let mut rng = Rng::new(t);
                    loop {
                        let index = rng.below(keys.len() as u64) as usize;
                        let key = keys[index];
                        let Some(got) = io_err("concurrent read", store.read(key))? else {
                            return fail(format!("{key:?} vanished under a reader"));
                        };
                        if !submitted.lock().unwrap()[index].contains(&got) {
                            return fail(format!(
                                "{key:?}: a reader got bytes never submitted for this key"
                            ));
                        }
                        if stop.load(std::sync::atomic::Ordering::Relaxed) {
                            return Ok(());
                        }
                    }
                })
            })
            .collect();
        let mut rng = Rng::new(7);
        let mut written = Ok(());
        for version in 1..300u32 {
            let index = rng.below(keys.len() as u64) as usize;
            let key = keys[index];
            let value = record(key, version, 500 + rng.below(8000) as usize);
            submitted.lock().unwrap()[index].push(value.clone());
            if let Err(e) = store.write(&[(key, Some(&value))]) {
                written = Err(format!("concurrent write: {e}"));
                break;
            }
            if version % 50 == 0
                && let Err(e) = store.sync()
            {
                written = Err(format!("concurrent sync: {e}"));
                break;
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for reader in readers {
            reader
                .join()
                .map_err(|_| "a reader panicked".to_string())??;
        }
        written
    });
    result
}

/// What crash testing found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrashReport {
    pub runs: u64,
    pub crashes: u64,
    /// A store operation failed outside a power loss.
    pub unrecoverable: u64,
    /// A record that had been synced came back as an older version, or was gone.
    pub lost_durable: u64,
    /// A read returned unwritten bytes, or the store listed a key that could not survive.
    pub garbage: u64,
    /// A read failed. For a synced record this is data loss that the store detected.
    pub unreadable_durable: u64,
    /// A read failed for a record that was never synced: detected damage in the tail.
    pub unreadable_unsynced: u64,
    /// The first few failures, with the seed that replays them.
    pub examples: Vec<String>,
}
impl CrashReport {
    /// No silent damage and no loss of synced data.
    pub fn safe(&self) -> bool {
        self.unrecoverable == 0
            && self.lost_durable == 0
            && self.garbage == 0
            && self.unreadable_durable == 0
    }
    fn note(&mut self, seed: u64, message: String) {
        if std::env::var_os("CRASHKIT_TRACE").is_some() {
            eprintln!("  FAILURE seed {seed}: {message}");
        }
        if self.examples.len() < 8 {
            self.examples.push(format!("seed {seed}: {message}"));
        }
    }
}
impl std::fmt::Display for CrashReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} runs, {} crashes: {} unrecoverable, {} lost durable, {} garbage, {} unreadable durable, {} unreadable unsynced",
            self.runs,
            self.crashes,
            self.unrecoverable,
            self.lost_durable,
            self.garbage,
            self.unreadable_durable,
            self.unreadable_unsynced
        )
    }
}

/// Every version written for each key, in order, and how far a sync has covered them.
#[derive(Default)]
struct History {
    versions: BTreeMap<Key, Vec<Option<Vec<u8>>>>,
    /// Index into `versions[key]` of the newest version that a completed sync covers.
    synced: BTreeMap<Key, usize>,
}
impl History {
    fn wrote(&mut self, key: Key, value: Option<Vec<u8>>) {
        self.versions.entry(key).or_default().push(value);
    }
    fn synced_all(&mut self) {
        for (key, versions) in &self.versions {
            self.synced.insert(*key, versions.len() - 1);
        }
    }
    /// After a crash the surviving version of each key is unknown: whatever a read
    /// returns becomes the one version of that key, as a restarted server would see it.
    fn restart(&mut self, key: Key, survivor: Option<Vec<u8>>) {
        self.versions.insert(key, vec![survivor]);
        self.synced.insert(key, 0);
    }
}

/// How a crash test runs.
#[derive(Clone, Copy, Debug)]
pub struct CrashPlan {
    /// What happens to the writes that were not synced.
    pub how: Crash,
    /// Sync after every write batch, as Horizon's region writer does.
    pub sync_each_write: bool,
    /// Lose power in the middle of a store operation (after a random number of file
    /// operations) instead of between two of them.
    pub mid_operation: bool,
}
impl CrashPlan {
    /// The hardest plan: power loss inside operations, unsynced writes kept, dropped or
    /// torn at random.
    pub const HARSH: Self = Self {
        how: Crash::Random,
        sync_each_write: false,
        mid_operation: true,
    };
}

/// Random writes, syncs, reopens and maintenance over `seeds`, with three power losses
/// in each run, and a check of everything the store returns after each. The factory
/// gets a fresh nested path and is responsible for creating it durably. Deterministic per seed.
pub fn crash_check(
    factory: Factory,
    kinds: &[u8],
    seeds: std::ops::Range<u64>,
    plan: CrashPlan,
) -> CrashReport {
    let mut report = CrashReport::default();
    let root = Path::new("/saves/world");
    for seed in seeds {
        report.runs += 1;
        let mut rng = Rng::new(seed);
        let mut vfs: Arc<SimVfs> = Arc::new(SimVfs::new());
        let mut history = History::default();
        let mut store = match factory(vfs.clone(), root) {
            Ok(store) => store,
            Err(e) => {
                report.unrecoverable += 1;
                report.note(seed, format!("the empty store did not open: {e}"));
                continue;
            }
        };
        // A few regions and few slots, so keys are overwritten often and space is reused.
        let key_of = |rng: &mut Rng| {
            Key::new(
                kinds[rng.below(kinds.len() as u64) as usize],
                rng.below(40) as i32 - 4,
                rng.below(3) as i32,
            )
        };
        let mut version = 0u32;
        'run: for _round in 0..3 {
            if plan.mid_operation {
                vfs.lose_power_after(1 + rng.below(600));
            }
            let steps = 20 + rng.below(60);
            'steps: for _ in 0..steps {
                match rng.below(100) {
                    0..=69 => {
                        let count = 1 + rng.below(24) as usize;
                        let mut values = Vec::with_capacity(count);
                        for _ in 0..count {
                            let key = key_of(&mut rng);
                            version += 1;
                            let value = (!rng.chance(8)).then(|| {
                                let len = match rng.below(10) {
                                    0 => 17 + rng.below(200) as usize,
                                    1 => 20_000 + rng.below(60_000) as usize,
                                    _ => 500 + rng.below(9000) as usize,
                                };
                                record(key, version, len)
                            });
                            values.push((key, value));
                        }
                        let batch: Vec<_> =
                            values.iter().map(|(k, v)| (*k, v.as_deref())).collect();
                        let written = store.write(&batch);
                        // Whether or not the write finished, each of its records may
                        // have reached the disk.
                        for (key, value) in values {
                            history.wrote(key, value);
                        }
                        if let Err(e) = written {
                            if failed(&vfs, "write", e, &mut report, seed) {
                                break 'steps;
                            }
                            break 'run;
                        }
                        if plan.sync_each_write {
                            match store.sync() {
                                Ok(()) => history.synced_all(),
                                Err(e) => {
                                    if failed(&vfs, "sync", e, &mut report, seed) {
                                        break 'steps;
                                    }
                                    break 'run;
                                }
                            }
                        }
                    }
                    70..=84 => match store.sync() {
                        Ok(()) => history.synced_all(),
                        Err(e) => {
                            if failed(&vfs, "sync", e, &mut report, seed) {
                                break 'steps;
                            }
                            break 'run;
                        }
                    },
                    85..=92 => {
                        if let Err(e) = store.maintain(64 << 10) {
                            if failed(&vfs, "maintenance", e, &mut report, seed) {
                                break 'steps;
                            }
                            break 'run;
                        }
                    }
                    _ => {
                        // A clean close and reopen, without a sync: nothing is lost
                        // while the machine stays up.
                        drop(store);
                        store = match factory(vfs.clone(), root) {
                            Ok(store) => store,
                            Err(e) => {
                                if !failed(&vfs, "reopen", e, &mut report, seed) {
                                    break 'run;
                                }
                                // Power went while the store was opening: recover below.
                                match recover(factory, &mut vfs, root, plan, &mut rng) {
                                    Ok(store) => {
                                        report.crashes += 1;
                                        verify(&*store, kinds, &mut history, &mut report, seed);
                                        store
                                    }
                                    Err(e) => {
                                        report.crashes += 1;
                                        report.unrecoverable += 1;
                                        report.note(
                                            seed,
                                            format!("the store did not open after a crash: {e}"),
                                        );
                                        break 'run;
                                    }
                                }
                            }
                        };
                    }
                }
            }
            // Power loss.
            report.crashes += 1;
            vfs = cut_power(&vfs, plan.how, &mut rng);
            drop(store);
            store = match factory(vfs.clone(), root) {
                Ok(store) => store,
                Err(e) => {
                    report.unrecoverable += 1;
                    report.note(seed, format!("the store did not open after a crash: {e}"));
                    break 'run;
                }
            };
            verify(&*store, kinds, &mut history, &mut report, seed);
        }
    }
    report
}

/// A failed operation is the power loss, unless the power is still on: then the store
/// itself failed, which is counted.
fn failed(vfs: &SimVfs, what: &str, e: io::Error, report: &mut CrashReport, seed: u64) -> bool {
    if vfs.power_lost() {
        return true;
    }
    report.unrecoverable += 1;
    report.note(seed, format!("{what} failed with the power on: {e}"));
    false
}

/// The filesystem a power loss leaves, and the store opened on it.
fn recover(
    factory: Factory,
    vfs: &mut Arc<SimVfs>,
    root: &Path,
    plan: CrashPlan,
    rng: &mut Rng,
) -> io::Result<Box<dyn RecordStore>> {
    *vfs = cut_power(vfs, plan.how, rng);
    factory(vfs.clone(), root)
}

fn cut_power(vfs: &SimVfs, how: Crash, rng: &mut Rng) -> Arc<SimVfs> {
    vfs.lose_power_after(0);
    Arc::new(vfs.crash(how, rng))
}

/// Check recovered keys and read the exercised regions before advancing the history.
fn verify(
    store: &dyn RecordStore,
    kinds: &[u8],
    history: &mut History,
    report: &mut CrashReport,
    seed: u64,
) {
    for &kind in kinds {
        match store.keys(kind) {
            Ok(listed) => {
                for key in listed {
                    let can_survive = history.versions.get(&key).is_some_and(|versions| {
                        let first = history.synced.get(&key).copied().unwrap_or(0);
                        versions[first..].iter().any(Option::is_some)
                    });
                    if key.kind != kind || !can_survive {
                        report.garbage += 1;
                        report.note(seed, format!("keys({kind}) listed unexpected key {key:?}"));
                    }
                }
            }
            Err(e) => {
                report.unrecoverable += 1;
                report.note(seed, format!("keys({kind}) failed after a crash: {e}"));
            }
        }
    }
    let regions: BTreeSet<_> = history
        .versions
        .keys()
        .map(|key| (key.kind, key.x.div_euclid(32), key.z.div_euclid(32)))
        .collect();
    for (kind, region_x, region_z) in regions {
        for slot in 0..1024 {
            let key = Key::new(kind, region_x * 32 + slot % 32, region_z * 32 + slot / 32);
            if !history.versions.contains_key(&key) && matches!(store.read(key), Ok(Some(_))) {
                report.garbage += 1;
                report.note(seed, format!("{key:?}: recovered a never-written slot"));
            }
        }
    }
    let keys: Vec<Key> = history.versions.keys().copied().collect();
    for key in keys {
        let versions = &history.versions[&key];
        let synced = history.synced.get(&key).copied();
        match store.read(key) {
            Err(e) => {
                if synced.is_some_and(|s| versions[s].is_some()) {
                    report.unreadable_durable += 1;
                    report.note(seed, format!("{key:?}: synced record unreadable: {e}"));
                } else {
                    report.unreadable_unsynced += 1;
                }
                // The record is damaged for good: a server would drop it.
                let _ = store.write(&[(key, None)]);
                history.restart(key, None);
            }
            Ok(got) => {
                let found = versions.iter().rposition(|v| *v == got);
                match (found, synced) {
                    (Some(found), Some(synced)) if found < synced => {
                        report.lost_durable += 1;
                        report.note(
                            seed,
                            format!(
                                "{key:?}: version {found} came back, version {synced} was synced"
                            ),
                        );
                    }
                    (Some(_), _) => {}
                    // Never synced, and gone: allowed.
                    (None, None) if got.is_none() => {}
                    (None, _) => {
                        if got.is_none() {
                            report.lost_durable += 1;
                            report.note(seed, format!("{key:?}: a synced record is gone"));
                        } else {
                            report.garbage += 1;
                            let bytes = got.as_deref().unwrap_or_default();
                            // What the bytes say they are, when they are a whole record
                            // of this suite: another key's, or a version not in the history.
                            let claims = (bytes.len() >= 17).then(|| {
                                let int = |at: usize| {
                                    i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
                                };
                                let owner = Key::new(bytes[0], int(1), int(5));
                                let whole = *bytes == record(owner, int(9) as u32, bytes.len());
                                format!(
                                    "{} record of {owner:?} version {}",
                                    if whole { "a whole" } else { "a damaged" },
                                    int(9)
                                )
                            });
                            report.note(
                                seed,
                                format!(
                                    "{key:?}: {} bytes that were never written for this key ({}); history has {} versions, synced {synced:?}",
                                    bytes.len(),
                                    claims.unwrap_or_else(|| "too short".into()),
                                    versions.len(),
                                ),
                            );
                        }
                    }
                }
                history.restart(key, got);
            }
        }
    }
}

/// Damage a random bit of the store's files, then read everything: each record is either
/// intact or an error, and the store still opens. Returns `(bits flipped, silent damage)`.
pub fn corruption_check(factory: Factory, kind: u8, seeds: std::ops::Range<u64>) -> (u64, u64) {
    let root = Path::new("/world");
    let (mut flipped, mut silent) = (0, 0);
    for seed in seeds {
        let mut rng = Rng::new(seed);
        let vfs: Arc<SimVfs> = Arc::new(SimVfs::new());
        let Ok(store) = factory(vfs.clone(), root) else {
            continue;
        };
        let mut model = BTreeMap::new();
        for i in 0..200 {
            let key = Key::new(kind, i % 40, i / 40);
            let value = record(key, i as u32, 300 + rng.below(6000) as usize);
            if store.write(&[(key, Some(&value))]).is_err() {
                continue;
            }
            model.insert(key, value);
        }
        if store.sync().is_err() {
            continue;
        }
        drop(store);
        let paths = vfs.paths();
        if paths.is_empty() {
            continue;
        }
        let path = &paths[rng.below(paths.len() as u64) as usize];
        if !vfs.corrupt_bit(path, rng.next_u64()) {
            continue;
        }
        flipped += 1;
        let Ok(store) = factory(vfs.clone(), root) else {
            // Refusing to open a damaged store is detection, not silent damage.
            continue;
        };
        for (key, value) in &model {
            if let Ok(got) = store.read(*key)
                && got.as_deref() != Some(value.as_slice())
            {
                silent += 1;
                break;
            }
        }
    }
    (flipped, silent)
}
