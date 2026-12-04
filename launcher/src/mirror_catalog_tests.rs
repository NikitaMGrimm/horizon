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
/// One way to break a file.
type Break<'a> = &'a dyn Fn(&Path);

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
    assert_eq!((taken.bound().unwrap().catalog.seq, why), (5, None));
    assert_eq!(read_mark(&dir).unwrap().unwrap().0, 5);
    // Seq 4, signed: older, refused; the kept 5 stands.
    let (taken, why) = load_from(&served(4, &good));
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    assert!(why.unwrap().contains("older than 5"));
    // Seq 5 again with other bytes: refused.
    let mut other = catalog(5);
    other["issued_at"] = "2026-12-04T00:00:00Z".into();
    let body = bytes(&other);
    let sig = good(&body).into_bytes();
    let (taken, why) = load_from(&mirror(vec![(FILE, body), (SIGNATURE, sig)]));
    assert_eq!(
        taken.bound().unwrap().catalog.issued_at,
        "2026-12-03T18:00:00Z"
    );
    assert!(why.unwrap().contains("taken with other bytes"));
    // The same 5 again: fine.
    let (taken, why) = load_from(&served(5, &good));
    assert_eq!((taken.bound().unwrap().catalog.seq, why), (5, None));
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
        assert_eq!(taken.bound().unwrap().catalog.seq, 5, "{what}");
        assert!(
            why.unwrap().contains("isn't signed by a mirror key"),
            "{what}"
        );
    }
    assert_eq!(read_mark(&dir).unwrap().unwrap().0, 5);
    // The mirror has none (404): the kept one.
    let (taken, why) = load_from(&mirror(vec![]));
    assert_eq!((taken.bound().unwrap().catalog.seq, why), (5, None));
    // Seq 6: taken; and the seq survives the kept catalog being deleted.
    let (taken, _) = load_from(&served(6, &good));
    assert_eq!(taken.bound().unwrap().catalog.seq, 6);
    std::fs::remove_file(generation(&dir, &read_mark(&dir).unwrap().unwrap().1).0).unwrap();
    let (taken, why) = load_from(&served(5, &good));
    assert!(
        matches!(taken, Binding::Unavailable { damaged: false, .. }),
        "{taken:?}"
    );
    assert!(why.unwrap().contains("older than 6"));
    // A kept catalog whose bytes were changed on disk is not used.
    load_from(&served(7, &good));
    std::fs::write(
        generation(&dir, &read_mark(&dir).unwrap().unwrap().1).0,
        bytes(&catalog(8)),
    )
    .unwrap();
    let (taken, _) = load_from(&mirror(vec![]));
    assert!(
        matches!(taken, Binding::Unavailable { damaged: false, .. }),
        "{taken:?}"
    );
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
    assert_eq!(taken, Binding::Unbound);
    assert!(why.unwrap().contains("longer than"));
    let _ = std::fs::remove_dir_all(&dir);
}

fn loaded() -> Loaded {
    Loaded::new(
        parse(&bytes(&catalog(3)), &floor()).unwrap(),
        "https://m.test/",
    )
}

