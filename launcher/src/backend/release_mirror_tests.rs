//! Horizon's download mirror (`release_mirror`) as the release list, a release by its tag and an
//! install read it while GitHub hides the repository, and never once GitHub shows it again.
use super::*;
use crate::github::{json_with_sources, Answer};
use crate::release_mirror::{api_answer, file_url, signed_file, Listed, RELEASES};
use horizon_release_sign::{SigningKey, SIGNATURE, SIGNATURE_V2, SUMS};
use std::collections::BTreeMap;
use std::sync::LazyLock;

const BASE: &str = "https://mirror.test";
const LIST: &str = "https://api.github.com/repos/horizon-rust/horizon/releases?per_page=100";
const NIGHTLY_TAG: &str = "https://api.github.com/repos/horizon-rust/horizon/releases/tags/nightly";
const GAME: &str = "horizon-linux-x86_64.tar.gz";
const TITLE: &str = "Nightly 2026-11-22 · f1bb66f";
const VERSION: &str = "nightly-2026-11-22-f1bb66f";
const ARCHIVE: &[u8] = b"the nightly's archive";

/// `releases.json` as the mirror serves it: the Nightly and the launcher it was published with.
fn index() -> serde_json::Value {
    serde_json::json!([
        {"id": 2, "tag_name": "launcher@0.2.108", "name": "Horizon launcher 0.2.108", "prerelease": false,
         "published_at": "2026-11-24T04:27:55Z", "body": "",
         "assets": [{"name": LAUNCHER_ASSET.unwrap_or("none"), "size": 9,
                     "browser_download_url": "https://mirror.test/launcher%400.2.108/x"}]},
        {"id": 1, "tag_name": "nightly", "name": TITLE, "prerelease": true,
         "published_at": "2026-11-22T21:01:10Z", "body": "notes",
         "assets": [{"name": GAME, "size": ARCHIVE.len(),
                     "browser_download_url": "https://mirror.test/nightly/horizon-linux-x86_64.tar.gz"}]},
    ])
}

/// The test release key: one for every test, so the test Nightly's signature is one set of bytes
/// that [`listed`] can hold, as `release_mirror::RELEASES` holds the real one.
static KEY: LazyLock<SigningKey> = LazyLock::new(|| SigningKey::generate().unwrap().0);
/// The test Nightly's checksums ([`nightly_files`]) and their signature by [`KEY`].
static NIGHTLY_SUMS: LazyLock<String> = LazyLock::new(|| {
    horizon_release_sign::sums_file(&[(GAME.to_owned(), horizon_release_sign::sha256_hex(ARCHIVE))])
});
static NIGHTLY_SIGNATURE: LazyLock<String> =
    LazyLock::new(|| KEY.sign(VERSION, NIGHTLY_SUMS.as_bytes()));

/// The releases the test mirror may serve, as `release_mirror::RELEASES` lists the real ones: the
/// test Nightly, with its checksums and signature, and the real v0.2.97.
fn listed() -> [Listed<'static>; 2] {
    [
        Listed {
            tag: "nightly",
            identity: VERSION,
            sums: NIGHTLY_SUMS.as_bytes(),
            signature: (SIGNATURE_V2, NIGHTLY_SIGNATURE.as_bytes()),
            published: "2026-11-22T21:01:10Z",
        },
        RELEASES[1],
    ]
}

/// [`index`] as the launcher reads it: only what [`listed`] has (the Nightly).
fn listed_index() -> serde_json::Value {
    serde_json::json!([index()[1].clone()])
}

fn index_fetch(url: &str) -> Answer {
    assert_eq!(url, "https://mirror.test/releases.json");
    Answer::Fresh(index(), None)
}

fn mirror_answer(url: &str) -> Option<Answer> {
    api_answer(url, BASE, &listed(), index_fetch)
}

fn never(what: &'static str) -> impl Fn(&str) -> Answer {
    move |_| panic!("{what} must not be asked")
}

/// The mirror's files of the Nightly, signed for its version with [`KEY`].
fn nightly_files() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([
        (format!("{BASE}/nightly/{GAME}"), ARCHIVE.to_vec()),
        (
            format!("{BASE}/nightly/{SUMS}"),
            NIGHTLY_SUMS.clone().into_bytes(),
        ),
        (
            format!("{BASE}/nightly/{SIGNATURE_V2}"),
            NIGHTLY_SIGNATURE.clone().into_bytes(),
        ),
    ])
}

/// A file read as `backend::get_signed_release_file` reads it while GitHub hides the repository
/// (`hidden`): GitHub answers 404, the mirror has `files`.
fn hidden_get(
    files: &BTreeMap<String, Vec<u8>>,
    hidden: bool,
) -> impl Fn(&str) -> Result<Option<Vec<u8>>, String> + '_ {
    move |url| {
        signed_file(
            url,
            Some(BASE),
            &listed(),
            |u| {
                assert!(u.starts_with("https://github.com/"), "{u}");
                Ok(None)
            },
            |u| Ok(files.get(u).cloned()),
            || hidden,
        )
    }
}

fn list_while_hidden(cache: &Path) -> serde_json::Value {
    json_with_sources(
        LIST,
        cache,
        1,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        mirror_answer,
        || true,
    )
    .unwrap()
    .expect("the mirror's list")
}

/// The Nightly as Versions lists it, and the SHA-256 its install checks the archive against.
fn nightly_digest(
    list: &serde_json::Value,
    files: &BTreeMap<String, Vec<u8>>,
    key: &SigningKey,
) -> Result<(Release, String), String> {
    let release = game_releases_with(list, Some(GAME), None)
        .into_iter()
        .find(|r| r.nightly.as_deref() == Some("nightly"))
        .expect("the Nightly is listed");
    // As `backend::install` checks it: its title names the version it installs as.
    let version = crate::signed::title_version("nightly", &release.name)
        .filter(|v| *v == release.tag)
        .ok_or("the title doesn't name the version")?;
    let sha256 = crate::signed::build_digest(
        "nightly",
        &version,
        GAME,
        &[key.public()],
        hidden_get(files, true),
    )?;
    Ok((release, sha256))
}

