//! Project icons and gallery images, fetched at run time from the sources' image servers and
//! kept on disk: nothing of a project's art is in the launcher. A URL is fetched only over HTTPS
//! from Modrinth's or CurseForge's CDN, at most [`MAX_DOWNLOAD`] bytes, decoded (PNG, JPEG, WebP,
//! GIF), scaled down and stored as a PNG the UI draws; the cache is kept under [`MAX_CACHE`] by
//! dropping the oldest files. After [`FRESH`] an image is asked for again with its server's
//! validators (`If-None-Match`, `If-Modified-Since`): unchanged, it costs one small answer.
use crate::mirror_catalog::Binding;
use sha1::{Digest, Sha1};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The registry's own hosts, whose icons a signed mirror catalog may serve ([`path_by`]).
const REGISTRY: [&str; 2] = [
    "https://horizon-rust.github.io/horizon-mods/",
    "https://ludovic111.github.io/horizon-mods/",
];

/// The catalog an image of `url` may come from: asked (by `ask`) only for the registry's icons.
fn catalog_for(url: &str, ask: impl FnOnce() -> Binding) -> Binding {
    match REGISTRY.iter().any(|host| url.starts_with(host)) {
        true => ask(),
        false => Binding::Unbound,
    }
}

/// Hosts images may come from.
const HOSTS: [&str; 7] = [
    "https://cdn.modrinth.com/",
    // Fabric's and Forge's own icons, for instances that play them (no published logo licence:
    // drawn from their sites, never shipped).
    "https://raw.githubusercontent.com/FabricMC/fabric-loader/",
    "https://files.minecraftforge.net/static/images/",
    "https://media.forgecdn.net/",
    "https://edge.forgecdn.net/",
    // Horizon's registry's icons (its GitHub Pages), and the mirror kept at the address it had
    // before the repositories moved to the horizon-rust organization.
    "https://horizon-rust.github.io/horizon-mods/",
    "https://ludovic111.github.io/horizon-mods/",
];
/// The most an image may weigh before decoding.
pub const MAX_DOWNLOAD: u64 = 8 << 20;
/// The most the cache keeps on disk.
pub const MAX_CACHE: u64 = 128 << 20;
/// Pixels: an icon's side, a gallery image's longest side.
pub const ICON: u32 = 128;
pub const GALLERY: u32 = 960;
/// A list row's icon: 40 points, drawn at twice that on a Retina screen.
pub const ROW: u32 = 80;
/// How long a cached image is used without asking its server whether it changed.
pub const FRESH: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

fn dir(home: &Path) -> PathBuf {
    home.join("mod-browser/images")
}

/// Why `url` is never fetched.
pub fn refuse(url: &str) -> Option<&'static str> {
    if !HOSTS.iter().any(|h| url.starts_with(h)) {
        return Some("not on Modrinth's or CurseForge's image servers over HTTPS");
    }
    if url.len() > 2048 || url.contains(char::is_whitespace) {
        return Some("not a plain URL");
    }
    None
}

/// Where the image of `url` scaled to `size` is kept, by the catalog in use already held (never
/// asking the network): [`path_by`].
pub fn path(home: &Path, url: &str, size: u32) -> PathBuf {
    let catalog = catalog_for(url, crate::mirror_catalog::held);
    path_by(home, url, size, &catalog)
}

