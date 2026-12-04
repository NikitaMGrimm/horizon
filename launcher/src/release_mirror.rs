//! Horizon's download mirror (`dl.playhorizon.dev`, [`BASE`]): Horizon's releases as static files,
//! laid out as GitHub's downloads are (`<tag>/<file>`), and `releases.json`, the release list in
//! GitHub's REST shape. GitHub has hidden the horizon-rust organisation from signed-out visitors
//! since 2026-11-24, so its API and its release downloads answer 404 to every launcher.
//!
//! The mirror is asked only while GitHub hides Horizon's repository ([`repo_hidden`]: its page
//! answers 404, which the page of a repository GitHub shows never does). While GitHub shows it,
//! GitHub's answer is the only one: a release or a file it no longer has stays gone, whatever the
//! mirror still holds.
//!
//! The mirror serves only the releases in [`RELEASES`], an exact list built into the launcher with
//! each release's checksums file and signature: the release list and a release by its tag
//! (`github::json_with_sources`) show no other, and every byte read from the mirror is one of a
//! listed release's files as those built-in checksums give it ([`signed_file`]), whatever source
//! gave the checksums the caller checks against. So whatever reads it, the mirror can present only
//! the builds GitHub had when this launcher was built: not an older one, not a newer one, not
//! another build under a listed tag, nor a file of one mixed into another.
//! `HORIZON_RELEASE_MIRROR` ([`BASE_VAR`]) replaces the base; an empty value turns the mirror off,
//! and a value that isn't an http or https address is refused, with no mirror used ([`base`]).
//!
//! The registry and the native builds' sources are mirrored too, frozen when this launcher was
//! built ([`FROZEN`]): an address GitHub answers 404 for is read from the mirror only when the
//! table lists it, and used only when it is exactly the listed bytes ([`frozen_copy`]).
use crate::backend::REPO;
use crate::github::Answer;
use std::io::Read;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

pub const BASE: &str = horizon_addresses::DOWNLOAD_MIRROR;
pub const BASE_VAR: &str = "HORIZON_RELEASE_MIRROR";

/// A release the mirror may serve: its tag, the identity its signature is for (a Nightly's version
/// `nightly-<date>-<commit>`, as its title names it; any other release's tag), its `SHA256SUMS`
/// and the signature the launcher reads for it (name and bytes), and when GitHub published it (the
/// mirror's own time is never read).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Listed<'a> {
    pub tag: &'a str,
    pub identity: &'a str,
    pub sums: &'a [u8],
    pub signature: (&'a str, &'a [u8]),
    pub published: &'a str,
}

macro_rules! pinned {
    ($tag:literal, $file:literal) => {
        include_bytes!(concat!("../release-mirror/", $tag, "/", $file)).as_slice()
    };
}

/// The only releases this launcher takes from the mirror: the current Nightly, the last game
/// release and the Nightly's mod SDK when GitHub hid the organisation, with GitHub's own
/// `SHA256SUMS` and signature of each (`launcher/release-mirror/`, downloaded 2026-12-02). Launcher
/// releases aren't listed: this build never updates itself from the mirror. A later mirror build
/// carries a new list.
pub(crate) const RELEASES: &[Listed<'static>] = &[
    Listed {
        tag: "nightly",
        identity: "nightly-2026-11-22-f1bb66f",
        sums: pinned!("nightly", "SHA256SUMS"),
        signature: (
            horizon_release_sign::SIGNATURE_V2,
            pinned!("nightly", "SHA256SUMS.v2.sig"),
        ),
        published: "2026-11-22T21:01:10Z",
    },
    Listed {
        tag: "v0.2.97",
        identity: "v0.2.97",
        sums: pinned!("v0.2.97", "SHA256SUMS"),
        signature: (
            horizon_release_sign::SIGNATURE,
            pinned!("v0.2.97", "SHA256SUMS.sig"),
        ),
        published: "2026-10-28T20:57:32Z",
    },
    Listed {
        tag: "sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7",
        identity: "sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7",
        sums: pinned!("sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7", "SHA256SUMS"),
        signature: (
            horizon_release_sign::SIGNATURE,
            pinned!(
                "sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7",
                "SHA256SUMS.sig"
            ),
        ),
        published: "2026-11-22T20:59:03Z",
    },
];

/// What a file of a listed release must be when the mirror serves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pin<'a> {
    /// Exactly these bytes: the release's checksums or its signature.
    Bytes(&'a [u8]),
    /// Bytes with this SHA-256: any other file, as the built-in checksums list it.
    Sha256(String),
}

