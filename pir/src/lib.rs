//! PiTether CLI logic (split from the binary so it is testable).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use pitether_protocol::sign::KeyPair;
use pitether_relay::store::{BridgeRecord, Store, UserRecord};

/// Default data dir for relay state (users, devices, allowlist, audit).
pub fn default_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("PITETHER_DATA_DIR") {
        return PathBuf::from(dir);
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("~/.local/share"))
        .join("pitether")
}

/// Default location of the bridge config consumed by the Pi extension.
pub fn default_bridge_config_path() -> PathBuf {
    if let Ok(p) = std::env::var("PITETHER_BRIDGE_CONFIG") {
        return PathBuf::from(p);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("~/.config"))
        .join("pitether")
        .join("bridge.json")
}

/// Options for `pir setup`.
#[derive(Debug, Clone, Default)]
pub struct SetupOptions {
    pub data_dir: Option<PathBuf>,
    pub bind: String,
    /// Explicit room name; `None` omits the field from bridge.json so the
    /// bridge derives a per-working-directory room (multi-instance support).
    pub room: Option<String>,
    /// Skip prompts (tests / automation). Password required with these.
    pub non_interactive: bool,
    pub username: Option<String>,
    pub password: Option<String>,
    /// Copy the bridge extension into ~/.pi/agent/extensions/pitether.
    pub install_bridge: bool,
    /// Path to the bridge/ source dir (defaults to <repo>/bridge relative
    /// to the executable, overridable).
    pub bridge_source: Option<PathBuf>,
    pub bridge_config_path: Option<PathBuf>,
}

/// What `pir setup` produced (for tests / display).
#[derive(Debug)]
pub struct SetupReport {
    pub data_dir: PathBuf,
    pub bridge_config_path: PathBuf,
    pub bridge_pubkey: String,
    pub installed_bridge_to: Option<PathBuf>,
    /// The room written into bridge.json, if one was pinned explicitly.
    pub room: Option<String>,
}

