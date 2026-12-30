// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Focused verification suite for Beta P0 blockers (P0-2 through P0-8).
//! P0-1 and shell-side P0-8 are verified in `handcash-shell` (`durable.rs`, `brc100_server.rs`).

use crate::brc100_native;
use crate::device_peer;
use crate::machines::{AuthFormMode, NavChild, ToastNotice};
use crate::messagebox;
use crate::native_services;
use crate::scan_login::{VaultTransfer, VaultTransferMaster};
use crate::state::{
    AppServices, ConnectedAppRecord, HistoryBackupPrefs, SessionSummary,
    NETWORK_DISABLED_STORAGE_KEY, SUGGESTED_HISTORY_BACKUP_BASE_URL,
};
use crate::ui::auth::{issue_brc140_set_from_mnemonic, resolve_migration_entry_action};
use crate::ui::panels::{verify_backup_reveal_gate, WalletBackupPanel};
use dioxus::prelude::*;
use handcash_primitives::brc140::recover_root_key_from_brc140_shares;
use handcash_primitives::keys::MnemonicScheme;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("hc-beta-p0-{tag}-{nanos}"))
}

const TEST_MNEMONIC: &str = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";

// ── P0-2: No premature auto-unlock secret during onboarding ──

#[test]
fn p0_2_onboard_entrypoints_do_not_persist_auto_unlock_before_protect_step() {
    let _perm_lock = brc100_native::lock_pending_permissions_for_test();
    // 1. create_vault_onboard
    let dir1 = temp_dir("p0-2-create");
    let svc1 = AppServices::open_in(dir1.clone(), false).unwrap();
    let (_sum1, _phrase1, wrap1) = svc1.create_vault_onboard("alice", "main").unwrap();
    assert_eq!(svc1.open_unlock_secret(), None, "create_vault_onboard must not persist openSecret");
    assert_eq!(svc1.device_lock_mode(), None, "create_vault_onboard must not set mode=none");
    assert!(!svc1.should_auto_unlock());
    assert!(!svc1.is_no_device_lock());

    // Applying password lock on Protect re-wraps the vault and keeps openSecret empty.
    svc1.apply_onboard_lock(&wrap1, "password", Some("StrongPass1234!"))
        .expect("apply password lock");
    assert_eq!(svc1.open_unlock_secret(), None);
    assert_eq!(svc1.device_lock_mode().as_deref(), Some("password"));
    assert!(!svc1.should_auto_unlock());
    svc1.lock();
    assert!(svc1.unlock_with_password("StrongPass1234!").is_ok());
    svc1.lock();
    let _ = std::fs::remove_dir_all(&dir1);

    // 2. restore_vault_onboard
    let dir2 = temp_dir("p0-2-restore");
    let svc2 = AppServices::open_in(dir2.clone(), false).unwrap();
    let (_sum2, wrap2) = svc2
        .restore_vault_onboard("alice", TEST_MNEMONIC, "", "main", MnemonicScheme::Brc157)
        .unwrap();
    assert_eq!(svc2.open_unlock_secret(), None);
    assert_eq!(svc2.device_lock_mode(), None);
    assert!(!svc2.should_auto_unlock());
    if !svc2.os_key_storage_available() {
        assert!(
            svc2.apply_onboard_lock(&wrap2, "none", None).is_err(),
            "apply_onboard_lock(none) must fail closed without OS key storage"
        );
    }
    svc2.lock();
    let _ = std::fs::remove_dir_all(&dir2);

    // 3. restore_vault_root_key_onboard
    let dir3 = temp_dir("p0-2-rootkey");
    let svc3 = AppServices::open_in(dir3.clone(), false).unwrap();
    let root_hex = "11".repeat(32);
    let (_sum3, _wrap3) = svc3
        .restore_vault_root_key_onboard("alice", &root_hex, "main")
        .unwrap();
    assert_eq!(svc3.open_unlock_secret(), None);
    assert_eq!(svc3.device_lock_mode(), None);
    assert!(!svc3.should_auto_unlock());
    svc3.lock();
    let _ = std::fs::remove_dir_all(&dir3);

    // 4. install_scan_login_vault
    let dir4 = temp_dir("p0-2-scan");
    let svc4 = AppServices::open_in(dir4.clone(), false).unwrap();
    let transfer = VaultTransfer {
        v: 1,
        kind: "vault-master".into(),
        master: VaultTransferMaster {
            derivation: Some("raw".into()),
            key_hex: "22".repeat(32),
            entropy_length: None,
        },
        enrollment: None,
        accounts: None,
        sent_at: Some(1_700_000_000_000),
    };
    let (_sum4, _wrap4) = svc4.install_scan_login_vault(&transfer).unwrap();
    assert_eq!(svc4.open_unlock_secret(), None);
    assert_eq!(svc4.device_lock_mode(), None);
    assert!(!svc4.should_auto_unlock());
    svc4.lock();
    let _ = std::fs::remove_dir_all(&dir4);
}

