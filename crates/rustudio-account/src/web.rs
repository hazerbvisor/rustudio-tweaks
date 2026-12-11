//! Browser (`wasm32`) Roblox account & Cloud API backend.
//!
//! Talks to Roblox through the same-origin `/__rbx/<host>/<path>` relay in
//! `scripts/serve-web.mjs` (via `window.__rswRbxFetch`) so real `.ROBLOSECURITY`
//! cookies, Quick Sign-in, avatar headshots, experiences, groups, templates,
//! and place downloads work natively in the browser without CORS blocks.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::AccountConfig;
use crate::{Error, Result};

// ---------------------------------------------------------------------------
// Low-level async JS bridge (`window.__rswRbxFetch` & `window.__rswSleep`)
// ---------------------------------------------------------------------------

pub mod web_http {
    use super::{Error, Result};
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::JsValue;

    #[derive(Debug, Clone)]
    pub struct WebResp {
        pub status: u16,
        pub csrf: Option<String>,
        pub set_cookie: Option<String>,
        pub challenge: Option<String>,
        pub content_type: String,
        pub headers: std::collections::BTreeMap<String, String>,
        pub bytes: Vec<u8>,
    }

    impl WebResp {
        pub fn text(&self) -> String {
            String::from_utf8_lossy(&self.bytes).into_owned()
        }
        pub fn json(&self) -> Result<serde_json::Value> {
            Ok(serde_json::from_slice(&self.bytes)?)
        }
    }

    pub async fn sleep_ms(ms: u32) {
        let Some(win) = web_sys::window() else { return };
        let Ok(fn_val) = js_sys::Reflect::get(&win, &JsValue::from_str("__rswSleep")) else { return };
        let Ok(func) = fn_val.dyn_into::<js_sys::Function>() else { return };
        if let Ok(p) = func.call1(&JsValue::NULL, &JsValue::from(ms)) {
            if let Ok(promise) = p.dyn_into::<js_sys::Promise>() {
                let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
            }
        }
    }

    pub async fn rbx_fetch(
        method: &str,
        url: &str,
        cookie: Option<&str>,
        csrf: Option<&str>,
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<WebResp> {
        rbx_fetch_with_headers(method, url, cookie, csrf, content_type, body, &[]).await
    }

    pub async fn rbx_fetch_with_headers(
        method: &str,
        url: &str,
        cookie: Option<&str>,
        csrf: Option<&str>,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        extra_headers: &[(&str, &str)],
    ) -> Result<WebResp> {
        let win = web_sys::window().ok_or_else(|| Error("no browser window".into()))?;
        let fn_val = js_sys::Reflect::get(&win, &JsValue::from_str("__rswRbxFetch"))
            .map_err(|_| Error("__rswRbxFetch bridge missing".into()))?;
        let func = fn_val
            .dyn_into::<js_sys::Function>()
            .map_err(|_| Error("__rswRbxFetch is not a function".into()))?;

        let args = js_sys::Array::new();
        args.push(&JsValue::from_str(method));
        args.push(&JsValue::from_str(url));
        args.push(&cookie.map(JsValue::from_str).unwrap_or(JsValue::NULL));
        args.push(&csrf.map(JsValue::from_str).unwrap_or(JsValue::NULL));
        args.push(&content_type.map(JsValue::from_str).unwrap_or(JsValue::NULL));
        if let Some(b) = body {
            let arr = js_sys::Uint8Array::from(b);
            args.push(&arr.into());
        } else {
            args.push(&JsValue::NULL);
        }
        if extra_headers.is_empty() {
            args.push(&JsValue::NULL);
        } else {
            let hdrs = js_sys::Object::new();
            for (k, v) in extra_headers {
                let _ = js_sys::Reflect::set(&hdrs, &JsValue::from_str(k), &JsValue::from_str(v));
            }
            args.push(&hdrs.into());
        }

        let promise_val = func
            .apply(&JsValue::NULL, &args)
            .map_err(|e| Error(format!("fetch invoke failed: {e:?}")))?;
        let promise = promise_val
            .dyn_into::<js_sys::Promise>()
            .map_err(|_| Error("__rswRbxFetch did not return a Promise".into()))?;
        let obj = wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .map_err(|e| Error(format!("network error: {e:?}")))?;

        let get_str = |k: &str| -> String {
            js_sys::Reflect::get(&obj, &JsValue::from_str(k))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default()
        };
        let status = js_sys::Reflect::get(&obj, &JsValue::from_str("status"))
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u16;
        let csrf = Some(get_str("csrf")).filter(|s| !s.is_empty());
        let set_cookie = Some(get_str("setCookie")).filter(|s| !s.is_empty());
        let challenge = Some(get_str("challenge")).filter(|s| !s.is_empty());
        let content_type = get_str("contentType");
        let mut headers = std::collections::BTreeMap::new();
        if let Ok(hdrs_val) = js_sys::Reflect::get(&obj, &JsValue::from_str("headers")) {
            if hdrs_val.is_object() && !hdrs_val.is_null() {
                let obj_hdrs: js_sys::Object = hdrs_val.unchecked_into();
                let keys = js_sys::Object::keys(&obj_hdrs);
                for i in 0..keys.length() {
                    if let Some(k) = keys.get(i).as_string() {
                        if let Ok(v) = js_sys::Reflect::get(&obj_hdrs, &JsValue::from_str(&k)) {
                            if let Some(vs) = v.as_string() {
                                headers.insert(k.to_ascii_lowercase(), vs);
                            }
                        }
                    }
                }
            }
        }
        let bytes_val = js_sys::Reflect::get(&obj, &JsValue::from_str("bytes"))
            .map_err(|_| Error("missing response bytes".into()))?;
        let arr = js_sys::Uint8Array::new(&bytes_val);
        let mut bytes = vec![0u8; arr.length() as usize];
        arr.copy_to(&mut bytes);

        Ok(WebResp {
            status,
            csrf,
            set_cookie,
            challenge,
            content_type,
            headers,
            bytes,
        })
    }

    pub async fn asset_cache_get(key: &str) -> Option<Vec<u8>> {
        let win = web_sys::window()?;
        let fn_val = js_sys::Reflect::get(&win, &JsValue::from_str("__rswAssetCacheGet")).ok()?;
        let func = fn_val.dyn_into::<js_sys::Function>().ok()?;
        let p = func.call1(&JsValue::NULL, &JsValue::from_str(key)).ok()?;
        let promise = p.dyn_into::<js_sys::Promise>().ok()?;
        let val = wasm_bindgen_futures::JsFuture::from(promise).await.ok()?;
        if val.is_null() || val.is_undefined() {
            return None;
        }
        let arr = val.dyn_into::<js_sys::Uint8Array>().ok()?;
        if arr.length() == 0 {
            return None;
        }
        let mut out = vec![0u8; arr.length() as usize];
        arr.copy_to(&mut out);
        Some(out)
    }

    pub async fn asset_cache_put(key: &str, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let Some(win) = web_sys::window() else { return };
        let Ok(fn_val) = js_sys::Reflect::get(&win, &JsValue::from_str("__rswAssetCachePut")) else { return };
        let Ok(func) = fn_val.dyn_into::<js_sys::Function>() else { return };
        let arr = js_sys::Uint8Array::from(bytes);
        if let Ok(p) = func.call2(&JsValue::NULL, &JsValue::from_str(key), &arr.into()) {
            if let Ok(promise) = p.dyn_into::<js_sys::Promise>() {
                let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
            }
        }
    }

    /// Outcome of resolving a single asset via `POST /v2/assets/batch`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum BatchItemResult {
        /// Resolved signed CDN download URL.
        Location(String),
        /// Authoritative refusal for this asset (do not fall back to single-item v2/v1).
        /// `auth_required` is true only when Roblox indicates missing/expired auth
        /// (HTTP 401 or error code 11 / "Authentication required").
        Refused {
            status: u16,
            auth_required: bool,
            message: String,
        },
        /// Batch call itself failed (429 rate-limit, 5xx, network error, bad JSON).
        Unavailable {
            rate_limited: bool,
            status: u16,
        },
    }

    /// Typed web asset download error so callers know whether falling back
    /// from an authenticated session to anonymous public delivery makes sense.
    #[derive(Debug, Clone)]
    pub enum DownloadError {
        AuthRequired(String),
        Refused(String),
        RateLimited(String),
        Other(String),
    }

    impl DownloadError {
        pub fn is_auth_required(&self) -> bool {
            matches!(self, Self::AuthRequired(_))
        }
        pub fn into_error(self) -> Error {
            match self {
                Self::AuthRequired(m) | Self::Refused(m) | Self::RateLimited(m) | Self::Other(m) => {
                    Error(m)
                }
            }
        }
    }

    impl From<Error> for DownloadError {
        fn from(e: Error) -> Self {
            Self::Other(e.0)
        }
    }

    const ASSET_BATCH_URL: &str = "https://assetdelivery.roblox.com/v2/assets/batch";
    const ASSET_MAX_BATCH: usize = 100;
    const LOCATION_CACHE_TTL_MS: f64 = 5.0 * 60.0 * 1000.0;
    const REFUSAL_CACHE_TTL_MS: f64 = 10.0 * 60.0 * 1000.0;
    const CACHE_MAX_ENTRIES: usize = 4096;
    const DEFAULT_BATCH_COOLDOWN_MS: f64 = 60.0 * 1000.0;

    type AssetCacheKey = (u64, Option<u64>, u64, u64);

    fn cookie_fingerprint(cookie: Option<&str>) -> u64 {
        let Some(c) = cookie.filter(|s| !s.is_empty()) else {
            return 0;
        };
        let mut h: u64 = 0xcbf29ce484222325;
        for b in c.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        if h == 0 { 1 } else { h }
    }

    fn cache_key(asset_id: u64, version: Option<u64>, cookie: Option<&str>, place_id: u64) -> AssetCacheKey {
        let fp = cookie_fingerprint(cookie);
        let eff_place = if fp != 0 { place_id } else { 0 };
        (asset_id, version, fp, eff_place)
    }

    fn now_ms() -> f64 {
        js_sys::Date::now()
    }

    fn classify_delivery_entry(entry: &serde_json::Value, http_status: u16) -> BatchItemResult {
        if let Some(loc) = entry
            .pointer("/locations/0/location")
            .and_then(|l| l.as_str())
            .filter(|s| !s.is_empty())
        {
            return BatchItemResult::Location(loc.to_string());
        }
        if let Some(err) = entry.pointer("/errors/0") {
            let code = err.get("code").and_then(|c| c.as_u64()).unwrap_or(0);
            let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or("").trim();
            let msg_lc = msg.to_ascii_lowercase();
            if code == 429 || msg_lc.contains("too many requests") || msg_lc.contains("rate limit") {
                return BatchItemResult::Unavailable {
                    rate_limited: true,
                    status: 429,
                };
            }
            if matches!(code, 500 | 502 | 503 | 504) {
                return BatchItemResult::Unavailable {
                    rate_limited: false,
                    status: code as u16,
                };
            }
            if !msg.is_empty() || code != 0 {
                let auth_required =
                    code == 401 || code == 11 || msg_lc.contains("authentication required");
                let status = if (400..600).contains(&code) {
                    code as u16
                } else if http_status != 200 {
                    http_status
                } else if auth_required {
                    401
                } else {
                    403
                };
                let message = if msg.is_empty() {
                    format!("error {code}")
                } else {
                    msg.to_string()
                };
                return BatchItemResult::Refused {
                    status,
                    auth_required,
                    message,
                };
            }
        }
        BatchItemResult::Unavailable {
            rate_limited: http_status == 429,
            status: http_status,
        }
    }

    thread_local! {
        static LOCATION_CACHE: std::cell::RefCell<std::collections::HashMap<AssetCacheKey, (String, f64)>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
        static REFUSAL_CACHE: std::cell::RefCell<std::collections::HashMap<AssetCacheKey, (u16, String, f64)>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
        static BATCH_COOLDOWN_UNTIL: std::cell::RefCell<std::collections::HashMap<u64, f64>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }

