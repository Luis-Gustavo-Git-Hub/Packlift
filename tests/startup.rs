#![cfg(feature = "gui")]

use sha2::{Digest, Sha256};
use std::{
    fs,
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn starts_and_keeps_a_store_window_open_offline() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let home = std::env::temp_dir().join(format!("packlift-startup-{}", std::process::id()));
    let data = home.join("data");
    fs::create_dir_all(data.join("flatapk")).unwrap();
    fs::write(
        data.join("flatapk/updates.json"),
        r#"{"interval_days":0,"flatpak_interval_days":0,"system_interval_days":0}"#,
    )
    .unwrap();
    // Exercise the previous release's cached page during the upgrade.
    let cache = data.join("flatapk/store-cache");
    fs::create_dir_all(&cache).unwrap();
    let key = Sha256::digest(b"https://flathub.org/api/v2/collection/trending?page=1&per_page=24&");
    fs::write(
        cache.join(format!("{key:x}")),
        br#"{"hits":[{"app_id":"org.example.Editor","name":"Editor"}]}"#,
    )
    .unwrap();
    // No real package managers, network clients or user settings in this test.
    let mut child = Command::new(env!("CARGO_BIN_EXE_packlift"))
        .env("HOME", &home)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("PATH", &home)
        .env("GDK_BACKEND", "x11")
        .env("GSK_RENDERER", "cairo")
        .env("LANGUAGE", "C")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .spawn()
        .unwrap();
    let start = Instant::now();
    let mut visible = false;
    while start.elapsed() < Duration::from_secs(10) {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("Packlift exited during startup: {status}");
        }
        let windows = Command::new("xwininfo")
            .args(["-root", "-tree"])
            .output()
            .unwrap();
        if String::from_utf8_lossy(&windows.stdout).contains("\"Store\"") {
            visible = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(2));
    let exited = child.try_wait().unwrap();
    let _ = child.kill();
    let _ = child.wait();
    fs::remove_dir_all(home).unwrap();
    assert!(visible, "Store did not appear");
    assert!(
        exited.is_none(),
        "Packlift exited after mapping the store: {exited:?}"
    );
}
