//! Horizon's signed mirror catalog: what the download mirror may serve beyond the table built into
//! this launcher ([`crate::release_mirror`]), so that new game builds, their mod SDKs, the mixins
//! tool, Horizon's sources and the registry reach mirror launchers without a launcher rebuild.
//!
//! The trust, all of it checked before anything listed is fetched:
//! - **Signed.** [`FILE`] at the mirror's root counts only with [`SIGNATURE`] beside it: one base64
//!   Ed25519 signature a line, one of them by a key in the mirror launcher key list
//!   (`launcher/release-mirror/mirror-launcher-keys.txt`, the keys that sign mirror launchers). The
//!   message is [`DOMAIN`] and then the file's bytes. A release or launcher signature is over
//!   `horizon release <tag>\n` and the release's checksums, so neither ever passes for the other.
//! - **Never older.** The last catalog taken is committed in the launcher's data folder: its seq
//!   and the SHA-256 of its bytes in one file, moved into place under a lock only once its copy is
//!   written ([`commit`]). A lower seq is refused, and so is the same seq with other bytes, whether
//!   or not the kept copy still verifies. With none that verifies, the last one taken stands; with
//!   none ever taken, the built-in table alone. One taken that can't be read now
//!   ([`Binding::Unavailable`]) still binds: nothing it could change is used in its place.
//! - **Above the floor.** The built-in table stays and stays as it is: a catalog lists only tags
//!   and addresses of its own, never a built-in release, and no game build dated on or before the
//!   last built-in Nightly ([`FLOOR_DATE`], f1bb66f). The one built-in address it may give other
//!   bytes is the registry's index, so a newer index (and its takedowns) reaches players; once it
//!   does, the built-in copy is never the fallback.
//! - **Every byte listed.** Every file has its path (relative to a base), size and SHA-256. A read
//!   stops at the listed size and is refused unless the SHA-256 holds; nothing it doesn't list is
//!   ever asked of the mirror.
//! - **Host-neutral.** Paths are relative: a file is read from the base the catalog came from,
//!   then from each of its `bases`. Moving hosts is an address change.
//! - **Through the gate, in three states** ([`crate::release_mirror::Gate`], decided in
//!   [`binding_by`]). Read from the mirror only while GitHub hides Horizon; while GitHub can't be
//!   asked, the catalog taken last binds still, from what is kept; once GitHub shows Horizon, none.
use crate::release_mirror::{self, Gate, Listed};
use horizon_release_sign::PublicKey;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The catalog, at the mirror's root.
pub(crate) const FILE: &str = "catalog.json";
/// Its signatures, beside it.
pub(crate) const SIGNATURE: &str = "catalog.json.sig";
/// What a catalog signature is over, before the file's bytes.
pub(crate) const DOMAIN: &str = "horizon mirror catalog v1\n";
/// The format this launcher reads; another one is refused whole.
pub(crate) const FORMAT: u64 = 1;
/// Larger than any catalog: one is read no further.
const MAX_BYTES: u64 = 16 << 20;
const MAX_SIGNATURE: u64 = 64 << 10;
/// Game builds must be newer than the last built-in Nightly, nightly-2026-11-22-f1bb66f.
pub(crate) const FLOOR_DATE: &str = "2026-11-22";
/// How long a catalog read is used before it is read again.
const FRESH: Duration = Duration::from_secs(10 * 60);
/// The most bases a catalog may name.
const MAX_BASES: usize = 8;

/// The message a catalog's signature is over: [`DOMAIN`], then its bytes.
pub(crate) fn message(bytes: &[u8]) -> Vec<u8> {
    let mut message = DOMAIN.as_bytes().to_vec();
    message.extend_from_slice(bytes);
    message
}

/// Whether `signature` signs the catalog `bytes` by one of `keys`.
pub(crate) fn signed(bytes: &[u8], signature: &str, keys: &[PublicKey]) -> bool {
    !keys.is_empty() && horizon_release_sign::signs(&message(bytes), signature, keys)
}

/// A checked catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Catalog {
    pub seq: u64,
    pub issued_at: String,
    pub bases: Vec<String>,
    pub releases: Vec<Release>,
    pub objects: Vec<Object>,
}

/// A release in Horizon's release space (`<tag>/<name>` beside GitHub's own): a game build of
/// ours ([`is_build_tag`], with `build`), a build's mod SDK (`sdk-<commit>`), or the mixins tool's
/// prebuilt release (`mixins-tool-<rev>-<patch>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Release {
    pub tag: String,
    pub build: Option<Build>,
    pub files: Vec<File>,
}

/// What the release list shows of a game build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Build {
    pub title: String,
    pub published_at: String,
    /// The Horizon commit it was built from, in full.
    pub commit: String,
    pub notes: String,
}

/// A release's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct File {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// A file of a hidden repository (the registry's site and releases, source archives), by the
/// address a launcher asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Object {
    pub url: String,
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// What the catalog may not change: this launcher's built-in table.
pub(crate) struct Floor<'a> {
    pub releases: &'a [Listed<'a>],
    pub frozen: &'a str,
    /// The one built-in address a catalog may give other bytes: the registry's index.
    pub index_url: &'a str,
}

impl Floor<'static> {
    pub fn built_in() -> Self {
        Self {
            releases: release_mirror::RELEASES,
            frozen: release_mirror::FROZEN,
            index_url: crate::browser::horizon::INDEX_URL,
        }
    }
}

/// Whether `tag` has the form of our game builds: `nightly-<date>-<commit>-mirror.<n>`. An official
/// Nightly's tag is `nightly` or `nightly-<date>`, and its version ends in its commit, so this form
/// is never one of theirs, and no official signature check takes it
/// (`horizon_release_sign::is_build`).
pub(crate) fn is_build_tag(tag: &str) -> bool {
    build_tag_parts(tag).is_some()
}

/// The date and short commit of a build tag.
fn build_tag_parts(tag: &str) -> Option<(&str, &str)> {
    let rest = tag.strip_prefix("nightly-")?;
    let (date, rest) = rest.split_at_checked(10)?;
    let (commit, n) = rest.strip_prefix('-')?.split_once("-mirror.")?;
    (is_date(date) && (7..=40).contains(&commit.len()) && is_hex(commit) && is_number(n))
        .then_some((date, commit))
}

fn is_date(text: &str) -> bool {
    text.len() == 10
        && text.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
}

fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_number(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 9
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && is_hex(text)
}

/// A relative path on the mirror: plain components, nothing else.
fn is_path(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 512
        && text
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/'))
}

/// A release's file name: one plain component.
fn is_name(text: &str) -> bool {
    is_path(text) && !text.contains('/')
}

/// The mirror's own files, which no catalog path may be: the lists, the catalog, the launchers.
fn is_reserved(path: &str) -> bool {
    matches!(
        path,
        "releases.json" | FILE | SIGNATURE | crate::mirror_update::LIST
    ) || path.starts_with("launcher@")
        || path.starts_with("launcher%40")
}