    pub fn cached_asset_outcome(
        asset_id: u64,
        version: Option<u64>,
        cookie: Option<&str>,
        place_id: u64,
    ) -> Option<BatchItemResult> {
        let key = cache_key(asset_id, version, cookie, place_id);
        let now = now_ms();
        let loc = LOCATION_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            if let Some((url, exp)) = map.get(&key) {
                if *exp > now {
                    return Some(url.clone());
                }
                map.remove(&key);
            }
            None
        });
        if let Some(url) = loc {
            return Some(BatchItemResult::Location(url));
        }
        REFUSAL_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            if let Some((status, msg, exp)) = map.get(&key) {
                if *exp > now {
                    return Some(BatchItemResult::Refused {
                        status: *status,
                        auth_required: false,
                        message: msg.clone(),
                    });
                }
                map.remove(&key);
            }
            None
        })
    }

    fn store_location(key: AssetCacheKey, url: String) {
        let exp = now_ms() + LOCATION_CACHE_TTL_MS;
        LOCATION_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            if map.len() >= CACHE_MAX_ENTRIES {
                let now = now_ms();
                map.retain(|_, (_, e)| *e > now);
                if map.len() >= CACHE_MAX_ENTRIES {
                    map.clear();
                }
            }
            map.insert(key, (url, exp));
        });
    }

    fn store_refusal(key: AssetCacheKey, status: u16, message: String) {
        let exp = now_ms() + REFUSAL_CACHE_TTL_MS;
        REFUSAL_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            if map.len() >= CACHE_MAX_ENTRIES {
                let now = now_ms();
                map.retain(|_, (_, _, e)| *e > now);
                if map.len() >= CACHE_MAX_ENTRIES {
                    map.clear();
                }
            }
            map.insert(key, (status, message, exp));
        });
    }

    pub fn invalidate_asset_location(
        asset_id: u64,
        version: Option<u64>,
        cookie: Option<&str>,
        place_id: u64,
    ) {
        let key = cache_key(asset_id, version, cookie, place_id);
        LOCATION_CACHE.with(|c| {
            c.borrow_mut().remove(&key);
        });
    }

    fn is_batch_cooling_down(cookie_fp: u64) -> bool {
        let now = now_ms();
        BATCH_COOLDOWN_UNTIL.with(|c| {
            c.borrow()
                .get(&cookie_fp)
                .copied()
                .is_some_and(|until| until > now)
        })
    }

    fn note_batch_rate_limit(cookie_fp: u64, retry_after_header: Option<&str>) {
        let secs = retry_after_header
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| s.clamp(15.0, 120.0))
            .unwrap_or(DEFAULT_BATCH_COOLDOWN_MS / 1000.0);
        let until = now_ms() + secs * 1000.0;
        BATCH_COOLDOWN_UNTIL.with(|c| {
            c.borrow_mut().insert(cookie_fp, until);
        });
    }

    /// Resolves up to 100+ asset CDN locations in chunked `POST /v2/assets/batch`
    /// requests, reusing in-memory location and terminal-refusal caches and
    /// deduplicating repeated `(asset_id, version)` entries within the batch.
    pub async fn resolve_asset_locations_batch(
        items: &[(u64, Option<u64>)],
        cookie: Option<&str>,
        place_id: u64,
    ) -> Vec<BatchItemResult> {
        if items.is_empty() {
            return Vec::new();
        }
        let cookie_clean = cookie.filter(|s| !s.is_empty());
        let fp = cookie_fingerprint(cookie_clean);
        let eff_place = if fp != 0 { place_id } else { 0 };

        let mut results: Vec<Option<BatchItemResult>> = vec![None; items.len()];
        let mut unique_misses: Vec<(u64, Option<u64>)> = Vec::new();
        let mut miss_positions: std::collections::HashMap<(u64, Option<u64>), Vec<usize>> =
            std::collections::HashMap::new();

        for (idx, &(asset_id, version)) in items.iter().enumerate() {
            if let Some(hit) = cached_asset_outcome(asset_id, version, cookie_clean, eff_place) {
                results[idx] = Some(hit);
                continue;
            }
            let entry = miss_positions.entry((asset_id, version)).or_insert_with(|| {
                unique_misses.push((asset_id, version));
                Vec::new()
            });
            entry.push(idx);
        }

        if !unique_misses.is_empty() {
            let place_s = eff_place.to_string();
            let mut extra: Vec<(&str, &str)> = vec![("Accept", "application/json")];
            if eff_place != 0 {
                extra.push(("Roblox-Place-Id", place_s.as_str()));
            }

            let mut rate_limited_now = is_batch_cooling_down(fp);
            for chunk in unique_misses.chunks(ASSET_MAX_BATCH) {
                if rate_limited_now {
                    for key in chunk {
                        if let Some(positions) = miss_positions.get(key) {
                            for &pos in positions {
                                results[pos] = Some(BatchItemResult::Unavailable {
                                    rate_limited: true,
                                    status: 429,
                                });
                            }
                        }
                    }
                    continue;
                }

                let mut body = String::with_capacity(chunk.len() * 48 + 2);
                body.push('[');
                for (i, &(asset_id, version)) in chunk.iter().enumerate() {
                    if i > 0 {
                        body.push(',');
                    }
                    use std::fmt::Write as _;
                    match version {
                        Some(v) => {
                            let _ = write!(
                                body,
                                r#"{{"requestId":"{i}","assetId":{asset_id},"version":{v}}}"#
                            );
                        }
                        None => {
                            let _ = write!(
                                body,
                                r#"{{"requestId":"{i}","assetId":{asset_id}}}"#
                            );
                        }
                    }
                }
                body.push(']');

                let resp = if cookie_clean.is_some() {
                    post_csrf_with_headers(
                        ASSET_BATCH_URL,
                        "application/json",
                        body.as_bytes(),
                        cookie_clean,
                        &extra,
                    )
                    .await
                } else {
                    rbx_fetch_with_headers(
                        "POST",
                        ASSET_BATCH_URL,
                        None,
                        None,
                        Some("application/json"),
                        Some(body.as_bytes()),
                        &extra,
                    )
                    .await
                };

                let mut chunk_outcomes: Vec<BatchItemResult> = vec![
                    BatchItemResult::Unavailable {
                        rate_limited: false,
                        status: 0,
                    };
                    chunk.len()
                ];

                if let Ok(r) = resp {
                    if r.status == 429 {
                        note_batch_rate_limit(fp, r.headers.get("retry-after").map(String::as_str));
                        rate_limited_now = true;
                        for o in &mut chunk_outcomes {
                            *o = BatchItemResult::Unavailable {
                                rate_limited: true,
                                status: 429,
                            };
                        }
                    } else if r.status == 401 {
                        let msg = roblox_error(&r.text())
                            .unwrap_or_else(|| "Authentication required".to_string());
                        for o in &mut chunk_outcomes {
                            *o = BatchItemResult::Refused {
                                status: 401,
                                auth_required: true,
                                message: msg.clone(),
                            };
                        }
                    } else if (200..300).contains(&r.status) {
                        if let Ok(serde_json::Value::Array(arr)) = r.json() {
                            for (pos, entry) in arr.iter().enumerate() {
                                let idx = entry
                                    .get("requestId")
                                    .and_then(|v| v.as_str())
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .filter(|&i| i < chunk.len())
                                    .unwrap_or(pos);
                                if idx < chunk.len() {
                                    chunk_outcomes[idx] = classify_delivery_entry(entry, r.status);
                                }
                            }
                        } else {
                            for o in &mut chunk_outcomes {
                                *o = BatchItemResult::Unavailable {
                                    rate_limited: false,
                                    status: r.status,
                                };
                            }
                        }
                    } else {
                        for o in &mut chunk_outcomes {
                            *o = BatchItemResult::Unavailable {
                                rate_limited: false,
                                status: r.status,
                            };
                        }
                    }
                }

                for (&(asset_id, version), outcome) in chunk.iter().zip(chunk_outcomes.into_iter()) {
                    let ckey = (asset_id, version, fp, eff_place);
                    match &outcome {
                        BatchItemResult::Location(url) => store_location(ckey, url.clone()),
                        BatchItemResult::Refused {
                            status,
                            auth_required: false,
                            message,
                        } => store_refusal(ckey, *status, message.clone()),
                        _ => {}
                    }
                    if let Some(positions) = miss_positions.get(&(asset_id, version)) {
                        for &pos in positions {
                            results[pos] = Some(outcome.clone());
                        }
                    }
                }
            }
        }

        results
            .into_iter()
            .map(|r| {
                r.unwrap_or(BatchItemResult::Unavailable {
                    rate_limited: false,
                    status: 0,
                })
            })
            .collect()
    }

    /// Coalesces concurrent `assetdelivery` lookups into a single
    /// `POST https://assetdelivery.roblox.com/v2/assets/batch` (up to 100 items)
    /// so opening a place sends 1–2 Worker requests instead of 50–200+.
    pub async fn resolve_asset_location_batched(
        asset_id: u64,
        version: Option<u64>,
        cookie: Option<&str>,
        place_id: u64,
    ) -> BatchItemResult {
        use std::cell::RefCell;
        use std::collections::HashMap;
        use std::rc::Rc;

        let cookie_clean = cookie.filter(|s| !s.is_empty());
        let eff_place = if cookie_clean.is_some() { place_id } else { 0 };
        if let Some(hit) = cached_asset_outcome(asset_id, version, cookie_clean, eff_place) {
            return hit;
        }

        type Slot = Rc<RefCell<Option<BatchItemResult>>>;
        type BucketKey = (String, u64);
        struct Pending {
            asset_id: u64,
            version: Option<u64>,
            slot: Slot,
        }

        thread_local! {
            static QUEUES: RefCell<HashMap<BucketKey, Vec<Pending>>> = RefCell::new(HashMap::new());
            static SCHEDULED: RefCell<std::collections::HashSet<BucketKey>> =
                RefCell::new(std::collections::HashSet::new());
        }

        let bucket_key: BucketKey = (cookie_clean.unwrap_or("").to_string(), eff_place);
        let slot: Slot = Rc::new(RefCell::new(None));
        let is_leader = QUEUES.with(|q| {
            let mut map = q.borrow_mut();
            map.entry(bucket_key.clone()).or_default().push(Pending {
                asset_id,
                version,
                slot: slot.clone(),
            });
            SCHEDULED.with(|s| s.borrow_mut().insert(bucket_key.clone()))
        });

        if is_leader {
            // Brief coalescing window so concurrent callers from the same frame
            // land in a single batch POST; fire early once a full 100-item batch is ready.
            for _ in 0..4 {
                let len = QUEUES.with(|q| q.borrow().get(&bucket_key).map_or(0, Vec::len));
                if len >= ASSET_MAX_BATCH {
                    break;
                }
                sleep_ms(5).await;
            }
            loop {
                let batch: Vec<Pending> = QUEUES.with(|q| {
                    let mut map = q.borrow_mut();
                    let Some(list) = map.get_mut(&bucket_key) else {
                        return Vec::new();
                    };
                    if list.is_empty() {
                        map.remove(&bucket_key);
                        return Vec::new();
                    }
                    let take = list.len().min(ASSET_MAX_BATCH);
                    let drained: Vec<Pending> = list.drain(..take).collect();
                    if list.is_empty() {
                        map.remove(&bucket_key);
                    }
                    drained
                });
                if batch.is_empty() {
                    SCHEDULED.with(|s| {
                        s.borrow_mut().remove(&bucket_key);
                    });
                    break;
                }

                let keys: Vec<(u64, Option<u64>)> =
                    batch.iter().map(|p| (p.asset_id, p.version)).collect();
                let ck = (!bucket_key.0.is_empty()).then_some(bucket_key.0.as_str());
                let resolved = resolve_asset_locations_batch(&keys, ck, bucket_key.1).await;

                for (item, outcome) in batch.into_iter().zip(resolved.into_iter()) {
                    *item.slot.borrow_mut() = Some(outcome);
                }
            }
        } else {
            for _ in 0..2000 {
                if let Some(res) = slot.borrow_mut().take() {
                    return res;
                }
                sleep_ms(5).await;
            }
            return BatchItemResult::Unavailable {
                rate_limited: false,
                status: 0,
            };
        }

        let out = slot
            .borrow_mut()
            .take()
            .unwrap_or(BatchItemResult::Unavailable {
                rate_limited: false,
                status: 0,
            });
        out
    }

    /// Downloads asset bytes from a resolved CDN URL; if the signed URL expired
    /// (HTTP 403/410), invalidates the cached URL and retries once via single-item v2.
    pub async fn download_resolved_location(
        asset_id: u64,
        version: Option<u64>,
        location: &str,
        cookie: Option<&str>,
        place_id: u64,
    ) -> std::result::Result<Vec<u8>, DownloadError> {
        let br = rbx_fetch("GET", location, None, None, None, None)
            .await
            .map_err(DownloadError::from)?;
        if (200..300).contains(&br.status) && !br.bytes.is_empty() {
            return maybe_gunzip(br.bytes).map_err(DownloadError::from);
        }
        if br.status == 403 || br.status == 410 {
            invalidate_asset_location(asset_id, version, cookie, place_id);
            return download_single_v2_or_v1(asset_id, version, cookie, place_id).await;
        }
        if br.status == 429 {
            return Err(DownloadError::RateLimited(format!(
                "Asset {asset_id} CDN HTTP 429"
            )));
        }
        Err(DownloadError::Other(format!(
            "Asset {asset_id} CDN HTTP {}",
            br.status
        )))
    }

    /// Single-item `v2` fallback (with `v1` fallback ONLY when `v2` did not return
    /// an authoritative HTTP 401/403/404/429 or Roblox JSON refusal).
    pub async fn download_single_v2_or_v1(
        asset_id: u64,
        version: Option<u64>,
        cookie: Option<&str>,
        place_id: u64,
    ) -> std::result::Result<Vec<u8>, DownloadError> {
        let cookie_clean = cookie.filter(|s| !s.is_empty());
        let eff_place = if cookie_clean.is_some() { place_id } else { 0 };
        let ckey = cache_key(asset_id, version, cookie_clean, eff_place);

        if let Some(cached) = cached_asset_outcome(asset_id, version, cookie_clean, eff_place) {
            match cached {
                BatchItemResult::Location(loc) => {
                    let br = rbx_fetch("GET", &loc, None, None, None, None)
                        .await
                        .map_err(DownloadError::from)?;
                    if (200..300).contains(&br.status) && !br.bytes.is_empty() {
                        return maybe_gunzip(br.bytes).map_err(DownloadError::from);
                    }
                    invalidate_asset_location(asset_id, version, cookie_clean, eff_place);
                }
                BatchItemResult::Refused {
                    status,
                    auth_required,
                    message,
                } => {
                    let msg = format!("Asset {asset_id} HTTP {status}: {message}");
                    return Err(if auth_required {
                        DownloadError::AuthRequired(msg)
                    } else {
                        DownloadError::Refused(msg)
                    });
                }
                BatchItemResult::Unavailable { .. } => {}
            }
        }

        let place_s = eff_place.to_string();
        let extra: Vec<(&str, &str)> = if eff_place != 0 {
            vec![("Roblox-Place-Id", place_s.as_str())]
        } else {
            Vec::new()
        };

        let v2_url = match version {
            Some(v) => format!("https://assetdelivery.roblox.com/v2/assetId/{asset_id}/version/{v}"),
            None => format!("https://assetdelivery.roblox.com/v2/assetId/{asset_id}"),
        };
        if let Ok(r) =
            rbx_fetch_with_headers("GET", &v2_url, cookie_clean, None, None, None, &extra).await
        {
            if r.status == 429 {
                return Err(DownloadError::RateLimited(format!(
                    "Asset {asset_id} HTTP 429"
                )));
            }
            if r.status == 401 {
                let why = roblox_error(&r.text()).unwrap_or_else(|| "Unauthorized".into());
                return Err(DownloadError::AuthRequired(format!(
                    "Asset {asset_id} HTTP 401: {why}"
                )));
            }
            if r.status == 403 || r.status == 404 {
                let why = roblox_error(&r.text()).unwrap_or_else(|| format!("HTTP {}", r.status));
                store_refusal(ckey, r.status, why.clone());
                return Err(DownloadError::Refused(format!(
                    "Asset {asset_id} HTTP {}: {why}",
                    r.status
                )));
            }
            if let Ok(v) = r.json() {
                match classify_delivery_entry(&v, r.status) {
                    BatchItemResult::Location(loc) => {
                        store_location(ckey, loc.clone());
                        let br = rbx_fetch("GET", &loc, None, None, None, None)
                            .await
                            .map_err(DownloadError::from)?;
                        if (200..300).contains(&br.status) && !br.bytes.is_empty() {
                            return maybe_gunzip(br.bytes).map_err(DownloadError::from);
                        }
                        if br.status == 429 {
                            return Err(DownloadError::RateLimited(format!(
                                "Asset {asset_id} CDN HTTP 429"
                            )));
                        }
                        return Err(DownloadError::Other(format!(
                            "Asset {asset_id} CDN HTTP {}",
                            br.status
                        )));
                    }
                    BatchItemResult::Refused {
                        status,
                        auth_required,
                        message,
                    } => {
                        if !auth_required {
                            store_refusal(ckey, status, message.clone());
                        }
                        let msg = format!("Asset {asset_id} HTTP {status}: {message}");
                        return Err(if auth_required {
                            DownloadError::AuthRequired(msg)
                        } else {
                            DownloadError::Refused(msg)
                        });
                    }
                    BatchItemResult::Unavailable {
                        rate_limited: true,
                        ..
                    } => {
                        return Err(DownloadError::RateLimited(format!(
                            "Asset {asset_id} HTTP 429"
                        )));
                    }
                    BatchItemResult::Unavailable {
                        rate_limited: false,
                        ..
                    } => {}
                }
            }
        }

        // Last-resort v1 fallback (only reached if v2 had a 5xx/transport error or
        // an empty 200 payload with no Roblox refusal).
        let url = match version {
            Some(v) => format!("https://assetdelivery.roblox.com/v1/asset/?id={asset_id}&version={v}"),
            None => format!("https://assetdelivery.roblox.com/v1/asset/?id={asset_id}"),
        };
        let r = rbx_fetch_with_headers("GET", &url, cookie_clean, None, None, None, &extra)
            .await
            .map_err(DownloadError::from)?;
        if (200..300).contains(&r.status) {
            return maybe_gunzip(r.bytes).map_err(DownloadError::from);
        }
        if r.status == 429 {
            return Err(DownloadError::RateLimited(format!(
                "Asset {asset_id} HTTP 429"
            )));
        }
        if r.status == 401 {
            return Err(DownloadError::AuthRequired(format!(
                "Asset {asset_id} HTTP 401"
            )));
        }
        if r.status == 403 || r.status == 404 {
            store_refusal(ckey, r.status, format!("HTTP {}", r.status));
            return Err(DownloadError::Refused(format!(
                "Asset {asset_id} HTTP {}",
                r.status
            )));
        }
        Err(DownloadError::Other(format!(
            "Asset {asset_id} HTTP {}",
            r.status
        )))
    }

    /// Resolves via batched `POST /v2/assets/batch` first, stopping immediately on
    /// authoritative refusals (`401`/`403`/`404`) or `429` rate limits instead of
    /// cascading through single-item `v2` and `v1`.
    pub async fn download_asset_smart(
        asset_id: u64,
        version: Option<u64>,
        cookie: Option<&str>,
        place_id: u64,
    ) -> std::result::Result<Vec<u8>, DownloadError> {
        let cookie_clean = cookie.filter(|s| !s.is_empty());
        let eff_place = if cookie_clean.is_some() { place_id } else { 0 };
        match resolve_asset_location_batched(asset_id, version, cookie_clean, eff_place).await {
            BatchItemResult::Location(loc) => {
                download_resolved_location(asset_id, version, &loc, cookie_clean, eff_place).await
            }
            BatchItemResult::Refused {
                status,
                auth_required,
                message,
            } => {
                let msg = format!("Asset {asset_id} HTTP {status}: {message}");
                Err(if auth_required {
                    DownloadError::AuthRequired(msg)
                } else {
                    DownloadError::Refused(msg)
                })
            }
            BatchItemResult::Unavailable {
                rate_limited: true,
                ..
            } => Err(DownloadError::RateLimited(format!(
                "Asset {asset_id} HTTP 429 (batch rate-limited)"
            ))),
            BatchItemResult::Unavailable {
                rate_limited: false,
                ..
            } => download_single_v2_or_v1(asset_id, version, cookie_clean, eff_place).await,
        }
    }

    pub async fn send_csrf_with_headers(
        method: &str,
        url: &str,
        content_type: &str,
        body: &[u8],
        cookie: Option<&str>,
        extra_headers: &[(&str, &str)],
    ) -> Result<WebResp> {
        use std::cell::RefCell;
        thread_local! {
            static CACHED_CSRF: RefCell<Option<String>> = const { RefCell::new(None) };
        }
        let body_opt = (!body.is_empty()).then_some(body);
        let ct_opt = (!content_type.is_empty()).then_some(content_type);
        let cached = if cookie.is_some() {
            CACHED_CSRF.with(|c| c.borrow().clone())
        } else {
            None
        };
        let r = rbx_fetch_with_headers(
            method,
            url,
            cookie,
            cached.as_deref(),
            ct_opt,
            body_opt,
            extra_headers,
        )
        .await?;
        if let Some(tok) = r.csrf.as_deref() {
            CACHED_CSRF.with(|c| *c.borrow_mut() = Some(tok.to_string()));
        }
        if r.status == 403 {
            if let Some(tok) = r.csrf.as_deref() {
                let r2 = rbx_fetch_with_headers(
                    method,
                    url,
                    cookie,
                    Some(tok),
                    ct_opt,
                    body_opt,
                    extra_headers,
                )
                .await?;
                if let Some(next_tok) = r2.csrf.as_deref() {
                    CACHED_CSRF.with(|c| *c.borrow_mut() = Some(next_tok.to_string()));
                }
                return Ok(r2);
            }
        }
        Ok(r)
    }

    pub async fn post_csrf_with_headers(
        url: &str,
        content_type: &str,
        body: &[u8],
        cookie: Option<&str>,
        extra_headers: &[(&str, &str)],
    ) -> Result<WebResp> {
        send_csrf_with_headers("POST", url, content_type, body, cookie, extra_headers).await
    }

    pub async fn post_json_csrf(url: &str, body: &serde_json::Value, cookie: Option<&str>) -> Result<WebResp> {
        let payload = body.to_string();
        post_csrf_with_headers(url, "application/json", payload.as_bytes(), cookie, &[]).await
    }

    pub fn roblox_error(text: &str) -> Option<String> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        v.pointer("/errors/0/userFacingMessage")
            .and_then(|m| m.as_str())
            .filter(|m| !m.is_empty())
            .or_else(|| v.pointer("/errors/0/message").and_then(|m| m.as_str()).filter(|m| !m.is_empty()))
            .or_else(|| v.get("message").and_then(|m| m.as_str()).filter(|m| !m.is_empty()))
            .or_else(|| v.get("Message").and_then(|m| m.as_str()).filter(|m| !m.is_empty()))
            .map(str::to_owned)
    }

    pub fn maybe_gunzip(bytes: Vec<u8>) -> Result<Vec<u8>> {
        if bytes.starts_with(&[0x1f, 0x8b]) {
            use std::io::Read;
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&bytes[..]).read_to_end(&mut out)?;
            Ok(out)
        } else {
            Ok(bytes)
        }
    }

    pub fn multipart(
        request: &serde_json::Value,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> (String, Vec<u8>) {
        let mut boundary = "----rustudio-asset-upload-7c1f".to_owned();
        while bytes
            .windows(boundary.len())
            .any(|part| part == boundary.as_bytes())
        {
            boundary.push('x');
        }
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"request\"\r\nContent-Type: application/json\r\n\r\n{request}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"fileContent\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
    }

    pub fn is_transient_status(status: u16) -> bool {
        matches!(status, 429 | 500 | 502 | 503 | 504)
    }

    pub async fn wait_for_operation_async(
        initial: &str,
        operations_url: &str,
        cookie: &str,
        action: &str,
    ) -> Result<serde_json::Value> {
        let parse = |body: &str| -> Result<serde_json::Value> {
            serde_json::from_str::<serde_json::Value>(body)
                .map_err(|e| Error(format!("{action}: Invalid upload operation reply: {e}")))
        };
        let mut operation = parse(initial)?;
        let mut poll_url: Option<String> = None;
        let poll_delays_ms: &[u32] = &[100, 150, 200, 300, 500, 750];
        let mut elapsed_ms: u32 = 0;
        for attempt in 0..=80 {
            if let Some(failure) = operation.get("error").filter(|v| !v.is_null()) {
                return Err(Error(format!("{action}: Upload operation failed: {failure}")));
            }
            if operation.get("done").and_then(|v| v.as_bool()) == Some(true) {
                return Ok(operation);
            }
            if attempt == 80 || elapsed_ms >= 60_000 {
                break;
            }
            if poll_url.is_none() {
                let path = operation
                    .get("path")
                    .or_else(|| operation.get("operationId"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| Error(format!("{action}: Upload reply is missing its operation ID")))?;
                let absolute_prefix = format!("{operations_url}/");
                let id = path
                    .strip_prefix("operations/")
                    .or_else(|| path.strip_prefix("/assets/user-auth/v1/operations/"))
                    .or_else(|| path.strip_prefix(&absolute_prefix))
                    .unwrap_or(path);
                if id.is_empty()
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    return Err(Error(format!(
                        "{action}: Upload reply contains an invalid operation path"
                    )));
                }
                poll_url = Some(format!("{operations_url}/{id}"));
            }
            let delay = *poll_delays_ms.get(attempt).unwrap_or(&1000);
            sleep_ms(delay).await;
            elapsed_ms = elapsed_ms.saturating_add(delay);
            let url = poll_url.as_deref().unwrap();
            let mut resp_text = None;
            for retry in 0..=4u32 {
                match rbx_fetch("GET", url, Some(cookie), None, None, None).await {
                    Ok(r) if is_transient_status(r.status) && retry < 4 => {
                        sleep_ms(500 * (1u32 << retry)).await;
                    }
                    Ok(r) if (200..300).contains(&r.status) => {
                        resp_text = Some(r.text());
                        break;
                    }
                    Ok(r) => {
                        let text = r.text();
                        let detail = roblox_error(&text).unwrap_or(text);
                        return Err(Error(format!("{action}: HTTP {}: {}", r.status, detail.trim())));
                    }
                    Err(_) if retry < 4 => {
                        sleep_ms(500 * (1u32 << retry)).await;
                    }
                    Err(e) => return Err(Error(format!("{action}: {}", e.0))),
                }
            }
            let body = resp_text.ok_or_else(|| Error(format!("{action}: polling failed")))?;
            operation = parse(&body)?;
        }
        Err(Error(format!(
            "{action}: Upload operation did not finish within 60 seconds"
        )))
    }
}

