use super::*;
use horizon_release_sign::SigningKey;
use std::cell::RefCell;
use std::collections::HashMap;

const BASE: &str = "https://mirror.test";
const OWN: &str = "launcher@0.2.109-mirror.2";
const ASSET: &str = "horizon-launcher-linux-x86_64.tar.gz";
const ARCHIVE: &[u8] = b"the next mirror launcher";

/// A mirror serving `files` (address: bytes), recording what was asked.
struct Served {
    files: HashMap<String, Vec<u8>>,
    asked: RefCell<Vec<String>>,
}

impl Served {
    fn new(files: Vec<(String, Vec<u8>)>) -> Self {
        Self {
            files: files.into_iter().collect(),
            asked: RefCell::new(Vec::new()),
        }
    }
    fn fetch(&self, url: &str) -> Result<Option<Box<dyn Read + Send>>, String> {
        self.asked.borrow_mut().push(url.to_owned());
        Ok(self
            .files
            .get(url)
            .map(|b| Box::new(std::io::Cursor::new(b.clone())) as Box<dyn Read + Send>))
    }
}

fn key() -> SigningKey {
    SigningKey::generate().unwrap().0
}

/// Mirror launcher `tag`'s checksums for [`ARCHIVE`], signed by `key` for `signed_as`.
fn release(tag: &str, signed_as: &str, key: &SigningKey) -> Vec<(String, Vec<u8>)> {
    let sums = horizon_release_sign::sums_file(&[(
        ASSET.to_owned(),
        horizon_release_sign::sha256_hex(ARCHIVE),
    )]);
    vec![
        (mirror_url(BASE, tag, SUMS), sums.clone().into_bytes()),
        (
            mirror_url(BASE, tag, SIGNATURE),
            key.sign(signed_as, sums.as_bytes()).into_bytes(),
        ),
    ]
}

fn digest_of(
    served: &Served,
    keys: &[PublicKey],
    hidden: bool,
    tag: &str,
) -> Result<String, String> {
    let mirror = Mirror {
        base: Some(BASE),
        keys,
        own: OWN,
        hidden: &|| hidden,
        fetch: &|url| served.fetch(url),
    };
    digest_with(&mirror, tag, ASSET)
}

#[test]
fn only_numbered_mirror_prereleases_are_mirror_launchers() {
    for tag in [
        "launcher@0.2.109-mirror.3",
        "launcher@0.2.110-mirror.1",
        "launcher@1.0.0-mirror.0",
        "launcher@0.2.109-mirror.10",
    ] {
        assert!(is_mirror_launcher(tag), "{tag}");
    }
    for tag in [
        "launcher@0.2.110",
        "launcher@0.2.110-rc.1",
        "launcher@0.2.110-mirror",
        "launcher@0.2.110-mirror.",
        "launcher@0.2.110-mirror.1a",
        "launcher@0.2.110-mirror.01",
        "launcher@0.2.110-mirror.1.1",
        "launcher@0.2.110-mirror.1+x",
        "launcher@0.2-mirror.1",
        "launcher@0.02.110-mirror.1",
        "launcher-v0.2.110-mirror.1",
        "v0.2.110-mirror.1",
        "nightly",
    ] {
        assert!(!is_mirror_launcher(tag), "{tag}");
    }
}