/// What `file` of release `entry` must be, from the built-in copies; None for a file the release
/// doesn't have, which is never read from the mirror. An SDK's slices are listed in its
/// `SHA256SUMS` with the SHA-256s its `sdk.json` gives them, so they are bound there too.
pub(crate) fn pin<'a>(entry: &Listed<'a>, file: &str) -> Option<Pin<'a>> {
    if file == horizon_release_sign::SUMS {
        return Some(Pin::Bytes(entry.sums));
    }
    if file == entry.signature.0 {
        return Some(Pin::Bytes(entry.signature.1));
    }
    let sums = horizon_release_sign::parse_sums(std::str::from_utf8(entry.sums).ok()?).ok()?;
    sums.into_iter()
        .find(|(name, _)| name == file)
        .map(|(_, sha256)| Pin::Sha256(sha256))
}

/// The releases a saved answer of the mirror holds that are still on [`RELEASES`], as
/// [`api_answer`] would give them now: a saved list keeps those, a saved release by tag is None
/// when it isn't one of them. A copy saved by another build, with another list, offers no more.
/// The signed mirror catalog's game builds ([`crate::mirror_catalog`]) stay only while the catalog
/// in use lists them, as it lists them now.
pub(crate) fn still_listed(body: serde_json::Value) -> Option<serde_json::Value> {
    let catalog = crate::mirror_catalog::binding().bound();
    let listed = |r: &serde_json::Value| {
        as_listed(r, RELEASES).or_else(|| crate::mirror_catalog::listed(r, catalog.as_deref()))
    };
    match body {
        serde_json::Value::Array(list) => {
            Some(list.iter().filter_map(listed).collect::<Vec<_>>().into())
        }
        release => listed(&release),
    }
}

fn listed_as<'l>(listed: &'l [Listed<'l>], tag: &str) -> Option<&'l Listed<'l>> {
    listed.iter().find(|l| l.tag == tag)
}

/// `release` (GitHub's REST shape) as the mirror may show it: when it is on `listed` and its title
/// names the listed build, with the listed publication time; else None.
fn as_listed(release: &serde_json::Value, listed: &[Listed]) -> Option<serde_json::Value> {
    let tag = release["tag_name"].as_str()?;
    let entry = listed_as(listed, tag)?;
    let identity = match horizon_release_sign::Channel::of(tag) {
        Some(channel) => {
            horizon_release_sign::build_title_version(channel, release["name"].as_str()?)?
        }
        None => tag.to_owned(),
    };
    (identity == entry.identity).then(|| {
        let mut release = release.clone();
        release["published_at"] = entry.published.into();
        release
    })
}
/// How long "GitHub hides the repository" is believed: briefly, so that the mirror stops answering
/// soon after GitHub shows the repository again (a release deleted there stays gone).
const HIDDEN_FOR: Duration = Duration::from_secs(30);
/// How long "GitHub shows the repository" is believed: as long as a saved GitHub answer.
const SHOWN_FOR: Duration = Duration::from_secs(crate::github::FRESH_SECS);

/// The mirror's base, without a trailing `/`; None when [`BASE_VAR`] turns it off (empty) or is
/// refused ([`base_refused`]). Then nothing is asked of any mirror, not even the other bases a
/// catalog kept on disk names.
pub fn base() -> Option<String> {
    match base_of(std::env::var_os(BASE_VAR)) {
        Ok(base) => base,
        Err(refused) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| eprintln!("{refused}"));
            None
        }
    }
}

/// Why [`BASE_VAR`] is not used, when it names no address the launcher can read from.
pub fn base_refused() -> Option<String> {
    base_of(std::env::var_os(BASE_VAR)).err()
}

/// [`base`] for the variable's value (None: unset, the built-in base), as [`address_of`] takes it.
pub(crate) fn base_of(value: Option<std::ffi::OsString>) -> Result<Option<String>, String> {
    address_of(BASE_VAR, BASE, "Horizon's download mirror", value)
}

