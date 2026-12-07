use super::*;
use crate::vfs::read_exact_at;
use crate::{
    KIND_CHUNK, KIND_ENTITIES, KIND_PART, KIND_POI,
    sim::{Rng, SimVfs},
    testkit::{self, CrashPlan},
};

const KINDS: [u8; 4] = [KIND_CHUNK, KIND_ENTITIES, KIND_POI, KIND_PART + 7];

fn factory(
    options: SectorOptions,
) -> impl Fn(Arc<dyn Vfs>, &Path) -> io::Result<Box<dyn RecordStore>> + Sync {
    move |vfs, root| Ok(Box::new(SectorStore::open(vfs, root, options)?))
}

fn with_unit(shift: u32) -> SectorOptions {
    SectorOptions {
        unit_shift: shift,
        ..SectorOptions::default()
    }
}

#[test]
fn conforms() {
    for shift in [8, 9, 10] {
        testkit::conformance(&factory(with_unit(shift)), &KINDS).unwrap();
    }
    testkit::conformance(
        &factory(SectorOptions {
            commit_each_flush: true,
            ..SectorOptions::default()
        }),
        &KINDS,
    )
    .unwrap();
}

#[test]
fn sector_makes_nested_root_durable() {
    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/saves/world");
    let options = SectorOptions::default();
    let key = Key::chunk(0, 0);
    let store = SectorStore::open(vfs.clone(), root, options).unwrap();
    store.write(&[(key, Some(b"durable"))]).unwrap();
    store.sync().unwrap();
    let recovered = testkit::cut_power(&vfs, crate::sim::Crash::LoseAll, &mut Rng::new(0));
    drop(store);
    let store = SectorStore::open(recovered, root, options).unwrap();
    assert_eq!(
        store.read(key).unwrap().as_deref(),
        Some(b"durable".as_slice())
    );
}

#[test]
fn published_region_without_roots_is_not_empty() {
    let disk = Arc::new(SimVfs::new());
    let root = Path::new("/w");
    let options = SectorOptions::default();
    let key = Key::chunk(0, 0);
    let store = SectorStore::open(disk.clone(), root, options).unwrap();
    store.write(&[(key, Some(b"first"))]).unwrap();
    store.sync().unwrap();
    store.write(&[(key, Some(b"durable payload"))]).unwrap();
    store.close().unwrap();
    drop(store);

    let file = disk.open(&root.join("r.0.0.sr"), false).unwrap();
    let mut damaged = vec![0; file.len().unwrap() as usize];
    read_exact_at(&*file, &mut damaged, 0).unwrap();
    damaged[..format::HEADER_BYTES as usize].fill(0);
    file.write_at(&damaged[..format::HEADER_BYTES as usize], 0)
        .unwrap();

    let store = SectorStore::open(disk, root, options).unwrap();
    assert_eq!(
        store.read(key).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        store.keys_in_region(KIND_CHUNK, 0, 0).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(store.write(&[(key, Some(b"replacement"))]).is_err());
    let mut after = vec![0; file.len().unwrap() as usize];
    read_exact_at(&*file, &mut after, 0).unwrap();
    assert_eq!(after, damaged);
}

#[test]
fn truncated_to_zero_published_region_is_corrupt() {
    for clean_close in [true, false] {
        let disk = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let options = SectorOptions::default();
        let key = Key::chunk(0, 0);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(key, Some(b"durable payload"))]).unwrap();
        store.sync().unwrap();
        if clean_close {
            store.close().unwrap();
            drop(store);
        } else {
            std::mem::forget(store);
        }

        let path = root.join("r.0.0.sr");
        let file = disk.open(&path, false).unwrap();
        file.set_len(0).unwrap();
        file.sync().unwrap();

        if clean_close {
            let store = SectorStore::open(disk.clone(), root, options).unwrap();
            assert_eq!(
                store.read(key).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(
                store.keys_in_region(KIND_CHUNK, 0, 0).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(
                store
                    .write(&[(key, Some(b"replacement"))])
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        } else {
            assert_eq!(
                SectorStore::open(disk.clone(), root, options)
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        assert_eq!(disk.open(&path, false).unwrap().len().unwrap(), 0);
    }
}

#[test]
fn interrupted_first_flush_leaves_only_an_unpublished_region() {
    let disk = Arc::new(SimVfs::new());
    let root = Path::new("/w");
    let options = with_commit_each_flush();
    let stable = Key::chunk(0, 0);
    let pending = Key::chunk(32, 0);
    let store = SectorStore::open(disk.clone(), root, options).unwrap();
    store.write(&[(stable, Some(b"stable"))]).unwrap();
    store.sync().unwrap();
    store.write(&[(pending, Some(b"incomplete"))]).unwrap();
    assert!(store.keys(KIND_CHUNK).unwrap().contains(&pending));
    assert!(!disk.exists(&store.region_path(pending.region())));
    let path = store.pending_region_path(pending.region());
    disk.open(&path, false)
        .unwrap()
        .write_at(&vec![0; format::HEADER_BYTES as usize], 0)
        .unwrap();
    let reboot = testkit::cut_power(&disk, crate::sim::Crash::KeepAll, &mut Rng::new(0));
    drop(store);
    assert!(reboot.exists(&path));

    let store = SectorStore::open(reboot.clone(), root, options).unwrap();
    assert_eq!(
        store.read(stable).unwrap().as_deref(),
        Some(b"stable".as_slice())
    );
    assert_eq!(store.read(pending).unwrap(), None);
    assert!(store.keys_in_region(KIND_CHUNK, 1, 0).unwrap().is_empty());
    store.write(&[(pending, Some(b"replacement"))]).unwrap();
    store.sync().unwrap();
    assert!(!reboot.exists(&path));
    store.forget(pending.region());
    assert_eq!(
        store.read(pending).unwrap().as_deref(),
        Some(b"replacement".as_slice())
    );
}

#[cfg(unix)]
#[test]
fn round_three_cold_read_does_not_cache_permission_failure() {
    use crate::vfs::{RealVfs, SyncMode};
    use std::{fs, os::unix::fs::PermissionsExt};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("world");
    let vfs = Arc::new(RealVfs::new(SyncMode::Full));
    let key = Key::chunk(0, 0);
    let store = SectorStore::open(vfs.clone(), &root, SectorOptions::default()).unwrap();
    store.write(&[(key, Some(b"durable"))]).unwrap();
    store.sync().unwrap();
    store.forget((0, 0));

    let perms = fs::metadata(&root).unwrap().permissions();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o600)).unwrap();
    let open = vfs.open(&store.region_path((0, 0)), false);
    let read = store.read(key);
    fs::set_permissions(&root, perms).unwrap();

    if open.is_ok() {
        return;
    }
    assert_eq!(open.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(read.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(
        store.read(key).unwrap().as_deref(),
        Some(b"durable".as_slice())
    );
}

#[test]
fn round_one_retries_interrupted_mkdir() {
    check_mkdir_retry(crate::sim::Op::Create, 2);
}

#[test]
fn round_one_retries_lost_mkdir() {
    check_mkdir_retry(crate::sim::Op::SyncDir, 1);
}

fn check_mkdir_retry(op: crate::sim::Op, nth: u64) {
    use crate::sim::{Crash, FaultPlan};

    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/saves/world");
    let options = SectorOptions::default();
    let key = Key::chunk(0, 0);
    vfs.set_faults(FaultPlan {
        ops: op.bit(),
        nth,
        repeat: 1,
        ..FaultPlan::NONE
    });
    assert!(SectorStore::open(vfs.clone(), root, options).is_err());
    vfs.set_faults(FaultPlan::NONE);
    let store = SectorStore::open(vfs.clone(), root, options).unwrap();
    store.write(&[(key, Some(b"durable"))]).unwrap();
    store.sync().unwrap();
    let reboot = testkit::cut_power(&vfs, Crash::LoseAll, &mut Rng::new(0));
    drop(store);
    let store = SectorStore::open(reboot, root, options).unwrap();
    assert_eq!(
        store.read(key).unwrap().as_deref(),
        Some(b"durable".as_slice())
    );
}

#[test]
fn round_one_damaged_dirty_marker_does_not_commit_a_cold_root() {
    use crate::{sim::Crash, vfs::read_exact_at};

    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/saves/world");
    let options = with_commit_each_flush();
    let cold = Key::chunk(0, 0);
    let other = Key::chunk(32, 0);
    let stable = testkit::record(cold, 1, 3000);
    let store = SectorStore::open(vfs.clone(), root, options).unwrap();
    store.write(&[(cold, Some(&stable))]).unwrap();
    drop(store);
    let store = SectorStore::open(vfs.clone(), root, options).unwrap();
    store
        .write(&[(cold, Some(&testkit::record(cold, 2, 3000)))])
        .unwrap();
    let marker = store.writer.lock().unwrap().commit.offset();
    let path = root.join("r.0.0.sr");
    let mut rng = Rng::new(0);
    let reboot = testkit::cut_power(&vfs, Crash::KeepAll, &mut rng);
    drop(store);

    let file = reboot.open(&path, false).unwrap();
    let newest = newest_root(&*file);
    let mut index = vec![0; newest.index_len as usize];
    read_exact_at(
        &*file,
        &mut index,
        u64::from(newest.index_unit) << newest.unit_shift,
    )
    .unwrap();
    let tables = format::decode_index(&index).unwrap();
    let unit = format::unpack(tables[0].1[cold.slot()].0).0;
    assert!(reboot.corrupt_bit(&path, (u64::from(unit) << newest.unit_shift) * 8));
    assert!(reboot.corrupt_bit(&root.join(COMMIT_FILE), marker * 8));

    let store = SectorStore::open(reboot.clone(), root, options).unwrap();
    store.write(&[(other, Some(b"other"))]).unwrap();
    store.sync().unwrap();
    let reboot = testkit::cut_power(&reboot, Crash::LoseAll, &mut rng);
    drop(store);
    let store = SectorStore::open(reboot, root, options).unwrap();
    assert_eq!(
        store.read(cold).unwrap().as_deref(),
        Some(stable.as_slice())
    );
    assert_eq!(
        store.read(other).unwrap().as_deref(),
        Some(b"other".as_slice())
    );
}

fn newest_root(file: &dyn VFile) -> format::Root {
    let mut header = vec![0; format::HEADER_BYTES as usize];
    crate::vfs::read_exact_at(file, &mut header, 0).unwrap();
    header
        .as_chunks::<COPY_BYTES>()
        .0
        .iter()
        .filter_map(|copy| format::Root::decode(copy, 0, 0))
        .max_by_key(|header| header.seq)
        .unwrap()
}

#[test]
fn round_one_region_load_reports_metadata_fault() {
    use crate::sim::{FaultPlan, Op};

    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/saves/world");
    let options = SectorOptions::default();
    let key = Key::chunk(0, 0);
    let store = SectorStore::open(vfs.clone(), root, options).unwrap();
    store.write(&[(key, Some(b"durable"))]).unwrap();
    drop(store);
    let store = SectorStore::open(vfs.clone(), root, options).unwrap();
    vfs.set_faults(FaultPlan {
        ops: Op::Len.bit(),
        nth: 1,
        repeat: 1,
        ..FaultPlan::NONE
    });
    assert_eq!(store.read(key).unwrap_err().kind(), io::ErrorKind::Other);
    assert_eq!(
        store.read(key).unwrap().as_deref(),
        Some(b"durable".as_slice())
    );
}

#[test]
fn round_one_readers_do_not_report_false_corruption() {
    use std::{sync::Barrier, thread};

    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/w");
    let store = SectorStore::open(vfs, root, SectorOptions::default()).unwrap();
    let key = Key::chunk(0, 0);
    let records = [vec![10; 907], vec![20; 1400], vec![30; 2198]];
    store.write(&[(key, Some(&records[0]))]).unwrap();
    let start = Barrier::new(5);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                start.wait();
                for _ in 0..10_000 {
                    let record = store.read(key).unwrap().unwrap();
                    assert!(records.contains(&record));
                }
            });
        }
        start.wait();
        for iteration in 0..4_000 {
            store
                .write(&[(key, Some(&records[iteration % records.len()]))])
                .unwrap();
            if iteration % 16 == 0 {
                store.sync().unwrap();
            }
        }
    });
}

