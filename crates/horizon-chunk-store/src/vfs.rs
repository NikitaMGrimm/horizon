//! The file operations a store may use, and their implementation on the real filesystem.
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// The purpose of a write, for measuring bytes at the filesystem boundary.
#[derive(Clone, Copy, Debug)]
#[repr(usize)]
pub enum WriteClass {
    SectorPayload,
    SectorPadding,
    SectorRelocation,
    SectorIndex,
    SectorRoot,
    SectorCommit,
}

const WRITE_CLASSES: [WriteClass; 6] = [
    WriteClass::SectorPayload,
    WriteClass::SectorPadding,
    WriteClass::SectorRelocation,
    WriteClass::SectorIndex,
    WriteClass::SectorRoot,
    WriteClass::SectorCommit,
];

pub trait VFile: Send + Sync {
    /// Read at `offset` until `buf` is full or the file ends; returns the bytes read.
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
    /// Write all of `buf` at `offset`, growing the file as needed.
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()>;
    /// Count a write by purpose. For a coalesced sector payload write, `padding`
    /// counts the zeros between records. Other writes pass zero.
    fn write_classified(
        &self,
        buf: &[u8],
        offset: u64,
        _class: WriteClass,
        _padding: usize,
    ) -> io::Result<()> {
        self.write_at(buf, offset)
    }
    fn len(&self) -> io::Result<u64>;
    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }
    fn set_len(&self, len: u64) -> io::Result<()>;
    /// Make the file's contents and length durable.
    fn sync(&self) -> io::Result<()>;
}

pub trait Vfs: Send + Sync {
    /// Open for reading and writing. `create` makes a missing file; otherwise a missing
    /// file is `NotFound`.
    fn open(&self, path: &Path, create: bool) -> io::Result<Arc<dyn VFile>>;
    fn exists(&self, path: &Path) -> bool;
    fn remove(&self, path: &Path) -> io::Result<()>;
    /// Replace `to` with `from` in the same directory, atomically with respect to a
    /// crash. A cross-directory rename returns `InvalidInput`.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// The files directly in `dir`, sorted. A missing directory is empty.
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>>;
    /// Create missing directories and return their paths, outermost first. Each new
    /// directory's name is volatile until its parent is synced.
    fn create_dir_all(&self, dir: &Path) -> io::Result<Vec<PathBuf>>;
    /// Establish each name in the directory chain before creating its descendants.
    /// An existing name may still be volatile, for example after an interrupted open.
    fn create_dir_all_durable(&self, dir: &Path) -> io::Result<()> {
        static CREATE: Mutex<()> = Mutex::new(());
        let _guard = CREATE.lock().unwrap_or_else(|err| err.into_inner());
        let names: Vec<_> = dir
            .ancestors()
            .filter(|path| path.parent().is_some() && !path.as_os_str().is_empty())
            .filter(|path| *path != Path::new("."))
            .collect();
        for name in names.into_iter().rev() {
            let created = self.create_dir_all(name)?;
            self.sync_dir_entry(name, !created.is_empty())?;
        }
        Ok(())
    }
    /// Make a directory's name durable, or fail if an earlier sync may have discarded
    /// the update and it cannot be safely reissued. `created` identifies a fresh name.
    fn sync_dir_entry(&self, name: &Path, _created: bool) -> io::Result<()> {
        self.sync_dir(parent_dir(name))
    }
    /// Establish the file names seen on open, or fail if a previous sync may have
    /// discarded one and it cannot be safely reissued.
    fn sync_existing_file_names(&self, dir: &Path) -> io::Result<()> {
        self.sync_dir(dir)
    }
    /// Make the creations, renames and removals in `dir` durable.
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;
}