#[test]
fn only_a_mirror_build_takes_a_newer_mirror_build_of_its_own_version() {
    assert!(newer_mirror_launcher("launcher@0.2.109-mirror.3", OWN));
    assert!(newer_mirror_launcher(
        "launcher@0.2.109-mirror.10",
        "launcher@0.2.109-mirror.9"
    ));
    // Not newer.
    for tag in [OWN, "launcher@0.2.109-mirror.1"] {
        assert!(!newer_mirror_launcher(tag, OWN), "{tag}");
    }
    // A higher (or lower) base version: never, however it sorts.
    for tag in [
        "launcher@0.2.110-mirror.1",
        "launcher@1.0.0-mirror.0",
        "launcher@0.2.108-mirror.9",
    ] {
        assert!(!newer_mirror_launcher(tag, OWN), "{tag}");
    }
    // An official launcher running: never, whatever the candidate.
    for own in [
        "launcher@0.2.109",
        "launcher@0.2.108",
        "launcher@0.2.109-rc.1",
    ] {
        for tag in ["launcher@0.2.109-mirror.3", "launcher@0.2.110-mirror.1"] {
            assert!(!newer_mirror_launcher(tag, own), "{own} {tag}");
        }
    }
    // Official launchers still outrank mirror builds of their version.
    use crate::backend::compare_launcher_versions as cmp;
    assert!(cmp("launcher@0.2.109", OWN).is_gt());
    assert!(cmp("launcher@0.2.108", OWN).is_lt());
}

#[test]
fn an_official_launcher_neither_lists_nor_takes_a_mirror_build() {
    let key = key();
    let keys = [key.public()];
    let tag = "launcher@0.2.110-mirror.1";
    let mut files = release(tag, tag, &key);
    let list = serde_json::json!([{"tag_name": tag, "name": tag, "published_at": "2026-12-03T00:00:00Z",
                                   "assets": [{"name": ASSET, "size": 9}]}]);
    files.push((format!("{BASE}/{LIST}"), serde_json::to_vec(&list).unwrap()));
    let served = Served::new(files);
    let mirror = Mirror {
        base: Some(BASE),
        keys: &keys,
        own: "launcher@0.2.109",
        hidden: &|| true,
        fetch: &|url| served.fetch(url),
    };
    assert!(releases_with(&mirror, Some(ASSET)).is_empty());
    assert!(digest_with(&mirror, tag, ASSET).is_err());
    assert!(served.asked.borrow().is_empty());
}

#[test]
fn an_older_official_listing_never_hides_a_mirror_update() {
    let r = |tag: &str| Release {
        tag: tag.into(),
        name: tag.into(),
        body: String::new(),
        date: String::new(),
        time: String::new(),
        asset: Some((format!("https://example.test/{tag}"), 9)),
        prerelease: false,
        nightly: None,
    };
    let update = |found: Vec<Release>, mirrored: Vec<Release>| {
        let all = crate::backend::with_mirrored(found, mirrored, OWN);
        crate::backend::launcher_update_from(&all, OWN).map(|r| r.tag)
    };
    // Kira or a saved answer still lists 0.2.108 while GitHub hides Horizon.
    assert_eq!(
        update(
            vec![r("launcher@0.2.108")],
            vec![r("launcher@0.2.109-mirror.3")]
        ),
        Some("launcher@0.2.109-mirror.3".into())
    );
    // An official launcher newer than the mirror build wins.
    assert_eq!(
        update(
            vec![r("launcher@0.2.109"), r("launcher@0.2.108")],
            vec![r("launcher@0.2.109-mirror.3")]
        ),
        Some("launcher@0.2.109".into())
    );
    // No mirror build: GitHub's list as it was.
    assert_eq!(update(vec![r("launcher@0.2.108")], vec![]), None);
}

