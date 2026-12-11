//! Account calls over the session: who is signed in, the experiences they
//! own, downloading places and assets, and publishing a place version.

use std::io::Read;

use serde::Serialize;

use crate::config::AccountConfig;
use crate::session::{self, Cookie, CookieSource, ProfileCache, Session};
use crate::{Error, Result};

/// Public develop endpoints used for experience and place names.
pub const DEVELOP_URL: &str = "https://develop.roblox.com/v1/universes";

/// Public asset delivery (no authentication; see docs/MATERIALS.md): replies
/// with JSON `locations`, each a CDN URL whose body is often gzip.
pub const PUBLIC_ASSET_DELIVERY_URL: &str = "https://assetdelivery.roblox.com/v2/assetId";
/// Batch asset delivery endpoint: POST JSON array of `{requestId, assetId, version?}`
/// resolves up to 100 CDN locations in one HTTP round trip (~4 ms upstream) and
/// one rate-limit token instead of N serial single-asset calls.
pub const PUBLIC_ASSET_BATCH_URL: &str = "https://assetdelivery.roblox.com/v2/assets/batch";
/// Asset delivery's redirecting endpoint: GET `{url}?id={assetId}` answers
/// 302 to the CDN copy (or a JSON refusal: 401 private, 404 unknown).
/// Anonymous requests to it are allowed 3000 a minute per address
/// (`x-ratelimit-limit` in its replies, measured 2026-11) against 20 for
/// the v2 descriptor: a place that preloads its ~2000 animations and sounds
/// exhausts v2 in a second and then waits out 429s for an hour.
pub const PUBLIC_ASSET_V1_URL: &str = "https://assetdelivery.roblox.com/v1/asset/";

/// An asset delivery failure with retry information from the HTTP response.
#[derive(Debug)]
pub enum AssetDownloadError {
    Transient {
        status: u16,
        retry_after: Option<ureq::http::HeaderValue>,
        error: Error,
    },
    /// Asset delivery answered, and said no: private to its owner
    /// ("Authentication required to access Asset."), deleted, moderated.
    /// Asking again this session gets the same answer (and costs a
    /// request); a login session may change it.
    Refused(Error),
    Other(Error),
}

impl AssetDownloadError {
    pub(crate) fn transient_response(
        asset_id: u64,
        stage: &str,
        response: &ureq::http::Response<ureq::Body>,
    ) -> Option<Self> {
        let status = response.status().as_u16();
        if !matches!(status, 429 | 502 | 503) {
            return None;
        }
        let retry_after = response.headers().get("retry-after").cloned();
        Some(Self::Transient {
            status,
            retry_after,
            error: Error(format!("asset {asset_id}: {stage} returned HTTP {status}")),
        })
    }
}