#[test]
fn legacy_unsealed_passwordless_wallet_auto_unlocks_on_launch() {
    let _perm_lock = brc100_native::lock_pending_permissions_for_test();
    let dir = temp_dir("legacy-passwordless-launch");
    let durable_dir = dir.join("durable");
    std::fs::create_dir_all(&durable_dir).unwrap();

    let wrap_secret = "Hc1LegacyNoLockWrapSecret1234567890";
    let created = handcash_primitives::vault::create_new_vault("legacy_user", wrap_secret, "main")
        .expect("create legacy vault");
    let vault_json = serde_json::to_string(&created.record).unwrap();
    std::fs::write(durable_dir.join("handcash.brc100.vault.v1"), &vault_json).unwrap();
    std::fs::write(durable_dir.join("handcash.brc100.vault.openSecret.v1"), wrap_secret).unwrap();
    std::fs::write(durable_dir.join("handcash.brc100.deviceLock.mode"), "none").unwrap();
    std::fs::write(durable_dir.join("handcash.brc100.vaultSealStatus"), "unsealed").unwrap();

    // Fresh launch with legacy unsealed passwordless files on disk must auto-unlock
    // without showing a password prompt or mutating wallet-data files.
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    assert_eq!(svc.device_lock_mode().as_deref(), Some("none"));
    assert_eq!(svc.open_unlock_secret().as_deref(), Some(wrap_secret));
    assert!(svc.is_no_device_lock());
    assert!(svc.should_auto_unlock());
    assert!(!svc.has_memorable_password());

    let summary = svc
        .try_auto_unlock()
        .expect("auto-unlock must attempt")
        .expect("legacy passwordless wallet must auto-unlock");
    assert_eq!(summary.handle, "legacy_user");
    assert_eq!(summary.identity_key, created.record.identity_key);
    svc.lock();
    drop(svc);

    // Verify pure-tree HandCashTreeApp also boots directly into Ready state.
    #[cfg(feature = "aeon")]
    {
        let svc_tree = AppServices::open_in(dir.clone(), false).unwrap();
        let tree_app = crate::native_ui::HandCashTreeApp::with_services(Arc::clone(&svc_tree));
        assert_eq!(
            tree_app.app_state(),
            handcash_machines::app::AppState::Ready,
            "HandCashTreeApp must auto-unlock legacy passwordless wallet on launch"
        );
        svc_tree.lock();
        drop(svc_tree);
    }

    // Wallet-data files must remain untouched on disk.
    assert_eq!(
        std::fs::read_to_string(durable_dir.join("handcash.brc100.vault.v1")).unwrap(),
        vault_json
    );
    assert_eq!(
        std::fs::read_to_string(durable_dir.join("handcash.brc100.vault.openSecret.v1")).unwrap(),
        wrap_secret
    );
    assert_eq!(
        std::fs::read_to_string(durable_dir.join("handcash.brc100.deviceLock.mode")).unwrap(),
        "none"
    );
    assert_eq!(
        std::fs::read_to_string(durable_dir.join("handcash.brc100.vaultSealStatus")).unwrap(),
        "unsealed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ── P0-3: Recovery backup requires password re-authentication ──

#[test]
fn p0_3_recovery_backup_requires_password_reauth_and_hides_secrets_before_verify() {
    let _perm_lock = brc100_native::lock_pending_permissions_for_test();
    let dir = temp_dir("p0-3-backup-gate");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (summary, phrase) = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();
    let mnemonic = phrase.expect("mnemonic");
    let root_hex = svc.current_root_key_hex().expect("root key");

    assert!(svc.has_memorable_password());
    assert!(!svc.is_no_device_lock());

    // Gate rejects empty & wrong passwords, accepts right password.
    assert!(verify_backup_reveal_gate(&svc, "").is_err());
    assert!(verify_backup_reveal_gate(&svc, "wrong-password").is_err());
    assert!(verify_backup_reveal_gate(&svc, "StrongPass1234!").is_ok());

    // Initial render of WalletBackupPanel shows password input and NEVER leaks secrets.
    #[component]
    fn BackupGateHost(profile: SessionSummary) -> Element {
        let nav_child = use_signal(|| Option::<NavChild>::None);
        let toast = use_signal(|| Option::<ToastNotice>::None);
        rsx! {
            WalletBackupPanel { profile, nav_child, toast }
        }
    }
    let mut dom = VirtualDom::new_with_props(
        BackupGateHost,
        BackupGateHostProps { profile: summary },
    );
    dom.provide_root_context(Arc::clone(&svc));
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(html.contains("reveal-recovery-password"), "password gate input must render");
    assert!(!html.contains("no password is needed"), "bypass copy must be gone");
    assert!(!html.contains(&mnemonic), "mnemonic must not appear before re-auth");
    assert!(!html.contains(&root_hex), "root key hex must not appear before re-auth");

    // Gate fails closed when wallet is locked.
    svc.lock();
    assert!(verify_backup_reveal_gate(&svc, "StrongPass1234!").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

// ── P0-4: Unified network kill-switch (isNetworkDisabled) ──

#[test]
fn p0_4_network_kill_switch_blocks_bridge_peer_and_outbound_http() {
    let dir = temp_dir("p0-4-netkill");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let _ = svc.create_vault("offline_user", "StrongPass1234!", "main").unwrap();

    // Start a local counting TCP listener to prove zero outbound sockets are opened.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let hits_bg = Arc::clone(&hits);
    let stop_bg = Arc::clone(&stop);
    let probe_thread = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            if listener.accept().is_ok() {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let local_base = format!("http://127.0.0.1:{}", addr.port());
    svc.save_history_backup_prefs(&HistoryBackupPrefs {
        base_url: local_base.clone(),
        ..Default::default()
    });

    assert!(!svc.is_network_disabled());
    svc.set_network_disabled(true);
    assert!(svc.is_network_disabled());
    assert_eq!(svc.durable.get(NETWORK_DISABLED_STORAGE_KEY).as_deref(), Some("true"));

    // 1. BRC-100 bridge fails closed with 503 NETWORK_DISABLED on every endpoint.
    let headers = HashMap::from([("origin".into(), "https://example.com".into())]);
    for path in ["/getVersion", "/health", "/isAuthenticated", "/getBalance", "/solana-wallet-standard/connect"] {
        let res = brc100_native::handle_brc100_request(&svc, "POST", path, &headers, "{}");
        assert_eq!(res.status, 503, "{path}: {}", res.body);
        let v: Value = serde_json::from_str(&res.body).unwrap();
        assert_eq!(v["code"], "NETWORK_DISABLED");
    }

    // 2. Device-peer and holding HTTP handlers fail closed with 503 NETWORK_DISABLED.
    let replay = Mutex::new(device_peer::DeviceAuthReplayCache::default());
    let peer_res = device_peer::handle_direct_device_peer_request(
        &svc, &replay, "GET", "/handcash-device/v1/health", &HashMap::new(), "",
    );
    assert_eq!(peer_res.status, 503);
    assert!(peer_res.body.contains("NETWORK_DISABLED"));
    let hold_res = device_peer::handle_direct_holding_request(&svc, &replay, &HashMap::new(), "{}");
    assert_eq!(hold_res.status, 503);
    assert!(hold_res.body.contains("NETWORK_DISABLED"));

    // 3. Cloud history, support log upload, holding poller, peer/messagebox sync, health probes emit ZERO HTTP.
    let rt = svc.engine.runtime_handle();
    assert_eq!(native_services::resolved_history_base_url(&svc), None);
    assert!(rt.block_on(native_services::upload_brc39_cloud(&svc, b"blob", true, true)).is_err());
    assert!(rt.block_on(native_services::upload_brc39_cloud_with_base(&svc, &local_base, b"blob", true, true)).is_err());
    assert!(rt.block_on(native_services::download_brc39_cloud(&svc)).is_err());
    assert!(rt.block_on(native_services::upload_support_logs_guarded(&svc, &format!("{local_base}/v1/logs/hc-1"), "line1", "0.0.0")).is_err());
    assert!(rt.block_on(device_peer::sync_identities_from_connected_peers(&svc)).is_err());
    assert!(rt.block_on(messagebox::sync_messagebox_identities(&svc, true)).is_err());
    rt.block_on(native_services::reconcile_vault_holdings_with_url(&svc, &local_base, None));
    rt.block_on(native_services::serve_holding_channels_with_urls(&svc, &local_base, &local_base));
    let dep = rt.block_on(Arc::clone(&svc).refresh_dependency_health_async());
    assert!(dep.probes.is_empty());

    stop.store(true, Ordering::Relaxed);
    let _ = probe_thread.join();
    assert_eq!(hits.load(Ordering::SeqCst), 0, "zero outbound TCP connections allowed when network disabled");

    svc.set_network_disabled(false);
    assert!(!svc.is_network_disabled());
    assert_eq!(svc.durable.get(NETWORK_DISABLED_STORAGE_KEY), None);
    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}

// ── P0-5: Cloud history backup opt-out never falls back to HandCash public cloud ──

#[test]
fn p0_5_cloud_history_opt_out_never_falls_back_to_public_cloud() {
    let dir = temp_dir("p0-5-history-optout");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let _ = svc.create_vault("privacy_user", "StrongPass1234!", "main").unwrap();

    // Unset / file-only prefs must NOT substitute PUBLIC_BRC_CLOUD_ORIGIN.
    let initial = svc.load_history_backup_prefs();
    assert_eq!(initial.effective_base_url(), "");
    assert!(!initial.is_cloud_enabled());
    assert_eq!(native_services::resolved_history_base_url(&svc), None);

    // Explicit cloud host resolves when set.
    svc.save_history_backup_prefs(&HistoryBackupPrefs {
        base_url: SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string(),
        ..Default::default()
    });
    assert_eq!(
        native_services::resolved_history_base_url(&svc).as_deref(),
        Some(SUGGESTED_HISTORY_BACKUP_BASE_URL)
    );

    // Clearing host opts out to file-only (returns None and refuses cloud upload/download).
    svc.save_history_backup_prefs(&HistoryBackupPrefs {
        base_url: String::new(),
        ..Default::default()
    });
    assert_eq!(native_services::resolved_history_base_url(&svc), None);
    let rt = svc.engine.runtime_handle();
    let up = rt.block_on(native_services::upload_brc39_cloud(&svc, b"test", true, true));
    assert!(up.is_err());
    assert!(up.unwrap_err().to_ascii_lowercase().contains("file-only"));
    let down = rt.block_on(native_services::download_brc39_cloud(&svc));
    assert!(down.is_err());
    // Local spend-path freshness succeeds for locally held account without contacting cloud.
    assert!(rt.block_on(native_services::ensure_holding_fresh(&svc)).is_ok());

    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}

// ── P0-6: internalizeAction basket insertion & session grants + sensitive read consent ──

fn run_expecting_prompt(
    svc: &Arc<AppServices>,
    path: &'static str,
    headers: HashMap<String, String>,
    body: String,
    expect_action: bool,
    approve: bool,
    grant_duration: Option<&'static str>,
) -> handcash_shell::bridge_protocol::BridgeReply {
    struct CancelOnPanic;
    impl Drop for CancelOnPanic {
        fn drop(&mut self) {
            if std::thread::panicking() {
                brc100_native::cancel_all_pending_permissions();
            }
        }
    }
    let _cancel_guard = CancelOnPanic;
    let svc_bg = Arc::clone(svc);
    let worker = std::thread::spawn(move || {
        brc100_native::handle_brc100_request(&svc_bg, "POST", path, &headers, &body)
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(modal) = brc100_native::current_pending_permission() {
            let (is_action, id) = match modal {
                brc100_native::PendingPermissionModal::Connect(v) => (false, v.id),
                brc100_native::PendingPermissionModal::Action(v) => (true, v.id),
            };
            assert_eq!(is_action, expect_action, "wrong prompt kind for {path}");
            if let Some(dur) = grant_duration {
                brc100_native::set_pending_grant_duration(id, dur.to_string());
            }
            assert!(brc100_native::resolve_pending_permission(id, approve));
            break;
        }
        assert!(Instant::now() < deadline, "expected consent prompt for {path}");
        std::thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap()
}

#[test]
fn p0_6_internalize_action_and_sensitive_reads_require_consent() {
    let _perm_lock = brc100_native::lock_pending_permissions_for_test();
    let dir = temp_dir("p0-6-consent");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let _ = svc.create_vault("consent_user", "StrongPass1234!", "main").unwrap();

    // (a) Session-only grant calling internalizeAction (even wallet payment) MUST prompt.
    let session_headers = HashMap::from([("origin".into(), "https://session-only.example".into())]);
    let auth = run_expecting_prompt(
        &svc,
        "/waitForAuthentication",
        session_headers.clone(),
        "{}".into(),
        false,
        true,
        Some("session"),
    );
    assert_eq!(auth.status, 200);
    let sess_int = run_expecting_prompt(
        &svc,
        "/internalizeAction",
        session_headers,
        json!({
            "tx": [],
            "description": "Incoming pay",
            "outputs": [{ "outputIndex": 0, "protocol": "wallet payment" }]
        })
        .to_string(),
        true,
        false,
        None,
    );
    assert_eq!(sess_int.status, 403);
    assert!(sess_int.body.contains("PERMISSION_DENIED"));

    // (b) Persisted app with accept_incoming_funds=Some(true) MUST still prompt for basket insertion.
    let _ = svc.save_connected_app(ConnectedAppRecord {
        origin: "https://trusted-app.example".into(),
        name: "trusted-app.example".into(),
        connected_at: crate::state::now_ms(),
        accept_incoming_funds: Some(true),
        expires_at: None,
        origin_bound_in_app: false,
    });
    let persisted_headers = HashMap::from([("origin".into(), "https://trusted-app.example".into())]);
    let basket_int = run_expecting_prompt(
        &svc,
        "/internalizeAction",
        persisted_headers.clone(),
        json!({
            "tx": [],
            "description": "Spam NFT",
            "outputs": [{
                "outputIndex": 0,
                "protocol": "basket insertion",
                "insertionRemittance": { "basket": "1sat", "tags": ["spam"] }
            }]
        })
        .to_string(),
        true,
        false,
        None,
    );
    assert_eq!(basket_int.status, 403);
    assert!(basket_int.body.contains("PERMISSION_DENIED"));

    // (c) Connected origin cannot silently enumerate balance, actions, certificates, or legacy addresses.
    for sensitive_read in ["/getBalance", "/listActions", "/listCertificates"] {
        let denied = run_expecting_prompt(
            &svc,
            sensitive_read,
            persisted_headers.clone(),
            "{}".into(),
            true,
            false,
            None,
        );
        assert_eq!(denied.status, 403, "{sensitive_read}: {}", denied.body);
        assert!(denied.body.contains("PERMISSION_DENIED"));
    }
    for mig_path in ["/getLegacyAddress", "/listMigrationTxids"] {
        let denied = brc100_native::handle_brc100_request(&svc, "POST", mig_path, &persisted_headers, "{}");
        assert_eq!(denied.status, 403, "{mig_path}: {}", denied.body);
        assert!(denied.body.contains("MIGRATION_ORIGIN_DENIED"));
    }

    svc.lock();
    let _ = std::fs::remove_dir_all(&dir);
}

// ── P0-7: Migration entry recovery_only guard & CreateKeysBackupPanel key slices ──

#[test]
fn p0_7_migration_entry_and_key_slices_backup_work() {
    let dir = temp_dir("p0-7-auth");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();

    // Under recovery_only=true, migration entry MUST NEVER route to Create or arm cloud create.
    let recovery_mode = resolve_migration_entry_action(&svc, true).unwrap();
    assert_eq!(recovery_mode, AuthFormMode::Shares);
    assert!(!svc.peek_cloud_migration_intent());

    // Under normal onboarding, migration entry arms the durable checkpoint before entering Create.
    let normal_mode = resolve_migration_entry_action(&svc, false).unwrap();
    assert_eq!(normal_mode, AuthFormMode::Create);
    assert!(svc.peek_cloud_migration_intent());
    assert!(svc.consume_cloud_migration_intent());
    assert!(!svc.peek_cloud_migration_intent());

    // Standalone CreateKeysBackupPanel key-slice issuance produces a valid 2-of-3 recoverable set.
    let set = issue_brc140_set_from_mnemonic(TEST_MNEMONIC).expect("issue 2-of-3 slices");
    assert_eq!(set.threshold, 2);
    assert_eq!(set.total_shares, 3);
    assert_eq!(set.shares.len(), 3);
    let share_lines: Vec<String> = set.shares.iter().take(2).cloned().collect();
    let recovered = recover_root_key_from_brc140_shares(&share_lines).expect("recover from 2 slices");
    let expected = handcash_primitives::vault::restore_vault_from_mnemonic(
        "wallet",
        TEST_MNEMONIC,
        "",
        "temp-check",
        "main",
        MnemonicScheme::Brc157,
    )
    .unwrap();
    assert_eq!(recovered.root_key_hex, expected.master.key_hex());

    let _ = std::fs::remove_dir_all(&dir);
}

// ── P0-8: Originator spoofing & scheme-downgrade grant isolation ──

#[test]
fn p0_8_originator_spoofing_and_scheme_downgrade_are_blocked() {
    let _perm_lock = brc100_native::lock_pending_permissions_for_test();
    let dir = temp_dir("p0-8-origin");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let _ = svc.create_vault("origin_user", "StrongPass1234!", "main").unwrap();

    // Save browser grants for https://approved.example and https://localhost:5173.
    let _ = svc.save_connected_app(ConnectedAppRecord {
        origin: "https://approved.example".into(),
        name: "approved.example".into(),
        connected_at: crate::state::now_ms(),
        accept_incoming_funds: Some(true),
        expires_at: None,
        origin_bound_in_app: false,
    });
    let _ = svc.save_connected_app(ConnectedAppRecord {
        origin: "https://localhost:5173".into(),
        name: "localhost:5173".into(),
        connected_at: crate::state::now_ms(),
        accept_incoming_funds: Some(true),
        expires_at: None,
        origin_bound_in_app: false,
    });

    // 1. Browser Origin matches its own grant.
    let browser_ok = brc100_native::handle_brc100_request(
        &svc,
        "POST",
        "/isAuthenticated",
        &HashMap::from([("origin".into(), "https://approved.example".into())]),
        "{}",
    );
    assert_eq!(serde_json::from_str::<Value>(&browser_ok.body).unwrap()["authenticated"], true);

    // 2. Non-browser caller sending Originator: https://approved.example with NO Origin header
    //    MUST NOT match the browser grant.
    let spoofed = brc100_native::handle_brc100_request(
        &svc,
        "POST",
        "/isAuthenticated",
        &HashMap::from([("originator".into(), "https://approved.example".into())]),
        "{}",
    );
    assert_eq!(serde_json::from_str::<Value>(&spoofed.body).unwrap()["authenticated"], false);

    // 3. Scheme downgrade http://localhost:5173 MUST NOT match https://localhost:5173 grant.
    let downgrade = brc100_native::handle_brc100_request(
        &svc,
        "POST",
        "/isAuthenticated",
        &HashMap::from([("origin".into(), "http://localhost:5173".into())]),
        "{}",
    );
    assert_eq!(serde_json::from_str::<Value>(&downgrade.body).unwrap()["authenticated"], false);

    // 4. Plaintext LAN http://192.168.1.5 and mDNS http://host.local are rejected outright (403 INVALID_ORIGIN).
    for bad in ["http://192.168.1.5", "http://10.0.0.5:3000", "http://device.local", "null"] {
        let res = brc100_native::handle_brc100_request(
            &svc,
            "POST",
            "/isAuthenticated",
            &HashMap::from([("origin".into(), bad.into())]),
            "{}",
        );
        assert_eq!(res.status, 403, "{bad}: {}", res.body);
        assert!(res.body.contains("INVALID_ORIGIN"));
    }

    // 5. Valid browser extension origins are accepted on /getVersion; malformed ones return 403 INVALID_ORIGIN.
    for ok_ext in [
        "moz-extension://550e8400-e29b-41d4-a716-446655440000",
        "chrome-extension://abcdefghijklmnop",
        "safari-web-extension://550e8400-e29b-41d4-a716-446655440000",
    ] {
        let res = brc100_native::handle_brc100_request(
            &svc,
            "POST",
            "/getVersion",
            &HashMap::from([("origin".into(), ok_ext.into())]),
            "{}",
        );
        assert_eq!(res.status, 200, "{ok_ext}: {}", res.body);
    }
    for bad_ext in [
        "moz-extension://",
        "moz-extension://550e8400-e29b-41d4-a716-446655440000/",
        "moz-extension://550e8400-e29b-41d4-a716-446655440000/popup.html",
        "moz-extension://550e8400-e29b-41d4-a716-446655440000?q=1",
        "moz-extension://550e8400-e29b-41d4-a716-446655440000#frag",
        "moz-extension://user:pass@550e8400-e29b-41d4-a716-446655440000",
        "moz-extension://550e8400-e29b-41d4-a716-446655440000:8080",
    ] {
        let res = brc100_native::handle_brc100_request(
            &svc,
            "POST",
            "/getVersion",
            &HashMap::from([("origin".into(), bad_ext.into())]),
            "{}",
        );
        assert_eq!(res.status, 403, "{bad_ext}: {}", res.body);
        assert!(res.body.contains("INVALID_ORIGIN"));
    }

    svc.lock();
    let _ = std::fs::remove_dir_all(&dir);
}
