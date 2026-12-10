//! Native ChatGPT plan sign-in. Tokens never enter the API-key config or logs.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use url::Url;

const AUTH: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const CALLBACK: &str = "/auth/callback";
static LOGIN: Mutex<Option<Result<(), String>>> = Mutex::new(Some(Ok(())));
static CREDENTIALS: Mutex<()> = Mutex::new(());
static LOGIN_CANCELLED: AtomicBool = AtomicBool::new(false);

#[derive(Deserialize, Serialize)]
struct Session {
    client_id: String,
    sub: String,
    email: String,
    access_token: String,
    refresh_token: String,
    expires_at: i64,
}
#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    scope: Option<String>,
    expires_in: i64,
}
fn random() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Secure random generator unavailable")?;
    Ok(B64.encode(bytes))
}
// OpenAI requires a persisted UUID URN (or a JWK thumbprint URI), not a
// base64 PKCE-style random string. Keep OAuth nonces and verifiers separate.
fn format_host_id(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut host = String::from("urn:uuid:");
    for (index, byte) in bytes.into_iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            host.push('-');
        }
        use std::fmt::Write as _;
        let _ = write!(host, "{byte:02x}");
    }
    host
}

fn is_host_id(host: &str) -> bool {
    let Some(id) = host.strip_prefix("urn:uuid:") else {
        return false;
    };
    let id = id.as_bytes();
    id.len() == 36
        && id[14] == b'4'
        && matches!(id[19], b'8' | b'9' | b'a' | b'b')
        && id.iter().enumerate().all(|(index, &byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                matches!(byte, b'0'..=b'9' | b'a'..=b'f')
            }
        })
}

