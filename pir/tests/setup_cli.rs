//! CLI-level test for `pir setup --install-bridge --non-interactive`.
//!
//! Regression guard: the extension must land in `$HOME/.pi/agent/extensions/`
//! (where Pi loads extensions from), NOT `$HOME/.config/pi/...` — the latter
//! bug made `--install-bridge` a silent no-op for real Pi installs.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

/// The tests below pin $HOME for the `pir` child process; the default test
/// harness runs tests in parallel threads, so serialize them (otherwise one
/// test's HOME rewrite races the other's assertions).
fn home_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn write_fake_bridge_source(dir: &Path) -> PathBuf {
    let src = dir.join("bridge-src");
    std::fs::create_dir_all(src.join("src")).unwrap();
    std::fs::write(
        src.join("package.json"),
        r#"{"name":"pitether-bridge","version":"0.0.0"}"#,
    )
    .unwrap();
    std::fs::write(src.join("src").join("index.ts"), "// fake extension\n").unwrap();
    src
}

#[test]
fn setup_install_bridge_lands_in_pi_extensions_dir() {
    let _guard = home_lock().lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let source = write_fake_bridge_source(dir.path());

    // dirs::home_dir() honours $HOME on Unix. This test file runs in its own
    // process (separate integration-test binary), so pinning HOME here cannot
    // race with other tests.
    // SAFETY: single-threaded test binary; no other thread reads HOME.
    unsafe { std::env::set_var("HOME", &home) };

    let out = Command::new(env!("CARGO_BIN_EXE_pir"))
        .args([
            "setup",
            "--non-interactive",
            "--username",
            "kevin",
            "--password",
            "s3cret!",
            "--data-dir",
            dir.path().join("data").to_str().unwrap(),
            "--bridge-config",
            dir.path().join("bridge.json").to_str().unwrap(),
            "--install-bridge",
            "--bridge-source",
            source.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run pir");
    assert!(
        out.status.success(),
        "pir setup failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("bridge installed:"), "got: {stdout}");

    // The extension is in the directory Pi actually loads from...
    let target = home
        .join(".pi")
        .join("agent")
        .join("extensions")
        .join("pitether");
    assert!(
        target.join("package.json").exists(),
        "missing {}",
        target.display()
    );
    assert!(target.join("src").join("index.ts").exists());

    // ...and NOT in the old buggy location.
    assert!(!home.join(".config").join("pi").exists());

    // Config written with the derived relay URL, and the user is usable.
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("bridge.json")).unwrap())
            .unwrap();
    assert_eq!(cfg["relay_url"].as_str().unwrap(), "ws://localhost:3075/ws");
    assert!(cfg["ed25519_secret_b64"].as_str().unwrap().len() > 20);
    assert!(dir.path().join("data").join("users.json").exists());
}

#[test]
fn setup_install_bridge_rejects_missing_source() {
    let _guard = home_lock().lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: single-threaded test binary; no other thread reads HOME.
    unsafe { std::env::set_var("HOME", dir.path().join("home")) };

    let out = Command::new(env!("CARGO_BIN_EXE_pir"))
        .args([
            "setup",
            "--non-interactive",
            "--username",
            "kevin",
            "--password",
            "s3cret!",
            "--data-dir",
            dir.path().join("data").to_str().unwrap(),
            "--bridge-config",
            dir.path().join("bridge.json").to_str().unwrap(),
            "--install-bridge",
            "--bridge-source",
            dir.path().join("nope").to_str().unwrap(),
        ])
        .output()
        .expect("failed to run pir");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("package.json"), "got: {stderr}");
}