#[test]
fn hidden_github_lists_from_the_mirror_and_the_nightly_installs_verified() {
    let key = &*KEY;
    let cache = tempfile::tempdir().unwrap();
    let list = list_while_hidden(cache.path());
    let files = nightly_files();
    let (release, sha256) = nightly_digest(&list, &files, key).unwrap();
    assert_eq!(release.tag, VERSION);
    // Its address stays GitHub's: the mirror stands in for it only while GitHub hides it.
    let (url, size) = release.asset.clone().unwrap();
    assert_eq!(
        url,
        format!("https://github.com/{REPO}/releases/download/nightly/{GAME}")
    );
    let body = hidden_get(&files, true)(&url).unwrap().unwrap();
    let to = cache.path().join("download");
    save_checked(body.as_slice(), size, GAME, &sha256, &to, &|_| {}).unwrap();
    assert_eq!(fs::read(&to).unwrap(), ARCHIVE);
}

#[test]
fn anything_the_mirror_serves_unsigned_or_changed_is_refused() {
    let key = &*KEY;
    let (other, _) = SigningKey::generate().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let list = list_while_hidden(cache.path());
    let good = nightly_files();
    let (_, sha256) = nightly_digest(&list, &good, key).unwrap();

    // A changed archive fails its signed checksum and is never kept.
    let to = cache.path().join("download");
    let changed = b"the nightly's archive, changed".as_slice();
    assert!(save_checked(changed, 0, GAME, &sha256, &to, &|_| {}).is_err());
    assert!(!to.exists());

    let with = |name: &str, bytes: Option<&[u8]>| {
        let mut files = good.clone();
        let url = format!("{BASE}/nightly/{name}");
        match bytes {
            Some(bytes) => files.insert(url, bytes.to_vec()),
            None => files.remove(&url),
        };
        files
    };
    // Changed checksums, no signature for the version, one by another key: refused.
    let forged = horizon_release_sign::sums_file(&[(
        GAME.to_owned(),
        horizon_release_sign::sha256_hex(changed),
    )]);
    let resigned = other.sign(VERSION, forged.as_bytes());
    for files in [
        with(SUMS, Some(forged.as_bytes())),
        with(SIGNATURE_V2, None),
        with(SUMS, Some(forged.as_bytes()))
            .into_iter()
            .chain([(
                format!("{BASE}/nightly/{SIGNATURE_V2}"),
                resigned.clone().into_bytes(),
            )])
            .collect(),
    ] {
        assert!(nightly_digest(&list, &files, key).is_err());
    }
    // The channel's old SHA256SUMS.sig alone doesn't sign a Nightly.
    let channel_only = with(SIGNATURE_V2, None)
        .into_iter()
        .chain([(
            format!("{BASE}/nightly/{SIGNATURE}"),
            key.sign(
                "nightly",
                good[&format!("{BASE}/nightly/{SUMS}")].as_slice(),
            )
            .into_bytes(),
        )])
        .collect();
    assert!(nightly_digest(&list, &channel_only, key).is_err());

    // A list whose title names another build: its files aren't signed for that version.
    let mut retitled = list.clone();
    retitled[0]["name"] = "Nightly 2026-11-23 · 0123abc".into();
    let error = nightly_digest(&retitled, &good, key).unwrap_err();
    assert!(error.contains("2026-11-23"), "{error}");

    // A release with checksums and no SHA256SUMS.sig.
    let sums = horizon_release_sign::sums_file(&[(GAME.to_owned(), "a".repeat(64))]);
    let unsigned = BTreeMap::from([(format!("{BASE}/v9.9.9/{SUMS}"), sums.into_bytes())]);
    let error = crate::signed::digest("v9.9.9", GAME, &[key.public()], hidden_get(&unsigned, true))
        .unwrap_err();
    assert!(error.contains("not signed"), "{error}");
}

#[test]
fn github_wins_when_it_answers() {
    let cache = tempfile::tempdir().unwrap();
    let github = serde_json::json!([{"tag_name": "nightly", "name": "from GitHub"}]);
    let got = json_with_sources(
        LIST,
        cache.path(),
        1,
        false,
        |_, _| Answer::Fresh(github.clone(), Some("\"e\"".into())),
        never("Kira's mirror"),
        |_| panic!("the download mirror must not be asked"),
        || panic!("visibility must not be asked"),
    )
    .unwrap();
    assert_eq!(got, Some(github));
    // A file GitHub has is GitHub's.
    let got = signed_file(
        &format!("https://github.com/{REPO}/releases/download/nightly/{GAME}"),
        Some(BASE),
        &listed(),
        |u| {
            assert!(u.starts_with("https://github.com/"), "{u}");
            Ok(Some(u.as_bytes().to_vec()))
        },
        |_| panic!("the mirror must not be asked"),
        || panic!("visibility must not be asked"),
    )
    .unwrap();
    assert!(got.unwrap().starts_with(b"https://github.com/"));
}

#[test]
fn a_release_github_deleted_stays_gone() {
    let cache = tempfile::tempdir().unwrap();
    // GitHub shows the repository and has no such tag: the mirror's copy isn't asked.
    let got = json_with_sources(
        NIGHTLY_TAG,
        cache.path(),
        1,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        |_| panic!("the download mirror must not be asked"),
        || false,
    )
    .unwrap();
    assert_eq!(got, None);
    let got = signed_file(
        &format!("https://github.com/{REPO}/releases/download/nightly/{GAME}"),
        Some(BASE),
        &listed(),
        |u| {
            assert!(u.starts_with("https://github.com/"), "{u}");
            Ok(None::<Vec<u8>>)
        },
        |_| panic!("the mirror must not be asked"),
        || false,
    )
    .unwrap();
    assert_eq!(got, None);
}

