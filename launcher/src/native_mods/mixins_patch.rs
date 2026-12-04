//! The horizon-mixins tool for `[[native.mixin]]` builds (`horizon_platform::mod_package::mixins_tool`):
//! once per pin and patch the launcher downloads the prebuilt tool from its release, and where
//! that release has none for this computer it downloads the tool's source at the pin, applies the
//! carried patch only to the exact text it was written against, and builds it.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use horizon_platform::mod_package::mixins_tool::{self, PATCH, PATCH_NAME};
use sha2::{Digest, Sha256};

use super::{root, run, Step, MIXINS_REV};
use crate::i18n::{tr, trf};
use crate::rust_toolchain::{self, Toolchain};

const SUMS: &str = "SHA256SUMS";
/// The archive's largest plausible size, packed or unpacked: a corrupt or hostile one stops there.
const LIMIT: u64 = 512 << 20;
/// A checksum list holds a line per platform.
const SUMS_LIMIT: u64 = 1 << 20;
/// What an unpacking launcher's own folder inside the tool's folder starts with.
const STAGING: &str = ".prebuilt-";
/// Set by `native-build --mixins-from-source`: the prebuilt tool is not looked for.
pub(super) static FROM_SOURCE: AtomicBool = AtomicBool::new(false);

/// One file of the tool's release; `None` when the release has no such file.
type Get<'a> = &'a dyn Fn(&str) -> Result<Option<Box<dyn Read>>, String>;

/// The tool's executable inside its folder.
fn executable(dir: &Path) -> PathBuf {
    dir.join("bin")
        .join(format!("horizon-mixins{}", std::env::consts::EXE_SUFFIX))
}

/// Where a build of `provenance` keeps the patched tool under the native root `native`: an
/// official build's in the pin's own tool folder (`tools/<rev>/patched-<patch>`), so storage
/// cleanup counts it with the pin; a build of ours's in its catalog commit's folder, by shorter
/// names (`c/<generation>/t/<rev>-<patch>`).
fn tool_dir(provenance: &super::sdk_cache::Provenance, native: &Path) -> PathBuf {
    let patch = mixins_tool::patch_hash();
    match provenance.generation(native) {
        None => native
            .join("tools")
            .join(&MIXINS_REV[..12])
            .join(format!("patched-{}", &patch[..12])),
        Some(generation) => {
            generation
                .join("t")
                .join(format!("{}-{}", &MIXINS_REV[..8], &patch[..8]))
        }
    }
}

/// The patched tool at [`MIXINS_REV`], fetched once per pin and patch, for a build of
/// `provenance`: kept apart by it, and the prebuilt one the catalog pinned lists only for a game
/// build of ours (`super::sdk_cache::Provenance`).
pub(super) fn tool(
    rust: &Toolchain,
    provenance: &super::sdk_cache::Provenance,
    progress: &impl Fn(Step),
) -> Result<PathBuf, String> {
    let dir = tool_dir(provenance, &root());
    let target = rust.host.target;
    let bin = executable(&dir);
    if bin.is_file() {
        return Ok(bin);
    }
    progress(Step::Tool);
    let started = std::time::Instant::now();
    let seconds = || format!("{:.1}", started.elapsed().as_secs_f64());
    let release = format!(
        "{}/{}",
        horizon_addresses::MIXINS_TOOL_RELEASES,
        mixins_tool::release_tag()
    );
    let get = |name: &str| {
        let url = format!("{release}/{name}");
        let got = match provenance.catalog() {
            Some(catalog) => {
                listed_file(catalog, &url, name, &crate::backend::from_server, &|l| {
                    Ok(crate::mirror_catalog::read_located(l)?.map(|f| f.reader))
                })?
            }
            None => crate::backend::from_server(&url)?,
        };
        Ok(got.map(|body| body as Box<dyn Read>))
    };
    let from_source = FROM_SOURCE.load(Ordering::Relaxed);
    let get: Get = &get;
    let got = install(&dir, target, (!from_source).then_some(get), &|staging| {
        if !from_source {
            super::append_log(&trf(
                "horizon-mixins tool: no prebuilt for {target}; building from source (once per pin)",
                &[("target", target)],
            ))?;
        }
        build(rust, provenance, staging)
    })?;
    match got {
        Got::Cached => {}
        Got::Downloaded => super::append_log(&trf(
            "horizon-mixins tool: downloaded in {seconds} s (once per pin)",
            &[("seconds", &seconds())],
        ))?,
        Got::Built => super::append_log(&trf(
            "horizon-mixins tool: fetched and built in {seconds} s (once per pin)",
            &[("seconds", &seconds())],
        ))?,
    }
    Ok(bin)
}