#[test]
fn interrupted_repair_root_and_commit_keep_the_sync_floor() {
    use crate::{sim::Crash, vfs::read_exact_at};

    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/saves/world");
    let options = SectorOptions::default();
    let key = Key::chunk(0, 0);
    let stable = testkit::record(key, 1, 3000);
    let store = SectorStore::open(vfs.clone(), root, options).unwrap();
    store.write(&[(key, Some(&stable))]).unwrap();
    store.sync().unwrap();
    store
        .write(&[(key, Some(&testkit::record(key, 2, 3000)))])
        .unwrap();
    let mut rng = Rng::new(0);
    let first_boot = testkit::cut_power(&vfs, Crash::KeepAll, &mut rng);
    drop(store);

    let path = root.join("r.0.0.sr");
    let file = first_boot.open(&path, false).unwrap();
    let mut header = vec![0; format::HEADER_BYTES as usize];
    read_exact_at(&*file, &mut header, 0).unwrap();
    let newest = header
        .as_chunks::<{ format::COPY_BYTES }>()
        .0
        .iter()
        .filter_map(|copy| format::Root::decode(copy, 0, 0))
        .max_by_key(|root| root.seq)
        .unwrap();
    let mut index = vec![0; newest.index_len as usize];
    read_exact_at(
        &*file,
        &mut index,
        u64::from(newest.index_unit) << newest.unit_shift,
    )
    .unwrap();
    let tables = format::decode_index(&index).unwrap();
    let unit = format::unpack(tables[0].1[key.slot()].0).0;
    assert!(first_boot.corrupt_bit(&path, (u64::from(unit) << newest.unit_shift) * 8));

    let healed = Arc::new(first_boot.crash(Crash::LoseAll, &mut rng));
    let healthy = SectorStore::open(healed.clone(), root, options).unwrap();
    assert_eq!(
        healthy.read(key).unwrap().as_deref(),
        Some(stable.as_slice())
    );
    assert!(healthy.committed.load(SeqCst) > newest.flush);

    for budget in 1..=8 {
        for how in [Crash::LoseAll, Crash::KeepAll, Crash::Random] {
            let interrupted = Arc::new(first_boot.crash(Crash::LoseAll, &mut rng));
            interrupted.lose_power_after(budget);
            let attempt = SectorStore::open(interrupted.clone(), root, options);
            assert!(
                interrupted.power_lost(),
                "budget {budget} did not reach the repair or commit path"
            );
            let recovered = testkit::cut_power(&interrupted, how, &mut rng);
            drop(attempt);
            let store = SectorStore::open(recovered, root, options).unwrap();
            assert_eq!(
                store.read(key).unwrap().as_deref(),
                Some(stable.as_slice()),
                "budget {budget}, {how:?}"
            );
        }
    }
}

#[test]
fn live_fault_reopens_are_only_in_the_stress_campaign() {
    use crate::faultkit::{FaultCampaign, fault_check, fault_stress_check};

    let factory = factory(SectorOptions {
        max_open_regions: 1,
        ..SectorOptions::default()
    });
    let contract = fault_check(&factory, &KINDS, 0..32, FaultCampaign::ALL);
    let stress = fault_stress_check(&factory, &KINDS, 0..32, FaultCampaign::ALL);
    eprintln!(
        "reopen modes: contract {contract}; stress {stress}; {} live-fault reopens",
        stress.reopens_under_faults
    );
    assert_eq!(contract.reopens_under_faults, 0);
    assert!(contract.safe(), "{contract}: {:?}", contract.crash.examples);
    assert!(stress.reopens_under_faults > 0);
}