/// Tags of the mirror's form that aren't well formed are no update, never official: before, a
/// mirror number past u64 failed the parse, counted as official, outranked 0.2.109 and then failed
/// to download, so 0.2.109 was never offered.
#[test]
fn a_malformed_mirror_tag_is_never_official_and_never_hides_an_official_release() {
    let odd = [
        "launcher@0.2.110-mirror.18446744073709551616",
        "launcher@0.2.110-mirror",
        "launcher@0.2.110-mirror.x",
        "launcher@0.2.110-mirror.1.2",
        "launcher@0.2.110-MIRROR.1",
        "launcher@0.2.110-Mirror.01",
        "launcher@0.2.110-mirror.1+build",
        "launcher@0.2.109-mirror.99999999999999999999",
    ];
    for tag in odd {
        assert!(is_mirror_class(tag), "{tag}");
        assert!(!may_offer(tag, OWN), "{tag}");
        assert!(!may_offer(tag, "launcher@0.2.108"), "{tag}");
        assert!(
            refused_by_rule(tag, Some("0.2.109-mirror.2")).is_some(),
            "{tag}"
        );
    }
    // Well formed, and other pre-releases: as before.
    assert!(is_mirror_class("launcher@0.2.109-mirror.3"));
    assert!(may_offer("launcher@0.2.109-mirror.3", OWN));
    for official in [
        "launcher@0.2.109",
        "launcher@0.2.110-rc.1",
        "launcher@0.2.110-mirrored.1",
    ] {
        assert!(
            !is_mirror_class(official) && may_offer(official, OWN),
            "{official}"
        );
    }
    // Through the real list and pick, for a mirror build and for an official launcher.
    let asset = crate::backend::launcher_asset().unwrap_or("unsupported");
    let release = |tag: &str| {
        serde_json::json!({"tag_name": tag, "assets": [{"name": asset, "size": 1,
            "browser_download_url": format!("https://example.test/{tag}")}]})
    };
    let mut list: Vec<serde_json::Value> = odd.iter().map(|t| release(t)).collect();
    list.push(release("launcher@0.2.109"));
    for own in [OWN, "launcher@0.2.108"] {
        let found = crate::backend::launcher_releases_in_with(
            &serde_json::Value::Array(list.clone()),
            own,
            |_| Ok(None),
        );
        let all = crate::backend::with_mirrored(found, Vec::new(), own);
        assert_eq!(
            all.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
            ["launcher@0.2.109"],
            "{own}"
        );
        assert_eq!(
            crate::backend::launcher_update_from(&all, own).map(|r| r.tag),
            Some("launcher@0.2.109".into())
        );
    }
}

/// GitHub's (or a saved or Kira's) list naming official 0.2.109 and `0.2.110-mirror.1`: the
/// mirror tag of another version is no update for anyone, so 0.2.109 is offered, and it does not
/// stop the lookup of official releases when it is the only one with a build here.
#[test]
fn a_mirror_tag_of_another_version_never_stands_in_front_of_an_official_release() {
    let asset = crate::backend::launcher_asset().unwrap_or("unsupported");
    let release = |tag: &str| {
        serde_json::json!({"tag_name": tag, "assets": [{"name": asset, "size": 1,
            "browser_download_url": format!("https://example.test/{tag}")}]})
    };
    let offered = |list: serde_json::Value, own: &str, lookups: serde_json::Value| {
        let found = crate::backend::launcher_releases_in_with(&list, own, |url| {
            Ok(Some(match url.rsplit_once("/releases/tags/") {
                Some((_, tag)) => release(tag),
                None => lookups.clone(),
            }))
        });
        let all = crate::backend::with_mirrored(found, Vec::new(), own);
        let tags: Vec<String> = all.iter().map(|r| r.tag.clone()).collect();
        (
            tags,
            crate::backend::launcher_update_from(&all, own).map(|r| r.tag),
        )
    };
    let none = serde_json::json!([]);
    let list = serde_json::json!([
        release("launcher@0.2.110-mirror.1"),
        release("launcher@0.2.109")
    ]);
    for own in [OWN, "launcher@0.2.108"] {
        assert_eq!(
            offered(list.clone(), own, none.clone()),
            (
                vec!["launcher@0.2.109".into()],
                Some("launcher@0.2.109".into())
            ),
            "{own}"
        );
    }
    // A newer mirror build of this launcher's own version still competes, and loses to 0.2.109.
    let list = serde_json::json!([
        release("launcher@0.2.109-mirror.5"),
        release("launcher@0.2.109")
    ]);
    assert_eq!(
        offered(list.clone(), OWN, none.clone()).1,
        Some("launcher@0.2.109".into())
    );
    // An official launcher lists no mirror build at all.
    assert_eq!(
        offered(list, "launcher@0.2.108", none.clone()).0,
        ["launcher@0.2.109"]
    );
    // Only the mirror tag in the newest 100: the official tags are still looked up.
    let refs = serde_json::json!([{"ref": "refs/tags/launcher@0.2.110-mirror.1"},
        {"ref": "refs/tags/launcher@0.2.109"}]);
    let list = serde_json::json!([release("launcher@0.2.110-mirror.1")]);
    assert_eq!(offered(list, OWN, refs).1, Some("launcher@0.2.109".into()));
}

