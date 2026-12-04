//! Self-update of the stopgap mirror launchers (`launcher@X.Y.Z-mirror.N`) while GitHub hides
//! Horizon's repository, so that a mirror build is the last one a player downloads by hand.
//!
//! The trust is its own and as narrow as it can be:
//! - **One key, for this only.** The mirror launcher keys (`launcher/release-mirror/
//!   mirror-launcher-keys.txt`) are not release keys: they sign nothing else this launcher reads,
//!   and no release key signs a mirror launcher here. Horizon's team holds the private key, apart
//!   from the download mirror, so the mirror alone can't make a launcher this one takes.
//! - **Only a mirror build, only a newer one of its own version.** Only a launcher that is itself
//!   `launcher@X.Y.Z-mirror.M` takes an update from the mirror, and only `launcher@X.Y.Z-mirror.N`
//!   with the same `X.Y.Z` and `N > M`. An official launcher never does, and a mirror build never
//!   reaches a version an official one could have. A `-mirror` pre-release sorts below the release
//!   of its version, so every official launcher of that version or later outranks it.
//! - **Signed for its tag.** The release's `SHA256SUMS` must be signed for exactly that tag
//!   (`horizon_release_sign::signed_digest`, as an official launcher's is), and the archive must
//!   match it. A build signed for another tag, older or relabelled, is refused.
//! - **Only from the mirror, only while GitHub hides Horizon.** The list ([`LIST`], outside
//!   `releases.json`, which older launchers read) is a hint and nothing more; it is never saved.
//!   While GitHub shows the repository it is never read, and GitHub's own launcher releases are
//!   the only ones.
use crate::backend::{Release, LAUNCHER_TAG_PREFIX, REPO};
use horizon_release_sign::{PublicKey, SIGNATURE, SUMS};
use std::io::Read;

/// The mirror launcher keys, one base64 Ed25519 public key a line. Empty: this build never
/// updates itself from the mirror.
const KEYS: &str = include_str!("../release-mirror/mirror-launcher-keys.txt");

/// The mirror's list of mirror launchers, in GitHub's REST release shape (`tag_name`, `name`,
/// `published_at`, `assets` with `name` and `size`).
pub const LIST: &str = "launchers.json";

/// Larger than any checksums file or signature.
const SMALL: u64 = 1 << 20;

/// The keys a mirror launcher must be signed with.
pub(crate) fn keys() -> Vec<PublicKey> {
    // A malformed file is no key at all: never a launcher it can't check.
    horizon_release_sign::parse_keys(KEYS).unwrap_or_default()
}

/// A mirror launcher tag's `X.Y.Z` and `N` (`launcher@X.Y.Z-mirror.N`, numbers only).
fn mirror_parts(tag: &str) -> Option<(&str, u64)> {
    let (core, pre) = tag.strip_prefix(LAUNCHER_TAG_PREFIX)?.split_once('-')?;
    let number = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
    };
    let parts: Vec<&str> = core.split('.').collect();
    let n = pre.strip_prefix("mirror.").filter(|n| number(n))?;
    (parts.len() == 3 && parts.iter().all(|p| number(p))).then_some(())?;
    Some((core, n.parse().ok()?))
}

/// Whether `tag` is a mirror launcher's: `launcher@X.Y.Z-mirror.N`, numbers only.
pub fn is_mirror_launcher(tag: &str) -> bool {
    mirror_parts(tag).is_some()
}

/// Whether `tag` has a mirror launcher's form, well formed or not: a launcher tag whose pre-release
/// (after the first `-`, as release ordering reads it, without any `+` build part) starts with the
/// identifier `mirror`, in any case. Such a tag is never official: one that isn't a well-formed
/// [`is_mirror_launcher`] tag (`-mirror`, `-mirror.x`, `-mirror.1.2`, a number past u64) is no
/// update at all, so it can't outrank an official release and then fail to download.
pub fn is_mirror_class(tag: &str) -> bool {
    let Some((_, pre)) = tag
        .strip_prefix(LAUNCHER_TAG_PREFIX)
        .and_then(|version| version.split_once('-'))
    else {
        return false;
    };
    let pre = pre.split('+').next().unwrap_or(pre);
    pre.split('.')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case("mirror"))
}

/// Whether `tag` may replace the launcher tagged `own` from the mirror: only a mirror launcher
/// replaces another, of the same `X.Y.Z` and a higher `N`. So an official launcher never takes
/// one, and a mirror launcher never reaches a version an official launcher could have.
fn newer_mirror_launcher(tag: &str, own: &str) -> bool {
    match (mirror_parts(tag), mirror_parts(own)) {
        (Some((core, n)), Some((own_core, own_n))) => core == own_core && n > own_n,
        _ => false,
    }
}