/// What a catalog binds while GitHub can't be asked (or shows Horizon) is never fetched from the
/// mirror: no address is opened.
#[test]
fn only_a_hidden_repository_reads_a_listed_file_from_the_mirror() {
    let located = loaded().file(BUILD, GAME).unwrap();
    let opened = std::cell::Cell::new(0);
    let open = |_: &str| -> Result<Option<Box<dyn Read + Send>>, String> {
        opened.set(opened.get() + 1);
        Ok(Some(Box::new(std::io::Cursor::new(ARCHIVE.to_vec()))))
    };
    for gate in [Gate::Unknown, Gate::Visible] {
        assert!(read_located_with(gate, &located, &open).unwrap().is_none());
    }
    assert_eq!(opened.get(), 0);
    assert!(read_located_with(Gate::Hidden, &located, &open)
        .unwrap()
        .is_some());
    assert_eq!(opened.get(), 1);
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
        read_located_with(Gate::Hidden, &located, &open)?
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
        *held.borrow_mut() = Binding::Bound(Arc::new(Loaded::new(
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
    assert_eq!(
        binding().bound().unwrap().build_commit(BUILD).as_deref(),
        Some(COMMIT)
    );
    IN_TEST.with(|c| *c.borrow_mut() = Binding::Unbound);
    assert_eq!(digest(BUILD, GAME), None);
}

/// A mirror serving `value` signed by `key`.
fn signed_mirror(
    value: &serde_json::Value,
    key: &SigningKey,
) -> impl Fn(&str, u64) -> Result<Option<Vec<u8>>, String> {
    let body = bytes(value);
    let sig = key.sign_bytes(&message(&body)).into_bytes();
    mirror(vec![(FILE, body), (SIGNATURE, sig)])
}

#[test]
fn a_catalog_is_used_only_once_it_is_committed() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("commit");
    let (taken, _) = load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &key),
    );
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    // The commit of seq 6 is cut short at its last step: its copy is written, but it is not taken,
    // and the commit is still 5's.
    let cut: &Put = &|path, data| {
        if path.ends_with(COMMITTED) {
            return Err(std::io::Error::other("cut short"));
        }
        write_durable(path, data)
    };
    let (taken, why) = load_with(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(6), &key),
        cut,
        &|| Gate::Hidden,
    );
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    assert!(why.unwrap().contains("couldn't be kept"));
    assert_eq!(read_mark(&dir).unwrap().unwrap().0, 5);
    // A launcher stopped after writing a copy (seq 7's) but before its commit: still 5.
    let seven = bytes(&catalog(7));
    let (file, sig) = generation(&dir, &sha(&seven));
    std::fs::write(&file, &seven).unwrap();
    std::fs::write(&sig, key.sign_bytes(&message(&seven))).unwrap();
    let (taken, why) = load("https://m.test", &dir, &keys, &floor(), &mirror(vec![]));
    assert_eq!((taken.bound().unwrap().catalog.seq, why), (5, None));
    // Without the lock (its file can't be opened), nothing is taken either.
    let locked = store("commit-lock");
    std::fs::create_dir_all(locked.join(".lock")).unwrap();
    let (taken, why) = load(
        "https://m.test",
        &locked,
        &keys,
        &floor(),
        &signed_mirror(&catalog(6), &key),
    );
    assert_eq!(taken, Binding::Unbound);
    assert!(why.unwrap().contains("couldn't be kept"));
    assert_eq!(read_mark(&locked), Ok(None));
    // Seq 8, written whole: taken, and the earlier copies are gone.
    let (taken, why) = load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(8), &key),
    );
    assert_eq!((taken.bound().unwrap().catalog.seq, why), (8, None));
    let copies = std::fs::read_dir(&dir)
        .unwrap()
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("catalog-")
        })
        .count();
    assert_eq!(copies, 2, "seq 8's copy and its signature");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&locked);
}

/// Two launchers reading two mirrors with a seq 7 each, other bytes, at once: one commit holds, and
/// both end with it.
#[test]
fn two_launchers_taking_one_seq_at_once_keep_one() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("race");
    let mut other = catalog(7);
    other["issued_at"] = "2026-12-04T00:00:00Z".into();
    let mirrors = [
        signed_mirror(&catalog(7), &key),
        signed_mirror(&other, &key),
    ];
    for _ in 0..20 {
        let _ = std::fs::remove_dir_all(&dir);
        let start = std::sync::Barrier::new(2);
        let results: Vec<_> = std::thread::scope(|scope| {
            let runs: Vec<_> = mirrors
                .iter()
                .map(|m| {
                    let (dir, start, keys) = (&dir, &start, &keys);
                    scope.spawn(move || {
                        start.wait();
                        load("https://m.test", dir, keys, &floor(), m)
                    })
                })
                .collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        let mark = read_mark(&dir).unwrap().unwrap();
        let refused = results.iter().filter(|(_, why)| why.is_some()).count();
        assert_eq!(refused, 1, "{results:?}");
        for (taken, _) in &results {
            assert_eq!(taken.clone().bound().unwrap().mark(), mark);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key taken off the list: the catalog it signed is no longer used, and its seq stays taken, so
/// no other catalog of that seq is.
#[test]
fn a_key_taken_off_the_list_leaves_its_seq_taken() {
    let (old, _) = SigningKey::generate().unwrap();
    let (new, _) = SigningKey::generate().unwrap();
    let dir = store("key-removed");
    let (taken, _) = load(
        "https://m.test",
        &dir,
        &[old.public(), new.public()],
        &floor(),
        &signed_mirror(&catalog(5), &old),
    );
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    // A launcher that knows only the new key.
    let keys = [new.public()];
    let (taken, why) = load("https://m.test", &dir, &keys, &floor(), &mirror(vec![]));
    assert!(
        matches!(taken, Binding::Unavailable { damaged: false, .. }),
        "{taken:?}"
    );
    assert_eq!(why, None);
    let mut other = catalog(5);
    other["issued_at"] = "2026-12-04T00:00:00Z".into();
    let (taken, why) = load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&other, &new),
    );
    assert!(
        matches!(taken, Binding::Unavailable { damaged: false, .. }),
        "{taken:?}"
    );
    assert!(why.unwrap().contains("taken with other bytes"));
    // The same seq 5 bytes, signed by the new key too: they are the commit, so they are used.
    let (taken, why) = load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &new),
    );
    assert_eq!((taken.bound().unwrap().catalog.seq, why), (5, None));
    // Kept again with the new key's signature: read without the mirror from now on.
    let (taken, why) = load("https://m.test", &dir, &keys, &floor(), &mirror(vec![]));
    assert_eq!((taken.bound().unwrap().catalog.seq, why), (5, None));
    let (taken, why) = load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(6), &new),
    );
    assert_eq!((taken.bound().unwrap().catalog.seq, why), (6, None));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The gate shuts while a slow read of the mirror is in flight: what it read is not handed out,