fn is_base(text: &str) -> bool {
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://127.0.0.1:"))
        .or_else(|| text.strip_prefix("http://localhost:"));
    rest.is_some_and(|rest| !rest.is_empty())
        && text.len() <= 256
        && !text.ends_with('/')
        && text
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'?' | b'#' | b'\\' | b'"'))
}

fn is_time(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 20
        && text.is_ascii()
        && is_date(&text[..10])
        && b[10] == b'T'
        && b[19] == b'Z'
        && b[11..19].iter().enumerate().all(|(i, c)| match i {
            2 | 5 => *c == b':',
            _ => c.is_ascii_digit(),
        })
}

fn is_text(text: &str, max: usize) -> bool {
    text.len() <= max && !text.chars().any(|c| c.is_control() && c != '\n')
}

/// The catalog `bytes` as this launcher reads it, checked whole against `floor`: one entry that
/// fails a check refuses all of it. Fields this format doesn't know are left alone.
pub(crate) fn parse(bytes: &[u8], floor: &Floor) -> Result<Catalog, String> {
    let bad = |why: String| format!("Horizon's mirror catalog was refused: {why}.");
    let json: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| bad(format!("it is not JSON ({e})")))?;
    let format = json["format"].as_u64();
    if format != Some(FORMAT) {
        return Err(bad(format!(
            "it is format {format:?}; this launcher reads {FORMAT}"
        )));
    }
    let str_of = |v: &serde_json::Value, what: &str| -> Result<String, String> {
        v.as_str()
            .map(str::to_owned)
            .ok_or_else(|| bad(format!("{what} is missing")))
    };
    let seq = json["seq"]
        .as_u64()
        .filter(|s| *s > 0)
        .ok_or_else(|| bad("its seq is missing".into()))?;
    let issued_at = str_of(&json["issued_at"], "issued_at")?;
    if !is_time(&issued_at) {
        return Err(bad(format!("issued_at {issued_at:?} is not a UTC time")));
    }
    let mut bases = Vec::new();
    for base in json["bases"].as_array().into_iter().flatten() {
        let base = str_of(base, "a base")?;
        if !is_base(&base) {
            return Err(bad(format!("{base:?} is not a base address")));
        }
        if !bases.contains(&base) {
            bases.push(base);
        }
    }
    if bases.len() > MAX_BASES {
        return Err(bad(format!("it names more than {MAX_BASES} bases")));
    }
    // Every path the mirror serves, built in or listed here, holds one file.
    let mut paths: BTreeMap<String, String> = built_in_paths(floor);
    let mut claim = |path: &str, sha256: &str| -> Result<(), String> {
        if !is_path(path) || is_reserved(path) {
            return Err(bad(format!("{path:?} is not a path it may list")));
        }
        match paths.get(path) {
            Some(held) if held != sha256 => Err(bad(format!(
                "{path} is listed with other bytes than the file already there"
            ))),
            _ => {
                paths.insert(path.to_owned(), sha256.to_owned());
                Ok(())
            }
        }
    };
    let file_of = |v: &serde_json::Value| -> Result<(String, u64, String), String> {
        let path = str_of(&v["path"], "a path")?;
        let size = v["size"]
            .as_u64()
            .filter(|s| (1..=release_mirror::MAX_FILE).contains(s))
            .ok_or_else(|| bad(format!("{path} has no size up to the cap")))?;
        let sha256 = str_of(&v["sha256"], "a sha256")?;
        if !is_sha256(&sha256) {
            return Err(bad(format!(
                "{path}'s sha256 is not 64 lowercase hex digits"
            )));
        }
        Ok((path, size, sha256))
    };
    let built_in_tags: Vec<&str> = floor.releases.iter().map(|l| l.tag).collect();
    let mut releases: Vec<Release> = Vec::new();
    for r in json["releases"].as_array().into_iter().flatten() {
        let tag = str_of(&r["tag"], "a release's tag")?;
        if built_in_tags.contains(&tag.as_str()) || releases.iter().any(|o| o.tag == tag) {
            return Err(bad(format!("{tag} is listed twice or is built in")));
        }
        let build = match build_tag_parts(&tag) {
            Some((date, short)) => {
                let b = &r["build"];
                let build = Build {
                    title: str_of(&b["title"], "a build's title")?,
                    published_at: str_of(&b["published_at"], "a build's published_at")?,
                    commit: str_of(&b["commit"], "a build's commit")?,
                    notes: b["notes"].as_str().unwrap_or_default().to_owned(),
                };
                let fits = date > FLOOR_DATE
                    && build.commit.len() == 40
                    && is_hex(&build.commit)
                    && build.commit.starts_with(short)
                    && !build.title.trim().is_empty()
                    && is_text(&build.title, 200)
                    && is_text(&build.notes, 64 << 10)
                    && is_time(&build.published_at);
                if !fits {
                    return Err(bad(format!(
                        "{tag} is not a build it may list (after {FLOOR_DATE}, its full commit, \
                         a title and a time)"
                    )));
                }
                if releases.iter().any(|o| {
                    o.build.is_some() && build_tag_parts(&o.tag).map(|p| p.0) == Some(date)
                }) {
                    return Err(bad(format!(
                        "it lists two builds of {date}, which can't be told apart"
                    )));
                }
                Some(build)
            }
            None if is_sdk_tag(&tag) || is_tool_tag(&tag) => {
                if !r["build"].is_null() {
                    return Err(bad(format!("{tag} is not a game build")));
                }
                None
            }
            None => return Err(bad(format!("{tag} is not a tag it may list"))),
        };
        let mut files: Vec<File> = Vec::new();
        for f in r["files"].as_array().into_iter().flatten() {
            let name = str_of(&f["name"], "a file's name")?;
            let (path, size, sha256) = file_of(f)?;
            if !is_name(&name) || files.iter().any(|o| o.name == name) {
                return Err(bad(format!("{tag} lists {name:?} twice or by a bad name")));
            }
            claim(&path, &sha256)?;
            files.push(File {
                name,
                path,
                size,
                sha256,
            });
        }
        if files.is_empty() {
            return Err(bad(format!("{tag} lists no file")));
        }
        releases.push(Release { tag, build, files });
    }
    // A build's SDK, never another commit's.
    for sdk in releases.iter().filter(|r| is_sdk_tag(&r.tag)) {
        let commit = &sdk.tag["sdk-".len()..];
        if !releases
            .iter()
            .any(|r| r.build.as_ref().is_some_and(|b| b.commit == commit))
        {
            return Err(bad(format!(
                "{} is not the SDK of a build it lists",
                sdk.tag
            )));
        }
    }
    let mut objects: Vec<Object> = Vec::new();
    for o in json["objects"].as_array().into_iter().flatten() {
        let url = str_of(&o["url"], "an object's url")?;
        let (path, size, sha256) = file_of(o)?;
        let placed = release_mirror::FROZEN_PLACES
            .iter()
            .any(|(place, _, _)| url.strip_prefix(place).is_some_and(|rest| !rest.is_empty()));
        let plain = !url.contains(['?', '#', ' ', '\\']) && url.is_ascii() && url.len() <= 512;
        if !placed || !plain || objects.iter().any(|x| x.url == url) {
            return Err(bad(format!("{url} is not an address it may list")));
        }
        if let Some(built_in) = release_mirror::frozen_in(floor.frozen, &url) {
            if built_in.sha256 != sha256 && url != floor.index_url {
                return Err(bad(format!(
                    "{url} is built in with other bytes, and only the registry's index may change"
                )));
            }
        }
        claim(&path, &sha256)?;
        objects.push(Object {
            url,
            path,
            size,
            sha256,
        });
    }
    Ok(Catalog {
        seq,
        issued_at,
        bases,
        releases,
        objects,
    })
}

