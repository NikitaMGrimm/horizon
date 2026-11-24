//! The file operations a store may use, and their implementation on the real filesystem.
use std::{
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
    /// Create directories and sync the parents of the new directories, outermost
    /// first. This helper serializes its callers across VFS instances so one cannot
    /// return while another is still syncing newly created parents. After an error,
    /// already present names are not proof of durability; sync their parents explicitly.
    fn create_dir_all_durable(&self, dir: &Path) -> io::Result<()> {
        static CREATE: Mutex<()> = Mutex::new(());
        let _guard = CREATE.lock().unwrap_or_else(|err| err.into_inner());
        for name in self.create_dir_all(dir)? {
            self.sync_dir(parent_dir(&name))?;
        }
        Ok(())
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
/// Directory sync is a no-op on Windows.
pub struct RealVfs {
    mode: SyncMode,
    pub counters: Arc<IoCounters>,
}
impl RealVfs {
    pub fn new(mode: SyncMode) -> Self {
        Self {
            mode,
            counters: Arc::default(),
        }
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
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .open(path)?;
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
        std::fs::remove_file(path)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        if parent_dir(from) != parent_dir(to) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        std::fs::rename(from, to)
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
            match std::fs::create_dir(path) {
                Ok(()) => created.push(path.to_owned()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
                Err(error) => return Err(error),
            }
        }
        Ok(created)
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        if self.mode == SyncMode::None {
            return Ok(());
        }
        self.counters.syncs.fetch_add(1, Ordering::Relaxed);
        #[cfg(unix)]
        {
            sync_file(&File::open(dir)?, self.mode)
        }
        #[cfg(not(unix))]
        {
            let _ = dir;
            Ok(())
        }
    }
}
