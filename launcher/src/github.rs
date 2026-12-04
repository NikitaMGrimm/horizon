//! GitHub's REST API, as the launcher reads it: release lists, releases by tag, commits.
//!
//! Without a token GitHub allows 60 API calls an hour per address, and players behind a shared one
//! (a school, a dorm, a carrier's NAT) spend them together. So:
//! - every answer is kept on disk (`<data>/cache/github/`) and read again without asking for
//!   [`FRESH_SECS`]: a launcher started a few times in a row, or several pages asking for the same
//!   list, spend one call. After that the read is a conditional request with the saved ETag. An
//!   anonymous 304 still counts against the hour (measured 2026-11-01), so that only saves the
//!   download; with `HORIZON_GITHUB_TOKEN` (CI) a 304 is free;
//! - when GitHub answers with its rate limit (or not at all), Horizon's own repository is read
//!   through Kira's public mirror ([`MIRROR`], kira's `src/launcher-github.js`), which caches
//!   GitHub's answers for everyone;
//! - when both fail, the last answer kept on disk is used, else the error says what happened.
//!
//! While GitHub hides Horizon's repository (404 to every read), its release list and its releases
//! by tag come from Horizon's download mirror instead ([`crate::release_mirror`]).
//!
//! Release files are not read here: their `browser_download_url` (github.com, then
//! release-assets.githubusercontent.com) is not part of the API and has no such limit.
use crate::backend;
use sha2::Digest;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const API: &str = "https://api.github.com";
/// Kira's read-only mirror of Horizon's release reads. `HORIZON_GITHUB_MIRROR` replaces it (an
/// empty value turns it off).
pub const MIRROR: &str = "https://mcp.playhorizon.dev/github/public";

/// How long a saved answer is used without asking again: the launcher looks for releases every
/// [`backend::CHECK_EVERY`], so a few minutes late at worst.
pub const FRESH_SECS: u64 = 5 * 60;

/// How long one source may take to start answering, its connection included. With only the
/// agent's limits (15 s to connect, 60 s for each read) a source that took the request and said
/// nothing held the release list for two minutes, GitHub's turn and the mirror's one after the
/// other (#18074). The body is then read for as long as it keeps coming, each read under the
/// agent's limit: the release list is about 2 MB, which a slow line takes most of a minute to
/// bring. Tests wait less.
const HEADERS: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 1 } else { 20 });

/// What one source answered.
#[derive(Debug)]
pub(crate) enum Answer {
    /// 200, with the ETag GitHub gave (none from the mirror).
    Fresh(serde_json::Value, Option<String>),
    /// 304: the copy on disk is still current.
    NotModified,
    NotFound,
    /// 429, or 403 with GitHub's rate-limit headers.
    RateLimited,
    /// Any other status, or no connection: the error to show.
    Failed(String),
}

/// GitHub's JSON for a required resource. Missing resources are reported as errors.
pub fn json(url: &str) -> Result<serde_json::Value, String> {
    json_optional(url)?.ok_or_else(|| format!("{url} answered 404"))
}

/// GitHub's JSON when the resource may not exist, such as a repository's latest release.
/// A 404 is None, distinct from a connection or rate-limit failure.
pub fn json_optional(url: &str) -> Result<Option<serde_json::Value>, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    json_with_sources(
        url,
        &cache_dir(),
        now,
        false,
        github,
        mirror,
        releases,
        hidden,
    )
}

/// [`json_optional`] as GitHub or the mirror answer it now, never a copy kept on disk (fresh or
/// not): for a list that must be current, such as after a download that failed its check.
pub fn json_from_network(url: &str) -> Result<Option<serde_json::Value>, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    json_with_sources(
        url,
        &cache_dir(),
        now,
        true,
        github,
        mirror,
        releases,
        hidden,
    )
}

/// [`json`] with its cache folder, the time (Unix seconds) and its two sources given (tests).
#[cfg(test)]
pub(crate) fn json_with(
    url: &str,
    cache: &Path,
    now: u64,
    github: impl Fn(&str, Option<&str>) -> Answer,
    mirror: impl Fn(&str) -> Answer,
) -> Result<Option<serde_json::Value>, String> {
    json_with_mode(url, cache, now, false, github, mirror)
}