#[test]
fn a_newer_mirror_launcher_signed_for_its_tag_is_its_checksum() {
    let key = key();
    let tag = "launcher@0.2.109-mirror.3";
    let served = Served::new(release(tag, tag, &key));
    assert_eq!(
        digest_of(&served, &[key.public()], true, tag),
        Ok(horizon_release_sign::sha256_hex(ARCHIVE))
    );
    assert_eq!(
        *served.asked.borrow(),
        [
            "https://mirror.test/launcher@0.2.109-mirror.3/SHA256SUMS",
            "https://mirror.test/launcher@0.2.109-mirror.3/SHA256SUMS.sig"
        ]
    );
}

#[test]
fn unsigned_wrongly_signed_relabelled_or_not_newer_builds_are_refused() {
    let key = key();
    let keys = [key.public()];
    let tag = "launcher@0.2.109-mirror.4";
    // Unsigned.
    let mut files = release(tag, tag, &key);
    files.pop();
    assert!(digest_of(&Served::new(files), &keys, true, tag).is_err());
    // Signed by another key.
    let other = SigningKey::generate().unwrap().0;
    assert!(digest_of(&Served::new(release(tag, tag, &other)), &keys, true, tag).is_err());
    // An older build's signed files served as this newer tag (relabelled).
    let older = "launcher@0.2.109-mirror.1";
    assert!(digest_of(&Served::new(release(tag, older, &key)), &keys, true, tag).is_err());
    // A signed older build, the same version and a non-mirror version are refused before
    // anything is read, whatever is signed.
    for tag in [older, OWN, "launcher@0.2.110", "launcher@0.2.110-rc.1"] {
        let served = Served::new(release(tag, tag, &key));
        assert!(digest_of(&served, &keys, true, tag).is_err(), "{tag}");
        assert!(served.asked.borrow().is_empty(), "{tag}");
    }
    // No key built in.
    let served = Served::new(release(tag, tag, &key));
    assert!(digest_of(&served, &[], true, tag).is_err());
}

#[test]
fn nothing_is_read_from_the_mirror_while_github_shows_horizon() {
    let key = key();
    let tag = "launcher@0.2.109-mirror.3";
    let served = Served::new(release(tag, tag, &key));
    assert!(digest_of(&served, &[key.public()], false, tag).is_err());
    assert!(served.asked.borrow().is_empty());
    let mirror = Mirror {
        base: Some(BASE),
        keys: &[key.public()],
        own: OWN,
        hidden: &|| false,
        fetch: &|url| served.fetch(url),
    };
    assert!(releases_with(&mirror, Some(ASSET)).is_empty());
    assert!(served.asked.borrow().is_empty());
}

#[test]
fn the_list_offers_only_newer_mirror_launchers_with_a_build_here() {
    let release = |tag: &str, asset: &str| {
        serde_json::json!({"tag_name": tag, "name": tag, "published_at": "2026-12-03T00:00:00Z",
                           "assets": [{"name": asset, "size": 9}]})
    };
    let list = serde_json::json!([
        release("launcher@0.2.109-mirror.1", ASSET),
        release(OWN, ASSET),
        release("launcher@0.2.110", ASSET),
        release("launcher@0.2.110-rc.1", ASSET),
        release("launcher@0.2.109-mirror.9", "horizon-launcher-other.zip"),
        release("nightly", ASSET),
        release("launcher@0.2.109-mirror.3", ASSET),
        release("launcher@0.2.109-mirror.4", ASSET),
        release("launcher@0.2.110-mirror.1", ASSET),
    ]);
    let served = Served::new(vec![(
        format!("{BASE}/{LIST}"),
        serde_json::to_vec(&list).unwrap(),
    )]);
    let key = key();
    let keys = [key.public()];
    let mirror = Mirror {
        base: Some(BASE),
        keys: &keys,
        own: OWN,
        hidden: &|| true,
        fetch: &|url| served.fetch(url),
    };
    let tags: Vec<String> = releases_with(&mirror, Some(ASSET))
        .into_iter()
        .map(|r| r.tag)
        .collect();
    assert_eq!(
        tags,
        ["launcher@0.2.109-mirror.4", "launcher@0.2.109-mirror.3"]
    );
    // Without a key the list isn't even read.
    let served = Served::new(Vec::new());
    let mirror = Mirror {
        keys: &[],
        fetch: &|url| served.fetch(url),
        ..mirror
    };
    assert!(releases_with(&mirror, Some(ASSET)).is_empty());
    assert!(served.asked.borrow().is_empty());
}

