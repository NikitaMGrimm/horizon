//! On-disk names shared by the game and offline world tools.
use std::{fs, io, path::Path};

pub const NATIVE_LEVEL: &str = "level.horizon.dat";
pub const NATIVE_STORE: &str = "chunks.horizon";
pub const CONVERT_JOURNAL: &str = ".chunk-convert-world";

pub fn is_native(world: &Path) -> bool {
    !matches!(fs::symlink_metadata(world.join(NATIVE_LEVEL)), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

pub fn has_conversion_journal(world: &Path) -> bool {
    !matches!(fs::symlink_metadata(world.join(CONVERT_JOURNAL)), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

/// Read the target format recorded in a world-level conversion journal, if present.
pub fn conversion_journal_target(world: &Path) -> io::Result<Option<String>> {
    let path = world.join(CONVERT_JOURNAL);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::other(format!(
                "{}: invalid chunk storage conversion journal",
                path.display()
            )));
        }
        Ok(_) => {}
    }
    let contents = fs::read_to_string(&path)?;
    let target = contents.trim();
    match target {
        "native" | "anvil" => Ok(Some(target.to_owned())),
        _ => Err(io::Error::other(format!(
            "{}: unreadable chunk storage conversion journal",
            path.display()
        ))),
    }
}

pub fn require_no_conversion_journal(world: &Path) -> io::Result<()> {
    if let Some(target) = conversion_journal_target(world)? {
        return Err(io::Error::other(format!(
            "{}: world has an unfinished chunk storage conversion to {target}; re-run the conversion to finish it",
            world.display()
        )));
    }
    Ok(())
}

pub fn require_anvil(world: &Path, operation: &str) -> io::Result<()> {
    require_no_conversion_journal(world)?;
    if is_native(world) {
        return Err(io::Error::other(format!(
            "Cannot {operation}: {} uses native Horizon chunk storage",
            world.display()
        )));
    }
    Ok(())
}
