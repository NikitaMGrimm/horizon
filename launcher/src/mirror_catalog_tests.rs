//! The signed mirror catalog: its signature and domain, every check of its form against the
//! built-in floor, the seq kept between reads, and listed files read bounded and hashed.
use super::*;
use horizon_release_sign::{sha256_hex, SigningKey};

const BUILD: &str = "nightly-2026-12-03-8c40222-mirror.1";
const COMMIT: &str = "8c402229c92778294e2a729623355f8427372a3c";
const GAME: &str = "horizon-linux-x86_64.tar.gz";
const ARCHIVE: &[u8] = b"a game build of ours";
const INDEX_URL: &str = "https://horizon-rust.github.io/horizon-mods/index.json";

/// One change to a good catalog.
type Change = Box<dyn Fn(&mut serde_json::Value)>;
/// Signature lines for a catalog's bytes.
type Signer<'a> = Box<dyn Fn(&[u8]) -> String + 'a>;

fn sha(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

/// A catalog in this format: one build, its SDK, the newer registry index.
fn catalog(seq: u64) -> serde_json::Value {
    serde_json::json!({
        "format": 1,
        "seq": seq,
        "issued_at": "2026-12-03T18:00:00Z",
        "bases": ["https://cdn.example.test"],
        "releases": [
            {"tag": BUILD,
             "build": {"title": "Nightly 2026-12-03 · 8c40222 (mirror build 1)",
                       "published_at": "2026-12-03T17:00:00Z", "commit": COMMIT, "notes": "notes"},
             "files": [{"name": GAME, "path": format!("builds/{BUILD}/{GAME}"),
                        "size": ARCHIVE.len(), "sha256": sha(ARCHIVE)}]},
            {"tag": format!("sdk-{COMMIT}"),
             "files": [{"name": "sdk.json", "path": format!("builds/sdk-{COMMIT}/sdk.json"),
                        "size": 3, "sha256": sha(b"sdk")}]}
        ],
        "objects": [
            {"url": INDEX_URL, "path": "mods/index/1.json", "size": 5, "sha256": sha(b"index")}
        ]
    })
}

fn bytes(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec_pretty(value).unwrap()
}

fn floor() -> Floor<'static> {
    Floor::built_in()
}

fn refused(value: serde_json::Value) -> String {
    parse(&bytes(&value), &floor()).unwrap_err()
}

#[test]
fn a_catalog_in_its_format_reads_whole() {
    let c = parse(&bytes(&catalog(3)), &floor()).unwrap();
    assert_eq!(c.seq, 3);
    assert_eq!(c.releases.len(), 2);
    assert_eq!(c.releases[0].build.as_ref().unwrap().commit, COMMIT);
    assert_eq!(c.objects[0].url, INDEX_URL);
    // A field this format doesn't know is left alone.
    let mut more = catalog(3);
    more["later"] = serde_json::json!({"anything": 1});
    more["releases"][0]["later"] = 1.into();
    assert!(parse(&bytes(&more), &floor()).is_ok());
}

#[test]
fn our_build_tags_never_have_an_official_form() {
    assert!(is_build_tag(BUILD));
    assert!(is_build_tag("nightly-2026-12-03-8c402229c9277-mirror.12"));
    for official in [
        "nightly",
        "nightly-2026-12-03",
        "nightly-2026-12-03-8c40222",
        "v0.2.97",
        "snapshot-2026-12-03-8c40222",
        "nightly-2026-12-03-8c40222-mirror",
        "nightly-2026-12-03-8c40222-mirror.01",
        "nightly-2026-12-03-8C40222-mirror.1",
        "nightly-2026-12-3-8c40222-mirror.1",
    ] {
        assert!(!is_build_tag(official), "{official}");
    }
    // No official check takes it, whatever signs it.
    assert!(!horizon_release_sign::is_build(
        horizon_release_sign::Channel::Nightly,
        BUILD
    ));
}