fn load_or_create_host_id(host_path: PathBuf) -> Result<String, String> {
    match fs::read_to_string(&host_path) {
        Ok(s) if is_host_id(s.trim()) => return Ok(s.trim().to_owned()),
        // Migrate the malformed ID saved by earlier builds on the next sign-in.
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return Err("Could not read the local ChatGPT host ID".into()),
    }
    let mut bytes = [0_u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Secure random generator unavailable")?;
    let host = format_host_id(bytes);
    secure_write(host_path, host.as_bytes())?;
    Ok(host)
}

fn path(name: &str) -> Result<PathBuf, String> {
    Ok(super::byok::config_path()
        .ok_or("No app config directory")?
        .with_file_name(name))
}
fn read_session() -> Option<Session> {
    serde_json::from_slice(&fs::read(path("assistant_chatgpt.json").ok()?).ok()?).ok()
}
fn secure_write(path: PathBuf, bytes: &[u8]) -> Result<(), String> {
    let err = |_| "Could not save ChatGPT sign-in locally".to_string();
    fs::create_dir_all(path.parent().ok_or("No app config directory")?).map_err(err)?;
    let tmp = path.with_extension(random()?);
    let result = (|| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result.map_err(err)
}
fn save(s: &Session) -> Result<(), String> {
    secure_write(
        path("assistant_chatgpt.json")?,
        &serde_json::to_vec(s).map_err(|_| "Could not serialize credentials")?,
    )
}
pub fn connected() -> bool {
    read_session().is_some_and(|s| !s.access_token.is_empty())
}
pub fn registration_id() -> Option<String> {
    read_session()
        .filter(|s| !s.access_token.is_empty())
        .map(|s| s.client_id)
}
pub fn account_email() -> Option<String> {
    read_session()
        .filter(|s| !s.access_token.is_empty())
        .map(|s| s.email)
}
pub fn forget() -> Result<(), String> {
    let _guard = CREDENTIALS
        .try_lock()
        .map_err(|_| "A ChatGPT request is still starting; try again shortly")?;
    match fs::remove_file(path("assistant_chatgpt.json")?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("Could not remove ChatGPT credentials".into()),
    }
}
pub fn cancel_login() {
    LOGIN_CANCELLED.store(true, Ordering::Release);
}
pub fn progress() -> Option<Result<(), String>> {
    LOGIN.lock().unwrap().clone()
}

fn hub() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .new_agent()
}
fn token(fields: &[(&str, &str)]) -> Result<Tokens, String> {
    let body: String = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish();
    let res = hub()
        .post(format!("{AUTH}/api/accounts/oauth/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(body.as_bytes())
        .map_err(|_| "Could not reach OpenAI sign-in")?;
    if res.status().as_u16() != 200 {
        return Err(format!(
            "OpenAI sign-in returned HTTP {}. Reconnect in AI Assistant settings.",
            res.status().as_u16()
        ));
    }
    let raw = res
        .into_body()
        .read_to_string()
        .map_err(|_| "Could not read sign-in response")?;
    serde_json::from_str(&raw).map_err(|_| "Invalid token response from OpenAI".into())
}
fn validate_id(jwt: &str, client: &str, nonce: &str) -> Result<(String, String), String> {
    let invalid = || "Could not verify the OpenAI account".to_string();
    let parts: Vec<_> = jwt.split('.').collect();
    if parts.len() != 3 {
        return Err(invalid());
    }
    let decode = |p| -> Result<Value, String> {
        serde_json::from_slice(&B64.decode(p).map_err(|_| invalid())?).map_err(|_| invalid())
    };
    let header = decode(parts[0])?;
    let claims = decode(parts[1])?;
    if header["alg"] != "RS256"
        || claims["iss"] != AUTH
        || claims["nonce"] != nonce
        || claims["exp"].as_i64().unwrap_or(0) <= chrono::Utc::now().timestamp()
    {
        return Err(invalid());
    }
    let aud = &claims["aud"];
    let valid_aud = aud.as_str() == Some(client)
        || aud.as_array().is_some_and(|a| {
            a.iter().any(|v| v.as_str() == Some(client))
                && (a.len() == 1 || claims["azp"].as_str() == Some(client))
        });
    if !valid_aud {
        return Err(invalid());
    }
    let kid = header["kid"].as_str().ok_or_else(invalid)?;
    let resp = hub()
        .get(format!("{AUTH}/.well-known/jwks.json"))
        .call()
        .map_err(|_| invalid())?;
    if resp.status().as_u16() != 200 {
        return Err(invalid());
    }
    let raw = resp.into_body().read_to_string().map_err(|_| invalid())?;
    let jwks: Value = serde_json::from_str(&raw).map_err(|_| invalid())?;
    let key = jwks["keys"]
        .as_array()
        .and_then(|keys| keys.iter().find(|k| k["kid"] == kid && k["kty"] == "RSA"))
        .ok_or_else(invalid)?;
    let bytes = |key: &Value| {
        B64.decode(key.as_str().ok_or_else(invalid)?)
            .map_err(|_| invalid())
    };
    signature::RsaPublicKeyComponents {
        n: bytes(&key["n"])?,
        e: bytes(&key["e"])?,
    }
    .verify(
        &signature::RSA_PKCS1_2048_8192_SHA256,
        format!("{}.{}", parts[0], parts[1]).as_bytes(),
        &B64.decode(parts[2]).map_err(|_| invalid())?,
    )
    .map_err(|_| invalid())?;
    let sub = claims["sub"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    Ok((
        sub.into(),
        claims["email"].as_str().unwrap_or("ChatGPT account").into(),
    ))
}
fn has_plan(scope: &str) -> bool {
    scope.split_ascii_whitespace().any(|v| v == PLAN_SCOPE)
}
pub fn access_token() -> Result<String, String> {
    let _guard = CREDENTIALS.lock().unwrap();
    let mut s = read_session()
        .filter(|s| !s.access_token.is_empty())
        .ok_or("Continue with ChatGPT in AI Assistant settings first")?;
    let now = chrono::Utc::now().timestamp();
    if s.expires_at > now + 60 {
        return Ok(s.access_token);
    }
    let t = token(&[
        ("grant_type", "refresh_token"),
        ("client_id", &s.client_id),
        ("refresh_token", &s.refresh_token),
        ("resource", RESOURCE),
    ])?;
    if t.scope.as_deref().is_some_and(|v| !has_plan(v)) {
        return Err("ChatGPT plan access is no longer granted. Reconnect in settings.".into());
    }
    if t.access_token.is_empty() || t.expires_in <= 0 {
        return Err("OpenAI returned an empty or expired access token".into());
    }
    s.access_token = t.access_token;
    if let Some(v) = t.refresh_token {
        s.refresh_token = v;
    }
    s.expires_at = now.saturating_add(t.expires_in);
    save(&s)?;
    Ok(s.access_token)
}
pub fn begin_login(ctx: egui::Context) -> Result<String, String> {
    let mut status = LOGIN.lock().unwrap();
    if status.is_none() {
        return Err("A ChatGPT sign-in is already waiting for the browser".into());
    }
    let old = read_session();
    let host = load_or_create_host_id(path("assistant_chatgpt_host")?)?;
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|_| "Could not open the local sign-in callback")?;
    listener
        .set_nonblocking(true)
        .map_err(|_| "Could not start the local sign-in callback")?;
    let port = listener
        .local_addr()
        .map_err(|_| "Could not read the local callback port")?
        .port();
    let redirect = format!("http://127.0.0.1:{port}{CALLBACK}");
    let (state, nonce, verifier) = (random()?, random()?, random()?);
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let mut auth = Url::parse(&format!("{AUTH}/api/accounts/authorize")).unwrap();
    auth.query_pairs_mut().extend_pairs([
        (
            "client_id",
            old.as_ref()
                .map(|s| s.client_id.as_str())
                .unwrap_or("dynamic_agent_client"),
        ),
        ("ext_agent_host_id", &host),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        (
            "scope",
            "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
        ),
        ("resource", RESOURCE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ]);
    if old.is_none() {
        auth.query_pairs_mut()
            .append_pair("agent_name_hint", "Rustudio");
    }
    LOGIN_CANCELLED.store(false, Ordering::Release);
    *status = None;
    if std::thread::Builder::new()
        .name("rustudio-chatgpt-login".into())
        .spawn(move || {
            let result = complete(listener, &redirect, &state, &nonce, &verifier, old);
            *LOGIN.lock().unwrap() = Some(result);
            ctx.request_repaint();
        })
        .is_err()
    {
        *status = Some(Err("Could not start ChatGPT sign-in".into()));
        return Err("Could not start ChatGPT sign-in".into());
    }
    Ok(auth.to_string())
}

fn callback(
    target: &str,
    redirect: &str,
    state: &str,
) -> Option<Result<(String, Option<String>), String>> {
    let target = target.strip_prefix(CALLBACK)?;
    let query = target.strip_prefix('?')?;
    let url = Url::parse(&format!("{redirect}?{query}")).ok()?;
    let value = |key| {
        let mut values = url.query_pairs().filter(|(k, _)| k == key);
        let value = values.next()?.1.into_owned();
        values.next().is_none().then_some(value)
    };
    if value("state").as_deref() != Some(state) {
        return None;
    }
    if value("error").is_some() {
        return Some(Err(
            "ChatGPT sign-in was declined or could not finish".into()
        ));
    }
    Some(
        value("code")
            .filter(|s| !s.is_empty())
            .map(|code| (code, value("client_id")))
            .ok_or("OpenAI did not return an authorization code".into()),
    )
}
fn complete(
    listener: TcpListener,
    redirect: &str,
    state: &str,
    nonce: &str,
    verifier: &str,
    old: Option<Session>,
) -> Result<(), String> {
    let started = Instant::now();
    let (code, client_id) = loop {
        if LOGIN_CANCELLED.load(Ordering::Acquire) {
            return Err("ChatGPT sign-in cancelled.".into());
        }
        if started.elapsed() >= Duration::from_secs(180) {
            return Err("ChatGPT sign-in timed out. Try again from settings.".into());
        }
        let (mut stream, _) = match listener.accept() {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(_) => return Err("The local ChatGPT callback stopped unexpectedly".into()),
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(700)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(700)));
        let mut bytes = Vec::new();
        let mut buf = [0; 1024];
        let read_start = Instant::now();
        while bytes.len() < 8192 && read_start.elapsed() < Duration::from_secs(2) {
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => {
                    bytes.extend_from_slice(&buf[..n]);
                    if bytes.windows(2).any(|v| v == b"\r\n") {
                        break;
                    }
                }
                _ => break,
            }
        }
        let first = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.lines().next());
        let answer = first
            .and_then(|s| s.strip_prefix("GET "))
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| callback(s, redirect, state));
        let (status, msg) = if answer.is_some() {
            ("200 OK", "Return to Rustudio to finish ChatGPT sign-in.")
        } else {
            ("404 Not Found", "No matching sign-in callback.")
        };
        let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{msg}", msg.len());
        if let Some(result) = answer {
            break result?;
        }
    };
    drop(listener);
    let issued = match (old.as_ref(), client_id) {
        (Some(s), None) => s.client_id.clone(),
        (Some(s), Some(id)) if id == s.client_id => id,
        (None, Some(id)) if id.starts_with("oaiapp_") => id,
        _ => return Err("ChatGPT did not return the expected client registration".into()),
    };
    let t = token(&[
        ("grant_type", "authorization_code"),
        ("client_id", &issued),
        ("code", &code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect),
        ("resource", RESOURCE),
    ])?;
    let (sub, email) = validate_id(
        t.id_token.as_deref().ok_or("No OpenAI ID token returned")?,
        &issued,
        nonce,
    )?;
    if old.as_ref().is_some_and(|s| s.sub != sub) {
        return Err("This is not the ChatGPT account already connected to Rustudio".into());
    }
    if !t.scope.as_deref().is_some_and(has_plan) {
        return Err("Signed in, but ChatGPT plan usage was not granted".into());
    }
    if t.access_token.is_empty() || t.expires_in <= 0 {
        return Err("OpenAI returned an empty or expired access token".into());
    }
    let refresh_token = t
        .refresh_token
        .filter(|s| !s.is_empty())
        .ok_or("OpenAI did not return a refresh token")?;
    let _guard = CREDENTIALS.lock().unwrap();
    if LOGIN_CANCELLED.load(Ordering::Acquire) {
        return Err("ChatGPT sign-in cancelled.".into());
    }
    save(&Session {
        client_id: issued,
        sub,
        email,
        access_token: t.access_token,
        refresh_token,
        expires_at: chrono::Utc::now().timestamp().saturating_add(t.expires_in),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_id_format_and_variant() {
        let first = format_host_id([0; 16]);
        assert_eq!(first, "urn:uuid:00000000-0000-4000-8000-000000000000");
        assert_eq!(
            format_host_id([255; 16]),
            "urn:uuid:ffffffff-ffff-4fff-bfff-ffffffffffff"
        );
        assert!(is_host_id(&first));
        assert!(!is_host_id("old_base64_host_id"));
        assert!(!is_host_id("urn:uuid:00000000-0000-3000-8000-000000000000"));
        assert!(!is_host_id("urn:uuid:00000000-0000-4000-7000-000000000000"));
    }

    #[test]
    fn malformed_saved_host_id_is_replaced_and_new_id_is_reused() {
        let dir = std::env::temp_dir().join(random().unwrap());
        fs::create_dir(&dir).unwrap();
        let host_path = dir.join("assistant_chatgpt_host");
        fs::write(&host_path, "old_base64_host_id").unwrap();
        let first = load_or_create_host_id(host_path.clone()).unwrap();
        assert!(is_host_id(&first));
        assert_eq!(fs::read_to_string(&host_path).unwrap(), first);
        assert_eq!(load_or_create_host_id(host_path).unwrap(), first);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn callback_checks_route_state_and_denial() {
        let redirect = "http://127.0.0.1:12345/auth/callback";
        assert!(callback("/auth/callback?code=a&state=x", redirect, "y").is_none());
        assert!(callback("/auth/callback?code=a&state=x&state=y", redirect, "x").is_none());
        assert!(callback("/wrong?code=a&state=x", redirect, "x").is_none());
        assert!(
            callback("/auth/callback?error=access_denied&state=x", redirect, "x")
                .unwrap()
                .is_err()
        );
        assert_eq!(
            callback(
                "/auth/callback?code=a%2Bb&state=x&client_id=oaiapp_ab",
                redirect,
                "x"
            )
            .unwrap()
            .unwrap(),
            ("a+b".into(), Some("oaiapp_ab".into()))
        );
    }
    #[test]
    fn plan_scope_matches_whole_word() {
        assert!(has_plan("openid chatgpt.tokens.use.direct email"));
        assert!(!has_plan("openid chatgpt.tokens.use.direct.other"));
    }
}