/// [`json_with`]; `network_only`: a copy on disk is never the answer, only its ETag is sent.
#[cfg(test)]
pub(crate) fn json_with_mode(
    url: &str,
    cache: &Path,
    now: u64,
    network_only: bool,
    github: impl Fn(&str, Option<&str>) -> Answer,
    mirror: impl Fn(&str) -> Answer,
) -> Result<Option<serde_json::Value>, String> {
    json_with_sources(
        url,
        cache,
        now,
        network_only,
        github,
        mirror,
        |_| None,
        || false,
    )
}

/// A read with its cache folder, the time (Unix seconds) and its sources given: GitHub, Kira's
/// `mirror`, and Horizon's download mirror. `hidden` says whether the download mirror may answer
/// now: it is on and GitHub hides the repository. Then, when GitHub answers a read of Horizon's
/// repository with 404 or its rate limit, `releases` answers instead of `mirror`
/// (`release_mirror::api_answer`; None: it has nothing for that read), and a copy it gave earlier
/// may be used, with only the releases the launcher lists (`release_mirror::still_listed`); at any
/// other time such a copy is never the answer. A 404 from GitHub while it shows
/// the repository is the answer. `network_only`: a copy on disk is never the answer, only its ETag
/// is sent.
#[allow(clippy::too_many_arguments)]
pub(crate) fn json_with_sources(
    url: &str,
    cache: &Path,
    now: u64,
    network_only: bool,
    github: impl Fn(&str, Option<&str>) -> Answer,
    mirror: impl Fn(&str) -> Answer,
    releases: impl Fn(&str) -> Option<Answer>,
    hidden: impl Fn() -> bool,
) -> Result<Option<serde_json::Value>, String> {
    let file = cache.join(cache_name(url));
    // A copy the download mirror gave counts only while that mirror may answer, and only with the
    // releases this launcher lists (it may have been saved by a build with another list).
    let kept = read_kept(&file, url)
        .filter(|k| !k.mirror || hidden())
        .and_then(|mut k| {
            if k.mirror {
                k.body = crate::release_mirror::still_listed(k.body)?;
            }
            Some(k)
        });
    if let Some(k) = kept.as_ref().filter(|_| !network_only) {
        // A copy saved "later" than now (the clock was set back) is not trusted as fresh.
        if now >= k.saved && now - k.saved < FRESH_SECS {
            return Ok(Some(k.body.clone()));
        }
    }
    let etag = kept
        .as_ref()
        .map(|k| k.etag.as_str())
        .filter(|e| !e.is_empty());
    let answer = github(url, etag);
    let not_found = matches!(answer, Answer::NotFound);
    // GitHub was reached and gave no answer (404, or its rate limit): it may hide the repository.
    let reached = not_found || matches!(answer, Answer::RateLimited);
    let why = match answer {
        Answer::Fresh(body, etag) => {
            write_kept(&file, url, etag.as_deref().unwrap_or(""), &body, now, false);
            return Ok(Some(body));
        }
        Answer::NotModified => match kept {
            Some(k) => {
                write_kept(&file, url, &k.etag, &k.body, now, k.mirror);
                return Ok(Some(k.body));
            }
            // A 304 to a request that had no ETag: can't happen, but don't trust it.
            None => "GitHub answered 304 without a saved copy".to_owned(),
        },
        Answer::NotFound => HIDDEN.to_owned(),
        Answer::RateLimited => RATE_LIMITED.to_owned(),
        Answer::Failed(e) => e,
    };
    let served = (reached && is_horizons(url) && hidden())
        .then(|| releases(url))
        .flatten();
    if not_found && served.is_none() {
        return Ok(None);
    }
    let download_mirror = served.is_some();
    let answer = match served {
        Some(answer) => Some(answer),
        None => mirror_url(url).map(|m| mirror(&m)),
    };
    let from_mirror = match answer {
        Some(Answer::Fresh(body, _)) => {
            write_kept(&file, url, "", &body, now, download_mirror);
            return Ok(Some(body));
        }
        Some(Answer::NotFound) => return Ok(None),
        Some(Answer::RateLimited) => Some("too many requests from this network".to_owned()),
        Some(Answer::Failed(e)) => Some(e),
        Some(Answer::NotModified) => Some("an unexpected 304".to_owned()),
        None => None,
    };
    if let Some(k) = kept.filter(|_| !network_only) {
        return Ok(Some(k.body));
    }
    Err(match from_mirror {
        Some(m) => format!(
            "{why}, and Horizon's mirror of GitHub couldn't help either ({m}). Try again in a few minutes."
        ),
        None => why,
    })
}

