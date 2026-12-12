// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Regression tests verifying that upgrading from the TypeScript beta (Electron)
//! version to the Rust/Aeon native version can never overwrite, wipe, or destructively
//! collide with an existing user wallet.

use dioxus::prelude::*;
use handcash_app::{AppServices, HandCashApp};
use handcash_primitives::encoding::{encode_hex, sha256};
use handcash_primitives::vault::{create_new_vault, VAULT_STORAGE_KEY};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("hc-upgrade-safety-{tag}-{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Recursively snapshot every file path and its SHA-256 digest under `root`.
fn hash_tree(root: &Path) -> BTreeMap<PathBuf, String> {
    let mut out = BTreeMap::new();
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, String>) {
        let Ok(entries) = fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else if path.is_file() {
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                let bytes = fs::read(&path).unwrap();
                out.insert(rel, encode_hex(&sha256(&bytes)));
            }
        }
    }
    walk(root, root, &mut out);
    out
}

/// Populate a realistic TypeScript beta (Electron) userData directory.
fn seed_ts_beta_electron_profile(dir: &Path) {
    fs::create_dir_all(dir.join("IndexedDB/http_localhost_5173.indexeddb.leveldb")).unwrap();
    fs::create_dir_all(dir.join("Local Storage/leveldb")).unwrap();
    fs::create_dir_all(dir.join("brc39-archive")).unwrap();

    let durable_prefs = r#"{"handcash.brc100.vault.v1":"sealed:v1:RWxlY3Ryb25TZWFsZWQ=","handcash.brc100.fiatCurrency":"usd"}"#;
    fs::write(dir.join("durable-prefs.json"), durable_prefs).unwrap();
    fs::write(dir.join("durable-prefs.json.previous"), durable_prefs).unwrap();
    fs::write(dir.join("vault-fallback-key.bin"), [0x42u8; 32]).unwrap();
    fs::write(
        dir.join("IndexedDB/http_localhost_5173.indexeddb.leveldb/000003.log"),
        b"synthetic-indexeddb-toolbox-utxos",
    )
    .unwrap();
    fs::write(
        dir.join("Local Storage/leveldb/000003.log"),
        b"synthetic-localstorage-prefs",
    )
    .unwrap();
    fs::write(
        dir.join("brc39-archive/2026-11-01.brc39"),
        b"synthetic-brc39-snapshot",
    )
    .unwrap();
}

