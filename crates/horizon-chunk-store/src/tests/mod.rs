use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, Weak},
};

use crate::{
    KIND_CHUNK, KIND_ENTITIES, Key, RecordStore, StoreStats, Write, crc32c, crc32c_append,
    faultkit::{FaultCampaign, fault_check},
    sim::Crash,
    testkit::{CrashPlan, conformance, crash_check},
    vfs::{RealVfs, SyncMode, Vfs, WriteClass, read_exact_at},
};

#[test]
fn crc32c_matches_the_published_check_value() {
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c_append(crc32c(b"1234"), b"56789"), 0xE306_9283);
}

#[test]
fn real_vfs_reads_and_writes_at_offsets() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let vfs = RealVfs::new(SyncMode::Full);
    let path = root.path().join("record");
    let file = vfs.open(&path, true)?;
    assert!(file.is_empty()?);
    file.write_classified(b"abc\0\0", 5, WriteClass::SectorPayload, 2)?;
    file.write_at(b"de", 6)?;
    file.set_len(8)?;
    file.sync()?;
    vfs.sync_dir(root.path())?;
    drop(file);
    let file = vfs.open(&path, false)?;
    let mut buf = [255; 8];
    read_exact_at(&*file, &mut buf, 0)?;
    assert_eq!(&buf, b"\0\0\0\0\0ade");
    assert_eq!(file.read_at(&mut buf, 6)?, 2);
    assert_eq!(&buf[..2], b"de");
    assert_eq!(
        read_exact_at(&*file, &mut buf, 6).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert_eq!(vfs.list(root.path())?, [path]);
    let counts = vfs.counters.snapshot();
    assert_eq!(counts.syncs, 2);
    let bytes = |class| {
        counts
            .classified_bytes()
            .find(|(entry, _)| *entry as usize == class)
            .unwrap()
            .1
    };
    assert_eq!(bytes(WriteClass::SectorPayload as usize), 3);
    assert_eq!(bytes(WriteClass::SectorPadding as usize), 2);
    Ok(())
}