/// nor to a caller that waited for it.
#[test]
fn a_catalog_is_never_handed_out_once_the_gate_shuts() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("gate");
    let state = State::new();
    let open = AtomicBool::new(true);
    let gate = || match open.load(Ordering::SeqCst) {
        true => Gate::Hidden,
        false => Gate::Visible,
    };
    let (in_read, read_started) = std::sync::mpsc::channel();
    let (finish, finished) = std::sync::mpsc::channel::<()>();
    let finished = Mutex::new(finished);
    let read = || {
        in_read.send(()).unwrap();
        finished.lock().unwrap().recv().unwrap();
        let served = signed_mirror(&catalog(3), &key);
        load("https://m.test", &dir, &keys, &floor(), &served)
    };
    let again = || -> (Binding, Option<String>) { panic!("read twice") };
    std::thread::scope(|scope| {
        let first = scope.spawn(|| current_in(&state, &dir, &gate, &no_held, &read));
        read_started.recv().unwrap();
        let waiting = scope.spawn(|| current_in(&state, &dir, &gate, &no_held, &again));
        // GitHub shows Horizon again while the read is in flight.
        std::thread::sleep(Duration::from_millis(50));
        open.store(false, Ordering::SeqCst);
        finish.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Binding::Unbound);
        assert_eq!(waiting.join().unwrap(), Binding::Unbound);
    });
    // The gate opens again: the catalog read is used.
    open.store(true, Ordering::SeqCst);
    let got = current_in(&state, &dir, &gate, &no_held, &again);
    assert_eq!(got.bound().unwrap().catalog.seq, 3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// For a caller that never needs the catalog held.
fn no_held() -> Binding {
    panic!("the catalog held was asked for")
}

/// R1: a caller queued behind another's read asks the gate again once it has the lock, before any
/// read of its own. The first read leaves nothing to reuse (the mirror unreachable), and the gate
/// changes while the second caller waits: once GitHub shows Horizon it gets no catalog, and while
/// GitHub can't be asked, the one committed; neither reads the mirror.
#[test]
fn a_queued_caller_asks_the_gate_again_before_it_reads() {
    use std::sync::atomic::{AtomicU8, Ordering};
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    for changed in [Gate::Visible, Gate::Unknown] {
        let dir = store(&format!("queued-{changed:?}"));
        load(
            "https://m.test",
            &dir,
            &keys,
            &floor(),
            &signed_mirror(&catalog(5), &key),
        );
        let state = State::new();
        let now = AtomicU8::new(0);
        let gate = || match now.load(Ordering::SeqCst) {
            0 => Gate::Hidden,
            _ => changed,
        };
        let held = || held_in(&State::new(), &dir, "https://m.test", &keys, &floor());
        let (in_read, read_started) = std::sync::mpsc::channel();
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let finished = Mutex::new(finished);
        // The mirror can't be reached: nothing is held for a waiting caller to reuse.
        let unreachable = || {
            in_read.send(()).unwrap();
            finished.lock().unwrap().recv().unwrap();
            let why = "No connection".to_owned();
            (
                Binding::Unavailable {
                    damaged: false,
                    why: why.clone(),
                },
                Some(why),
            )
        };
        let again = || -> (Binding, Option<String>) { panic!("read after the gate changed") };
        std::thread::scope(|scope| {
            let first = scope.spawn(|| current_in(&state, &dir, &gate, &held, &unreachable));
            read_started.recv().unwrap();
            let waiting = scope.spawn(|| current_in(&state, &dir, &gate, &held, &again));
            // The second caller is past the gate and queued on the lock.
            std::thread::sleep(Duration::from_millis(50));
            now.store(1, Ordering::SeqCst);
            finish.send(()).unwrap();
            let _ = first.join().unwrap();
            let got = waiting.join().unwrap();
            match changed {
                Gate::Visible => assert_eq!(got, Binding::Unbound),
                _ => assert_eq!(got.bound().unwrap().catalog.seq, 5),
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// R3: a commit waits while a build of ours's last check holds the lock ([`publication`]), and
/// lands once it is let go: no commit falls between that check and what it allows.
#[test]
fn a_commit_waits_for_a_publication_in_progress() {
    use std::time::Duration;
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("publication");
    load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &key),
    );
    STORE_IN_TEST.with(|s| *s.borrow_mut() = Some(dir.clone()));
    let held = publication().unwrap();
    let body = bytes(&catalog(6));
    let sig = String::from_utf8(key.sign_bytes(&message(&body)).into_bytes()).unwrap();
    let mark = (6, sha(&body));
    let (done, landed) = std::sync::mpsc::channel();
    let into = dir.clone();
    std::thread::spawn(move || {
        let committed = commit(&into, &body, &sig, &mark, &write_durable, &|| Gate::Hidden);
        let _ = done.send(committed.is_ok());
    });
    assert!(landed.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(read_mark(&dir).unwrap().unwrap().0, 5);
    drop(held);
    assert_eq!(landed.recv_timeout(Duration::from_secs(30)), Ok(true));
    assert_eq!(read_mark(&dir).unwrap().unwrap().0, 6);
    STORE_IN_TEST.with(|s| *s.borrow_mut() = None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// R1: no request to the mirror goes out once GitHub shows Horizon, even one that follows another:
/// the gate changes between a catalog's body and its signature, and the signature isn't asked for.
#[test]
fn no_signature_is_asked_for_once_the_gate_changes_after_the_body() {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let _ = stream.read(&mut [0; 4096]);
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            );
        }
    });
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let shown_after = |url: &str, cap| {
        let got = fetch(url, cap);
        GATE_IN_TEST.with(|g| g.set(Gate::Visible));
        got
    };
    let read = read_mirror(&base, &keys, &floor(), &shown_after);
    GATE_IN_TEST.with(|g| g.set(Gate::Hidden));
    assert!(read.unwrap_err().contains("not asked"));
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "only the body was asked for"
    );
}

/// GitHub is never asked while the commit's lock is held: the gate that may ask it is asked before
/// the lock (each ask here finds the lock free), and under it only what is remembered. When that
/// expired meanwhile, the gate is asked again outside and the commit made.
#[test]
fn github_is_never_asked_while_the_commit_lock_is_held() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("probe-outside");
    load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &key),
    );
    let asked = AtomicUsize::new(0);
    let probe = || {
        asked.fetch_add(1, Ordering::SeqCst);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".lock"))
            .unwrap();
        assert!(
            file.try_lock().is_ok(),
            "GitHub asked under the commit's lock"
        );
        // The probe's answer is remembered again.
        GATE_IN_TEST.with(|g| g.set(Gate::Hidden));
        Gate::Hidden
    };
    // What was remembered expired before the commit: asked again outside, then committed.
    GATE_IN_TEST.with(|g| g.set(Gate::Unknown));
    let (taken, _) = load_with(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(6), &key),
        &write_durable,
        &|| {
            let gate = probe();
            if asked.load(Ordering::SeqCst) == 1 {
                // Expired again before the lock is taken.
                GATE_IN_TEST.with(|g| g.set(Gate::Unknown));
            }
            gate
        },
    );
    assert_eq!(taken.bound().unwrap().catalog.seq, 6);
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    GATE_IN_TEST.with(|g| g.set(Gate::Hidden));
    let _ = std::fs::remove_dir_all(&dir);
}