pub(crate) fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Read exactly `buf.len()` bytes at `offset`, or fail with `UnexpectedEof`.
pub fn read_exact_at(file: &dyn VFile, buf: &mut [u8], offset: u64) -> io::Result<()> {
    if file.read_at(buf, offset)? == buf.len() {
        Ok(())
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

/// What `VFile::sync` asks of the operating system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    /// No sync at all: how fast the path is when durability is not asked for.
    None,
    /// `fsync(2)`. Durable on Linux; on macOS the drive may still hold the data in its
    /// volatile cache.
    Fsync,
    /// macOS `F_BARRIERFSYNC`: ordering without waiting for the drive's cache flush.
    /// Elsewhere the same as `Full`.
    Barrier,
    /// What Rust's `File::sync_data` does: `fdatasync` on Linux, `F_FULLFSYNC` on macOS.
    /// This is what Horizon's `RegionFile::sync` calls.
    Full,
}

/// What the store asked of the filesystem, counted for write amplification and syscall
/// budgets.
#[derive(Default, Debug)]
pub struct IoCounters {
    pub reads: AtomicU64,
    pub read_bytes: AtomicU64,
    pub writes: AtomicU64,
    pub written_bytes: AtomicU64,
    pub syncs: AtomicU64,
    pub opens: AtomicU64,
    classified_bytes: [AtomicU64; WRITE_CLASSES.len()],
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoSnapshot {
    pub reads: u64,
    pub read_bytes: u64,
    pub writes: u64,
    pub written_bytes: u64,
    pub syncs: u64,
    pub opens: u64,
    classified_bytes: [u64; WRITE_CLASSES.len()],
}
impl IoSnapshot {
    pub fn classified_bytes(&self) -> impl Iterator<Item = (WriteClass, u64)> + '_ {
        WRITE_CLASSES.into_iter().zip(self.classified_bytes)
    }
}
impl IoCounters {
    pub fn snapshot(&self) -> IoSnapshot {
        IoSnapshot {
            reads: self.reads.load(Ordering::Relaxed),
            read_bytes: self.read_bytes.load(Ordering::Relaxed),
            writes: self.writes.load(Ordering::Relaxed),
            written_bytes: self.written_bytes.load(Ordering::Relaxed),
            syncs: self.syncs.load(Ordering::Relaxed),
            opens: self.opens.load(Ordering::Relaxed),
            classified_bytes: std::array::from_fn(|i| {
                self.classified_bytes[i].load(Ordering::Relaxed)
            }),
        }
    }
}
impl std::ops::Sub for IoSnapshot {
    type Output = IoSnapshot;
    fn sub(self, before: IoSnapshot) -> IoSnapshot {
        IoSnapshot {
            reads: self.reads - before.reads,
            read_bytes: self.read_bytes - before.read_bytes,
            writes: self.writes - before.writes,
            written_bytes: self.written_bytes - before.written_bytes,
            syncs: self.syncs - before.syncs,
            opens: self.opens - before.opens,
            classified_bytes: std::array::from_fn(|i| {
                self.classified_bytes[i] - before.classified_bytes[i]
            }),
        }
    }
}

/// The real filesystem, with reads and writes at explicit offsets.
pub struct RealVfs {
    mode: SyncMode,
    pub counters: Arc<IoCounters>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Creation {
    Pending,
    Unresolved,
}

/// Not covered: if both a directory sync and its cleanup fail, restarting the
/// process without rebooting forgets which names may exist only in cache. A reopened
/// store can then report a successful sync and still lose the name on a power cut.
static CREATIONS: Mutex<BTreeMap<PathBuf, Creation>> = Mutex::new(BTreeMap::new());

fn canonical_entry(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    Ok(parent_dir(path).canonicalize()?.join(name))
}

#[cfg(unix)]
fn open_dir(dir: &Path) -> io::Result<File> {
    File::open(dir)
}

#[cfg(windows)]
fn open_dir(dir: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
}

impl RealVfs {
    pub fn new(mode: SyncMode) -> Self {
        Self {
            mode,
            counters: Arc::default(),
        }
    }

    fn tracks_names(&self) -> bool {
        cfg!(any(unix, windows)) && self.mode != SyncMode::None
    }

    /// The outer result covers opening the parent; only the inner result can lose
    /// pending name updates.
    fn sync_names(
        &self,
        creations: &mut BTreeMap<PathBuf, Creation>,
        dir: &Path,
        entry: Option<(&Path, bool)>,
    ) -> io::Result<io::Result<()>> {
        if let Some((path, _)) = creations.iter().find(|(path, state)| {
            **state == Creation::Unresolved
                && match entry {
                    // Windows may spell the same directory name with different casing.
                    Some((name, _)) if !cfg!(windows) => *path == name,
                    _ => parent_dir(path) == dir,
                }
        }) {
            return Err(io::Error::other(format!(
                "cannot establish durability of {} after a failed directory sync",
                path.display()
            )));
        }
        self.counters.syncs.fetch_add(1, Ordering::Relaxed);
        #[cfg(any(unix, windows))]
        let file = match open_dir(dir) {
            Ok(file) => file,
            // A standard Windows user cannot open some system ancestors for writing.
            // Assume an untracked, existing name there predates us and is durable.
            // Check the whole parent so an alias of a tracked name cannot get a pass.
            #[cfg(windows)]
            Err(error)
                if matches!(entry, Some((_, false)))
                    && error.raw_os_error() == Some(5)
                    && !creations.keys().any(|path| parent_dir(path) == dir) =>
            {
                return Ok(Ok(()));
            }
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        let synced = sync_file(&file, self.mode);
        #[cfg(windows)]
        let synced = file.sync_all();
        #[cfg(not(any(unix, windows)))]
        let synced: io::Result<()> = Ok(());
        creations.retain(|path, state| {
            if parent_dir(path) != dir || *state != Creation::Pending {
                return true;
            }
            if synced.is_err() {
                *state = Creation::Unresolved;
                return true;
            }
            false
        });
        Ok(synced)
    }
}

struct RealFile {
    file: File,
    mode: SyncMode,
    counters: Arc<IoCounters>,
}

#[cfg(unix)]
fn pread(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}
#[cfg(unix)]
fn pwrite(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}
#[cfg(windows)]
fn pread(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}
#[cfg(windows)]
fn pwrite(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(file, buf, offset)?;
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn sync_file(file: &File, mode: SyncMode) -> io::Result<()> {
    match mode {
        SyncMode::None => Ok(()),
        SyncMode::Full => file.sync_data(),
        #[cfg(unix)]
        SyncMode::Fsync => {
            use std::os::fd::AsRawFd;
            // SAFETY: `fsync` on a descriptor this `File` owns.
            if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
        #[cfg(target_vendor = "apple")]
        SyncMode::Barrier => {
            use std::os::fd::AsRawFd;
            // SAFETY: `fcntl` with a command that takes no argument, on an owned descriptor.
            if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
        #[allow(unreachable_patterns)]
        _ => file.sync_data(),
    }
}

impl VFile for RealFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            match pread(&self.file, &mut buf[done..], offset + done as u64) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        self.counters.reads.fetch_add(1, Ordering::Relaxed);
        self.counters
            .read_bytes
            .fetch_add(done as u64, Ordering::Relaxed);
        Ok(done)
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        pwrite(&self.file, buf, offset)?;
        self.counters.writes.fetch_add(1, Ordering::Relaxed);
        self.counters
            .written_bytes
            .fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(())
    }
    fn write_classified(
        &self,
        buf: &[u8],
        offset: u64,
        class: WriteClass,
        padding: usize,
    ) -> io::Result<()> {
        self.write_at(buf, offset)?;
        self.counters.classified_bytes[class as usize]
            .fetch_add((buf.len() - padding) as u64, Ordering::Relaxed);
        if padding > 0 {
            self.counters.classified_bytes[WriteClass::SectorPadding as usize]
                .fetch_add(padding as u64, Ordering::Relaxed);
        }
        Ok(())
    }
    fn len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }
    fn sync(&self) -> io::Result<()> {
        self.counters.syncs.fetch_add(1, Ordering::Relaxed);
        sync_file(&self.file, self.mode)
    }
}

impl Vfs for RealVfs {
    fn open(&self, path: &Path, create: bool) -> io::Result<Arc<dyn VFile>> {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        let file = if create && self.tracks_names() {
            let name = canonical_entry(path)?;
            let mut creations = CREATIONS.lock().unwrap();
            match options.clone().create_new(true).open(path) {
                Ok(file) => {
                    creations.insert(name, Creation::Pending);
                    file
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => options.open(path)?,
                Err(error) => return Err(error),
            }
        } else {
            options.create(create).truncate(false).open(path)?
        };
        self.counters.opens.fetch_add(1, Ordering::Relaxed);
        Ok(Arc::new(RealFile {
            file,
            mode: self.mode,
            counters: self.counters.clone(),
        }))
    }
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        if !self.tracks_names() {
            return std::fs::remove_file(path);
        }
        let name = canonical_entry(path)?;
        let mut creations = CREATIONS.lock().unwrap();
        let removed = std::fs::remove_file(path);
        if removed.is_ok()
            || removed
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            creations.remove(&name);
        }
        removed
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        if parent_dir(from) != parent_dir(to) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if !self.tracks_names() || from == to {
            return std::fs::rename(from, to);
        }
        let from_name = canonical_entry(from)?;
        let to_name = canonical_entry(to)?;
        let mut creations = CREATIONS.lock().unwrap();
        std::fs::rename(from, to)?;
        if creations.remove(&from_name).is_some() || creations.contains_key(&to_name) {
            creations.insert(to_name, Creation::Pending);
        }
        Ok(())
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                files.push(entry.path());
            }
        }
        files.sort();
        Ok(files)
    }
    fn create_dir_all(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let mut missing: Vec<_> = dir
            .ancestors()
            .take_while(|path| !path.as_os_str().is_empty() && !path.is_dir())
            .collect();
        let mut created = Vec::new();
        while let Some(path) = missing.pop() {
            if path.file_name().is_none() && path.is_dir() {
                continue;
            }
            let tracking = if self.tracks_names() {
                Some((CREATIONS.lock().unwrap(), canonical_entry(path)?))
            } else {
                None
            };
            match std::fs::create_dir(path) {
                Ok(()) => {
                    if let Some((mut creations, name)) = tracking {
                        creations.insert(name, Creation::Pending);
                    }
                    created.push(path.to_owned());
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
                Err(error) => return Err(error),
            }
        }
        Ok(created)
    }
    fn sync_dir_entry(&self, name: &Path, created: bool) -> io::Result<()> {
        if !self.tracks_names() {
            if self.mode != SyncMode::None {
                self.counters.syncs.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(());
        }
        let dir = parent_dir(name).canonicalize()?;
        let name = match name.file_name() {
            Some(segment) => dir.join(segment),
            None => name.canonicalize()?,
        };
        let mut creations = CREATIONS.lock().unwrap();
        let pending = creations.get(&name) == Some(&Creation::Pending);
        let synced = self.sync_names(&mut creations, &dir, Some((&name, created)))?;
        if synced.is_err() && pending && std::fs::remove_dir(&name).is_ok() {
            creations.remove(&name);
        }
        synced
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        if self.tracks_names() {
            let dir = dir.canonicalize()?;
            return self.sync_names(&mut CREATIONS.lock().unwrap(), &dir, None)?;
        }
        if self.mode != SyncMode::None {
            self.counters.syncs.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[test]
fn round_three_mkdir_is_tracked_before_the_parent_can_sync() {
    let temp = tempfile::tempdir().unwrap();
    let child = temp.path().join("child");
    let vfs = RealVfs::new(SyncMode::Full);
    assert_eq!(
        vfs.create_dir_all(&child).unwrap(),
        std::slice::from_ref(&child)
    );
    let name = canonical_entry(&child).unwrap();
    assert!(
        CREATIONS.lock().unwrap().get(&name) == Some(&Creation::Pending),
        "mkdir did not register the child before the parent could sync"
    );
    vfs.sync_dir(temp.path()).unwrap();
    assert!(!CREATIONS.lock().unwrap().contains_key(&name));
    vfs.sync_dir_entry(&child, true).unwrap();
    assert!(!CREATIONS.lock().unwrap().contains_key(&name));
}

#[cfg(all(test, unix))]
#[test]
fn round_two_parent_open_failure_does_not_block_existing_directory() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("parent");
    let existing = parent.join("existing");
    fs::create_dir_all(&existing).unwrap();
    let vfs = RealVfs::new(SyncMode::Full);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o300)).unwrap();
    let first = vfs.sync_dir_entry(&existing, false);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    if first.is_ok() {
        return;
    }
    assert_eq!(first.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    vfs.create_dir_all_durable(&existing.join("world")).unwrap();
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::{
        Key, RecordStore,
        sector::{SectorOptions, SectorStore},
    };

    #[test]
    fn flush_directory_and_report_missing_directory() {
        let temp = tempfile::tempdir().unwrap();
        let vfs = RealVfs::new(SyncMode::Full);
        vfs.sync_dir(temp.path()).unwrap();
        assert_eq!(
            vfs.sync_dir(&temp.path().join("missing"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn durable_directory_chain_clears_name_tracking() {
        let temp = tempfile::tempdir().unwrap();
        let outer = temp.path().join("saves");
        let root = outer.join("world");
        let vfs = RealVfs::new(SyncMode::Full);
        vfs.create_dir_all_durable(&root).unwrap();
        let creations = CREATIONS.lock().unwrap();
        for dir in [&outer, &root] {
            assert!(dir.is_dir());
            assert!(!creations.contains_key(&canonical_entry(dir).unwrap()));
        }
    }

    #[test]
    fn access_denied_is_only_ignored_for_existing_ancestors() {
        let profile = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        let parent = profile.parent().unwrap();
        let vfs = RealVfs::new(SyncMode::Full);
        if let Err(error) = vfs.sync_dir(parent) {
            assert_eq!(error.raw_os_error(), Some(5));
            vfs.sync_dir_entry(&profile, false).unwrap();
            assert_eq!(
                vfs.sync_dir_entry(&profile, true)
                    .unwrap_err()
                    .raw_os_error(),
                Some(5)
            );
        }
    }

    #[test]
    fn removed_file_can_be_recreated_while_old_handle_is_open() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("region");
        let vfs = RealVfs::new(SyncMode::Full);
        let old = vfs.open(&path, true).unwrap();
        old.write_at(b"old", 0).unwrap();
        vfs.sync_dir(temp.path()).unwrap();
        vfs.remove(&path).unwrap();
        let new = vfs.open(&path, true).unwrap();
        assert_eq!(new.len().unwrap(), 0);
        new.write_at(b"new", 0).unwrap();
        let mut bytes = [0; 3];
        read_exact_at(old.as_ref(), &mut bytes, 0).unwrap();
        assert_eq!(&bytes, b"old");
        vfs.sync_dir(temp.path()).unwrap();
    }

    #[test]
    fn reopen_after_deleting_the_last_record_in_a_region() {
        let temp = tempfile::tempdir().unwrap();
        let vfs = Arc::new(RealVfs::new(SyncMode::Full));
        let open =
            || SectorStore::open(vfs.clone(), temp.path(), SectorOptions::default()).unwrap();
        let key = Key::chunk(32, 0);
        let store = open();
        store.write(&[(key, Some(b"old"))]).unwrap();
        store.sync().unwrap();
        store.write(&[(key, None)]).unwrap();
        store.sync().unwrap();
        drop(store);
        let store = open();
        assert_eq!(store.read(key).unwrap(), None);
        store.write(&[(key, Some(b"new"))]).unwrap();
        store.sync().unwrap();
        drop(store);
        assert_eq!(
            open().read(key).unwrap().as_deref(),
            Some(b"new".as_slice())
        );
    }
}