/// Where the image of `url` scaled to `size` is kept while `catalog` is in use: the copy of an
/// address it lists (the registry's icons while GitHub hides them) in that catalog commit's own
/// folder (`catalog/<generation>/`), which a later commit never reads, so an icon it withdrew or
/// replaced is never shown again; any other in the cache itself.
fn path_by(home: &Path, url: &str, size: u32, catalog: &Binding) -> PathBuf {
    let hash: String = Sha1::digest(url.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("{hash}-{size}.png");
    match generation_by(url, catalog) {
        Some(generation) => dir(home).join(CATALOG).join(generation).join(name),
        None => dir(home).join(name),
    }
}

/// The catalog commit whose folder keeps the image of `url` while `catalog` is in use
/// ([`path_by`]): its generation when it lists `url`; None for the cache itself.
fn generation_by(url: &str, catalog: &Binding) -> Option<String> {
    match catalog {
        Binding::Bound(catalog) if catalog.object(url).is_some() => {
            Some(crate::mirror_catalog::generation_name(&catalog.digest))
        }
        _ => None,
    }
}

/// [`generation_by`] by the catalog in use already held (never asking the network): what the UI
/// keys the image of `url` by, so one a later catalog commit withdrew or replaced is asked for
/// again, never shown from what an earlier one gave.
pub fn generation(url: &str) -> Option<String> {
    generation_by(url, &catalog_for(url, crate::mirror_catalog::held))
}

/// The catalog in use already held, read once for the keys of many images ([`generation_in`]).
#[derive(Clone)]
pub struct Held(Binding);

/// [`Held`] now.
pub fn held() -> Held {
    Held(crate::mirror_catalog::held())
}

/// [`generation`] by the catalog `held`.
pub fn generation_in(url: &str, held: &Held) -> Option<String> {
    generation_by(url, &catalog_for(url, || held.0.clone()))
}

/// The folder of each catalog commit's copies ([`path_by`]).
const CATALOG: &str = "catalog";

/// The image if it is cached already.
pub fn cached(home: &Path, url: &str, size: u32) -> Option<PathBuf> {
    let p = path(home, url, size);
    p.is_file().then_some(p)
}

/// Whether the cached image of `url` is older than [`FRESH`]: [`fetch`] asks its server again.
pub fn stale(home: &Path, url: &str, size: u32) -> bool {
    fs::metadata(path(home, url, size))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > FRESH)
}

/// The server's validators of a cached image (its `ETag`, then its `Last-Modified`), beside it.
fn validators(image: &Path) -> PathBuf {
    image.with_extension("tag")
}

/// The image of `url`, no larger than `size` pixels a side: the cached one while fresh, else
/// fetched (with the cached one's validators: an unchanged one is kept), decoded, scaled and
/// stored.
pub fn fetch(home: &Path, url: &str, size: u32) -> Result<PathBuf, String> {
    // One catalog commit for the whole fetch: where it is kept and what serves it.
    let catalog = catalog_for(url, crate::mirror_catalog::binding);
    fetch_by(home, url, size, &catalog)
}

/// [`fetch`] for the UI, which asked for the image of `url` while the catalog commit keeping it
/// was `generation` ([`generation`]): nothing is fetched or stored once the catalog in use keeps
/// it for another, and the UI asks again by the newer one.
pub fn fetch_for(
    home: &Path,
    url: &str,
    size: u32,
    generation: Option<&str>,
) -> Result<PathBuf, String> {
    let catalog = catalog_for(url, crate::mirror_catalog::binding);
    if generation_by(url, &catalog).as_deref() != generation {
        return Err(format!(
            "{url}: Horizon's mirror catalog changed since it was asked for"
        ));
    }
    fetch_by(home, url, size, &catalog)
}

/// [`fetch`] with the catalog in use given.
fn fetch_by(home: &Path, url: &str, size: u32, catalog: &Binding) -> Result<PathBuf, String> {
    let target = path_by(home, url, size, catalog);
    let cached = target.is_file();
    if cached && !stale(home, url, size) {
        return Ok(target);
    }
    if let Some(why) = refuse(url) {
        return Err(format!("{url}: {why}"));
    }
    let mut request = super::download::agent(url).get(url);
    if cached {
        let tags = fs::read_to_string(validators(&target)).unwrap_or_default();
        let mut tags = tags.lines();
        if let Some(etag) = tags.next().filter(|t| !t.is_empty()) {
            request = request.set("If-None-Match", etag);
        }
        if let Some(modified) = tags.next().filter(|t| !t.is_empty()) {
            request = request.set("If-Modified-Since", modified);
        }
    }
    let response = match request.call() {
        Err(ureq::Error::Status(404, response)) => {
            let copy = crate::release_mirror::frozen_copy_by(
                crate::mirror_catalog::object_copy_by(catalog, url),
                url,
                crate::release_mirror::frozen_copy_built_in,
            );
            match copy? {
                Some(bytes) => return store_at(home, &target, url, size, &bytes),
                None => Err(ureq::Error::Status(404, response)),
            }
        }
        other => other,
    }
    .map_err(|e| format!("{url}: {e}"))?;
    if cached && response.status() == 304 {
        // Unchanged: fresh for another while.
        let _ = fs::File::options()
            .write(true)
            .open(&target)
            .and_then(|f| f.set_modified(std::time::SystemTime::now()));
        return Ok(target);
    }
    let tags = format!(
        "{}\n{}\n",
        response.header("ETag").unwrap_or_default(),
        response.header("Last-Modified").unwrap_or_default()
    );
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_DOWNLOAD + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{url}: {e}"))?;
    if bytes.len() as u64 > MAX_DOWNLOAD {
        return Err(format!("{url}: larger than {} MB", MAX_DOWNLOAD >> 20));
    }
    let stored = store_at(home, &target, url, size, &bytes)?;
    let _ = fs::write(validators(&stored), tags);
    Ok(stored)
}

