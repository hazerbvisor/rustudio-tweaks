//! System keyring entries for the signed-in session and saved accounts.
//! Legacy publishing-key entries remain accessible for older clients.

use crate::{Error, Result};

#[cfg(not(any(target_os = "ios", target_os = "android")))]
const SERVICE: &str = "rustudio";
const API_KEY_USER: &str = "roblox-open-cloud-api-key";
/// Left behind by OAuth sign-in before the cookie session; removed on sight.
const OLD_OAUTH_USER: &str = "roblox-oauth-tokens";

/// Which store holds a saved session secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StorageBackend {
    Keyring,
    /// Local 0o600 file used on desktop Linux/Unix when no Secret Service
    /// keyring is available.
    LocalFile,
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn keyring_error_detail(e: &keyring::Error) -> String {
    match e {
        keyring::Error::NoDefaultStore => match keyring::Entry::store_status() {
            Err(init_err) => format!("no system keyring available ({init_err})"),
            Ok(()) => "no default keyring store".to_string(),
        },
        keyring::Error::NoStorageAccess(inner) => {
            format!("login keyring locked or access denied ({inner})")
        }
        keyring::Error::PlatformFailure(inner) => {
            format!("system keyring error ({inner})")
        }
        other => other.to_string(),
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn raw_entry(user: &str) -> std::result::Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new(SERVICE, user)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn entry(user: &str) -> Result<keyring::Entry> {
    raw_entry(user).map_err(|e| Error(keyring_error_detail(&e)))
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn should_fallback(err: &keyring::Error) -> bool {
    matches!(
        err,
        keyring::Error::NoDefaultStore
            | keyring::Error::PlatformFailure(_)
            | keyring::Error::NoStorageAccess(_)
            | keyring::Error::NotSupportedByStore(_)
    )
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn local_secret_path(user: &str) -> std::path::PathBuf {
    let base = dirs::data_local_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let safe: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    base.join("rustudio").join("secrets").join(safe)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn local_load_from(path: &std::path::Path) -> Result<Option<Vec<u8>>> {
    use std::os::unix::fs::PermissionsExt;

    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(Error(format!(
            "{} is readable by other users; chmod 600 it",
            path.display()
        )));
    }
    match std::fs::read(path) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn local_save_to(path: &std::path::Path, secret: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        file.write_all(secret)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn local_delete_at(path: &std::path::Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn load_with_fallback(
    keyring_get: impl FnOnce() -> std::result::Result<Vec<u8>, keyring::Error>,
    keyring_set: impl FnOnce(&[u8]) -> std::result::Result<(), keyring::Error>,
    local_load: impl FnOnce() -> Result<Option<Vec<u8>>>,
    local_delete: impl FnOnce() -> Result<()>,
) -> Result<Option<(Vec<u8>, StorageBackend)>> {
    match keyring_get() {
        Ok(v) => Ok(Some((v, StorageBackend::Keyring))),
        Err(keyring::Error::NoEntry) => {
            let Some(v) = local_load()? else {
                return Ok(None);
            };
            // Keyring is now available: migrate the fallback copy back into it.
            if keyring_set(&v).is_ok() {
                let _ = local_delete();
                return Ok(Some((v, StorageBackend::Keyring)));
            }
            Ok(Some((v, StorageBackend::LocalFile)))
        }
        Err(e) if should_fallback(&e) => Ok(local_load()?.map(|v| (v, StorageBackend::LocalFile))),
        Err(e) => Err(Error(keyring_error_detail(&e))),
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn save_with_fallback(
    secret: &[u8],
    keyring_set: impl FnOnce(&[u8]) -> std::result::Result<(), keyring::Error>,
    local_save: impl FnOnce(&[u8]) -> Result<()>,
    local_delete: impl FnOnce() -> Result<()>,
) -> Result<StorageBackend> {
    match keyring_set(secret) {
        Ok(()) => {
            let _ = local_delete();
            Ok(StorageBackend::Keyring)
        }
        Err(e) if should_fallback(&e) => match local_save(secret) {
            Ok(()) => Ok(StorageBackend::LocalFile),
            Err(fe) => Err(Error(format!(
                "{}; local fallback failed: {fe}",
                keyring_error_detail(&e)
            ))),
        },
        Err(e) => Err(Error(keyring_error_detail(&e))),
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn delete_with_fallback(
    keyring_delete: impl FnOnce() -> std::result::Result<(), keyring::Error>,
    local_delete: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let file_res = local_delete();
    let kr_res = match keyring_delete() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) if should_fallback(&e) => Ok(()),
        Err(e) => Err(Error(keyring_error_detail(&e))),
    };
    file_res?;
    kr_res
}

#[cfg(all(any(target_os = "ios", target_os = "android"), not(test)))]
fn mobile_secret_path(user: &str) -> std::path::PathBuf {
    let base = std::env::var_os("HOME")
        .map(|h| {
            let p = std::path::PathBuf::from(h);
            if cfg!(target_os = "ios") {
                p.join("Library/Application Support")
            } else {
                p.join("data")
            }
        })
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let safe: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    base.join("rustudio").join("secrets").join(safe)
}

/// The secret stored for `user` under service `rustudio`, if any. Raw
/// bytes, so Windows (which stores a password as UTF-16) fits twice as much.
#[cfg(all(not(test), unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(crate) fn load(user: &str) -> Result<Option<(Vec<u8>, StorageBackend)>> {
    let path = local_secret_path(user);
    load_with_fallback(
        || raw_entry(user).and_then(|e| e.get_secret()),
        |secret| raw_entry(user).and_then(|e| e.set_secret(secret)),
        || local_load_from(&path),
        || local_delete_at(&path),
    )
}

#[cfg(all(not(test), unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(crate) fn save(user: &str, secret: &[u8]) -> Result<StorageBackend> {
    let path = local_secret_path(user);
    save_with_fallback(
        secret,
        |s| raw_entry(user).and_then(|e| e.set_secret(s)),
        |s| local_save_to(&path, s),
        || local_delete_at(&path),
    )
}

#[cfg(all(not(test), unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(crate) fn delete(user: &str) -> Result<()> {
    let path = local_secret_path(user);
    delete_with_fallback(
        || raw_entry(user).and_then(|e| e.delete_credential()),
        || local_delete_at(&path),
    )
}

#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
pub(crate) fn load(user: &str) -> Result<Option<(Vec<u8>, StorageBackend)>> {
    match raw_entry(user).and_then(|e| e.get_secret()) {
        Ok(v) => Ok(Some((v, StorageBackend::Keyring))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(Error(keyring_error_detail(&e))),
    }
}

#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
pub(crate) fn save(user: &str, secret: &[u8]) -> Result<StorageBackend> {
    raw_entry(user)
        .and_then(|e| e.set_secret(secret))
        .map_err(|e| Error(keyring_error_detail(&e)))?;
    Ok(StorageBackend::Keyring)
}

#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
pub(crate) fn delete(user: &str) -> Result<()> {
    match raw_entry(user).and_then(|e| e.delete_credential()) {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(Error(keyring_error_detail(&e))),
    }
}

#[cfg(all(not(test), any(target_os = "ios", target_os = "android")))]
pub(crate) fn load(user: &str) -> Result<Option<(Vec<u8>, StorageBackend)>> {
    let p = mobile_secret_path(user);
    match std::fs::read(&p) {
        Ok(v) => Ok(Some((v, StorageBackend::Keyring))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(all(not(test), any(target_os = "ios", target_os = "android")))]
pub(crate) fn save(user: &str, secret: &[u8]) -> Result<StorageBackend> {
    use std::os::unix::fs::PermissionsExt;
    let p = mobile_secret_path(user);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&p, secret)?;
    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    Ok(StorageBackend::Keyring)
}

#[cfg(all(not(test), any(target_os = "ios", target_os = "android")))]
pub(crate) fn delete(user: &str) -> Result<()> {
    let p = mobile_secret_path(user);
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
thread_local! {
    /// Tests keep the entries in memory (per test thread) instead of the
    /// person's keyring.
    static MEMORY: std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>> =
        Default::default();
}

#[cfg(test)]
pub(crate) fn load(user: &str) -> Result<Option<(Vec<u8>, StorageBackend)>> {
    Ok(MEMORY.with(|m| m.borrow().get(user).cloned()).map(|v| (v, StorageBackend::Keyring)))
}

#[cfg(test)]
pub(crate) fn save(user: &str, secret: &[u8]) -> Result<StorageBackend> {
    MEMORY.with(|m| m.borrow_mut().insert(user.to_string(), secret.to_vec()));
    Ok(StorageBackend::Keyring)
}

#[cfg(test)]
pub(crate) fn delete(user: &str) -> Result<()> {
    MEMORY.with(|m| m.borrow_mut().remove(user));
    Ok(())
}

pub struct PublishKeyStore;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl PublishKeyStore {
    fn entry(user: &str) -> Result<keyring::Entry> {
        entry(user)
    }

    pub fn save(key: &str) -> Result<()> {
        Self::entry(API_KEY_USER)?.set_password(key.trim())?;
        Ok(())
    }

    /// The saved publishing key, if any.
    pub fn load() -> Result<Option<String>> {
        match Self::entry(API_KEY_USER)?.get_password() {
            Ok(s) => Ok(Some(s).filter(|k| !k.trim().is_empty())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn clear() -> Result<()> {
        match Self::entry(API_KEY_USER)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Deletes the OAuth tokens an older rustudio saved.
    pub fn forget_oauth_tokens() {
        if let Ok(e) = Self::entry(OLD_OAUTH_USER) {
            let _ = e.delete_credential();
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
impl PublishKeyStore {
    pub fn save(key: &str) -> Result<()> {
        let _ = save(API_KEY_USER, key.trim().as_bytes())?;
        Ok(())
    }

    /// The saved publishing key, if any.
    pub fn load() -> Result<Option<String>> {
        let Some((bytes, _)) = load(API_KEY_USER)? else {
            return Ok(None);
        };
        let s = String::from_utf8_lossy(&bytes).into_owned();
        Ok(Some(s).filter(|k| !k.trim().is_empty()))
    }

    pub fn clear() -> Result<()> {
        delete(API_KEY_USER)
    }

    /// Deletes the OAuth tokens an older rustudio saved.
    pub fn forget_oauth_tokens() {
        let _ = delete(OLD_OAUTH_USER);
    }
}

#[cfg(all(test, unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    fn temp_secret_path(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-store-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("secrets").join("roblox-cookie");
        (dir, path)
    }

    #[test]
    fn local_file_saves_with_strict_permissions_and_rejects_world_readable() {
        let (dir, path) = temp_secret_path("perms");
        assert!(local_load_from(&path).unwrap().is_none());

        local_save_to(&path, b"session-one").unwrap();
        let dir_mode = std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        assert_eq!(local_load_from(&path).unwrap().as_deref(), Some(b"session-one".as_slice()));

        // Atomic overwrite works.
        local_save_to(&path, b"session-two").unwrap();
        assert_eq!(local_load_from(&path).unwrap().as_deref(), Some(b"session-two".as_slice()));

        // Refuse file readable by other users.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(local_load_from(&path).is_err());

        local_delete_at(&path).unwrap();
        assert!(local_load_from(&path).unwrap().is_none());
        local_delete_at(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_handles_missing_keyring_migration_and_sign_out() {
        let (dir, path) = temp_secret_path("fallback");

        // 1. Keyring unavailable -> save falls back to local 0o600 file.
        let backend = save_with_fallback(
            b"cookie-1",
            |_| Err(keyring::Error::NoDefaultStore),
            |s| local_save_to(&path, s),
            || local_delete_at(&path),
        )
        .unwrap();
        assert_eq!(backend, StorageBackend::LocalFile);

        // 2. Keyring still unavailable -> load reads local file and reports LocalFile.
        let loaded = load_with_fallback(
            || Err(keyring::Error::NoDefaultStore),
            |_| Err(keyring::Error::NoDefaultStore),
            || local_load_from(&path),
            || local_delete_at(&path),
        )
        .unwrap();
        assert_eq!(loaded, Some((b"cookie-1".to_vec(), StorageBackend::LocalFile)));

        // 3. Keyring comes back online (empty -> NoEntry) -> load migrates local file into keyring and removes local file.
        let migrated: RefCell<Option<Vec<u8>>> = RefCell::new(None);
        let loaded = load_with_fallback(
            || Err(keyring::Error::NoEntry),
            |s| {
                *migrated.borrow_mut() = Some(s.to_vec());
                Ok(())
            },
            || local_load_from(&path),
            || local_delete_at(&path),
        )
        .unwrap();
        assert_eq!(loaded, Some((b"cookie-1".to_vec(), StorageBackend::Keyring)));
        assert_eq!(migrated.borrow().as_deref(), Some(b"cookie-1".as_slice()));
        assert!(!path.exists());

        // 4. Saving to keyring removes any stale local fallback copy.
        local_save_to(&path, b"stale-cookie").unwrap();
        let backend = save_with_fallback(
            b"fresh-cookie",
            |_| Ok(()),
            |s| local_save_to(&path, s),
            || local_delete_at(&path),
        )
        .unwrap();
        assert_eq!(backend, StorageBackend::Keyring);
        assert!(!path.exists());

        // 5. Delete clears local file even when keyring is unavailable.
        local_save_to(&path, b"cookie-2").unwrap();
        delete_with_fallback(
            || Err(keyring::Error::NoDefaultStore),
            || local_delete_at(&path),
        )
        .unwrap();
        assert!(!path.exists());

        // 6. Double failure (keyring + local file) reports both reasons.
        let err = save_with_fallback(
            b"cookie-3",
            |_| Err(keyring::Error::NoDefaultStore),
            |_| Err(Error::new("disk full")),
            || Ok(()),
        )
        .unwrap_err();
        assert!(err.0.contains("disk full"), "unexpected error: {}", err.0);

        // Path sanitization prevents traversal characters from escaping secrets/.
        let sanitized = local_secret_path("../roblox/cookie");
        assert_eq!(sanitized.file_name().and_then(|s| s.to_str()), Some("___roblox_cookie"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
