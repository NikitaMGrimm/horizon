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
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const FRESH: Duration = Duration::from_secs(30);
const DEADLINE: Duration = Duration::from_secs(7);
const MAX_INDEX: u64 = 4 << 20;

pub(super) struct Cache {
    // Keep the roles and sequence checkpoint beside the database on the service's volume.
    records: Option<PathBuf>,
    current: Mutex<Option<(Instant, Result<Bytes, ()>)>>,
}

impl Cache {
    pub(super) fn new(database: &Path) -> Self {
        Self {
            records: (database != Path::new(":memory:")).then(|| database.with_extension("dist")),
            current: Mutex::new(None),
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
    let mut current = cache.current.lock().await;
    let body = if let Some((_, body)) = current.as_ref().filter(|(at, _)| at.elapsed() < FRESH) {
        body.clone()
    } else {
        let records = cache.records.clone().ok_or_else(unavailable)?;
        let body = tokio::task::spawn_blocking(move || fetch(&records))
            .await
            .map_err(|_| unavailable())?
            .map_err(|error| eprintln!("signed registry refresh failed: {error}"));
        *current = Some((Instant::now(), body.clone()));
        body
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
    let anchor = Anchor::built_in();
    dist_store::private_dir(records, &anchor)?;
    let base = horizon_addresses::DIST_BASES[0];
    let origin = base
        .split_once('{')
        .ok_or("invalid built-in distribution base")?
        .0;
    let agent = ureq::AgentBuilder::new().redirects(0).build();
    let deadline = Instant::now() + DEADLINE;
    let get = |url: &str, limit: usize| -> Result<Vec<u8>, String> {
        if !url.starts_with(origin) {
            return Err("registry URL is outside the configured mirror".into());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err("registry refresh timed out".into());
        }
        let response = agent
            .get(url)
            .timeout(deadline - now)
            .call()
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > limit {
            return Err("registry response is larger than its limit".into());
        }
        Ok(bytes)
    };
    let refreshed = dist_store::refresh(records, &anchor, &[base.into()], get)?;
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
    )?;
    if bytes.len() as u64 != pin.size || sha256_hex(&bytes) != pin.sha256 {
        return Err("registry index failed its signed size or digest check".into());
    }
    Ok(bytes.into())
}