/// A mod SDK's tag: `sdk-` and a full commit.
fn is_sdk_tag(tag: &str) -> bool {
    tag.strip_prefix(horizon_release_sign::SDK_PREFIX)
        .is_some_and(|c| c.len() == 40 && is_hex(c))
}

/// The mixins tool's prebuilt release: `mixins-tool-<rev 12>-<patch 12>`.
fn is_tool_tag(tag: &str) -> bool {
    tag.strip_prefix("mixins-tool-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(rev, patch)| {
            rev.len() == 12 && patch.len() == 12 && is_hex(rev) && is_hex(patch)
        })
}

/// The paths the built-in table serves and what each holds: its frozen objects, and each built-in
/// release's checksums, signature and files (`<tag>/<name>`).
fn built_in_paths(floor: &Floor) -> BTreeMap<String, String> {
    let mut paths: BTreeMap<String, String> = release_mirror::frozen_table(floor.frozen)
        .map(|f| (f.key.to_owned(), f.sha256.to_owned()))
        .collect();
    for listed in floor.releases {
        let sha = horizon_release_sign::sha256_hex;
        paths.insert(
            format!("{}/{}", listed.tag, horizon_release_sign::SUMS),
            sha(listed.sums),
        );
        paths.insert(
            format!("{}/{}", listed.tag, listed.signature.0),
            sha(listed.signature.1),
        );
        let sums = std::str::from_utf8(listed.sums)
            .ok()
            .and_then(|t| horizon_release_sign::parse_sums(t).ok())
            .unwrap_or_default();
        for (name, sha256) in sums {
            paths.insert(format!("{}/{name}", listed.tag), sha256);
        }
    }
    paths
}

/// A catalog in use: it, the bases its files are read from (the one it came from first), and the
/// SHA-256 of its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Loaded {
    pub catalog: Catalog,
    pub bases: Vec<String>,
    pub digest: String,
}

/// Where a listed file is, and what it must be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Located {
    pub addresses: Vec<String>,
    pub size: u64,
    pub sha256: String,
}

/// What the catalog committed last gives a reader now. Uses ask for this, never for an Option: a
/// catalog committed but unreadable must never read as none, which would lift what it binds (the
/// registry's index and its takedowns) for an older source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Binding {
    /// No catalog binds: none was ever committed here, the mirror is off or the gate is shut.
    Unbound,
    /// The committed catalog, read and checked.
    Bound(Arc<Loaded>),
    /// A catalog was committed but can't be read now (`why`): the record of it is damaged
    /// (`damaged`), or its kept copy or signature can't be read or no longer checks, or other
    /// launchers' commits kept replacing it while it was read. Every use treats it as a catalog it
    /// doesn't have, so what it binds stays bound. Never remembered: the next ask reads again.
    Unavailable { damaged: bool, why: String },
}

impl Binding {
    /// The catalog, when one is bound and read: None for [`Binding::Unbound`] and
    /// [`Binding::Unavailable`] alike, so only for uses that offer or allow nothing without one.
    pub fn bound(self) -> Option<Arc<Loaded>> {
        match self {
            Self::Bound(loaded) => Some(loaded),
            Self::Unbound | Self::Unavailable { .. } => None,
        }
    }
}

impl Loaded {
    #[cfg(test)]
    pub fn new(catalog: Catalog, from: &str) -> Self {
        Self::taken(catalog, from, String::new())
    }

    /// The catalog whose bytes have the SHA-256 `digest`, read from the base `from`.
    pub fn taken(catalog: Catalog, from: &str, digest: String) -> Self {
        let mut bases = vec![from.trim_end_matches('/').to_owned()];
        for base in &catalog.bases {
            if !bases.contains(base) {
                bases.push(base.clone());
            }
        }
        Self {
            catalog,
            bases,
            digest,
        }
    }

    /// The commit this catalog is: its seq and digest.
    fn mark(&self) -> Mark {
        (self.catalog.seq, self.digest.clone())
    }

    fn located(&self, path: &str, size: u64, sha256: &str) -> Located {
        Located {
            addresses: self.bases.iter().map(|b| format!("{b}/{path}")).collect(),
            size,
            sha256: sha256.to_owned(),
        }
    }

    pub fn release(&self, tag: &str) -> Option<&Release> {
        self.catalog.releases.iter().find(|r| r.tag == tag)
    }

    /// The file `name` of the listed release `tag`.
    pub fn file(&self, tag: &str, name: &str) -> Option<Located> {
        let f = self.release(tag)?.files.iter().find(|f| f.name == name)?;
        Some(self.located(&f.path, f.size, &f.sha256))
    }

    /// The listed object for `url`. The registry names an icon with its SHA-256's start as `?v=`:
    /// that address is the object only when its SHA-256 starts so; no other query is ever one.
    pub fn object(&self, url: &str) -> Option<Located> {
        let (url, version) = match url.split_once('?') {
            Some((url, query)) => (url, Some(query.strip_prefix("v=")?)),
            None => (url, None),
        };
        let o = self.catalog.objects.iter().find(|o| {
            o.url == url && version.is_none_or(|v| !v.is_empty() && o.sha256.starts_with(v))
        })?;
        Some(self.located(&o.path, o.size, &o.sha256))
    }

    /// The SHA-256 this catalog lists for the release `tag`'s file `name`, when it lists one.
    pub fn listed(&self, tag: &str, name: &str) -> Option<String> {
        self.file(tag, name).map(|l| l.sha256)
    }

    /// The one check every reuse of a raw download a catalog gave goes through: this catalog lists
    /// the release `tag`'s file `name`, with exactly `sha256`. What it doesn't list, or lists with
    /// other bytes, is never used.
    pub fn authorizes(&self, tag: &str, name: &str, sha256: &str) -> Result<(), String> {
        match self.listed(tag, name) {
            Some(listed) if listed == sha256 => Ok(()),
            Some(_) => Err(format!(
                "Horizon's mirror catalog lists other bytes for {tag}/{name} now"
            )),
            None => Err(format!(
                "Horizon's mirror catalog doesn't list {tag}/{name} now"
            )),
        }
    }

    /// The full commit of the game build `tag` this catalog lists.
    pub fn build_commit(&self, tag: &str) -> Option<String> {
        Some(self.release(tag)?.build.as_ref()?.commit.clone())
    }