const RATE_LIMITED: &str = "GitHub's rate limit was reached for your network";
const HIDDEN: &str = "GitHub doesn't show Horizon's repository";

/// Whether `url` reads Horizon's own repository (`backend::REPO`).
fn is_horizons(url: &str) -> bool {
    url.strip_prefix(API)
        .is_some_and(|path| path.starts_with(&format!("/repos/{}/", backend::REPO)))
}

/// Horizon's download mirror's answer for `url`, when it serves that read: the built-in releases
/// from its `releases.json`, and the game builds the signed mirror catalog lists
/// ([`crate::mirror_catalog`]).
fn releases(url: &str) -> Option<Answer> {
    let answer = crate::release_mirror::api_answer(
        url,
        &crate::release_mirror::base()?,
        crate::release_mirror::RELEASES,
        mirror_index,
    )?;
    Some(crate::mirror_catalog::with_builds(
        url,
        answer,
        crate::mirror_catalog::binding().bound().as_deref(),
    ))
}

/// Horizon's download mirror's `releases.json`, read with its own agent: a redirect is refused.
/// Asked only while GitHub hides Horizon, as every request to the mirror is
/// (`release_mirror::get`): the gate is asked before the request's worker starts, and by the
/// worker again right before it sends.
pub(crate) fn mirror_index(url: &str) -> Answer {
    let hidden = || crate::mirror_catalog::gate() == crate::release_mirror::Gate::Hidden;
    match call_while(crate::release_mirror::agent(url).get(url), url, hidden) {
        Ok(r) if (300..400).contains(&r.status()) => {
            Answer::Failed(crate::release_mirror::redirected(url))
        }
        Ok(r) => match r.into_json() {
            Ok(body) => Answer::Fresh(body, None),
            Err(e) => Answer::Failed(e.to_string()),
        },
        Err(answer) => answer,
    }
}

fn hidden() -> bool {
    crate::release_mirror::base().is_some() && crate::release_mirror::gate_open()
}

/// The mirror's URL for an API URL it serves (Horizon's own repository), or None.
pub(crate) fn mirror_url(url: &str) -> Option<String> {
    mirror_url_with(url, &mirror_base())
}

fn mirror_url_with(url: &str, base: &str) -> Option<String> {
    let path = url.strip_prefix(API)?;
    (!base.is_empty() && is_horizons(url)).then(|| format!("{}{path}", base.trim_end_matches('/')))
}

fn mirror_base() -> String {
    match mirror_base_of(std::env::var_os("HORIZON_GITHUB_MIRROR")) {
        Ok(base) => base,
        Err(refused) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| eprintln!("{refused}"));
            String::new()
        }
    }
}

/// [`mirror_base`] for `HORIZON_GITHUB_MIRROR`'s value: [`MIRROR`] when unset, empty (off) when
/// empty, refused as [`crate::release_mirror::address_of`] refuses an address.
fn mirror_base_of(value: Option<std::ffi::OsString>) -> Result<String, String> {
    crate::release_mirror::address_of(
        "HORIZON_GITHUB_MIRROR",
        MIRROR,
        "Kira's mirror of GitHub",
        value,
    )
    .map(Option::unwrap_or_default)
}

/// GitHub itself, with the saved ETag when there is one.
fn github(url: &str, etag: Option<&str>) -> Answer {
    let mut request = backend::agent(url).get(url);
    // CI runners share addresses and hit GitHub's anonymous rate limit; they pass their own token.
    if let Some(token) = std::env::var("HORIZON_GITHUB_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    if let Some(etag) = etag {
        request = request.set("If-None-Match", etag);
    }
    match call(request, url) {
        Ok(r) if r.status() == 304 => Answer::NotModified,
        Ok(r) => {
            let etag = r.header("ETag").map(str::to_owned);
            match r.into_json() {
                Ok(body) => Answer::Fresh(body, etag),
                Err(e) => Answer::Failed(e.to_string()),
            }
        }
        Err(answer) => answer,
    }
}

fn mirror(url: &str) -> Answer {
    match call(backend::agent(url).get(url), url) {
        Ok(r) => match r.into_json() {
            Ok(body) => Answer::Fresh(body, None),
            Err(e) => Answer::Failed(e.to_string()),
        },
        Err(answer) => answer,
    }
}