/// The crash test the brief asks for, at the default options.
#[test]
fn survives_harsh_crashes() {
    let seeds: u64 = std::env::var("SECTOR_CRASH_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2000);
    let started = std::time::Instant::now();
    let total = testkit::crash_check(
        &factory(SectorOptions::default()),
        &KINDS,
        0..seeds,
        CrashPlan::HARSH,
    );
    eprintln!("({:.1} s)", started.elapsed().as_secs_f64());
    eprintln!("sector-256, HARSH, seeds 0..{seeds}: {total}");
    assert!(total.safe(), "{total}\n{:#?}", total.examples);
}

#[test]
fn survives_harsh_crashes_at_other_units_and_with_commit_each_flush() {
    for options in [
        with_unit(9),
        with_unit(10),
        SectorOptions {
            commit_each_flush: true,
            ..SectorOptions::default()
        },
    ] {
        let report = testkit::crash_check(&factory(options), &KINDS, 0..300, CrashPlan::HARSH);
        eprintln!("{options:?}: {report}");
        assert!(
            report.safe(),
            "{options:?}: {report}\n{:#?}",
            report.examples
        );
    }
}

#[test]
fn detects_every_flipped_bit() {
    let (flipped, silent) =
        testkit::corruption_check(&factory(SectorOptions::default()), KIND_CHUNK, 0..2000);
    eprintln!("corruption_check: {flipped} bits flipped, {silent} silent");
    assert!(flipped > 1500);
    assert_eq!(silent, 0);
}

/// `corruption_check` syncs once, so every region has one root. This flips bits after
/// several flushes and a clean close, when an older root could be (wrongly) used instead
/// of a damaged newer one.
#[test]
fn detects_flipped_bits_after_several_flushes() {
    for options in [SectorOptions::default(), with_commit_each_flush()] {
        assert_eq!(flips_after_several_flushes(options, true, 600), 0);
    }
}

/// The same when the store stops without closing (a killed process): only with a commit
/// per flush is the last flush protected. Without it the flip cannot be told from a
/// write the stop cut short, and the older version comes back. Measured, not asserted.
#[test]
fn after_an_unclean_stop_only_a_commit_per_flush_protects_the_last_flush() {
    assert_eq!(
        flips_after_several_flushes(with_commit_each_flush(), false, 600),
        0
    );
    let silent = flips_after_several_flushes(SectorOptions::default(), false, 600);
    eprintln!("default options, unclean stop: {silent} of 600 flips gave silent damage");
}

fn with_commit_each_flush() -> SectorOptions {
    SectorOptions {
        commit_each_flush: true,
        ..SectorOptions::default()
    }
}

fn flips_after_several_flushes(options: SectorOptions, close: bool, seeds: u64) -> u64 {
    let root = Path::new("/world");
    let mut silent = 0;
    for seed in 0..seeds {
        let mut rng = Rng::new(seed);
        let vfs = Arc::new(SimVfs::new());
        let store = SectorStore::open(vfs.clone(), root, options).unwrap();
        let mut model = BTreeMap::new();
        for round in 0..4u32 {
            for i in 0..60 {
                let key = Key::new(KIND_CHUNK, (i * 7 + round as i32) % 40, i % 3);
                let value =
                    testkit::record(key, round * 100 + i as u32, 300 + rng.below(6000) as usize);
                store.write(&[(key, Some(&value))]).unwrap();
                model.insert(key, value);
            }
            store.sync().unwrap();
        }
        if close {
            drop(store);
        } else {
            std::mem::forget(store);
        }
        // Flip a bit somewhere in the files touched by the last flush.
        let paths = vfs.paths();
        let path = &paths[rng.below(paths.len() as u64) as usize];
        let len = vfs.open(path, false).unwrap().len().unwrap();
        // Half the flips go to the headers and indexes, half anywhere.
        let position = if rng.chance(50) {
            rng.below(2048.min(len) * 8)
        } else {
            rng.next_u64()
        };
        vfs.corrupt_bit(path, position);
        let Ok(store) = SectorStore::open(vfs.clone(), root, options) else {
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
    silent
}

#[test]
fn a_clean_close_needs_no_scan_and_reopens_with_everything() {
    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/w");
    let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
    let key = Key::new(KIND_POI, -40, 70);
    let value = testkit::record(key, 1, 5000);
    store.write(&[(key, Some(&value))]).unwrap();
    drop(store);
    let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
    assert!(store.writer.lock().unwrap().commit.clean);
    assert_eq!(store.read(key).unwrap().as_deref(), Some(value.as_slice()));
}

#[test]
fn maintenance_shrinks_files_after_churn() {
    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/w");
    let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
    let mut rng = Rng::new(3);
    let mut model = BTreeMap::new();
    for round in 0..20u32 {
        for slot in 0..300 {
            let key = Key::new(KIND_CHUNK, slot % 32, slot / 32);
            let value = testkit::record(key, round, 200 + rng.below(12_000) as usize);
            store.write(&[(key, Some(&value))]).unwrap();
            model.insert(key, value);
        }
        store.sync().unwrap();
    }
    let before = store.stats().unwrap();
    while store.maintain(1 << 20).unwrap() > 0 {}
    store.sync().unwrap();
    store.maintain(1 << 20).unwrap();
    let after = store.stats().unwrap();
    eprintln!("before {before:?}\nafter  {after:?}");
    assert!(after.file_bytes <= before.file_bytes);
    for (key, value) in &model {
        assert_eq!(store.read(*key).unwrap().as_deref(), Some(value.as_slice()));
    }
}

/// The same store code on the real filesystem, single-threaded and small: write, sync,
/// close, reopen, maintain, read back.
#[test]
fn works_on_the_real_filesystem() {
    use crate::vfs::{RealVfs, SyncMode};
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/scratch/sector-test");
    let _ = std::fs::remove_dir_all(&dir);
    let vfs: Arc<dyn Vfs> = Arc::new(RealVfs::new(SyncMode::None));
    let mut model = BTreeMap::new();
    let mut rng = Rng::new(9);
    {
        let store = SectorStore::open(vfs.clone(), &dir, SectorOptions::default()).unwrap();
        for round in 0..4u32 {
            for i in 0..150 {
                let key = Key::new(KINDS[i % 4], (i as i32 * 5) % 70 - 20, i as i32 % 3);
                let value = testkit::record(key, round, 100 + rng.below(20_000) as usize);
                store.write(&[(key, Some(&value))]).unwrap();
                model.insert(key, value);
            }
            store.sync().unwrap();
        }
    }
    let store = SectorStore::open(vfs.clone(), &dir, SectorOptions::default()).unwrap();
    while store.maintain(1 << 20).unwrap() > 0 {}
    store.sync().unwrap();
    for (key, value) in &model {
        assert_eq!(store.read(*key).unwrap().as_deref(), Some(value.as_slice()));
    }
    drop(store);
    let store = SectorStore::open(vfs, &dir, SectorOptions::default()).unwrap();
    assert_eq!(store.stats().unwrap().records, model.len() as u64);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

// Faults other than power loss (`docs/store-contract.md`).

mod faults {
    use super::*;
    use crate::sim::{Crash, FaultPlan, Op};

    fn value(key: Key, version: u32) -> Vec<u8> {
        testkit::record(key, version, 3000)
    }
    fn fail(vfs: &SimVfs, op: Op, nth: u64, sync_lands: u8) {
        vfs.set_faults(FaultPlan {
            ops: op.bit(),
            nth,
            repeat: 1,
            sync_lands,
            partial_writes: false,
            ..FaultPlan::NONE
        });
    }

    /// The index or root write of a batch fails after its records were placed. A later
    /// sync must not report success unless what reads return then survives a power
    /// loss. (The region used to be left out of the next flush: the sync succeeded,
    /// reads returned the new record, and a power loss brought back the old one.)
    #[test]
    fn a_failed_stage_is_never_covered_by_a_later_sync() {
        for nth in 1..=3 {
            let vfs = Arc::new(SimVfs::new());
            let root = Path::new("/w");
            let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
            let key = Key::new(KIND_CHUNK, 3, 4);
            store.write(&[(key, Some(&value(key, 1)))]).unwrap();
            store.sync().unwrap();
            fail(&vfs, Op::Write, nth, 0);
            assert!(
                store.write(&[(key, Some(&value(key, 2)))]).is_err(),
                "write {nth}"
            );
            vfs.set_faults(FaultPlan::NONE);
            let visible = store.read(key).unwrap();
            let synced = store.sync().is_ok();
            std::mem::forget(store);
            let after = Arc::new(vfs.crash(Crash::LoseAll, &mut Rng::new(1)));
            let store = SectorStore::open(after, root, SectorOptions::default()).unwrap();
            let got = store.read(key).unwrap();
            if synced {
                assert_eq!(
                    got, visible,
                    "write {nth}: a sync succeeded, then a power loss changed the record"
                );
            } else {
                assert_eq!(got, Some(value(key, 1)), "write {nth}");
            }
        }
    }

    /// A region file's sync fails and loses its unsynced pages for good; the retry
    /// would succeed with nothing to write. The store must not take that for a
    /// completed flush (it would free the extents of the durable root, and a power loss
    /// would bring back a root pointing at reused space).
    #[test]
    fn a_failed_region_sync_is_not_retried_into_a_false_success() {
        for lands in [0, 50] {
            let vfs = Arc::new(SimVfs::new());
            let root = Path::new("/w");
            let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
            let keys: Vec<Key> = (0..8).map(|i| Key::new(KIND_CHUNK, i, 0)).collect();
            for &key in &keys {
                store.write(&[(key, Some(&value(key, 1)))]).unwrap();
            }
            store.sync().unwrap();
            for &key in &keys {
                store.write(&[(key, Some(&value(key, 2)))]).unwrap();
            }
            fail(&vfs, Op::Sync, 1, lands);
            assert!(store.sync().is_err());
            vfs.set_faults(FaultPlan::NONE);
            let visible: Vec<_> = keys.iter().map(|k| store.read(*k).unwrap()).collect();
            if store.sync().is_ok() {
                // Then more writes reuse space, and the power goes.
                for &key in &keys {
                    store.write(&[(key, Some(&value(key, 3)))]).unwrap();
                }
                std::mem::forget(store);
                let after = Arc::new(vfs.crash(Crash::LoseAll, &mut Rng::new(1)));
                let store = SectorStore::open(after, root, SectorOptions::default()).unwrap();
                for (key, visible) in keys.iter().zip(&visible) {
                    assert_eq!(&store.read(*key).unwrap(), visible, "lands {lands}");
                }
            } else {
                // Refused until reopened: a reopen in the same boot finds the synced
                // records, and the store works again.
                drop(store);
                let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
                for &key in &keys {
                    assert_eq!(
                        store.read(key).unwrap(),
                        Some(value(key, 1)),
                        "lands {lands}"
                    );
                    store.write(&[(key, Some(&value(key, 4)))]).unwrap();
                }
                store.sync().unwrap();
                std::mem::forget(store);
                let after = Arc::new(vfs.crash(Crash::LoseAll, &mut Rng::new(1)));
                let store = SectorStore::open(after, root, SectorOptions::default()).unwrap();
                for &key in &keys {
                    assert_eq!(
                        store.read(key).unwrap(),
                        Some(value(key, 4)),
                        "lands {lands}"
                    );
                }
            }
        }
    }

    #[test]
    fn recovery_retry_persists_the_bytes_it_adopts() {
        let disk = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let options = with_commit_each_flush();
        let key = Key::chunk(0, 0);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(key, Some(b"stable"))]).unwrap();
        store.sync().unwrap();
        store.write(&[(key, Some(b"new"))]).unwrap();
        std::mem::forget(store);

        fail(&disk, Op::Sync, 1, 0);
        assert!(SectorStore::open(disk.clone(), root, options).is_err());
        disk.set_faults(FaultPlan::NONE);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        assert_eq!(store.read(key).unwrap().as_deref(), Some(b"new".as_slice()));
        store.sync().unwrap();
        let reboot = testkit::cut_power(&disk, Crash::LoseAll, &mut Rng::new(0));
        drop(store);
        let store = SectorStore::open(reboot, root, options).unwrap();
        assert_eq!(store.read(key).unwrap().as_deref(), Some(b"new".as_slice()));
    }

    #[test]
    fn recovery_retry_persists_a_previously_failed_repair() {
        let disk = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let options = with_commit_each_flush();
        let key = Key::chunk(0, 0);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(key, Some(b"stable"))]).unwrap();
        store.sync().unwrap();
        store.write(&[(key, Some(b"new"))]).unwrap();
        let mut rng = Rng::new(0);
        let disk = testkit::cut_power(&disk, Crash::KeepAll, &mut rng);
        drop(store);

        let path = root.join("r.0.0.sr");
        let newest = newest_root(&*disk.open(&path, false).unwrap());
        let index_at = u64::from(newest.index_unit) << newest.unit_shift;
        assert!(disk.corrupt_bit(&path, index_at * 8));
        fail(&disk, Op::Sync, 2, 0);
        assert!(SectorStore::open(disk.clone(), root, options).is_err());
        disk.set_faults(FaultPlan::NONE);

        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        assert_eq!(
            store.read(key).unwrap().as_deref(),
            Some(b"stable".as_slice())
        );
        let reboot = testkit::cut_power(&disk, Crash::LoseAll, &mut rng);
        drop(store);
        let store = SectorStore::open(reboot, root, options).unwrap();
        assert_eq!(
            store.read(key).unwrap().as_deref(),
            Some(b"stable".as_slice())
        );
    }

    #[test]
    fn reopen_reissues_a_dirty_marker_left_only_in_cache() {
        let disk = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let options = with_commit_each_flush();
        let cold = Key::chunk(0, 0);
        let other = Key::chunk(32, 0);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(cold, Some(b"stable"))]).unwrap();
        drop(store);

        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        fail(&disk, Op::Sync, 1, 0);
        assert!(store.write(&[(cold, Some(b"new"))]).is_err());
        disk.set_faults(FaultPlan::NONE);
        drop(store);

        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(cold, Some(b"new"))]).unwrap();
        let mut rng = Rng::new(0);
        let disk = testkit::cut_power(&disk, Crash::KeepAll, &mut rng);
        drop(store);

        let path = root.join("r.0.0.sr");
        let newest = newest_root(&*disk.open(&path, false).unwrap());
        let index_at = u64::from(newest.index_unit) << newest.unit_shift;
        assert!(disk.corrupt_bit(&path, index_at * 8));
        let store = SectorStore::open(disk, root, options).unwrap();
        store.write(&[(other, Some(b"other"))]).unwrap();
        store.sync().unwrap();
        assert_eq!(
            store.read(cold).unwrap().as_deref(),
            Some(b"stable".as_slice())
        );
    }

    /// An I/O error while the store recovers is an error, not a torn write: recovery
    /// must not fall back to an older root and commit that over synced records.
    #[test]
    fn a_read_error_during_recovery_never_repairs_synced_records_away() {
        let root = Path::new("/w");
        let vfs = Arc::new(SimVfs::new());
        let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
        let keys: Vec<Key> = (0..6).map(|i| Key::new(KIND_CHUNK, i, 1)).collect();
        for version in 1..=2 {
            for &key in &keys {
                store.write(&[(key, Some(&value(key, version)))]).unwrap();
            }
            store.sync().unwrap();
        }
        // Stopped without closing: the open after it checks the newest flush.
        std::mem::forget(store);
        for nth in 1..=24 {
            let disk = Arc::new(vfs.crash(Crash::KeepAll, &mut Rng::new(1)));
            fail(&disk, Op::Read, nth, 0);
            if let Ok(store) = SectorStore::open(disk.clone(), root, SectorOptions::default()) {
                disk.set_faults(FaultPlan::NONE);
                for &key in &keys {
                    assert_eq!(
                        store.read(key).unwrap(),
                        Some(value(key, 2)),
                        "read {nth} failed during recovery"
                    );
                }
            }
            disk.set_faults(FaultPlan::NONE);
            let store = SectorStore::open(disk, root, SectorOptions::default()).unwrap();
            for &key in &keys {
                assert_eq!(
                    store.read(key).unwrap(),
                    Some(value(key, 2)),
                    "read {nth} failed during recovery"
                );
            }
        }
    }

    /// An index entry that passes the index's checksum but places its record past the
    /// end of the file (a bug wrote it) is an error at read, before any buffer of its
    /// length is allocated. Found by the fuzzer.
    #[test]
    fn an_index_entry_past_the_end_of_the_file_is_an_error() {
        let vfs = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
        let key = Key::new(KIND_CHUNK, 0, 0);
        let other = Key::new(KIND_CHUNK, 1, 0);
        store
            .write(&[(key, Some(&value(key, 1))), (other, Some(&value(other, 1)))])
            .unwrap();
        drop(store);
        let path = root.join("r.0.0.sr");
        let file = vfs.open(&path, false).unwrap();
        let mut bytes = vec![0u8; file.len().unwrap() as usize];
        file.read_at(&mut bytes, 0).unwrap();
        let (copy, mut r) = (0..4)
            .filter_map(|c| {
                format::Root::decode(&bytes[c * format::COPY_BYTES..], 0, 0).map(|r| (c, r))
            })
            .max_by_key(|(_, r)| r.seq)
            .unwrap();
        let start = (r.index_unit as usize) << r.unit_shift;
        let mut tables = format::decode_index(&bytes[start..start + r.index_len as usize]).unwrap();
        let (unit, _) = format::unpack(tables[0].1[0].0);
        tables[0].1[0].0 = format::pack(unit, u32::MAX - 1);
        let index = format::encode_index(&tables);
        let at = bytes.len().div_ceil(256) * 256;
        file.write_at(&index, at as u64).unwrap();
        r.index_unit = (at >> r.unit_shift) as u32;
        r.index_len = index.len() as u32;
        r.index_hash = format::index_hash(&index, 0, 0);
        file.write_at(&r.slot_image(0, 0), format::slot_offset(copy / 2))
            .unwrap();
        file.sync().unwrap();
        let store = SectorStore::open(vfs, root, SectorOptions::default()).unwrap();
        assert!(store.read(key).is_err());
        assert_eq!(store.read(other).unwrap(), Some(value(other, 1)));
    }

    /// A flush fails, and so does the wipe of its roots, so the store cannot go back
    /// yet. A read in the meantime opens the region from its file again. It must not
    /// take the given-up root for its own: that root's records read whole from the page
    /// cache, but the next call wipes it. A store above that served them in between (the
    /// hybrid's tiered layer, whose sync syncs only its log) vouched for records that
    /// are then gone: the hybrid's "synced record lost after maintenance".
    #[test]
    fn a_region_opened_while_a_given_up_flush_is_on_disk_reads_the_last_flush() {
        let vfs = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
        let key = Key::new(KIND_CHUNK, 1, 2);
        store.write(&[(key, Some(&value(key, 1)))]).unwrap();
        store.sync().unwrap();
        store.write(&[(key, Some(&value(key, 2)))]).unwrap();
        // The region's sync fails (its pages land all the same), then every wipe.
        vfs.set_faults(FaultPlan {
            ops: Op::Sync.bit() | Op::Write.bit(),
            nth: 1,
            repeat: u64::MAX,
            sync_lands: 100,
            partial_writes: false,
            ..FaultPlan::NONE
        });
        assert!(store.sync().is_err());
        assert_eq!(store.read(key).unwrap(), Some(value(key, 1)));
        vfs.set_faults(FaultPlan::NONE);
        store.sync().unwrap();
        assert_eq!(store.read(key).unwrap(), Some(value(key, 1)));
    }

    /// The first flush creates the commit file. When the directory sync after that
    /// fails and loses the name for good, the next attempt must make the file again.
    /// The store used to keep the file it had; its name never reached the disk, and
    /// after a power loss the store opened as if it had been closed cleanly, skipped
    /// recovery and served records of a flush that never completed.
    #[test]
    fn a_commit_file_whose_creation_failed_is_made_again() {
        let vfs = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
        let key = Key::new(KIND_CHUNK, 1, 2);
        fail(&vfs, Op::SyncDir, 1, 0);
        assert!(store.write(&[(key, Some(&value(key, 1)))]).is_err());
        vfs.set_faults(FaultPlan::NONE);
        store.write(&[(key, Some(&value(key, 1)))]).unwrap();
        store.sync().unwrap();
        store.write(&[(key, Some(&value(key, 2)))]).unwrap();
        let after = vfs.crash(Crash::LoseAll, &mut Rng::new(1));
        assert!(
            after.exists(&root.join(COMMIT_FILE)),
            "the commit file's name is durable"
        );
        let store = SectorStore::open(Arc::new(after), root, SectorOptions::default()).unwrap();
        assert_eq!(store.read(key).unwrap(), Some(value(key, 1)));
    }

    #[test]
    fn round_two_reopen_after_lost_commit_name() {
        let disk = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let options = SectorOptions::default();
        let key = Key::chunk(0, 0);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        fail(&disk, Op::SyncDir, 1, 0);
        assert!(store.write(&[(key, Some(b"failed"))]).is_err());
        drop(store);
        disk.set_faults(FaultPlan::NONE);
        assert!(disk.exists(&root.join(COMMIT_FILE)));
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(key, Some(b"stable"))]).unwrap();
        store.sync().unwrap();
        let reboot = testkit::cut_power(&disk, Crash::LoseAll, &mut Rng::new(0));
        assert!(reboot.exists(&root.join(COMMIT_FILE)), "commit name lost");
        let store = SectorStore::open(reboot, root, options).unwrap();
        assert_eq!(store.read(key).unwrap().as_deref(), Some(&b"stable"[..]));
    }

    #[test]
    fn round_two_reopen_after_lost_region_name() {
        let disk = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let options = SectorOptions::default();
        let key = Key::chunk(0, 0);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(key, Some(b"first"))]).unwrap();
        disk.set_faults(FaultPlan {
            ops: Op::SyncDir.bit() | Op::Remove.bit(),
            nth: 1,
            repeat: u64::MAX,
            sync_lands: 0,
            ..FaultPlan::NONE
        });
        assert!(store.sync().is_err());
        drop(store);
        disk.set_faults(FaultPlan::NONE);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(key, Some(b"stable"))]).unwrap();
        store.sync().unwrap();
        let reboot = testkit::cut_power(&disk, Crash::LoseAll, &mut Rng::new(0));
        let store = SectorStore::open(reboot, root, options).unwrap();
        assert_eq!(store.read(key).unwrap().as_deref(), Some(&b"stable"[..]));
    }

    #[test]
    fn round_two_missing_commit_does_not_reuse_cold_flush() {
        let disk = Arc::new(SimVfs::new());
        let root = Path::new("/w");
        let options = SectorOptions::default();
        let cold = Key::chunk(0, 0);
        let target = Key::chunk(32, 0);
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(cold, Some(b"first"))]).unwrap();
        store.sync().unwrap();
        store.write(&[(cold, Some(b"second"))]).unwrap();
        store.sync().unwrap();
        let disk = testkit::cut_power(&disk, Crash::LoseAll, &mut Rng::new(0));
        drop(store);
        disk.remove(&root.join(COMMIT_FILE)).unwrap();
        disk.sync_dir(root).unwrap();
        let store = SectorStore::open(disk.clone(), root, options).unwrap();
        store.write(&[(target, Some(b"new"))]).unwrap();
        let file = disk
            .open(&store.pending_region_path(target.region()), false)
            .unwrap();
        let mut header = vec![0; format::HEADER_BYTES as usize];
        file.read_at(&mut header, 0).unwrap();
        let flush = header
            .as_chunks::<COPY_BYTES>()
            .0
            .iter()
            .filter_map(|copy| format::Root::decode(copy, 1, 0))
            .map(|root| root.flush)
            .max();
        assert!(flush.is_some_and(|flush| flush > 2), "staged {flush:?}");
        assert_eq!(store.read(cold).unwrap().as_deref(), Some(&b"second"[..]));
    }

    #[test]
    fn round_two_cold_read_retries_after_region_detaches() {
        use std::{sync::Barrier, thread};

        let disk = Arc::new(SimVfs::new());
        let options = SectorOptions {
            max_open_regions: 1,
            ..SectorOptions::default()
        };
        let store = SectorStore::open(disk.clone(), Path::new("/w"), options).unwrap();
        let key = Key::chunk(0, 0);
        let other = Key::chunk(32, 0);
        let opened = Barrier::new(2);
        let replaced = Barrier::new(2);
        store.write(&[(key, Some(b"stable"))]).unwrap();
        store.sync().unwrap();
        assert_eq!(store.read(other).unwrap(), None);
        assert!(
            !store.shards[shard_of(key.region())]
                .read()
                .unwrap()
                .contains_key(&key.region())
        );
        thread::scope(|scope| {
            let reader = scope.spawn(|| {
                store.read_with_cold_lookup(key, || {
                    opened.wait();
                    replaced.wait();
                })
            });
            opened.wait();
            let replace = || -> io::Result<()> {
                store.write(&[(key, Some(b"failed"))])?;
                fail(&disk, Op::Sync, 1, 0);
                assert!(store.sync().is_err());
                disk.set_faults(FaultPlan::NONE);
                store.write(&[(key, Some(b"reused"))])
            };
            let result = replace();
            replaced.wait();
            result.unwrap();
            assert_eq!(store.read(key).unwrap().as_deref(), Some(&b"reused"[..]));
            assert_eq!(
                reader.join().unwrap().unwrap().as_deref(),
                Some(&b"reused"[..])
            );
        });
    }
}

