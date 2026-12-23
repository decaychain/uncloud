//! Cross-platform credential storage for the desktop app.
//!
//! Tries the OS keyring first (Secret Service on Linux, Keychain on macOS,
//! Credential Manager on Windows). When the keyring is unavailable —
//! headless Linux, locked container, no Secret Service running — falls back
//! to an AES-GCM-encrypted file in the app data dir, using a key embedded
//! at build time (see `build.rs`). The fallback is weak security by design:
//! it stops casual file inspection but anyone who can run our binary can
//! extract the key.
//!
//! What is stored is a credential the server issued for this device. The
//! password is kept only for servers that do not issue one.

use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use uncloud_client::{CredentialStore, DeviceCredential};

include!(concat!(env!("OUT_DIR"), "/fallback_key.rs"));

/// Service name used in the OS keyring. Dev builds use a different name so
/// they never collide with a release install on the same machine.
fn service_name() -> &'static str {
    if cfg!(debug_assertions) {
        "uncloud-dev"
    } else {
        "uncloud"
    }
}

/// Store the password for `(server_url, username)`. Tries keyring first,
/// falls back to the encrypted file on error.
pub fn store_password(
    fallback_dir: &Path,
    server_url: &str,
    username: &str,
    password: &str,
) -> Result<(), String> {
    store_secret(fallback_dir, &account_key(server_url, username), password)
}

fn store_secret(fallback_dir: &Path, account: &str, secret: &str) -> Result<(), String> {
    if let Err(e) = keyring_set(account, secret) {
        tracing::warn!("Keyring unavailable, using encrypted file fallback: {e}");
        write_fallback_file(fallback_dir, account, secret)?;
    } else {
        // Best-effort: scrub any stale fallback file so the keyring is the
        // single source of truth from now on.
        let _ = std::fs::remove_file(fallback_path(fallback_dir, account));
    }
    Ok(())
}

/// Load the password for `(server_url, username)`. Tries keyring first,
/// then the encrypted file fallback.
///
/// `Err` means the keyring could not be asked and there is no fallback
/// file, so a password may well be stored: at session start the keyring
/// service can come up after the app does. `Ok(None)` means the keyring
/// answered and neither place holds one.
fn load_password(
    fallback_dir: &Path,
    server_url: &str,
    username: &str,
) -> Result<Option<String>, String> {
    let account = account_key(server_url, username);
    match keyring_get(&account) {
        Ok(Some(pw)) => Ok(Some(pw)),
        Ok(None) => Ok(read_fallback_file(fallback_dir, &account).ok()),
        Err(e) => match read_fallback_file(fallback_dir, &account) {
            Ok(pw) => Ok(Some(pw)),
            Err(_) => Err(e),
        },
    }
}

/// Remove the password from both keyring and fallback file. Idempotent —
/// errors are swallowed.
fn delete_password(fallback_dir: &Path, server_url: &str, username: &str) {
    delete_secret(fallback_dir, &account_key(server_url, username));
}

fn delete_secret(fallback_dir: &Path, account: &str) {
    let _ = keyring_delete(account);
    let _ = std::fs::remove_file(fallback_path(fallback_dir, account));
}

fn account_key(server_url: &str, username: &str) -> String {
    format!("{server_url}::{username}")
}

/// A device credential with its age. The refresh token changes over time, so
/// when the keyring was down for one save, it and the fallback file disagree
/// and only the newer one works.
#[derive(Serialize, Deserialize)]
struct SavedCredential {
    saved_at: i64,
    #[serde(flatten)]
    credential: DeviceCredential,
}

/// The stored secrets of one account.
pub struct AccountSecrets {
    pub dir: PathBuf,
    pub server_url: String,
    pub username: String,
}

impl AccountSecrets {
    fn credential_account(&self) -> String {
        format!("{}::device", account_key(&self.server_url, &self.username))
    }
}

fn newest(candidates: impl IntoIterator<Item = String>) -> Option<DeviceCredential> {
    candidates
        .into_iter()
        .filter_map(|json| serde_json::from_str::<SavedCredential>(&json).ok())
        .max_by_key(|saved| saved.saved_at)
        .map(|saved| saved.credential)
}

impl CredentialStore for AccountSecrets {
    fn credential(&self) -> Result<Option<DeviceCredential>, String> {
        let account = self.credential_account();
        let file = read_fallback_file(&self.dir, &account).ok();
        match keyring_get(&account) {
            Ok(keyring) => Ok(newest(keyring.into_iter().chain(file))),
            Err(e) => newest(file).map(Some).ok_or(e),
        }
    }

    fn save_credential(&self, credential: &DeviceCredential) -> Result<(), String> {
        let json = serde_json::to_string(&SavedCredential {
            saved_at: chrono::Utc::now().timestamp_millis(),
            credential: credential.clone(),
        })
        .map_err(|e| e.to_string())?;
        store_secret(&self.dir, &self.credential_account(), &json)
    }

    fn forget_credential(&self) {
        delete_secret(&self.dir, &self.credential_account());
    }

    fn password(&self) -> Result<Option<String>, String> {
        load_password(&self.dir, &self.server_url, &self.username)
    }

    fn forget_password(&self) {
        delete_password(&self.dir, &self.server_url, &self.username);
    }
}

