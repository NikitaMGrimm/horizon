use super::{ANVIL_DIRS, Format, STORE_DIR};
use horizon_chunk_store::vfs::{RealVfs, SyncMode, Vfs};
use std::{fs, io, path::Path};

const RESERVATION: &str = "backup";

impl Format {
    fn journal(self) -> &'static str {
        match self {
            Self::Native => ".chunk-convert-to-native",
            Self::Anvil => ".chunk-convert-to-anvil",
        }
    }

    pub(super) fn backup(self) -> &'static str {
        match self {
            Self::Native => "chunks.anvil.backup",
            Self::Anvil => "chunks.horizon.backup",
        }
    }

    pub(super) fn dirs(self) -> &'static [&'static str] {
        match self {
            Self::Native => &[STORE_DIR],
            Self::Anvil => &ANVIL_DIRS,
        }
    }

    pub(super) fn other(self) -> Self {
        match self {
            Self::Native => Self::Anvil,
            Self::Anvil => Self::Native,
        }
    }
}

pub(super) fn exists_dir(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(entry) if entry.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "{} is not a directory",
            path.display()
        ))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

pub(super) fn require_absent(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("conversion output already exists: {}", path.display()),
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub(super) fn sync_dir(path: &Path) -> io::Result<()> {
    RealVfs::new(SyncMode::Full).sync_dir(path)
}

pub(super) fn start(
    root: &Path,
    stage: &Path,
    into: Format,
    step: &mut impl FnMut(),
) -> io::Result<()> {
    fs::create_dir(stage.join(RESERVATION))?;
    sync_dir(stage)?;
    step();
    let journal = root.join(into.journal());
    require_absent(&journal)?;
    fs::rename(stage, &journal)?;
    step();
    finish(root, into, step)
}

pub(super) fn has_journal(root: &Path) -> io::Result<bool> {
    for format in [Format::Native, Format::Anvil] {
        match fs::symlink_metadata(root.join(format.journal())) {
            Ok(_) => return Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(err),
        }
    }
    Ok(false)
}

pub(super) fn journal_format(root: &Path) -> io::Result<Option<Format>> {
    let native = exists_dir(&root.join(Format::Native.journal()))?;
    let anvil = exists_dir(&root.join(Format::Anvil.journal()))?;
    match (native, anvil) {
        (false, false) => Ok(None),
        (true, false) => Ok(Some(Format::Native)),
        (false, true) => Ok(Some(Format::Anvil)),
        (true, true) => Err(io::Error::other("conflicting conversion journals")),
    }
}

pub(super) fn recover(root: &Path) -> io::Result<Option<Format>> {
    let Some(into) = journal_format(root)? else {
        return Ok(None);
    };
    finish(root, into, &mut || {})?;
    Ok(Some(into))
}

fn finish(root: &Path, into: Format, step: &mut impl FnMut()) -> io::Result<()> {
    let journal = root.join(into.journal());
    let backup = root.join(into.backup());
    sync_dir(root)?;
    step();
    move_dir(&journal, RESERVATION, root, into.backup(), true, step)?;
    for &folder in into.other().dirs() {
        move_dir(root, folder, &backup, folder, into == Format::Anvil, step)?;
    }
    for &folder in into.dirs() {
        move_dir(&journal, folder, root, folder, true, step)?;
    }
    fs::remove_dir(&journal)?;
    step();
    sync_dir(root)?;
    step();
    Ok(())
}

fn move_dir(
    from_parent: &Path,
    from_name: &str,
    to_parent: &Path,
    to_name: &str,
    required: bool,
    step: &mut impl FnMut(),
) -> io::Result<()> {
    let from = from_parent.join(from_name);
    let to = to_parent.join(to_name);
    match (exists_dir(&from)?, exists_dir(&to)?) {
        (true, false) => {
            fs::rename(&from, &to)?;
            step();
        }
        (false, true) => {}
        (false, false) if !required => return Ok(()),
        _ => {
            return Err(io::Error::other(format!(
                "inconsistent conversion journal: {} -> {}",
                from.display(),
                to.display()
            )));
        }
    }
    sync_dir(to_parent)?;
    step();
    sync_dir(from_parent)?;
    step();
    Ok(())
}