/// Decodes `bytes`, scales them to fit `size` and writes the PNG.
pub fn store(home: &Path, url: &str, size: u32, bytes: &[u8]) -> Result<PathBuf, String> {
    store_at(home, &path(home, url, size), url, size, bytes)
}

/// [`store`] at `target` ([`path_by`]). A catalog commit's copy goes in its folder only while that
/// commit is the one committed, and the other commits' folders then go: what they served is
/// withdrawn or replaced. A store that comes late for an earlier commit writes nothing and removes
/// nothing, so it never undoes the newer one's.
fn store_at(
    home: &Path,
    target: &Path,
    url: &str,
    size: u32,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    let folder = target.parent().unwrap_or(home);
    let catalogs = dir(home).join(CATALOG);
    let of_commit = folder.parent() == Some(catalogs.as_path());
    if of_commit
        && crate::mirror_catalog::committed_generation().as_deref()
            != folder.file_name().and_then(|n| n.to_str())
    {
        return Err(format!(
            "{url}: Horizon's mirror catalog changed since it was fetched"
        ));
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|e| format!("{url}: {e}"))?;
    let scaled = if decoded.width() > size || decoded.height() > size {
        decoded.resize(size, size, image::imageops::FilterType::Triangle)
    } else {
        decoded
    };
    fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let part = target.with_extension("part");
    scaled
        .save_with_format(&part, image::ImageFormat::Png)
        .map_err(|e| format!("{}: {e}", part.display()))?;
    fs::rename(&part, target).map_err(|e| format!("{}: {e}", target.display()))?;
    if of_commit {
        drop_other_commits(&catalogs, folder);
    }
    prune(folder, MAX_CACHE);
    Ok(target.to_owned())
}