/// A region whose newest root claims a flush above the committed one (a bug or a lost
/// commit file left it) is read with that root's failed records taken from the root
/// before it. A later flush must write a repair root for it: the store's own flushes
/// are numbered past that root, and once a clean close commits them the next open
/// trusted the root whole, so the records that fell back pointed at damage again.
/// Found by the fuzzer (about 100,000 of 3.7 million inputs, seed 3).
#[test]
fn a_region_with_an_uncommitted_root_is_repaired_before_a_commit_covers_it() {
    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/w");
    let key = Key::new(KIND_CHUNK, 1, 2);
    let other = Key::new(KIND_CHUNK, 40, 0);
    let value = |k: Key, v: u32| testkit::record(k, v, 3000);
    let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
    store.write(&[(key, Some(&value(key, 1)))]).unwrap();
    store.sync().unwrap();
    store.write(&[(key, Some(&value(key, 2)))]).unwrap();
    store.sync().unwrap();
    drop(store);
    // The newest root of the region: a flush far above the committed one, and the
    // entry of `key` with a checksum its bytes do not match.
    let file = vfs.open(&root.join("r.0.0.sr"), false).unwrap();
    let mut bytes = vec![0u8; file.len().unwrap() as usize];
    file.read_at(&mut bytes, 0).unwrap();
    let (copy, mut r) = (0..4)
        .filter_map(|c| {
            format::Root::decode(&bytes[c * format::COPY_BYTES..], 0, 0).map(|r| (c, r))
        })
        .max_by_key(|(_, r)| r.seq)
        .unwrap();
    let start = (r.index_unit as usize) << r.unit_shift;
    let mut tables = format::decode_index(&bytes[start..start + r.index_len as usize]).unwrap();
    let entries = &mut tables
        .iter_mut()
        .find(|(kind, _)| *kind == KIND_CHUNK)
        .unwrap()
        .1;
    entries[key.slot()].1 ^= 1;
    let index = format::encode_index(&tables);
    let place = bytes.len().div_ceil(256) * 256;
    file.write_at(&index, place as u64).unwrap();
    r.index_unit = (place >> r.unit_shift) as u32;
    r.index_len = index.len() as u32;
    r.index_hash = format::index_hash(&index, 0, 0);
    r.flush = 50;
    file.write_at(&r.slot_image(0, 0), format::slot_offset(copy / 2))
        .unwrap();
    file.sync().unwrap();

    let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
    assert_eq!(store.read(key).unwrap(), Some(value(key, 1)));
    store.write(&[(other, Some(&value(other, 1)))]).unwrap();
    store.sync().unwrap();
    drop(store);
    let store = SectorStore::open(vfs, root, SectorOptions::default()).unwrap();
    assert_eq!(store.read(key).unwrap(), Some(value(key, 1)));
    assert_eq!(store.read(other).unwrap(), Some(value(other, 1)));
}