/// Whether the launcher release `tag` may compete as an update of the launcher tagged `own`: an
/// official release, or a mirror launcher [`newer_mirror_launcher`] than `own`; any other tag of
/// the mirror's form ([`is_mirror_class`]) is ineligible, never official. Other mirror tags
/// in any list (GitHub's, a saved or Kira's copy, the mirror's) are left out before one is picked,
/// so an ineligible mirror tag never stands in front of an official release.
pub(crate) fn may_offer(tag: &str, own: &str) -> bool {
    !is_mirror_class(tag) || newer_mirror_launcher(tag, own)
}

/// A path component of a mirror address, as [`crate::signed::asset_url`] writes one.
fn component(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'@' | b'+' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The mirror's address of `file` in mirror launcher `tag`.
fn mirror_url(base: &str, tag: &str, file: &str) -> String {
    format!("{base}/{}/{}", component(tag), component(file))
}

/// One mirror address, read to its end (None: 404).
type Fetch<'a> = dyn Fn(&str) -> Result<Option<Box<dyn Read + Send>>, String> + 'a;

/// What the mirror and GitHub's state are to these functions; the real ones are [`live`]'s.
pub(crate) struct Mirror<'a> {
    pub base: Option<&'a str>,
    pub keys: &'a [PublicKey],
    pub own: &'a str,
    pub hidden: &'a dyn Fn() -> bool,
    pub fetch: &'a Fetch<'a>,
}

/// The mirror launchers newer than this one with a build for `asset`, newest first; empty while
/// GitHub shows the repository, without a key or a mirror, or when the list can't be read.
pub(crate) fn releases_with(mirror: &Mirror, asset: Option<&str>) -> Vec<Release> {
    let Some(base) = mirror.base else {
        return Vec::new();
    };
    // An official launcher never even asks: its updates are GitHub's alone.
    if !is_mirror_launcher(mirror.own) || mirror.keys.is_empty() || !(mirror.hidden)() {
        return Vec::new();
    }
    let Ok(Some(reader)) = (mirror.fetch)(&format!("{base}/{LIST}")) else {
        return Vec::new();
    };
    let Ok(list) = serde_json::from_reader::<_, serde_json::Value>(reader.take(SMALL)) else {
        return Vec::new();
    };
    crate::backend::parse_releases(&list, asset, is_mirror_launcher)
        .into_iter()
        .filter(|r| r.asset.is_some() && newer_mirror_launcher(&r.tag, mirror.own))
        .collect()
}

/// The SHA-256 of `asset` in mirror launcher `tag`, from its `SHA256SUMS` on the mirror signed for
/// that tag by a mirror launcher key, or why it must not replace this launcher.
pub(crate) fn digest_with(mirror: &Mirror, tag: &str, asset: &str) -> Result<String, String> {
    if !is_mirror_launcher(tag) {
        return Err(format!("{tag} is not a mirror launcher."));
    }
    if !newer_mirror_launcher(tag, mirror.own) {
        return Err(format!(
            "{tag} is not newer than this launcher ({}), so it was not installed.",
            mirror.own
        ));
    }
    let base = mirror
        .base
        .ok_or("Horizon's download mirror is turned off.")?;
    if !(mirror.hidden)() {
        return Err(format!(
            "{tag} is on Horizon's download mirror only, which is used only while GitHub hides \
             Horizon: update from GitHub instead."
        ));
    }
    let small = |file: &str| -> Result<Option<Vec<u8>>, String> {
        let Some(reader) = (mirror.fetch)(&mirror_url(base, tag, file))? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        reader
            .take(SMALL)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("Download interrupted: {e}"))?;
        Ok(Some(bytes))
    };
    let sums = small(SUMS)?;
    let signature = small(SIGNATURE)?.map(|b| String::from_utf8_lossy(&b).into_owned());
    horizon_release_sign::signed_digest(
        tag,
        asset,
        sums.as_deref(),
        signature.as_deref(),
        mirror.keys,
    )
}

/// The mirror's address for `url`, a launcher file GitHub's way
/// (`https://github.com/<REPO>/releases/download/<tag>/<file>`), when its tag is a mirror
/// launcher's; else None.
fn mapped(base: &str, url: &str) -> Option<String> {
    let rest = url.strip_prefix(&format!(
        "{}/{REPO}/releases/download/",
        horizon_addresses::GITHUB
    ))?;
    let (tag, file) = rest.split_once('/')?;
    (is_mirror_launcher(tag) && !file.is_empty() && !file.contains('/'))
        .then(|| format!("{base}/{rest}"))
}