// ---------------------------------------------------------------------------
// localStorage secret/cookie store
// ---------------------------------------------------------------------------

pub mod store {
    use super::Result;

    const PREFIX: &str = "rustudio_rbx_sec_";

    fn storage() -> Option<web_sys::Storage> {
        web_sys::window().and_then(|w| w.local_storage().ok().flatten())
    }

    pub fn load_str(key: &str) -> Option<String> {
        storage()?.get_item(&format!("{PREFIX}{key}")).ok().flatten().filter(|s| !s.is_empty())
    }

    pub fn save_str(key: &str, val: &str) {
        if let Some(s) = storage() {
            let _ = s.set_item(&format!("{PREFIX}{key}"), val);
        }
    }

    pub(crate) fn delete_str(key: &str) {
        if let Some(s) = storage() {
            let _ = s.remove_item(&format!("{PREFIX}{key}"));
        }
    }

    pub struct PublishKeyStore;

    impl PublishKeyStore {
        pub fn save(key: &str) -> Result<()> {
            save_str("open_cloud_key", key.trim());
            Ok(())
        }
        pub fn load() -> Result<Option<String>> {
            Ok(load_str("open_cloud_key"))
        }
        pub fn clear() -> Result<()> {
            delete_str("open_cloud_key");
            Ok(())
        }
        pub fn forget_oauth_tokens() {}
    }
}

// ---------------------------------------------------------------------------
// Session, Profile, CookieSource
// ---------------------------------------------------------------------------

pub mod session {
    use super::*;

    const ACTIVE_COOKIE_KEY: &str = "active_cookie";
    const PROFILE_CACHE_KEY: &str = "profile_cache";
    static PLACE_CONTEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    pub fn set_place_context(place_id: u64) {
        PLACE_CONTEXT.store(place_id, Ordering::Relaxed);
    }