/// Removes every catalog commit's folder in `catalogs` but `folder`, only while `folder` is the
/// commit committed now, asked again here: one committed while an image was decoded keeps its
/// folder, and the store that came late removes nothing. Under the lock commits take, so none
/// lands between that question and the removal (nothing is pruned when the lock can't be had).
fn drop_other_commits(catalogs: &Path, folder: &Path) {
    let Ok(_commits) = crate::mirror_catalog::publication() else {
        return;
    };
    let committed = crate::mirror_catalog::committed_generation();
    if committed.as_deref() != folder.file_name().and_then(|n| n.to_str()) {
        return;
    }
    #[cfg(test)]
    BEFORE_REMOVAL.with(|hook| hook.borrow().as_ref().map(|hook| hook()));
    for other in fs::read_dir(catalogs).into_iter().flatten().flatten() {
        if other.path() != folder {
            let _ = fs::remove_dir_all(other.path());
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Run by [`drop_other_commits`] on its thread once it read the commit committed now, before it
    /// removes anything.
    static BEFORE_REMOVAL: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Drops the oldest files until the folder holds at most `max` bytes.
fn prune(folder: &Path, max: u64) {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, len, path) in files {
        if total <= max {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

/// The most a jar's icon may weigh: a mod's own logo, never a texture atlas.
const MAX_JAR_ICON: u64 = 2 << 20;

/// The icon a mod's jar names for itself: Fabric's `fabric.mod.json` and Quilt's `quilt.mod.json`
/// (`"icon"`: a path, or paths by size, the largest taken), Forge's and NeoForge's `mods.toml`
/// (`logoFile`). The path inside the jar.
pub fn jar_icon_name(
    fabric: Option<&str>,
    quilt: Option<&str>,
    toml: Option<&str>,
) -> Option<String> {
    let pick = |icon: &serde_json::Value| -> Option<String> {
        match icon {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Object(sizes) => sizes
                .iter()
                .filter_map(|(size, path)| Some((size.parse::<u32>().ok()?, path.as_str()?)))
                .max_by_key(|(size, _)| *size)
                .map(|(_, path)| path.to_owned()),
            _ => None,
        }
    };
    let json =
        |text: Option<&str>| -> Option<serde_json::Value> { serde_json::from_str(text?).ok() };
    let named = json(fabric)
        .and_then(|v| pick(&v["icon"]))
        .or_else(|| json(quilt).and_then(|v| pick(&v["quilt_loader"]["metadata"]["icon"])))
        .or_else(|| {
            toml?.lines().find_map(|line| {
                let value = line
                    .trim()
                    .strip_prefix("logoFile")?
                    .trim()
                    .strip_prefix('=')?;
                Some(toml_line_value(value).to_owned())
            })
        })?;
    let named = named.trim_start_matches('/').to_owned();
    (!named.is_empty() && !named.contains("..")).then_some(named)
}

/// A TOML value on one line, as text: a quoted string up to its closing quote, or a bare value up
/// to a `#`, which starts a comment outside a string (`logoFile="logo.png" #optional`).
fn toml_line_value(value: &str) -> &str {
    let value = value.trim();
    match value.chars().next() {
        Some(quote @ ('"' | '\'')) => value[1..].split(quote).next().unwrap_or_default(),
        _ => value.split('#').next().unwrap_or_default().trim(),
    }
}

/// A mod jar's own icon, scaled to fit `side` pixels, as PNG bytes: read from the jar, never
/// fetched. None when the jar names none or it isn't an image.
pub fn jar_icon(jar: &Path, side: u32) -> Option<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(fs::File::open(jar).ok()?).ok()?;
    let mut read = |name: &str, max: u64| -> Option<Vec<u8>> {
        let file = zip.by_name(name).ok()?;
        let mut bytes = Vec::new();
        file.take(max + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= max).then_some(bytes)
    };
    let text = |b: Option<Vec<u8>>| b.and_then(|b| String::from_utf8(b).ok());
    let fabric = text(read("fabric.mod.json", 1 << 20));
    let quilt = text(read("quilt.mod.json", 1 << 20));
    let toml = text(read("META-INF/neoforge.mods.toml", 1 << 20))
        .or_else(|| text(read("META-INF/mods.toml", 1 << 20)));
    let name = jar_icon_name(fabric.as_deref(), quilt.as_deref(), toml.as_deref())?;
    fit_png(read(&name, MAX_JAR_ICON)?, side, 4096, 64 << 20)
}

/// `bytes` decoded (at most `max_side` pixels a side and `max_alloc` bytes), scaled down to fit
/// `side` pixels, as PNG bytes. None when they aren't an image within those limits.
pub fn fit_png(bytes: Vec<u8>, side: u32, max_side: u32, max_alloc: u64) -> Option<Vec<u8>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let scaled = if decoded.width() > side || decoded.height() > side {
        decoded.resize(side, side, image::imageops::FilterType::Triangle)
    } else {
        decoded
    };
    let mut png = Vec::new();
    scaled
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jar_names_its_icon() {
        let fabric = r#"{"id": "lumen", "icon": "assets/lumen/icon.png"}"#;
        assert_eq!(
            jar_icon_name(Some(fabric), None, None).as_deref(),
            Some("assets/lumen/icon.png")
        );
        let sizes = r#"{"icon": {"16": "small.png", "128": "big.png", "64": "mid.png"}}"#;
        assert_eq!(
            jar_icon_name(Some(sizes), None, None).as_deref(),
            Some("big.png")
        );
        let quilt = r#"{"quilt_loader": {"metadata": {"icon": "/q.png"}}}"#;
        assert_eq!(
            jar_icon_name(None, Some(quilt), None).as_deref(),
            Some("q.png")
        );
        let toml = "modLoader=\"javafml\"\n[[mods]]\nmodId=\"x\"\nlogoFile = \"logo.png\"\n";
        assert_eq!(
            jar_icon_name(None, None, Some(toml)).as_deref(),
            Some("logo.png")
        );
        assert_eq!(
            jar_icon_name(Some(r#"{"icon": "../x.png"}"#), None, None),
            None
        );
        assert_eq!(jar_icon_name(Some("{}"), None, None), None);
    }

    /// TOML starts a comment at `#` outside a string, and mods ship
    /// `logoFile="logo.png" #optional`: the icon is `logo.png`.
    #[test]
    fn a_comment_after_the_logo_file_is_not_part_of_its_name() {
        for line in [
            "logoFile=\"logo.png\" #optional",
            "logoFile = 'logo.png' # the mod's logo",
            "logoFile=\"logo.png\"#optional",
            "logoFile = logo.png # not quoted",
        ] {
            let toml = format!("modLoader=\"javafml\"\n[[mods]]\nmodId=\"x\"\n{line}\n");
            assert_eq!(
                jar_icon_name(None, None, Some(&toml)).as_deref(),
                Some("logo.png"),
                "{line}"
            );
        }
    }

    #[test]
    fn a_jar_icon_is_scaled_to_the_row() {
        let dir = std::env::temp_dir().join(format!("jar-icon-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("lumen.jar");
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(256, 256, image::Rgba([200, 80, 40, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("fabric.mod.json", options).unwrap();
        std::io::Write::write_all(&mut zip, br#"{"icon": "icon.png"}"#).unwrap();
        zip.start_file("icon.png", options).unwrap();
        std::io::Write::write_all(&mut zip, &png).unwrap();
        zip.finish().unwrap();
        let icon = jar_icon(&jar, ROW).expect("the jar's icon");
        let decoded = image::load_from_memory(&icon).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (ROW, ROW));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_image_goes_stale_after_a_while() {
        let home = std::env::temp_dir().join(format!("stale-{}", std::process::id()));
        let url = "https://cdn.modrinth.com/data/x/icon.png";
        let img = path(&home, url, ROW);
        fs::create_dir_all(img.parent().unwrap()).unwrap();
        fs::write(&img, b"png").unwrap();
        assert!(!stale(&home, url, ROW));
        let old = std::time::SystemTime::now() - FRESH - std::time::Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&img)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(stale(&home, url, ROW));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn only_the_sources_image_servers() {
        assert!(refuse("https://cdn.modrinth.com/data/AANobbMI/icon.png").is_none());
        assert!(refuse("https://media.forgecdn.net/avatars/1/2.png").is_none());
        assert!(refuse("http://cdn.modrinth.com/data/x/icon.png").is_some());
        assert!(refuse("https://cdn.modrinth.com.evil.example/x.png").is_some());
        assert!(refuse("https://example.com/x.png").is_some());
    }

    /// A registry icon a catalog commit served is kept for that commit alone: one that withdraws it
    /// (or lists another copy) never shows the kept one again, and the earlier commit's copies go
    /// with the next one it stores.
    #[test]
    fn a_catalog_icon_is_kept_for_its_commit_alone() {
        use crate::mirror_catalog::{Catalog, Loaded, Object, IN_TEST};
        let home = std::env::temp_dir().join(format!("horizon-icons-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let url = "https://horizon-rust.github.io/horizon-mods/icons/x.png";
        // An image of another source never asks the catalog.
        assert_eq!(
            catalog_for("https://cdn.modrinth.com/x.png", || unreachable!()),
            Binding::Unbound
        );
        let commit = |digest: &str, listed: &[&str]| -> Binding {
            let catalog = Catalog {
                seq: 1,
                issued_at: "2026-12-04T00:00:00Z".into(),
                bases: Vec::new(),
                releases: Vec::new(),
                objects: listed
                    .iter()
                    .map(|url| Object {
                        url: url.to_string(),
                        path: format!("objects/{}", "a".repeat(64)),
                        size: 1,
                        sha256: "a".repeat(64),
                    })
                    .collect(),
            };
            let loaded = Loaded::taken(catalog, "https://m.test", digest.repeat(64));
            let bound = Binding::Bound(std::sync::Arc::new(loaded));
            IN_TEST.with(|c| *c.borrow_mut() = bound.clone());
            bound
        };
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let a = commit("a", &[url]);
        let kept = store(&home, url, ICON, &png).unwrap();
        assert_eq!(cached(&home, url, ICON), Some(kept.clone()));
        // The UI keys it by the commit that keeps it.
        assert_eq!(generation(url), Some("a".repeat(12)));
        assert_eq!(generation("https://cdn.modrinth.com/x.png"), None);
        // Withdrawn: not shown, and asked for by another key.
        commit("b", &[]);
        assert_eq!(cached(&home, url, ICON), None);
        assert_eq!(generation(url), None);
        // Listed again by a later commit: its own copy, fetched anew.
        commit("c", &[url]);
        assert_eq!(cached(&home, url, ICON), None);
        assert_eq!(generation(url), Some("c".repeat(12)));
        let again = store(&home, url, ICON, &png).unwrap();
        assert_ne!(again, kept);
        assert!(!kept.exists(), "the earlier commit's copies go");
        // A fetch the UI asked for under the first commit comes late: nothing is fetched, and a
        // store for that commit writes nothing and leaves the newer copy.
        let first = Some("a".repeat(12));
        assert!(fetch_for(&home, url, ICON, first.as_deref()).is_err());
        let late = store_at(&home, &path_by(&home, url, ICON, &a), url, ICON, &png);
        assert!(late.is_err());
        assert!(!kept.exists());
        assert!(
            again.exists(),
            "a late store never removes the newer commit's copies"
        );
        // A commit lands while an image for the one before is decoded: its folder is kept.
        let earlier = again.parent().unwrap().with_file_name("a".repeat(12));
        fs::create_dir_all(&earlier).unwrap();
        commit("d", &[url]);
        drop_other_commits(earlier.parent().unwrap(), again.parent().unwrap());
        assert!(again.exists() && earlier.exists());
        // Its own store then removes the folders of the commits before it.
        let newest = store(&home, url, ICON, &png).unwrap();
        assert!(newest.exists() && !again.exists() && !earlier.exists());
        IN_TEST.with(|c| *c.borrow_mut() = Binding::Unbound);
        fs::remove_dir_all(&home).unwrap();
    }

    /// Pruning is serialized with catalog commits: while one holds the commit lock, no folder is
    /// removed; then the commit lock is held from the check of the commit committed now to the
    /// removal, and only the folders of the other commits go.
    #[test]
    fn pruning_waits_for_a_commit_in_progress() {
        use crate::mirror_catalog::{publication, Catalog, Loaded, IN_TEST, STORE_IN_TEST};
        use std::time::Duration;
        let home = std::env::temp_dir().join(format!("horizon-icon-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let store = home.join("catalog");
        fs::create_dir_all(&store).unwrap();
        let catalogs = home.join("catalogs");
        let (kept, older) = (catalogs.join("e".repeat(12)), catalogs.join("d".repeat(12)));
        fs::create_dir_all(&kept).unwrap();
        fs::create_dir_all(&older).unwrap();
        let catalog = Catalog {
            seq: 1,
            issued_at: "2026-12-04T00:00:00Z".into(),
            bases: Vec::new(),
            releases: Vec::new(),
            objects: Vec::new(),
        };
        let loaded = Loaded::taken(catalog, "https://m.test", "e".repeat(64));
        let bound = Binding::Bound(std::sync::Arc::new(loaded));
        STORE_IN_TEST.with(|s| *s.borrow_mut() = Some(store.clone()));
        let commit = publication().unwrap();
        let (pruned, done) = std::sync::mpsc::channel();
        let (waiting, waiter) = std::sync::mpsc::channel();
        let pruning = {
            let (catalogs, kept) = (catalogs.clone(), kept.clone());
            std::thread::spawn(move || {
                IN_TEST.with(|c| *c.borrow_mut() = bound);
                STORE_IN_TEST.with(|s| *s.borrow_mut() = Some(store.clone()));
                let between = move || {
                    let (taken, took) = std::sync::mpsc::channel();
                    let store = store.clone();
                    let committing = std::thread::spawn(move || {
                        STORE_IN_TEST.with(|s| *s.borrow_mut() = Some(store));
                        let _commit = publication().unwrap();
                        let _ = taken.send(());
                    });
                    waiting.send(committing).unwrap();
                    let landed = took.recv_timeout(Duration::from_millis(200));
                    assert!(
                        landed.is_err(),
                        "committed between the check and the removal"
                    );
                };
                BEFORE_REMOVAL.with(|hook| *hook.borrow_mut() = Some(Box::new(between)));
                drop_other_commits(&catalogs, &kept);
                pruned.send(()).unwrap();
            })
        };
        // Longer than the wait between the check and the removal, so a pruning that took no lock
        // ends within it.
        let early = done.recv_timeout(Duration::from_secs(1));
        assert!(early.is_err(), "pruned while a commit held the lock");
        assert!(older.exists());
        drop(commit);
        pruning.join().unwrap();
        // The commit that waited took the lock once the removal was done.
        waiter.recv().unwrap().join().unwrap();
        assert!(kept.exists() && !older.exists());
        STORE_IN_TEST.with(|s| *s.borrow_mut() = None);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn images_are_scaled_stored_and_pruned() {
        let home = std::env::temp_dir().join(format!("horizon-images-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let big = image::RgbaImage::from_pixel(300, 150, image::Rgba([1, 2, 3, 255]));
        let mut png = Vec::new();
        big.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let url = "https://cdn.modrinth.com/data/x/icon.png";
        let p = store(&home, url, ICON, &png).unwrap();
        assert_eq!(cached(&home, url, ICON), Some(p.clone()));
        assert_eq!(image::open(&p).unwrap().width(), ICON);
        assert!(store(&home, url, ICON, b"not an image").is_err());
        prune(&dir(&home), 0);
        assert!(cached(&home, url, ICON).is_none());
        fs::remove_dir_all(&home).unwrap();
    }
}