    /// The game builds, as GitHub's REST API lists a release, newest first.
    pub fn builds_json(&self) -> Vec<serde_json::Value> {
        let mut builds: Vec<serde_json::Value> = self
            .catalog
            .releases
            .iter()
            .filter_map(|r| Some(build_json(r, r.build.as_ref()?)))
            .collect();
        builds.sort_by(|a, b| b["tag_name"].as_str().cmp(&a["tag_name"].as_str()));
        builds
    }
}

fn build_json(release: &Release, build: &Build) -> serde_json::Value {
    serde_json::json!({
        "tag_name": release.tag,
        "name": build.title,
        "body": build.notes,
        "draft": false,
        "prerelease": false,
        "published_at": build.published_at,
        "assets": release
            .files
            .iter()
            .map(|f| serde_json::json!({"name": f.name, "size": f.size}))
            .collect::<Vec<_>>(),
    })
}

/// When the catalog was last read, what it gave ([`Binding::Bound`] or [`Binding::Unbound`], never
/// [`Binding::Unavailable`]), and the commit on disk it holds for (None: no record).
type Held = (Instant, Binding, Option<Mark>);

/// What this process holds of the catalog.
pub(crate) struct State {
    /// The last catalog read, when, and the commit on disk it was read at. Held only to look or to
    /// store, never across a read of the mirror, so [`held`] never waits on the network.
    current: Mutex<Option<Held>>,
    /// Held across a read of the mirror, so one thread reads it while the others wait for that read.
    reading: Mutex<()>,
    /// Why the last read of the catalog wasn't taken, for `horizon-launcher mirror-catalog`.
    refused: Mutex<Option<String>>,
}

static STATE: State = State::new();

impl State {
    pub(crate) const fn new() -> Self {
        Self {
            current: Mutex::new(None),
            reading: Mutex::new(()),
            refused: Mutex::new(None),
        }
    }

    /// The catalog read last, while it is the one committed in `dir` (another launcher may have
    /// taken a newer one since); with `fresh`, only within [`FRESH`] of its read.
    fn held(&self, dir: &Path, fresh: bool) -> Option<Binding> {
        let mark = read_mark(dir).ok()?;
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|(at, _, read_at)| *read_at == mark && (!fresh || at.elapsed() < FRESH))
            .map(|(_, binding, _)| binding.clone())
    }
}

/// The catalog in use now: unbound once GitHub shows Horizon or the mirror is off, and when none
/// was ever committed (the built-in table alone then); unavailable when one was but can't be read.
/// While GitHub can't be asked, the one committed last, as kept ([`binding_by`]).
pub(crate) fn binding() -> Binding {
    if cfg!(test) {
        return in_test();
    }
    let Some(base) = release_mirror::base() else {
        return Binding::Unbound;
    };
    let dir = store();
    let held = || {
        held_in(
            &STATE,
            &dir,
            &base,
            &crate::mirror_update::keys(),
            &Floor::built_in(),
        )
    };
    let current = || {
        current_in(&STATE, &dir, &release_mirror::gate, &held, &|| {
            load_with(
                &base,
                &dir,
                &crate::mirror_update::keys(),
                &Floor::built_in(),
                &|url, cap| fetch(url, cap),
                &write_durable,
                &release_mirror::gate,
            )
        })
    };
    binding_by(release_mirror::gate(), current, held)
}

/// The binding by the gate `gate`, the one place it is decided: none once GitHub shows Horizon;
/// the catalog in use (`current`, which may read the mirror) while GitHub hides it; and while that
/// can't be told, the catalog committed last (`held`, which never asks the network), so a GitHub
/// that doesn't answer never lifts what a catalog binds.
pub(crate) fn binding_by(
    gate: Gate,
    current: impl FnOnce() -> Binding,
    held: impl FnOnce() -> Binding,
) -> Binding {
    match gated(gate, held) {
        Some(binding) => binding,
        None => current(),
    }
}

/// What the gate `gate` decides by itself: no catalog once GitHub shows Horizon, the one committed
/// (`held`, never the network) while that can't be told; None while GitHub hides Horizon, when the
/// caller may go on to read or commit. Every point where a binding is decided asks it, again after
/// any wait (R1).
fn gated(gate: Gate, held: impl FnOnce() -> Binding) -> Option<Binding> {
    match gate {
        Gate::Visible => Some(Binding::Unbound),
        Gate::Unknown => Some(held()),
        Gate::Hidden => None,
    }
}

/// [`binding`] while GitHub hides Horizon, with its state, its store `dir`, the gate, the catalog
/// held (`held`) and the read of the mirror given. The gate is asked on entry, again once this
/// thread has waited for another thread's read, and again after a read ([`gated`]): a catalog is
/// never read once GitHub shows Horizon or can't be asked, nor handed out then.
pub(crate) fn current_in(
    state: &State,
    dir: &Path,
    gate: &dyn Fn() -> Gate,
    held: &dyn Fn() -> Binding,
    load: &dyn Fn() -> (Binding, Option<String>),
) -> Binding {
    if let Some(binding) = gated(gate(), held) {
        return binding;
    }
    if let Some(held) = state.held(dir, true) {
        return held;
    }
    let reading = state.reading.lock().unwrap_or_else(PoisonError::into_inner);
    // The gate may have changed while this thread waited.
    if let Some(binding) = gated(gate(), held) {
        return binding;
    }
    // Read by another thread while this one waited.
    let binding = match state.held(dir, true) {
        Some(held) => held,
        None => {
            let (binding, refused) = load();
            *state.refused.lock().unwrap_or_else(PoisonError::into_inner) = refused;
            // Only what is known is remembered: a catalog taken, for its own commit, and none
            // while there is no record. An unavailable one is read again at the next ask, and none
            // read while another launcher committed is never held against that commit.
            let mark = match &binding {
                Binding::Bound(loaded) => Some(Some(loaded.mark())),
                Binding::Unbound => read_mark(dir).ok().filter(Option::is_none),
                Binding::Unavailable { .. } => None,
            };
            if let Some(mark) = mark {
                *state.current.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((Instant::now(), binding.clone(), mark));
            }
            binding
        }
    };
    drop(reading);
    gated(gate(), || binding.clone()).unwrap_or(binding)
}

/// The catalog already held, without asking the network or GitHub: the one read last in this
/// process while it is the one committed, else the one kept on disk (checked again), by the gate
/// as remembered. For callers that must not wait.
pub(crate) fn held() -> Binding {
    if cfg!(test) {
        return in_test();
    }
    let Some(base) = release_mirror::base() else {
        return Binding::Unbound;
    };
    let held = || {
        held_in(
            &STATE,
            &store(),
            &base,
            &crate::mirror_update::keys(),
            &Floor::built_in(),
        )
    };
    binding_by(release_mirror::gate_held(), held, held)
}

