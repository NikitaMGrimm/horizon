//! On-disk names shared by the game and offline world tools.
use std::{fs, io, path::Path};

pub const NATIVE_LEVEL: &str = "level.horizon.dat";
pub const NATIVE_STORE: &str = "chunks.horizon";

pub fn is_native(world: &Path) -> bool {
    !matches!(fs::symlink_metadata(world.join(NATIVE_LEVEL)), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

pub fn require_anvil(world: &Path, operation: &str) -> io::Result<()> {
    if is_native(world) {
        return Err(io::Error::other(format!(
            "Cannot {operation}: {} uses native Horizon chunk storage",
            world.display()
        )));
    }
    Ok(())
}