/// The address the environment variable `var` gives a mirror: `default` when unset, None (the
/// mirror off) when empty. Anything but Unicode text naming an http or https address with a host
/// and no query or fragment is refused, with a message naming `var` and its value: then `what` is
/// not used at all, never read from another address instead.
pub(crate) fn address_of(
    var: &str,
    default: &str,
    what: &str,
    value: Option<std::ffi::OsString>,
) -> Result<Option<String>, String> {
    let refused = |value: &str, problem: &str| {
        format!(
            "{var} is set to \"{value}\", which Horizon's launcher can't read from ({problem}), \
             so {what} is not used. Set it to the mirror's http or https address, or leave it \
             empty to turn the mirror off."
        )
    };
    let value = match value.map(std::ffi::OsString::into_string) {
        None => default.to_owned(),
        Some(Ok(value)) => value,
        Some(Err(raw)) => return Err(refused(&raw.to_string_lossy(), "it isn't Unicode text")),
    };
    let base = value.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(None);
    }
    if base.contains(['?', '#']) {
        return Err(refused(base, "it has a query or a fragment"));
    }
    static PARSER: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    let parsed = PARSER
        .get_or_init(|| ureq::AgentBuilder::new().build())
        .get(&format!("{base}/"))
        .request_url();
    let problem = match parsed {
        Ok(url) if !matches!(url.scheme(), "http" | "https") => {
            "it isn't an http or https address".to_owned()
        }
        Ok(url) if url.host().is_empty() => "it names no host".to_owned(),
        Ok(_) => return Ok(Some(base.to_owned())),
        Err(e) => e.to_string(),
    };
    Err(refused(base, &problem))
}

/// Whether GitHub hides Horizon's repository now: its page answers 404. "Hidden" is believed for
/// [`HIDDEN_FOR`], "shown" for [`SHOWN_FOR`]. No connection, or any other failure, is "not hidden"
/// and is asked again next time.
pub fn repo_hidden() -> bool {
    HIDDEN
        .ask(Instant::now(), false, probe_hidden)
        .unwrap_or(false)
}

/// [`repo_hidden`] asked now, whatever is remembered (and remembered from now on).
pub fn repo_hidden_now() -> bool {
    HIDDEN
        .ask(Instant::now(), true, probe_hidden)
        .unwrap_or(false)
}

/// [`repo_hidden`] with "couldn't tell" kept apart: Some(hidden) when GitHub answered (now, or
/// within what is remembered), None when it couldn't be asked.
pub fn repo_hidden_known() -> Option<bool> {
    HIDDEN.ask(Instant::now(), false, probe_hidden)
}

/// What is remembered of [`repo_hidden`], without asking: None when nothing is believed now.
pub fn repo_hidden_remembered() -> Option<bool> {
    HIDDEN.believed(Instant::now())
}

/// What is believed of GitHub's answer ([`repo_hidden`]), and when it was asked.
pub(crate) struct Visibility {
    /// Held only to look or to store, never across a probe: [`Visibility::believed`] (the moment
    /// before the game starts) never waits on the network.
    known: Mutex<Option<(Instant, bool)>>,
    /// Held across a probe, so one thread asks GitHub while the others wait for its answer.
    probing: Mutex<()>,
}

static HIDDEN: Visibility = Visibility::new();

impl Visibility {
    pub(crate) const fn new() -> Self {
        Self {
            known: Mutex::new(None),
            probing: Mutex::new(()),
        }
    }

    /// What is believed at `now`, never asking.
    pub(crate) fn believed(&self, now: Instant) -> Option<bool> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        remembered_known(&mut known, now, || None)
    }

    /// What is believed at `now`, else (or with `fresh`, whatever is believed) what `probe` finds.
    /// What was believed stays until the probe answers; one that can't tell forgets it.
    pub(crate) fn ask(
        &self,
        now: Instant,
        fresh: bool,
        probe: impl FnOnce() -> Option<bool>,
    ) -> Option<bool> {
        if !fresh {
            if let Some(hidden) = self.believed(now) {
                return Some(hidden);
            }
        }
        let _probing = self.probing.lock().unwrap_or_else(PoisonError::into_inner);
        // Asked by another thread while this one waited.
        if !fresh {
            if let Some(hidden) = self.believed(now) {
                return Some(hidden);
            }
        }
        let hidden = probe();
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        *known = hidden.map(|hidden| (now, hidden));
        hidden
    }
}

/// The gate: whether Horizon's download mirror stands in for GitHub now. Every use of the mirror
/// asks here (the release list and files, the frozen copies, the catalog, the registry index,
/// mirror launcher updates), so this is the one place the rule lives. Today it is open only while
/// GitHub hides Horizon's repository ([`repo_hidden`]). After a move off GitHub,
/// [`MIRROR_PRIMARY`] opens it for good, every one of those paths with it. Whether the mirror is
/// turned on at all is [`base`].
const MIRROR_PRIMARY: bool = false;