/// [`held`] with its state, store, base, keys and floor given.
pub(crate) fn held_in(
    state: &State,
    dir: &Path,
    base: &str,
    keys: &[PublicKey],
    floor: &Floor,
) -> Binding {
    if let Some(held) = state.held(dir, false) {
        return held;
    }
    read_kept(dir, keys, floor, base)
}

#[cfg(test)]
thread_local! {
    /// The catalog a test has put in use on its thread.
    pub static IN_TEST: std::cell::RefCell<Binding> = const { std::cell::RefCell::new(Binding::Unbound) };
}

#[cfg(test)]
fn in_test() -> Binding {
    IN_TEST.with(|c| c.borrow().clone())
}

#[cfg(test)]
thread_local! {
    /// The gate a test has set on its thread ([`gate`]); GitHub hiding Horizon unless set.
    pub static GATE_IN_TEST: std::cell::Cell<Gate> = const { std::cell::Cell::new(Gate::Hidden) };
}

/// The gate now ([`release_mirror::gate`]); in a test, the one it set on its thread.
pub(crate) fn gate() -> Gate {
    #[cfg(test)]
    return GATE_IN_TEST.with(std::cell::Cell::get);
    #[cfg(not(test))]
    release_mirror::gate()
}

/// The gate as remembered, never asking GitHub ([`release_mirror::gate_held`]); in a test, the
/// one it set on its thread.
pub(crate) fn gate_held() -> Gate {
    #[cfg(test)]
    return GATE_IN_TEST.with(std::cell::Cell::get);
    #[cfg(not(test))]
    release_mirror::gate_held()
}

#[cfg(test)]
thread_local! {
    /// The store a test's [`publication`] locks on its thread, when it set one.
    pub static STORE_IN_TEST: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The lock catalog commits take ([`commit`]), held for a build of ours's last check before what
/// it made is renamed into place or selected (`sdk_cache::Provenance::hold`, R3): no commit lands
/// between that check and what it allows.
///
/// Lock order, everywhere: the instance store's lock, then the installation lease, then
/// `STATE.reading`, then this lock. Nothing done under it asks the network, reads the mirror,
/// takes `STATE.reading` or takes another of these locks.
pub(crate) fn publication() -> Result<std::fs::File, String> {
    #[cfg(test)]
    if let Some(dir) = STORE_IN_TEST.with(|s| s.borrow().clone()) {
        return lock(&dir);
    }
    lock(&store())
}

#[cfg(not(test))]
fn in_test() -> Binding {
    Binding::Unbound
}

/// Why the last catalog read was refused, if it was.
pub(crate) fn refused() -> Option<String> {
    STATE
        .refused
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Where the last catalog taken is kept.
fn store() -> PathBuf {
    crate::backend::data_dir().join("mirror-catalog")
}

/// The record of the catalog taken last ([`read_mark`]), named when it is damaged.
pub(crate) fn record_path() -> PathBuf {
    store().join(COMMITTED)
}

/// The mirror's file at `url`, at most `cap` bytes (None: 404).
fn fetch(url: &str, cap: u64) -> Result<Option<Vec<u8>>, String> {
    let Some(response) = release_mirror::get(url)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    release_mirror::AtMost::new(response.into_reader(), cap, url)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Download interrupted: {e}"))?;
    Ok(Some(bytes))
}

/// One read of the mirror's file (None: 404), at most this many bytes.
pub(crate) type Fetch<'a> = dyn Fn(&str, u64) -> Result<Option<Vec<u8>>, String> + 'a;

/// The catalog to use, read from the mirror at `base` and checked against the one committed in
/// `dir` (and committed there when it is newer), with why the mirror's was refused, if it was. The
/// kept one stands when the mirror's can't be read, is refused or can't be committed, as
/// [`read_kept`] reads it. The gate taken as hiding Horizon throughout; [`binding`] asks it
/// ([`load_with`]).
#[cfg(test)]
pub(crate) fn load(
    base: &str,
    dir: &Path,
    keys: &[PublicKey],
    floor: &Floor,
    fetch: &Fetch,
) -> (Binding, Option<String>) {
    load_with(base, dir, keys, floor, fetch, &write_durable, &|| {
        Gate::Hidden
    })
}

/// One file written whole, durably, in place of what was there.
pub(crate) type Put<'a> = dyn Fn(&Path, &[u8]) -> std::io::Result<()> + 'a;

/// [`load`], with how a file is written and the gate given. The gate (which may ask GitHub) is
/// asked again after the read of the mirror, before the commit's lock is taken; under the lock,
/// after any wait for it, only what is remembered of it ([`gate_held`]): nothing read is committed
/// unless GitHub still hides Horizon, and nothing waits on GitHub while the lock is held. When what
/// was remembered expired meanwhile, the gate is asked again outside and the commit tried once
/// more.
pub(crate) fn load_with(
    base: &str,
    dir: &Path,
    keys: &[PublicKey],
    floor: &Floor,
    fetch: &Fetch,
    put: &Put,
    gate: &dyn Fn() -> Gate,
) -> (Binding, Option<String>) {
    // A record of the last commit that can't be read refuses every catalog, kept or new.
    let damaged = |bad: String| {
        let binding = Binding::Unavailable {
            damaged: true,
            why: bad.clone(),
        };
        (binding, Some(bad))
    };
    let kept = |why: Option<String>| match read_kept(dir, keys, floor, base) {
        Binding::Unavailable {
            damaged: true,
            why: bad,
        } => damaged(bad),
        kept => (kept, why),
    };
    // A damaged record refuses whatever the mirror serves: it is not asked, so each retry while
    // the record stays damaged costs no download.
    if let Err(bad) = read_mark(dir) {
        return damaged(bad);
    }
    // Read and checked without the lock: no launcher waits on another's download.
    let (bytes, signature, catalog) = match read_mirror(base, keys, floor, fetch) {
        Ok(Some(read)) => read,
        Ok(None) => return kept(None),
        Err(why) => return kept(Some(why)),
    };
    let mark = (catalog.seq, horizon_release_sign::sha256_hex(&bytes));
    let committed = match read_mark(dir) {
        Ok(committed) => committed,
        Err(bad) => return damaged(bad),
    };
    if let Err(why) = admissible(&mark, committed.as_ref()) {
        return kept(Some(why));
    }
    // The one committed: the mirror's copy is that one, checked now, even when the kept copy is
    // gone or no longer signed by a key this launcher knows. Such a kept copy is written again from
    // it, so this launcher has it when it can't reach the mirror; failing that, it is still used.
    let committing = || {
        let mut tried = Err("GitHub no longer hides Horizon".to_owned());
        for _ in 0..2 {
            if gate() != Gate::Hidden {
                break;
            }
            tried = commit(dir, &bytes, &signature, &mark, put, &gate_held);
            if tried.is_ok() || gate_held() != Gate::Unknown {
                break;
            }
        }
        tried
    };
    if committed.as_ref() != Some(&mark) {
        if let Err(why) = committing() {
            return kept(Some(why));
        }
    } else if !matches!(read_kept(dir, keys, floor, base), Binding::Bound(_)) {
        let _ = committing();
    }
    // Another launcher may have committed a newer one meanwhile: that one is followed, never
    // handed out under this one's name.
    match read_mark(dir) {
        Ok(now) if now.as_ref() == Some(&mark) => {}
        Ok(_) => return kept(None),
        Err(bad) => return damaged(bad),
    }
    let loaded = Loaded::taken(catalog, base, mark.1);
    (Binding::Bound(Arc::new(loaded)), None)
}

/// The catalog at `base` (None: 404), with its signature, when one of `keys` signs it and it holds
/// against `floor`.
fn read_mirror(
    base: &str,
    keys: &[PublicKey],
    floor: &Floor,
    fetch: &Fetch,
) -> Result<Option<(Vec<u8>, String, Catalog)>, String> {
    let Some(bytes) = fetch(&format!("{base}/{FILE}"), MAX_BYTES)? else {
        return Ok(None);
    };
    let signature = fetch(&format!("{base}/{SIGNATURE}"), MAX_SIGNATURE)?
        .ok_or_else(|| format!("{base}/{SIGNATURE} answered 404"))?;
    let signature = String::from_utf8_lossy(&signature).into_owned();
    if !signed(&bytes, &signature, keys) {
        return Err(
            "Horizon's mirror catalog was refused: it isn't signed by a mirror key this launcher \
             knows."
                .into(),
        );
    }
    let catalog = parse(&bytes, floor)?;
    Ok(Some((bytes, signature, catalog)))
}

/// A committed catalog: its seq and the SHA-256 of its bytes.
pub(crate) type Mark = (u64, String);

/// The file that holds the [`Mark`] of the catalog taken last, one line: what commits it.
const COMMITTED: &str = "committed";

/// Whether a catalog `mark` may follow the one `committed`: a higher seq, or the same one exactly.
fn admissible(mark: &Mark, committed: Option<&Mark>) -> Result<(), String> {
    let Some((seq, digest)) = committed else {
        return Ok(());
    };
    if mark.0 < *seq {
        return Err(format!(
            "Horizon's mirror catalog was refused: its seq {} is older than {seq}, which this \
             launcher already took.",
            mark.0
        ));
    }
    if mark.0 == *seq && mark.1 != *digest {
        return Err(format!(
            "Horizon's mirror catalog was refused: seq {seq} was taken with other bytes."
        ));
    }
    Ok(())
}

/// The lock a commit in the catalog's folder is made under, so two launchers keep the highest.
fn lock(dir: &Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))
        .map_err(|e| e.to_string())?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(file)
}