/// R1: a catalog read while GitHub hid Horizon is not committed once it no longer does, whether
/// the gate changed during the read of the mirror or while the commit waited for its lock.
#[test]
fn nothing_is_committed_once_the_gate_changes_during_the_read() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("gate-commit");
    load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &key),
    );
    let served = signed_mirror(&catalog(6), &key);
    let shown = AtomicBool::new(false);
    // GitHub answers while the mirror's catalog is on its way.
    let during = |url: &str, cap| {
        let got = served(url, cap);
        shown.store(true, Ordering::SeqCst);
        got
    };
    let gate = || match shown.load(Ordering::SeqCst) {
        true => Gate::Unknown,
        false => Gate::Hidden,
    };
    let (taken, _) = load_with(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &during,
        &write_durable,
        &gate,
    );
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    assert_eq!(read_mark(&dir).unwrap().unwrap().0, 5);
    // The gate changes while the commit waits for its lock.
    let body = bytes(&catalog(6));
    let sig = key.sign_bytes(&message(&body)).into_bytes();
    let sig = String::from_utf8(sig).unwrap();
    let mark = (6, sha(&body));
    assert!(commit(&dir, &body, &sig, &mark, &write_durable, &|| Gate::Visible).is_err());
    assert_eq!(read_mark(&dir).unwrap().unwrap().0, 5);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The moment before the game starts (`browser::horizon::before_play`) reads the catalog held