#[test]
fn a_release_deleted_while_hidden_stays_gone_once_github_shows_the_repository() {
    use crate::release_mirror::remembered;
    use std::time::{Duration, Instant};
    let cache = tempfile::tempdir().unwrap();
    // While GitHub hides the repository the mirror answers, and its answer is saved.
    let got = json_with_sources(
        NIGHTLY_TAG,
        cache.path(),
        1,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        mirror_answer,
        || true,
    )
    .unwrap();
    assert_eq!(got.unwrap()["name"], TITLE);
    // "Hidden" was found 31 s ago: it is asked again, and GitHub shows the repository now.
    let start = Instant::now();
    let mut known = Some((start, true));
    let now = start + Duration::from_secs(31);
    let shown = !remembered(&mut known, now, || Some(false));
    assert!(shown);
    // GitHub answers 404 for the deleted tag. The copy the mirror gave is still "fresh" by its
    // age, and is not the answer.
    let got = json_with_sources(
        NIGHTLY_TAG,
        cache.path(),
        2,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        |_| panic!("the download mirror must not be asked"),
        || false,
    )
    .unwrap();
    assert_eq!(got, None);
    // Nor when GitHub can't be reached at all, or the mirror is turned off (`hidden` false too).
    let error = json_with_sources(
        NIGHTLY_TAG,
        cache.path(),
        2,
        false,
        |_, _| Answer::Failed("No connection".into()),
        |_| Answer::Failed("No connection".into()),
        |_| panic!("the download mirror must not be asked"),
        || false,
    );
    assert!(error.is_err(), "{error:?}");
    // "Hidden" is believed for 30 s at most; "shown" for as long as a saved answer.
    let mut known = Some((start, true));
    assert!(remembered(
        &mut known,
        start + Duration::from_secs(29),
        || panic!("asked")
    ));
    let mut known = Some((start, false));
    let later = start + Duration::from_secs(crate::github::FRESH_SECS - 1);
    assert!(!remembered(&mut known, later, || panic!("asked")));
}

#[test]
fn hidden_github_with_the_mirror_down_is_an_error_not_an_empty_list() {
    let cache = tempfile::tempdir().unwrap();
    let down = |_: &str| Some(Answer::Failed("No connection: mirror.test".into()));
    let error = json_with_sources(
        LIST,
        cache.path(),
        1,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        down,
        || true,
    )
    .unwrap_err();
    assert!(error.contains("mirror.test"), "{error}");
    // With a list kept from before, that one.
    list_while_hidden(cache.path());
    let kept = json_with_sources(
        LIST,
        cache.path(),
        1 + crate::github::FRESH_SECS,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        down,
        || true,
    )
    .unwrap();
    assert_eq!(kept, Some(listed_index()));
}

#[test]
fn only_a_reachable_github_is_asked_whether_it_hides_the_repository() {
    let cache = tempfile::tempdir().unwrap();
    // Rate-limited while hidden: Kira's mirror reads GitHub too, so the download mirror answers.
    let got = json_with_sources(
        LIST,
        cache.path(),
        1,
        true,
        |_, _| Answer::RateLimited,
        never("Kira's mirror"),
        mirror_answer,
        || true,
    )
    .unwrap();
    assert_eq!(got, Some(listed_index()));
    // No connection to GitHub: visibility can't be told, Kira's mirror is asked as before.
    let cache = tempfile::tempdir().unwrap();
    let got = json_with_sources(
        LIST,
        cache.path(),
        1,
        true,
        |_, _| Answer::Failed("No connection".into()),
        |_| Answer::Fresh(serde_json::json!([]), None),
        |_| panic!("the download mirror must not be asked"),
        || panic!("visibility must not be asked"),
    )
    .unwrap();
    assert_eq!(got, Some(serde_json::json!([])));
    // Another repository's 404 is its answer.
    let got = json_with_sources(
        "https://api.github.com/repos/someone/mod/releases/latest",
        cache.path(),
        1,
        true,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        |_| panic!("the download mirror must not be asked"),
        || panic!("visibility must not be asked"),
    )
    .unwrap();
    assert_eq!(got, None);
}

#[test]
fn the_mirror_answers_the_list_and_releases_by_tag_from_one_index() {
    let api = format!("https://api.github.com/repos/{REPO}/releases");
    let fresh = |answer: Option<Answer>| match answer {
        Some(Answer::Fresh(body, None)) => body,
        other => panic!("{other:?}"),
    };
    assert_eq!(fresh(mirror_answer(LIST)), listed_index());
    // The index holds every release: a later page has none, so a reader that pages stops.
    let page = api_answer(
        &format!("{LIST}&page=2"),
        BASE,
        &listed(),
        never("the index"),
    );
    assert_eq!(fresh(page), serde_json::json!([]));
    assert_eq!(
        fresh(mirror_answer(&format!("{api}/tags/nightly")))["id"],
        1
    );
    // A release the index has but the launcher doesn't list is as absent as one it lacks.
    for tag in ["launcher@0.2.108", "v0.2.50"] {
        assert!(
            matches!(
                mirror_answer(&format!("{api}/tags/{tag}")),
                Some(Answer::NotFound)
            ),
            "{tag}"
        );
    }
    for unserved in [
        format!("{api}/latest"),
        format!("{api}/tags/a/b"),
        format!("https://api.github.com/repos/{REPO}/commits/main"),
        format!("https://api.github.com/repos/{REPO}/git/matching-refs/tags/launcher@"),
        "https://api.github.com/repos/someone/mod/releases".to_owned(),
    ] {
        assert!(
            api_answer(&unserved, BASE, &listed(), never("the index")).is_none(),
            "{unserved}"
        );
    }
    // An index that is missing or not a list is the mirror failing, never "no releases".
    assert!(matches!(
        api_answer(LIST, BASE, &listed(), |_| Answer::NotFound),
        Some(Answer::Failed(_))
    ));
    assert!(matches!(
        api_answer(LIST, BASE, &listed(), |_| Answer::Fresh(
            serde_json::json!({}),
            None
        )),
        Some(Answer::Failed(_))
    ));
}

#[test]
fn only_horizons_release_files_have_a_mirror_address() {
    assert_eq!(
        file_url(
            &format!("https://github.com/{REPO}/releases/download/nightly/SHA256SUMS"),
            BASE,
            &listed()
        )
        .as_deref(),
        Some("https://mirror.test/nightly/SHA256SUMS")
    );
    for other in [
        "https://github.com/horizon-rust/horizon-mixins/releases/download/v1/x",
        "https://github.com/ludovic111/horizon-mods/releases/download/v1/x",
        "https://codeload.github.com/horizon-rust/horizon/tar.gz/main",
        "https://github.com/horizon-rust/horizon/releases/download/",
        "https://github.com/horizon-rust/horizon/releases/download/nightly/",
    ] {
        assert_eq!(file_url(other, BASE, &listed()), None, "{other}");
    }
    // Without a base, or for any other file, a 404 stays a 404.
    let missing = |u: &str| {
        assert!(u.starts_with("https://github.com/"), "{u}");
        Ok(None::<Vec<u8>>)
    };
    let url = format!("https://github.com/{REPO}/releases/download/nightly/{GAME}");
    let no_mirror =
        |_: &str| -> Result<Option<Vec<u8>>, String> { panic!("the mirror must not be asked") };
    assert_eq!(
        signed_file(&url, None, &listed(), missing, no_mirror, || true).unwrap(),
        None
    );
    let mixins = "https://github.com/horizon-rust/horizon-mixins/releases/download/v1/x";
    assert_eq!(
        signed_file(mixins, Some(BASE), &listed(), missing, no_mirror, || true).unwrap(),
        None
    );
}