impl std::fmt::Display for AssetDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transient { error, .. } | Self::Refused(error) | Self::Other(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AssetDownloadError {}

impl From<Error> for AssetDownloadError {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

impl From<AssetDownloadError> for Error {
    fn from(error: AssetDownloadError) -> Self {
        match error {
            AssetDownloadError::Transient { error, .. }
            | AssetDownloadError::Refused(error)
            | AssetDownloadError::Other(error) => error,
        }
    }
}

/// Downloads a public asset anonymously: GET the v1 redirect (else the v2
/// descriptor), then the CDN location it names; gzip bodies are inflated.
/// No cookie, key or token is sent, so only assets Roblox serves to anyone
/// come back.
pub fn public_asset(asset_id: u64) -> Result<Vec<u8>> {
    public_asset_typed(asset_id).map_err(Error::from)
}

/// Like [`public_asset`], with HTTP retry information for download scheduling.
pub fn public_asset_typed(asset_id: u64) -> std::result::Result<Vec<u8>, AssetDownloadError> {
    let a = agent();
    let location = public_asset_location(&a, asset_id)?;
    download_location(&a, asset_id, &location)
}

/// The CDN URL of a public asset: the v1 redirect, else (an answer that is
/// neither a redirect nor a refusal) the v2 descriptor's first location.
fn public_asset_location(a: &ureq::Agent, asset_id: u64) -> std::result::Result<String, AssetDownloadError> {
    let url = format!("{PUBLIC_ASSET_V1_URL}?id={asset_id}");
    let mut r = a
        .get(&url)
        .config()
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .call()
        .map_err(Error::from)?;
    if let Some(error) = AssetDownloadError::transient_response(asset_id, "public asset delivery", &r) {
        return Err(error);
    }
    if r.status().is_redirection() {
        if let Some(location) = r.headers().get("location").and_then(|l| l.to_str().ok()) {
            return Ok(location.to_string());
        }
    }
    let text = r.body_mut().read_to_string().unwrap_or_default();
    if let Some(why) = refusal(&text) {
        return Err(AssetDownloadError::Refused(Error(format!(
            "asset {asset_id}: public asset delivery: {why}"
        ))));
    }
    public_asset_location_v2(a, asset_id)
}

/// The message of a JSON `errors` answer (`{"errors":[{"code":11,"message":"…"}]}`).
fn refusal(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    v.pointer("/errors/0/message")
        .and_then(|m| m.as_str())
        .filter(|m| !m.is_empty())
        .map(str::to_string)
}

/// The v2 descriptor's first location (`locations[0].location`).
fn public_asset_location_v2(a: &ureq::Agent, asset_id: u64) -> std::result::Result<String, AssetDownloadError> {
    let url = format!("{PUBLIC_ASSET_DELIVERY_URL}/{asset_id}");
    let mut r = a.get(&url).call().map_err(Error::from)?;
    if let Some(error) = AssetDownloadError::transient_response(asset_id, "public asset delivery", &r) {
        return Err(error);
    }
    let status = r.status().as_u16();
    let text = r.body_mut().read_to_string().map_err(Error::from)?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| {
        Error(format!(
            "asset {asset_id}: public asset delivery returned HTTP {status}"
        ))
    })?;
    let location = v
        .get("locations")
        .and_then(|l| l.get(0))
        .and_then(|l| l.get("location"))
        .and_then(|l| l.as_str());
    let Some(location) = location else {
        let why = v.pointer("/errors/0/message").and_then(|m| m.as_str());
        // v2 answers 200 with the refusal in the body: naming that status
        // only reads as a contradiction.
        let http = if status == 200 { String::new() } else { format!(" (HTTP {status})") };
        let error = Error(format!(
            "asset {asset_id}: public asset delivery: {}{http}",
            why.unwrap_or("no download location")
        ));
        return Err(match why {
            Some(_) => AssetDownloadError::Refused(error),
            None => AssetDownloadError::Other(error),
        });
    };
    Ok(location.to_string())
}

/// Serializes a batch request payload for `POST /v2/assets/batch`.
pub(crate) fn encode_batch_body(items: &[(u64, Option<u64>)]) -> String {
    let mut out = String::with_capacity(items.len() * 48 + 2);
    out.push('[');
    for (i, &(asset_id, version)) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        use std::fmt::Write;
        match version {
            Some(v) => {
                let _ = write!(out, r#"{{"requestId":"{i}","assetId":{asset_id},"version":{v}}}"#);
            }
            None => {
                let _ = write!(out, r#"{{"requestId":"{i}","assetId":{asset_id}}}"#);
            }
        }
    }
    out.push(']');
    out
}

/// Parses a `POST /v2/assets/batch` JSON array response back into per-item results
/// aligned with `items` (matched by `requestId`, falling back to positional order).
pub(crate) fn parse_batch_locations(
    items: &[(u64, Option<u64>)],
    status: u16,
    text: &str,
    label: &str,
) -> std::result::Result<Vec<std::result::Result<String, AssetDownloadError>>, AssetDownloadError> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|_| {
        Error(format!("{label} returned HTTP {status}"))
    })?;
    let Some(arr) = v.as_array() else {
        let why = v.pointer("/errors/0/message").and_then(|m| m.as_str());
        let http = if status == 200 { String::new() } else { format!(" (HTTP {status})") };
        let error = Error(format!(
            "{label}: {}{http}",
            why.unwrap_or("unexpected batch response")
        ));
        return Err(match why {
            Some(_) => AssetDownloadError::Refused(error),
            None => AssetDownloadError::Other(error),
        });
    };
    let mut results: Vec<Option<std::result::Result<String, AssetDownloadError>>> =
        (0..items.len()).map(|_| None).collect();
    for (pos, entry) in arr.iter().enumerate() {
        let idx = entry
            .get("requestId")
            .and_then(|r| r.as_str())
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&i| i < items.len())
            .unwrap_or(pos);
        if idx >= items.len() {
            continue;
        }
        let asset_id = items[idx].0;
        let res = if let Some(loc) = entry
            .pointer("/locations/0/location")
            .and_then(|l| l.as_str())
            .filter(|s| !s.is_empty())
        {
            Ok(loc.to_string())
        } else {
            let why = entry.pointer("/errors/0/message").and_then(|m| m.as_str());
            let http = if status == 200 { String::new() } else { format!(" (HTTP {status})") };
            let error = Error(format!(
                "asset {asset_id}: {label}: {}{http}",
                why.unwrap_or("no download location")
            ));
            Err(match why {
                Some(_) => AssetDownloadError::Refused(error),
                None => AssetDownloadError::Other(error),
            })
        };
        results[idx] = Some(res);
    }
    Ok(results
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            r.unwrap_or_else(|| {
                Err(AssetDownloadError::Other(Error(format!(
                    "asset {}: {label}: missing from batch response",
                    items[i].0
                ))))
            })
        })
        .collect())
}