#[test]
#[cfg(unix)]
fn real_vfs_sync_checks_the_directory() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let vfs = RealVfs::new(SyncMode::Full);
    vfs.sync_dir(root.path())?;
    assert_eq!(
        vfs.sync_dir(&root.path().join("absent"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Defect {
    None,
    SkipSync,
    WrongBytes,
}

struct ReferenceStore {
    vfs: Arc<dyn Vfs>,
    root: PathBuf,
    boot: Arc<ReferenceBoot>,
    defect: Defect,
}

/// The reference store's cache survives a handle reopen, but not a drive reboot.
#[derive(Default)]
struct ReferenceBoot {
    records: RwLock<BTreeMap<Key, Vec<u8>>>,
    dirty: Mutex<BTreeSet<Key>>,
}

impl ReferenceBoot {
    fn load(vfs: &dyn Vfs, root: &Path) -> io::Result<Self> {
        let mut records = BTreeMap::new();
        for path in vfs.list(root)? {
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if path.extension().and_then(|ext| ext.to_str()) != Some("rec") {
                continue;
            }
            let mut parts = stem.split('_');
            let (Some(kind), Some(x), Some(z), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(io::ErrorKind::InvalidData.into());
            };
            let invalid = |_| io::Error::from(io::ErrorKind::InvalidData);
            let key = Key::new(
                kind.parse().map_err(invalid)?,
                x.parse().map_err(invalid)?,
                z.parse().map_err(invalid)?,
            );
            let file = vfs.open(&path, false)?;
            let mut bytes = vec![0; file.len()? as usize];
            read_exact_at(&*file, &mut bytes, 0)?;
            match bytes.pop() {
                Some(0) => {}
                Some(1) => {
                    records.insert(key, bytes);
                }
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
        Ok(Self {
            records: RwLock::new(records),
            dirty: Mutex::default(),
        })
    }
}

fn reference_factory(
    defect: Defect,
) -> impl Fn(Arc<dyn Vfs>, &Path) -> io::Result<Box<dyn RecordStore>> {
    let cache = Mutex::new(None::<(Weak<dyn Vfs>, Arc<ReferenceBoot>)>);
    move |vfs, root| {
        let mut cache = cache.lock().unwrap();
        let drive = Arc::downgrade(&vfs);
        let boot = match &*cache {
            Some((cached, boot)) if drive.ptr_eq(cached) => boot.clone(),
            _ => {
                let boot = Arc::new(ReferenceBoot::load(&*vfs, root)?);
                *cache = Some((drive, boot.clone()));
                boot
            }
        };
        Ok(Box::new(ReferenceStore {
            vfs,
            root: root.to_owned(),
            boot,
            defect,
        }))
    }
}

impl RecordStore for ReferenceStore {
    fn read(&self, key: Key) -> io::Result<Option<Vec<u8>>> {
        let mut value = self.boot.records.read().unwrap().get(&key).cloned();
        if self.defect == Defect::WrongBytes
            && let Some(byte) = value.as_mut().and_then(|bytes| bytes.last_mut())
        {
            *byte ^= 1;
        }
        Ok(value)
    }

    fn write(&self, batch: &[Write<'_>]) -> io::Result<()> {
        let mut dirty = self.boot.dirty.lock().unwrap();
        let mut records = self.boot.records.write().unwrap();
        for &(key, value) in batch {
            if let Some(value) = value {
                records.insert(key, value.to_vec());
            } else {
                records.remove(&key);
            }
            dirty.insert(key);
        }
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        if self.defect == Defect::SkipSync {
            return Ok(());
        }
        let mut dirty = self.boot.dirty.lock().unwrap();
        let records = self.boot.records.read().unwrap();
        let staging = self.root.join("staging.tmp");
        for key in &*dirty {
            let path = self
                .root
                .join(format!("{}_{}_{}.rec", key.kind, key.x, key.z));
            if self.vfs.exists(&staging) {
                self.vfs.remove(&staging)?;
            }
            let mut bytes = records.get(key).cloned().unwrap_or_default();
            bytes.push(u8::from(records.contains_key(key)));
            let file = self.vfs.open(&staging, true)?;
            file.write_at(&bytes, 0)?;
            file.sync()?;
            self.vfs.rename(&staging, &path)?;
        }
        self.vfs.sync_dir(&self.root)?;
        dirty.clear();
        Ok(())
    }

    fn keys(&self, kind: u8) -> io::Result<Vec<Key>> {
        Ok(self
            .boot
            .records
            .read()
            .unwrap()
            .keys()
            .filter(|key| key.kind == kind)
            .copied()
            .collect())
    }

    fn stats(&self) -> io::Result<StoreStats> {
        let records = self.boot.records.read().unwrap();
        let mut file_bytes = 0;
        for path in self.vfs.list(&self.root)? {
            file_bytes += self.vfs.open(&path, false)?.len()?;
        }
        Ok(StoreStats {
            records: records.len() as u64,
            live_bytes: records.values().map(|value| value.len() as u64).sum(),
            file_bytes,
        })
    }
}

#[test]
fn crash_campaign_detects_lost_synced_records() {
    let good = reference_factory(Defect::None);
    let broken = reference_factory(Defect::SkipSync);
    let kinds = [KIND_CHUNK, KIND_ENTITIES];
    conformance(&good, &kinds).unwrap();
    let plan = CrashPlan {
        how: Crash::LoseAll,
        ..CrashPlan::HARSH
    };
    let report = crash_check(&good, &kinds, 0..4, plan);
    assert!(
        report.safe() && report.crashes > 0,
        "{report}: {:?}",
        report.examples
    );
    let report = crash_check(&broken, &kinds, 0..4, plan);
    eprintln!("skip sync: {report}");
    assert!(!report.safe() && report.lost_durable > 0, "{report}");
}

#[test]
fn fault_campaign_detects_wrong_record_bytes() {
    let good = reference_factory(Defect::None);
    let broken = reference_factory(Defect::WrongBytes);
    let kinds = [KIND_CHUNK, KIND_ENTITIES];
    let campaign = FaultCampaign::FAULTS_ONLY;
    let report = fault_check(&good, &kinds, 0..8, campaign);
    assert!(
        report.safe() && report.injected > 0,
        "{report}: {:?}",
        report.crash.examples
    );
    let report = fault_check(&broken, &kinds, 0..8, campaign);
    eprintln!("wrong bytes: {report}");
    assert!(!report.safe() && report.crash.garbage > 0, "{report}");
}