#[test]
fn a_mirror_build_updates_only_to_a_newer_signed_launcher() {
    let own = own_tag_of(Some("launcher@0.2.109-mirror.1"), Some("0.2.109-mirror.1"));
    assert_eq!(own, "launcher@0.2.109-mirror.1");
    let launcher = |tag: &str| Release {
        tag: tag.into(),
        name: String::new(),
        body: String::new(),
        date: String::new(),
        time: String::new(),
        asset: Some((
            format!("https://github.com/{REPO}/releases/download/{tag}/x"),
            1,
        )),
        prerelease: false,
        nightly: None,
    };
    // Never back to the release without the mirror, nor to itself.
    for tag in [
        "launcher@0.2.108",
        "launcher@0.2.109-mirror.1",
        "launcher-v9.9.9",
    ] {
        assert!(
            launcher_update_from(&[launcher(tag)], &own).is_none(),
            "{tag}"
        );
    }
    // The next official release (signed, checked as every update is) replaces it.
    for tag in ["launcher@0.2.109", "launcher@0.3.0"] {
        assert_eq!(
            launcher_update_from(&[launcher(tag)], &own).map(|r| r.tag),
            Some(tag.to_owned())
        );
    }
}

/// A local server that answers every request with a redirect to `to`, and the address it listens on.
fn redirecting(to: &str) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let to = to.to_owned();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let _ = stream.read(&mut [0; 4096]);
            let _ = write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    });
    address
}

