//! Oobkey same-account LAN reconnect ("senseless") using the cached session key.
//!
//! Protocol recovered from the official daemon (O+Connect 17.100.15) and verified
//! against captured traffic:
//!
//! ```text
//! SCP Hello -> Sync (key_type = 2)
//! msg_type 5  {"op":0,"ver":[512]}                  ClientVersion
//! msg_type 6  {"ver":512,"op":1}                    ServerVersion
//! msg_type 6  op 200 ClientHello  (id/salt 32B b64)
//! msg_type 6  op 201 ServerHello  (id/salt/ets)
//! msg_type 6  op 204 ClientHandshakeFinished (ets)
//! msg_type 7  12 random bytes                       SCP AES-GCM nonce
//! ```
//!
//! With a cached session key the key-exchange messages (op 202/203) are skipped.
//! The `ets` value is AES-256-GCM(key = session key, nonce = sha256(csalt||ssalt)[..12],
//! plaintext = big-endian timestamp). The server's ets decrypts to
//! `client_ts + 1h`; our finished ets encrypts `client_ts + 2h`.
//!
//! After the handshake both sides rotate:
//! `next = HKDF-SHA256(ikm = old key, salt = csalt||ssalt, info = ssalt||csalt)`.

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// One-hour step added for each `ets` field in the handshake.
pub const ETS_STEP_MS: u64 = 3_600_000;
/// Official daemon's session-key database (world-readable/writable on macOS).
const OFFICIAL_NDSF_DB: &str = "/Library/Application Support/O+Connect/ndsf.db";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct SessionStore {
    pub peer_key_id: String,
    pub sso_id: String,
    pub session_key_b64: String,
}

pub fn store_path() -> PathBuf {
    crate::net_utils::config_dir()
        .join("oppo-connect")
        .join("oobkey-session.json")
}

impl SessionStore {
    /// Loads the cached session key from our own data file, or bootstraps it
    /// once from the official daemon's `ndsf.db` (only `session_key` table).
    pub fn load_or_import() -> io::Result<Self> {
        let path = store_path();
        let local_error = match Self::load_from(&path) {
            Ok(store) => return Ok(store),
            Err(error) => error,
        };
        let store = Self::import_from_official().map_err(|import_error| {
            io::Error::new(
                local_error.kind(),
                format!(
                    "cached session invalid ({local_error}); official import failed ({import_error})"
                ),
            )
        })?;
        store.save_to(&path)?;
        Ok(store)
    }

    fn load_from(path: &Path) -> io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let store: Self = serde_json::from_str(&text)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        store.key_bytes()?;
        Ok(store)
    }

    pub(crate) fn import_from_official() -> io::Result<Self> {
        let output = std::process::Command::new("/usr/bin/sqlite3")
            .args([
                "-readonly",
                OFFICIAL_NDSF_DB,
                "SELECT session_id || '|' || session_key FROM session_key ORDER BY rowid DESC LIMIT 1;",
            ])
            .output()
            .map_err(|e| {
                io::Error::new(io::ErrorKind::NotFound, format!("sqlite3 unavailable: {e}"))
            })?;
        if !output.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no cached Oobkey session in {OFFICIAL_NDSF_DB}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.lines().next().unwrap_or("").trim();
        let (session_id, key) = line.split_once('|').ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "ndsf.db session_key row malformed",
            )
        })?;
        let (peer_key_id, sso_id) = session_id.rsplit_once('-').ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "ndsf.db session_id malformed")
        })?;
        let store = Self {
            peer_key_id: peer_key_id.trim().to_string(),
            sso_id: sso_id.trim().to_string(),
            session_key_b64: key.trim().to_string(),
        };
        store.key_bytes()?;
        Ok(store)
    }

    fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
        }
        let json =
            serde_json::to_vec(self).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), nonce));
        let result = (|| {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp)?;
            file.write_all(&json)?;
            file.sync_all()?;
            #[cfg(windows)]
            if path.exists() {
                std::fs::remove_file(path)?;
            }
            std::fs::rename(&tmp, path)?;
            #[cfg(unix)]
            if let Some(dir) = path.parent() {
                std::fs::File::open(dir)?.sync_all()?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    pub fn key_bytes(&self) -> io::Result<[u8; 32]> {
        let raw = STANDARD
            .decode(self.session_key_b64.trim())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if raw.len() != 32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("session key must be 32 bytes, got {}", raw.len()),
            ));
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&raw);
        Ok(key)
    }

    /// Derives and persists the session key for the next handshake.
    pub fn rotate_and_save(
        &mut self,
        client_salt_b64: &str,
        server_salt_b64: &str,
    ) -> io::Result<()> {
        let next = derive_next_session_key(&self.key_bytes()?, client_salt_b64, server_salt_b64)?;
        self.session_key_b64 = STANDARD.encode(next);
        self.save_to(&store_path())?;
        self.sync_official_db();
        Ok(())
    }

    /// Best-effort mirror into the official daemon's `session_key` table so the
    /// two clients keep the same rotating key. The SQL is piped on stdin so the
    /// secret never appears in argv.
    fn sync_official_db(&self) {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        if !Path::new(OFFICIAL_NDSF_DB).exists() {
            return;
        }
        let session_id = format!("{}-{}", self.peer_key_id, self.sso_id);
        // The directory holding ndsf.db is root-owned and not writable, so a
        // normal rollback journal cannot be created there; journal_mode=MEMORY
        // keeps the journal in memory and only writes the (world-writable) db.
        let sql = format!(
            "PRAGMA busy_timeout=2000; PRAGMA journal_mode=MEMORY; UPDATE session_key SET session_key='{}' WHERE session_id='{}'; SELECT changes();",
            self.session_key_b64.replace("'", "''"),
            session_id.replace("'", "''")
        );
        let Ok(mut child) = Command::new("/usr/bin/sqlite3")
            .arg("-cmd")
            .arg(".timeout 2000")
            .arg(OFFICIAL_NDSF_DB)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(sql.as_bytes());
        }
        if let Ok(output) = child.wait_with_output() {
            if !output.status.success() {
                tracing::warn!(
                    "oobkey: official ndsf.db sync failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            } else {
                let changes = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                if changes != "1" {
                    tracing::warn!("oobkey: official ndsf.db sync matched {} rows", changes);
                }
            }
        }
    }
}