/// `request`'s response once its headers are in, or the source's failure; one that takes
/// longer than [`HEADERS`] fails.
fn call(request: ureq::Request, url: &str) -> Result<ureq::Response, Answer> {
    call_while(request, url, || true)
}

/// [`call`], sent only while `may` says so: asked here, and again on the worker thread right
/// before the request goes out. When it says no, nothing is sent.
fn call_while(
    request: ureq::Request,
    url: &str,
    may: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<ureq::Response, Answer> {
    let not_asked = || {
        Answer::Failed(format!(
            "{url} was not asked: GitHub no longer hides Horizon, so its mirror isn't used"
        ))
    };
    if !may() {
        return Err(not_asked());
    }
    let (sent, response) = std::sync::mpsc::channel();
    // A late request is left to end on its own, within the agent's limits (15 s to connect, 60 s
    // for a read); what it brings back is dropped.
    std::thread::spawn(move || {
        let _ = sent.send(if may() { Some(request.call()) } else { None });
    });
    match response.recv_timeout(HEADERS) {
        Ok(Some(Ok(r))) => Ok(r),
        Ok(Some(Err(e))) => Err(failure(url, e)),
        Ok(None) => Err(not_asked()),
        Err(_) => Err(Answer::Failed(format!(
            "No connection: {url} didn't answer within {} s",
            HEADERS.as_secs()
        ))),
    }
}

fn failure(url: &str, e: ureq::Error) -> Answer {
    match e {
        ureq::Error::Status(404, _) => Answer::NotFound,
        ureq::Error::Status(code, r) if rate_limited(code, |h| r.header(h).map(str::to_owned)) => {
            Answer::RateLimited
        }
        ureq::Error::Status(code, _) => Answer::Failed(format!("{url} answered {code}")),
        ureq::Error::Transport(t) => Answer::Failed(format!("No connection: {t}")),
    }
}

/// Whether a status with these headers is GitHub's rate limit: always a 429; a 403 only with
/// `x-ratelimit-remaining: 0` (the hourly limit) or `retry-after` (the secondary one), since a 403
/// can also be a refusal.
pub(crate) fn rate_limited(code: u16, header: impl Fn(&str) -> Option<String>) -> bool {
    code == 429
        || (code == 403
            && (header("x-ratelimit-remaining").as_deref() == Some("0")
                || header("retry-after").is_some()))
}

fn cache_dir() -> PathBuf {
    backend::data_dir().join("cache").join("github")
}

fn cache_name(url: &str) -> String {
    let hash = sha2::Sha256::digest(url.as_bytes());
    let hex: String = hash[..12].iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}.json")
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Kept {
    url: String,
    /// GitHub's ETag, or empty (the mirror's answers, or GitHub gave none).
    etag: String,
    /// When it was saved or last confirmed (Unix seconds).
    saved: u64,
    body: serde_json::Value,
    /// Horizon's download mirror gave it (`json_with_sources`): used only while that mirror may
    /// answer. Copies saved before this field are GitHub's or Kira's.
    #[serde(default)]
    mirror: bool,
}

/// GitHub's (or Kira's) answer to `url` kept on disk, however old, without asking anyone; never one
/// the download mirror gave.
pub(crate) fn kept(url: &str) -> Option<serde_json::Value> {
    read_kept(&cache_dir().join(cache_name(url)), url)
        .filter(|k| !k.mirror)
        .map(|k| k.body)
}

fn read_kept(file: &Path, url: &str) -> Option<Kept> {
    let kept: Kept = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    (kept.url == url).then_some(kept)
}

/// Saves an answer for the next reads; a failure only costs that saving.
fn write_kept(
    file: &Path,
    url: &str,
    etag: &str,
    body: &serde_json::Value,
    saved: u64,
    mirror: bool,
) {
    let kept = Kept {
        url: url.to_owned(),
        etag: etag.to_owned(),
        saved,
        body: body.clone(),
        mirror,
    };
    let Some(dir) = file.parent() else { return };
    let Ok(text) = serde_json::to_vec(&kept) else {
        return;
    };
    let partial = file.with_extension("partial");
    if fs::create_dir_all(dir).is_ok() && fs::write(&partial, text).is_ok() {
        let _ = fs::rename(&partial, file);
    }
}

#[cfg(test)]
#[path = "github/tests.rs"]
mod tests;