    pub fn place_context() -> u64 {
        PLACE_CONTEXT.load(Ordering::Relaxed)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum CookieSource {
        Keyring,
        LocalFile,
        File { imported: bool },
    }

    pub fn clean_cookie(raw: &str) -> String {
        let s = raw.trim().trim_matches('"').trim_matches('\'').trim();
        let s = s.strip_prefix(".ROBLOSECURITY=").unwrap_or(s);
        let s = s.split(';').next().unwrap_or(s).trim();
        s.to_string()
    }

    pub fn cookie_file() -> PathBuf {
        PathBuf::from("browser storage")
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
    pub struct Profile {
        pub id: u64,
        pub name: String,
        #[serde(rename = "displayName")]
        pub display_name: String,
    }

    impl Profile {
        pub fn display(&self) -> String {
            if self.display_name.is_empty() || self.display_name == self.name {
                format!("@{}", self.name)
            } else {
                format!("{} (@{})", self.display_name, self.name)
            }
        }
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct ProfileCache {
        pub profile: Profile,
    }

    impl ProfileCache {
        pub fn cached_profile() -> Option<Profile> {
            let raw = store::load_str(PROFILE_CACHE_KEY)?;
            serde_json::from_str::<Profile>(&raw).ok()
        }
        pub fn save_profile(p: &Profile) {
            if let Ok(s) = serde_json::to_string(p) {
                store::save_str(PROFILE_CACHE_KEY, &s);
            }
        }
        pub fn clear() {
            store::delete_str(PROFILE_CACHE_KEY);
        }
    }

    #[derive(Clone)]
    pub struct Session {
        cookie: Arc<Mutex<String>>,
        pub profile: Profile,
    }

    impl Session {
        pub fn new(cookie: String, profile: Profile) -> Self {
            Self {
                cookie: Arc::new(Mutex::new(cookie)),
                profile,
            }
        }
        pub fn cookie_value(&self) -> String {
            self.cookie.lock().map(|g| g.clone()).unwrap_or_default()
        }
        pub fn user_id(&self) -> u64 {
            self.profile.id
        }
        pub fn downloader(&self) -> Self {
            self.clone()
        }
        pub async fn download_asset_async(&self, asset_id: u64, version: Option<u64>) -> Result<Vec<u8>> {
            let cookie = self.cookie_value();
            let place = place_context();
            web_http::download_asset_smart(asset_id, version, Some(&cookie), place)
                .await
                .map_err(web_http::DownloadError::into_error)
        }
        /// Downloads via the authenticated session, falling back to anonymous
        /// public delivery ONLY when `version` is `None` and Roblox returned
        /// `401` / authentication-required (never on `403`/`404`/`429`).
        pub async fn download_asset_or_public_async(
            &self,
            asset_id: u64,
            version: Option<u64>,
        ) -> Result<Vec<u8>> {
            let cookie = self.cookie_value();
            let place = place_context();
            match web_http::download_asset_smart(asset_id, version, Some(&cookie), place).await {
                Ok(b) => Ok(b),
                Err(e) if version.is_none() && e.is_auth_required() => {
                    web_http::download_asset_smart(asset_id, None, None, 0)
                        .await
                        .map_err(web_http::DownloadError::into_error)
                }
                Err(e) => Err(e.into_error()),
            }
        }
        pub async fn fetch_bytes_async(&self, url: &str, with_cookie: bool) -> Result<(u16, Vec<u8>)> {
            let cookie = if with_cookie { Some(self.cookie_value()) } else { None };
            let place = if with_cookie { place_context() } else { 0 };
            let place_s = place.to_string();
            let extra: Vec<(&str, &str)> = if place != 0 {
                vec![("Roblox-Place-Id", place_s.as_str())]
            } else {
                Vec::new()
            };
            let r = web_http::rbx_fetch_with_headers(
                "GET",
                url,
                cookie.as_deref(),
                None,
                None,
                None,
                &extra,
            )
            .await?;
            let bytes = web_http::maybe_gunzip(r.bytes)?;
            Ok((r.status, bytes))
        }
        pub async fn get_text_async(&self, url: &str) -> Result<(u16, String)> {
            let cookie = self.cookie_value();
            let r = web_http::rbx_fetch("GET", url, Some(&cookie), None, None, None).await?;
            Ok((r.status, r.text()))
        }
        pub async fn post_json_async(&self, url: &str, body: &serde_json::Value) -> Result<(u16, String)> {
            let cookie = self.cookie_value();
            let r = web_http::post_json_csrf(url, body, Some(&cookie)).await?;
            Ok((r.status, r.text()))
        }
        pub async fn post_csrf_async(
            &self,
            url: &str,
            content_type: &str,
            body: &[u8],
            extra_headers: &[(&str, &str)],
        ) -> Result<(u16, String)> {
            let cookie = self.cookie_value();
            let r = web_http::post_csrf_with_headers(url, content_type, body, Some(&cookie), extra_headers).await?;
            Ok((r.status, r.text()))
        }
        pub async fn send_csrf_async(
            &self,
            method: &str,
            url: &str,
            content_type: &str,
            body: &[u8],
        ) -> Result<(u16, String)> {
            let cookie = self.cookie_value();
            let r = web_http::send_csrf_with_headers(method, url, content_type, body, Some(&cookie), &[]).await?;
            Ok((r.status, r.text()))
        }
        pub async fn validate_async(cookie: String) -> Result<Self> {
            let r = web_http::rbx_fetch(
                "GET",
                "https://users.roblox.com/v1/users/authenticated",
                Some(&cookie),
                None,
                None,
                None,
            )
            .await?;
            if r.status != 200 {
                return Err(Error(format!("sign-in validation failed: HTTP {}", r.status)));
            }
            let profile: Profile = serde_json::from_slice(&r.bytes)?;
            Ok(Self::new(cookie, profile))
        }
    }

    pub fn load_active_cookie() -> Option<String> {
        store::load_str(ACTIVE_COOKIE_KEY)
    }
    pub fn save_active_cookie(c: &str) {
        store::save_str(ACTIVE_COOKIE_KEY, c);
    }
    pub fn clear_active_cookie() {
        store::delete_str(ACTIVE_COOKIE_KEY);
    }
    pub fn load_account_cookie(id: u64) -> Option<String> {
        store::load_str(&format!("u_{id}"))
    }
    pub fn save_account_cookie(id: u64, c: &str) {
        store::save_str(&format!("u_{id}"), c);
    }
    pub fn delete_account_cookie(id: u64) {
        store::delete_str(&format!("u_{id}"));
    }
}

// ---------------------------------------------------------------------------
// Quick Sign-in (cross-device login)
// ---------------------------------------------------------------------------

pub mod quick_login {
    use super::*;

    pub const CONFIRM_URL: &str = "https://www.roblox.com/crossdevicelogin/ConfirmCode";
    const CREATE: &str = "https://apis.roblox.com/auth-token-service/v1/login/create";
    const STATUS: &str = "https://apis.roblox.com/auth-token-service/v1/login/status";
    const LOGIN: &str = "https://auth.roblox.com/v2/login";

    pub struct QuickLogin {
        pub code: String,
        private_key: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum QuickStatus {
        Created,
        UserLinked(Option<String>),
        Validated,
        Cancelled,
        Expired,
    }

    impl QuickLogin {
        pub async fn start() -> Result<QuickLogin> {
            let r = web_http::post_json_csrf(CREATE, &serde_json::json!({}), None).await?;
            let text = r.text();
            if r.status != 200 {
                return Err(Error(format!(
                    "Roblox didn't give a sign-in code (HTTP {}{})",
                    r.status,
                    web_http::roblox_error(&text).map(|m| format!(": {m}")).unwrap_or_default()
                )));
            }
            let v: Value = serde_json::from_str(&text)?;
            let field = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_owned);
            match (field("code"), field("privateKey")) {
                (Some(code), Some(private_key)) => Ok(QuickLogin { code, private_key }),
                _ => Err(Error("Roblox's sign-in code reply had no code".into())),
            }
        }

        fn body(&self) -> Value {
            serde_json::json!({ "code": self.code, "privateKey": self.private_key })
        }

        pub async fn status(&self) -> Result<QuickStatus> {
            let r = web_http::post_json_csrf(STATUS, &self.body(), None).await?;
            if r.status == 400 || r.status == 404 {
                return Ok(QuickStatus::Expired);
            }
            if r.status != 200 {
                return Err(Error(format!("Roblox's sign-in check failed (HTTP {})", r.status)));
            }
            let v: Value = r.json()?;
            Ok(match v.get("status").and_then(|s| s.as_str()).unwrap_or("") {
                "UserLinked" => QuickStatus::UserLinked(
                    v.get("accountName")
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                ),
                "Validated" => QuickStatus::Validated,
                "Cancelled" => QuickStatus::Cancelled,
                "Created" => QuickStatus::Created,
                _ => QuickStatus::Expired,
            })
        }

        pub async fn finish(&self) -> Result<String> {
            let body = serde_json::json!({
                "ctype": "AuthToken",
                "cvalue": self.code,
                "password": self.private_key
            });
            let payload = body.to_string();
            let mut csrf: Option<String> = None;
            for _ in 0..2 {
                let r = web_http::rbx_fetch(
                    "POST",
                    LOGIN,
                    None,
                    csrf.as_deref(),
                    Some("application/json"),
                    Some(payload.as_bytes()),
                )
                .await?;
                if let Some(c) = r.set_cookie {
                    return Ok(c);
                }
                let challenged = r.challenge.is_some();
                if r.status == 403 && r.csrf.is_some() && r.csrf != csrf && !challenged {
                    csrf = r.csrf;
                    continue;
                }
                if challenged {
                    return Err(Error(
                        "Roblox wants an extra verification step for this sign-in; paste the cookie instead".into(),
                    ));
                }
                let text = r.text();
                return Err(Error(format!(
                    "Roblox didn't sign in (HTTP {}{})",
                    r.status,
                    web_http::roblox_error(&text).map(|m| format!(": {m}")).unwrap_or_default()
                )));
            }
            Err(Error("Roblox didn't return a session cookie".into()))
        }

        pub async fn wait(
            &self,
            stop: Arc<AtomicBool>,
            mut on_status: impl FnMut(QuickStatus),
        ) -> Result<Option<String>> {
            let mut last: Option<QuickStatus> = None;
            let mut retries = 0u32;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                let st = match self.status().await {
                    Ok(s) => {
                        retries = 0;
                        s
                    }
                    Err(e) => {
                        retries += 1;
                        if retries > 5 {
                            return Err(e);
                        }
                        web_http::sleep_ms(2000).await;
                        continue;
                    }
                };
                if last.as_ref() != Some(&st) {
                    on_status(st.clone());
                    last = Some(st.clone());
                }
                match st {
                    QuickStatus::Validated => return Ok(Some(self.finish().await?)),
                    QuickStatus::Cancelled | QuickStatus::Expired => return Ok(None),
                    QuickStatus::Created | QuickStatus::UserLinked(_) => {
                        for _ in 0..10 {
                            if stop.load(Ordering::Relaxed) {
                                return Ok(None);
                            }
                            web_http::sleep_ms(200).await;
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Authenticated API Client & Headshots
// ---------------------------------------------------------------------------

pub mod api {
    use super::session::{
        clean_cookie, clear_active_cookie, delete_account_cookie, load_account_cookie, load_active_cookie,
        save_account_cookie, save_active_cookie, CookieSource, Profile, ProfileCache, Session,
    };
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum VersionType {
        Saved,
        Published,
    }

    #[derive(Debug, Clone)]
    pub enum SignedOut {
        NoCookie,
        Rejected(String),
    }

    impl SignedOut {
        pub fn describe(&self) -> String {
            match self {
                SignedOut::NoCookie => "signed out".into(),
                SignedOut::Rejected(why) => why.clone(),
            }
        }
    }

    pub struct Client {
        pub config: AccountConfig,
        pub session: Session,
        pub source: CookieSource,
    }

    async fn fetch_authenticated_profile(cookie: &str) -> std::result::Result<Profile, SignedOut> {
        let r = web_http::rbx_fetch(
            "GET",
            "https://users.roblox.com/v1/users/authenticated",
            Some(cookie),
            None,
            None,
            None,
        )
        .await
        .map_err(|e| SignedOut::Rejected(format!("Could not reach Roblox: {e}")))?;

        if r.status == 401 || r.status == 403 {
            return Err(SignedOut::Rejected(
                "Roblox rejected the session cookie (expired or invalid).".into(),
            ));
        }
        if r.status != 200 {
            return Err(SignedOut::Rejected(format!("Roblox auth check failed (HTTP {})", r.status)));
        }
        serde_json::from_slice::<Profile>(&r.bytes)
            .map_err(|e| SignedOut::Rejected(format!("Invalid profile from Roblox: {e}")))
    }

    impl Client {
        pub fn profile(&self) -> &Profile {
            &self.session.profile
        }

        pub fn who(&self) -> String {
            self.session.profile.display()
        }

        pub fn user_id(&self) -> u64 {
            self.session.profile.id
        }

        pub async fn avatar_json_async(&self) -> Result<Value> {
            let (status, text) = self
                .session
                .get_text_async("https://avatar.roblox.com/v1/avatar")
                .await?;
            if status != 200 {
                return Err(Error(format!("avatar.roblox.com/v1/avatar HTTP {status}")));
            }
            Ok(serde_json::from_str(&text)?)
        }

        pub fn cached_profile() -> Option<ProfileCache> {
            ProfileCache::cached_profile().map(|profile| ProfileCache { profile })
        }

        pub fn remember_account(&self) -> Result<()> {
            save_account_cookie(self.session.profile.id, &self.session.cookie_value());
            Ok(())
        }

        pub async fn restore_async(mut cfg: AccountConfig) -> std::result::Result<Client, SignedOut> {
            if cfg.signed_out {
                return Err(SignedOut::NoCookie);
            }
            let Some(cookie) = load_active_cookie() else {
                return Err(SignedOut::NoCookie);
            };
            let profile = fetch_authenticated_profile(&cookie).await?;
            ProfileCache::save_profile(&profile);
            save_account_cookie(profile.id, &cookie);
            cfg.remember(&profile);
            let _ = cfg.save();
            Ok(Client {
                config: cfg,
                session: Session::new(cookie, profile),
                source: CookieSource::Keyring,
            })
        }

        pub async fn sign_in_with_async(mut cfg: AccountConfig, raw: &str) -> std::result::Result<Client, SignedOut> {
            let cookie = clean_cookie(raw);
            if cookie.is_empty() {
                return Err(SignedOut::Rejected("Empty cookie".into()));
            }
            let profile = fetch_authenticated_profile(&cookie).await?;
            save_active_cookie(&cookie);
            save_account_cookie(profile.id, &cookie);
            ProfileCache::save_profile(&profile);
            cfg.signed_out = false;
            cfg.remember(&profile);
            let _ = cfg.save();
            Ok(Client {
                config: cfg,
                session: Session::new(cookie, profile),
                source: CookieSource::Keyring,
            })
        }

        pub async fn switch_account_async(mut cfg: AccountConfig, id: u64) -> std::result::Result<Client, SignedOut> {
            let Some(cookie) = load_account_cookie(id) else {
                return Err(SignedOut::Rejected(
                    "Saved session for this account is missing; sign in again.".into(),
                ));
            };
            let profile = fetch_authenticated_profile(&cookie).await?;
            save_active_cookie(&cookie);
            ProfileCache::save_profile(&profile);
            cfg.signed_out = false;
            cfg.remember(&profile);
            let _ = cfg.save();
            Ok(Client {
                config: cfg,
                session: Session::new(cookie, profile),
                source: CookieSource::Keyring,
            })
        }

        pub fn forget_account(id: u64) {
            delete_account_cookie(id);
        }

        pub fn sign_out(mut cfg: AccountConfig) -> Result<()> {
            clear_active_cookie();
            ProfileCache::clear();
            cfg.signed_out = true;
            cfg.save()
        }

        pub async fn create_experience_async(
            &self,
            name: &str,
            description: &str,
            group: Option<u64>,
        ) -> Result<(u64, u64)> {
            let api = super::cloud::CloudApi::new(
                self.session.downloader(),
                super::cloud::Endpoints::default(),
                None,
            );
            api.create_experience_async(name, description, group).await
        }

        pub async fn create_place_async(&self, universe: u64, name: &str) -> Result<u64> {
            let api = super::cloud::CloudApi::new(
                self.session.downloader(),
                super::cloud::Endpoints::default(),
                None,
            );
            api.create_place_async(universe, name).await
        }

        pub async fn rename_place_async(&self, place: u64, name: &str) -> Result<()> {
            let api = super::cloud::CloudApi::new(
                self.session.downloader(),
                super::cloud::Endpoints::default(),
                None,
            );
            api.rename_place_async(place, name).await
        }
    }

    pub async fn headshots_async(ids: &[u64]) -> Result<Vec<(u64, Vec<u8>)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let joined = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let url = format!(
            "https://thumbnails.roblox.com/v1/users/avatar-headshot?userIds={joined}&size=150x150&format=Png&isCircular=false"
        );
        let r = web_http::rbx_fetch("GET", &url, None, None, None, None).await?;
        if r.status != 200 {
            return Ok(Vec::new());
        }
        let v: Value = r.json()?;
        let mut out = Vec::new();
        if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
            for item in arr {
                let Some(id) = item.get("targetId").and_then(|x| x.as_u64()) else { continue };
                let Some(img_url) = item.get("imageUrl").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if let Ok(ir) = web_http::rbx_fetch("GET", img_url, None, None, None, None).await {
                    if ir.status == 200 && !ir.bytes.is_empty() {
                        out.push((id, ir.bytes));
                    }
                }
            }
        }
        Ok(out)
    }

    pub async fn public_asset_async(asset_id: u64) -> Result<Vec<u8>> {
        web_http::download_asset_smart(asset_id, None, None, 0)
            .await
            .map_err(web_http::DownloadError::into_error)
    }
}

// ---------------------------------------------------------------------------
// Cloud API (Experiences, Groups, Icons, Place Download)
// ---------------------------------------------------------------------------

pub mod cloud {
    use super::session::Session;
    use super::*;

    #[derive(Debug, Clone)]
    pub struct Endpoints {
        pub apis: String,
        pub develop: String,
        pub games: String,
        pub groups: String,
        pub users: String,
        pub friends: String,
        pub thumbnails: String,
        pub assetdelivery: String,
        pub voice: String,
        pub publish: String,
        pub economy: String,
        pub badges: String,
    }

    impl Default for Endpoints {
        fn default() -> Self {
            Endpoints {
                apis: "https://apis.roblox.com".into(),
                develop: "https://develop.roblox.com".into(),
                games: "https://games.roblox.com".into(),
                groups: "https://groups.roblox.com".into(),
                users: "https://users.roblox.com".into(),
                friends: "https://friends.roblox.com".into(),
                thumbnails: "https://thumbnails.roblox.com".into(),
                assetdelivery: "https://assetdelivery.roblox.com".into(),
                voice: "https://voice.roblox.com".into(),
                publish: "https://publish.roblox.com".into(),
                economy: "https://economy.roblox.com".into(),
                badges: "https://badges.roblox.com".into(),
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ExperienceSource {
        Mine,
        Shared,
        Group(u64),
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
    pub enum CreatorKind {
        #[default]
        User,
        Group,
    }

    impl CreatorKind {
        pub fn parse(s: &str) -> CreatorKind {
            if s.eq_ignore_ascii_case("group") {
                CreatorKind::Group
            } else {
                CreatorKind::User
            }
        }
        pub fn as_str(self) -> &'static str {
            match self {
                CreatorKind::User => "User",
                CreatorKind::Group => "Group",
            }
        }
        pub fn enum_value(self) -> u32 {
            match self {
                CreatorKind::User => 0,
                CreatorKind::Group => 1,
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
    pub struct CloudOrigin {
        pub universe_id: u64,
        pub place_id: u64,
        pub version: u64,
        pub name: String,
        #[serde(default)]
        pub experience: String,
        #[serde(default)]
        pub root_place_id: u64,
        pub creator_id: u64,
        pub creator_type: CreatorKind,
        #[serde(default)]
        pub creator_name: String,
        #[serde(default)]
        pub team_create: Option<bool>,
        #[serde(default)]
        pub local_copy: bool,
    }

    impl CloudOrigin {
        pub fn creator_label(&self) -> String {
            match (self.creator_type, self.creator_name.is_empty()) {
                (CreatorKind::User, false) => format!("@{}", self.creator_name),
                (CreatorKind::Group, false) => format!("{} (group)", self.creator_name),
                (k, true) => format!("{} {}", k.as_str(), self.creator_id),
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Experience {
        pub id: u64,
        pub name: String,
        pub root_place_id: Option<u64>,
        pub creator_type: CreatorKind,
        pub creator_id: u64,
        pub creator_name: String,
        pub updated: String,
        pub team_create: Option<bool>,
    }

    impl Experience {
        fn from_json(v: &Value) -> Option<Experience> {
            let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            Some(Experience {
                id: v.get("id")?.as_u64()?,
                name: s("name"),
                root_place_id: v.get("rootPlaceId").and_then(|x| x.as_u64()),
                creator_type: CreatorKind::parse(&s("creatorType")),
                creator_id: v.get("creatorTargetId").and_then(|x| x.as_u64()).unwrap_or(0),
                creator_name: s("creatorName"),
                updated: s("updated"),
                team_create: v.get("isTeamCreateEnabled").and_then(|x| x.as_bool()),
            })
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct GroupInfo {
        pub id: u64,
        pub name: String,
        pub role: String,
        pub can_edit: Option<bool>,
    }

    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct TeamCreateStatus {
        pub enabled: Option<bool>,
        pub can_collaborate: Option<bool>,
        pub reason: Option<String>,
        pub can_manage: Option<bool>,
        pub can_cloud_edit: Option<bool>,
    }

    impl TeamCreateStatus {
        pub fn describe(&self) -> String {
            let tc = match self.enabled {
                Some(true) => "Team Create is on. Open the live session to save with your signed-in account.",
                Some(false) => "Team Create is off: saving to Roblox makes a new version of the place",
                None => "Team Create status unknown (Roblox only shows it to people who can edit this experience)",
            };
            if self.can_edit() == Some(false) {
                format!("{tc}. This account can't edit this experience, so Roblox will refuse a save")
            } else {
                tc.to_string()
            }
        }

        pub fn can_edit(&self) -> Option<bool> {
            match (self.can_manage, self.can_cloud_edit) {
                (Some(a), Some(b)) => Some(a || b),
                (Some(a), None) | (None, Some(a)) => Some(a),
                _ => None,
            }
        }
    }

    pub(crate) fn json(text: &str) -> Option<Value> {
        serde_json::from_str(text).ok()
    }

    pub(crate) fn error_message(text: &str) -> Option<String> {
        web_http::roblox_error(text)
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct PlaceRef {
        pub place_id: u64,
        pub universe_id: Option<u64>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RecentPlace {
        pub origin: CloudOrigin,
        /// Unix seconds.
        pub opened_at: u64,
    }

    #[derive(Debug, Clone, Default)]
    pub struct PlaceCache {
        pub root: PathBuf,
    }

    impl PlaceCache {
        pub fn dir(&self, _place_id: u64) -> PathBuf {
            PathBuf::new()
        }
        pub fn recent(&self) -> Vec<RecentPlace> {
            let Some(raw) = store::load_str("recent_cloud_places_v2") else {
                return Vec::new();
            };
            serde_json::from_str(&raw).unwrap_or_default()
        }
        pub fn remember_recent(&self, origin: CloudOrigin) {
            let mut list = self.recent();
            list.retain(|o| o.origin.place_id != origin.place_id);
            let now = (js_sys::Date::now() / 1000.0).max(0.0) as u64;
            list.insert(0, RecentPlace { origin, opened_at: now });
            list.truncate(24);
            if let Ok(s) = serde_json::to_string(&list) {
                store::save_str("recent_cloud_places_v2", &s);
            }
        }
        pub fn forget(&self, place_id: u64) -> Result<()> {
            let mut list = self.recent();
            list.retain(|o| o.origin.place_id != place_id);
            if let Ok(s) = serde_json::to_string(&list) {
                store::save_str("recent_cloud_places_v2", &s);
            }
            Ok(())
        }
    }

    /// Parses a bare place ID or Roblox place URL into `PlaceRef`.
    pub fn parse_place_ref(raw: &str) -> std::result::Result<PlaceRef, String> {
        let s = raw.trim().trim_matches(|c| c == '<' || c == '>' || c == '"');
        if s.is_empty() {
            return Err("Enter a Roblox place ID or URL.".into());
        }
        if let Ok(id) = s.parse::<u64>() {
            return if id > 0 {
                Ok(PlaceRef { place_id: id, universe_id: None })
            } else {
                Err("Place ID must be positive.".into())
            };
        }
        let no_scheme = s
            .strip_prefix("https://")
            .or_else(|| s.strip_prefix("http://"))
            .unwrap_or(s);
        let host = no_scheme.split('/').next().unwrap_or("");
        if !host.ends_with("roblox.com") {
            return Err("Not a Roblox URL or place ID.".into());
        }
        // Check ?placeId=...
        if let Some(q) = no_scheme.split('?').nth(1) {
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k.eq_ignore_ascii_case("placeid") {
                        if let Ok(id) = v.split('#').next().unwrap_or("").parse::<u64>() {
                            if id > 0 {
                                return Ok(PlaceRef { place_id: id, universe_id: None });
                            }
                        }
                    }
                }
            }
        }
        // Check /games/<id> or /places/<id>
        let path = no_scheme.split('?').next().unwrap_or("").split('#').next().unwrap_or("");
        let segs: Vec<&str> = path.split('/').collect();
        let mut universe_id = None;
        for w in segs.windows(2) {
            if w[0] == "experiences" {
                if let Ok(u) = w[1].parse::<u64>() {
                    if u > 0 {
                        universe_id = Some(u);
                    }
                }
            }
        }
        for w in segs.windows(2) {
            if matches!(w[0], "games" | "places") {
                if let Ok(id) = w[1].parse::<u64>() {
                    if id > 0 {
                        return Ok(PlaceRef { place_id: id, universe_id });
                    }
                }
            }
        }
        Err("Could not find a place ID in that URL.".into())
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct CloudPlace {
        pub id: u64,
        pub universe_id: u64,
        pub name: String,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum SaveOutcome {
        Saved { version: u64 },
        Conflict { opened: u64, server: u64 },
    }

    pub struct AssetUploadRequest<'a> {
        pub asset_type: &'a str,
        pub display_name: &'a str,
        pub description: &'a str,
        pub group_id: Option<u64>,
        pub asset_id: Option<u64>,
        pub expected_price: Option<u64>,
        pub filename: &'a str,
        pub mime: &'a str,
        pub bytes: &'a [u8],
        pub resolve_image_id: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UploadedAsset {
        pub asset_id: u64,
        pub revision_id: Option<u64>,
        pub image_asset_id: Option<u64>,
    }

    pub fn extract_decal_image_id(raw: &[u8], decal_id: u64) -> Option<u64> {
        let owned: Vec<u8>;
        let bytes: &[u8] = if raw.starts_with(&[0x1f, 0x8b]) {
            use std::io::Read;
            let mut dec = flate2::read::GzDecoder::new(raw);
            let mut out = Vec::new();
            if dec.read_to_end(&mut out).is_ok() {
                owned = out;
                &owned
            } else {
                raw
            }
        } else {
            raw
        };
        let text = String::from_utf8_lossy(bytes);
        for needle in [
            "roblox.com/asset/?id=",
            "roblox.com/asset?id=",
            "rbxassetid://",
        ] {
            let mut rest = text.as_ref();
            while let Some(pos) = rest.find(needle) {
                let after = &rest[pos + needle.len()..];
                let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(id) = digits.parse::<u64>() {
                    if id > 0 && id != decal_id {
                        return Some(id);
                    }
                }
                rest = after;
            }
        }
        None
    }

    pub struct CloudApi {
        pub session: Session,
        pub ep: Endpoints,
    }

    const BASEPLATE_TEMPLATE_ID: u64 = 95206881;
    const ASSETS_PATH: &str = "/assets/user-auth/v1/assets";
    const OPERATIONS_PATH: &str = "/assets/user-auth/v1/operations";
    /// Single-part multipart form limit accepted by Roblox's user-auth assets endpoint.
    const WEB_SINGLE_PART_LIMIT: usize = 50 * 1024 * 1024;

    impl CloudApi {
        pub fn new(session: Session, ep: Endpoints, _cache: Option<PlaceCache>) -> Self {
            Self { session, ep }
        }

        pub(crate) async fn get_json(&self, url: &str, what: &str) -> Result<Value> {
            let cookie = self.session.cookie_value();
            // Retry 429 (rate limited) and transient 502/503/504 gateway errors
            // after 1, 2, and 4 s (matching native `cloud.rs`).
            let mut wait_ms = 1000u32;
            let r = loop {
                let r = web_http::rbx_fetch("GET", url, Some(&cookie), None, None, None).await?;
                if !matches!(r.status, 429 | 502 | 503 | 504) || wait_ms > 4000 {
                    break r;
                }
                web_http::sleep_ms(wait_ms).await;
                wait_ms *= 2;
            };
            if r.status == 401 || r.status == 403 {
                return Err(Error(format!("{what}: unauthorized (HTTP {})", r.status)));
            }
            if r.status != 200 {
                let detail = web_http::roblox_error(&r.text());
                return Err(Error(match detail {
                    Some(why) if !why.is_empty() => format!("{what}: HTTP {} ({why})", r.status),
                    _ => format!("{what}: HTTP {}", r.status),
                }));
            }
            r.json()
        }

        async fn write_json_async(
            &self,
            method: &str,
            url: &str,
            action: &str,
            payload: Value,
        ) -> Result<String> {
            let body = payload.to_string();
            let (status, text) = self
                .session
                .send_csrf_async(method, url, "application/json", body.as_bytes())
                .await?;
            if (200..300).contains(&status) {
                return Ok(text);
            }
            let detail = web_http::roblox_error(&text).unwrap_or_else(|| text.trim().to_string());
            if detail.is_empty() {
                Err(Error(format!("{action} failed (HTTP {status})")))
            } else {
                Err(Error(format!("{action} failed (HTTP {status}): {detail}")))
            }
        }

        async fn develop_pages_async(&self, base_url: &str, what: &str) -> Result<Vec<Value>> {
            let mut out = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..20 {
                let sep = if base_url.contains('?') { '&' } else { '?' };
                let url = match &cursor {
                    Some(c) => format!("{base_url}{sep}limit=50&cursor={}", super::plugins::enc(c)),
                    None => format!("{base_url}{sep}limit=50"),
                };
                let v = self.get_json(&url, what).await?;
                if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                    out.extend(arr.iter().cloned());
                }
                cursor = v
                    .get("nextPageCursor")
                    .and_then(|c| c.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if cursor.is_none() {
                    break;
                }
            }
            Ok(out)
        }

        pub async fn my_experiences_async(&self) -> Result<Vec<Experience>> {
            let mut out = Vec::new();
            for page in 0..20 {
                let (rows, more) = self.experiences_page_async(ExperienceSource::Mine, page, 50).await?;
                out.extend(rows);
                if !more {
                    break;
                }
            }
            Ok(out)
        }

        pub async fn shared_experiences_async(&self) -> Result<Vec<Experience>> {
            let mut out = Vec::new();
            for page in 0..20 {
                let (rows, more) = self.experiences_page_async(ExperienceSource::Shared, page, 50).await?;
                out.extend(rows);
                if !more {
                    break;
                }
            }
            Ok(out)
        }

        pub async fn group_search_experiences_async(&self, group_id: u64) -> Result<Vec<Experience>> {
            let mut out = Vec::new();
            for page in 0..20 {
                let (rows, more) = self
                    .experiences_page_async(ExperienceSource::Group(group_id), page, 50)
                    .await?;
                out.extend(rows);
                if !more {
                    break;
                }
            }
            Ok(out)
        }

        pub async fn places_async(&self, universe_id: u64) -> Result<Vec<CloudPlace>> {
            let base = format!("{}/v1/universes/{universe_id}/places", self.ep.develop);
            let rows = self
                .develop_pages_async(&base, "develop.roblox.com/v1/universes/{id}/places")
                .await?;
            Ok(rows
                .iter()
                .filter_map(|p| {
                    Some(CloudPlace {
                        id: p.get("id")?.as_u64()?,
                        universe_id,
                        name: p
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("Place")
                            .to_string(),
                    })
                })
                .collect())
        }

        pub async fn universe_root_place_id_async(&self, universe_id: u64) -> Result<Option<u64>> {
            let u = self
                .get_json(
                    &format!("{}/v1/universes/{universe_id}", self.ep.develop),
                    "develop.roblox.com/v1/universes/{id}",
                )
                .await?;
            Ok(u.get("rootPlaceId").and_then(|v| v.as_u64()).filter(|&id| id > 0))
        }

        pub async fn create_experience_async(
            &self,
            name: &str,
            description: &str,
            group: Option<u64>,
        ) -> Result<(u64, u64)> {
            if name.trim().is_empty() {
                return Err(Error("Enter a name for the experience".into()));
            }
            let mut url = format!("{}/universes/v1/universes/create", self.ep.apis);
            if let Some(group) = group {
                url.push_str(&format!("?groupId={group}"));
            }
            let text = self
                .write_json_async(
                    "POST",
                    &url,
                    "Create experience",
                    serde_json::json!({ "templatePlaceId": BASEPLATE_TEMPLATE_ID }),
                )
                .await?;
            let reply: Value = serde_json::from_str(&text).unwrap_or_default();
            let universe = reply
                .get("universeId")
                .and_then(Value::as_u64)
                .filter(|&id| id != 0)
                .ok_or_else(|| Error("Create experience succeeded but Roblox did not return a valid universeId".into()))?;
            let place = reply
                .get("rootPlaceId")
                .and_then(Value::as_u64)
                .filter(|&id| id != 0)
                .ok_or_else(|| Error(format!("Create experience {universe} succeeded but Roblox did not return a valid rootPlaceId")))?;

            self.write_json_async(
                "PATCH",
                &format!("{}/v2/universes/{universe}/configuration", self.ep.develop),
                &format!("Experience {universe} (start place {place}) was created, but setting its name and description"),
                serde_json::json!({ "name": name, "description": description }),
            )
            .await?;
            Ok((universe, place))
        }

        pub async fn create_place_async(&self, universe: u64, name: &str) -> Result<u64> {
            let name = name.trim();
            if name.is_empty() {
                return Err(Error("Enter a name for the place".into()));
            }
            if universe == 0 {
                return Err(Error("Select an experience for the new place".into()));
            }
            let text = self
                .write_json_async(
                    "POST",
                    &format!("{}/universes/v1/user/universes/{universe}/places", self.ep.apis),
                    "Create place",
                    serde_json::json!({ "templatePlaceId": BASEPLATE_TEMPLATE_ID }),
                )
                .await?;
            let reply: Value = serde_json::from_str(&text).unwrap_or_default();
            let place = reply
                .get("placeId")
                .and_then(Value::as_u64)
                .filter(|&id| id != 0)
                .ok_or_else(|| Error("Create place succeeded but Roblox did not return a valid placeId".into()))?;

            self.write_json_async(
                "PATCH",
                &format!("{}/v2/places/{place}", self.ep.develop),
                &format!("Place {place} was created in experience {universe}, but setting its name"),
                serde_json::json!({ "name": name }),
            )
            .await?;
            Ok(place)
        }

        pub async fn rename_place_async(&self, place: u64, name: &str) -> Result<()> {
            let name = name.trim();
            if name.is_empty() {
                return Err(Error("Enter a name for the place".into()));
            }
            if place == 0 {
                return Err(Error("Invalid place ID".into()));
            }
            self.write_json_async(
                "PATCH",
                &format!("{}/v2/places/{place}", self.ep.develop),
                &format!("Rename place {place}"),
                serde_json::json!({ "name": name }),
            )
            .await?;
            Ok(())
        }

        pub async fn team_create_async(&self, universe_id: u64) -> TeamCreateStatus {
            let mut st = TeamCreateStatus::default();
            if let Ok(v) = self
                .get_json(
                    &format!("{}/v1/universes/multiget/teamcreate?ids={universe_id}", self.ep.develop),
                    "teamcreate",
                )
                .await
            {
                st.enabled = v
                    .get("data")
                    .and_then(|d| d.as_array())
                    .into_iter()
                    .flatten()
                    .find(|r| r.get("id").and_then(|i| i.as_u64()) == Some(universe_id))
                    .and_then(|r| r.get("isEnabled").and_then(|b| b.as_bool()));
            }
            if st.enabled.is_none() {
                let url = format!("{}/v1/universes/{universe_id}/teamcreate", self.ep.develop);
                if let Ok(settings) = self.get_json(&url, "teamcreate").await {
                    st.enabled = settings.get("isEnabled").and_then(|v| v.as_bool());
                }
            }
            let body = format!("{{\"universeId\":{universe_id}}}");
            if let Ok((200, text)) = self
                .session
                .post_csrf_async(
                    &format!("{}/team-create-service/v1/GetCanCollaborate", self.ep.apis),
                    "application/json",
                    body.as_bytes(),
                    &[],
                )
                .await
            {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    st.can_collaborate = v.get("CanCollaborate").and_then(|b| b.as_bool());
                    st.reason = v
                        .get("Error")
                        .and_then(|e| e.as_str())
                        .filter(|e| !e.is_empty() && *e != "None")
                        .map(str::to_string);
                }
            }
            if let Ok(v) = self
                .get_json(
                    &format!("{}/v1/universes/{universe_id}/permissions", self.ep.develop),
                    "permissions",
                )
                .await
            {
                st.can_manage = v.get("canManage").and_then(|b| b.as_bool());
                st.can_cloud_edit = v.get("canCloudEdit").and_then(|b| b.as_bool());
            }
            st
        }

        pub async fn resolve_async(&self, place_id: u64) -> Result<CloudOrigin> {
            let mut origin = self.resolve_place_origin_async(place_id, 0).await?;
            if let Ok(v) = self
                .get_json(
                    &format!("{}/v1/games/multiget-place-details?placeIds={place_id}", self.ep.games),
                    "place details",
                )
                .await
            {
                if let Some(n) = v.pointer("/0/name").and_then(|n| n.as_str()).filter(|s| !s.is_empty()) {
                    origin.name = n.to_string();
                }
            }
            Ok(origin)
        }

        pub async fn latest_version_async(&self, place_id: u64) -> Result<u64> {
            let cookie = self.session.cookie_value();
            let url = format!("{}/v2/assetId/{place_id}", self.ep.assetdelivery);
            let r = web_http::rbx_fetch("GET", &url, Some(&cookie), None, None, None).await?;
            let header_ver = r
                .headers
                .get("roblox-assetversionnumber")
                .and_then(|h| h.trim().parse::<u64>().ok());
            let v: Value = r.json().map_err(|_| {
                Error(format!("place {place_id}: asset delivery answered HTTP {}", r.status))
            })?;
            if v.pointer("/locations/0/location").and_then(|l| l.as_str()).is_none() {
                let why = v
                    .pointer("/errors/0/message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("no download location");
                return Err(Error(format!(
                    "Roblox won't give this account place {place_id} ({why})"
                )));
            }
            Ok(header_ver
                .or_else(|| v.get("assetVersionNumber").and_then(|x| x.as_u64()))
                .unwrap_or(0))
        }

        pub async fn save_place_async(
            &self,
            origin: &CloudOrigin,
            bytes: &[u8],
            is_xml: bool,
            vt: super::api::VersionType,
            overwrite: bool,
        ) -> Result<SaveOutcome> {
            let server = self.latest_version_async(origin.place_id).await?;
            if !overwrite && server != 0 && origin.version != 0 && server != origin.version {
                return Ok(SaveOutcome::Conflict {
                    opened: origin.version,
                    server,
                });
            }
            let version = self
                .upload_place_async(origin.universe_id, origin.place_id, bytes, is_xml, vt)
                .await?;
            Ok(SaveOutcome::Saved { version })
        }

        pub async fn upload_place_async(
            &self,
            _universe_id: u64,
            place_id: u64,
            bytes: &[u8],
            is_xml: bool,
            vt: super::api::VersionType,
        ) -> Result<u64> {
            let published = vt == super::api::VersionType::Published;
            let request = serde_json::json!({
                "assetType": "Place",
                "assetId": place_id,
                "published": published,
                "creationContext": {},
            });
            let (filename, mime) = if is_xml {
                ("place.rbxlx", "application/xml")
            } else {
                ("place.rbxl", "application/octet-stream")
            };
            if bytes.len() > WEB_SINGLE_PART_LIMIT {
                return Err(Error(format!(
                    "Place Publishing: the place is {:.1} MB; browser publishing currently supports places up to 50 MB (use desktop Rustudio for larger places)",
                    bytes.len() as f64 / 1_048_576.0
                )));
            }
            let url = format!("{}{ASSETS_PATH}/{place_id}", self.ep.apis);
            let (content_type, body) = web_http::multipart(&request, filename, mime, bytes);
            let (status, text) = self
                .session
                .send_csrf_async("PATCH", &url, &content_type, &body)
                .await?;
            if !(200..300).contains(&status) {
                let detail = web_http::roblox_error(&text).unwrap_or(text);
                return Err(Error(format!(
                    "Place Publishing: HTTP {status}: {}",
                    detail.trim()
                )));
            }
            let cookie = self.session.cookie_value();
            let op = web_http::wait_for_operation_async(
                &text,
                &format!("{}{OPERATIONS_PATH}", self.ep.apis),
                &cookie,
                "Place Publishing",
            )
            .await?;
            let version = op
                .pointer("/response/revisionId")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                .filter(|&v| v > 0)
                .ok_or_else(|| {
                    Error("Place Publishing: completed operation has no valid revisionId".into())
                })?;
            Ok(version)
        }

        pub fn universe_avatar_type_str(avatar_type: u32) -> Option<&'static str> {
            match avatar_type {
                0 => Some("MorphToR6"),
                1 => Some("MorphToR15"),
                2 => Some("PlayerChoice"),
                _ => None,
            }
        }

        pub async fn set_universe_avatar_type_async(
            &self,
            universe_id: u64,
            avatar_type: u32,
        ) -> Result<()> {
            if universe_id == 0 {
                return Err(Error("Universe ID must be positive".into()));
            }
            let target_str = Self::universe_avatar_type_str(avatar_type)
                .ok_or_else(|| Error(format!("Unsupported avatar type: {avatar_type}")))?;
            let target_enum = avatar_type.to_string();

            let get_url = format!("{}/v1/universes/{universe_id}/configuration", self.ep.develop);
            let current = self
                .get_json(&get_url, "develop.roblox.com/v1/universes/{id}/configuration")
                .await
                .ok();

            let mut payload = serde_json::Map::new();
            payload.insert("universeAvatarType".into(), Value::String(target_str.into()));

            let mut engine_matches = true;
            if let Some(raw) = current
                .as_ref()
                .and_then(|v| v.get("engineAvatarSettings"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(raw) {
                    let mut touched = false;
                    for key in ["AvatarBodyRules_AvatarType", "AvatarRules_AvatarType"] {
                        if let Some(existing) = map.get_mut(key) {
                            if existing.as_str() != Some(target_enum.as_str()) {
                                *existing = Value::String(target_enum.clone());
                                engine_matches = false;
                            }
                            touched = true;
                        }
                    }
                    if !touched {
                        map.insert(
                            "AvatarBodyRules_AvatarType".into(),
                            Value::String(target_enum.clone()),
                        );
                        engine_matches = false;
                    }
                    if let Ok(encoded) = serde_json::to_string(&Value::Object(map)) {
                        payload.insert("engineAvatarSettings".into(), Value::String(encoded));
                    }
                }
            }

            let current_matches = current
                .as_ref()
                .and_then(|v| v.get("universeAvatarType"))
                .and_then(Value::as_str)
                == Some(target_str);
            if current_matches && engine_matches {
                return Ok(());
            }

            self.write_json_async(
                "PATCH",
                &format!("{}/v2/universes/{universe_id}/configuration", self.ep.develop),
                &format!("Update experience {universe_id} avatar type"),
                Value::Object(payload),
            )
            .await?;
            Ok(())
        }

        pub async fn upload_asset_ex_async(
            &self,
            req: &AssetUploadRequest<'_>,
        ) -> Result<UploadedAsset> {
            if req.bytes.is_empty() {
                return Err(Error("Asset upload: file is empty".into()));
            }
            if req.bytes.len() > WEB_SINGLE_PART_LIMIT {
                return Err(Error(format!(
                    "Asset upload: the file is {:.1} MB; browser uploads currently support files up to 50 MB",
                    req.bytes.len() as f64 / 1_048_576.0
                )));
            }
            let mut creation_context = serde_json::Map::new();
            let (method, url, request) = if let Some(target_id) = req.asset_id {
                if let Some(price) = req.expected_price {
                    creation_context.insert("expectedPrice".into(), serde_json::json!(price));
                }
                let mut obj = serde_json::Map::new();
                obj.insert("assetType".into(), serde_json::json!(req.asset_type));
                obj.insert("assetId".into(), serde_json::json!(target_id));
                if !req.display_name.is_empty() {
                    obj.insert("displayName".into(), serde_json::json!(req.display_name));
                }
                if !req.description.is_empty() {
                    obj.insert("description".into(), serde_json::json!(req.description));
                }
                obj.insert("creationContext".into(), Value::Object(creation_context));
                (
                    "PATCH",
                    format!("{}{ASSETS_PATH}/{target_id}", self.ep.apis),
                    Value::Object(obj),
                )
            } else {
                let creator = match req.group_id {
                    Some(gid) => serde_json::json!({ "groupId": gid.to_string() }),
                    None => serde_json::json!({ "userId": self.session.profile.id.to_string() }),
                };
                creation_context.insert("creator".into(), creator);
                if let Some(price) = req.expected_price {
                    creation_context.insert("expectedPrice".into(), serde_json::json!(price));
                }
                (
                    "POST",
                    format!("{}{ASSETS_PATH}", self.ep.apis),
                    serde_json::json!({
                        "assetType": req.asset_type,
                        "displayName": req.display_name,
                        "description": req.description,
                        "creationContext": Value::Object(creation_context),
                    }),
                )
            };

            let (content_type, body) =
                web_http::multipart(&request, req.filename, req.mime, req.bytes);
            let mut initial = None;
            for attempt in 0..=4u32 {
                let (status, text) = self
                    .session
                    .send_csrf_async(method, &url, &content_type, &body)
                    .await?;
                if web_http::is_transient_status(status) && attempt < 4 {
                    web_http::sleep_ms(500 * (1u32 << attempt)).await;
                    continue;
                }
                if !(200..300).contains(&status) {
                    let detail = web_http::roblox_error(&text).unwrap_or(text);
                    return Err(Error(format!(
                        "Asset upload: HTTP {status}: {}",
                        detail.trim()
                    )));
                }
                initial = Some(text);
                break;
            }
            let initial = initial.ok_or_else(|| Error("Asset upload failed".into()))?;
            let cookie = self.session.cookie_value();
            let op = web_http::wait_for_operation_async(
                &initial,
                &format!("{}{OPERATIONS_PATH}", self.ep.apis),
                &cookie,
                "Asset upload",
            )
            .await?;
            let parse_u64 = |ptr: &str| {
                op.pointer(ptr)
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                    .filter(|&v| v > 0)
            };
            let asset_id = parse_u64("/response/assetId")
                .or_else(|| parse_u64("/response/id"))
                .or(req.asset_id)
                .ok_or_else(|| {
                    Error("Asset upload: completed operation has no valid assetId".into())
                })?;
            let revision_id = parse_u64("/response/revisionId");
            let image_asset_id = if req.resolve_image_id && req.asset_type == "Decal" {
                self.resolve_decal_image_id_async(asset_id).await
            } else {
                None
            };
            Ok(UploadedAsset {
                asset_id,
                revision_id,
                image_asset_id,
            })
        }

        pub async fn resolve_decal_image_id_async(&self, decal_id: u64) -> Option<u64> {
            let delays = [150u32, 300];
            for attempt in 0..=delays.len() {
                if let Ok(bytes) = self.session.download_asset_async(decal_id, None).await {
                    if let Some(img_id) = extract_decal_image_id(&bytes, decal_id) {
                        return Some(img_id);
                    }
                }
                if let Some(&ms) = delays.get(attempt) {
                    web_http::sleep_ms(ms).await;
                }
            }
            None
        }

        pub async fn grant_universe_asset_permissions_async(
            &self,
            universe_id: u64,
            asset_ids: &[u64],
        ) -> Result<()> {
            if universe_id == 0 {
                return Ok(());
            }
            let mut unique = Vec::new();
            for &id in asset_ids {
                if id != 0 && !unique.contains(&id) {
                    unique.push(id);
                }
            }
            if unique.is_empty() {
                return Ok(());
            }
            let subject_id = universe_id.to_string();
            let batch_url = format!("{}/asset-permissions-api/v1/assets/permissions", self.ep.apis);
            let mut first_err: Option<Error> = None;
            for chunk in unique.chunks(50) {
                let requests: Vec<Value> = chunk
                    .iter()
                    .map(|&id| serde_json::json!({ "assetId": id }))
                    .collect();
                let payload = serde_json::json!({
                    "subjectType": "Universe",
                    "subjectId": subject_id,
                    "action": "Use",
                    "requests": requests,
                });
                let (status, text) = self
                    .session
                    .send_csrf_async(
                        "PATCH",
                        &batch_url,
                        "application/json",
                        payload.to_string().as_bytes(),
                    )
                    .await?;
                if (200..300).contains(&status) {
                    continue;
                }
                if matches!(status, 400 | 404 | 405) {
                    for &id in chunk {
                        let per_url = format!(
                            "{}/asset-permissions-api/v1/assets/{id}/permissions",
                            self.ep.apis
                        );
                        let per_payload = serde_json::json!({
                            "requests": [{
                                "subjectType": "Universe",
                                "subjectId": subject_id,
                                "action": "Use",
                            }]
                        });
                        match self
                            .session
                            .send_csrf_async(
                                "PATCH",
                                &per_url,
                                "application/json",
                                per_payload.to_string().as_bytes(),
                            )
                            .await
                        {
                            Ok((s, _)) if (200..300).contains(&s) => {}
                            Ok((s, body)) => {
                                if first_err.is_none() {
                                    let why = web_http::roblox_error(&body)
                                        .map(|m| format!(": {m}"))
                                        .unwrap_or_default();
                                    first_err = Some(Error(format!(
                                        "Grant asset {id} permission returned HTTP {s}{why}"
                                    )));
                                }
                            }
                            Err(e) => {
                                if first_err.is_none() {
                                    first_err = Some(e);
                                }
                            }
                        }
                    }
                } else if first_err.is_none() {
                    let why = web_http::roblox_error(&text)
                        .map(|m| format!(": {m}"))
                        .unwrap_or_default();
                    first_err = Some(Error(format!(
                        "Grant asset permissions returned HTTP {status}{why}"
                    )));
                }
            }
            match first_err {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }

        pub async fn asset_thumbnails_async(ids: &[u64]) -> Result<Vec<(u64, Vec<u8>)>> {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let joined = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
            let url = format!(
                "https://thumbnails.roblox.com/v1/assets?assetIds={joined}&size=150x150&format=Png&isCircular=false"
            );
            let r = web_http::rbx_fetch("GET", &url, None, None, None, None).await?;
            if r.status != 200 {
                return Ok(Vec::new());
            }
            let v: Value = r.json()?;
            let mut out = Vec::new();
            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                for item in arr {
                    let Some(id) = item.get("targetId").and_then(|x| x.as_u64()) else {
                        continue;
                    };
                    let Some(img_url) = item
                        .get("imageUrl")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if let Ok(ir) = web_http::rbx_fetch("GET", img_url, None, None, None, None).await {
                        if ir.status == 200 && !ir.bytes.is_empty() {
                            out.push((id, ir.bytes));
                        }
                    }
                }
            }
            Ok(out)
        }

        pub async fn groups_async(&self) -> Result<Vec<GroupInfo>> {
            let uid = self.session.user_id();
            let url = format!("{}/v2/users/{uid}/groups/roles", self.ep.groups);
            let v = self.get_json(&url, "groups").await?;
            let mut out = Vec::new();
            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                for row in arr {
                    let Some(g) = row.get("group") else { continue };
                    let Some(id) = g.get("id").and_then(|x| x.as_u64()) else { continue };
                    let name = g.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let role = row
                        .get("role")
                        .and_then(|r| r.get("name"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let rank = row.get("role").and_then(|r| r.get("rank")).and_then(|x| x.as_u64()).unwrap_or(0);
                    out.push(GroupInfo {
                        id,
                        name,
                        role,
                        can_edit: if rank >= 255 { Some(true) } else { None },
                    });
                }
            }
            // Also ask develop canmanage to identify editable groups accurately.
            let can_url = format!("{}/v1/user/groups/canmanage", self.ep.develop);
            if let Ok(cv) = self.get_json(&can_url, "canmanage").await {
                if let Some(arr) = cv.get("data").and_then(|d| d.as_array()) {
                    let manage_ids: std::collections::HashSet<u64> =
                        arr.iter().filter_map(|x| x.get("id").and_then(|i| i.as_u64())).collect();
                    for g in &mut out {
                        g.can_edit = Some(manage_ids.contains(&g.id));
                    }
                }
            }
            out.retain(|g| g.can_edit.unwrap_or(true));
            Ok(out)
        }

        pub async fn experiences_page_async(
            &self,
            src: ExperienceSource,
            page: u32,
            page_size: u32,
        ) -> Result<(Vec<Experience>, bool)> {
            let uid = self.session.user_id();
            let (creator_type, target) = match src {
                ExperienceSource::Mine => ("User", uid),
                ExperienceSource::Shared => ("Team", uid),
                ExperienceSource::Group(gid) => ("Group", gid),
            };
            let url = format!(
                "{}/universes/v1/search?creatorType={creator_type}&creatorTargetId={target}&isArchived=false&sortParam=LastUpdated&sortOrder=Desc&pageSize={page_size}&surface=StudioStartPage&PageIndex={page}",
                self.ep.apis
            );
            let v = self.get_json(&url, "universes/v1/search").await?;
            let list: Vec<Experience> = v
                .get("data")
                .and_then(|d| d.as_array())
                .map(|arr| arr.iter().filter_map(Experience::from_json).collect())
                .unwrap_or_default();
            let more = list.len() >= page_size as usize;
            Ok((list, more))
        }

        pub async fn icon_urls_async(&self, ids: &[u64]) -> Result<Vec<(u64, String)>> {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            for chunk in ids.chunks(50) {
                let joined = chunk.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
                let url = format!(
                    "{}/v1/games/icons?universeIds={joined}&size=150x150&format=Png&isCircular=false",
                    self.ep.thumbnails
                );
                let Ok(v) = self.get_json(&url, "game icons").await else { continue };
                if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                    for item in arr {
                        let Some(id) = item.get("targetId").and_then(|x| x.as_u64()) else { continue };
                        let Some(img) = item.get("imageUrl").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) else {
                            continue;
                        };
                        out.push((id, img.to_string()));
                    }
                }
            }
            Ok(out)
        }

        pub async fn image_async(&self, url: &str) -> Result<Vec<u8>> {
            let r = web_http::rbx_fetch("GET", url, None, None, None, None).await?;
            if r.status != 200 {
                return Err(Error(format!("image HTTP {}", r.status)));
            }
            Ok(r.bytes)
        }

        pub async fn resolve_place_origin_async(&self, place_id: u64, version: u64) -> Result<CloudOrigin> {
            let v = self
                .get_json(
                    &format!("{}/universes/v1/places/{place_id}/universe", self.ep.apis),
                    "place universe",
                )
                .await?;
            let universe_id = v
                .get("universeId")
                .and_then(|x| x.as_u64())
                .filter(|&u| u > 0)
                .ok_or_else(|| Error(format!("Roblox has no place {place_id}")))?;
            self.origin_for_universe_async(place_id, universe_id, version).await
        }

        pub async fn origin_for_universe_async(
            &self,
            place_id: u64,
            universe_id: u64,
            version: u64,
        ) -> Result<CloudOrigin> {
            let mut name = format!("Place {place_id}");
            let mut experience = String::new();
            let mut root_place_id = place_id;
            let mut creator_name = String::new();
            let mut creator_id = 0u64;
            let mut creator_type = CreatorKind::User;
            let mut team_create: Option<bool> = None;

            if let Ok(v) = self
                .get_json(&format!("{}/v1/universes/{universe_id}", self.ep.develop), "universe")
                .await
            {
                if let Some(n) = v.get("name").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                    experience = n.to_string();
                    name = n.to_string();
                }
                if let Some(rp) = v.get("rootPlaceId").and_then(|x| x.as_u64()).filter(|&r| r > 0) {
                    root_place_id = rp;
                }
                creator_name = v.get("creatorName").and_then(|x| x.as_str()).unwrap_or("").to_string();
                creator_id = v.get("creatorTargetId").and_then(|x| x.as_u64()).unwrap_or(0);
                creator_type = CreatorKind::parse(v.get("creatorType").and_then(|x| x.as_str()).unwrap_or("User"));
                if let Some(tc) = v.get("isTeamCreateEnabled").and_then(|b| b.as_bool()) {
                    team_create = Some(tc);
                }
            }
            let multiget_tc = self
                .get_json(
                    &format!("{}/v1/universes/multiget/teamcreate?ids={universe_id}", self.ep.develop),
                    "teamcreate",
                )
                .await
                .ok()
                .and_then(|v| {
                    v.get("data")
                        .and_then(|d| d.as_array())
                        .into_iter()
                        .flatten()
                        .find(|r| r.get("id").and_then(|i| i.as_u64()) == Some(universe_id))
                        .and_then(|r| r.get("isEnabled").and_then(|b| b.as_bool()))
                });
            if multiget_tc.is_some() {
                team_create = multiget_tc;
            }
            if team_create.is_none() {
                if let Ok(settings) = self
                    .get_json(
                        &format!("{}/v1/universes/{universe_id}/teamcreate", self.ep.develop),
                        "teamcreate",
                    )
                    .await
                {
                    team_create = settings.get("isEnabled").and_then(|b| b.as_bool());
                }
            }
            Ok(CloudOrigin {
                universe_id,
                place_id,
                version,
                name,
                experience,
                root_place_id,
                creator_id,
                creator_type,
                creator_name,
                team_create,
                local_copy: false,
            })
        }

        pub async fn place_origin_async(&self, place_id: u64, version: u64) -> CloudOrigin {
            self.resolve_place_origin_async(place_id, version)
                .await
                .unwrap_or_else(|_| CloudOrigin {
                    universe_id: 0,
                    place_id,
                    version,
                    name: format!("Place {place_id}"),
                    experience: String::new(),
                    root_place_id: place_id,
                    creator_id: 0,
                    creator_type: CreatorKind::User,
                    creator_name: String::new(),
                    team_create: None,
                    local_copy: false,
                })
        }

        pub async fn download_place_async(&self, place_id: u64, version: Option<u64>) -> Result<(Vec<u8>, u64)> {
            let cookie = self.session.cookie_value();
            let url = match version {
                Some(v) => format!("{}/v2/assetId/{place_id}/version/{v}", self.ep.assetdelivery),
                None => format!("{}/v2/assetId/{place_id}", self.ep.assetdelivery),
            };
            let r = web_http::rbx_fetch("GET", &url, Some(&cookie), None, None, None).await?;
            if r.status == 401 || r.status == 403 {
                return Err(Error(format!(
                    "Roblox denied downloading place {place_id} (HTTP {}). Sign in with an account that has edit access.",
                    r.status
                )));
            }
            if r.status != 200 {
                return Err(Error(format!("Could not download place {place_id} (HTTP {})", r.status)));
            }
            // v2 returns JSON with `locations: [{ location: "https://..." }]`
            if let Ok(v) = r.json() {
                if let Some(loc) = v
                    .get("locations")
                    .and_then(|l| l.as_array())
                    .and_then(|a| a.first())
                    .and_then(|x| x.get("location"))
                    .and_then(|x| x.as_str())
                {
                    let header_ver = r
                        .headers
                        .get("roblox-assetversionnumber")
                        .and_then(|h| h.trim().parse::<u64>().ok());
                    let ver = version.unwrap_or_else(|| {
                        header_ver
                            .or_else(|| v.get("assetVersionNumber").and_then(|x| x.as_u64()))
                            .unwrap_or(0)
                    });
                    let dl = web_http::rbx_fetch("GET", loc, None, None, None, None).await?;
                    if dl.status != 200 {
                        return Err(Error(format!("CDN download failed (HTTP {})", dl.status)));
                    }
                    return Ok((dl.bytes, ver));
                }
                if let Some(errors) = v
                    .get("errors")
                    .and_then(|e| e.as_array())
                    .filter(|a| !a.is_empty())
                {
                    let why = errors[0]
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("no download location");
                    let code = errors[0]
                        .get("code")
                        .and_then(|c| c.as_u64())
                        .unwrap_or(r.status as u64);
                    let hint = match code {
                        401 | 403 | 409 => ": only the owner, the group's editors and collaborators can open a place that isn't uncopylocked",
                        404 => ": no such place or version",
                        _ => "",
                    };
                    return Err(Error(format!(
                        "Roblox won't give this account place {place_id}{} ({why}){hint}",
                        version.map(|v| format!(" version {v}")).unwrap_or_default()
                    )));
                }
                return Err(Error(format!(
                    "Roblox returned no download location for place {place_id}"
                )));
            }
            Ok((r.bytes, version.unwrap_or(0)))
        }
    }
}

// ---------------------------------------------------------------------------
// Real Studio DataStore / MemoryStore HTTP backend (mirrors native `data.rs`)
// ---------------------------------------------------------------------------

pub mod data {
    use super::*;

    pub const UNPUBLISHED: &str = "You must publish this place to the web to access DataStore.";
    pub const WRITE_DISABLED: &str =
        "403: Cannot write to DataStore from studio if API access is not enabled.";

    #[derive(Debug, Clone, Copy)]
    pub struct StudioAccess {
        pub allowed: bool,
    }

    impl StudioAccess {
        pub async fn fetch_async(cookie: &str, place_id: u64, universe_id: u64) -> Result<Self> {
            if place_id == 0 {
                return Err(Error(UNPUBLISHED.into()));
            }
            if universe_id == 0 {
                return Err(Error(
                    "Invalid universe_id. universe_id cannot be 0 or negative".into(),
                ));
            }
            let url = format!(
                "https://develop.roblox.com/v1/universes/{universe_id}/configuration"
            );
            let r = web_http::rbx_fetch("GET", &url, Some(cookie), None, None, None).await?;
            if r.status != 200 {
                return Err(Error(format!(
                    "Studio API access check failed (HTTP {})",
                    r.status
                )));
            }
            let v: serde_json::Value = r
                .json()
                .map_err(|_| Error("Studio API access check returned invalid JSON".into()))?;
            Ok(Self {
                allowed: v
                    .get("isStudioAccessToApisAllowed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            })
        }

        pub fn require_write(self) -> Result<()> {
            if self.allowed {
                Ok(())
            } else {
                Err(Error(WRITE_DISABLED.into()))
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Context {
        pub place: u64,
        pub universe: u64,
        pub players: usize,
    }

    #[derive(Clone, Debug, serde::Deserialize)]
    pub struct Request {
        pub method: String,
        pub path: String,
        #[serde(default)]
        pub body: String,
        #[serde(default, deserialize_with = "request_headers")]
        pub headers: std::collections::BTreeMap<String, String>,
    }

    #[derive(Clone, Debug, serde::Serialize)]
    pub struct Response {
        pub status: u16,
        pub headers: std::collections::BTreeMap<String, String>,
        pub body: String,
    }

    fn request_headers<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<std::collections::BTreeMap<String, String>, D::Error> {
        use serde::Deserialize;
        let v = serde_json::Value::deserialize(d)?;
        if v.as_array().is_some_and(|a| a.is_empty()) {
            return Ok(Default::default());
        }
        serde_json::from_value(v).map_err(serde::de::Error::custom)
    }

    impl Request {
        pub async fn execute_async(&self, cookie: &str, context: Context) -> Result<Response> {
            use base64::Engine;
            use md5::{Digest, Md5};
            if context.place == 0 {
                return Err(Error(UNPUBLISHED.into()));
            }
            if context.universe == 0 {
                return Err(Error(
                    "Invalid universe_id. universe_id cannot be 0 or negative".into(),
                ));
            }
            let prefix = format!("/v2/persistence/{}/datastores", context.universe);
            let memory = self.path.starts_with("/ums-service/studio/")
                && self.path.split('?').nth(1).is_some_and(|q| {
                    q.split('&')
                        .any(|v| v == format!("universeId={}", context.universe))
                });
            if !self.path.starts_with(&prefix)
                && !self.path.starts_with("/v1/persistence/sorted")
                && !memory
            {
                return Err(Error("invalid engine data request context".into()));
            }
            if !matches!(self.method.as_str(), "GET" | "POST" | "DELETE") {
                return Err(Error("invalid engine data request method".into()));
            }
            if !memory && self.method != "GET" && !self.path.ends_with("/multi-get") {
                StudioAccess::fetch_async(cookie, context.place, context.universe)
                    .await?
                    .require_write()?;
            }
            let content_type = if memory || self.path.ends_with("/multi-get") {
                "application/json"
            } else {
                "application/octet-stream"
            };
            let mut headers = std::collections::BTreeMap::from([
                (
                    "User-Agent".into(),
                    "RobloxStudio/WinInet RobloxApp/0.744.0.7441077 (GlobalDist; RobloxDirectDownload)"
                        .into(),
                ),
                ("Roblox-Place-Id".into(), context.place.to_string()),
                ("Roblox-Universe-Id".into(), context.universe.to_string()),
                ("Requester".into(), "Client".into()),
                ("PlayerCount".into(), context.players.to_string()),
                ("rbx-use-universe-rate-limiting".into(), "True".into()),
            ]);
            for (k, v) in &self.headers {
                if !k.to_ascii_lowercase().starts_with("roblox-object-")
                    && !matches!(
                        k.to_ascii_lowercase().as_str(),
                        "if-match" | "if-none-match"
                    )
                {
                    return Err(Error("invalid persistence object header".into()));
                }
                headers.insert(k.clone(), v.clone());
            }
            if !memory && self.method == "POST" && !self.body.is_empty() {
                headers.insert(
                    "Content-MD5".into(),
                    base64::engine::general_purpose::STANDARD
                        .encode(Md5::digest(self.body.as_bytes())),
                );
            }
            let extra: Vec<(&str, &str)> = headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let url = format!(
                "https://{}{}",
                if memory {
                    "apis.roblox.com"
                } else {
                    "gamepersistence.roblox.com"
                },
                self.path
            );
            let body_opt = if self.method == "GET" {
                None
            } else {
                Some(self.body.as_bytes())
            };
            let mut resp = web_http::rbx_fetch_with_headers(
                &self.method,
                &url,
                Some(cookie),
                None,
                Some(content_type),
                body_opt,
                &extra,
            )
            .await?;
            if resp.status == 403 {
                if let Some(tok) = resp.csrf.as_deref() {
                    resp = web_http::rbx_fetch_with_headers(
                        &self.method,
                        &url,
                        Some(cookie),
                        Some(tok),
                        Some(content_type),
                        body_opt,
                        &extra,
                    )
                    .await?;
                }
            }
            let body = resp.text();
            if !cookie.is_empty() && body.contains(cookie) {
                return Err(Error(
                    "persistence returned an invalid credential-bearing response".into(),
                ));
            }
            Ok(Response {
                status: resp.status,
                headers: resp.headers,
                body,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Plugins over the signed-in web session (Manage Plugins, Toolbox, Publish)
// ---------------------------------------------------------------------------

pub mod plugins {
    use std::collections::{HashMap, HashSet};

    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    use super::session::Session;
    use super::web_http;
    use crate::Error;

    pub const APIS: &str = "https://apis.roblox.com";
    pub const PLUGIN_METADATA_URL: &str = "https://apis.roblox.com/studio-user-data-api/plugin-metadata";
    pub const PLUGIN_METADATA_BATCH_URL: &str = "https://apis.roblox.com/studio-user-data-api/plugin-metadata/batch";
    pub const PLUGIN_INFO_URL: &str = "https://apis.roblox.com/studio-plugin-api/v1/plugins";
    pub const ITEM_DETAILS_URL: &str = "https://apis.roblox.com/toolbox-service/v1/items/details";
    pub const PERMISSIONS_URL: &str = "https://apis.roblox.com/studio-user-settings/plugin-permissions/v2/plugins";
    pub const SEARCH_URL: &str = "https://apis.roblox.com/toolbox-service/v2/assets:search";
    pub const PURCHASE_URL: &str = "https://apis.roblox.com/marketplace-fiat-service/v1/product/purchase";
    pub const UPLOAD_URL: &str = "https://data.roblox.com/Data/Upload.ashx";
    pub const USER_AUTH_ASSETS_URL: &str = "https://apis.roblox.com/assets/user-auth/v1/assets";
    pub const USER_AUTH_OPERATIONS_URL: &str = "https://apis.roblox.com/assets/user-auth/v1/operations";
    /// Asset type id of a plugin (Enum.AssetType.Plugin).
    pub const PLUGIN_ASSET_TYPE: u64 = 38;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Failure {
        SignedOut,
        Offline(String),
        NotOwned,
        Moderated,
        NotAPlugin,
        NotFound,
        Other(String),
    }

    impl Failure {
        pub fn describe(&self) -> String {
            match self {
                Failure::SignedOut => "You are signed out. Sign in to install or update plugins.".into(),
                Failure::Offline(e) => format!("Roblox can't be reached ({e})."),
                Failure::NotOwned => "This plugin isn't in your inventory. Get it from the Creator Store first.".into(),
                Failure::Moderated => "This plugin was moderated and can't be installed.".into(),
                Failure::NotAPlugin => "That asset isn't a plugin.".into(),
                Failure::NotFound => "No asset with that id.".into(),
                Failure::Other(e) => e.clone(),
            }
        }

        pub fn from_reply(status: u16, body: &str) -> Failure {
            let lower = body.to_ascii_lowercase();
            if status == 401 {
                return Failure::SignedOut;
            }
            if status == 429 {
                return Failure::Other("Roblox is busy (too many requests); try again in a moment.".into());
            }
            if lower.contains("moderat") {
                return Failure::Moderated;
            }
            if status == 404 || lower.contains("not found") || lower.contains("does not exist") {
                return Failure::NotFound;
            }
            if status == 403 || lower.contains("not authorized") || lower.contains("permission") {
                return Failure::NotOwned;
            }
            let msg = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|v| v.pointer("/errors/0/message").and_then(|m| m.as_str()).map(str::to_string))
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| body.chars().take(160).collect());
            Failure::Other(format!("HTTP {status}: {msg}"))
        }
    }

    impl From<Failure> for Error {
        fn from(f: Failure) -> Error {
            Error(f.describe())
        }
    }

    fn http_err(e: Error) -> Failure {
        Failure::Offline(e.0)
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    #[serde(rename_all = "camelCase")]
    pub struct CloudPlugin {
        pub plugin_asset_id: u64,
        #[serde(default)]
        pub asset_version_id: u64,
        #[serde(default)]
        pub latest_version: u64,
        #[serde(default = "yes")]
        pub enabled: bool,
        #[serde(default)]
        pub moderated: bool,
        #[serde(default)]
        pub plugin_name: String,
        #[serde(default)]
        pub auto_update_enabled: bool,
    }

    fn yes() -> bool {
        true
    }

    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct PluginInfo {
        pub id: u64,
        pub name: String,
        pub description: String,
        pub version_id: u64,
        pub updated: String,
    }

    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct ItemDetails {
        pub id: u64,
        pub name: String,
        pub description: String,
        pub type_id: u64,
        pub creator_id: u64,
        pub creator_name: String,
        pub creator_type: u64,
        pub updated: String,
        pub is_free: Option<bool>,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct CloudPermission {
        pub plugin_id: u64,
        pub kind: String,
        pub allowed: bool,
        pub domain: Option<String>,
    }

    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct SearchHit {
        pub id: u64,
        pub name: String,
        pub description: String,
        pub creator_name: String,
        pub verified: bool,
        pub is_free: bool,
        pub up_percent: Option<u64>,
    }

    #[derive(Debug, Clone, Default)]
    pub struct SearchPage {
        pub hits: Vec<SearchHit>,
        pub next: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Acquired {
        Now,
        AlreadyOwned,
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct PublishRequest {
        pub overwrite: Option<u64>,
        pub name: String,
        pub description: String,
        pub group_id: Option<u64>,
    }

    impl PublishRequest {
        pub fn target(&self) -> (&'static str, String) {
            match self.overwrite {
                Some(id) => ("PATCH", format!("{USER_AUTH_ASSETS_URL}/{id}")),
                None => ("POST", USER_AUTH_ASSETS_URL.to_string()),
            }
        }

        pub fn request_json(&self, user_id: u64) -> Value {
            let creator = match self.group_id {
                Some(g) => serde_json::json!({"groupId": g.to_string()}),
                None => serde_json::json!({"userId": user_id.to_string()}),
            };
            let mut v = serde_json::json!({
                "assetType": "Plugin",
                "displayName": self.name,
                "description": self.description,
                "creationContext": {"creator": creator, "expectedPrice": 0},
            });
            if let Some(id) = self.overwrite {
                v["assetId"] = serde_json::json!(id.to_string());
            }
            v
        }

        pub fn body(&self, user_id: u64, rbxm: &[u8]) -> (String, Vec<u8>) {
            web_http::multipart(&self.request_json(user_id), "asset.rbxm", "model/x-rbxm", rbxm)
        }
    }

    pub fn enc(s: &str) -> String {
        let mut o = String::new();
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    o.push(b as char);
                }
                _ => o.push_str(&format!("%{b:02X}")),
            }
        }
        o
    }

    pub fn has_update(installed_version: u64, current_version: u64) -> bool {
        current_version != 0 && installed_version != current_version
    }

    pub fn purchase_body(asset_id: u64) -> Value {
        serde_json::json!({
            "expectedPrice": {"currencyCode": "USD", "quantity": {"significand": 0, "exponent": 0}},
            "productKey": {
                "productNamespace": "PRODUCT_NAMESPACE_CREATOR_MARKETPLACE_ASSET",
                "productType": "PRODUCT_TYPE_PLUGIN",
                "productTargetId": asset_id.to_string(),
            }
        })
    }

    pub fn parse_installed(v: &Value) -> Vec<CloudPlugin> {
        v.get("pluginMetadata")
            .and_then(|m| m.as_array())
            .into_iter()
            .flatten()
            .filter_map(|p| serde_json::from_value(p.clone()).ok())
            .collect()
    }

    pub fn parse_plugin_info(v: &Value) -> Vec<PluginInfo> {
        v.get("data")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter_map(|p| {
                Some(PluginInfo {
                    id: p.get("id")?.as_u64()?,
                    name: p.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                    description: p.get("description").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                    version_id: p.get("versionId").and_then(|n| n.as_u64()).unwrap_or(0),
                    updated: p.get("updated").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                })
            })
            .collect()
    }

    pub fn parse_item_details(v: &Value) -> Vec<ItemDetails> {
        v.get("data")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let a = e.get("asset")?;
                let c = e.get("creator");
                let s = |v: Option<&Value>, k: &str| {
                    v.and_then(|v| v.get(k))
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string()
                };
                let n = |v: Option<&Value>, k: &str| {
                    v.and_then(|v| v.get(k))
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0)
                };
                Some(ItemDetails {
                    id: a.get("id")?.as_u64()?,
                    name: s(Some(a), "name"),
                    description: s(Some(a), "description"),
                    type_id: n(Some(a), "typeId"),
                    creator_id: n(c, "id"),
                    creator_name: s(c, "name"),
                    creator_type: n(c, "type"),
                    updated: s(Some(a), "updatedUtc"),
                    is_free: e.pointer("/fiatProduct/isFree").and_then(|f| f.as_bool()),
                })
            })
            .collect()
    }

    pub fn parse_permissions(v: &Value) -> Vec<CloudPermission> {
        let mut out = Vec::new();
        for p in v.get("data").and_then(|d| d.as_array()).into_iter().flatten() {
            let Some(id) = p.get("pluginId").and_then(|i| i.as_u64()) else {
                continue;
            };
            for r in p.get("permissions").and_then(|d| d.as_array()).into_iter().flatten() {
                out.push(CloudPermission {
                    plugin_id: id,
                    kind: r.get("type").and_then(|t| t.as_str()).unwrap_or("").to_string(),
                    allowed: r.get("isAllowed").and_then(|t| t.as_bool()).unwrap_or(false),
                    domain: r.get("domain").and_then(|t| t.as_str()).map(str::to_string),
                });
            }
        }
        out
    }

    pub fn parse_search(v: &Value) -> SearchPage {
        let hits = v
            .get("creatorStoreAssets")
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let a = e.get("asset")?;
                let q = e
                    .pointer("/creatorStoreProduct/purchasePrice/quantity/significand")
                    .and_then(|x| x.as_i64());
                Some(SearchHit {
                    id: a.get("id")?.as_u64()?,
                    name: a.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    description: a.get("description").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    creator_name: e.pointer("/creator/name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    verified: e.pointer("/creator/verified").and_then(|x| x.as_bool()).unwrap_or(false),
                    is_free: q.unwrap_or(0) == 0,
                    up_percent: e.pointer("/voting/upVotePercent").and_then(|x| x.as_u64()),
                })
            })
            .collect();
        let next = v
            .get("nextPageToken")
            .and_then(|x| x.as_str())
            .filter(|x| !x.is_empty())
            .map(str::to_string);
        SearchPage { hits, next }
    }

    async fn get_json_async(s: &Session, url: &str) -> std::result::Result<Value, Failure> {
        let mut wait_ms = 2000u32;
        let (st, t) = loop {
            let (st, t) = s.get_text_async(url).await.map_err(http_err)?;
            if st != 429 || wait_ms > 8000 {
                break (st, t);
            }
            web_http::sleep_ms(wait_ms).await;
            wait_ms *= 2;
        };
        if st != 200 {
            return Err(Failure::from_reply(st, &t));
        }
        serde_json::from_str(&t).map_err(|e| Failure::Other(format!("{url}: {e}")))
    }

    pub async fn installed_async(s: &Session) -> std::result::Result<Vec<CloudPlugin>, Failure> {
        let v = get_json_async(s, PLUGIN_METADATA_URL).await?;
        let mut seen = HashSet::new();
        Ok(parse_installed(&v)
            .into_iter()
            .filter(|p| seen.insert(p.plugin_asset_id))
            .collect())
    }

    async fn send_json_csrf_async(
        s: &Session,
        method: &str,
        url: &str,
        body: &[u8],
    ) -> std::result::Result<(u16, String), Failure> {
        let mut wait_ms = 2000u32;
        loop {
            let (st, t) = s
                .send_csrf_async(method, url, "application/json", body)
                .await
                .map_err(http_err)?;
            if st != 429 || wait_ms > 8000 {
                return Ok((st, t));
            }
            web_http::sleep_ms(wait_ms).await;
            wait_ms *= 2;
        }
    }

    pub async fn upsert_metadata_async(s: &Session, row: &CloudPlugin) -> std::result::Result<(), Failure> {
        let body = serde_json::to_vec(row).map_err(|e| Failure::Other(e.to_string()))?;
        let (st, t) = send_json_csrf_async(s, "PATCH", PLUGIN_METADATA_URL, &body).await?;
        if (200..300).contains(&st) {
            return Ok(());
        }
        if st == 404 {
            let (st2, t2) = send_json_csrf_async(s, "POST", PLUGIN_METADATA_URL, &body).await?;
            if (200..300).contains(&st2) {
                return Ok(());
            }
            return Err(Failure::from_reply(st2, &t2));
        }
        Err(Failure::from_reply(st, &t))
    }

    pub async fn create_metadata_async(s: &Session, row: &CloudPlugin) -> std::result::Result<(), Failure> {
        let body = serde_json::to_vec(row).map_err(|e| Failure::Other(e.to_string()))?;
        let (st, t) = send_json_csrf_async(s, "POST", PLUGIN_METADATA_URL, &body).await?;
        if (200..300).contains(&st) {
            return Ok(());
        }
        if st == 409 {
            let (st2, t2) = send_json_csrf_async(s, "PATCH", PLUGIN_METADATA_URL, &body).await?;
            if (200..300).contains(&st2) {
                return Ok(());
            }
            return Err(Failure::from_reply(st2, &t2));
        }
        Err(Failure::from_reply(st, &t))
    }

    pub async fn update_metadata_batch_async(
        s: &Session,
        rows: &[CloudPlugin],
    ) -> std::result::Result<(), Failure> {
        if rows.is_empty() {
            return Ok(());
        }
        let body = serde_json::to_vec(rows).map_err(|e| Failure::Other(e.to_string()))?;
        let (st, t) = send_json_csrf_async(s, "PATCH", PLUGIN_METADATA_BATCH_URL, &body).await?;
        if (200..300).contains(&st) {
            return Ok(());
        }
        Err(Failure::from_reply(st, &t))
    }

    pub async fn delete_metadata_async(s: &Session, asset_id: u64) -> std::result::Result<(), Failure> {
        let url = format!("{PLUGIN_METADATA_URL}/{asset_id}");
        let (st, t) = send_json_csrf_async(s, "DELETE", &url, b"").await?;
        if (200..300).contains(&st) || st == 404 {
            return Ok(());
        }
        Err(Failure::from_reply(st, &t))
    }

    pub async fn plugin_info_async(
        s: &Session,
        ids: &[u64],
    ) -> std::result::Result<HashMap<u64, PluginInfo>, Failure> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(50) {
            let list = chunk.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            let v = get_json_async(s, &format!("{PLUGIN_INFO_URL}?pluginIds={list}")).await?;
            for p in parse_plugin_info(&v) {
                out.insert(p.id, p);
            }
        }
        Ok(out)
    }

    pub async fn item_details_async(
        s: &Session,
        ids: &[u64],
    ) -> std::result::Result<HashMap<u64, ItemDetails>, Failure> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(50) {
            let list = chunk.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
            let v = get_json_async(s, &format!("{ITEM_DETAILS_URL}?assetIds={list}")).await?;
            for d in parse_item_details(&v) {
                out.insert(d.id, d);
            }
        }
        Ok(out)
    }

    pub async fn permissions_async(s: &Session) -> std::result::Result<Vec<CloudPermission>, Failure> {
        let mut out = Vec::new();
        for kind in ["HttpService", "ScriptInjection"] {
            let mut cursor: Option<String> = None;
            for _ in 0..200 {
                let mut url = format!("{PERMISSIONS_URL}?permissionType={kind}");
                if let Some(c) = &cursor {
                    url.push_str(&format!("&cursor={}", enc(c)));
                }
                let v = get_json_async(s, &url).await?;
                out.extend(parse_permissions(&v));
                match v.get("nextCursor").and_then(|c| c.as_str()) {
                    Some(c) if !c.is_empty() && Some(c) != cursor.as_deref() => cursor = Some(c.to_string()),
                    _ => break,
                }
            }
        }
        Ok(out)
    }

    pub async fn download_async(
        s: &Session,
        asset_id: u64,
        version_id: Option<u64>,
    ) -> std::result::Result<Vec<u8>, Failure> {
        let url = match version_id {
            Some(v) if v != 0 => format!("https://assetdelivery.roblox.com/v2/assetVersionId/{v}"),
            _ => format!("https://assetdelivery.roblox.com/v2/assetId/{asset_id}"),
        };
        let mut wait_ms = 2000u32;
        let (st, body) = loop {
            let (st, body) = s.fetch_bytes_async(&url, true).await.map_err(http_err)?;
            if st != 429 || wait_ms > 4000 {
                break (st, body);
            }
            web_http::sleep_ms(wait_ms).await;
            wait_ms *= 2;
        };
        // Older versions can be rejected by v2 with 429; v1 redirects (followed by proxy)
        // directly to the binary/XML model payload.
        if st != 200 {
            if let Some(v) = version_id.filter(|v| *v != 0) {
                let (st1, bytes) = s
                    .fetch_bytes_async(&format!("https://assetdelivery.roblox.com/v1/asset/?assetversionid={v}"), true)
                    .await
                    .map_err(http_err)?;
                if (200..300).contains(&st1) && !bytes.is_empty() {
                    let bytes = web_http::maybe_gunzip(bytes).map_err(http_err)?;
                    if bytes.starts_with(b"<roblox") {
                        return Ok(bytes);
                    }
                }
            }
        }
        let text = String::from_utf8_lossy(&body).to_string();
        let v: Value = serde_json::from_str(&text).map_err(|_| Failure::from_reply(st, &text))?;
        if let Some(t) = v.get("assetTypeId").and_then(|t| t.as_u64()) {
            if t != PLUGIN_ASSET_TYPE {
                return Err(Failure::NotAPlugin);
            }
        }
        let Some(loc) = v.pointer("/locations/0/location").and_then(|l| l.as_str()) else {
            let msg = v.pointer("/errors/0/message").and_then(|m| m.as_str()).unwrap_or("");
            let code = v.pointer("/errors/0/code").and_then(|m| m.as_u64()).unwrap_or(st as u64) as u16;
            return Err(Failure::from_reply(if st == 200 { code } else { st }, msg));
        };
        let (st, bytes) = s.fetch_bytes_async(loc, false).await.map_err(http_err)?;
        if !(200..300).contains(&st) {
            return Err(Failure::Other(format!("plugin {asset_id}: download returned HTTP {st}")));
        }
        web_http::maybe_gunzip(bytes).map_err(http_err)
    }

    pub async fn search_async(
        s: &Session,
        query: &str,
        page: Option<&str>,
    ) -> std::result::Result<SearchPage, Failure> {
        let mut url = format!("{SEARCH_URL}?searchCategoryType=Plugin&maxPageSize=30&query={}", enc(query));
        if let Some(p) = page {
            url.push_str(&format!("&pageToken={}", enc(p)));
        }
        Ok(parse_search(&get_json_async(s, &url).await?))
    }

    pub async fn owns_async(
        s: &Session,
        user_id: u64,
        asset_id: u64,
    ) -> std::result::Result<bool, Failure> {
        let (st, t) = s
            .get_text_async(&format!(
                "https://inventory.roblox.com/v1/users/{user_id}/items/Asset/{asset_id}/is-owned"
            ))
            .await
            .map_err(http_err)?;
        match st {
            200 => Ok(t.trim() == "true"),
            _ => Err(Failure::from_reply(st, &t)),
        }
    }

    pub async fn acquire_free_async(
        s: &Session,
        asset_id: u64,
    ) -> std::result::Result<Acquired, Failure> {
        let d = item_details_async(s, &[asset_id]).await?;
        let Some(item) = d.get(&asset_id) else {
            return Err(Failure::NotFound);
        };
        if item.type_id != PLUGIN_ASSET_TYPE {
            return Err(Failure::NotAPlugin);
        }
        if item.is_free != Some(true) {
            return Err(Failure::Other(
                "This plugin isn't free; buy it on the Creator Store website.".into(),
            ));
        }
        let body = purchase_body(asset_id).to_string();
        let (st, t) = s
            .post_csrf_async(PURCHASE_URL, "application/json", body.as_bytes(), &[])
            .await
            .map_err(http_err)?;
        let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
        let status = v
            .get("purchaseTransactionStatus")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        match (st, status) {
            (_, "PURCHASE_TRANSACTION_STATUS_SUCCESS") => Ok(Acquired::Now),
            (_, "PURCHASE_TRANSACTION_STATUS_ALREADY_OWNED") => Ok(Acquired::AlreadyOwned),
            (200, _) if v.get("purchased").and_then(|p| p.as_bool()) == Some(true) => Ok(Acquired::Now),
            (_, s2) if !s2.is_empty() => Err(Failure::Other(format!("Purchase refused: {s2}"))),
            _ => Err(Failure::from_reply(st, &t)),
        }
    }

    pub async fn publish_async(
        s: &Session,
        req: &PublishRequest,
        rbxm: &[u8],
    ) -> std::result::Result<u64, Failure> {
        if req.name.trim().is_empty() {
            return Err(Failure::Other("A plugin needs a name.".into()));
        }
        let (method, url) = req.target();
        let (ct, body) = req.body(s.profile.id, rbxm);
        let (st, t) = s.send_csrf_async(method, &url, &ct, &body).await.map_err(http_err)?;
        if !(200..300).contains(&st) {
            return Err(Failure::from_reply(st, &t));
        }
        let op = web_http::wait_for_operation_async(
            &t,
            USER_AUTH_OPERATIONS_URL,
            &s.cookie_value(),
            "plugin upload",
        )
        .await
        .map_err(|e| Failure::Other(e.0))?;
        let id = op
            .pointer("/response/assetId")
            .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_u64()))
            .or(req.overwrite);
        id.ok_or_else(|| {
            Failure::Other(format!(
                "upload finished without an asset id: {}",
                op.to_string().chars().take(200).collect::<String>()
            ))
        })
    }
}
