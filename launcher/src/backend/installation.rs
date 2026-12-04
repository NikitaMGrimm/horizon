//! Installation publication excludes concurrent capability snapshots.
use super::*;

/// The file in an installed version that holds the SHA-256 its archive was checked against.
const ARCHIVE_SHA256: &str = ".archive-sha256";

/// The SHA-256 the archive of the installed version `tag` was checked against when it was
/// installed; None when it isn't installed, or was installed before this was recorded.
pub(crate) fn installed_archive(tag: &str) -> Option<String> {
    let text = fs::read_to_string(version_dir(tag).join(ARCHIVE_SHA256)).ok()?;
    (text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())).then_some(text)
}

/// A lock on installed version `tag`'s folder, released when dropped. A build copying from the
/// folder holds it shared ([`version_lock`]), and an install holds it exclusively while it
/// removes the folder and puts the new one in place. So a copy reads one install whole, never
/// part of the one before and part of the next: another launcher, or the window and the CLI,
/// may install the same tag again meanwhile. Taken after the installation lease, never before.
pub(crate) struct VersionLock(fs::File);

impl Drop for VersionLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Waits for [`VersionLock`] on `tag`, exclusive or shared. Its file is in `versions/.locks`, apart
/// from the version folders, so removing a version never removes it.
pub(crate) fn version_lock(tag: &str, exclusive: bool) -> Result<VersionLock, String> {
    version_lock_in(&versions_dir(), tag, exclusive)
}

/// [`version_lock`] for the version folders in `root`.
pub(crate) fn version_lock_in(
    root: &Path,
    tag: &str,
    exclusive: bool,
) -> Result<VersionLock, String> {
    let locks = root.join(".locks");
    fs::create_dir_all(&locks).map_err(|e| format!("{}: {e}", locks.display()))?;
    let path = locks.join(format!("{tag}.lock"));
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    match exclusive {
        true => file.lock(),
        false => file.lock_shared(),
    }
    .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(VersionLock(file))
}

/// An install's own staging folder beside the version folders (`.<tag>.partial-<random>`), made new
/// under a name no folder has yet and removed when dropped. Two installs of one tag (another
/// launcher, or the window and the CLI) never share one, so neither unpacks an archive the other
/// wrote after it was checked, and an install never takes over or removes another's folder, a
/// crashed one's included.
fn staging(root: &Path, tag: &str) -> Result<tempfile::TempDir, String> {
    fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    tempfile::Builder::new()
        .prefix(&format!(".{tag}.partial-"))
        .tempdir_in(root)
        .map_err(|e| format!("{}: {e}", root.display()))
}

#[cfg(test)]
thread_local! {
    /// What a test runs on an install's thread once its download is checked, before it unpacks.
    pub(crate) static AFTER_DOWNLOAD: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn install_as(
    release: &Release,
    tag: &str,
    sha256: &str,
    requested_architecture: Option<GameArchitecture>,
    progress: impl Fn(f32),
) -> Result<(), String> {
    let _publication =
        crate::run_leases::installation().map_err(crate::native_mods::cache_error)?;
    let (url, size) = release
        .asset
        .clone()
        .ok_or_else(|| crate::refusals::no_build(Some(tag)))?;
    let root = versions_dir();
    let staging = staging(&root, tag)?;
    let partial = staging.path();
    let archive = partial.join("download");
    download(&url, size, sha256, &archive, &progress)?;
    #[cfg(test)]
    AFTER_DOWNLOAD.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
    let unpacked = partial.join("unpacked");
    unpack(&archive, &url, &unpacked)?;
    progress(0.97);
    // The archives hold one top folder (horizon-linux-x86_64/...); the version folder is its contents.
    let entries: Vec<_> = fs::read_dir(&unpacked)
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    let top = match entries.as_slice() {
        [only] if only.path().is_dir() => only.path(),
        _ => unpacked.clone(),
    };
    if !top.join(CLIENT).exists() {
        return Err(format!("The download has no {CLIENT}"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(top.join(CLIENT), fs::Permissions::from_mode(0o755));
    }
    if let (Some(requested), Some(binary)) = (requested_architecture, architecture_for_asset(&url))
    {
        fs::write(
            top.join(GAME_BUILD_ARCHITECTURE),
            serde_json::to_vec(&InstalledGameArchitecture { requested, binary })
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    }
    // A native build on a game build of ours copies this folder's runtime and helpers, so it is
    // named by the archive they came from (`native_mods::version_for`): written before the
    // folder is in place, so an installed one never lacks it.
    fs::write(top.join(ARCHIVE_SHA256), sha256).map_err(|e| e.to_string())?;
    let target = version_dir(tag);
    // No build copies the folder while it is replaced.
    let replacing = version_lock(tag, true)?;
    let _ = fs::remove_dir_all(&target);
    fs::rename(&top, &target).map_err(|e| e.to_string())?;
    crate::run_leases::publish(&target).map_err(crate::native_mods::cache_error)?;
    fs::write(target.join(COMPLETE), "").map_err(|e| e.to_string())?;
    drop(replacing);
    drop(staging);
    reuse_prepared_for(tag);
    progress(1.0);
    Ok(())
}