/// The gate in its three states. Every decision about what the signed mirror catalog binds takes
/// this, never a yes or no: GitHub not answering is not GitHub showing Horizon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// GitHub hides Horizon (or the mirror is primary): the mirror stands in, and only now may
    /// anything new be fetched from it.
    Hidden,
    /// GitHub couldn't be asked: what a catalog committed binds stays bound, from what is kept,
    /// and nothing new is fetched from the mirror.
    Unknown,
    /// GitHub shows Horizon: no catalog binds anything.
    Visible,
}

impl Gate {
    /// From "GitHub hides Horizon": Some(hidden), None when it couldn't be told.
    pub(crate) fn of(hidden: Option<bool>) -> Self {
        match hidden {
            _ if MIRROR_PRIMARY => Self::Hidden,
            Some(true) => Self::Hidden,
            Some(false) => Self::Visible,
            None => Self::Unknown,
        }
    }

    /// As "GitHub hides Horizon": Some(hidden), None when it couldn't be told.
    pub(crate) fn known(self) -> Option<bool> {
        match self {
            Self::Hidden => Some(true),
            Self::Visible => Some(false),
            Self::Unknown => None,
        }
    }
}

/// The gate, by what is believed or asked now ([`repo_hidden_known`]).
pub(crate) fn gate() -> Gate {
    Gate::of(repo_hidden_known())
}

/// The gate as remembered, without asking ([`repo_hidden_remembered`]).
pub(crate) fn gate_held() -> Gate {
    Gate::of(repo_hidden_remembered())
}

/// Whether the mirror may be fetched from now: [`Gate::Hidden`] alone.
pub fn gate_open() -> bool {
    gate() == Gate::Hidden
}

/// [`gate_open`], GitHub asked now ([`repo_hidden_now`]).
pub fn gate_open_now() -> bool {
    MIRROR_PRIMARY || repo_hidden_now()
}

fn probe_hidden() -> Option<bool> {
    let url = format!("{}/{REPO}", horizon_addresses::GITHUB);
    // The web page, not the API: it doesn't spend the API's 60 anonymous calls an hour.
    match crate::backend::agent(&url).head(&url).call() {
        Ok(_) => Some(false),
        Err(ureq::Error::Status(404, _)) => Some(true),
        Err(_) => None,
    }
}

/// [`repo_hidden`]'s answer at `now`: what `known` holds while it is believed, else what `probe`
/// finds (None: it couldn't tell, "not hidden", not kept).
#[cfg(test)]
pub(crate) fn remembered(
    known: &mut Option<(Instant, bool)>,
    now: Instant,
    probe: impl FnOnce() -> Option<bool>,
) -> bool {
    remembered_known(known, now, probe).unwrap_or(false)
}

/// [`remembered`] with "couldn't tell" as None.
fn remembered_known(
    known: &mut Option<(Instant, bool)>,
    now: Instant,
    probe: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    if let Some((at, hidden)) = *known {
        let believed = if hidden { HIDDEN_FOR } else { SHOWN_FOR };
        if now.saturating_duration_since(at) < believed {
            return Some(hidden);
        }
    }
    let hidden = probe()?;
    *known = Some((now, hidden));
    Some(hidden)
}

/// The mirror's address for `url` when it is a file of a release on `listed`
/// (`https://github.com/<REPO>/releases/download/<tag>/<file>`), with that release and the file's
/// name; else None.
fn mapped<'u, 'l>(
    url: &'u str,
    base: &str,
    listed: &'l [Listed<'l>],
) -> Option<(String, &'l Listed<'l>, &'u str)> {
    let rest = url.strip_prefix(&format!(
        "{}/{REPO}/releases/download/",
        horizon_addresses::GITHUB
    ))?;
    let (tag, file) = rest.split_once('/')?;
    let entry = listed_as(listed, tag).filter(|_| !file.is_empty())?;
    Some((format!("{base}/{rest}"), entry, file))
}

/// The mirror's address for `url` when it is a file of a release on `listed`, else None.
#[cfg(test)]
pub(crate) fn file_url(url: &str, base: &str, listed: &[Listed]) -> Option<String> {
    mapped(url, base, listed).map(|(mirrored, ..)| mirrored)
}

/// A file of Horizon's releases as it is read: its bytes, and its length when the server says.
pub(crate) struct Fetched {
    pub reader: Box<dyn Read + Send>,
    pub length: Option<u64>,
}

impl Fetched {
    pub(crate) fn of(response: ureq::Response) -> Self {
        let length = response
            .header("Content-Length")
            .and_then(|n| n.parse().ok());
        Self {
            reader: Box::new(response.into_reader()),
            length,
        }
    }
}