#[test]
fn every_entry_is_checked_and_one_bad_one_refuses_all() {
    let cases: Vec<(&str, Change)> = vec![
        ("format", Box::new(|c| c["format"] = 2.into())),
        ("seq", Box::new(|c| c["seq"] = 0.into())),
        ("time", Box::new(|c| c["issued_at"] = "yesterday".into())),
        (
            "base",
            Box::new(|c| c["bases"] = serde_json::json!(["http://example.test"])),
        ),
        (
            "base query",
            Box::new(|c| c["bases"] = serde_json::json!(["https://a.test/?x"])),
        ),
        (
            "tag",
            Box::new(|c| c["releases"][0]["tag"] = "v9.9.9".into()),
        ),
        (
            "official nightly",
            Box::new(|c| c["releases"][0]["tag"] = "nightly-2026-12-03".into()),
        ),
        (
            "built-in tag",
            Box::new(|c| {
                c["releases"][1]["tag"] = "sdk-f1bb66f353cf67f2aa4665293fc75c8d91186fc7".into()
            }),
        ),
        (
            "floor",
            Box::new(|c| c["releases"][0]["tag"] = "nightly-2026-11-22-8c40222-mirror.1".into()),
        ),
        (
            "older than floor",
            Box::new(|c| c["releases"][0]["tag"] = "nightly-2026-11-01-8c40222-mirror.1".into()),
        ),
        (
            "commit",
            Box::new(|c| {
                c["releases"][0]["build"]["commit"] =
                    "f1bb66f353cf67f2aa4665293fc75c8d91186fc7".into()
            }),
        ),
        (
            "short commit",
            Box::new(|c| c["releases"][0]["build"]["commit"] = "8c40222".into()),
        ),
        (
            "no build",
            Box::new(|c| c["releases"][0]["build"] = serde_json::Value::Null),
        ),
        (
            "sdk of no build",
            Box::new(|c| c["releases"][1]["tag"] = format!("sdk-{}", "a".repeat(40)).into()),
        ),
        (
            "size 0",
            Box::new(|c| c["releases"][0]["files"][0]["size"] = 0.into()),
        ),
        (
            "size over the cap",
            Box::new(|c| {
                c["releases"][0]["files"][0]["size"] = (release_mirror::MAX_FILE + 1).into()
            }),
        ),
        (
            "sha",
            Box::new(|c| c["releases"][0]["files"][0]["sha256"] = "ABC".into()),
        ),
        (
            "path up",
            Box::new(|c| c["releases"][0]["files"][0]["path"] = "../etc/passwd".into()),
        ),
        (
            "path absolute",
            Box::new(|c| c["releases"][0]["files"][0]["path"] = "/x".into()),
        ),
        (
            "reserved",
            Box::new(|c| c["releases"][0]["files"][0]["path"] = "launchers.json".into()),
        ),
        (
            "launcher folder",
            Box::new(|c| {
                c["releases"][0]["files"][0]["path"] = "launcher@0.2.109-mirror.9/x".into()
            }),
        ),
        (
            "catalog",
            Box::new(|c| c["releases"][0]["files"][0]["path"] = "catalog.json".into()),
        ),
        (
            "name",
            Box::new(|c| c["releases"][0]["files"][0]["name"] = "a/b".into()),
        ),
        (
            "url outside",
            Box::new(|c| c["objects"][0]["url"] = "https://example.test/x".into()),
        ),
        (
            "url query",
            Box::new(|c| c["objects"][0]["url"] = format!("{INDEX_URL}?v=1").into()),
        ),
        // A built-in path with other bytes (the published launchers read it).
        (
            "built-in path",
            Box::new(|c| c["objects"][0]["path"] = "mods/pages/index.json".into()),
        ),
        (
            "built-in release path",
            Box::new(|c| c["releases"][0]["files"][0]["path"] = "nightly/SHA256SUMS".into()),
        ),
    ];
    for (what, change) in cases {
        let mut c = catalog(3);
        change(&mut c);
        let why = refused(c);
        assert!(
            why.starts_with("Horizon's mirror catalog was refused"),
            "{what}: {why}"
        );
    }
    // Two builds of one day can't be told apart.
    let mut two = catalog(3);
    let mut second = two["releases"][0].clone();
    second["tag"] = "nightly-2026-12-03-8c40222-mirror.2".into();
    second["files"][0]["path"] = "builds/second".into();
    two["releases"].as_array_mut().unwrap().push(second);
    assert!(refused(two).contains("two builds of 2026-12-03"));
    // One path, two contents.
    let mut clash = catalog(3);
    clash["releases"][1]["files"][0]["path"] = clash["releases"][0]["files"][0]["path"].clone();
    assert!(refused(clash).contains("other bytes"));
}

