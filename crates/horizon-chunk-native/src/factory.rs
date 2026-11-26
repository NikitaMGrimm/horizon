use crate::NativeBackend;
use horizon_chunk_store::vfs::{RealVfs, SyncMode};
use horizon_client_lib::{
    Result,
    save::{
        Backend, BackendFactory, LevelShape, is_native_world, set_backend_factory,
        validate_native_guard,
    },
};
use std::{
    collections::HashMap,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock, Weak},
};

pub use horizon_client_lib::save::NATIVE_STORE as STORE_DIR;

/// Register native storage selection before constructing a SaveDir. Returns false if a factory
/// is already installed.
pub fn install() -> bool {
    set_backend_factory(factory())
}

/// Build a SaveDir factory with the given policy. Factories share one registry of open folders.
pub fn factory() -> BackendFactory {
    static DIMENSIONS: OnceLock<Arc<Dimensions>> = OnceLock::new();
    let dimensions = DIMENSIONS.get_or_init(Arc::default);
    Box::new(move |world, root, shape| dimensions.choose(world, root, shape))
}

#[derive(Default)]
struct Dimensions {
    open: Mutex<HashMap<PathBuf, Weak<NativeBackend>>>,
    closed: Condvar,
}

pub(super) struct Lease {
    dimensions: Arc<Dimensions>,
    root: PathBuf,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.dimensions.open.lock().unwrap().remove(&self.root);
        self.dimensions.closed.notify_all();
    }
}

impl Dimensions {
    fn choose(
        self: &Arc<Self>,
        world: &Path,
        root: &Path,
        shape: LevelShape,
    ) -> Result<Option<Arc<dyn Backend>>> {
        if !is_native_world(world) {
            return match fs::symlink_metadata(root.join(STORE_DIR)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
                Ok(_) => Err(format!(
                    "{} has a native store but no native world metadata",
                    root.display()
                )
                .into()),
            };
        }
        validate_native_guard(world)?;
        let root = native_dimension_path(world, root)?;
        let store = root.join(STORE_DIR);
        let mut open = self.open.lock().unwrap();
        match fs::symlink_metadata(&store) {
            Ok(entry) if entry.is_dir() => (),
            Ok(_) => {
                return Err(format!("{} is not a native store directory", store.display()).into());
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
        for folder in ["region", "entities", "poi"] {
            if has_anvil(&root.join(folder))? {
                return Err(format!(
                    "{} contains Anvil records in a native world",
                    root.display()
                )
                .into());
            }
        }
        while let Some(entry) = open.get(&root) {
            if let Some(backend) = entry.upgrade() {
                drop(open);
                backend.check_shape(shape)?;
                return Ok(Some(backend));
            }
            open = self.closed.wait(open).unwrap();
        }
        let mut backend =
            NativeBackend::open(Arc::new(RealVfs::new(SyncMode::Full)), &store, shape)?;
        backend.lease = Some(Lease {
            dimensions: Arc::clone(self),
            root: root.clone(),
        });
        let backend = Arc::new(backend);
        open.insert(root, Arc::downgrade(&backend));
        Ok(Some(backend))
    }
}

fn native_dimension_path(world: &Path, root: &Path) -> Result<PathBuf> {
    let relative = root.strip_prefix(world)?;
    let world = fs::canonicalize(world)?;
    let mut path = world.clone();
    for component in relative.components() {
        match component {
            Component::Normal(name) => {
                path.push(name);
                match fs::symlink_metadata(&path) {
                    Ok(entry) if entry.is_dir() => (),
                    Ok(_) => {
                        return Err(format!(
                            "{} is not a real native dimension directory",
                            path.display()
                        )
                        .into());
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                    Err(err) => return Err(err.into()),
                }
            }
            Component::CurDir => (),
            Component::ParentDir if path != world => {
                path.pop();
            }
            _ => return Err(format!("{} is outside the native world", root.display()).into()),
        }
    }
    Ok(path)
}

fn has_anvil(path: &Path) -> io::Result<bool> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if has_anvil(&path)? {
                return Ok(true);
            }
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mca"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}