/// A file the mirror served, as its caller reads it.
pub(crate) trait Body: Sized {
    /// The file bound to `pin`: what the caller reads is refused unless it is exactly that.
    fn bound(self, pin: Pin, url: &str) -> Result<Self, String>;
}

impl Body for Vec<u8> {
    fn bound(self, pin: Pin, url: &str) -> Result<Self, String> {
        let holds = match pin {
            Pin::Bytes(bytes) => self == bytes,
            Pin::Sha256(sha256) => horizon_release_sign::sha256_hex(&self) == sha256,
        };
        holds.then_some(self).ok_or_else(|| refused(url))
    }
}

impl Body for Fetched {
    fn bound(self, pin: Pin, url: &str) -> Result<Self, String> {
        match pin {
            // Small: read whole and compared before the caller sees a byte.
            Pin::Bytes(expected) => {
                let mut bytes = Vec::new();
                self.reader
                    .take(expected.len() as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| format!("Download interrupted: {e}"))?;
                let bytes = bytes.bound(Pin::Bytes(expected), url)?;
                Ok(Self {
                    length: Some(bytes.len() as u64),
                    reader: Box::new(std::io::Cursor::new(bytes)),
                })
            }
            // An archive or a slice: hashed as it is read, and its end is an error unless the
            // SHA-256 holds. Every reader here reads to the end, or refuses a file longer than it
            // expects.
            Pin::Sha256(expected) => Ok(Self {
                length: self.length,
                reader: Box::new(BoundReader {
                    inner: Box::new(AtMost::new(self.reader, MAX_FILE, url)),
                    hash: Some(horizon_release_sign::Sha256::default()),
                    expected,
                    url: url.to_owned(),
                    held: false,
                }),
            }),
        }
    }
}

/// `reader` bound to `size` bytes and `sha256`: a read past the size is an error, and so is the end
/// unless the SHA-256 holds (a file the signed mirror catalog lists, `crate::mirror_catalog`).
pub(crate) fn bound(
    reader: Box<dyn Read + Send>,
    sha256: &str,
    size: u64,
    url: &str,
) -> Box<dyn Read + Send> {
    Box::new(BoundReader {
        inner: Box::new(AtMost::new(reader, size, url)),
        hash: Some(horizon_release_sign::Sha256::default()),
        expected: sha256.to_owned(),
        url: url.to_owned(),
        held: false,
    })
}

/// [`Fetched`]'s reader bound to a SHA-256: the end of the file is an error unless it holds.
struct BoundReader {
    inner: Box<dyn Read + Send>,
    /// Taken at the end, when it is compared.
    hash: Option<horizon_release_sign::Sha256>,
    expected: String,
    url: String,
    /// The end was reached and the SHA-256 held: later reads are the end again.
    held: bool,
}

impl Read for BoundReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.held {
            return Ok(0);
        }
        let Some(hash) = self.hash.as_mut() else {
            return Err(std::io::Error::other(refused(&self.url)));
        };
        let n = self.inner.read(buf)?;
        if n > 0 {
            hash.update(&buf[..n]);
            return Ok(n);
        }
        self.held = self.hash.take().map(|h| h.hex()).as_deref() == Some(self.expected.as_str());
        match self.held {
            true => Ok(0),
            false => Err(std::io::Error::other(refused(&self.url))),
        }
    }
}

/// The most the mirror may send for one file: its largest today is the SDK engine archive (185 MB),
/// a launcher archive is under 85 MB. A file is hashed only once it has all arrived, so without a
/// bound a mirror could fill the disk with a body that never ends.
pub(crate) const MAX_FILE: u64 = 512 * 1024 * 1024;

/// `inner`, refused as soon as it goes past `limit` bytes: a read that would return more is an
/// error, and nothing past the limit is handed on.
pub(crate) struct AtMost<R> {
    inner: R,
    left: u64,
    limit: u64,
    url: String,
}

impl<R: Read> AtMost<R> {
    pub(crate) fn new(inner: R, limit: u64, url: &str) -> Self {
        Self {
            inner,
            left: limit,
            limit,
            url: url.to_owned(),
        }
    }
}