#[test]
fn only_the_registry_index_may_change_a_built_in_address() {
    let built_in = release_mirror::frozen_table(release_mirror::FROZEN)
        .find(|f| f.key.starts_with("mods/releases/"))
        .unwrap();
    let url = format!(
        "{}{}",
        horizon_platform::mod_package::index::FILE_HOST,
        built_in.key.trim_start_matches("mods/releases/")
    );
    // The same bytes elsewhere: fine.
    let mut same = catalog(3);
    same["objects"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"url": url, "path": "objects/same", "size": built_in.size, "sha256": built_in.sha256}));
    assert!(parse(&bytes(&same), &floor()).is_ok());
    // Other bytes: refused.
    let mut other = catalog(3);
    other["objects"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"url": url, "path": "objects/other", "size": 5, "sha256": sha(b"other")}));
    assert!(refused(other).contains("only the registry's index may change"));
}

#[test]
fn the_signature_is_for_a_catalog_only() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let body = bytes(&catalog(3));
    let good = key.sign_bytes(&message(&body));
    assert!(signed(&body, &good, &keys));
    // Another key: refused.
    let (other, _) = SigningKey::generate().unwrap();
    assert!(!signed(&body, &other.sign_bytes(&message(&body)), &keys));
    // No key at all: nothing verifies.
    assert!(!signed(&body, &good, &[]));
    // A release or launcher signature over the same bytes, as `SHA256SUMS`: never a catalog's.
    let release = key.sign("launcher@0.2.109-mirror.3", &body);
    assert!(!signed(&body, &release, &keys));
    // Nor is a catalog's signature a release's, whatever tag it is read for.
    assert!(horizon_release_sign::verify("catalog.json", &body, &good, &keys).is_err());
    assert!(horizon_release_sign::verify("", &body, &good, &keys).is_err());
    // A catalog signature over the release message's bytes doesn't help either.
    let forged = key.sign_bytes(&horizon_release_sign::message("x", &body));
    assert!(!signed(&body, &forged, &keys));
}

/// A mirror as `load` reads it: path → bytes, the rest 404.
fn mirror(
    files: Vec<(&'static str, Vec<u8>)>,
) -> impl Fn(&str, u64) -> Result<Option<Vec<u8>>, String> {
    move |url: &str, cap: u64| {
        let path = url.strip_prefix("https://m.test/").unwrap();
        Ok(files
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, b)| b.iter().copied().take(cap as usize + 1).collect()))
    }
}