/// Resolves a batch of public asset CDN locations in one POST.
pub fn public_asset_batch(
    items: &[(u64, Option<u64>)],
) -> std::result::Result<Vec<std::result::Result<String, AssetDownloadError>>, AssetDownloadError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let body = encode_batch_body(items);
    let mut r = agent()
        .post(PUBLIC_ASSET_BATCH_URL)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(body.as_bytes())
        .map_err(Error::from)?;
    if let Some(error) =
        AssetDownloadError::transient_response(items[0].0, "public asset batch", &r)
    {
        return Err(error);
    }
    let status = r.status().as_u16();
    let text = r.body_mut().read_to_string().map_err(Error::from)?;
    parse_batch_locations(items, status, &text, "public asset delivery")
}

/// Downloads an asset's bytes from a pre-resolved CDN location using the
/// shared anonymous connection pool.
pub fn public_download_location(
    asset_id: u64,
    location: &str,
) -> std::result::Result<Vec<u8>, AssetDownloadError> {
    download_location(&agent(), asset_id, location)
}

/// An asset's bytes from its CDN location; gzip bodies are inflated.
fn download_location(a: &ureq::Agent, asset_id: u64, location: &str) -> std::result::Result<Vec<u8>, AssetDownloadError> {
    let mut r = a.get(location)
        .header("Accept-Encoding", "gzip")
        .call()
        .map_err(Error::from)?;
    if let Some(error) = AssetDownloadError::transient_response(asset_id, "download", &r) {
        return Err(error);
    }
    if !r.status().is_success() {
        return Err(Error(format!(
            "asset {asset_id}: download returned HTTP {}",
            r.status().as_u16()
        )).into());
    }
    let mut bytes = Vec::new();
    r.body_mut()
        .with_config()
        .limit(256 << 20)
        .reader()
        .read_to_end(&mut bytes)
        .map_err(Error::from)?;
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_end(&mut out)
            .map_err(Error::from)?;
        bytes = out;
    }
    Ok(bytes)
}

#[cfg(test)]
mod asset_tests {
    use super::*;