impl<R: Read> Read for AtMost<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // At the limit, one more byte means the file is longer than it may be.
        let room = usize::try_from(self.left)
            .unwrap_or(usize::MAX)
            .clamp(1, buf.len());
        let n = self.inner.read(&mut buf[..room])?;
        if n as u64 > self.left {
            return Err(std::io::Error::other(too_long(&self.url, self.limit)));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

pub(crate) fn too_long(url: &str, limit: u64) -> String {
    format!(
        "{url} on Horizon's download mirror is longer than {limit} bytes, so nothing from it was \
         installed."
    )
}

fn refused(url: &str) -> String {
    crate::i18n::trf(
        "{url} is not that file of the build this launcher knows by its tag, so nothing from \
         Horizon's download mirror was installed.",
        &[("url", url)],
    )
}

/// A file of Horizon's releases that the caller checks against the built-in release keys before it
/// uses it: GitHub's (`github`), else, only while GitHub hides the repository (`hidden`) and only
/// for a file of a release on `listed` ([`pin`]), the mirror's (`mirror`), bound to what the
/// built-in copies say it is. Each fetches one address (None: it answered 404). Any other URL is
/// GitHub's answer alone.
pub(crate) fn signed_file<T: Body>(
    url: &str,
    base: Option<&str>,
    listed: &[Listed],
    github: impl FnOnce(&str) -> Result<Option<T>, String>,
    mirror: impl FnOnce(&str) -> Result<Option<T>, String>,
    hidden: impl FnOnce() -> bool,
) -> Result<Option<T>, String> {
    if let Some(found) = github(url)? {
        return Ok(Some(found));
    }
    let Some((mirrored, entry, file)) = base.and_then(|base| mapped(url, base, listed)) else {
        return Ok(None);
    };
    let Some(pin) = pin(entry, file) else {
        return Ok(None);
    };
    if !hidden() {
        return Ok(None);
    }
    mirror(&mirrored)?
        .map(|body| body.bound(pin, &mirrored))
        .transpose()
}

/// The agent a mirror address is fetched with: [`crate::backend::agent`]'s, following no redirect.
/// R2 never redirects, so a redirect would be the mirror pointing the launcher at another address
/// (this computer, its network); it is refused ([`redirected`]).
pub(crate) fn agent(url: &str) -> ureq::Agent {
    crate::backend::agent_builder(url).redirects(0).build()
}

/// The mirror's file at `url` (None: it answered 404). No token is ever sent to it. Each attempt,
/// the first and every retry, goes out only while GitHub hides Horizon (R1): a request that follows
/// another (a catalog's signature after its body, the next address of an object) asks again.
pub(crate) fn get(url: &str) -> Result<Option<ureq::Response>, String> {
    let hidden = || crate::mirror_catalog::gate() == Gate::Hidden;
    let Some(answer) = crate::download_retry::get_while(&agent(url).get(url), &hidden) else {
        return Err(format!(
            "{url} was not asked: GitHub no longer hides Horizon, so its mirror isn't used"
        ));
    };
    match answer.map_err(|e| *e) {
        Ok(response) if (300..400).contains(&response.status()) => Err(redirected(url)),
        Ok(response) => Ok(Some(response)),
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(code, _)) => Err(format!("{url} answered {code}")),
        Err(ureq::Error::Transport(t)) => Err(format!("No connection: {t}")),
    }
}

/// Why a redirect from the mirror is refused.
pub(crate) fn redirected(url: &str) -> String {
    format!("{url} answered with a redirect, which Horizon's mirror never sends: refused")
}

/// The mirror's answer to a GitHub API read of Horizon's releases, from its `releases.json`
/// (`fetch` reads it) with only the releases on `listed` ([`as_listed`]): the list (`/releases`;
/// any page after the first is empty, since the file holds every release), or one release by its
/// tag (`/releases/tags/<tag>`, absent when that list doesn't have it). None for any other read:
/// the mirror has nothing for it.
pub(crate) fn api_answer(
    url: &str,
    base: &str,
    listed: &[Listed],
    fetch: impl Fn(&str) -> Answer,
) -> Option<Answer> {
    let path = url.strip_prefix(&format!("{}/repos/{REPO}/releases", crate::github::API))?;
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let tag = match path {
        "" => None,
        _ => Some(
            path.strip_prefix("/tags/")
                .filter(|t| !t.is_empty() && !t.contains('/'))?,
        ),
    };
    if tag.is_none()
        && query
            .split('&')
            .any(|p| p.strip_prefix("page=").is_some_and(|n| n != "1"))
    {
        return Some(Answer::Fresh(serde_json::json!([]), None));
    }
    let index = format!("{base}/releases.json");
    let list = match fetch(&index) {
        Answer::Fresh(list, _) if list.is_array() => list,
        Answer::Fresh(..) => return Some(Answer::Failed(format!("{index} is not a release list"))),
        // The list missing is the mirror failing, never "no releases".
        Answer::NotFound => return Some(Answer::Failed(format!("{index} answered 404"))),
        other => return Some(other),
    };
    let list: Vec<serde_json::Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| as_listed(r, listed))
        .collect();
    Some(match tag {
        None => Answer::Fresh(list.into(), None),
        Some(tag) => list
            .into_iter()
            .find(|r| r["tag_name"].as_str() == Some(tag))
            .map_or(Answer::NotFound, |r| Answer::Fresh(r, None)),
    })
}