/// ([`held`]) and the gate as remembered (`release_mirror::gate_held`). With a read of the
/// mirror and a visibility probe both in flight, neither waits on the network.
#[test]
fn the_pre_play_lookup_never_waits_on_a_refresh_in_flight() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("pre-play");
    load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &key),
    );
    let state = State::new();
    let visibility = release_mirror::Visibility::new();
    let start = Instant::now();
    visibility.ask(start, false, || Some(true));
    let (started, in_flight) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let wait = || {
        started.send(()).unwrap();
        released.lock().unwrap().recv().unwrap();
    };
    std::thread::scope(|scope| {
        // A refresh of the catalog: the gate open, the mirror slow to answer.
        scope.spawn(|| {
            current_in(&state, &dir, &|| Gate::Hidden, &no_held, &|| {
                wait();
                (Binding::Unbound, None)
            })
        });
        // A visibility probe made afresh, GitHub slow to answer.
        scope.spawn(|| {
            visibility.ask(start, true, || {
                wait();
                Some(true)
            })
        });
        in_flight.recv().unwrap();
        in_flight.recv().unwrap();
        let (said, heard) = std::sync::mpsc::channel();
        let (state, dir, keys, visibility) = (&state, &dir, &keys, &visibility);
        scope.spawn(move || {
            let catalog = held_in(state, dir, "https://m.test", keys, &floor());
            let gate = visibility.believed(start);
            said.send((catalog.bound().map(|c| c.catalog.seq), gate))
                .unwrap();
        });
        let got = heard.recv_timeout(Duration::from_secs(5));
        release.send(()).unwrap();
        release.send(()).unwrap();
        assert_eq!(
            got.expect("the pre-play lookup waited on the network"),
            (Some(5), Some(true))
        );
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// A release list from GitHub, Kira's mirror or a saved copy that names tags of our builds' form
/// (one below the floor, one no catalog lists, one the catalog lists with other fields): only the
/// active catalog's builds are offered, as it lists them; with no catalog, none.
#[test]
fn only_the_catalog_in_use_offers_our_builds() {
    let crafted = |tag: &str| {
        serde_json::json!({"tag_name": tag, "name": "crafted", "draft": false, "prerelease": false,
                           "published_at": "2026-12-05T00:00:00Z",
                           "assets": [{"name": GAME, "size": 1}]})
    };
    let list = serde_json::json!([
        {"tag_name": "nightly", "name": "Nightly 2026-11-22 · f1bb66f", "draft": false,
         "prerelease": false, "assets": []},
        crafted("nightly-2026-11-20-f1bb66f-mirror.1"),
        crafted("nightly-2026-12-05-abcdef1-mirror.1"),
        crafted(BUILD),
    ]);
    let tags = |list: &serde_json::Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|r| r["tag_name"].as_str().unwrap().to_owned())
            .collect()
    };
    let l = loaded();
    let offered_now = offered(&list, Some(&l));
    assert_eq!(tags(&offered_now), ["nightly", BUILD]);
    let build = &offered_now[1];
    assert_eq!(
        build["name"],
        "Nightly 2026-12-03 · 8c40222 (mirror build 1)"
    );
    assert_eq!(build["assets"][0]["size"], ARCHIVE.len());
    assert_eq!(tags(&offered(&list, None)), ["nightly"]);
}