    #[test]
    fn asset_delivery_refusals_are_the_json_error_message() {
        assert_eq!(
            refusal(r#"{"errors":[{"code":11,"message":"Authentication required to access Asset."}]}"#).as_deref(),
            Some("Authentication required to access Asset.")
        );
        assert_eq!(refusal(r#"{"errors":[{"code":0,"message":""}]}"#), None);
        assert_eq!(refusal("<html>"), None);
        assert_eq!(refusal(r#"{"locations":[]}"#), None);
    }

    #[test]
    fn asset_batch_encodes_and_parses_out_of_order_and_errors() {
        let items = [(10, None), (20, Some(3)), (30, None)];
        assert_eq!(
            encode_batch_body(&items),
            r#"[{"requestId":"0","assetId":10},{"requestId":"1","assetId":20,"version":3},{"requestId":"2","assetId":30}]"#
        );
        let body = r#"[
            {"requestId":"1","locations":[{"location":"https://cdn/20"}]},
            {"requestId":"2","errors":[{"code":11,"message":"Authentication required to access Asset."}]},
            {"requestId":"0","locations":[{"location":"https://cdn/10"}]}
        ]"#;
        let out = parse_batch_locations(&items, 200, body, "asset delivery").unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].as_deref().unwrap(), "https://cdn/10");
        assert_eq!(out[1].as_deref().unwrap(), "https://cdn/20");
        assert!(matches!(&out[2], Err(AssetDownloadError::Refused(e)) if e.0.contains("Authentication required")));
    }

    #[test]
    fn asset_delivery_classifies_transient_http_responses() {
        for status in [401, 404, 429, 502, 503] {
            let response = ureq::http::Response::builder()
                .status(status)
                .header("retry-after", "9")
                .body(ureq::Body::builder().data(Vec::new()))
                .unwrap();
            let error = AssetDownloadError::transient_response(42, "asset delivery", &response);
            if matches!(status, 429 | 502 | 503) {
                assert!(matches!(
                    error,
                    Some(AssetDownloadError::Transient {
                        status: code,
                        retry_after: Some(header),
                        ..
                    }) if code == status && header == "9"
                ));
            } else {
                assert!(error.is_none());
            }
        }
    }
}

/// The anonymous agent, one for the process: an agent is its connection
/// pool, and a fresh one per asset paid DNS, TCP and TLS twice per asset
/// (descriptor, then CDN) — most of an asset's time on a long-latency
/// mobile link. Clones share the pool.
pub fn agent() -> ureq::Agent {
    static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_resolve(Some(std::time::Duration::from_secs(15)))
            .timeout_connect(Some(std::time::Duration::from_secs(10)))
            .timeout_recv_response(Some(std::time::Duration::from_secs(60)))
            .timeout_per_read(Some(std::time::Duration::from_secs(60)))
            .max_idle_connections_per_host(32)
            .max_idle_connections(64)
            .user_agent(concat!("rustudio/", env!("CARGO_PKG_VERSION")))
            .build();
        crate::http::agent_with_config(config)
    });
    AGENT.clone()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionType {
    Saved,
    Published,
}

impl VersionType {
    pub fn as_str(self) -> &'static str {
        match self {
            VersionType::Saved => "Saved",
            VersionType::Published => "Published",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaceInfo {
    pub id: u64,
    pub name: String,
    pub is_root: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UniverseInfo {
    pub id: u64,
    pub name: String,
    pub root_place_id: Option<u64>,
    pub places: Vec<PlaceInfo>,
}

#[derive(Debug, Clone)]
pub struct PublishResult {
    pub version_number: u64,
    /// The authentication method used ("session").
    pub via: &'static str,
}

/// Why there is no session (always shown as "signed out").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignedOut {
    /// No cookie in the keyring or the import file (or the person signed out).
    NoCookie,
    /// Roblox didn't accept the cookie, or couldn't be asked.
    Rejected(String),
}

impl SignedOut {
    pub fn describe(&self) -> String {
        match self {
            SignedOut::NoCookie => format!(
                "signed out (no session: put the .ROBLOSECURITY value in {} with mode 600)",
                session::cookie_file().display()
            ),
            SignedOut::Rejected(why) => why.clone(),
        }
    }
}

/// The signed-in account: one session cookie, validated with Roblox.
pub struct Client {
    pub config: AccountConfig,
    pub session: Session,
    pub source: CookieSource,
}

impl Client {
    /// Opens the session: the cookie from the keyring (or the import file
    /// unless the person signed out), validated against
    /// users.roblox.com/v1/users/authenticated. The profile and the avatar
    /// description are cached for display, keyed to the cookie.
    pub fn open(config: AccountConfig) -> std::result::Result<Client, SignedOut> {
        let loaded = session::load_cookie(!config.signed_out)
            .map_err(|e| SignedOut::Rejected(format!("{} ({e})", session::SIGNED_OUT)))?;
        let Some((cookie, source)) = loaded else {
            return Err(SignedOut::NoCookie);
        };
        Self::open_with(config, cookie, source)
    }

    /// Validates a given cookie (tests use a made-up one).
    pub fn open_with(
        config: AccountConfig,
        cookie: Cookie,
        source: CookieSource,
    ) -> std::result::Result<Client, SignedOut> {
        let session = Session::validate(cookie).map_err(|e| SignedOut::Rejected(e.0))?;
        let cached_entry = ProfileCache::load(&session.cookie());
        let (avatar, avatar_fetched_at) = if let Some(av) = cached_entry.as_ref().and_then(|c| c.avatar.clone()) {
            let prev_ts = cached_entry.as_ref().and_then(|c| c.avatar_fetched_at);
            // Reuse the cached avatar immediately so startup sign-in doesn't
            // block on a second round-trip to avatar.roblox.com; refresh it
            // quietly in the background.
            let bg = session.downloader();
            std::thread::spawn(move || {
                if let Ok(fresh) = bg.avatar_json() {
                    let c = bg.cookie();
                    if ProfileCache::load(&c).is_some() {
                        let _ = ProfileCache {
                            key: c.cache_key(),
                            profile: bg.profile.clone(),
                            avatar: Some(fresh),
                            avatar_fetched_at: Some(session::unix_now_secs()),
                        }
                        .save();
                    }
                }
            });
            (Some(av), prev_ts)
        } else {
            let fetched = session.avatar_json().ok();
            let ts = fetched.as_ref().map(|_| session::unix_now_secs());
            (fetched, ts)
        };
        let _ = ProfileCache {
            key: session.cookie().cache_key(),
            profile: session.profile.clone(),
            avatar,
            avatar_fetched_at,
        }
        .save();
        Ok(Client {
            config,
            session,
            source,
        })
    }

    /// The display cache of the cookie the keyring holds now, if it is the
    /// cached one (shown while the session is being checked).
    pub fn cached_profile() -> Option<ProfileCache> {
        ProfileCache::load(&session::keyring_cookie()?)
    }

    pub fn who(&self) -> String {
        self.session.profile.display()
    }

    pub fn user_id(&self) -> u64 {
        self.session.profile.id
    }

    /// Disk cache TTL (seconds) for `avatar.roblox.com/v2/avatar/avatar`.
    pub const AVATAR_CACHE_TTL_SECS: u64 = 15;

    /// Always re-fetches `https://avatar.roblox.com/v2/avatar/avatar` and updates
    /// `session.json` with a fresh timestamp.
    pub fn fetch_avatar_json_fresh(&self) -> Result<serde_json::Value> {
        let c = self.session.cookie();
        let v = self.session.avatar_json()?;
        let _ = ProfileCache {
            key: c.cache_key(),
            profile: self.session.profile.clone(),
            avatar: Some(v.clone()),
            avatar_fetched_at: Some(session::unix_now_secs()),
        }
        .save();
        Ok(v)
    }

    /// The signed-in person's avatar description (`avatar.roblox.com/v2/avatar/avatar`),
    /// served from `session.json` while fresh (within `AVATAR_CACHE_TTL_SECS`)
    /// and re-fetched when stale, falling back to the cached copy on network error.
    pub fn avatar_json(&self) -> Result<serde_json::Value> {
        let c = self.session.cookie();
        let cached = ProfileCache::load(&c);
        if let Some(entry) = &cached {
            if entry.is_avatar_fresh(Self::AVATAR_CACHE_TTL_SECS) {
                if let Some(v) = &entry.avatar {
                    return Ok(v.clone());
                }
            }
        }
        match self.fetch_avatar_json_fresh() {
            Ok(v) => Ok(v),
            Err(err) => {
                if let Some(v) = cached.and_then(|e| e.avatar) {
                    Ok(v)
                } else {
                    Err(err)
                }
            }
        }
    }

    /// The experiences the account owns, plus bookmarked ones.
    pub fn list_universes(&self) -> Result<Vec<UniverseInfo>> {
        let mut ids: Vec<u64> = self
            .session
            .my_universe_ids()?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        for b in &self.config.bookmarks {
            if !ids.contains(&b.universe_id) {
                ids.push(b.universe_id);
            }
        }
        let mut out = Vec::new();
        for id in ids {
            out.push(self.universe(id)?);
        }
        Ok(out)
    }

    /// Name and places of one universe (develop endpoints, with the session).
    pub fn universe(&self, universe_id: u64) -> Result<UniverseInfo> {
        let mut info = UniverseInfo {
            id: universe_id,
            name: format!("Experience {universe_id}"),
            root_place_id: None,
            places: Vec::new(),
        };
        let (status, text) = self.session.get(&format!("{DEVELOP_URL}/{universe_id}"))?;
        if status == 200 {
            let v: serde_json::Value = serde_json::from_str(&text)?;
            if let Some(n) = v.get("name").and_then(|v| v.as_str()) {
                info.name = n.to_string();
            }
            info.root_place_id = v.get("rootPlaceId").and_then(|v| v.as_u64());
        }
        let mut cursor = String::new();
        loop {
            let mut url = format!("{DEVELOP_URL}/{universe_id}/places?limit=100&sortOrder=Asc");
            if !cursor.is_empty() {
                url.push_str(&format!("&cursor={cursor}"));
            }
            let (status, text) = self.session.get(&url)?;
            if status != 200 {
                break;
            }
            let v: serde_json::Value = serde_json::from_str(&text)?;
            for p in v
                .get("data")
                .and_then(|d| d.as_array())
                .into_iter()
                .flatten()
            {
                let Some(id) = p.get("id").and_then(|v| v.as_u64()) else {
                    continue;
                };
                info.places.push(PlaceInfo {
                    id,
                    name: p
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Place")
                        .to_string(),
                    is_root: Some(id) == info.root_place_id,
                });
            }
            match v.get("nextPageCursor").and_then(|c| c.as_str()) {
                Some(c) if !c.is_empty() => cursor = c.to_string(),
                _ => break,
            }
        }
        if info.places.is_empty() {
            if let Some(root) = info.root_place_id {
                info.places.push(PlaceInfo {
                    id: root,
                    name: info.name.clone(),
                    is_root: true,
                });
            }
        }
        for b in self
            .config
            .bookmarks
            .iter()
            .filter(|b| b.universe_id == universe_id)
        {
            if !info.places.iter().any(|p| p.id == b.place_id) {
                info.places.push(PlaceInfo {
                    id: b.place_id,
                    name: if b.name.is_empty() {
                        format!("Place {}", b.place_id)
                    } else {
                        b.name.clone()
                    },
                    is_root: Some(b.place_id) == info.root_place_id,
                });
            }
        }
        Ok(info)
    }

    /// The latest version of a place (`.rbxl` bytes) through asset delivery
    /// with the session.
    pub fn download_place(&self, place_id: u64) -> Result<Vec<u8>> {
        self.session.download_asset(place_id, None)
    }

    /// Any asset the account may read (meshes, images, clothing, accessory
    /// and dynamic-head models) through asset delivery with the session.
    pub fn download_asset(&self, asset_id: u64, version: Option<u64>) -> Result<Vec<u8>> {
        self.session.download_asset(asset_id, version)
    }

    /// Creates a personal or group experience and returns its universe
    /// ID and start place ID.
    /// A configuration error after creation includes both IDs.
    pub fn create_experience(&self, name: &str, description: &str, group: Option<u64>) -> Result<(u64, u64)> {
        crate::cloud::create_experience(
            &self.session,
            &crate::Endpoints::default(),
            name,
            description,
            group,
        )
    }

    /// Adds a place to an experience this account can edit and returns its ID.
    /// A configuration error after creation includes the new place ID.
    pub fn create_place(&self, universe: u64, name: &str) -> Result<u64> {
        crate::cloud::create_place(&self.session, &crate::Endpoints::default(), universe, name)
    }

    /// Renames an existing place this account can edit.
    pub fn rename_place(&self, place: u64, name: &str) -> Result<()> {
        crate::cloud::rename_place(&self.session, &crate::Endpoints::default(), place, name)
    }

    /// Saves or publishes a place through the signed-in session and returns
    /// the confirmed revision number. The place ID identifies the upload target.
    pub fn publish_place(
        &self,
        _universe_id: u64,
        place_id: u64,
        version_type: VersionType,
        rbxl: &[u8],
        is_xml: bool,
    ) -> Result<PublishResult> {
        let version_number = crate::cloud::upload_place(
            &self.session,
            &crate::Endpoints::default().apis,
            place_id,
            rbxl,
            is_xml,
            version_type,
        )?;
        Ok(PublishResult { version_number, via: "session" })
    }

    /// Keeps this session as a saved account (account switching).
    pub fn remember_account(&self) -> Result<()> {
        session::account_store(self.session.profile.id, &self.session.cookie())
    }

    /// Signs in with a pasted `.ROBLOSECURITY` value: validated first, then
    /// made the active session and saved for switching.
    pub fn sign_in_with(config: AccountConfig, raw: &str) -> std::result::Result<Client, SignedOut> {
        let cookie = Cookie::new(raw).ok_or(SignedOut::NoCookie)?;
        let mut c = Self::open_with(config, cookie, CookieSource::Keyring)?;
        session::mark_file_seen();
        c.source = session::keyring_store_with_source(&c.session.cookie())
            .map_err(|e| SignedOut::Rejected(format!("signed in, but {e}")))?;
        let _ = c.remember_account();
        Ok(c)
    }

    /// Switches to a saved account: its session becomes the active one and
    /// is checked with Roblox.
    pub fn switch_to(config: AccountConfig, user_id: u64) -> std::result::Result<Client, SignedOut> {
        let cookie = session::account_cookie(user_id).ok_or_else(|| {
            SignedOut::Rejected("that account's saved session is gone from the login keyring; sign in to it again".into())
        })?;
        let mut c = Self::open_with(config, cookie, CookieSource::Keyring)?;
        if c.session.profile.id != user_id {
            return Err(SignedOut::Rejected("the saved session belongs to another account".into()));
        }
        session::mark_file_seen();
        c.source = session::keyring_store_with_source(&c.session.cookie())
            .map_err(|e| SignedOut::Rejected(format!("signed in, but {e}")))?;
        Ok(c)
    }

    /// Removes a saved account (its keyring entry).
    pub fn forget_account(user_id: u64) {
        session::account_forget(user_id);
    }

    /// Signs out: the keyring copy and the display cache go, and the import
    /// file isn't read again until the person signs in.
    pub fn sign_out(mut config: AccountConfig) -> Result<()> {
        session::keyring_clear()?;
        ProfileCache::clear();
        config.signed_out = true;
        config.save()
    }
}

/// Avatar headshots (thumbnails `v1/users/avatar-headshot`, 150x150 PNG) for
/// the account list. Public: no cookie is sent.
pub fn headshots(user_ids: &[u64]) -> Result<Vec<(u64, Vec<u8>)>> {
    if user_ids.is_empty() {
        return Ok(Vec::new());
    }
    let agent = session::session_agent();
    let ids: Vec<String> = user_ids.iter().map(|i| i.to_string()).collect();
    let url = format!(
        "https://thumbnails.roblox.com/v1/users/avatar-headshot?userIds={}&size=150x150&format=Png&isCircular=false",
        ids.join(",")
    );
    let text = agent.get(&url).call()?.body_mut().read_to_string()?;
    let v: serde_json::Value = serde_json::from_str(&text)?;
    let mut out = Vec::new();
    for t in v.get("data").and_then(|d| d.as_array()).into_iter().flatten() {
        let (Some(id), Some(img)) = (
            t.get("targetId").and_then(|x| x.as_u64()),
            t.get("imageUrl").and_then(|x| x.as_str()),
        ) else {
            continue;
        };
        if let Ok(mut r) = agent.get(img).call() {
            if r.status().as_u16() == 200 {
                if let Ok(bytes) = r.body_mut().with_config().limit(4 << 20).read_to_vec() {
                    out.push((id, bytes));
                }
            }
        }
    }
    Ok(out)
}