fn write_secret_file(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, contents)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// `pir setup`: create the data dir, user account, bridge identity, and
/// optionally install the Pi extension.
pub fn run_setup(opts: &SetupOptions) -> Result<SetupReport> {
    let data_dir = opts.data_dir.clone().unwrap_or_else(default_data_dir);
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    let store = Store::open(&data_dir).context("opening relay store")?;

    // ---- user account ----
    let username = match &opts.username {
        Some(u) if !u.is_empty() => u.clone(),
        _ if opts.non_interactive => bail!("--username is required with --non-interactive"),
        _ => {
            let input = rpassword::prompt_password("PiTether username: ")?;
            let input = input.trim().to_string();
            if input.is_empty() {
                bail!("username must not be empty");
            }
            input
        }
    };
    let password = match &opts.password {
        Some(p) if !p.is_empty() => p.clone(),
        _ if opts.non_interactive => bail!("--password is required with --non-interactive"),
        _ => {
            let p1 = rpassword::prompt_password("PiTether password: ")?;
            let p2 = rpassword::prompt_password("Repeat password: ")?;
            if p1 != p2 {
                bail!("passwords do not match");
            }
            if p1.is_empty() {
                bail!("password must not be empty");
            }
            p1
        }
    };
    let password_hash = pitether_protocol::password::hash(&password)?;
    store.add_user(UserRecord {
        username: username.clone(),
        password_hash,
    })?;

    // ---- bridge identity ----
    let signing = KeyPair::generate();
    let x25519 = pitether_protocol::sealed::X25519KeyPair::generate();
    store.add_bridge(BridgeRecord {
        pubkey: signing.public_b64(),
        x25519: Some(x25519.public_b64()),
        name: Some(hostname()),
        added_at: chrono::Utc::now().timestamp(),
    })?;

    // ---- bridge config for the extension ----
    let bridge_config_path = opts
        .bridge_config_path
        .clone()
        .unwrap_or_else(default_bridge_config_path);
    let relay_url = bridge_url_from_bind(&opts.bind);
    let room = opts.room.as_ref().filter(|r| !r.is_empty()).cloned();
    let mut config = serde_json::json!({
        "relay_url": relay_url,
        "ed25519_secret_b64": signing.secret_b64(),
        "x25519_secret_b64": x25519.secret_b64(),
    });
    if let Some(room) = &room {
        config["room"] = serde_json::Value::String(room.clone());
    }
    write_secret_file(&bridge_config_path, &serde_json::to_string_pretty(&config)?)
        .with_context(|| format!("writing bridge config {}", bridge_config_path.display()))?;

    // ---- optional extension install ----
    let installed_bridge_to = if opts.install_bridge {
        let source = opts
            .bridge_source
            .clone()
            .unwrap_or_else(default_bridge_source);
        // Pi loads extensions from ~/.pi/agent/extensions (NOT ~/.config/pi).
        let target = dirs::home_dir()
            .context("no home dir")?
            .join(".pi")
            .join("agent")
            .join("extensions")
            .join("pitether");
        install_bridge(&source, &target)?;
        Some(target)
    } else {
        None
    };

    Ok(SetupReport {
        data_dir,
        bridge_config_path,
        bridge_pubkey: signing.public_b64(),
        installed_bridge_to,
        room,
    })
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

/// Derive the ws:// URL clients + bridge should use from a bind address.
pub fn bridge_url_from_bind(bind: &str) -> String {
    let (host, port) = bind.rsplit_once(':').unwrap_or((bind, "80"));
    let host = match host {
        "0.0.0.0" | "[::]" | "::" | "*" => "localhost",
        h => h.trim_start_matches('[').trim_end_matches(']'),
    };
    format!("ws://{host}:{port}/ws")
}

/// Default bridge source dir: sibling of the running executable's repo, or
/// ./bridge relative to cwd.
fn default_bridge_source() -> PathBuf {
    PathBuf::from("bridge")
}

/// Copy (or symlink) the bridge extension into the Pi extensions dir.
pub fn install_bridge(source: &Path, target: &Path) -> Result<()> {
    if !source.join("package.json").exists() {
        bail!(
            "no bridge package.json at {} (pass --bridge-source or run from the repo)",
            source.display()
        );
    }
    if target.exists() {
        std::fs::remove_dir_all(target)?;
    }
    copy_dir_recursive(source, target)?;
    Ok(())
}

fn copy_dir_recursive(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy().to_string();
        if name_str == "node_modules" || name_str == "dist" || name_str.starts_with('.') {
            continue;
        }
        let dest = to.join(&name);
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

/// `pir devices list`
pub fn list_devices(data_dir: Option<&Path>) -> Result<Vec<pitether_relay::store::DeviceRecord>> {
    let dir = data_dir.map(PathBuf::from).unwrap_or_else(default_data_dir);
    let store = Store::open(&dir).with_context(|| format!("opening {}", dir.display()))?;
    Ok(store.devices()?)
}

/// `pir devices revoke <device_id>`
pub fn revoke_device(device_id: &str, data_dir: Option<&Path>) -> Result<bool> {
    let dir = data_dir.map(PathBuf::from).unwrap_or_else(default_data_dir);
    let store = Store::open(&dir)?;
    let found = store.revoke_device(device_id)?;
    if found {
        store.audit(pitether_relay::store::AuditEntry {
            ts: chrono::Utc::now().timestamp(),
            event: "device_revoked".into(),
            ip: None,
            user: None,
            device_id: Some(device_id.into()),
            room: None,
            detail: Some("pir cli".into()),
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_creates_account_keys_and_config() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("cfg").join("bridge.json");
        let report = run_setup(&SetupOptions {
            data_dir: Some(dir.path().join("data")),
            bind: "0.0.0.0:3075".into(),
            room: Some("default".into()),
            non_interactive: true,
            username: Some("kevin".into()),
            password: Some("s3cret!".into()),
            install_bridge: false,
            bridge_source: None,
            bridge_config_path: Some(config_path.clone()),
        })
        .unwrap();

        // user stored with argon2id hash
        let store = Store::open(dir.path().join("data")).unwrap();
        let user = store.find_user("kevin").unwrap().unwrap();
        assert!(user.password_hash.starts_with("$argon2id$"));
        assert!(pitether_protocol::password::verify("s3cret!", &user.password_hash).is_ok());

        // bridge allowlisted with both keys
        let bridge = store.find_bridge(&report.bridge_pubkey).unwrap().unwrap();
        assert!(bridge.x25519.is_some());

        // bridge config written, 0600, with secrets
        let body = std::fs::read_to_string(&config_path).unwrap();
        let cfg: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(cfg["ed25519_secret_b64"].as_str().unwrap().len() > 20);
        assert!(cfg["x25519_secret_b64"].as_str().unwrap().len() > 20);
        assert_eq!(cfg["relay_url"].as_str().unwrap(), "ws://localhost:3075/ws");
        assert_eq!(cfg["room"].as_str().unwrap(), "default");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&config_path)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn setup_requires_credentials_non_interactive() {
        let dir = tempfile::tempdir().unwrap();
        let err = run_setup(&SetupOptions {
            data_dir: Some(dir.path().to_path_buf()),
            bind: "127.0.0.1:3075".into(),
            room: None,
            non_interactive: true,
            username: None,
            password: None,
            install_bridge: false,
            bridge_source: None,
            bridge_config_path: Some(dir.path().join("bridge.json")),
        })
        .unwrap_err();
        assert!(err.to_string().contains("--username"));
    }

    #[test]
    fn setup_omits_room_when_not_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("bridge.json");
        let report = run_setup(&SetupOptions {
            data_dir: Some(dir.path().join("data")),
            bind: "0.0.0.0:3075".into(),
            room: None,
            non_interactive: true,
            username: Some("kevin".into()),
            password: Some("s3cret!".into()),
            install_bridge: false,
            bridge_source: None,
            bridge_config_path: Some(config_path.clone()),
        })
        .unwrap();
        assert!(report.room.is_none());
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        // No `room` field: the bridge derives one from cwd + hostname.
        assert!(cfg.get("room").is_none(), "got {cfg}");
    }

    #[test]
    fn devices_list_and_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.enroll_device("kevin", "dev-1").unwrap();
        store.enroll_device("kevin", "dev-2").unwrap();

        let devices = list_devices(Some(dir.path())).unwrap();
        assert_eq!(devices.len(), 2);
        assert!(devices.iter().all(|d| !d.revoked));

        assert!(revoke_device("dev-1", Some(dir.path())).unwrap());
        assert!(!revoke_device("nope", Some(dir.path())).unwrap());

        let devices = list_devices(Some(dir.path())).unwrap();
        let d1 = devices.iter().find(|d| d.device_id == "dev-1").unwrap();
        assert!(d1.revoked);
        // audit logged
        let audit = std::fs::read_to_string(dir.path().join("audit.jsonl")).unwrap();
        assert!(audit.contains("device_revoked"));
    }

    #[test]
    fn relay_url_mapping() {
        // (function kept simple; adjust if bridge_url_from_bind changes)
        let url = bridge_url_from_bind("0.0.0.0:3075");
        assert!(url.starts_with("ws://localhost"), "got {url}");
        assert!(url.ends_with("/ws"), "got {url}");
        let url = bridge_url_from_bind("192.168.74.1:3075");
        assert_eq!(url, "ws://192.168.74.1:3075/ws");
    }
}