/// An index that passes its checksum but places two records over one extent (a bug
/// wrote it) must not lead a later write to destroy a record that read back whole:
/// freeing one entry's space would hand out the other's. Found by the fuzzer, which
/// saw thousands of such records go unreadable after one write to another key.
#[test]
fn overlapping_index_entries_never_cost_another_record() {
    let vfs = Arc::new(SimVfs::new());
    let root = Path::new("/w");
    let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
    let keys: Vec<Key> = (0..6).map(|i| Key::new(KIND_CHUNK, i, 0)).collect();
    for &key in &keys {
        store
            .write(&[(key, Some(&testkit::record(key, 1, 3000)))])
            .unwrap();
    }
    drop(store);
    // Point key 0's entry at key 1's extent, with a checksum that matches those bytes.
    let file = vfs.open(&root.join("r.0.0.sr"), false).unwrap();
    let mut bytes = vec![0u8; file.len().unwrap() as usize];
    file.read_at(&mut bytes, 0).unwrap();
    let (copy, mut r) = (0..4)
        .filter_map(|c| {
            format::Root::decode(&bytes[c * format::COPY_BYTES..], 0, 0).map(|r| (c, r))
        })
        .max_by_key(|(_, r)| r.seq)
        .unwrap();
    let start = (r.index_unit as usize) << r.unit_shift;
    let mut tables = format::decode_index(&bytes[start..start + r.index_len as usize]).unwrap();
    let (unit, len) = format::unpack(tables[0].1[1].0);
    let at = (unit as usize) << r.unit_shift;
    tables[0].1[0] = (
        tables[0].1[1].0,
        format::record_hash(keys[0], &bytes[at..at + len as usize]),
    );
    let index = format::encode_index(&tables);
    let place = bytes.len().div_ceil(256) * 256;
    file.write_at(&index, place as u64).unwrap();
    r.index_unit = (place >> r.unit_shift) as u32;
    r.index_len = index.len() as u32;
    r.index_hash = format::index_hash(&index, 0, 0);
    file.write_at(&r.slot_image(0, 0), format::slot_offset(copy / 2))
        .unwrap();
    file.sync().unwrap();

    let store = SectorStore::open(vfs.clone(), root, SectorOptions::default()).unwrap();
    let before: Vec<_> = keys.iter().map(|k| store.read(*k).ok().flatten()).collect();
    assert!(before[1].is_some());
    // Rewrite key 0 a few times and let maintenance run: key 1 must not suffer.
    for version in 2..6 {
        store
            .write(&[(keys[0], Some(&testkit::record(keys[0], version, 2500)))])
            .unwrap();
        store.sync().unwrap();
        store.maintain_all().unwrap();
    }
    drop(store);
    let store = SectorStore::open(vfs, root, SectorOptions::default()).unwrap();
    for (i, key) in keys.iter().enumerate().skip(1) {
        assert_eq!(store.read(*key).ok().flatten(), before[i], "{key:?}");
    }
    assert_eq!(
        store.read(keys[0]).unwrap(),
        Some(testkit::record(keys[0], 5, 2500))
    );
}

// A limit on open region files (`SectorOptions::max_open_regions`).