fn store(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("horizon-catalog-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn the_seq_only_rises_and_a_refused_catalog_leaves_the_kept_one() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("seq");
    let served = |seq: u64, sign: &dyn Fn(&[u8]) -> String| {
        let body = bytes(&catalog(seq));
        let sig = sign(&body).into_bytes();
        mirror(vec![(FILE, body), (SIGNATURE, sig)])
    };
    let good = |b: &[u8]| key.sign_bytes(&message(b));
    let load_from = |fetch: &Fetch<'_>| load("https://m.test", &dir, &keys, &floor(), fetch);
    // Nothing kept, the mirror's seq 5: taken and kept.
    let (taken, why) = load_from(&served(5, &good));
    assert_eq!((taken.unwrap().catalog.seq, why), (5, None));
    assert_eq!(read_seq(&dir), 5);
    // Seq 4, signed: older, refused; the kept 5 stands.
    let (taken, why) = load_from(&served(4, &good));
    assert_eq!(taken.unwrap().catalog.seq, 5);
    assert!(why.unwrap().contains("older than 5"));
    // Seq 5 again with other bytes: refused.
    let mut other = catalog(5);
    other["issued_at"] = "2026-12-04T00:00:00Z".into();
    let body = bytes(&other);
    let sig = good(&body).into_bytes();
    let (taken, why) = load_from(&mirror(vec![(FILE, body), (SIGNATURE, sig)]));
    assert_eq!(taken.unwrap().catalog.issued_at, "2026-12-03T18:00:00Z");
    assert!(why.unwrap().contains("taken with other bytes"));
    // The same 5 again: fine.
    let (taken, why) = load_from(&served(5, &good));
    assert_eq!((taken.unwrap().catalog.seq, why), (5, None));
    // A bad signature, an unknown key, a launcher's signature replayed: refused, the kept one stands.
    let (other_key, _) = SigningKey::generate().unwrap();
    let signers: Vec<(&str, Signer<'_>)> = vec![
        ("bad", Box::new(|_: &[u8]| "AAAA\n".to_owned())),
        (
            "unknown key",
            Box::new(|b: &[u8]| other_key.sign_bytes(&message(b))),
        ),
        (
            "replayed",
            Box::new(|b: &[u8]| key.sign("launcher@0.2.109-mirror.3", b)),
        ),
    ];
    for (what, sign) in signers {
        let (taken, why) = load_from(&served(9, sign.as_ref()));
        assert_eq!(taken.unwrap().catalog.seq, 5, "{what}");
        assert!(
            why.unwrap().contains("isn't signed by a mirror key"),
            "{what}"
        );
    }
    assert_eq!(read_seq(&dir), 5);
    // The mirror has none (404): the kept one.
    let (taken, why) = load_from(&mirror(vec![]));
    assert_eq!((taken.unwrap().catalog.seq, why), (5, None));
    // Seq 6: taken; and the seq survives the kept catalog being deleted.
    let (taken, _) = load_from(&served(6, &good));
    assert_eq!(taken.unwrap().catalog.seq, 6);
    std::fs::remove_file(dir.join(FILE)).unwrap();
    let (taken, why) = load_from(&served(5, &good));
    assert!(taken.is_none());
    assert!(why.unwrap().contains("older than 6"));
    // A kept catalog whose bytes were changed on disk is not used.
    load_from(&served(7, &good));
    std::fs::write(dir.join(FILE), bytes(&catalog(8))).unwrap();
    let (taken, _) = load_from(&mirror(vec![]));
    assert!(taken.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_catalog_larger_than_its_cap_is_not_read_past_it() {
    let (key, _) = SigningKey::generate().unwrap();
    let dir = store("cap");
    let huge = vec![b' '; (MAX_BYTES + 10) as usize];
    let fetch = |url: &str, cap: u64| -> Result<Option<Vec<u8>>, String> {
        let path = url.strip_prefix("https://m.test/").unwrap();
        let body: &[u8] = if path == FILE { &huge } else { b"sig" };
        let mut out = Vec::new();
        release_mirror::AtMost::new(body, cap, url)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
        Ok(Some(out))
    };
    let (taken, why) = load("https://m.test", &dir, &[key.public()], &floor(), &fetch);
    assert!(taken.is_none());
    assert!(why.unwrap().contains("longer than"));
    let _ = std::fs::remove_dir_all(&dir);
}

fn loaded() -> Loaded {
    Loaded::new(
        parse(&bytes(&catalog(3)), &floor()).unwrap(),
        "https://m.test/",
    )
}

#[test]
fn a_listed_file_is_read_from_its_bases_bounded_and_hashed() {
    let l = loaded();
    assert_eq!(l.bases, ["https://m.test", "https://cdn.example.test"]);
    let located = l.file(BUILD, GAME).unwrap();
    assert_eq!(
        located.addresses,
        [
            format!("https://m.test/builds/{BUILD}/{GAME}"),
            format!("https://cdn.example.test/builds/{BUILD}/{GAME}")
        ]
    );
    // Unlisted: nothing.
    assert!(l.file(BUILD, "other.zip").is_none());
    assert!(l
        .file("nightly-2026-12-04-8c40222-mirror.1", GAME)
        .is_none());
    let read = |served: Vec<(String, Option<Vec<u8>>)>| {
        let open = move |url: &str| -> Result<Option<Box<dyn Read + Send>>, String> {
            match served.iter().find(|(u, _)| u == url) {
                Some((_, Some(b))) => Ok(Some(Box::new(std::io::Cursor::new(b.clone())))),
                Some((_, None)) => Err(format!("No connection: {url}")),
                None => Ok(None),
            }
        };
        let mut out = Vec::new();
        read_located_with(&located, &open)?
            .ok_or("none")?
            .reader
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(out)
    };
    let first = located.addresses[0].clone();
    let second = located.addresses[1].clone();
    // The first base has it.
    assert_eq!(
        read(vec![(first.clone(), Some(ARCHIVE.to_vec()))]).unwrap(),
        ARCHIVE
    );
    // The first answers 404, or can't be reached: the second.
    assert_eq!(
        read(vec![(second.clone(), Some(ARCHIVE.to_vec()))]).unwrap(),
        ARCHIVE
    );
    assert_eq!(
        read(vec![
            (first.clone(), None),
            (second.clone(), Some(ARCHIVE.to_vec()))
        ])
        .unwrap(),
        ARCHIVE
    );
    // Other bytes: refused at the end.
    assert!(read(vec![(
        first.clone(),
        Some(b"a game build of OURS".to_vec())
    )])
    .is_err());
    // Longer than listed, even after the right bytes: refused, and never read past the size + 1.
    let longer = [ARCHIVE, b"more"].concat();
    assert!(read(vec![(first.clone(), Some(longer))])
        .unwrap_err()
        .contains("longer than"));
    // No base has it.
    assert_eq!(read(vec![]).unwrap_err(), "none");
}

#[test]
fn a_registry_icon_is_its_object_only_by_its_own_version() {
    let mut c = catalog(3);
    c["objects"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
        "url": "https://horizon-rust.github.io/horizon-mods/icons/new.png",
        "path": "mods/icons/new.png", "size": 4, "sha256": sha(b"icon")}));
    let l = Loaded::new(parse(&bytes(&c), &floor()).unwrap(), "https://m.test");
    let url = "https://horizon-rust.github.io/horizon-mods/icons/new.png";
    let v = &sha(b"icon")[..8];
    assert!(l.object(url).is_some());
    assert!(l.object(&format!("{url}?v={v}")).is_some());
    assert!(l.object(&format!("{url}?v=00000000")).is_none());
    assert!(l.object(&format!("{url}?x=1")).is_none());
    assert!(l
        .object("https://horizon-rust.github.io/horizon-mods/icons/other.png")
        .is_none());
}

#[test]
fn the_release_list_gains_the_builds_and_a_build_reads_by_its_tag() {
    use crate::github::Answer;
    let l = loaded();
    let list = "https://api.github.com/repos/horizon-rust/horizon/releases?per_page=100";
    let official =
        serde_json::json!([{"tag_name": "nightly", "name": "Nightly 2026-11-22 · f1bb66f"}]);
    let Answer::Fresh(merged, _) = with_builds(list, Answer::Fresh(official, None), Some(&l))
    else {
        panic!()
    };
    let tags: Vec<&str> = merged
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tag_name"].as_str().unwrap())
        .collect();
    assert_eq!(tags, ["nightly", BUILD]);
    assert_eq!(merged[1]["prerelease"], false);
    assert_eq!(merged[1]["assets"][0]["size"], ARCHIVE.len());
    // The SDK and the tool are no game builds: never listed.
    assert_eq!(merged.as_array().unwrap().len(), 2);
    // Without its releases.json the list stays a failure, never the catalog's builds alone.
    assert!(matches!(
        with_builds(
            list,
            Answer::Failed("releases.json answered 404".into()),
            Some(&l)
        ),
        Answer::Failed(_)
    ));
    // A later page: as it was.
    let page = format!("{list}&page=2");
    assert!(matches!(
        with_builds(&page, Answer::Fresh(serde_json::json!([]), None), Some(&l)),
        Answer::Fresh(v, _) if v == serde_json::json!([])
    ));
    // By tag.
    let by_tag = format!("https://api.github.com/repos/horizon-rust/horizon/releases/tags/{BUILD}");
    assert!(matches!(
        with_builds(&by_tag, Answer::NotFound, Some(&l)),
        Answer::Fresh(v, _) if v["tag_name"] == BUILD
    ));
    // No catalog: the answer as it was.
    assert!(matches!(
        with_builds(&by_tag, Answer::NotFound, None),
        Answer::NotFound
    ));
    // A saved copy keeps a build only as the catalog lists it now.
    assert!(listed(&merged[1], Some(&l)).is_some());
    assert!(listed(
        &serde_json::json!({"tag_name": "nightly-2026-12-09-8c40222-mirror.1"}),
        Some(&l)
    )
    .is_none());
    assert!(listed(&merged[1], None).is_none());
}

#[test]
fn a_catalog_in_use_gives_the_index_its_bytes_and_never_falls_back_to_the_built_in_copy() {
    let mut c = catalog(3);
    c["bases"] = serde_json::json!([]);
    IN_TEST.with(|held| {
        *held.borrow_mut() = Some(Arc::new(Loaded::new(
            parse(&bytes(&c), &floor()).unwrap(),
            // Nothing answers here.
            "http://127.0.0.1:9",
        )))
    });
    assert_eq!(
        release_mirror::frozen_sha256(INDEX_URL),
        Some(sha(b"index"))
    );
    // Listed, but no base can be reached: an error, not the built-in copy.
    assert!(object_copy(INDEX_URL).is_err());
    // An address only the built-in table lists: its copy as before.
    let built_in = release_mirror::frozen_table(release_mirror::FROZEN)
        .find(|f| f.key.starts_with("mods/pages/icons/"))
        .unwrap();
    let icon = format!(
        "https://horizon-rust.github.io/horizon-mods/{}",
        built_in.key.trim_start_matches("mods/pages/")
    );
    assert_eq!(object_copy(&icon), Ok(None));
    assert_eq!(
        release_mirror::frozen_sha256(&icon).as_deref(),
        Some(built_in.sha256)
    );
    // The catalog's digests for its own builds, nothing for official ones.
    assert_eq!(digest(BUILD, GAME), Some(sha(ARCHIVE)));
    assert_eq!(digest("nightly", GAME), None);
    assert_eq!(build_commit(BUILD).as_deref(), Some(COMMIT));
    IN_TEST.with(|c| *c.borrow_mut() = None);
    assert_eq!(digest(BUILD, GAME), None);
}

/// A launcher built while the catalog is switched off takes none: one put in use is ignored, and
/// `horizon-launcher mirror-catalog` says so.
#[test]
fn no_catalog_is_taken_while_the_catalog_is_switched_off() {
    IN_TEST.with(|held| {
        *held.borrow_mut() = Some(Arc::new(Loaded::new(
            parse(&bytes(&catalog(3)), &floor()).unwrap(),
            "http://127.0.0.1:9",
        )))
    });
    assert!(current().is_some());
    IN_USE_IN_TEST.with(|on| on.set(None));
    let (now, kept, build, said) = (current(), held(), digest(BUILD, GAME), status());
    IN_USE_IN_TEST.with(|on| on.set(Some(true)));
    IN_TEST.with(|c| *c.borrow_mut() = None);
    assert!(now.is_none() && kept.is_none() && build.is_none());
    assert!(said.contains("doesn't use the mirror's catalog"), "{said}");
}
