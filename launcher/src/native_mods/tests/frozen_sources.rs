//! The sources a native build downloads, read from a local copy of Horizon's download mirror
//! while GitHub hides Horizon (`release_mirror::frozen_copy`): the end-to-end check of the frozen
//! horizon-mixins and Horizon archives that needs no prepared game. Ignored by default: it
//! installs the launcher's Rust and builds the tool. Run it with `HORIZON_RELEASE_MIRROR` set to
//! the local mirror; `HORIZON_E2E_TAMPERED=1` when that mirror serves both archives changed, which
//! must be refused with nothing unpacked or built.
use super::*;

#[test]
#[ignore = "network: needs a local copy of the mirror in HORIZON_RELEASE_MIRROR"]
fn the_frozen_sources_build_the_tool_and_unpack_the_game_source() {
    let tampered = std::env::var_os("HORIZON_E2E_TAMPERED").is_some();
    let sdk = crate::release_mirror::RELEASES
        .iter()
        .find_map(|r| r.tag.strip_prefix("sdk-"))
        .unwrap();
    let rust = rust_toolchain::install(|_| {}).unwrap();
    let tool = mixins_patch::tool(&rust, &sdk_cache::Provenance::Official, &|_| {});
    let source = source(sdk);
    eprintln!("tool: {tool:?}\nsource: {source:?}");
    if tampered {
        for got in [tool.map(|_| ()), source.map(|_| ())] {
            assert!(got
                .unwrap_err()
                .contains("is not the copy this launcher knows"));
        }
        let tools = root().join("tools");
        let built: Vec<_> = walk(&tools)
            .into_iter()
            .filter(|p| p.ends_with("bin"))
            .collect();
        assert!(built.is_empty(), "{built:?}");
        assert!(!root().join("source").join(sdk).exists());
    } else {
        assert!(tool.unwrap().is_file());
        let source = source.unwrap();
        assert!(source.join("Cargo.toml").is_file());
        assert_eq!(
            fs::read_to_string(source.join(".horizon-revision")).unwrap(),
            sdk
        );
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        found.push(entry.path());
        if entry.path().is_dir() {
            found.extend(walk(&entry.path()));
        }
    }
    found
}