mod open_limit {
    use super::*;
    use crate::{
        StoreStats,
        faultkit::{FaultCampaign, fault_check},
        sim::Crash,
        vfs::{VFile, WriteClass},
    };
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering::Relaxed},
    };

    fn capped(cap: usize) -> SectorOptions {
        SectorOptions {
            max_open_regions: cap,
            ..SectorOptions::default()
        }
    }

    #[test]
    fn cache_hit_preserves_the_most_recent_region() {
        let store =
            SectorStore::open(Arc::new(SimVfs::new()), Path::new("/world"), capped(2)).unwrap();
        let hot = Key::chunk(0, 0);
        let cold = Key::chunk(32, 0);
        let incoming = Key::chunk(64, 0);
        store
            .write(&[(hot, Some(b"hot")), (cold, Some(b"cold"))])
            .unwrap();
        store.sync().unwrap();
        assert_eq!(store.read(hot).unwrap().as_deref(), Some(b"hot".as_slice()));
        store.write(&[(incoming, Some(b"incoming"))]).unwrap();
        let cached = |key: Key| {
            store.shards[shard_of(key.region())]
                .read()
                .unwrap()
                .contains_key(&key.region())
        };
        assert!(cached(hot));
        assert!(!cached(cold));
        assert!(cached(incoming));
    }

    /// Counts the region files open through it: a handle is open until its last
    /// reference is dropped, as a file descriptor would be.
    #[derive(Default)]
    struct Handles {
        open: AtomicUsize,
        peak: AtomicUsize,
    }
    impl Handles {
        fn open(&self) -> usize {
            self.open.load(Relaxed)
        }
        fn peak(&self) -> usize {
            self.peak.load(Relaxed)
        }
        fn reset_peak(&self) {
            self.peak.store(self.open(), Relaxed);
        }
    }
    struct CountingVfs {
        inner: Arc<dyn Vfs>,
        handles: Arc<Handles>,
    }
    struct CountedFile {
        inner: Arc<dyn VFile>,
        handles: Arc<Handles>,
    }
    impl Drop for CountedFile {
        fn drop(&mut self) {
            self.handles.open.fetch_sub(1, Relaxed);
        }
    }
    impl VFile for CountedFile {
        fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
            self.inner.read_at(buf, offset)
        }
        fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
            self.inner.write_at(buf, offset)
        }
        fn write_classified(
            &self,
            buf: &[u8],
            offset: u64,
            class: WriteClass,
            padding: usize,
        ) -> io::Result<()> {
            self.inner.write_classified(buf, offset, class, padding)
        }
        fn len(&self) -> io::Result<u64> {
            self.inner.len()
        }
        fn set_len(&self, len: u64) -> io::Result<()> {
            self.inner.set_len(len)
        }
        fn sync(&self) -> io::Result<()> {
            self.inner.sync()
        }
    }
    impl Vfs for CountingVfs {
        fn open(&self, path: &Path, create: bool) -> io::Result<Arc<dyn VFile>> {
            let file = self.inner.open(path, create)?;
            if path.extension().is_none_or(|e| e != "sr" && e != "pending") {
                return Ok(file);
            }
            let now = self.handles.open.fetch_add(1, Relaxed) + 1;
            self.handles.peak.fetch_max(now, Relaxed);
            Ok(Arc::new(CountedFile {
                inner: file,
                handles: self.handles.clone(),
            }))
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn remove(&self, path: &Path) -> io::Result<()> {
            self.inner.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.inner.rename(from, to)
        }
        fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
            self.inner.list(dir)
        }
        fn create_dir_all(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
            self.inner.create_dir_all(dir)
        }
        fn sync_dir_entry(&self, name: &Path, created: bool) -> io::Result<()> {
            self.inner.sync_dir_entry(name, created)
        }
        fn sync_existing_file_names(&self, dir: &Path) -> io::Result<()> {
            self.inner.sync_existing_file_names(dir)
        }
        fn sync_dir(&self, dir: &Path) -> io::Result<()> {
            self.inner.sync_dir(dir)
        }
    }

    fn counted(inner: Arc<dyn Vfs>) -> (Arc<dyn Vfs>, Arc<Handles>) {
        let handles = Arc::new(Handles::default());
        (
            Arc::new(CountingVfs {
                inner,
                handles: handles.clone(),
            }),
            handles,
        )
    }

    const CAP: usize = 4;
    const REGIONS: i32 = 24;

    /// Six records in each of 24 regions (a 6x4 grid of regions).
    fn keys() -> Vec<Key> {
        let mut keys = Vec::new();
        for r in 0..REGIONS {
            let (rx, rz) = (r % 6 - 3, r / 6 - 2);
            for i in 0..6 {
                keys.push(Key::new(
                    KINDS[i as usize % 4],
                    rx * 32 + i * 5,
                    rz * 32 + i,
                ));
            }
        }
        keys
    }
    fn value(key: Key, version: u32) -> Vec<u8> {
        testkit::record(key, version, 400 + (version as usize % 7) * 900)
    }
    fn check_all(store: &SectorStore, model: &BTreeMap<Key, Vec<u8>>) {
        for (key, value) in model {
            assert_eq!(
                store.read(*key).unwrap().as_deref(),
                Some(value.as_slice()),
                "{key:?}"
            );
        }
    }

    #[test]
    fn open_region_files_stay_under_the_limit_and_keep_every_record() {
        let sim = Arc::new(SimVfs::new());
        let (vfs, handles) = counted(sim.clone());
        let root = Path::new("/w");
        let store = SectorStore::open(vfs, root, capped(CAP)).unwrap();
        let keys = keys();
        let mut model = BTreeMap::new();
        // One region per batch, synced: never more than the limit open.
        for chunk in keys.chunks(6) {
            let batch: Vec<(Key, Vec<u8>)> = chunk.iter().map(|k| (*k, value(*k, 1))).collect();
            let writes: Vec<Write<'_>> = batch
                .iter()
                .map(|(k, v)| (*k, Some(v.as_slice())))
                .collect();
            store.write(&writes).unwrap();
            store.sync().unwrap();
            model.extend(batch);
            assert!(handles.peak() <= CAP, "peak {}", handles.peak());
        }
        assert!(store.evictions() > 0);
        check_all(&store, &model);
        assert!(handles.peak() <= CAP, "peak {} after reads", handles.peak());

        // One batch over every region: all of them dirty, so all open until the sync.
        let batch: Vec<(Key, Vec<u8>)> = keys.iter().map(|k| (*k, value(*k, 2))).collect();
        let writes: Vec<Write<'_>> = batch
            .iter()
            .map(|(k, v)| (*k, Some(v.as_slice())))
            .collect();
        store.write(&writes).unwrap();
        model.extend(batch);
        assert_eq!(store.open_regions(), REGIONS as usize);
        check_all(&store, &model);
        store.sync().unwrap();
        assert!(
            handles.open() <= CAP,
            "{} open after the sync",
            handles.open()
        );
        assert_eq!(store.open_regions(), handles.open());
        check_all(&store, &model);

        // Deletes and rewrites of regions closed and loaded again, then churn for
        // maintenance.
        for (n, key) in keys.iter().enumerate().step_by(5) {
            if n % 2 == 0 {
                store.write(&[(*key, None)]).unwrap();
                model.remove(key);
            } else {
                let v = value(*key, 3);
                store.write(&[(*key, Some(&v))]).unwrap();
                model.insert(*key, v);
            }
            store.sync().unwrap();
        }
        for version in 4..8 {
            for key in &keys {
                let v = value(*key, version);
                store.write(&[(*key, Some(&v))]).unwrap();
                model.insert(*key, v);
            }
            store.sync().unwrap();
        }
        handles.reset_peak();
        let mut wanted: Vec<Key> = KINDS
            .iter()
            .flat_map(|&kind| store.keys(kind).unwrap())
            .collect();
        wanted.sort();
        assert_eq!(wanted, model.keys().copied().collect::<Vec<_>>());
        assert!(
            handles.peak() <= CAP,
            "peak {} during keys()",
            handles.peak()
        );
        let stats: StoreStats = store.stats().unwrap();
        assert_eq!(stats.records, model.len() as u64);
        assert!(
            handles.peak() <= CAP,
            "peak {} during stats()",
            handles.peak()
        );
        let moved = store.maintain_all().unwrap();
        store.sync().unwrap();
        eprintln!(
            "maintain_all moved {moved} bytes; peak {} open",
            handles.peak()
        );
        assert!(moved > 0);
        assert!(
            handles.peak() <= CAP,
            "peak {} during maintain_all()",
            handles.peak()
        );
        assert!(handles.open() <= CAP);
        check_all(&store, &model);
        drop(store);
        assert_eq!(handles.open(), 0);

        // A clean reopen, and an unclean one: recovery reads every region and keeps few open.
        let (vfs, handles) = counted(sim.clone());
        let store = SectorStore::open(vfs, root, capped(CAP)).unwrap();
        check_all(&store, &model);
        for key in keys.iter().step_by(3) {
            let v = value(*key, 9);
            store.write(&[(*key, Some(&v))]).unwrap();
            store.sync().unwrap();
            model.insert(*key, v);
        }
        assert!(handles.peak() <= CAP, "peak {}", handles.peak());
        std::mem::forget(store);
        let after: Arc<dyn Vfs> = Arc::new(sim.crash(Crash::KeepAll, &mut Rng::new(1)));
        let (vfs, handles) = counted(after);
        let store = SectorStore::open(vfs, root, capped(CAP)).unwrap();
        assert!(
            handles.peak() <= CAP,
            "peak {} during recovery",
            handles.peak()
        );
        check_all(&store, &model);
        assert!(handles.peak() <= CAP);
    }

    /// Readers load regions the writer rewrites and closes again, all at once: no read
    /// may fail or return bytes not written for its key, and a region must never be
    /// loaded twice (a reader holding a closed copy would then miss its writes).
    #[test]
    fn concurrent_readers_and_a_writer_across_closed_regions() {
        let sim = Arc::new(SimVfs::new());
        let (vfs, handles) = counted(sim);
        let store = SectorStore::open(vfs, Path::new("/w"), capped(2)).unwrap();
        let keys = keys();
        for key in &keys {
            store.write(&[(*key, Some(&value(*key, 0)))]).unwrap();
        }
        store.sync().unwrap();
        let version = AtomicU64::new(0);
        let done = AtomicBool::new(false);
        let rounds = 12u32;
        std::thread::scope(|scope| {
            for t in 0..4u64 {
                let (store, keys, version, done) = (&store, &keys, &version, &done);
                scope.spawn(move || {
                    let mut rng = Rng::new(t);
                    let mut reads = 0u64;
                    while !done.load(SeqCst) || reads < 2000 {
                        let key = keys[rng.below(keys.len() as u64) as usize];
                        // Versions written before this read began, and the one being written.
                        let low = version.load(SeqCst).saturating_sub(1) as u32;
                        let got = store.read(key).unwrap_or_else(|e| panic!("{key:?}: {e}"));
                        let high = version.load(SeqCst) as u32 + 1;
                        let got = got.unwrap_or_else(|| panic!("{key:?} vanished"));
                        assert!(
                            (low..=high).any(|v| got == value(key, v)) || got == value(key, 0),
                            "{key:?}: bytes of no version between {low} and {high}"
                        );
                        if rng.chance(1) {
                            assert_eq!(
                                store.keys(key.kind).unwrap().len(),
                                keys.iter().filter(|k| k.kind == key.kind).count()
                            );
                        }
                        reads += 1;
                    }
                });
            }
            let mut rng = Rng::new(99);
            for round in 1..=rounds {
                version.store(round as u64, SeqCst);
                for chunk in keys.chunks(1 + rng.below(9) as usize) {
                    let batch: Vec<(Key, Vec<u8>)> =
                        chunk.iter().map(|k| (*k, value(*k, round))).collect();
                    let writes: Vec<Write<'_>> = batch
                        .iter()
                        .map(|(k, v)| (*k, Some(v.as_slice())))
                        .collect();
                    store.write(&writes).unwrap();
                    if rng.chance(30) {
                        store.sync().unwrap();
                    }
                }
                store.sync().unwrap();
                if round % 4 == 0 {
                    store.maintain(1 << 20).unwrap();
                }
            }
            done.store(true, SeqCst);
        });
        store.sync().unwrap();
        assert!(store.evictions() > 0);
        assert!(handles.open() <= 2, "{} open", handles.open());
        for key in &keys {
            assert_eq!(store.read(*key).unwrap(), Some(value(*key, rounds)));
        }
    }

    /// A store that adds its evictions to a counter when dropped, so the campaigns can
    /// show the limit was reached.
    struct Counting(SectorStore, Arc<AtomicU64>);
    impl Drop for Counting {
        fn drop(&mut self) {
            self.1.fetch_add(self.0.evictions(), Relaxed);
        }
    }
    impl RecordStore for Counting {
        fn read(&self, key: Key) -> io::Result<Option<Vec<u8>>> {
            self.0.read(key)
        }
        fn write(&self, batch: &[Write<'_>]) -> io::Result<()> {
            self.0.write(batch)
        }
        fn sync(&self) -> io::Result<()> {
            self.0.sync()
        }
        fn keys(&self, kind: u8) -> io::Result<Vec<Key>> {
            self.0.keys(kind)
        }
        fn stats(&self) -> io::Result<StoreStats> {
            self.0.stats()
        }
        fn maintain(&self, budget_bytes: u64) -> io::Result<u64> {
            self.0.maintain(budget_bytes)
        }
        fn maintain_all(&self) -> io::Result<u64> {
            self.0.maintain_all()
        }
    }
    fn counting_factory(
        options: SectorOptions,
        evicted: Arc<AtomicU64>,
    ) -> impl Fn(Arc<dyn Vfs>, &Path) -> io::Result<Box<dyn RecordStore>> + Sync {
        move |vfs, root| {
            Ok(Box::new(Counting(
                SectorStore::open(vfs, root, options)?,
                evicted.clone(),
            )))
        }
    }

    fn seeds(var: &str, default: u64) -> u64 {
        std::env::var(var)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(default)
    }

    /// The harness's keys fall in three regions, so a limit of 1 or 2 closes and
    /// reloads regions between nearly every operation.
    #[test]
    fn survives_harsh_crashes_with_few_open_regions() {
        let n = seeds("SECTOR_CAP_CRASH_SEEDS", 1000);
        for cap in [1, 2] {
            let evicted = Arc::new(AtomicU64::new(0));
            let factory = counting_factory(capped(cap), evicted.clone());
            let report = testkit::crash_check(&factory, &KINDS, 0..n, CrashPlan::HARSH);
            eprintln!(
                "cap {cap}, HARSH, seeds 0..{n}: {report}; {} evictions",
                evicted.load(Relaxed)
            );
            assert!(report.safe(), "cap {cap}: {report}\n{:#?}", report.examples);
            assert!(evicted.load(Relaxed) > 0);
        }
    }

    #[test]
    fn survives_recovery_faults_from_seed_439() {
        let capped = factory(capped(1));
        let report = fault_check(&capped, &KINDS, 439..440, FaultCampaign::ALL);
        assert!(report.safe(), "{report}\n{:#?}", report.crash.examples);
    }

    /// Cover both lost and retryable failed syncs at each cache limit.
    #[test]
    fn survives_the_fault_campaigns_with_few_open_regions() {
        let n = seeds("SECTOR_CAP_FAULT_SEEDS", 300);
        let campaigns = [
            ("all", FaultCampaign::ALL),
            (
                "all-retry",
                FaultCampaign {
                    sync_loses: false,
                    ..FaultCampaign::ALL
                },
            ),
        ];
        for (name, campaign) in campaigns {
            for cap in [1, 2] {
                let evicted = Arc::new(AtomicU64::new(0));
                let factory = counting_factory(capped(cap), evicted.clone());
                let report = fault_check(&factory, &KINDS, 0..n, campaign);
                eprintln!(
                    "cap {cap}, {name}, seeds 0..{n}: {report}; {} evictions",
                    evicted.load(Relaxed)
                );
                assert!(
                    report.safe(),
                    "cap {cap}, {name}: {report}\n{:#?}",
                    report.crash.examples
                );
                assert!(evicted.load(Relaxed) > 0);
            }
        }
    }

    #[test]
    fn conforms_with_few_open_regions() {
        for cap in [1, 4] {
            testkit::conformance(&factory(capped(cap)), &KINDS).unwrap();
        }
    }
}