/// `HKDF-SHA256(ikm = old key, salt = csalt||ssalt, info = ssalt||csalt)`
pub fn derive_next_session_key(
    old_key: &[u8; 32],
    client_salt_b64: &str,
    server_salt_b64: &str,
) -> io::Result<[u8; 32]> {
    let mut salt = Vec::with_capacity(client_salt_b64.len() + server_salt_b64.len());
    salt.extend_from_slice(client_salt_b64.as_bytes());
    salt.extend_from_slice(server_salt_b64.as_bytes());
    let mut info = Vec::with_capacity(salt.len());
    info.extend_from_slice(server_salt_b64.as_bytes());
    info.extend_from_slice(client_salt_b64.as_bytes());
    let mut next = [0u8; 32];
    Hkdf::<Sha256>::new(Some(&salt), old_key)
        .expand(&info, &mut next)
        .map_err(|_| io::Error::other("hkdf expand failed"))?;
    Ok(next)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Generates the random salt and the account proof `id` required by the
/// phone's V2ClientHello check: `id = base64(sha256(sso_id || salt_bytes))`.
pub fn new_client_salt_and_id(sso_id: &str) -> io::Result<(String, String)> {
    let mut salt = [0u8; 32];
    getrandom::fill(&mut salt).map_err(io::Error::other)?;
    let mut hasher = Sha256::new();
    hasher.update(sso_id.as_bytes());
    hasher.update(salt);
    Ok((STANDARD.encode(salt), STANDARD.encode(hasher.finalize())))
}

/// `sha256(client_salt_b64 || server_salt_b64)[..12]`
pub fn ets_nonce(client_salt_b64: &str, server_salt_b64: &str) -> [u8; 12] {
    let mut hasher = Sha256::new();
    hasher.update(client_salt_b64.as_bytes());
    hasher.update(server_salt_b64.as_bytes());
    let digest = hasher.finalize();
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&digest[..12]);
    nonce
}

pub fn ets_encrypt(key: &[u8; 32], nonce: &[u8; 12], ts_ms: u64) -> io::Result<String> {
    let cipher = Aes256Gcm::new(key.into());
    let ciphertext = cipher
        .encrypt(&Nonce::from(*nonce), ts_ms.to_be_bytes().as_ref())
        .map_err(|_| io::Error::other("ets encrypt failed"))?;
    Ok(STANDARD.encode(ciphertext))
}

pub fn ets_decrypt(key: &[u8; 32], nonce: &[u8; 12], ets_b64: &str) -> io::Result<u64> {
    let ciphertext = STANDARD
        .decode(ets_b64.trim())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let cipher = Aes256Gcm::new(key.into());
    let plaintext = cipher
        .decrypt(&Nonce::from(*nonce), ciphertext.as_ref())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ets authentication failed"))?;
    if plaintext.len() != 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ets plaintext must be 8 bytes",
        ));
    }
    Ok(u64::from_be_bytes(plaintext[..8].try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_id_is_sha256_of_sso_id_and_salt() {
        let (salt_b64, id_b64) = new_client_salt_and_id("1234567890").unwrap();
        let salt = STANDARD.decode(salt_b64).unwrap();
        let mut expected = Sha256::new();
        expected.update(b"1234567890");
        expected.update(&salt);
        assert_eq!(id_b64, STANDARD.encode(expected.finalize()));
        assert_eq!(STANDARD.decode(&id_b64).unwrap().len(), 32);
        // Changing the sso id changes the proof for the same salt.
        let mut other = Sha256::new();
        other.update(b"999");
        other.update(&salt);
        assert_ne!(id_b64, STANDARD.encode(other.finalize()));
    }

    #[test]
    fn ets_round_trip_and_rejects_wrong_key() {
        let key = [7u8; 32];
        let nonce = ets_nonce("AAAA", "BBBB");
        let ts = 1_798_293_534_521u64;
        let ets = ets_encrypt(&key, &nonce, ts).unwrap();
        assert_eq!(STANDARD.decode(&ets).unwrap().len(), 24);
        assert_eq!(ets_decrypt(&key, &nonce, &ets).unwrap(), ts);
        assert!(ets_decrypt(&[8u8; 32], &nonce, &ets).is_err());
        assert_ne!(ets_nonce("AAAA", "BBBB"), ets_nonce("BBBB", "AAAA"));
    }

    #[test]
    fn rotation_uses_salt_and_reversed_info() {
        let old = [3u8; 32];
        let next = derive_next_session_key(&old, "csalt", "ssalt").unwrap();
        // Manual HKDF over salt = csalt||ssalt, info = ssalt||csalt.
        let mut expected = [0u8; 32];
        Hkdf::<Sha256>::new(Some(b"csaltssalt"), &old)
            .expand(b"ssaltcsalt", &mut expected)
            .unwrap();
        assert_eq!(next, expected);
        // Argument order matters.
        assert_ne!(
            next,
            derive_next_session_key(&old, "ssalt", "csalt").unwrap()
        );
    }
}