/// A record of the last commit that is garbled, empty or can't be read is never a first run: no
/// catalog is taken (an older one would undo a takedown), the kept one isn't used, and the record
/// is left as it is.
#[test]
fn an_unreadable_or_garbled_record_is_never_a_first_run() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let garble = |p: &Path| std::fs::write(p, "seq five\n").unwrap();
    let empty = |p: &Path| std::fs::write(p, "").unwrap();
    let unreadable = |p: &Path| {
        std::fs::remove_file(p).unwrap();
        std::fs::create_dir(p).unwrap();
    };
    let breaks: [(&str, Break); 3] = [
        ("garbled", &garble),
        ("empty", &empty),
        ("unreadable", &unreadable),
    ];
    let (older, newer, none) = (
        signed_mirror(&catalog(3), &key),
        signed_mirror(&catalog(6), &key),
        mirror(vec![]),
    );
    let mirrors: [&Fetch; 3] = [&older, &newer, &none];
    for (what, break_it) in breaks {
        let dir = store(&format!("record-{what}"));
        let (taken, _) = load(
            "https://m.test",
            &dir,
            &keys,
            &floor(),
            &signed_mirror(&catalog(5), &key),
        );
        assert_eq!(taken.bound().unwrap().catalog.seq, 5);
        break_it(&dir.join(COMMITTED));
        for fetch in mirrors {
            let (taken, why) = load("https://m.test", &dir, &keys, &floor(), fetch);
            assert!(
                matches!(taken, Binding::Unavailable { damaged: true, .. }),
                "{what}"
            );
            assert!(why.unwrap().contains("can't be read"), "{what}");
        }
        // The mirror isn't even asked.
        let asked: &Fetch = &|url, _| panic!("{url} asked with the record damaged");
        let (taken, _) = load("https://m.test", &dir, &keys, &floor(), asked);
        assert!(
            matches!(taken, Binding::Unavailable { damaged: true, .. }),
            "{what}"
        );
        let held = held_in(&State::new(), &dir, "https://m.test", &keys, &floor());
        assert!(
            matches!(held, Binding::Unavailable { damaged: true, .. }),
            "{what}"
        );
        assert!(read_mark(&dir).is_err(), "{what}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Another launcher commits seq 6, deleting seq 5's copy, between this one's read of the record
/// (5's) and of the copy: the read follows the new record instead of finding no catalog.
#[test]
fn a_kept_read_while_another_launcher_commits_reads_the_new_one() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("cleanup");
    let (taken, _) = load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &key),
    );
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    let six = bytes(&catalog(6));
    let sig = key.sign_bytes(&message(&six));
    let mark = (6, sha(&six));
    let first = std::cell::Cell::new(true);
    let read = |path: &Path| {
        if first.replace(false) {
            commit(&dir, &six, &sig, &mark, &write_durable, &|| Gate::Hidden).unwrap();
        }
        std::fs::read(path)
    };
    let kept = read_kept_with(&dir, &keys, &floor(), "https://m.test", &read);
    assert_eq!(kept.bound().unwrap().catalog.seq, 6);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Other launchers commit four times in a row while this one reads its kept copy: it gives up as
/// unavailable, never as no catalog committed, which would lift what the catalog binds.
#[test]
fn a_kept_read_outlasted_by_commits_is_unavailable_never_unbound() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("outlasted");
    let (taken, _) = load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &key),
    );
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    let next = std::cell::Cell::new(6);
    let read = |path: &Path| {
        if path.extension().is_some_and(|e| e == "json") {
            let seq = next.replace(next.get() + 1);
            let body = bytes(&catalog(seq));
            let sig = key.sign_bytes(&message(&body));
            commit(
                &dir,
                &body,
                &sig,
                &(seq, sha(&body)),
                &write_durable,
                &|| Gate::Hidden,
            )
            .unwrap();
        }
        std::fs::read(path)
    };
    let kept = read_kept_with(&dir, &keys, &floor(), "https://m.test", &read);
    assert!(
        matches!(&kept, Binding::Unavailable { damaged: false, why } if why.contains("kept changing")),
        "{kept:?}"
    );
    assert_eq!(next.get(), 10, "four tries");
    // Once the commits stop, the newest is read.
    let kept = read_kept_with(&dir, &keys, &floor(), "https://m.test", &|p| {
        std::fs::read(p)
    });
    assert_eq!(kept.bound().unwrap().catalog.seq, 9);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The kept copy's signature can't be read for a moment while the mirror can't be reached: the
/// catalog is unavailable, not absent, and nothing remembers it, so the pre-play lookup (held) and
/// the next refresh both read it again at once, with no file deleted.
#[test]
fn a_kept_copy_unreadable_for_a_moment_is_read_again_at_the_next_ask() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("transient");
    load(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &signed_mirror(&catalog(5), &key),
    );
    let state = State::new();
    let failing = std::cell::Cell::new(true);
    let read = |path: &Path| {
        if failing.get() && path.extension().is_some_and(|e| e == "sig") {
            return Err(std::io::Error::other("busy"));
        }
        std::fs::read(path)
    };
    let refresh = || {
        let kept = read_kept_with(&dir, &keys, &floor(), "https://m.test", &read);
        (kept, None)
    };
    let got = current_in(&state, &dir, &|| Gate::Hidden, &no_held, &refresh);
    assert!(
        matches!(&got, Binding::Unavailable { damaged: false, why } if why.contains(".sig: busy")),
        "{got:?}"
    );
    failing.set(false);
    let held = held_in(&state, &dir, "https://m.test", &keys, &floor());
    assert_eq!(held.bound().unwrap().catalog.seq, 5);
    let got = current_in(&state, &dir, &|| Gate::Hidden, &no_held, &refresh);
    assert_eq!(got.bound().unwrap().catalog.seq, 5);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A catalog committed but unavailable: the registry's index and every address only a catalog