/// Region files edited the way a bug could write them: every checksum holds, the
/// structure is still wrong. Each test is one cause of the fuzzer's findings
/// (`fuzz_store --target sector`): a later write, sync or reopen must never cost a
/// record that read back whole, nor lose a record whose write and sync succeeded.
mod structural {
    use super::*;
    use crate::sim::{FaultPlan, Op};
    use format::{COPY_BYTES, Root, Tables};

    const DIR: &str = "/w";

    fn value(key: Key, version: u32) -> Vec<u8> {
        testkit::record(key, version, 3000)
    }

    fn open(vfs: &Arc<SimVfs>) -> SectorStore {
        SectorStore::open(vfs.clone(), Path::new(DIR), SectorOptions::default()).unwrap()
    }

    fn region_file(vfs: &SimVfs, (rx, rz): (i32, i32)) -> (Arc<dyn VFile>, Vec<u8>) {
        let file = vfs
            .open(&Path::new(DIR).join(format!("r.{rx}.{rz}.sr")), false)
            .unwrap();
        let mut bytes = vec![0u8; file.len().unwrap() as usize];
        file.read_at(&mut bytes, 0).unwrap();
        (file, bytes)
    }

    /// The newest root of each slot, by sequence number: `(slot, root)`, newest first.
    fn roots(bytes: &[u8], (rx, rz): (i32, i32)) -> Vec<(usize, Root)> {
        let mut found: Vec<(usize, Root)> = Vec::new();
        for copy in 0..4 {
            if let Some(root) =
                Root::decode(&bytes[copy * COPY_BYTES..(copy + 1) * COPY_BYTES], rx, rz)
                && !found
                    .iter()
                    .any(|(s, r)| *s == copy / 2 && r.seq >= root.seq)
            {
                found.retain(|(s, _)| *s != copy / 2);
                found.push((copy / 2, root));
            }
        }
        found.sort_by_key(|(_, r)| std::cmp::Reverse(r.seq));
        found
    }

    fn index_of(bytes: &[u8], root: &Root) -> Tables {
        let start = (root.index_unit as usize) << root.unit_shift;
        format::decode_index(&bytes[start..start + root.index_len as usize]).unwrap()
    }

    /// Both copies of `root` written to `slot`, valid.
    fn put_root(file: &dyn VFile, region: (i32, i32), slot: usize, root: &Root) {
        file.write_at(
            &root.slot_image(region.0, region.1),
            format::slot_offset(slot),
        )
        .unwrap();
        file.sync().unwrap();
    }

    /// The newest root pointed at a copy of its index with `edit` applied, written at the
    /// end of the file with a valid checksum; `root` edits the root too.
    fn edit_newest(
        vfs: &SimVfs,
        region: (i32, i32),
        edit: impl FnOnce(&mut Tables, &[u8]),
        root: impl FnOnce(&mut Root),
    ) {
        let (file, bytes) = region_file(vfs, region);
        let (slot, mut r) = roots(&bytes, region)[0];
        let mut tables = index_of(&bytes, &r);
        edit(&mut tables, &bytes);
        let index = format::encode_index(&tables);
        let unit = 1usize << r.unit_shift;
        let place = bytes.len().div_ceil(unit) * unit;
        file.write_at(&index, place as u64).unwrap();
        r.index_unit = (place / unit) as u32;
        r.index_len = index.len() as u32;
        r.index_hash = format::index_hash(&index, region.0, region.1);
        root(&mut r);
        put_root(&*file, region, slot, &r);
    }

    fn entry(tables: &mut Tables, key: Key) -> &mut (u64, u64) {
        &mut tables
            .iter_mut()
            .find(|(kind, _)| *kind == key.kind)
            .unwrap()
            .1[key.slot()]
    }

    /// What each key reads, errors as `None`.
    fn reads(store: &SectorStore, keys: &[Key]) -> Vec<Option<Vec<u8>>> {
        keys.iter().map(|k| store.read(*k).ok().flatten()).collect()
    }

    /// The fuzzer's rule: a record that read back whole before reads the same now.
    fn assert_kept(store: &SectorStore, keys: &[Key], before: &[Option<Vec<u8>>]) {
        for (key, before) in keys.iter().zip(before) {
            if let Some(before) = before {
                assert!(
                    store.read(*key).ok().flatten().as_ref() == Some(before),
                    "{key:?} read whole before, not now"
                );
            }
        }
    }

    fn chunks(n: i32) -> Vec<Key> {
        (0..n).map(|i| Key::new(KIND_CHUNK, i, 0)).collect()
    }

    /// An entry placed in the region header, its checksum taken over the header's bytes
    /// there, read back whole: bytes of the roots, which the next root rewrites. The
    /// store places no record there, so such an entry is an error, never bytes.
    #[test]
    fn an_index_entry_in_the_header_is_never_served() {
        let vfs = Arc::new(SimVfs::new());
        let keys = chunks(6);
        let store = open(&vfs);
        for &key in &keys {
            store.write(&[(key, Some(&value(key, 1)))]).unwrap();
        }
        drop(store);
        edit_newest(
            &vfs,
            (0, 0),
            |tables, bytes| {
                *entry(tables, keys[0]) = (
                    format::pack(4, 600),
                    format::record_hash(keys[0], &bytes[1024..1624]),
                )
            },
            |_| {},
        );
        let store = open(&vfs);
        assert!(
            store.read(keys[0]).is_err(),
            "an entry in the header must not be served"
        );
        let before = reads(&store, &keys);
        let new = Key::new(KIND_CHUNK, 9, 0);
        store.write(&[(new, Some(&value(new, 1)))]).unwrap();
        store.sync().unwrap();
        drop(store);
        let store = open(&vfs);
        assert_kept(&store, &keys, &before);
        assert_eq!(store.read(new).unwrap(), Some(value(new, 1)));
    }

