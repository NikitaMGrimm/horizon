//! `SavedDataStorage`'s files under `data/minecraft/`, moved out of `save.rs` unchanged.
use super::{Result, Tag, WORLD_DATA_VERSION, read_dat, write_dat};
use std::path::{Path, PathBuf};

/// `SavedDataStorage.getDataFile`: the id's path under the data folder, with
/// the containment vanilla enforces (`resolveAgainst` normalizes and refuses
/// an escape, then `getDataFile` refuses a path outside the data directory).
/// A name that climbs above `data/minecraft/` is refused like vanilla's
/// `IllegalArgumentException`.
pub(super) fn saved_data_path(world: &Path, name: &str) -> PathBuf {
    let root = world.join("data").join("minecraft");
    let mut path = root.clone();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if path == root || !path.pop() {
                    panic!(
                        "SavedDataStorage attempted file access outside of data directory: {name}.dat"
                    );
                }
            }
            Component::RootDir | Component::Prefix(_) => panic!(
                "SavedDataStorage attempted file access outside of data directory: {name}.dat"
            ),
        }
    }
    path.with_extension("dat")
}
/// `SavedDataStorage.readSavedData`: the file's `data` tag, or `None` when
/// there is no usable file (vanilla logs the parse failure; a missing file
/// is quiet there too).
pub(super) fn read_saved_data(world: &Path, name: &str) -> Option<Tag> {
    let path = saved_data_path(world, name);
    let root = read_dat(&path)?;
    root.get("data").cloned().or_else(|| {
        // `readSavedData` logs a file it cannot use; a missing one is quiet.
        log::warn!("Horizon: saved data {name} has no data tag");
        None
    })
}
pub(super) fn write_saved_data(world: &Path, name: &str, data: Tag) -> Result<()> {
    write_dat(
        &saved_data_path(world, name),
        Tag::compound([
            ("data", data),
            ("DataVersion", Tag::Int(WORLD_DATA_VERSION)),
        ]),
    )
}