/// The tool release's file `name` (at `url`) for a game build of ours pinned to `catalog` (R2):
/// only as the catalog lists it, from `server` or the mirror (`copy`, given where the catalog
/// keeps it), its bytes checked whichever gave them ([`crate::backend::get_checked`]). Ok(None)
/// where it lists none: no prebuilt tool, so it is built from its source.
fn listed_file(
    catalog: &crate::mirror_catalog::Loaded,
    url: &str,
    name: &str,
    server: crate::backend::Server,
    copy: &dyn Fn(&crate::mirror_catalog::Located) -> Result<Option<crate::backend::Body>, String>,
) -> Result<Option<crate::backend::Body>, String> {
    let Some(listed) = catalog.file(&mixins_tool::release_tag(), name) else {
        return Ok(None);
    };
    crate::backend::get_checked(url, &listed.sha256, listed.size, server, || copy(&listed))
}

/// How [`install`] left the tool in its folder.
#[derive(Debug, PartialEq)]
enum Got {
    /// Another launcher put it there while this one waited.
    Cached,
    Downloaded,
    Built,
}

/// Makes `dir` hold the tool, one launcher at a time: the lock beside it is held across processes
/// until the tool is in place, and a launcher that waited finds it there. The tool is made in its
/// own folder beside `dir` ([`staging`]) and renamed into place only once its executable is in it:
/// whatever cuts a launcher short, `dir` is a whole tool or none. With `release`, the prebuilt
/// tool is looked for first; `build` (into the folder it is given) runs only where there is none.
fn install(
    dir: &Path,
    target: &str,
    release: Option<Get>,
    build: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Got, String> {
    let beside = |suffix: &str| {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        dir.with_file_name(format!(".{name}{suffix}"))
    };
    let parent = dir.parent().unwrap_or(dir);
    fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let lock = fs::File::create(beside(".lock")).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    if executable(dir).is_file() {
        return Ok(Got::Cached);
    }
    // What a launcher cut short left: no other one is making the tool now.
    let staging = staging(dir);
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    let made = match release {
        Some(get) => prebuilt(&staging, target, get),
        None => Ok(false),
    }
    .and_then(|downloaded| match downloaded {
        true => Ok(Got::Downloaded),
        false => build(&staging).map(|()| Got::Built),
    })
    .and_then(|got| match executable(&staging).is_file() {
        true => Ok(got),
        false => Err(tr("The horizon-mixins tool build made no executable.").to_string()),
    })
    .and_then(|got| {
        // A folder there without the executable is never a whole tool.
        let _ = fs::remove_dir_all(dir);
        fs::rename(&staging, dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(got)
    });
    if made.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    made
}

/// Where [`install`] makes the tool for `dir`: a short folder beside it (`.<name>.s`), so the
/// tool's source build stays within Windows' path limit ([`build_target`]).
fn staging(dir: &Path) -> PathBuf {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    dir.with_file_name(format!(".{name}.s"))
}

/// The tool built from its pinned source with the carried patch, into `dir`, for a build of
/// `provenance`.
fn build(
    rust: &Toolchain,
    provenance: &super::sdk_cache::Provenance,
    dir: &Path,
) -> Result<(), String> {
    let partial = dir.join(".source");
    // Built only during a native build: a stop ends its source download too.
    let top = unpack_source(
        &format!("{}/{MIXINS_REV}", horizon_addresses::HORIZON_MIXINS_SOURCE),
        &partial,
        provenance,
        &super::check_cancelled,
    )?;
    mixins_tool::apply(&top, PATCH).map_err(|why| {
        format!("E_MIXINS_PATCH: {PATCH_NAME} does not apply to horizon-mixins {MIXINS_REV}: {why}")
    })?;
    let built = run(
        build_command(rust, &top, dir),
        "Building horizon-mixins",
        |_| {},
    );
    let _ = fs::remove_dir_all(&partial);
    let _ = fs::remove_dir_all(build_target(dir));
    built
}

/// The tool's source archive at `url`, unpacked into `partial`: from GitHub or the built-in table,
/// and from the signed mirror catalog's objects only for a game build of ours.
fn unpack_source(
    url: &str,
    partial: &Path,
    provenance: &super::sdk_cache::Provenance,
    stop: &dyn Fn() -> Result<(), String>,
) -> Result<PathBuf, String> {
    super::unpack_archive_as(url, partial, 256 << 20, &super::read_by(provenance), stop)
}

/// The cargo command that installs the tool from its source at `top` into `dir`, compiling in
/// [`build_target`].
fn build_command(rust: &Toolchain, top: &Path, dir: &Path) -> std::process::Command {
    let mut cmd = rust.command(&rust.cargo());
    rust_toolchain::low_priority(&mut cmd);
    rust.configure_cargo(&mut cmd);
    cmd.args(["install", "--locked", "--path"])
        .arg(top.join("crates/horizon-mixins-cli"))
        .arg("--root")
        .arg(dir)
        .arg("--target-dir")
        .arg(build_target(dir));
    cmd
}

/// Where the tool in `dir` is compiled: a short folder beside it. Under the unpacked source
/// (`.source/horizon-mixins-<rev>/target`) the build scripts' paths pass the 260 characters
/// Windows allows a program it starts, whatever its long-path setting, in a data folder of
/// ordinary length.
fn build_target(dir: &Path) -> PathBuf {
    dir.join(".t")
}

/// Puts the release's prebuilt tool for `target` in `dir/bin`, under [`install`]'s lock.
/// `Ok(false)` only when the release, or its archive for this target, does not exist: the caller
/// builds from source. A download that fails, an archive the release's `SHA256SUMS` does not list
/// or does not match, one built from another source, patch or target, and one without the
/// executable are errors, never a source build.
fn prebuilt(dir: &Path, target: &str, get: Get) -> Result<bool, String> {
    let name = mixins_tool::archive(target);
    let download = |why: String| {
        trf(
            "The horizon-mixins tool couldn't be downloaded ({why}). Try again.",
            &[("why", &why)],
        )
    };
    let invalid = |why: &str| {
        trf(
            "The horizon-mixins tool {name} can't be used: {why}. Its release is invalid; report it on the game.",
            &[("name", &name), ("why", why)],
        )
    };
    let Some(sums) = get(SUMS).map_err(download)? else {
        return Ok(false);
    };
    let Some(body) = get(&name).map_err(download)? else {
        return Ok(false);
    };
    let mut listing = String::new();
    sums.take(SUMS_LIMIT + 1)
        .read_to_string(&mut listing)
        .map_err(|e| download(e.to_string()))?;
    if listing.len() as u64 > SUMS_LIMIT {
        return Err(invalid(tr("its checksum list is too large")));
    }
    let Some(expected) = super::prebuilt::expected_sum(&listing, &name) else {
        return Err(invalid(tr("its release lists no checksum for it")));
    };
    let mut bytes = Vec::new();
    body.take(LIMIT)
        .read_to_end(&mut bytes)
        .map_err(|e| download(e.to_string()))?;
    if format!("{:x}", Sha256::digest(&bytes)) != expected {
        return Err(trf(
            "The horizon-mixins tool {name} doesn't match its release's checksum. Try again.",
            &[("name", &name)],
        ));
    }
    // This launcher's own folder, removed however this returns.
    let staging = tempfile::Builder::new()
        .prefix(STAGING)
        .tempdir_in(dir)
        .map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(&bytes[..]).take(LIMIT));
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.header().entry_type();
        if kind.is_file() || kind.is_dir() {
            entry.unpack_in(staging.path()).map_err(|e| {
                trf(
                    "Could not unpack the horizon-mixins tool: {why}",
                    &[("why", &e.to_string())],
                )
            })?;
        }
    }
    let identity =
        fs::read_to_string(staging.path().join(mixins_tool::IDENTITY)).unwrap_or_default();
    if !identity.starts_with(&mixins_tool::identity(target)) {
        return Err(invalid(tr(
            "it was not built from the source, patch and target this launcher pins",
        )));
    }
    if !executable(staging.path()).is_file() {
        return Err(invalid(tr("it holds no executable")));
    }
    // Under the lock, with no executable in it: what an interrupted source build left, never
    // another launcher's tool.
    let bin = dir.join("bin");
    let _ = fs::remove_dir_all(&bin);
    fs::rename(staging.path().join("bin"), &bin).map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// R2: for a game build of ours the prebuilt tool's files are read only as the pinned catalog
    /// lists them: one it doesn't list is none (the tool is built from its source) and is never
    /// asked for; other bytes than listed are refused whoever serves them.
    #[test]
    fn a_catalog_build_reads_the_prebuilt_tool_only_as_listed() {
        use crate::mirror_catalog::{Catalog, File, Loaded, Release};
        let sums = b"sums".to_vec();
        let catalog = Catalog {
            seq: 1,
            issued_at: "2026-12-04T00:00:00Z".into(),
            bases: Vec::new(),
            releases: vec![Release {
                tag: mixins_tool::release_tag(),
                build: None,
                files: vec![File {
                    name: SUMS.into(),
                    path: "objects/x".into(),
                    size: sums.len() as u64,
                    sha256: horizon_release_sign::sha256_hex(&sums),
                }],
            }],
            objects: Vec::new(),
        };
        let loaded = Loaded::taken(catalog, "https://m.test", "1".repeat(64));
        let asked = &AtomicUsize::new(0);
        let serving = |bytes: &'static [u8]| {
            move |_: &str| {
                asked.fetch_add(1, Ordering::SeqCst);
                Ok(Some(Box::new(bytes) as crate::backend::Body))
            }
        };
        let no_copy = |_: &crate::mirror_catalog::Located| Ok(None);
        let read = |name: &str, server: crate::backend::Server| {
            let url = format!("https://x.test/{name}");
            listed_file(&loaded, &url, name, server, &no_copy).map(|body| {
                body.map(|mut body| {
                    let mut got = Vec::new();
                    body.read_to_end(&mut got).unwrap();
                    got
                })
            })
        };
        assert_eq!(read(SUMS, &serving(b"sums")), Ok(Some(sums)));
        assert!(read(SUMS, &serving(b"smus")).is_err());
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        let archive = mixins_tool::archive(TARGET);
        assert_eq!(read(&archive, &serving(b"tool")), Ok(None));
        assert_eq!(
            asked.load(Ordering::SeqCst),
            2,
            "an unlisted file is never asked for"
        );
    }

    const TARGET: &str = "x86_64-unknown-linux-gnu";

    /// A release archive holding `identity` and, with `tool`, the executable.
    fn archive(identity: &str, tool: bool) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let exe = format!("bin/horizon-mixins{}", std::env::consts::EXE_SUFFIX);
        let name = if tool { exe.as_str() } else { "bin/README" };
        for (path, text) in [(name, "the tool"), (mixins_tool::IDENTITY, identity)] {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, path, text.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn good() -> Vec<u8> {
        archive(&mixins_tool::identity(TARGET), true)
    }

    fn sums(archive: &[u8]) -> String {
        format!(
            "{:x}  {}\n",
            Sha256::digest(archive),
            mixins_tool::archive(TARGET)
        )
    }

    /// A release with these two files; `None` is a 404.
    fn release(
        sums: Option<String>,
        archive: Option<Vec<u8>>,
    ) -> impl Fn(&str) -> Result<Option<Box<dyn Read>>, String> {
        move |name| {
            let file = if name == SUMS {
                sums.clone().map(String::into_bytes)
            } else {
                assert_eq!(name, mixins_tool::archive(TARGET));
                archive.clone()
            };
            Ok(file.map(|bytes| Box::new(std::io::Cursor::new(bytes)) as Box<dyn Read>))
        }
    }

    /// No staging folder outlives a call, whatever it returned.
    fn left(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_prebuilt_tool_is_checked_then_put_in_place() {
        let dir = tempfile::tempdir().unwrap();
        // The compiler's line after the checked ones is information only.
        let packed = archive(
            &format!("{}rustc = any\n", mixins_tool::identity(TARGET)),
            true,
        );
        let get = release(Some(sums(&packed)), Some(packed));
        assert_eq!(prebuilt(dir.path(), TARGET, &get), Ok(true));
        assert_eq!(
            fs::read_to_string(executable(dir.path())).unwrap(),
            "the tool"
        );
        assert_eq!(left(dir.path()), ["bin"]);
    }

    /// An official build's tool source never comes from the signed mirror catalog's objects: with
    /// a catalog committed but unreadable, its origin's 404 is the answer, while a build of ours
    /// refuses on the catalog.
    #[test]
    fn an_official_builds_tool_source_never_reads_the_catalog() {
        use super::super::sdk_cache::Provenance;
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/source.tar.gz", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        // A catalog listing the archive, whose copy no base serves.
        let listing = Provenance::ours_listing(&url);
        let folder = tempfile::tempdir().unwrap();
        let partial = folder.path().join(".source");
        let go = || Ok(());
        let official = unpack_source(&url, &partial, &Provenance::Official, &go);
        let ours = unpack_source(&url, &partial, &listing, &go);
        assert_eq!(official.unwrap_err(), format!("{url} answered 404"));
        assert!(ours.unwrap_err().contains("/objects/"));
        assert!(!partial.exists());
    }

    #[test]
    fn only_a_missing_release_or_archive_means_a_source_build() {
        let dir = tempfile::tempdir().unwrap();
        let packed = good();
        for get in [release(None, None), release(Some(sums(&packed)), None)] {
            assert_eq!(prebuilt(dir.path(), TARGET, &get), Ok(false));
        }
        assert!(left(dir.path()).is_empty());
    }

    #[test]
    fn an_archive_its_release_lists_no_checksum_for_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let packed = good();
        let other = sums(&packed).replace(TARGET, "aarch64-apple-darwin");
        let why = prebuilt(dir.path(), TARGET, &release(Some(other), Some(packed))).unwrap_err();
        assert!(why.contains("lists no checksum for it"), "{why}");
        let long = "0".repeat(SUMS_LIMIT as usize + 1);
        let why = prebuilt(dir.path(), TARGET, &release(Some(long), Some(good()))).unwrap_err();
        assert!(why.contains("checksum list is too large"), "{why}");
        assert!(left(dir.path()).is_empty());
    }

    #[test]
    fn a_failed_download_is_an_error_and_never_a_source_build() {
        let dir = tempfile::tempdir().unwrap();
        let why = prebuilt(dir.path(), TARGET, &|_| Err("connection reset".into())).unwrap_err();
        assert!(
            why.contains("connection reset") && why.contains("Try again"),
            "{why}"
        );
    }

    #[test]
    fn an_archive_that_is_not_the_releases_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let get = release(Some(sums(b"another archive")), Some(good()));
        let why = prebuilt(dir.path(), TARGET, &get).unwrap_err();
        assert!(
            why.contains("doesn't match its release's checksum"),
            "{why}"
        );
        assert!(left(dir.path()).is_empty());
    }

    #[test]
    fn a_tool_built_from_another_pin_or_target_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for identity in [
            mixins_tool::identity("aarch64-apple-darwin"),
            mixins_tool::identity(TARGET).replace(MIXINS_REV, &"0".repeat(40)),
            String::new(),
        ] {
            let packed = archive(&identity, true);
            let get = release(Some(sums(&packed)), Some(packed));
            let why = prebuilt(dir.path(), TARGET, &get).unwrap_err();
            assert!(
                why.contains("was not built from the source, patch and target"),
                "{why}"
            );
            assert!(left(dir.path()).is_empty());
        }
    }

    #[test]
    fn an_archive_without_the_executable_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let packed = archive(&mixins_tool::identity(TARGET), false);
        let get = release(Some(sums(&packed)), Some(packed));
        let why = prebuilt(dir.path(), TARGET, &get).unwrap_err();
        assert!(why.contains("it holds no executable"), "{why}");
        assert!(left(dir.path()).is_empty());
    }

    /// Two launchers at once: one downloads, the other waits for the lock and finds the tool.
    /// Two threads of one process on this OS: it does not prove the lock between processes, or
    /// on Windows.
    #[test]
    fn two_installers_download_once_and_both_find_the_tool() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("tool");
        let packed = good();
        let listing = sums(&packed);
        let downloads = AtomicUsize::new(0);
        let get = |name: &str| {
            if name != SUMS {
                downloads.fetch_add(1, Ordering::SeqCst);
                // Long enough for the other installer to reach the lock.
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            release(Some(listing.clone()), Some(packed.clone()))(name)
        };
        let never = |_: &Path| -> Result<(), String> { panic!("a prebuilt exists") };
        let start = std::sync::Barrier::new(2);
        // A killed launcher's leftover goes with the first installer.
        fs::create_dir_all(staging(&tool).join(".prebuilt-left/bin")).unwrap();
        let got = std::thread::scope(|scope| {
            let run = || {
                start.wait();
                install(&tool, TARGET, Some(&get), &never).unwrap()
            };
            let first = scope.spawn(run);
            let second = scope.spawn(run);
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert!(
            got == [Got::Downloaded, Got::Cached] || got == [Got::Cached, Got::Downloaded],
            "{got:?}"
        );
        assert_eq!(downloads.load(Ordering::SeqCst), 1);
        assert_eq!(fs::read_to_string(executable(&tool)).unwrap(), "the tool");
        assert_eq!(left(&tool), ["bin"]);
        assert_eq!(left(dir.path()), [".tool.lock", "tool"]);
    }

    #[test]
    fn without_a_release_the_tool_is_built() {
        let dir = tempfile::tempdir().unwrap();
        let built = AtomicUsize::new(0);
        let build = |staging: &Path| {
            built.fetch_add(1, Ordering::SeqCst);
            fs::create_dir_all(staging.join("bin")).unwrap();
            fs::write(executable(staging), "built").unwrap();
            Ok(())
        };
        let none = release(None, None);
        let tool = dir.path().join("tool");
        assert_eq!(install(&tool, TARGET, Some(&none), &build), Ok(Got::Built));
        // `--mixins-from-source`: no release is asked.
        let tool = dir.path().join("other");
        assert_eq!(install(&tool, TARGET, None, &build), Ok(Got::Built));
        assert_eq!(built.load(Ordering::SeqCst), 2);
    }

    /// A tool make cut short (the launcher killed, or the build failing after it wrote the
    /// executable) leaves no tool in place: the next install makes it again, whole. Each catalog
    /// commit makes its own.
    #[test]
    fn an_install_cut_short_leaves_no_tool() {
        let native = tempfile::tempdir().unwrap();
        let ours = super::super::sdk_cache::Provenance::ours_committed(&"a".repeat(64));
        let dir = tool_dir(&ours, native.path());
        let built = AtomicUsize::new(0);
        let make = |cut: bool, staging: &Path| {
            let n = built.fetch_add(1, Ordering::SeqCst) + 1;
            let bin = executable(staging);
            fs::create_dir_all(bin.parent().unwrap()).unwrap();
            fs::write(&bin, n.to_string()).unwrap();
            match cut {
                true => Err("cut short".to_owned()),
                false => Ok(()),
            }
        };
        let (cut, whole) = (|s: &Path| make(true, s), |s: &Path| make(false, s));
        // Killed mid-make: a staging folder with the executable in it, nothing in place.
        fs::create_dir_all(staging(&dir).join("bin")).unwrap();
        fs::write(executable(&staging(&dir)), "partial").unwrap();
        assert!(install(&dir, TARGET, None, &cut).is_err());
        assert!(!executable(&dir).exists());
        assert!(!staging(&dir).exists());
        assert_eq!(install(&dir, TARGET, None, &whole), Ok(Got::Built));
        assert_eq!(install(&dir, TARGET, None, &whole), Ok(Got::Cached));
        assert_eq!(fs::read_to_string(executable(&dir)).unwrap(), "2");
        // No executable made: an error, nothing in place.
        let other = tool_dir(
            &super::super::sdk_cache::Provenance::Official,
            native.path(),
        );
        let nothing = |_: &Path| Ok(());
        assert!(install(&other, TARGET, None, &nothing).is_err());
        assert!(!other.exists());
        let later = super::super::sdk_cache::Provenance::ours_committed(&"b".repeat(64));
        assert_ne!(tool_dir(&later, native.path()), dir);
    }

    /// Windows starts no program whose path passes 260 characters. Building the tool from source
    /// runs build scripts from its target folder (the deepest the Windows e2e met:
    /// `winapi-x86_64-pc-windows-gnu`'s). For a build of ours, made in its staging folder in its
    /// catalog commit's folder, in the default data folder of a 20-character user name, they stay
    /// under it.
    #[test]
    fn the_tool_build_starts_its_build_scripts_within_windows_path_limit() {
        let data = format!(
            r"C:\Users\{}\AppData\Roaming\horizon-launcher",
            "u".repeat(20)
        );
        let ours = super::super::sdk_cache::Provenance::ours_committed(&"f".repeat(64));
        let dir = staging(&tool_dir(&ours, &PathBuf::from(&data).join("native")));
        // The build compiles there, whatever folder it unpacked the source to.
        let rust = Toolchain {
            dir: PathBuf::from("toolchain"),
            host: &rust_toolchain::hosts()[0],
        };
        let source = dir
            .join(".source")
            .join(format!("horizon-mixins-{MIXINS_REV}"));
        let cmd = build_command(&rust, &source, &dir);
        let args: Vec<_> = cmd.get_args().collect();
        let at = args
            .iter()
            .position(|a| *a == "--target-dir")
            .expect("--target-dir");
        let target = PathBuf::from(args[at + 1]);
        assert_eq!(target, build_target(&dir));
        let script = target
            .join("release")
            .join("build")
            .join("winapi-x86_64-pc-windows-gnu-1170c197758c2307")
            .join("build-script-build.exe");
        let length = script.as_os_str().len();
        assert!(length < 260, "{length}: {}", script.display());
        // The budget: a build of ours's folders (the tool, its staging, the source tree, the SDK)
        // are never longer than an official build's, so a home where official builds fit fits
        // them too.
        let native = PathBuf::from(data).join("native");
        let official = super::super::sdk_cache::Provenance::Official;
        let commit = "0".repeat(40);
        let pairs = |p: &super::super::sdk_cache::Provenance| {
            [
                tool_dir(p, &native),
                staging(&tool_dir(p, &native)),
                super::super::source_dir(p, &native, &commit),
                super::super::sdk_cache::sdk_dir(p, &native, &commit),
            ]
        };
        for (ours, official) in pairs(&ours).iter().zip(pairs(&official)) {
            let (a, b) = (ours.as_os_str().len(), official.as_os_str().len());
            assert!(
                a <= b,
                "{} ({a}) > {} ({b})",
                ours.display(),
                official.display()
            );
        }
    }
}