// ── Keyring ──────────────────────────────────────────────────────────────────

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn keyring_set(account: &str, password: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(service_name(), account).map_err(|e| e.to_string())?;
    entry.set_password(password).map_err(|e| e.to_string())
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn keyring_get(account: &str) -> Result<Option<String>, String> {
    let entry = keyring::Entry::new(service_name(), account).map_err(|e| e.to_string())?;
    match entry.get_password() {
        Ok(pw) => Ok(Some(pw)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn keyring_delete(account: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(service_name(), account).map_err(|e| e.to_string())?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn keyring_set(_account: &str, _password: &str) -> Result<(), String> {
    Err("keyring not supported on this platform".to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn keyring_get(_account: &str) -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn keyring_delete(_account: &str) -> Result<(), String> {
    Ok(())
}

// ── Encrypted file fallback ──────────────────────────────────────────────────

/// Filename for the per-installation AES-256 key. Sits alongside the
/// encrypted credential blobs in the same secrets dir.
const FALLBACK_KEY_FILE: &str = "fallback.key";

/// Resolve the AES-256 key the encrypted-fallback files are written
/// with. Per-installation, persisted on first need, stable across
/// upgrades — without that, every release would invalidate user
/// credentials and force re-auth.
///
/// Resolution order:
///   1. If `<secrets_dir>/fallback.key` exists, read it. (Steady state.)
///   2. Else if a build-time key was embedded (`FALLBACK_KEY_PROVIDED`),
///      seed the file with that. This keeps existing GitHub-RPM installs
///      decryptable on upgrade — they have credentials encrypted with
///      the embedded key, so the file is initialized to that same value
///      and decryption keeps working.
///   3. Else (e.g. COPR build with no embedded key), generate fresh
///      32 random bytes and persist them.
///
/// On Unix the file is mode 0600; the encrypted blobs sit in the same
/// directory anyway, so an attacker with read access to one already has
/// the other — the key file's protection is the user's home perms, not
/// the file mode itself.
fn resolve_fallback_key(dir: &Path) -> Result<[u8; 32], String> {
    let path = dir.join(FALLBACK_KEY_FILE);

    if let Ok(bytes) = std::fs::read(&path) {
        if bytes.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&bytes);
            return Ok(out);
        }
        // Corrupted/truncated key file — fall through and overwrite.
    }

    let key = if FALLBACK_KEY_PROVIDED {
        FALLBACK_KEY
    } else {
        let mut k = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut k);
        k
    };

    std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {dir:?}: {e}"))?;
    std::fs::write(&path, key).map_err(|e| format!("write key {path:?}: {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }

    Ok(key)
}

fn fallback_path(dir: &Path, account: &str) -> PathBuf {
    // Hash the account into a short filename to avoid awkward characters
    // (`::`, `/`, `?`) on disk.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    use std::hash::{Hash, Hasher};
    account.hash(&mut hasher);
    dir.join(format!("cred-{:016x}.bin", hasher.finish()))
}

fn write_fallback_file(dir: &Path, account: &str, password: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {dir:?}: {e}"))?;

    let key = resolve_fallback_key(dir)?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| format!("invalid key length: {e}"))?;
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, password.as_bytes())
        .map_err(|e| format!("encrypt: {e}"))?;

    // File layout: base64( 12-byte nonce || ciphertext+tag ).
    let mut blob = Vec::with_capacity(12 + ciphertext.len());
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&ciphertext);
    let encoded = B64.encode(&blob);

    // Renamed into place so that a crash cannot leave a truncated credential.
    let path = fallback_path(dir, account);
    let partial = path.with_extension("tmp");
    std::fs::write(&partial, encoded).map_err(|e| format!("write: {e}"))?;
    std::fs::rename(&partial, &path).map_err(|e| format!("rename: {e}"))
}

fn read_fallback_file(dir: &Path, account: &str) -> Result<String, String> {
    let path = fallback_path(dir, account);
    let encoded = std::fs::read_to_string(&path).map_err(|e| format!("read {path:?}: {e}"))?;
    let blob = B64
        .decode(encoded.trim())
        .map_err(|e| format!("base64: {e}"))?;
    if blob.len() < 12 + 16 {
        return Err("ciphertext too short".to_string());
    }
    let (nonce_bytes, ciphertext) = blob.split_at(12);
    let key = resolve_fallback_key(dir)?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| format!("invalid key length: {e}"))?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
        .map_err(|e| format!("decrypt (wrong key or tampered file): {e}"))?;
    String::from_utf8(plaintext).map_err(|e| format!("utf-8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(saved_at: i64, session: &str) -> String {
        serde_json::to_string(&SavedCredential {
            saved_at,
            credential: DeviceCredential {
                session_token: session.to_string(),
                refresh_token: "r".to_string(),
            },
        })
        .unwrap()
    }

    #[test]
    fn the_newest_credential_wins() {
        let pick = |list: &[String]| newest(list.to_vec()).map(|c| c.session_token);
        assert_eq!(pick(&[saved(1, "old"), saved(2, "new")]).unwrap(), "new");
        assert_eq!(pick(&[saved(2, "new"), saved(1, "old")]).unwrap(), "new");
        assert_eq!(pick(&["garbage".into(), saved(1, "ok")]).unwrap(), "ok");
        assert_eq!(pick(&["garbage".into()]), None);
    }
}
