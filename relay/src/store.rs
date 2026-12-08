//! JSON persistence in the relay data dir: users, device tokens, bridge
//! allowlist, and an append-only audit log.
//!
//! The data dir lives on the relay host and is shared with the `pir` CLI
//! (documented assumption: CLI and relay run on the same host). Files are
//! 0600. Tokens are stored in the clear here — the data dir is the trust
//! root, same as SSH host keys.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use pitether_protocol::Result;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UserRecord {
    pub username: String,
    /// Argon2id PHC hash.
    pub password_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceRecord {
    pub device_id: String,
    pub user: String,
    /// Opaque bearer token issued at first login of this device.
    pub token: String,
    pub created_at: i64,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BridgeRecord {
    /// Base64 Ed25519 public key (challenge-response identity).
    pub pubkey: String,
    /// Base64 X25519 public key for E2EE (optional; v1 bridges omit it).
    #[serde(default)]
    pub x25519: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub added_at: i64,
}

/// One audit line. Never contains message bodies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub ts: i64,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn write_json(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let body = serde_json::to_string_pretty(value)?;
    fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path, default: T) -> Result<T> {
    match fs::read_to_string(path) {
        Ok(body) => Ok(serde_json::from_str(&body)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default),
        Err(e) => Err(e.into()),
    }
}

/// File-backed store for the relay's persistent state.
#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open(dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn users_path(&self) -> PathBuf {
        self.dir.join("users.json")
    }
    fn devices_path(&self) -> PathBuf {
        self.dir.join("devices.json")
    }
    fn bridges_path(&self) -> PathBuf {
        self.dir.join("bridges.json")
    }
    fn audit_path(&self) -> PathBuf {
        self.dir.join("audit.jsonl")
    }

    // ---- users ----

    pub fn users(&self) -> Result<Vec<UserRecord>> {
        read_json(&self.users_path(), Vec::new())
    }

    pub fn save_users(&self, users: &[UserRecord]) -> Result<()> {
        write_json(&self.users_path(), users)
    }

    pub fn find_user(&self, username: &str) -> Result<Option<UserRecord>> {
        Ok(self.users()?.into_iter().find(|u| u.username == username))
    }

    pub fn add_user(&self, record: UserRecord) -> Result<()> {
        let mut users = self.users()?;
        users.retain(|u| u.username != record.username);
        users.push(record);
        self.save_users(&users)
    }

    // ---- devices ----

    pub fn devices(&self) -> Result<Vec<DeviceRecord>> {
        read_json(&self.devices_path(), Vec::new())
    }

    pub fn save_devices(&self, devices: &[DeviceRecord]) -> Result<()> {
        write_json(&self.devices_path(), devices)
    }

    /// Find a non-revoked device by token.
    pub fn find_device_by_token(&self, token: &str) -> Result<Option<DeviceRecord>> {
        Ok(self
            .devices()?
            .into_iter()
            .find(|d| d.token == token && !d.revoked))
    }

    /// Find a device record by (device_id) regardless of revocation.
    pub fn find_device(&self, device_id: &str) -> Result<Option<DeviceRecord>> {
        Ok(self
            .devices()?
            .into_iter()
            .find(|d| d.device_id == device_id))
    }

    /// Enroll a new device (or re-issue for an existing id owned by `user`).
    /// Returns the record to hand to the client.
    pub fn enroll_device(&self, user: &str, device_id: &str) -> Result<DeviceRecord> {
        let mut devices = self.devices()?;
        if let Some(pos) = devices
            .iter()
            .position(|d| d.device_id == device_id && d.user == user)
        {
            devices[pos].revoked = false;
            let record = devices[pos].clone();
            self.save_devices(&devices)?;
            return Ok(record);
        }
        let record = DeviceRecord {
            device_id: device_id.to_string(),
            user: user.to_string(),
            token: random_token(),
            created_at: now_secs(),
            revoked: false,
        };
        devices.push(record.clone());
        self.save_devices(&devices)?;
        Ok(record)
    }

    /// Revoke a device by id. Returns true if a record was revoked.
    pub fn revoke_device(&self, device_id: &str) -> Result<bool> {
        let mut devices = self.devices()?;
        let mut found = false;
        for d in devices.iter_mut() {
            if d.device_id == device_id {
                d.revoked = true;
                found = true;
            }
        }
        if found {
            self.save_devices(&devices)?;
        }
        Ok(found)
    }

    // ---- bridges ----

    pub fn bridges(&self) -> Result<Vec<BridgeRecord>> {
        read_json(&self.bridges_path(), Vec::new())
    }

    pub fn save_bridges(&self, bridges: &[BridgeRecord]) -> Result<()> {
        write_json(&self.bridges_path(), bridges)
    }

    pub fn find_bridge(&self, pubkey: &str) -> Result<Option<BridgeRecord>> {
        Ok(self.bridges()?.into_iter().find(|b| b.pubkey == pubkey))
    }

    pub fn add_bridge(&self, record: BridgeRecord) -> Result<()> {
        let mut bridges = self.bridges()?;
        bridges.retain(|b| b.pubkey != record.pubkey);
        bridges.push(record);
        self.save_bridges(&bridges)
    }

    // ---- audit ----

    pub fn audit(&self, entry: AuditEntry) {
        let path = self.audit_path();
        let line = match serde_json::to_string(&entry) {
            Ok(l) => l,
            Err(_) => return,
        };
        use std::io::Write;
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }

    // ---- index lookups ----

    /// device_id -> token index for fast auth (rebuilt per call is fine at
    /// this scale, but keep a helper for the CLI/tests).
    pub fn token_index(&self) -> Result<HashMap<String, String>> {
        Ok(self
            .devices()?
            .into_iter()
            .filter(|d| !d.revoked)
            .map(|d| (d.device_id, d.token))
            .collect())
    }
}

/// 32 random bytes, base64.
pub fn random_token() -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use rand::RngCore;
    let mut buf = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Store::open(dir.path()).unwrap(), dir)
    }

    #[test]
    fn user_roundtrip() {
        let (store, _dir) = tmp_store();
        store
            .add_user(UserRecord {
                username: "kevin".into(),
                password_hash: "$argon2id$xxx".into(),
            })
            .unwrap();
        let u = store.find_user("kevin").unwrap().unwrap();
        assert_eq!(u.username, "kevin");
        assert!(store.find_user("nobody").unwrap().is_none());
    }

    #[test]
    fn device_enroll_and_revoke() {
        let (store, _dir) = tmp_store();
        let d = store.enroll_device("kevin", "dev-1").unwrap();
        assert!(!d.revoked);
        assert!(store.find_device_by_token(&d.token).unwrap().is_some());
        assert!(store.revoke_device("dev-1").unwrap());
        assert!(store.find_device_by_token(&d.token).unwrap().is_none());
        // re-enroll un-revokes
        let d2 = store.enroll_device("kevin", "dev-1").unwrap();
        assert!(!d2.revoked);
        assert_eq!(d2.token, d.token);
    }

    #[test]
    fn bridge_allowlist() {
        let (store, _dir) = tmp_store();
        store
            .add_bridge(BridgeRecord {
                pubkey: "pk1".into(),
                x25519: Some("xk1".into()),
                name: Some("server02".into()),
                added_at: now_secs(),
            })
            .unwrap();
        assert!(store.find_bridge("pk1").unwrap().is_some());
        assert!(store.find_bridge("pk2").unwrap().is_none());
    }
}