/// Where a hidden repository's files are kept on the mirror: an address under `.0` is the object
/// `.1` + the rest of the address + `.2`. The registry's site (its index, icons and screenshots) and
/// its release files, and the source archives a native build downloads (horizon-mixins for the
/// tool, Horizon at the SDK's commit for patches).
pub(crate) const FROZEN_PLACES: &[(&str, &str, &str)] = &[
    (horizon_addresses::MOD_REGISTRY_SITE, "mods/pages/", ""),
    (
        horizon_platform::mod_package::index::FILE_HOST,
        "mods/releases/",
        "",
    ),
    (
        horizon_addresses::HORIZON_MIXINS_ARCHIVES,
        "source/horizon-mixins/",
        ".tar.gz",
    ),
    (
        horizon_addresses::HORIZON_ARCHIVES,
        "source/horizon/",
        ".tar.gz",
    ),
];

/// Every object of the hidden repositories the mirror may serve, frozen when this launcher was
/// built: `<sha256> <size> <key>` a line (`launcher/release-mirror/frozen.txt`). Nothing else under
/// [`FROZEN_PLACES`] is ever asked of the mirror.
pub(crate) const FROZEN: &str = include_str!("../release-mirror/frozen.txt");

/// One of [`FROZEN`]'s objects: its key on the mirror and what its bytes must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Frozen<'a> {
    pub key: &'a str,
    pub sha256: &'a str,
    pub size: u64,
}

/// The objects a table in [`FROZEN`]'s form lists; a line not in that form lists nothing.
pub(crate) fn frozen_table(table: &str) -> impl Iterator<Item = Frozen<'_>> {
    table.lines().filter_map(|line| {
        let mut parts = line.split(' ');
        let (sha256, size, key) = (parts.next()?, parts.next()?, parts.next()?);
        let plain = |s: &str| {
            !s.is_empty()
                && s.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
                && s.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/')
                })
        };
        (parts.next().is_none()
            && sha256.len() == 64
            && sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && plain(key))
        .then_some(())?;
        Some(Frozen {
            key,
            sha256,
            size: size.parse().ok()?,
        })
    })
}

/// The object `table` lists for `url`, by [`FROZEN_PLACES`]; None for any other address. The
/// registry's site names an icon with its SHA-256's start as `?v=` (to defeat stale caches): that
/// address is the object only when its SHA-256 starts so. No other query is ever one.
pub(crate) fn frozen_in<'t>(table: &'t str, url: &str) -> Option<Frozen<'t>> {
    let (url, version) = match url.split_once('?') {
        Some((url, query)) => (url, Some(query.strip_prefix("v=")?)),
        None => (url, None),
    };
    let key = FROZEN_PLACES.iter().find_map(|(place, key, suffix)| {
        let rest = url.strip_prefix(place)?;
        (!rest.is_empty() && !rest.contains('#')).then(|| format!("{key}{rest}{suffix}"))
    })?;
    frozen_table(table)
        .find(|f| f.key == key && version.is_none_or(|v| !v.is_empty() && f.sha256.starts_with(v)))
}