#[test]
fn only_a_mirror_launchers_files_have_a_mirror_address() {
    let file = |tag: &str| format!("https://github.com/{REPO}/releases/download/{tag}/{ASSET}");
    assert_eq!(
        mapped(BASE, &file("launcher@0.2.109-mirror.3")),
        Some(format!("{BASE}/launcher@0.2.109-mirror.3/{ASSET}"))
    );
    assert_eq!(mapped(BASE, &file("launcher@0.2.110")), None);
    assert_eq!(mapped(BASE, &file("nightly")), None);
    assert_eq!(
        mapped(
            BASE,
            "https://github.com/other/repo/releases/download/launcher@0.2.109-mirror.3/x"
        ),
        None
    );
}

#[test]
fn the_built_in_key_file_is_well_formed_and_not_a_release_key() {
    let keys = horizon_release_sign::parse_keys(KEYS).expect("well formed");
    let release = horizon_release_sign::trusted_keys_for(REPO);
    assert!(keys.iter().all(|k| !release.contains(k)));
}

/// A mirror can serve an authentic signed `SHA256SUMS` with a body that never ends: the download
/// stops at the listed size (at most `MAX_FILE`), before the disk fills, and leaves no file.
#[test]
fn a_mirror_body_longer_than_its_listed_size_is_cut_off_and_refused() {
    use crate::release_mirror::MAX_FILE;
    let dir = std::env::temp_dir().join(format!("horizon-mirror-at-most-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let to = dir.join("download.tar.gz");
    let url = format!("{BASE}/{OWN}/{ASSET}");
    let sha = horizon_release_sign::sha256_hex(ARCHIVE);
    let limit = ARCHIVE.len() as u64;
    let left = || std::fs::read_dir(&dir).unwrap().count();
    // Endless.
    let error = save_at_most(std::io::repeat(7), limit, &url, &sha, &to, &|_| {}).unwrap_err();
    assert!(
        error.contains(&format!("longer than {limit} bytes")),
        "{error}"
    );
    assert_eq!(left(), 0);
    // One byte too many, even with the signed bytes in front.
    let longer = [ARCHIVE, b"x"].concat();
    let error = save_at_most(&longer[..], limit, &url, &sha, &to, &|_| {}).unwrap_err();
    assert!(error.contains("longer than"), "{error}");
    assert_eq!(left(), 0);
    // Exactly the listed size: kept.
    save_at_most(ARCHIVE, limit, &url, &sha, &to, &|_| {}).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), ARCHIVE);
    // A listed size above the cap is refused before anything is asked; none listed is the cap.
    assert!(size_limit(MAX_FILE + 1, &url).is_err());
    assert_eq!(size_limit(MAX_FILE, &url), Ok(MAX_FILE));
    assert_eq!(size_limit(0, &url), Ok(MAX_FILE));
    // The game's and the SDK's files from the mirror stop at the cap too.
    let mut capped = crate::release_mirror::AtMost::new(std::io::repeat(7), 100_000, &url);
    let mut sink = Vec::new();
    assert!(capped.read_to_end(&mut sink).is_err());
    assert_eq!(sink.len(), 100_000);
    std::fs::remove_dir_all(&dir).unwrap();
}