/// lists fall back to nothing, not to the built-in table, and none of its builds or tools reads as
/// listed. A built-in address no catalog can change keeps its built-in digest and copy.
#[test]
fn an_unavailable_catalog_never_falls_back_to_the_built_in_table() {
    let built_in = release_mirror::frozen_table(release_mirror::FROZEN)
        .find(|f| f.key.starts_with("mods/pages/icons/"))
        .unwrap();
    let icon = format!(
        "https://horizon-rust.github.io/horizon-mods/{}",
        built_in.key.trim_start_matches("mods/pages/")
    );
    assert_eq!(
        release_mirror::frozen_sha256(&icon).as_deref(),
        Some(built_in.sha256)
    );
    IN_TEST.with(|c| {
        *c.borrow_mut() = Binding::Unavailable {
            damaged: false,
            why: "the copy can't be read".into(),
        }
    });
    assert_eq!(
        release_mirror::frozen_sha256(&icon).as_deref(),
        Some(built_in.sha256)
    );
    assert_eq!(
        release_mirror::frozen_sha256_held(&icon).as_deref(),
        Some(built_in.sha256)
    );
    assert_eq!(release_mirror::frozen_sha256(INDEX_URL), None);
    assert_eq!(release_mirror::frozen_sha256_held(INDEX_URL), None);
    let only_listed = "https://horizon-rust.github.io/horizon-mods/icons/only-listed.png";
    assert_eq!(release_mirror::frozen_sha256(only_listed), None);
    let unread = || Err::<Option<Vec<u8>>, _>("the copy can't be read".to_owned());
    let table = |_: &str| Ok(Some(b"table".to_vec()));
    assert_eq!(
        release_mirror::frozen_copy_by(unread(), &icon, table),
        Ok(Some(b"table".to_vec()))
    );
    for url in [INDEX_URL, only_listed] {
        assert_eq!(
            release_mirror::frozen_copy_by(unread(), url, table),
            Err("the copy can't be read".to_owned())
        );
        assert_eq!(
            release_mirror::frozen_copy(url),
            Err("the copy can't be read".to_owned())
        );
    }
    assert_eq!(object_copy(&icon), Err("the copy can't be read".to_owned()));
    assert_eq!(digest(BUILD, GAME), None);
    IN_TEST.with(|c| *c.borrow_mut() = Binding::Unbound);
}

/// The kept copy of the catalog committed is gone (or damaged): the mirror's copy of that same
/// catalog is used and kept again, so the launcher has it the next time it can't reach the mirror.
#[test]
fn a_kept_copy_gone_is_kept_again_from_the_mirrors_same_catalog() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("rekept");
    let five = signed_mirror(&catalog(5), &key);
    let (taken, _) = load("https://m.test", &dir, &keys, &floor(), &five);
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    let (file, sig) = generation(&dir, &read_mark(&dir).unwrap().unwrap().1);
    let breaks: [(&str, Break); 3] = [
        ("copy gone", &|_| std::fs::remove_file(&file).unwrap()),
        ("signature gone", &|_| std::fs::remove_file(&sig).unwrap()),
        ("copy changed", &|_| std::fs::write(&file, b"{}").unwrap()),
    ];
    for (what, break_it) in breaks {
        break_it(&dir);
        let (taken, _) = load("https://m.test", &dir, &keys, &floor(), &mirror(vec![]));
        assert!(matches!(taken, Binding::Unavailable { .. }), "{what}");
        let (taken, why) = load("https://m.test", &dir, &keys, &floor(), &five);
        assert_eq!(
            (taken.bound().unwrap().catalog.seq, why),
            (5, None),
            "{what}"
        );
        let (taken, why) = load("https://m.test", &dir, &keys, &floor(), &mirror(vec![]));
        assert_eq!(
            (taken.bound().unwrap().catalog.seq, why),
            (5, None),
            "{what}"
        );
    }
    assert_eq!(read_mark(&dir).unwrap().unwrap().0, 5);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A kept copy written again from the mirror's same catalog while another launcher commits a newer