fn render_ssr(services: Arc<AppServices>) -> String {
    let mut dom = VirtualDom::new(HandCashApp);
    dom.provide_root_context(services);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn ts_beta_electron_profile_survives_native_upgrade_and_lifecycle_untouched() {
    let root = temp_root("side-by-side");
    let electron_dir = root.join("HandCash");
    let native_dir = root.join("HandCashDesktopNative");
    seed_ts_beta_electron_profile(&electron_dir);
    let before = hash_tree(&electron_dir);

    // Boot native Aeon app in its own profile, create a wallet, lock, and wipe it.
    let svc = AppServices::open_in(native_dir.clone(), false).unwrap();
    let _html_boot = render_ssr(Arc::clone(&svc));
    let (_sum, _phrase) = svc.create_vault("native-user", "password12345", "main").unwrap();
    svc.lock();
    svc.unlock_with_password("password12345").unwrap();
    assert!(svc.mark_keys_backup_confirmed("phrase"));
    svc.wipe_all_wallet_data(Some("password12345")).unwrap();

    // TS beta Electron profile must be 100% byte-for-byte untouched.
    let after = hash_tree(&electron_dir);
    assert_eq!(before, after, "TS beta Electron profile was modified during upgrade/lifecycle");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn pointing_native_at_ts_beta_dir_fails_closed_into_recovery_only_without_modifying_files() {
    let dir = temp_root("shared-dir");
    seed_ts_beta_electron_profile(&dir);
    let before_prefs = fs::read(dir.join("durable-prefs.json")).unwrap();
    let before_idb = fs::read(
        dir.join("IndexedDB/http_localhost_5173.indexeddb.leveldb/000003.log"),
    )
    .unwrap();
    let before_ls = fs::read(dir.join("Local Storage/leveldb/000003.log")).unwrap();

    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    assert!(svc.has_orphaned_wallet_data(), "must detect Electron durable-prefs.json as existing wallet data");

    // Creating a new wallet must fail closed.
    let create_err = svc.create_vault("attacker", "password12345", "main").unwrap_err();
    assert!(!create_err.is_empty());

    // HandCashApp must boot into recovery-only mode and hide "Create new wallet".
    let html = render_ssr(Arc::clone(&svc));
    assert!(html.contains("data-aeon-state=\"recovery-only\""), "expected recovery-only UI: {html}");
    assert!(!html.contains("Create new wallet"), "must not offer Create new wallet over TS beta data");

    // TS beta files remain byte-for-byte untouched.
    assert_eq!(fs::read(dir.join("durable-prefs.json")).unwrap(), before_prefs);
    assert_eq!(
        fs::read(dir.join("IndexedDB/http_localhost_5173.indexeddb.leveldb/000003.log")).unwrap(),
        before_idb
    );
    assert_eq!(fs::read(dir.join("Local Storage/leveldb/000003.log")).unwrap(), before_ls);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn legacy_sealed_vault_in_durable_dir_boots_to_failure_and_blocks_overwrite() {
    let dir = temp_root("legacy-sealed");
    let durable_dir = dir.join("durable");
    fs::create_dir_all(&durable_dir).unwrap();
    let legacy_blob = "sealed:v1:bGVnYWN5LWVsZWN0cm9uLXZhdWx0";
    let vault_path = durable_dir.join(VAULT_STORAGE_KEY);
    fs::write(&vault_path, legacy_blob).unwrap();

    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    assert!(svc.load_vault_record().is_none());
    assert!(svc.vault_open_error().is_some(), "must report vault_open_error for legacy seal");

    // Startup UI must fail closed into AppState::Failure, never Onboarding.
    let html = render_ssr(Arc::clone(&svc));
    assert!(html.contains("data-aeon-state=\"failure\""), "expected Failure state: {html}");
    assert!(!html.contains("Create new wallet"), "must never show Create new wallet on unreadable vault");

    // Creating a new wallet must fail closed and leave the sealed vault file untouched.
    assert!(svc.create_vault("newuser", "password12345", "main").is_err());
    assert_eq!(fs::read_to_string(&vault_path).unwrap(), legacy_blob);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn existing_valid_ts_vault_boots_locked_and_refuses_create_vault_overwrite() {
    let dir = temp_root("existing-valid-vault");
    let durable_dir = dir.join("durable");
    fs::create_dir_all(&durable_dir).unwrap();
    let unlocked = create_new_vault("beta-user", "beta-pass-1234", "main").unwrap();
    let vault_json = serde_json::to_string(&unlocked.record).unwrap();
    let vault_path = durable_dir.join(VAULT_STORAGE_KEY);
    fs::write(&vault_path, &vault_json).unwrap();

    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    assert_eq!(svc.vault_open_error(), None);
    let loaded = svc.load_vault_record().expect("existing TS vault must load");
    assert_eq!(loaded.identity_key, unlocked.record.identity_key);

    // UI boots into Locked, not Onboarding.
    let html = render_ssr(Arc::clone(&svc));
    assert!(html.contains("Welcome back"), "expected Locked screen: {html}");
    assert!(!html.contains("Create new wallet"));

    // Attempting to create a new wallet must fail closed and preserve original vault bytes.
    assert!(svc.create_vault("overwrite", "otherpass1234", "main").is_err());
    assert_eq!(fs::read_to_string(&vault_path).unwrap(), vault_json);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn orphaned_toolbox_sqlite_blocks_create_and_boots_recovery_only() {
    let dir = temp_root("orphaned-sqlite");
    let tb_dir = dir.join("toolbox-sqlite");
    fs::create_dir_all(&tb_dir).unwrap();
    fs::write(tb_dir.join("existing-account.sqlite3"), b"sqlite-placeholder").unwrap();

    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    assert!(svc.has_orphaned_wallet_data());
    assert!(svc.create_vault("newuser", "password12345", "main").is_err());

    let html = render_ssr(Arc::clone(&svc));
    assert!(html.contains("data-aeon-state=\"recovery-only\""), "expected recovery-only UI: {html}");
    assert!(!html.contains("Create new wallet"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn orphaned_electron_indexeddb_localstorage_and_vault_backup_block_create() {
    for (label, setup) in [
        ("indexeddb-only", (|d: &Path| {
            let idb = d.join("IndexedDB/http_localhost_5173.indexeddb.leveldb");
            fs::create_dir_all(&idb).unwrap();
            fs::write(idb.join("000003.log"), b"toolbox-idb").unwrap();
        }) as fn(&Path)),
        ("localstorage-only", (|d: &Path| {
            let ls = d.join("Local Storage/leveldb");
            fs::create_dir_all(&ls).unwrap();
            fs::write(ls.join("000003.log"), b"ls-prefs").unwrap();
        }) as fn(&Path)),
        ("vault-backup-only", (|d: &Path| {
            let dur = d.join("durable");
            fs::create_dir_all(&dur).unwrap();
            fs::write(dur.join("handcash.brc100.vault.backup.v1"), b"{\"identityKey\":\"03abc\"}").unwrap();
        }) as fn(&Path)),
    ] {
        let dir = temp_root(label);
        setup(&dir);
        let before = hash_tree(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        assert!(svc.has_orphaned_wallet_data(), "{label} must be detected as orphaned wallet data");
        assert!(svc.create_vault("newuser", "password12345", "main").is_err(), "{label} must block create_vault");
        let html = render_ssr(Arc::clone(&svc));
        assert!(html.contains("data-aeon-state=\"recovery-only\""), "{label} expected recovery-only UI: {html}");
        assert!(!html.contains("Create new wallet"), "{label} must hide Create new wallet");
        // All existing TS beta files remain untouched (only logs/durable dirs may be created alongside).
        let after = hash_tree(&dir);
        for (rel, digest) in &before {
            assert_eq!(after.get(rel), Some(digest), "{label} modified {rel:?}");
        }
        let _ = fs::remove_dir_all(dir);
    }
}