/// `url`'s frozen copy, for an address GitHub answered 404: only for an object `table` lists, only
/// while GitHub hides Horizon's repository (`hidden`, asked only for a listed one), and only when
/// the mirror's bytes (`mirror` fetches one address; None: 404) are exactly the listed size and
/// SHA-256. They are read whole and checked before the caller sees one, so an archive is never
/// unpacked, nor an index or an image read, from bytes that aren't the frozen ones. None: there is
/// no copy to use, and the caller's 404 stands.
pub(crate) fn frozen_copy_with(
    table: &str,
    url: &str,
    base: Option<&str>,
    hidden: impl FnOnce() -> bool,
    mirror: impl FnOnce(&str) -> Result<Option<Box<dyn Read + Send>>, String>,
) -> Result<Option<Vec<u8>>, String> {
    let (Some(frozen), Some(base)) = (frozen_in(table, url), base) else {
        return Ok(None);
    };
    if !hidden() {
        return Ok(None);
    }
    let at = format!("{base}/{}", frozen.key);
    let reader = mirror(&at)?.ok_or_else(|| format!("{at} answered 404"))?;
    let mut bytes = Vec::new();
    reader
        .take(frozen.size + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Download interrupted: {e}"))?;
    let holds = bytes.len() as u64 == frozen.size
        && horizon_release_sign::sha256_hex(&bytes) == frozen.sha256;
    holds.then_some(bytes).map(Some).ok_or_else(|| {
        crate::i18n::trf(
            "{url} is not the copy this launcher knows, so nothing from Horizon's download \
             mirror was used.",
            &[("url", &at)],
        )
    })
}

/// The SHA-256 `url`'s copy must have: the signed catalog's when it lists one
/// ([`crate::mirror_catalog`]), else the built-in table's. While a catalog is committed but
/// unavailable, only an address no catalog can change keeps its built-in SHA-256; any other has
/// none, so no copy of it is checked, nor used.
pub(crate) fn frozen_sha256(url: &str) -> Option<String> {
    frozen_sha256_by(crate::mirror_catalog::binding(), url)
}

/// [`frozen_sha256`] by the catalog already held, never asking the network.
pub(crate) fn frozen_sha256_held(url: &str) -> Option<String> {
    frozen_sha256_by(crate::mirror_catalog::held(), url)
}

fn frozen_sha256_by(catalog: crate::mirror_catalog::Binding, url: &str) -> Option<String> {
    use crate::mirror_catalog::Binding;
    let built_in = || frozen_in(FROZEN, url).map(|f| f.sha256.to_owned());
    match catalog {
        Binding::Unbound => built_in(),
        Binding::Bound(catalog) => catalog.object(url).map(|l| l.sha256).or_else(built_in),
        Binding::Unavailable { .. } if catalog_may_change(url) => None,
        Binding::Unavailable { .. } => built_in(),
    }
}

/// The size and SHA-256 a build pinned to `catalog` reads `url` by: the catalog's object when it
/// lists one, else the built-in table's; None when neither does, and nothing is read.
pub(crate) fn listed_object(
    catalog: &crate::mirror_catalog::Loaded,
    url: &str,
) -> Option<(String, u64)> {
    catalog
        .object(url)
        .map(|l| (l.sha256, l.size))
        .or_else(|| frozen_in(FROZEN, url).map(|f| (f.sha256.to_owned(), f.size)))
}

/// Whether a signed catalog could give `url` other bytes than this launcher's own table: the
/// registry's index, the one built-in address it may change, and every address the table doesn't
/// have (`mirror_catalog::parse` refuses a catalog that changes any other).
fn catalog_may_change(url: &str) -> bool {
    url == crate::browser::horizon::INDEX_URL || frozen_in(FROZEN, url).is_none()
}

/// `url`'s copy on the mirror: the one the signed catalog lists, when it lists one (and then that
/// one alone: a newer registry index is never undone by the built-in copy), else
/// [`frozen_copy_with`] for this launcher's [`FROZEN`] objects, its mirror and the gate now. While
/// a catalog is committed but unavailable, only an address no catalog can change is read from the
/// table.
pub(crate) fn frozen_copy(url: &str) -> Result<Option<Vec<u8>>, String> {
    frozen_copy_by(
        crate::mirror_catalog::object_copy(url),
        url,
        frozen_copy_built_in,
    )
}

/// [`frozen_copy`] by what the catalog gave for `url` and the built-in table's copy.
pub(crate) fn frozen_copy_by(
    listed: Result<Option<Vec<u8>>, String>,
    url: &str,
    built_in: impl FnOnce(&str) -> Result<Option<Vec<u8>>, String>,
) -> Result<Option<Vec<u8>>, String> {
    match listed {
        Ok(Some(bytes)) => return Ok(Some(bytes)),
        Ok(None) => {}
        Err(why) if catalog_may_change(url) => return Err(why),
        // Listed or not, it is the table's bytes.
        Err(_) => {}
    }
    built_in(url)
}

/// [`frozen_copy_with`] for this launcher's [`FROZEN`] objects alone, its mirror and the gate now:
/// never a signed catalog's object.
pub(crate) fn frozen_copy_built_in(url: &str) -> Result<Option<Vec<u8>>, String> {
    frozen_copy_with(FROZEN, url, base().as_deref(), gate_open, |at| {
        Ok(get(at)?.map(|r| Box::new(r.into_reader()) as Box<dyn Read + Send>))
    })
}
