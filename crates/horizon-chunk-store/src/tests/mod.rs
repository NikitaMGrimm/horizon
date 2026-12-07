mod crash_controls;
mod fault_controls;

pub(crate) use fault_controls::{Defect, reference_factory};

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use crate::vfs::{RealVfs, SyncMode, VFile, Vfs, WriteClass, read_exact_at};

#[test]
fn real_vfs_syncs_every_directory_parent() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("outer/world");
    let vfs = RealVfs::new(SyncMode::Full);
    let parents = root.ancestors().count() as u64 - 1;
    vfs.create_dir_all_durable(&root)?;
    assert!(root.is_dir());
    assert_eq!(vfs.counters.snapshot().syncs, parents);
    vfs.create_dir_all_durable(&root)?;
    assert_eq!(vfs.counters.snapshot().syncs, parents * 2);
    Ok(())
}

#[test]
fn concurrent_durable_mkdir_waits_for_parent_sync() -> io::Result<()> {
    use std::{sync::mpsc, thread, time::Duration};

    struct PausedSync {
        vfs: RealVfs,
        pause_dir: PathBuf,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl Vfs for PausedSync {
        fn open(&self, path: &Path, create: bool) -> io::Result<Arc<dyn VFile>> {
            self.vfs.open(path, create)
        }
        fn exists(&self, path: &Path) -> bool {
            self.vfs.exists(path)
        }
        fn remove(&self, path: &Path) -> io::Result<()> {
            self.vfs.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.vfs.rename(from, to)
        }
        fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
            self.vfs.list(dir)
        }
        fn create_dir_all(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
            self.vfs.create_dir_all(dir)
        }
        fn sync_dir_entry(&self, name: &Path, created: bool) -> io::Result<()> {
            if name.parent() == Some(self.pause_dir.as_path()) {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            self.vfs.sync_dir_entry(name, created)
        }
        fn sync_dir(&self, dir: &Path) -> io::Result<()> {
            self.vfs.sync_dir(dir)
        }
    }

    let temp = tempfile::tempdir()?;
    let dir = &temp.path().join("world");
    let (entered, in_sync) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let (started, starting) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    thread::scope(|scope| {
        let creator = scope.spawn(move || {
            PausedSync {
                vfs: RealVfs::new(SyncMode::Full),
                pause_dir: dir.parent().unwrap().to_owned(),
                entered,
                release: Mutex::new(release),
            }
            .create_dir_all_durable(dir)
        });
        in_sync.recv().unwrap();
        scope.spawn(move || {
            started.send(()).unwrap();
            let result = RealVfs::new(SyncMode::Full).create_dir_all_durable(dir);
            finished.send(result).unwrap();
        });
        starting.recv().unwrap();
        let early = done.recv_timeout(Duration::from_secs(1));
        resume.send(()).unwrap();
        creator.join().unwrap()?;
        assert!(
            matches!(early, Err(mpsc::RecvTimeoutError::Timeout)),
            "the second mkdir returned before the parent sync: {early:?}"
        );
        done.recv().unwrap()
    })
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