    /// A root that claims the highest sequence number: a root numbered after it would
    /// wrap to 0 and lose to it at the next open, which brings back the old index over
    /// extents reused since. Writes to the region must fail instead.
    #[test]
    fn a_root_with_the_highest_sequence_number_never_wins_over_a_later_write() {
        let vfs = Arc::new(SimVfs::new());
        let keys = chunks(4);
        let store = open(&vfs);
        for &key in &keys {
            store.write(&[(key, Some(&value(key, 1)))]).unwrap();
            store.sync().unwrap();
        }
        drop(store);
        let (file, bytes) = region_file(&vfs, (0, 0));
        let (slot, mut r) = roots(&bytes, (0, 0))[0];
        r.seq = u64::MAX;
        put_root(&*file, (0, 0), slot, &r);

        let store = open(&vfs);
        let before = reads(&store, &keys);
        assert!(before.iter().all(Option::is_some));
        // One write and sync: its root, numbered past the highest, must not lose to it.
        let wrote = store
            .write(&[(keys[0], Some(&value(keys[0], 2)))])
            .and_then(|()| store.sync())
            .is_ok();
        drop(store);
        let store = open(&vfs);
        assert_kept(&store, &keys[1..], &before[1..]);
        let now = store.read(keys[0]).ok().flatten();
        if wrote {
            assert!(
                now == Some(value(keys[0], 2)),
                "a synced write did not read back"
            );
        } else {
            assert!(now == before[0], "a write that failed changed the record");
        }
    }

    /// The newest root, of a flush never committed, gives another allocation unit than
    /// the root before it: damage (a file's unit never changes). The region is the older
    /// root's, read in that root's unit; with the newest root's unit (4 KiB) the older
    /// index was read wrong and new records went to unit 0, over the header.
    #[test]
    fn a_newest_root_with_another_unit_falls_back_to_the_older_root_in_its_own_unit() {
        let vfs = Arc::new(SimVfs::new());
        let keys = chunks(4);
        let store = open(&vfs);
        for &key in &keys {
            store.write(&[(key, Some(&value(key, 1)))]).unwrap();
        }
        store.sync().unwrap();
        store.write(&[(keys[0], Some(&value(keys[0], 2)))]).unwrap();
        store.sync().unwrap();
        drop(store);
        let (file, bytes) = region_file(&vfs, (0, 0));
        let (slot, mut r) = roots(&bytes, (0, 0))[0];
        r.unit_shift = 12;
        r.flush = 50;
        put_root(&*file, (0, 0), slot, &r);

        let store = open(&vfs);
        for &key in &keys {
            assert!(
                store.read(key).ok().flatten() == Some(value(key, 1)),
                "{key:?} must read the older root's record"
            );
        }
        let new = Key::new(KIND_CHUNK, 9, 0);
        store.write(&[(new, Some(&value(new, 1)))]).unwrap();
        store.sync().unwrap();
        drop(store);
        let store = open(&vfs);
        for &key in &keys {
            assert!(
                store.read(key).ok().flatten() == Some(value(key, 1)),
                "{key:?}"
            );
        }
        assert_eq!(store.read(new).unwrap(), Some(value(new, 1)));
    }

    /// The durable root's index lies past the end of the file (the file was cut short):
    /// it is not counted as used, so it must not be freed when the next root is durable
    /// either; by then a new record may lie there, and the next write would take it.
    #[test]
    fn a_durable_index_past_the_end_of_the_file_is_never_freed() {
        let vfs = Arc::new(SimVfs::new());
        let keys = chunks(4);
        let store = open(&vfs);
        for &key in &keys {
            store.write(&[(key, Some(&value(key, 1)))]).unwrap();
        }
        store.sync().unwrap();
        store.write(&[(keys[0], Some(&value(keys[0], 2)))]).unwrap();
        store.sync().unwrap();
        drop(store);
        let (file, bytes) = region_file(&vfs, (0, 0));
        let found = roots(&bytes, (0, 0));
        let (p_slot, mut p) = found[1];
        // The older root's index two units past the end, five units long (no other free
        // run has that size); the newest root's flush never committed and one of its
        // records fails its check, so the region is read with the older root as its
        // durable one.
        p.index_unit = (bytes.len().div_ceil(256) + 2) as u32;
        p.index_len = 5 * 256 - 16;
        put_root(&*file, (0, 0), p_slot, &p);
        edit_newest(
            &vfs,
            (0, 0),
            |tables, _| entry(tables, keys[0]).1 ^= 1,
            |r| r.flush = 50,
        );

        let store = open(&vfs);
        let before = reads(&store, &keys);
        // One batch that runs past the old index's place, a flush, then a record of five
        // units that a free run there would take.
        let big: Vec<Key> = (10..14).map(|x| Key::new(KIND_CHUNK, x, 0)).collect();
        let batch: Vec<(Key, Vec<u8>)> = big.iter().map(|&k| (k, value(k, 1))).collect();
        let batch: Vec<Write<'_>> = batch
            .iter()
            .map(|(k, v)| (*k, Some(v.as_slice())))
            .collect();
        store.write(&batch).unwrap();
        store.sync().unwrap();
        let small = Key::new(KIND_CHUNK, 20, 0);
        store
            .write(&[(small, Some(&testkit::record(small, 1, 1200)))])
            .unwrap();
        store.sync().unwrap();
        drop(store);
        let store = open(&vfs);
        assert_kept(&store, &keys, &before);
        for &key in &big {
            assert!(
                store.read(key).ok().flatten() == Some(value(key, 1)),
                "{key:?}"
            );
        }
        assert_eq!(
            store.read(small).unwrap(),
            Some(testkit::record(small, 1, 1200))
        );
    }

    /// Region (0,0) opened with a record taken from its older root: its newest root,
    /// of flush 50 (never committed), has one record that fails its check. `a0` falls
    /// back to version 1; `a2` is only in the newest root. Region (1,0) has a committed
    /// index that fails its checksum, so any write to it fails.
    fn fallback_region(vfs: &Arc<SimVfs>) -> (Key, Key, Key) {
        let (a0, a1, a2) = (
            Key::new(KIND_CHUNK, 0, 0),
            Key::new(KIND_CHUNK, 1, 0),
            Key::new(KIND_CHUNK, 2, 0),
        );
        let d = Key::new(KIND_CHUNK, 32, 0);
        let store = open(vfs);
        store
            .write(&[
                (a0, Some(&value(a0, 1))),
                (a1, Some(&value(a1, 1))),
                (d, Some(&value(d, 1))),
            ])
            .unwrap();
        store.sync().unwrap();
        store
            .write(&[(a0, Some(&value(a0, 2))), (a2, Some(&value(a2, 1)))])
            .unwrap();
        store.sync().unwrap();
        drop(store);
        edit_newest(
            vfs,
            (0, 0),
            |tables, _| entry(tables, a0).1 ^= 1,
            |r| r.flush = 50,
        );
        let (file, bytes) = region_file(vfs, (1, 0));
        let r = roots(&bytes, (1, 0))[0].1;
        let at = ((r.index_unit as u64) << r.unit_shift) + 8;
        file.write_at(&[!bytes[at as usize]], at).unwrap();
        file.sync().unwrap();
        (a0, a1, a2)
    }

    fn assert_fallback_region(store: &SectorStore, (a0, a1, a2): (Key, Key, Key)) {
        let reads = |key: Key| store.read(key).ok().flatten();
        assert!(
            reads(a0) == Some(value(a0, 1)),
            "a0 must read the older root's version"
        );
        assert!(reads(a1) == Some(value(a1, 1)), "a1");
        assert!(
            reads(a2) == Some(value(a2, 1)),
            "a2, which only the newest root has, is gone"
        );
    }

    /// A batch writes to the fallback region (its root goes over the newest root, which
    /// the older one must stay beside) and then fails in another region. Going back to
    /// the last flush must put the newest root back, not zeros: it still holds `a2`. The
    /// region must also be repaired before a later flush is committed, or the next open
    /// trusts the newest root whole and `a0` points at its failed record again.
    #[test]
    fn a_failed_batch_never_wipes_the_root_a_region_reads_from() {
        let vfs = Arc::new(SimVfs::new());
        let keys = fallback_region(&vfs);
        let store = open(&vfs);
        assert_fallback_region(&store, keys);
        let (a3, d2, e) = (
            Key::new(KIND_CHUNK, 3, 0),
            Key::new(KIND_CHUNK, 33, 0),
            Key::new(KIND_CHUNK, 64, 0),
        );
        assert!(
            store
                .write(&[(a3, Some(&value(a3, 1))), (d2, Some(&value(d2, 1)))])
                .is_err()
        );
        // A flush that does not touch the region (no read of it loads it again first),
        // committed at the close.
        store.write(&[(e, Some(&value(e, 1)))]).unwrap();
        store.sync().unwrap();
        assert_fallback_region(&store, keys);
        drop(store);
        let store = open(&vfs);
        assert_fallback_region(&store, keys);
        assert_eq!(store.read(e).unwrap(), Some(value(e, 1)));
    }

    /// The fallback region waits for its repair root; the flush that would write it fails
    /// before it writes any root (its commit write fails). The slot beside the durable
    /// root then holds the newest root the region reads `a2` from, not a root of this
    /// session: going back to the last flush must leave it alone.
    #[test]
    fn a_flush_that_fails_before_its_roots_wipes_nothing() {
        let vfs = Arc::new(SimVfs::new());
        let keys = fallback_region(&vfs);
        let store = open(&vfs);
        assert_fallback_region(&store, keys);
        vfs.set_faults(FaultPlan {
            ops: Op::Write.bit(),
            nth: 1,
            repeat: 1,
            ..FaultPlan::NONE
        });
        assert!(store.sync().is_err());
        vfs.set_faults(FaultPlan::NONE);
        assert_fallback_region(&store, keys);
        drop(store);
        let store = open(&vfs);
        assert_fallback_region(&store, keys);
    }
}