#[test]
fn a_redirect_from_the_mirror_is_never_followed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    // Where the redirect points: a request reaching it is the bug.
    let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let to = format!("http://{}/secret", target.local_addr().unwrap());
    let reached = Arc::new(AtomicUsize::new(0));
    let count = reached.clone();
    std::thread::spawn(move || {
        for _ in target.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    let mirror = redirecting(&to);
    let file = crate::release_mirror::get(&format!("{mirror}/nightly/{SUMS}"));
    assert!(
        file.as_ref().is_err_and(|e| e.contains("redirect")),
        "{:?}",
        file.map(|r| r.map(|r| r.status()))
    );
    let index = crate::github::mirror_index(&format!("{mirror}/releases.json"));
    assert!(
        matches!(&index, Answer::Failed(e) if e.contains("redirect")),
        "{index:?}"
    );
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(reached.load(Ordering::SeqCst), 0);
}

#[test]
fn only_the_listed_releases_have_a_mirror_address() {
    let file = |tag: &str| format!("https://github.com/{REPO}/releases/download/{tag}/x.tar.gz");
    for tag in [
        "nightly",
        "v0.2.97",
        "sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7",
    ] {
        assert!(file_url(&file(tag), BASE, RELEASES).is_some(), "{tag}");
    }
    for tag in [
        "nightly-2026-11-22",
        "nightly-2026-11-22-f1bb66f",
        "v0.2.96",
        "v0.2.98",
        "v2026.10.12",
        "sdk-0123456789abcdef0123456789abcdef01234567",
        "launcher@0.2.108",
        "launcher@0.2.109",
        "mixins-tool-0123456789ab-0123456789ab",
        "snapshot-2026-11-13-0c02067",
        "mod-index-nightly-2026-11-22-f1bb66f",
        "launcher-v0.16.0",
        "anything",
    ] {
        assert_eq!(file_url(&file(tag), BASE, RELEASES), None, "{tag}");
    }
    // A release off the list, whichever call reads it with whatever metadata (Kira's, a release
    // read earlier), is GitHub's answer alone.
    for tag in ["mixins-tool-0123456789ab-0123456789ab", "v0.2.98"] {
        let got = signed_file(
            &file(tag),
            Some(BASE),
            RELEASES,
            |_| Ok(None::<Vec<u8>>),
            |_| panic!("the mirror must not be asked"),
            || true,
        );
        assert_eq!(got.unwrap(), None, "{tag}");
    }
}

#[test]
fn the_listed_releases_are_githubs_and_verify_under_the_release_keys() {
    // The SHA-256 of GitHub's own SHA256SUMS of each release (compared with GitHub's file and
    // the mirror's, 2026-12-02): the built-in copies are those files.
    let githubs = [
        (
            "nightly",
            "96bcc79f820b24793a07600f10da9a4f62421845d7800114143b6e02fad196ae",
        ),
        (
            "v0.2.97",
            "d727b5c3970b05ed025baa06bde9e889068980c323231c760584e22f06138cd2",
        ),
        (
            "sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7",
            "f59a1750c01171d5c18384757c55779dbaa9c19376e2697a7a5c8d568681cdef",
        ),
    ];
    assert_eq!(RELEASES.len(), githubs.len());
    let keys = horizon_release_sign::trusted_keys_for(REPO);
    for (tag, sha256) in githubs {
        let listed = RELEASES.iter().find(|l| l.tag == tag).expect(tag);
        assert_eq!(
            horizon_release_sign::sha256_hex(listed.sums),
            sha256,
            "{tag}"
        );
        // Signed by the release key for exactly the listed build.
        let signature = std::str::from_utf8(listed.signature.1).unwrap();
        horizon_release_sign::verify(listed.identity, listed.sums, signature, &keys)
            .unwrap_or_else(|e| panic!("{tag}: {e}"));
    }
    // No launcher release: this build never updates itself from the mirror.
    assert!(RELEASES.iter().all(|l| !is_launcher_tag(l.tag)));

    // The SDK's index is pinned by its SHA256SUMS, and so is every slice that index lists, with
    // the SHA-256 the index gives it: a slice from the mirror is bound to the pinned index.
    let sdk = &RELEASES[2];
    let index = include_bytes!(
        "../../release-mirror/sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7/sdk.json"
    );
    assert_eq!(
        crate::release_mirror::pin(sdk, "sdk.json"),
        Some(crate::release_mirror::Pin::Sha256(
            horizon_release_sign::sha256_hex(index)
        ))
    );
    let index: serde_json::Value = serde_json::from_slice(index).unwrap();
    let assets = index["assets"].as_object().unwrap();
    assert!(!assets.is_empty());
    for (name, asset) in assets {
        assert_eq!(
            crate::release_mirror::pin(sdk, name),
            Some(crate::release_mirror::Pin::Sha256(
                asset["sha256"].as_str().unwrap().to_owned()
            )),
            "{name}"
        );
    }
}

/// `releases.json` as a mirror might serve it beside the listed Nightly: newer releases, a launcher
/// and a dated Nightly, all genuine and signed, none of them listed.
fn index_with_unlisted() -> serde_json::Value {
    let mut list = index();
    let release = |tag: &str, title: &str, prerelease: bool| {
        serde_json::json!({"tag_name": tag, "name": title, "prerelease": prerelease,
            "published_at": "2031-01-01T00:00:00Z", "body": "",
            "assets": [{"name": GAME, "size": 1, "browser_download_url": "x"},
                       {"name": LAUNCHER_ASSET.unwrap_or("none"), "size": 1, "browser_download_url": "x"}]})
    };
    let array = list.as_array_mut().unwrap();
    array.insert(0, release("v0.2.98", "Horizon 0.2.98", false));
    array.insert(
        0,
        release("launcher@0.2.200", "Horizon launcher 0.2.200", false),
    );
    array.insert(
        0,
        release("nightly-2026-11-30", "Nightly 2026-11-30 · 0123abc", true),
    );
    // The listed Nightly with a later publication time than GitHub's.
    array.last_mut().unwrap()["published_at"] = "2031-01-01T00:00:00Z".into();
    list
}

#[test]
fn a_release_off_the_list_is_invisible_to_every_reader() {
    let cache = tempfile::tempdir().unwrap();
    let list = json_with_sources(
        LIST,
        cache.path(),
        1,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        |url| {
            api_answer(url, BASE, &listed(), |_| {
                Answer::Fresh(index_with_unlisted(), None)
            })
        },
        || true,
    )
    .unwrap()
    .unwrap();
    // Only the listed Nightly, with GitHub's publication time, not the mirror's.
    assert_eq!(list, listed_index());
    // So whatever picks a build from the list picks it: Versions and the CLI, the updater, Home's
    // Stable update and a new instance's download (the Stable target).
    let releases = game_releases_with(&list, Some(GAME), None);
    let tags: Vec<_> = releases.iter().map(|r| r.tag.as_str()).collect();
    assert_eq!(tags, [VERSION]);
    assert_eq!(
        horizon_update(&releases, &[]).map(|r| r.tag),
        Some(VERSION.to_owned())
    );
    assert_eq!(
        crate::nightly::stable_target(&releases).map(|r| r.tag),
        Some(VERSION.to_owned())
    );
    assert_eq!(
        crate::nightly::stable_offer(&releases, &[], None).map(|r| r.tag),
        Some(VERSION.to_owned())
    );
    // No launcher on it: no self-update from the mirror.
    let launchers = launcher_releases_in_with(&list, &own_tag(), |_| Ok(None));
    assert!(launchers.iter().all(|r| r.asset.is_none()), "{launchers:?}");
    // Asked by tag, the unlisted ones are absent.
    for tag in ["v0.2.98", "launcher@0.2.200", "nightly-2026-11-30"] {
        let url = format!("https://api.github.com/repos/{REPO}/releases/tags/{tag}");
        let answer = api_answer(&url, BASE, &listed(), |_| {
            Answer::Fresh(index_with_unlisted(), None)
        });
        assert!(matches!(answer, Some(Answer::NotFound)), "{tag}");
    }
}

#[test]
fn a_listed_tag_serving_another_signed_build_is_refused() {
    let key = &*KEY;
    let other_version = "nightly-2026-11-21-f037744";
    let other_title = "Nightly 2026-11-21 · f037744";
    // In the list: the Nightly titled as another build isn't shown, nor found by its tag.
    let mut retitled = index();
    retitled[1]["name"] = other_title.into();
    let answer = api_answer(LIST, BASE, &listed(), |_| {
        Answer::Fresh(retitled.clone(), None)
    });
    assert!(
        matches!(&answer, Some(Answer::Fresh(list, None)) if list == &serde_json::json!([])),
        "{answer:?}"
    );
    // In its files, whatever the metadata came from (Kira's mirror, a release read earlier): the
    // mirror's `nightly` holds another build, genuinely signed for its own version.
    let other_archive = b"another nightly's archive".as_slice();
    let other_sums = horizon_release_sign::sums_file(&[(
        GAME.to_owned(),
        horizon_release_sign::sha256_hex(other_archive),
    )]);
    let replayed = BTreeMap::from([
        (format!("{BASE}/nightly/{GAME}"), other_archive.to_vec()),
        (
            format!("{BASE}/nightly/{SUMS}"),
            other_sums.clone().into_bytes(),
        ),
        (
            format!("{BASE}/nightly/{SIGNATURE_V2}"),
            key.sign(other_version, other_sums.as_bytes()).into_bytes(),
        ),
    ]);
    for version in [other_version, VERSION] {
        let error = crate::signed::build_digest(
            "nightly",
            version,
            GAME,
            &[key.public()],
            hidden_get(&replayed, true),
        )
        .unwrap_err();
        assert!(error.contains("is not that file"), "{version}: {error}");
    }
    // The listed build itself installs.
    crate::signed::build_digest(
        "nightly",
        VERSION,
        GAME,
        &[key.public()],
        hidden_get(&nightly_files(), true),
    )
    .unwrap();
}

/// A mirror file as `backend::get_signed_release_file` hands it on.
fn fetched(bytes: &[u8]) -> crate::release_mirror::Fetched {
    crate::release_mirror::Fetched {
        reader: Box::new(std::io::Cursor::new(bytes.to_vec())),
        length: Some(bytes.len() as u64),
    }
}

/// What a caller reads of `file`, to its end.
fn read_all(file: crate::release_mirror::Fetched) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut reader = file.reader;
    reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

#[test]
fn what_the_caller_reads_from_the_mirror_is_what_was_checked() {
    use crate::release_mirror::{Body, Pin};
    let url = "https://mirror.test/nightly/x";
    // Checksums and signatures: compared whole before the caller sees a byte.
    let sums = NIGHTLY_SUMS.as_bytes();
    let read = read_all(fetched(sums).bound(Pin::Bytes(sums), url).unwrap()).unwrap();
    assert_eq!(read, sums);
    let error = fetched(b"0000  other\n")
        .bound(Pin::Bytes(sums), url)
        .err()
        .unwrap();
    assert!(error.contains("is not that file"), "{error}");
    // Longer than the pinned file: refused too, not cut to fit.
    let longer = [sums, b"\n"].concat();
    assert!(fetched(&longer).bound(Pin::Bytes(sums), url).is_err());
    // An archive: hashed as it is read; its end is an error unless the SHA-256 holds, and a held
    // end stays an end.
    let pin = || Pin::Sha256(horizon_release_sign::sha256_hex(ARCHIVE));
    let mut reader = fetched(ARCHIVE).bound(pin(), url).unwrap().reader;
    let mut read = Vec::new();
    reader.read_to_end(&mut read).unwrap();
    assert_eq!(read, ARCHIVE);
    assert_eq!(reader.read(&mut [0; 8]).unwrap(), 0);
    let error = read_all(fetched(b"another archive").bound(pin(), url).unwrap()).unwrap_err();
    assert!(error.contains("is not that file"), "{error}");
    // `download` saves it only once all of it is read and checked.
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("download");
    let other = b"another archive".as_slice();
    let error = save_checked(
        fetched(other).bound(pin(), url).unwrap().reader,
        0,
        GAME,
        &horizon_release_sign::sha256_hex(other),
        &to,
        &|_| {},
    )
    .unwrap_err();
    assert!(error.contains("is not that file"), "{error}");
    assert!(!to.exists());
}

/// The Nightly's files when GitHub serves checksums of another build of `nightly`, validly signed
/// for that build, and 404s its archive; and the mirror holds that other build's archive.
#[test]
fn checksums_from_github_never_authorize_a_file_from_the_mirror() {
    let key = &*KEY;
    let other_version = "nightly-2026-11-21-f037744";
    let other_archive = b"another nightly's archive".as_slice();
    let other_sums = horizon_release_sign::sums_file(&[(
        GAME.to_owned(),
        horizon_release_sign::sha256_hex(other_archive),
    )]);
    let other_signature = key.sign(other_version, other_sums.as_bytes());
    let github = |url: &str| -> Result<Option<Vec<u8>>, String> {
        let file = url.rsplit('/').next().unwrap();
        Ok(match file {
            SUMS => Some(other_sums.clone().into_bytes()),
            SIGNATURE_V2 => Some(other_signature.clone().into_bytes()),
            _ => None,
        })
    };
    let mirror_files = BTreeMap::from([(format!("{BASE}/nightly/{GAME}"), other_archive.to_vec())]);
    let read = |url: &str| {
        signed_file(
            url,
            Some(BASE),
            &listed(),
            github,
            |u| Ok(mirror_files.get(u).cloned()),
            || true,
        )
    };
    // GitHub's checksums are genuine for that build: the archive's SHA-256 comes from them.
    let sha256 =
        crate::signed::build_digest("nightly", other_version, GAME, &[key.public()], read).unwrap();
    assert_eq!(sha256, horizon_release_sign::sha256_hex(other_archive));
    // The archive itself comes from the mirror, and is not the pinned build's: refused.
    let archive = format!("https://github.com/{REPO}/releases/download/nightly/{GAME}");
    let error = read(&archive).unwrap_err();
    assert!(error.contains("is not that file"), "{error}");
    // As `download` streams it.
    let streamed = signed_file(
        &archive,
        Some(BASE),
        &listed(),
        |_| Ok(None),
        |u| Ok(mirror_files.get(u).map(|b| fetched(b))),
        || true,
    )
    .unwrap()
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("download");
    let error = save_checked(streamed.reader, 0, GAME, &sha256, &to, &|_| {}).unwrap_err();
    assert!(error.contains("is not that file"), "{error}");
    assert!(!to.exists());
    // The pinned build's archive from the mirror still installs.
    let files = nightly_files();
    let pinned = signed_file(
        &archive,
        Some(BASE),
        &listed(),
        |_| Ok(None),
        |u| Ok(files.get(u).map(|b| fetched(b))),
        || true,
    )
    .unwrap()
    .unwrap();
    let sha256 = horizon_release_sign::sha256_hex(ARCHIVE);
    save_checked(pinned.reader, 0, GAME, &sha256, &to, &|_| {}).unwrap();
    assert_eq!(fs::read(&to).unwrap(), ARCHIVE);
}

#[test]
fn an_sdk_index_from_elsewhere_never_authorizes_a_slice_from_the_mirror() {
    let sdk = "sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7";
    let slice = |name: &str| format!("https://github.com/{REPO}/releases/download/{sdk}/{name}");
    // A kept or GitHub-read index naming another slice of that name: the mirror's bytes must be
    // the pinned slice, whatever that index says.
    let pinned = "runtime-x86_64-unknown-linux-gnu.tar.xz";
    let other = b"a slice of another index".as_slice();
    let got = signed_file(
        &slice(pinned),
        Some(BASE),
        RELEASES,
        |_| Ok(None),
        |_| Ok(Some(other.to_vec())),
        || true,
    );
    assert!(
        got.as_ref().is_err_and(|e| e.contains("is not that file")),
        "{got:?}"
    );
    // A slice the pinned index doesn't list is never read from the mirror.
    for name in ["runtime-riscv64gc-unknown-linux-gnu.tar.xz", "anything"] {
        let got = signed_file(
            &slice(name),
            Some(BASE),
            RELEASES,
            |_| Ok(None::<Vec<u8>>),
            |_| panic!("the mirror must not be asked"),
            || true,
        );
        assert_eq!(got.unwrap(), None, "{name}");
    }
    // Nor is any file of a listed game release that its pinned checksums don't list.
    let unlisted = format!("https://github.com/{REPO}/releases/download/nightly/SHA256SUMS.sig");
    let got = signed_file(
        &unlisted,
        Some(BASE),
        RELEASES,
        |_| Ok(None::<Vec<u8>>),
        |_| panic!("the mirror must not be asked"),
        || true,
    );
    assert_eq!(got.unwrap(), None);
}

#[test]
fn a_saved_mirror_answer_offers_only_the_listed_releases() {
    let cache = tempfile::tempdir().unwrap();
    // Saved by a build with another list: everything the mirror's index has.
    let saved = json_with_sources(
        LIST,
        cache.path(),
        1,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        |_| Some(Answer::Fresh(index_with_unlisted(), None)),
        || true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(saved, index_with_unlisted());
    // Read again while fresh, and as the last resort with the mirror down: only the listed one.
    for now in [2, 2 + crate::github::FRESH_SECS] {
        let kept = json_with_sources(
            LIST,
            cache.path(),
            now,
            false,
            |_, _| Answer::NotFound,
            never("Kira's mirror"),
            |_| Some(Answer::Failed("mirror down".into())),
            || true,
        )
        .unwrap();
        assert_eq!(kept, Some(listed_index()), "{now}");
    }
    // A release saved by its tag that isn't listed is no answer.
    let tag = format!("https://api.github.com/repos/{REPO}/releases/tags/v0.2.98");
    let v0_2_98 = index_with_unlisted()[2].clone();
    assert_eq!(v0_2_98["tag_name"], "v0.2.98");
    json_with_sources(
        &tag,
        cache.path(),
        1,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        |_| Some(Answer::Fresh(v0_2_98.clone(), None)),
        || true,
    )
    .unwrap()
    .unwrap();
    let kept = json_with_sources(
        &tag,
        cache.path(),
        2,
        false,
        |_, _| Answer::NotFound,
        never("Kira's mirror"),
        |_| None,
        || true,
    )
    .unwrap();
    assert_eq!(kept, None);
}

mod frozen {
    use crate::release_mirror::{frozen_copy_with, frozen_in, frozen_table, Frozen};
    use std::cell::Cell;
    use std::io::Read;

    const INDEX: &str = "https://horizon-rust.github.io/horizon-mods/index.json";
    const BODY: &[u8] = b"{\"schema\": 1}";
    const MIXINS: &str = "https://codeload.github.com/horizon-rust/horizon-mixins/tar.gz/e59da9094f0c2fdda6c627fe9eff22dec6a906f0";

    fn table() -> String {
        let sha = horizon_release_sign::sha256_hex(BODY);
        format!(
            "{sha} {n} mods/pages/index.json\n\
             {sha} {n} mods/releases/zoom-0.2.0/zoom.hmod\n\
             {sha} {n} source/horizon-mixins/e59da9094f0c2fdda6c627fe9eff22dec6a906f0.tar.gz\n",
            n = BODY.len()
        )
    }

    fn body(bytes: &'static [u8]) -> Box<dyn Read + Send> {
        Box::new(bytes)
    }

    /// The copy of `url` with GitHub hidden or not, from a mirror serving `served`; with what was
    /// asked of the mirror and whether GitHub was asked if it hides the repository.
    fn copy(
        url: &str,
        hidden: bool,
        served: Option<&'static [u8]>,
    ) -> (Result<Option<Vec<u8>>, String>, Vec<String>, bool) {
        let asked = std::cell::RefCell::new(Vec::new());
        let probed = Cell::new(false);
        let got = frozen_copy_with(
            &table(),
            url,
            Some("https://mirror.test"),
            || {
                probed.set(true);
                hidden
            },
            |at| {
                asked.borrow_mut().push(at.to_owned());
                Ok(served.map(body))
            },
        );
        (got, asked.into_inner(), probed.get())
    }

    #[test]
    fn a_listed_object_is_its_frozen_bytes_while_github_hides_horizon() {
        let (got, asked, _) = copy(INDEX, true, Some(BODY));
        assert_eq!(got, Ok(Some(BODY.to_vec())));
        assert_eq!(asked, ["https://mirror.test/mods/pages/index.json"]);
        let (got, asked, _) = copy(MIXINS, true, Some(BODY));
        assert_eq!(got, Ok(Some(BODY.to_vec())));
        assert_eq!(
            asked,
            ["https://mirror.test/source/horizon-mixins/e59da9094f0c2fdda6c627fe9eff22dec6a906f0.tar.gz"]
        );
        // An icon's address carries its SHA-256's start.
        let versioned = format!(
            "{INDEX}?v={}",
            &horizon_release_sign::sha256_hex(BODY)[..12]
        );
        assert_eq!(
            copy(&versioned, true, Some(BODY)).0,
            Ok(Some(BODY.to_vec()))
        );
        let file =
            "https://github.com/horizon-rust/horizon-mods/releases/download/zoom-0.2.0/zoom.hmod";
        assert_eq!(copy(file, true, Some(BODY)).0, Ok(Some(BODY.to_vec())));
    }

    #[test]
    fn the_mirror_is_never_asked_while_github_shows_horizon() {
        let (got, asked, probed) = copy(INDEX, false, Some(BODY));
        assert_eq!(got, Ok(None));
        assert!(probed && asked.is_empty());
    }

    #[test]
    fn an_unlisted_address_is_never_asked_of_the_mirror_nor_probed() {
        for url in [
            "https://horizon-rust.github.io/horizon-mods/icons/zoom.png",
            "https://github.com/horizon-rust/horizon-mods/releases/download/zoom-0.2.1/zoom.hmod",
            "https://github.com/horizon-rust/horizon-mods/releases/download/zoom-0.2.0/zoom.hmod?x",
            "https://horizon-rust.github.io/horizon-mods/index.json?v=",
            "https://horizon-rust.github.io/horizon-mods/index.json?v=0",
            "https://horizon-rust.github.io/horizon-mods/index.json?w=1",
            "https://horizon-rust.github.io/horizon-mods/index.json#x",
            "https://codeload.github.com/horizon-rust/horizon-mixins/tar.gz/0000000000000000000000000000000000000000",
            "https://codeload.github.com/horizon-rust/horizon/tar.gz/e59da9094f0c2fdda6c627fe9eff22dec6a906f0",
            "https://cdn.modrinth.com/data/x/zoom.jar",
            "https://horizon-rust.github.io/horizon-mods/",
        ] {
            let (got, asked, probed) = copy(url, true, Some(BODY));
            assert_eq!(got, Ok(None), "{url}");
            assert!(asked.is_empty() && !probed, "{url}");
        }
        // No mirror (`HORIZON_RELEASE_MIRROR` empty): nothing is asked either.
        let probed = Cell::new(false);
        let got = frozen_copy_with(
            &table(),
            INDEX,
            None,
            || {
                probed.set(true);
                true
            },
            |_| panic!("asked"),
        );
        assert_eq!(got, Ok(None));
        assert!(!probed.get());
    }

    #[test]
    fn other_bytes_are_refused_before_the_caller_reads_one() {
        // Another body, the frozen one padded (JSON that would still parse), one cut short, none.
        for served in [
            &b"{\"schema\": 2}"[..],
            b"{\"schema\": 1}   ",
            b"{\"schema\": 1",
            b"",
        ] {
            let (got, ..) = copy(INDEX, true, Some(served));
            assert!(got.is_err(), "{:?}", String::from_utf8_lossy(served));
        }
        // A listed object the mirror lacks fails; it is never "no such file".
        assert!(copy(INDEX, true, None).0.unwrap_err().contains("404"));
    }

    #[test]
    fn the_built_in_table_is_every_object_once_in_plain_form() {
        let table = include_str!("../../release-mirror/frozen.txt");
        let objects: Vec<Frozen> = frozen_table(table).collect();
        assert_eq!(objects.len(), table.lines().count());
        let mut keys: Vec<&str> = objects.iter().map(|f| f.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), objects.len());
        // The registry's index, the horizon-mixins source the launcher pins and Horizon's source
        // at the listed SDK's commit are among them.
        assert!(frozen_in(table, INDEX).is_some());
        let mixins = format!(
            "https://codeload.github.com/horizon-rust/horizon-mixins/tar.gz/{}",
            crate::native_mods::MIXINS_REV
        );
        assert!(frozen_in(table, &mixins).is_some());
        let sdk = crate::release_mirror::RELEASES
            .iter()
            .find_map(|r| r.tag.strip_prefix("sdk-"))
            .unwrap();
        assert!(frozen_in(
            table,
            &format!("https://codeload.github.com/horizon-rust/horizon/tar.gz/{sdk}")
        )
        .is_some());
    }

    #[test]
    fn a_malformed_line_lists_nothing() {
        let sha = "a".repeat(64);
        for line in [
            format!("{sha} 1 mods/../x"),
            format!("{sha} 1 /mods/x"),
            format!("{sha} 1 mods//x"),
            format!("{sha} 1 mods/x y"),
            format!("{} 1 mods/x", "A".repeat(64)),
            format!("{sha} -1 mods/x"),
            format!("{sha} 1 mods/x?y"),
        ] {
            assert_eq!(frozen_table(&line).count(), 0, "{line}");
        }
    }
}

/// A game build of ours, which only the signed mirror catalog lists: listed under its own tag (never
/// renamed from its title, so it is never an official Nightly's version), as the current build and
/// an update, newest by its date.
#[test]
fn a_catalog_build_is_listed_as_itself_and_is_the_update() {
    let ours = "nightly-2026-12-03-8c40222-mirror.1";
    let list = serde_json::json!([
        {"tag_name": "nightly", "name": TITLE, "prerelease": true,
         "published_at": "2026-11-22T21:01:10Z", "assets": [{"name": GAME, "size": 9}]},
        {"tag_name": ours, "name": "Nightly 2026-12-03 · 8c40222 (mirror build 1)", "prerelease": false,
         "published_at": "2026-12-03T17:00:00Z", "assets": [{"name": GAME, "size": 9}]},
    ]);
    let releases = game_releases_with(&list, Some(GAME), None);
    assert_eq!(releases[0].tag, ours);
    assert_eq!(releases[0].nightly.as_deref(), Some(ours));
    assert!(!releases[0].prerelease);
    assert_eq!(releases[1].tag, VERSION);
    // The update from the official Nightly, and none once it is in.
    let installed = vec![VERSION.to_owned()];
    assert_eq!(horizon_update(&releases, &installed).unwrap().tag, ours);
    let installed = vec![VERSION.to_owned(), ours.to_owned()];
    assert!(horizon_update(&releases, &installed).is_none());
}

/// `HORIZON_RELEASE_MIRROR` names the mirror, or turns it off when empty; a value that isn't an
/// http or https address with a host is refused with a message naming it, never read from (and
/// never replaced by another base). The first value is what a broken test script once set.
#[test]
fn a_mirror_address_the_launcher_cant_read_is_refused() {
    use crate::release_mirror::{base_of, BASE};
    assert_eq!(base_of(None), Ok(Some(BASE.to_owned())));
    assert_eq!(base_of(Some("".into())), Ok(None));
    assert_eq!(base_of(Some("  ".into())), Ok(None));
    assert_eq!(
        base_of(Some("http://127.0.0.1:8080/".into())),
        Ok(Some("http://127.0.0.1:8080".to_owned()))
    );
    assert_eq!(
        base_of(Some("https://mirror.example/sub".into())),
        Ok(Some("https://mirror.example/sub".to_owned()))
    );
    for bad in [
        "http://127.0.0.1:System.Diagnostics.Process (horizon-launcher)",
        "127.0.0.1:8080",
        "ftp://mirror.example",
        "file:///tmp/mirror",
        "not an address",
        "http://127.0.0.1:8080/?mirror=1",
        "https://mirror.example/sub#top",
        "http://mirror.example?",
        "http://mirror.example#",
    ] {
        let refused = base_of(Some(bad.into())).unwrap_err();
        assert!(
            refused.contains("HORIZON_RELEASE_MIRROR") && refused.contains(bad),
            "{refused}"
        );
    }
}

/// A value of `HORIZON_RELEASE_MIRROR` that isn't Unicode text is refused like any other the
/// launcher can't read, never taken for unset (the built-in mirror).
#[test]
fn a_mirror_address_that_isnt_unicode_is_refused() {
    let refused = crate::release_mirror::base_of(Some(not_unicode())).unwrap_err();
    assert!(
        refused.contains("HORIZON_RELEASE_MIRROR") && refused.contains("Unicode"),
        "{refused}"
    );
}

/// An address with a character no Unicode text has.
pub(crate) fn not_unicode() -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(b"http://mirror\xff.example".to_vec())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = "http://mirror".encode_utf16().collect();
        wide.push(0xD800);
        wide.extend(".example".encode_utf16());
        std::ffi::OsString::from_wide(&wide)
    }
}