/// The live mirror, GitHub and this launcher's own tag.
fn live<T>(run: impl FnOnce(&Mirror) -> T) -> T {
    let base = crate::release_mirror::base();
    let keys = keys();
    let own = crate::backend::own_tag();
    run(&Mirror {
        base: base.as_deref(),
        keys: &keys,
        own: &own,
        hidden: &crate::release_mirror::gate_open,
        fetch: &|url| {
            Ok(crate::release_mirror::get(url)?
                .map(|r| Box::new(r.into_reader()) as Box<dyn Read + Send>))
        },
    })
}

/// [`releases_with`] for this launcher.
pub fn releases() -> Vec<Release> {
    live(|mirror| releases_with(mirror, crate::backend::launcher_asset()))
}

/// [`digest_with`] for this launcher.
pub fn digest(tag: &str, asset: &str) -> Result<String, String> {
    live(|mirror| digest_with(mirror, tag, asset))
}

/// Why the staged launcher `tag` must not replace `installed` (the version of the launcher in
/// place, read under the update lock) after all, or None when it may. Only a mirror launcher is
/// ever refused: it replaces only an older mirror build of its own `X.Y.Z`
/// ([`newer_mirror_launcher`]). A mirror update can wait in its stage for hours (it goes in when
/// the window closes), and the file in place can change meanwhile, so the rule it was downloaded
/// under is applied again right before it replaces anything
/// ([`crate::backend::place_locked`]).
pub(crate) fn refused_by_rule(tag: &str, installed: Option<&str>) -> Option<String> {
    if !is_mirror_class(tag) {
        return None;
    }
    let in_place = installed.map(|v| format!("{LAUNCHER_TAG_PREFIX}{v}"));
    (!in_place
        .as_deref()
        .is_some_and(|own| newer_mirror_launcher(tag, own)))
    .then(|| {
        format!(
            "{tag} from Horizon's download mirror was not installed: it replaces only an older \
             mirror build of the same version, and the launcher in place is {}.",
            installed.unwrap_or("one whose version can't be read")
        )
    })
}

/// Why the staged mirror launcher `tag` must not go in now: GitHub shows Horizon again
/// (`hidden_now`, a fresh look, never a remembered one; asked for a mirror launcher only).
pub(crate) fn refused_by_github(tag: &str, hidden_now: impl FnOnce() -> bool) -> Option<String> {
    (is_mirror_class(tag) && !hidden_now()).then(|| {
        format!(
            "GitHub shows Horizon again, so {tag} from Horizon's download mirror was not \
             installed: update again to get the launcher from GitHub."
        )
    })
}

/// Downloads the mirror launcher file `url` (GitHub's address for it) into `to`, kept only when
/// its SHA-256 is `sha256`, the signed one ([`digest`]).
pub fn download(
    url: &str,
    size: u64,
    sha256: &str,
    to: &std::path::Path,
    progress: &impl Fn(f32),
) -> Result<(), String> {
    let base = crate::release_mirror::base().ok_or_else(|| {
        crate::release_mirror::base_refused()
            .unwrap_or_else(|| "Horizon's download mirror is turned off.".to_owned())
    })?;
    let at = mapped(&base, url).ok_or_else(|| format!("{url} is not a mirror launcher's file."))?;
    let limit = size_limit(size, &at)?;
    let response = crate::release_mirror::get(&at)?.ok_or_else(|| format!("{at} answered 404"))?;
    // Named by the address it came from, which is the one that was too long.
    save_at_most(response.into_reader(), limit, &at, sha256, to, progress)
}

/// How much of a mirror launcher file listed at `size` bytes may arrive: its size, never more
/// than [`crate::release_mirror::MAX_FILE`]; a listed size above that is refused before anything
/// is asked. An authentic signed `SHA256SUMS` can be served with any body, which is hashed only
/// once it has all arrived, so the body is bounded first.
fn size_limit(size: u64, at: &str) -> Result<u64, String> {
    use crate::release_mirror::{too_long, MAX_FILE};
    match size {
        0 => Ok(MAX_FILE),
        n if n > MAX_FILE => Err(too_long(at, MAX_FILE)),
        n => Ok(n),
    }
}

/// [`crate::backend::save_checked`] of `reader`, refused once it goes past `limit` bytes.
pub(crate) fn save_at_most(
    reader: impl Read,
    limit: u64,
    url: &str,
    sha256: &str,
    to: &std::path::Path,
    progress: &impl Fn(f32),
) -> Result<(), String> {
    let name = url.rsplit('/').next().unwrap_or(url);
    let reader = crate::release_mirror::AtMost::new(reader, limit, url);
    crate::backend::save_checked(reader, limit, name, sha256, to, progress)
}

#[cfg(test)]
#[path = "mirror_update_tests.rs"]
mod tests;