/// one: the newer one is followed, never the one repaired (finding 4 of the BLOCK of 3b82388).
#[test]
fn a_repair_outrun_by_a_newer_commit_follows_the_newer_one() {
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let dir = store("repair-outrun");
    let five = signed_mirror(&catalog(5), &key);
    let (taken, _) = load("https://m.test", &dir, &keys, &floor(), &five);
    assert_eq!(taken.bound().unwrap().catalog.seq, 5);
    let (file, _) = generation(&dir, &read_mark(&dir).unwrap().unwrap().1);
    std::fs::remove_file(&file).unwrap();
    // The other launcher's seq 6, committed while this one writes seq 5's copy again.
    let six = signed_mirror(&catalog(6), &key);
    let six_bytes = six(&format!("https://m.test/{FILE}"), MAX_BYTES)
        .unwrap()
        .unwrap();
    let six_sig = six(&format!("https://m.test/{SIGNATURE}"), MAX_SIGNATURE)
        .unwrap()
        .unwrap();
    let six_digest = horizon_release_sign::sha256_hex(&six_bytes);
    let raced = std::cell::Cell::new(false);
    let put = |path: &Path, data: &[u8]| {
        if !raced.replace(true) {
            let (file, sig) = generation(&dir, &six_digest);
            std::fs::write(file, &six_bytes)?;
            std::fs::write(sig, &six_sig)?;
            std::fs::write(dir.join(COMMITTED), format!("6 {six_digest}\n"))?;
        }
        write_durable(path, data)
    };
    let (taken, _) = load_with(
        "https://m.test",
        &dir,
        &keys,
        &floor(),
        &five,
        &put,
        &|| Gate::Hidden,
    );
    assert!(raced.get());
    assert_eq!(taken.bound().unwrap().catalog.seq, 6);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The binding and whether the mirror may be fetched from, for each gate before, during and after
/// a refresh, with seq 5 committed and the mirror serving seq 6. Only GitHub known to show Horizon
/// lifts the binding; while it can't be asked, the catalog taken stays bound and nothing new is
/// fetched (finding 1 of the BLOCK of 3b82388: an inconclusive probe after a refresh gave none).
#[test]
fn only_github_showing_horizon_lifts_the_binding_and_only_hidden_fetches() {
    use std::cell::Cell;
    let (key, _) = SigningKey::generate().unwrap();
    let keys = [key.public()];
    let six = signed_mirror(&catalog(6), &key);
    let seq = |b: &Binding| match b {
        Binding::Bound(c) => Some(c.catalog.seq),
        Binding::Unbound => None,
        Binding::Unavailable { .. } => panic!("unavailable"),
    };
    for (gate, before, during, after, fetches_now) in [
        (Gate::Hidden, Some(6), Some(6), Some(6), true),
        (Gate::Unknown, Some(5), Some(6), Some(6), false),
        (Gate::Visible, None, None, None, false),
    ] {
        let dir = store(&format!("gate-table-{gate:?}"));
        load(
            "https://m.test",
            &dir,
            &keys,
            &floor(),
            &signed_mirror(&catalog(5), &key),
        );
        let held = || held_in(&State::new(), &dir, "https://m.test", &keys, &floor());
        let read = || load("https://m.test", &dir, &keys, &floor(), &six);
        // Before: nothing read in this process yet.
        let state = State::new();
        let now = Cell::new(gate);
        let at = || now.get();
        let got = binding_by(
            gate,
            || current_in(&state, &dir, &at, &no_held, &read),
            held,
        );
        assert_eq!(seq(&got), before, "{gate:?} before");
        // During: GitHub hides Horizon when the refresh starts, and the gate is `gate` once it
        // has read the mirror.
        let dir2 = store(&format!("gate-table-during-{gate:?}"));
        load(
            "https://m.test",
            &dir2,
            &keys,
            &floor(),
            &signed_mirror(&catalog(5), &key),
        );
        let state = State::new();
        now.set(Gate::Hidden);
        let read2 = || {
            let read = load("https://m.test", &dir2, &keys, &floor(), &six);
            now.set(gate);
            read
        };
        let got = current_in(&state, &dir2, &at, &no_held, &read2);
        assert_eq!(seq(&got), during, "{gate:?} during");
        // After: the refresh held in this process, asked again at `gate`.
        let held2 = || held_in(&state, &dir2, "https://m.test", &keys, &floor());
        let no_read = || -> (Binding, Option<String>) { panic!("read again") };
        let got = binding_by(
            gate,
            || current_in(&state, &dir2, &at, &no_held, &no_read),
            held2,
        );
        assert_eq!(seq(&got), after, "{gate:?} after");
        assert_eq!(fetches(gate), fetches_now, "{gate:?} fetches");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }
}

/// `mirror-catalog` says which of the three gates holds: GitHub not answering is never "shut".
#[test]
fn the_status_names_each_gate() {
    assert!(gate_line(Gate::Hidden).contains("gate: open"));
    let unknown = gate_line(Gate::Unknown);
    assert!(
        unknown.contains("GitHub can't be asked right now"),
        "{unknown}"
    );
    assert!(unknown.contains("still binds"), "{unknown}");
    assert!(!unknown.contains("shut"), "{unknown}");
    assert!(gate_line(Gate::Visible).contains("gate is shut"));
}