/// The catalog committed last in `dir`; Ok(None) only when none ever was (no record). A record
/// that can't be read or doesn't parse is an error, never a first run: that would let an older
/// catalog in again.
pub(crate) fn read_mark(dir: &Path) -> Result<Option<Mark>, String> {
    let path = dir.join(COMMITTED);
    let bad = |why: &dyn std::fmt::Display| {
        format!(
            "Horizon's mirror catalog was refused: the record of the one taken last ({}) can't \
             be read ({why}).",
            path.display()
        )
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(bad(&e)),
    };
    let mark = text.trim().split_once(' ').and_then(|(seq, digest)| {
        let seq = seq.parse().ok().filter(|s| *s > 0)?;
        is_sha256(digest).then(|| (seq, digest.to_owned()))
    });
    mark.map(Some).ok_or_else(|| bad(&"it is garbled"))
}

/// Where the catalog whose bytes have the SHA-256 `digest` is kept, and its signature.
fn generation(dir: &Path, digest: &str) -> (PathBuf, PathBuf) {
    (
        dir.join(format!("catalog-{digest}.json")),
        dir.join(format!("catalog-{digest}.json.sig")),
    )
}

/// The committed catalog's kept copy, read from `base`, when it is the committed bytes, still
/// verifies by `keys` and checks against `floor`: unbound only with no record, unavailable when
/// there is one but no copy of it to use.
fn read_kept(dir: &Path, keys: &[PublicKey], floor: &Floor, base: &str) -> Binding {
    read_kept_with(dir, keys, floor, base, &|path| std::fs::read(path))
}

/// [`read_kept`], with how the kept copy and its signature are read given.
fn read_kept_with(
    dir: &Path,
    keys: &[PublicKey],
    floor: &Floor,
    base: &str,
    read: &dyn Fn(&Path) -> std::io::Result<Vec<u8>>,
) -> Binding {
    let kept = |(seq, digest): Mark| -> Result<Loaded, String> {
        let (file, sig) = generation(dir, &digest);
        let unread = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
        let bytes = read(&file).map_err(|e| unread(&file, e))?;
        if horizon_release_sign::sha256_hex(&bytes) != digest {
            return Err(format!("{} isn't the copy taken", file.display()));
        }
        let signature = read(&sig).map_err(|e| unread(&sig, e))?;
        if !signed(&bytes, &String::from_utf8_lossy(&signature), keys) {
            return Err(format!(
                "{} isn't signed by a mirror key this launcher knows",
                file.display()
            ));
        }
        let catalog = parse(&bytes, floor)?;
        if catalog.seq != seq {
            return Err(format!("{} isn't seq {seq}", file.display()));
        }
        Ok(Loaded::taken(catalog, base, digest))
    };
    let damaged = |why| Binding::Unavailable { damaged: true, why };
    let unavailable = |why| Binding::Unavailable {
        damaged: false,
        why,
    };
    let mut mark = match read_mark(dir) {
        Ok(mark) => mark,
        Err(bad) => return damaged(bad),
    };
    // Another launcher's commit may replace the generation read and delete its copy meanwhile:
    // then the new one is read. A few tries, so commits in a row can't hold a reader forever; a
    // reader they outlast has none it can use, never none committed.
    for _ in 0..4 {
        let Some(at) = mark else {
            return Binding::Unbound;
        };
        let why = match kept(at.clone()) {
            Ok(loaded) => return Binding::Bound(Arc::new(loaded)),
            Err(why) => why,
        };
        let now = match read_mark(dir) {
            Ok(now) => now,
            Err(bad) => return damaged(bad),
        };
        if now.as_ref() == Some(&at) {
            return unavailable(format!(
                "Horizon's mirror catalog seq {} that this launcher took last can't be read now \
                 ({why}).",
                at.0
            ));
        }
        mark = now;
    }
    unavailable(
        "Horizon's mirror catalog that this launcher took last kept changing while it was read."
            .into(),
    )
}

