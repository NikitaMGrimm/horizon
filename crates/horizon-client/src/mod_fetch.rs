//! The original Java jars a mod's `[[jar]]` tables pin, fetched when the cache holds none, from
//! the address the table names (a CurseForge file, which Modrinth's index does not carry).
//!
//! A jar is kept only when its bytes hash to the manifest's SHA-512, so the manifest decides what
//! enters the cache, not where it came from. The game names no address of its own: a jar without
//! a `url` is the launcher's to look up and fetch. A file that cannot be fetched stays missing,
//! so the caller's refusal names it and the content mod owning it is refused.

use horizon_mod_package::manifest::MissingJar;
use sha2::{Digest, Sha512};
use std::{
    io::{Read, Write},
    path::Path,
    time::Duration,
};

const AGENT: &str = concat!(
    "horizon-rust/horizon/",
    env!("CARGO_PKG_VERSION"),
    " (in-game mod jars)"
);
/// The same ceiling launcher preparation and the port tools use.
const MAX_JAR: u64 = 512 << 20;
/// A transfer slower than this is not waited on: startup cannot block on a server that drips.
const TRANSFER: Duration = Duration::from_secs(600);

/// Download every jar of `missing` that names a `url` into the cache beside it.
pub fn fetch_missing(store: &Path, missing: &[MissingJar]) {
    let wanted: Vec<&MissingJar> = missing.iter().filter(|jar| jar.url.is_some()).collect();
    if wanted.is_empty() {
        return;
    }
    if let Err(error) = std::fs::create_dir_all(store) {
        log::warn!("Horizon: {}: {error}", store.display());
        return;
    }
    for jar in wanted {
        let Some(url) = jar.url.as_deref() else {
            continue;
        };
        log::info!(
            "Horizon: fetching {} {} from {url}",
            jar.jar.id(),
            jar.jar.version()
        );
        if let Err(error) = download(url, jar.jar.sha512(), &jar.path) {
            log::warn!(
                "Horizon: {} {} was not fetched: {error}",
                jar.jar.id(),
                jar.jar.version()
            );
        }
    }
}

/// Fetch `url` into `dest`, keeping it only when the bytes hash to `sha512`. The file is written
/// to a staging file of this process's own and renamed once checked, so a failed fetch leaves no
/// jar behind and a second game downloading the same jar cannot replace its contents.
fn download(url: &str, sha512: &str, dest: &Path) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err(format!("{url:?} is not an https address"));
    }
    let response = agent().get(url).call().map_err(|error| error.to_string())?;
    let status = response.status();
    if !(200..300).contains(&status) {
        return Err(format!("{url:?} answered {status}"));
    }
    let part = dest.with_extension(format!("{}.part", std::process::id()));
    let stored = store(response.into_reader(), sha512, &part)
        .and_then(|()| std::fs::rename(&part, dest).map_err(|error| error.to_string()));
    if stored.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    stored
}

/// Hash and write a jar stream, refusing anything larger than [`MAX_JAR`], slower than
/// [`TRANSFER`], or with another hash.
fn store(mut reader: impl Read, sha512: &str, part: &Path) -> Result<(), String> {
    let mut file =
        std::fs::File::create(part).map_err(|error| format!("{}: {error}", part.display()))?;
    let started = std::time::Instant::now();
    let mut hash = Sha512::new();
    let mut size = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        if started.elapsed() > TRANSFER {
            return Err(format!(
                "the download took longer than {} s",
                TRANSFER.as_secs()
            ));
        }
        let read = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.to_string()),
        };
        size += read as u64;
        if size > MAX_JAR {
            return Err(format!("the file is larger than {MAX_JAR} bytes"));
        }
        hash.update(&buf[..read]);
        file.write_all(&buf[..read]).map_err(|e| e.to_string())?;
    }
    let digest: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if !digest.eq_ignore_ascii_case(sha512) {
        return Err(format!(
            "its SHA-512 is {digest}, not the manifest's {sha512}"
        ));
    }
    Ok(())
}

/// A redirect is not followed: it could lead anywhere, and the manifest names one address, so a
/// file behind a redirect is refused rather than fetched from a host no manifest named.
fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .https_only(true)
        .redirects(0)
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(30))
        .user_agent(AGENT)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_mod_package::manifest::JarRef;

    fn missing(url: Option<&str>, store: &Path) -> MissingJar {
        let jar = JarRef::new("example".into(), "1".into(), "a".repeat(128)).unwrap();
        let jar = match url {
            Some(url) => jar.with_url(url.into()).unwrap(),
            None => jar,
        };
        MissingJar {
            owners: vec!["alpha".into()],
            path: jar.cache_path(store),
            url: jar.url().map(str::to_owned),
            jar,
        }
    }

    #[test]
    fn a_jar_without_an_address_is_the_launchers_to_fetch() {
        let store =
            std::env::temp_dir().join(format!("horizon-mod-fetch-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store);
        fetch_missing(&store, &[missing(None, &store)]);
        assert!(!store.exists(), "nothing to fetch, so nothing was made");
    }

    #[test]
    fn a_file_is_kept_only_when_its_hash_matches_the_manifest() {
        let dir = std::env::temp_dir().join(format!("horizon-mod-fetch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = b"an original jar";
        let sha512: String = Sha512::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let dest = dir.join("kept.jar");
        let part = dest.with_extension("jar.part");
        store(&bytes[..], &sha512, &part).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), bytes);

        let wrong = "0".repeat(128);
        assert!(store(&bytes[..], &wrong, &part).is_err());
        // A refused file is never larger than the ceiling either.
        let oversized = vec![0u8; MAX_JAR as usize + 1];
        assert!(store(&oversized[..], &sha512, &part).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
