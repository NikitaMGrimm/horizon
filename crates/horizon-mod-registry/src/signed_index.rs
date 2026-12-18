use crate::{App, Refusal};
use axum::{
    body::Bytes,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use horizon_release_sign::{
    dist,
    dist_store::{self, Anchor},
    sha256_hex,
};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const FRESH: Duration = Duration::from_secs(30);
const DEADLINE: Duration = Duration::from_secs(7);
const MAX_INDEX: u64 = 4 << 20;

type Entry = (Instant, Result<Bytes, ()>);

pub(super) struct Cache {
    // Keep the roles and sequence checkpoint beside the database on the service's volume.
    records: Option<PathBuf>,
    current: Arc<Mutex<Option<Entry>>>,
}

impl Cache {
    pub(super) fn new(database: &Path) -> Self {
        Self {
            records: (database != Path::new(":memory:")).then(|| database.with_extension("dist")),
            current: Arc::default(),
        }
    }
}

pub(super) async fn serve(State(app): State<App>) -> Result<Response, Refusal> {
    let cache = &app.0.signed_index;
    let unavailable = || {
        Refusal::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "The signed registry is unavailable.",
        )
    };
    let mut current = cache.current.clone().lock_owned().await;
    let body = if let Some((_, body)) = current.as_ref().filter(|(at, _)| at.elapsed() < FRESH) {
        body.clone()
    } else {
        let records = cache.records.clone().ok_or_else(unavailable)?;
        // A disconnected request must not release the lock while its worker is still fetching.
        tokio::task::spawn_blocking(move || {
            let body = fetch(&records)
                .map_err(|error| eprintln!("signed registry refresh failed: {error}"));
            *current = Some((Instant::now(), body.clone()));
            body
        })
        .await
        .map_err(|_| unavailable())?
    };
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body.map_err(|()| unavailable())?,
    )
        .into_response())
}

fn fetch(records: &Path) -> Result<Bytes, String> {
    let agent = ureq::AgentBuilder::new().redirects(0).build();
    let deadline = Instant::now() + DEADLINE;
    let get = |url: &str, limit: usize| -> Result<Option<Vec<u8>>, String> {
        let now = Instant::now();
        if now >= deadline {
            return Err("registry refresh timed out".into());
        }
        let response = match agent.get(url).timeout(deadline - now).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        if response.status() != 200 {
            return Err(format!("unexpected registry status {}", response.status()));
        }
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > limit {
            return Err("registry response is larger than its limit".into());
        }
        Ok(Some(bytes))
    };
    refresh(records, &Anchor::built_in(), get)
}

fn refresh(
    records: &Path,
    anchor: &Anchor,
    mut get: impl FnMut(&str, usize) -> Result<Option<Vec<u8>>, String>,
) -> Result<Bytes, String> {
    dist_store::private_dir(records, anchor)?;
    let base = horizon_addresses::DIST_BASES[0];
    let origin = base
        .strip_suffix("{tag}/{file}")
        .ok_or("invalid built-in distribution base")?;
    let metadata = format!("{origin}dist/");
    let mut received = None;
    let mut transport_error = None;
    // The store also tries bases named in older lists. Only request registry metadata and
    // numbered roles from the built-in mirror, never arbitrary paths or the releases list.
    let refreshed = dist_store::refresh(records, anchor, &[base.into()], |url, limit| {
        let name = url.strip_prefix(&metadata).unwrap_or_default();
        let role = name
            .strip_prefix("roles-")
            .and_then(|s| s.strip_suffix(".json"))
            .is_some_and(|epoch| !epoch.is_empty() && epoch.bytes().all(|b| b.is_ascii_digit()));
        if !role && name != "registry.json" {
            return Err("unused distribution path".into());
        }
        let bytes = get(url, limit)
            .inspect_err(|e| transport_error = Some(e.clone()))?
            .ok_or("missing distribution file")?;
        if !role {
            received = Some(sha256_hex(&bytes));
        }
        Ok(bytes)
    })?;
    if let Some(error) = transport_error {
        return Err(error);
    }
    // The launcher's offline fallback may retain a previous list after a refused refresh.
    // Publish only the envelope just fetched, accepted against the persistent checkpoint.
    let list = refreshed.snapshot.list(dist::Kind::Registry)?;
    if refreshed.roles != dist::WalkEnd::Current || received.as_ref() != Some(&list.digest) {
        return Err("the mirror did not supply a current verified registry".into());
    }
    let registry = refreshed.snapshot.registry()?;
    let pin = &registry.index;
    if pin.size > MAX_INDEX {
        return Err("registry index is larger than the website can serve".into());
    }
    // The site only serves the mirror's mod paths. Follow the signed pin on that mirror.
    let object_base = format!("{origin}mods/{{tag}}/{{file}}");
    if !registry.bases.contains(&object_base) {
        return Err("the signed registry does not name this mirror".into());
    }
    let bytes = get(
        &dist::fill(&object_base, "objects", &pin.sha256),
        pin.size as usize,
    )?
    .ok_or("missing registry index")?;
    if bytes.len() as u64 != pin.size || sha256_hex(&bytes) != pin.sha256 {
        return Err("registry index failed its signed size or digest check".into());
    }
    Ok(bytes.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dist::{Envelope, Kind, Root};
    use horizon_release_sign::SigningKey;
    use serde_json::json;

    #[test]
    fn only_a_freshly_accepted_registry_can_publish_its_object() {
        let key = SigningKey::generate().unwrap().0;
        let sign = |kind, seq, body: serde_json::Value| {
            let payload =
                dist::make_payload(kind, 1, seq, "t", body.to_string().as_bytes()).unwrap();
            let mut envelope = Envelope::new(&payload);
            envelope.sign(kind, &key).unwrap();
            envelope.to_bytes()
        };
        let roles = sign(
            Kind::Roles,
            0,
            json!({
                "root": {"keys": [key.public_base64()], "threshold": 1},
                "releases": [], "launcher": [], "registry": [key.public_base64()],
                "floors": {"releases": 0, "registry": 0},
            }),
        );
        let anchor = Anchor {
            root: Root::new(vec![key.public()], 1).unwrap(),
            chain: &[&roles],
        };
        let records = std::env::temp_dir().join(format!("registry-{}", anchor.root.digest()));
        let index = br#"{"schema":1,"projects":[]}"#;
        let digest = sha256_hex(index);
        let list = |seq| {
            sign(
                Kind::Registry,
                seq,
                json!({
                    "index": {"size": index.len(), "sha256": digest},
                    "bases": ["https://dl.playhorizon.dev/mods/{tag}/{file}"],
                }),
            )
        };
        let load = |registry: Option<Vec<u8>>, object: &[u8]| {
            refresh(&records, &anchor, |url, _| match url {
                "https://dl.playhorizon.dev/dist/registry.json" => Ok(registry.clone()),
                "https://dl.playhorizon.dev/dist/roles-2.json" => Ok(None),
                _ if url == format!("https://dl.playhorizon.dev/mods/objects/{digest}") => {
                    Ok(Some(object.to_vec()))
                }
                _ => panic!("unexpected mirror request {url}"),
            })
        };
        assert_eq!(load(Some(list(2)), index).unwrap().as_ref(), index);
        assert!(load(Some(list(1)), index).is_err());
        assert!(load(None, index).is_err());
        assert!(load(Some(b"invalid".to_vec()), index).is_err());
        assert!(load(Some(list(2)), br#"{"schema":2,"projects":[]}"#).is_err());
        assert_eq!(load(Some(list(2)), index).unwrap().as_ref(), index);
        std::fs::remove_dir_all(records).unwrap();
    }
}