/// Commits a catalog taken, under the folder's lock, which it must get: its copy and signature are
/// written first, then its [`Mark`] is moved into place, which is the commit. Checked again under
/// the lock against what another launcher may have committed meanwhile. Any failure leaves the
/// last commit as it was, and the catalog is not used. The catalog committed already has its copy
/// and signature written again, and its record left as it is.
fn commit(
    dir: &Path,
    bytes: &[u8],
    signature: &str,
    mark: &Mark,
    put: &Put,
    gate: &dyn Fn() -> Gate,
) -> Result<(), String> {
    let not_kept = |why: String| {
        format!(
            "Horizon's mirror catalog seq {} was not taken: it couldn't be kept ({why}).",
            mark.0
        )
    };
    let _lock = lock(dir).map_err(not_kept)?;
    // Only what is remembered: GitHub is never asked while the lock is held.
    if gate() != Gate::Hidden {
        return Err(not_kept("GitHub no longer hides Horizon".into()));
    }
    let committed = read_mark(dir)?;
    admissible(mark, committed.as_ref())?;
    let (file, sig) = generation(dir, &mark.1);
    let put = |path: &Path, data: &[u8]| {
        put(path, data).map_err(|e| not_kept(format!("{}: {e}", path.display())))
    };
    put(&sig, signature.as_bytes())?;
    put(&file, bytes)?;
    if committed.as_ref() == Some(mark) {
        return Ok(());
    }
    put(
        &dir.join(COMMITTED),
        format!("{} {}\n", mark.0, mark.1).as_bytes(),
    )?;
    // Earlier copies are done with.
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let named = entry.file_name().to_string_lossy().starts_with("catalog-");
        if named && path != file && path != sig {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

/// Writes `data` to `path` whole and durably: beside it, synced, then moved into place.
fn write_durable(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let part = path.with_file_name(format!(".{name}.part"));
    let mut file = std::fs::File::create(&part)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&part, path)?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Whether `catalog` is still the commit on disk: an operation that pinned it asks before it
/// publishes or selects what it made, and follows a newer commit instead. A record that can't be
/// read is no longer it.
pub(crate) fn still_committed(catalog: &Loaded) -> bool {
    committed_now().is_ok_and(|now| now == Some(catalog.mark()))
}

#[cfg(not(test))]
fn committed_now() -> Result<Option<Mark>, String> {
    read_mark(&store())
}

/// In a test, the catalog it put in use is the one committed.
#[cfg(test)]
fn committed_now() -> Result<Option<Mark>, String> {
    Ok(in_test().bound().map(|loaded| loaded.mark()))
}

/// The folder name of the catalog commit whose bytes have the SHA-256 `digest`: what a build of
/// ours makes from it is kept under `native/c/<this>/`, and a later commit names another.
pub(crate) fn generation_name(digest: &str) -> String {
    digest.get(..12).unwrap_or("0").to_owned()
}

/// [`generation_name`] of the catalog committed now, when the record of one can be read.
pub(crate) fn committed_generation() -> Option<String> {
    let (_, digest) = committed_now().ok()??;
    Some(generation_name(&digest))
}

/// The SHA-256 the catalog in use gives `name` of the listed release `tag`: the digest a game
/// build, its SDK or the mixins tool is checked against instead of a release signature. Only for a
/// tag of the catalog's own, never a built-in or official one.
pub(crate) fn digest(tag: &str, name: &str) -> Option<String> {
    binding().bound()?.file(tag, name).map(|l| l.sha256)
}

/// The release file at `url` (GitHub's address, `…/releases/download/<tag>/<name>`) when the
/// catalog in use lists it ([`release_file_from`]).
pub(crate) fn release_file(url: &str) -> Result<Option<release_mirror::Fetched>, String> {
    match binding().bound() {
        Some(catalog) => release_file_from(&catalog, url),
        None => Ok(None),
    }
}

/// The release file at `url` when `catalog` lists it, read from its first base that has it:
/// bounded to its listed size and refused at its end unless its SHA-256 holds. Ok(None): not
/// listed, or no base has it.
pub(crate) fn release_file_from(
    catalog: &Loaded,
    url: &str,
) -> Result<Option<release_mirror::Fetched>, String> {
    let Some(rest) = url.strip_prefix(&format!(
        "{}/{}/releases/download/",
        horizon_addresses::GITHUB,
        crate::backend::REPO
    )) else {
        return Ok(None);
    };
    let Some((tag, name)) = rest.split_once('/') else {
        return Ok(None);
    };
    match catalog.file(tag, name) {
        Some(located) => read_located(&located),
        None => Ok(None),
    }
}

/// `url`'s copy when the catalog in use lists it ([`object_copy_from`]), Ok(None) when it doesn't
/// or none binds; Err while one is committed but unavailable: the built-in one is not the
/// fallback.
pub(crate) fn object_copy(url: &str) -> Result<Option<Vec<u8>>, String> {
    object_copy_by(&binding(), url)
}

/// [`object_copy`] by the binding `catalog`, taken once for a whole operation.
pub(crate) fn object_copy_by(catalog: &Binding, url: &str) -> Result<Option<Vec<u8>>, String> {
    match catalog {
        Binding::Unbound => Ok(None),
        Binding::Bound(catalog) => object_copy_from(catalog, url),
        Binding::Unavailable { why, .. } => Err(why.clone()),
    }
}

/// `url`'s copy when `catalog` lists it (Ok(Some)), read whole and checked; Ok(None) when it
/// doesn't. A listed copy that can't be read is an error.
pub(crate) fn object_copy_from(catalog: &Loaded, url: &str) -> Result<Option<Vec<u8>>, String> {
    let Some(located) = catalog.object(url) else {
        return Ok(None);
    };
    let mut file = read_located(&located)?.ok_or_else(|| {
        format!(
            "{} answered 404",
            located.addresses.first().map_or(url, String::as_str)
        )
    })?;
    let mut bytes = Vec::new();
    file.reader
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Download interrupted: {e}"))?;
    Ok(Some(bytes))
}

/// A listed file from the first of its addresses that answers: the next is asked only when one
/// answers 404 or can't be reached.
pub(crate) fn read_located(located: &Located) -> Result<Option<release_mirror::Fetched>, String> {
    read_located_with(release_mirror::gate(), located, &|url| {
        release_mirror::get(url)
            .map(|r| r.map(|r| Box::new(r.into_reader()) as Box<dyn Read + Send>))
    })
}

/// Whether the mirror may be fetched from at `gate`: only while GitHub hides Horizon. What a catalog
/// binds while GitHub can't be asked is used from what is kept, never fetched.
pub(crate) fn fetches(gate: Gate) -> bool {
    gate == Gate::Hidden
}

/// One address read (None: 404).
pub(crate) type Open<'a> = dyn Fn(&str) -> Result<Option<Box<dyn Read + Send>>, String> + 'a;

/// [`read_located`] at the gate `gate`, each address read by `open`.
pub(crate) fn read_located_with(
    gate: Gate,
    located: &Located,
    open: &Open,
) -> Result<Option<release_mirror::Fetched>, String> {
    // Bound while GitHub can't be asked, but nothing new is fetched from the mirror then.
    if !fetches(gate) {
        return Ok(None);
    }
    let mut last = None;
    for at in &located.addresses {
        match open(at) {
            Ok(Some(reader)) => {
                return Ok(Some(release_mirror::Fetched {
                    reader: release_mirror::bound(reader, &located.sha256, located.size, at),
                    length: Some(located.size),
                }));
            }
            Ok(None) => {}
            Err(why) if why.starts_with("No connection") => last = Some(why),
            Err(why) => return Err(why),
        }
    }
    match last {
        Some(why) => Err(why),
        None => Ok(None),
    }
}

/// The mirror's answer to a read of Horizon's releases (`answer`, from its `releases.json`, by
/// `release_mirror::api_answer`) with the game builds `catalog` lists: added to the list, and a
/// build by its tag.
pub(crate) fn with_builds(
    url: &str,
    answer: crate::github::Answer,
    catalog: Option<&Loaded>,
) -> crate::github::Answer {
    use crate::github::Answer;
    let Some(catalog) = catalog else {
        return answer;
    };
    let path = url
        .strip_prefix(&format!(
            "{}/repos/{}/releases",
            crate::github::API,
            crate::backend::REPO
        ))
        .unwrap_or_default();
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    if let Some(tag) = path.strip_prefix("/tags/") {
        return match catalog
            .release(tag)
            .and_then(|r| Some(build_json(r, r.build.as_ref()?)))
        {
            Some(build) => Answer::Fresh(build, None),
            None => answer,
        };
    }
    let first_page = !url.split_once('?').is_some_and(|(_, q)| {
        q.split('&')
            .any(|p| p.strip_prefix("page=").is_some_and(|n| n != "1"))
    });
    if !first_page {
        return answer;
    }
    // A list the mirror failed to give stays a failure: the catalog's builds alone would read as
    // every built-in release withdrawn.
    let Answer::Fresh(serde_json::Value::Array(mut list), _) = answer else {
        return answer;
    };
    list.extend(catalog.builds_json());
    Answer::Fresh(list.into(), None)
}

/// The release list `list` (GitHub's REST shape, from any source: GitHub, Kira's mirror, the
/// download mirror, a copy saved earlier) with the game builds of ours that `catalog` (the one in
/// use, verified) lists, as it lists them, and no other entry of that form: a tag of our builds'
/// form is never offered on any other answer's word.
pub(crate) fn offered(list: &serde_json::Value, catalog: Option<&Loaded>) -> serde_json::Value {
    let Some(entries) = list.as_array() else {
        return list.clone();
    };
    let mut out: Vec<serde_json::Value> = entries
        .iter()
        .filter(|r| !r["tag_name"].as_str().is_some_and(is_build_tag))
        .cloned()
        .collect();
    out.extend(catalog.map(Loaded::builds_json).unwrap_or_default());
    out.into()
}

/// `release` (GitHub's REST shape, from a copy saved earlier) as the catalog in use lists it now:
/// one of its game builds, by its tag, as it is listed now; else None.
pub(crate) fn listed(
    release: &serde_json::Value,
    catalog: Option<&Loaded>,
) -> Option<serde_json::Value> {
    let tag = release["tag_name"].as_str()?;
    let r = catalog?.release(tag)?;
    Some(build_json(r, r.build.as_ref()?))
}

/// What [`status`] says of the gate, first. While GitHub can't be asked, the catalog committed
/// last binds still, so it is shown after this line; once GitHub shows Horizon, none is.
fn gate_line(gate: Gate) -> &'static str {
    match gate {
        Gate::Hidden => "gate: open (GitHub hides Horizon)",
        Gate::Unknown => {
            "gate: unknown (GitHub can't be asked right now): the catalog taken last still binds, \
             and nothing new is fetched from the mirror"
        }
        Gate::Visible => "The mirror's gate is shut (GitHub shows Horizon): no catalog is used.",
    }
}

/// What `horizon-launcher mirror-catalog` prints: the catalog in use, or why there is none.
pub fn status() -> String {
    let Some(base) = release_mirror::base() else {
        return release_mirror::base_refused()
            .unwrap_or_else(|| "Horizon's download mirror is turned off.".into());
    };
    let gate = release_mirror::gate();
    if gate == Gate::Visible {
        return gate_line(gate).into();
    }
    let loaded = binding();
    let kept = match read_mark(&store()) {
        Ok(mark) => mark.map_or(0, |(seq, _)| seq).to_string(),
        Err(_) => "unreadable".into(),
    };
    let mut out = format!("{}\nmirror: {base}\nkept seq: {kept}\n", gate_line(gate));
    match &loaded {
        Binding::Bound(loaded) => {
            let c = &loaded.catalog;
            out += &format!("catalog seq {} issued {}\n", c.seq, c.issued_at);
            out += &format!("bases: {}\n", loaded.bases.join(" "));
            for r in &c.releases {
                out += &format!("release {} ({} files)\n", r.tag, r.files.len());
            }
            out += &format!("objects: {}\n", c.objects.len());
        }
        Binding::Unbound => out += "no catalog: the built-in table alone\n",
        Binding::Unavailable { why, .. } => out += &format!("unavailable: {why}\n"),
    }
    if let Some(why) = refused() {
        out += &format!("refused: {why}\n");
    }
    out
}

/// A staged catalog checked as this launcher would take it, for `horizon-launcher mirror-catalog
/// --verify`: signed by a key it knows, its rules against the built-in floor, its seq above
/// `above`, and each file it lists that the stage folder holds exactly the listed bytes. Files listed
/// but not staged are counted, not checked: whether they were published before is the signer's record's
/// to say (`tools/mirror/verify_catalog.py --state`).
pub fn verify_staged(file: &Path, above: u64) -> Result<String, String> {
    let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let signature = std::fs::read_to_string(file.with_file_name(SIGNATURE)).unwrap_or_default();
    if !signed(&bytes, &signature, &crate::mirror_update::keys()) {
        return Err("not signed by a mirror key this launcher knows".into());
    }
    let catalog = parse(&bytes, &Floor::built_in())?;
    if catalog.seq <= above {
        return Err(format!("seq {} is not above {above}", catalog.seq));
    }
    let stage = file.parent().unwrap_or(Path::new("."));
    let (mut checked, mut unstaged) = (0, 0);
    let listed = catalog
        .releases
        .iter()
        .flat_map(|r| r.files.iter().map(|f| (&f.path, f.size, &f.sha256)))
        .chain(catalog.objects.iter().map(|o| (&o.path, o.size, &o.sha256)));
    for (path, size, sha256) in listed {
        let local = stage.join(path);
        if !local.is_file() {
            unstaged += 1;
            continue;
        }
        let held = std::fs::metadata(&local).map(|m| m.len()).ok() == Some(size)
            && crate::backend::file_sha256(&local).ok().as_deref() == Some(sha256.as_str());
        if !held {
            return Err(format!("{path}: not the listed bytes"));
        }
        checked += 1;
    }
    Ok(format!(
        "catalog seq {} holds: signed, its rules hold, {} releases, {} objects, {checked} staged \
         files checked, {unstaged} listed but not staged\n",
        catalog.seq,
        catalog.releases.len(),
        catalog.objects.len()
    ))
}

#[cfg(test)]
#[path = "mirror_catalog_tests.rs"]
mod tests;
