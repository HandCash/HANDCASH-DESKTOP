// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Regression tests for:
//! 1. Stale state unpopulation on account switch, lock, spent outputs, and empty refreshes.
//! 2. Sync running directly against local wallet storage (`handcash-storage`) without a device bridge.

use handcash_app::AppServices;
use handcash_machines::wallet_status::{
    can_refresh, WalletSession, WalletStatusContext, WalletStatusInput,
};
use handcash_storage::{AccountStore, ToolboxDbManager, UtxoRecord, UtxoState};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("hc-stale-sync-{tag}-{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn account_switch_and_lock_clear_stale_balance_items_and_activity() {
    let dir = temp_dir("switch-lock");
    let svc = AppServices::open_in(dir.clone(), true).unwrap();
    let (acct0, _) = svc.create_vault("alice", "supersecret123", "test").unwrap();

    // Seed unscoped legacy caches that must never leak into sub-accounts.
    let _ = svc.durable.set(
        "handcash.balance.lastTrusted",
        &json!({ "displayedSatoshis": 99_999, "spendableSatoshis": 99_999 }).to_string(),
        false,
    );
    let _ = svc.durable.set(
        "handcash.brc100.appActivity",
        &json!([{
            "id": "legacy-act-1",
            "kind": "earned",
            "sats": 1234,
            "title": "Legacy Activity",
            "at": 1_700_000_000_000i64
        }])
        .to_string(),
        false,
    );

    // Populate account #0 with 50,000 sats and 1 collectable item via BRC-38 import.
    let txid = "11".repeat(32);
    let brc38 = json!({
        "brc": 38,
        "tables": {
            "outputBaskets": [
                { "basketId": 1, "name": "default" },
                { "basketId": 2, "name": "1sat" }
            ],
            "transactions": [{
                "transactionId": 1,
                "txid": txid,
                "status": "completed",
                "isOutgoing": false,
                "satoshis": 50_000,
                "description": "Deposit"
            }],
            "outputs": [
                { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 50_000, "basketId": 1, "spendable": true, "change": true },
                { "outputId": 2, "transactionId": 1, "vout": 1, "satoshis": 1, "basketId": 2, "spendable": true, "change": false }
            ]
        }
    });
    svc.import_brc38_json(brc38.to_string()).unwrap();

    let snap0 = svc.read_snapshot();
    assert_eq!(snap0.balance.displayed_sats, 50_000);
    assert_eq!(snap0.items.len(), 1);
    assert!(!snap0.activity.is_empty());

    // Switch to a brand-new empty sub-account #1: stale balance, items, and legacy activity must clear.
    let mut patch_rx = svc.subscribe_patches();
    let (row1, acct1) = svc.create_vault_account().unwrap();
    assert_eq!(row1.index, 1);
    assert_ne!(acct1.identity_key, acct0.identity_key);

    let snap1 = svc.read_snapshot();
    assert_eq!(snap1.balance.displayed_sats, 0, "sub-account must not inherit unscoped lastTrusted balance");
    assert!(snap1.items.is_empty(), "sub-account must not retain previous account items");
    assert!(snap1.activity.is_empty(), "sub-account must not inherit unscoped legacy appActivity");

    // Switch back to account #0, then lock: snapshot and patch subscribers must clear immediately.
    svc.switch_vault_account(0).unwrap();
    assert_eq!(svc.read_snapshot().balance.displayed_sats, 50_000);
    let _ = patch_rx.borrow_and_update();

    svc.lock();
    assert!(patch_rx.has_changed().unwrap_or(false), "lock must notify snapshot subscribers");
    let locked_snap = svc.read_snapshot();
    assert_eq!(locked_snap.balance.displayed_sats, 0);
    assert!(locked_snap.items.is_empty());
    assert!(locked_snap.activity.is_empty());
    assert!(locked_snap.item_art.is_empty());
    assert!(!locked_snap.held_coins.any_held());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn spent_outputs_unpopulate_and_never_resurrect_stale_toolbox_or_last_trusted_balance() {
    let dir = temp_dir("spent-unpopulate");
    let svc = AppServices::open_in(dir.clone(), true).unwrap();
    let (acct0, _) = svc.create_vault("bob", "supersecret123", "test").unwrap();

    // Seed a legacy read-only ToolboxDb for this account (as after Electron -> Rust upgrade).
    let tb_mgr = ToolboxDbManager::new(&dir);
    let tb = tb_mgr.get_or_open(&acct0.toolbox_db_name).unwrap();
    let uid = tb
        .execute_write("insertUser", &json!({ "row": { "identityKey": acct0.identity_key } }), None)
        .unwrap()
        .as_i64()
        .unwrap();
    let default_bid = tb
        .execute_write(
            "insertOutputBasket",
            &json!({ "row": { "userId": uid, "name": "default", "numberOfDesiredUTXOs": 1, "minimumDesiredUTXOValue": 1000, "isDeleted": false } }),
            None,
        )
        .unwrap()
        .as_i64()
        .unwrap();
    let onesat_bid = tb
        .execute_write(
            "insertOutputBasket",
            &json!({ "row": { "userId": uid, "name": "1sat", "numberOfDesiredUTXOs": 0, "minimumDesiredUTXOValue": 1, "isDeleted": false } }),
            None,
        )
        .unwrap()
        .as_i64()
        .unwrap();
    let txid = "22".repeat(32);
    let tid = tb
        .execute_write(
            "insertTransaction",
            &json!({ "row": { "userId": uid, "txid": txid, "status": "completed", "isOutgoing": false, "satoshis": 25_000, "description": "Toolbox Deposit" } }),
            None,
        )
        .unwrap()
        .as_i64()
        .unwrap();
    tb.execute_write(
        "insertOutput",
        &json!({ "row": { "userId": uid, "transactionId": tid, "basketId": default_bid, "txid": txid, "vout": 0, "satoshis": 25_000, "spendable": true, "change": true } }),
        None,
    )
    .unwrap();
    tb.execute_write(
        "insertOutput",
        &json!({ "row": { "userId": uid, "transactionId": tid, "basketId": onesat_bid, "txid": txid, "vout": 1, "satoshis": 1, "spendable": true, "change": false, "outputDescription": "Legacy Item" } }),
        None,
    )
    .unwrap();

    // Also seed a stale scoped lastTrusted balance.
    let scoped_key = format!("handcash.balance.lastTrusted:{}:{}", acct0.chain, acct0.identity_key);
    let _ = svc.durable.set(
        &scoped_key,
        &json!({ "chain": acct0.chain, "identityKey": acct0.identity_key, "displayedSatoshis": 25_000 }).to_string(),
        false,
    );

    // Before seeding AccountStore, read_snapshot reads the legacy ToolboxDb.
    let snap_before = svc.read_snapshot();
    assert_eq!(snap_before.balance.displayed_sats, 25_000);
    assert_eq!(snap_before.items.len(), 1);

    // Non-destructively mirror ToolboxDb into AccountStore, then mark both outpoints spent.
    let seeded = svc
        .engine
        .runtime_handle()
        .block_on(svc.seed_engine_from_toolbox_if_empty(&acct0))
        .unwrap();
    assert!(seeded);

    let spending_txid = "33".repeat(32);
    let spent_count = svc
        .reconcile_spent_outpoints(&[
            (format!("{txid}.0"), Some(spending_txid.clone())),
            (format!("{txid}.1"), Some(spending_txid)),
        ])
        .unwrap();
    assert_eq!(spent_count, 2);

    // Snapshot must unpopulate to 0 sats and 0 items (never shadowed by stale ToolboxDb or lastTrusted).
    let snap_after = svc.read_snapshot();
    assert_eq!(snap_after.balance.displayed_sats, 0, "spent funding UTXO must unpopulate balance to 0");
    assert_eq!(snap_after.balance.spendable_utxo_count, 0);
    assert!(snap_after.items.is_empty(), "spent 1sat item must unpopulate from items");

    // Persisted lastTrusted cache must also be updated to 0.
    let updated_cache: serde_json::Value =
        serde_json::from_str(&svc.durable.get(&scoped_key).unwrap()).unwrap();
    assert_eq!(updated_cache["displayedSatoshis"].as_u64(), Some(0));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sync_runs_directly_against_local_storage_without_device_bridge() {
    let dir = temp_dir("sync-no-bridge");
    // Explicitly do NOT call svc.start_bridge() — no device bridge is running.
    let svc = AppServices::open_in(dir.clone(), true).unwrap();
    let (_acct, _) = svc.create_vault("carol", "supersecret123", "test").unwrap();

    let snap = svc.read_snapshot();
    assert!(!snap.bridge_online, "bridge must be offline for this test");

    // WalletStatusMachine must allow refresh even when bridge_online is false.
    let status_ctx = WalletStatusContext::from(WalletStatusInput {
        session: WalletSession::Ready,
        network_online: true,
        bridge_online: false,
        ..Default::default()
    });
    assert!(can_refresh(&status_ctx), "refresh must be allowed without device bridge");

    // Import local wallet UTXO into handcash-storage and run sync_now_async without any bridge.
    let txid = "44".repeat(32);
    let brc38 = json!({
        "brc": 38,
        "tables": {
            "outputBaskets": [{ "basketId": 1, "name": "default" }],
            "transactions": [{ "transactionId": 1, "txid": txid, "status": "completed", "isOutgoing": false, "satoshis": 12_500, "description": "Local" }],
            "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 12_500, "basketId": 1, "spendable": true, "change": true }]
        }
    });
    svc.import_brc38_json(brc38.to_string()).unwrap();

    let mut patch_rx = svc.subscribe_patches();
    let _ = patch_rx.borrow_and_update();

    let msg = svc.sync_now().expect("sync_now must succeed directly against local storage without bridge");
    assert!(msg.starts_with("Sync complete:"), "unexpected sync message: {msg}");
    assert!(patch_rx.has_changed().unwrap_or(false), "sync_now must notify UI snapshot subscribers");
    assert_eq!(svc.read_snapshot().balance.displayed_sats, 12_500);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn account_store_tracks_wallet_state_and_unpopulates_spent_outpoints() {
    let dir = temp_dir("store-spent");
    let store = AccountStore::open(dir.join("wallet.sqlite3"), 2).unwrap();
    assert!(!store.has_wallet_state().unwrap());
    assert!(store.list_active_outpoints().unwrap().is_empty());

    let txid = "55".repeat(32);
    let outpoint = format!("{txid}.0");
    store
        .upsert_utxo(
            &UtxoRecord {
                outpoint: outpoint.clone(),
                txid: txid.clone(),
                vout: 0,
                satoshis: 10_000,
                basket: "default".into(),
                state: UtxoState::Spendable,
                is_change: true,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            },
            1_000,
        )
        .unwrap();
    assert!(store.has_wallet_state().unwrap());
    assert_eq!(store.list_active_outpoints().unwrap().len(), 1);
    assert_eq!(store.balance_summary().unwrap().displayed_sats, 10_000);

    assert!(store.mark_outpoint_spent(&outpoint, Some(&"66".repeat(32)), 2_000).unwrap());
    assert!(!store.mark_outpoint_spent(&outpoint, None, 3_000).unwrap(), "already spent");
    assert!(store.list_active_outpoints().unwrap().is_empty());
    assert_eq!(store.balance_summary().unwrap().displayed_sats, 0);
    assert!(
        store.has_wallet_state().unwrap(),
        "authoritative zero balance after spend must remain distinct from uninitialized store"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failed_rejected_and_void_coin_payments_do_not_hide_spendable_ltc() {
    use handcash_app::coin_wallet::{compute_coin_balance, StoredCoin, StoredCoinPayment, StoredCoinState};

    let mut state = StoredCoinState::default();
    let tx_ok = "11".repeat(32);
    let tx_failed = "22".repeat(32);
    let tx_rejected = "33".repeat(32);
    let tx_void = "44".repeat(32);
    let tx_live = "55".repeat(32);

    // Seed four proven LTC coins (each 100k–400k litoshis).
    for (tx, amt) in [
        (&tx_failed, "100000"),
        (&tx_rejected, "200000"),
        (&tx_void, "300000"),
        (&tx_live, "400000"),
    ] {
        state.coins.insert(
            format!("{tx}:0"),
            StoredCoin {
                litoshi: amt.to_string(),
                at: 1_000,
                source: "received".into(),
                proven: Some(true),
                ..Default::default()
            },
        );
    }

    // Payments that failed/rejected/void must NOT hide their inputs from spendable balance.
    for (idx, (status, inp)) in [
        ("failed", format!("{tx_failed}:0")),
        ("rejected", format!("{tx_rejected}:0")),
        ("void", format!("{tx_void}:0")),
    ]
    .into_iter()
    .enumerate()
    {
        state.payments.insert(
            format!("{tx_ok}{idx}"),
            StoredCoinPayment {
                status: status.to_string(),
                inputs: vec![inp],
                ..Default::default()
            },
        );
    }

    // A broadcasting payment MUST continue to reserve its input.
    state.payments.insert(
        format!("{tx_ok}live"),
        StoredCoinPayment {
            status: "broadcasting".into(),
            inputs: vec![format!("{tx_live}:0")],
            ..Default::default()
        },
    );

    let (spendable, confirming) = compute_coin_balance(&state);
    assert_eq!(
        spendable, 600_000,
        "failed/rejected/void inputs must remain spendable while broadcasting stays reserved"
    );
    assert_eq!(confirming, 0);
}

#[test]
fn account_metadata_canonical_keys_and_own_profile_roundtrip() {
    use handcash_app::account_metadata::{export_account_metadata, import_account_metadata};
    use handcash_app::state::ConnectedAppRecord;

    let dir_a = temp_dir("meta-rt-a");
    let dir_b = temp_dir("meta-rt-b");
    let svc_a = AppServices::open_in(dir_a.clone(), true).unwrap();
    let (acct_a, _) = svc_a.create_vault("alice", "supersecret123", "test").unwrap();

    // Mutate all previously mismatched domains + own profile on device A.
    let friend_ik = "02".to_string() + &"aa".repeat(32);
    svc_a.add_friend(&friend_ik, Some("Bob")).unwrap();
    svc_a
        .save_connected_app(ConnectedAppRecord {
            origin: "https://demo.app".into(),
            name: "Demo App".into(),
            connected_at: 1_700_000_000_000,
            expires_at: None,
            accept_incoming_funds: Some(true),
            origin_bound_in_app: false,
        })
        .unwrap();
    svc_a.set_auto_pay_settings("https://demo.app", true, 5.0, 24).unwrap();
    svc_a.record_app_activity(&acct_a, json!({
        "id": "act-sync-1",
        "kind": "sent",
        "sats": 500,
        "title": "Synced Activity",
        "at": 1_700_000_001_000i64
    }));
    svc_a
        .save_public_identity_profile(&acct_a, &acct_a.identity_key, "Alice Sync", "Hello bio", None)
        .unwrap();

    // Export from device A and import into a fresh device B DurableStore.
    let doc = export_account_metadata(
        &svc_a.durable,
        &acct_a.chain,
        acct_a.account_index,
        &acct_a.identity_key,
    );
    assert!(doc.friends.as_ref().is_some_and(|v| v.len() == 1));
    assert!(doc.connected_apps.as_ref().is_some_and(|v| v.len() == 1));
    assert!(doc.auto_pay.as_ref().is_some_and(|m| !m.is_empty()));
    assert!(doc.activity.as_ref().is_some_and(|v| v.iter().any(|r| r["id"] == "act-sync-1")));
    assert!(doc.own_identity_profile.is_some());

    let svc_b = AppServices::open_in(dir_b.clone(), true).unwrap();
    let (_merged, changed) = import_account_metadata(
        &svc_b.durable,
        &acct_a.chain,
        acct_a.account_index,
        &acct_a.identity_key,
        &doc,
    )
    .unwrap();
    assert!(changed);

    // Device B reads own profile + app activity directly from canonical keys.
    let prof_b = svc_b
        .account_profile_for(&acct_a.chain, acct_a.account_index, &acct_a.identity_key)
        .expect("own profile must hydrate on device B");
    assert_eq!(prof_b.name, "Alice Sync");
    assert_eq!(prof_b.description, "Hello bio");
    let acts_b = svc_b.read_app_activity_rows(&acct_a);
    assert!(acts_b.iter().any(|r| r["id"] == "act-sync-1"));

    let _ = fs::remove_dir_all(&dir_a);
    let _ = fs::remove_dir_all(&dir_b);
}

#[test]
fn swap_exolix_array_merge_preserves_remote_records_against_empty_local() {
    use handcash_app::account_metadata::{
        export_account_metadata, merge_account_metadata_documents,
    };

    let dir = temp_dir("swap-merge");
    let svc = AppServices::open_in(dir.clone(), true).unwrap();
    let (acct, _) = svc.create_vault("swapper", "supersecret123", "test").unwrap();

    let mut local = export_account_metadata(
        &svc.durable,
        &acct.chain,
        acct.account_index,
        &acct.identity_key,
    );
    let mut remote = local.clone();
    local.swap_exolix = Some(json!([]));
    remote.swap_exolix = Some(json!([{
        "id": "ex-1",
        "status": "complete",
        "createdAt": 1_700_000_000_000i64
    }]));

    let merged = merge_account_metadata_documents(&local, &remote);
    let arr = merged
        .swap_exolix
        .as_ref()
        .and_then(|v| v.as_array())
        .expect("merged swap_exolix must be an array");
    assert_eq!(arr.len(), 1, "remote swap record must not be clobbered by empty local []");
    assert_eq!(arr[0]["id"].as_str(), Some("ex-1"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sync_scope_guard_updates_snapshot_indicators_and_clears_on_drop() {
    let dir = temp_dir("sync-guard");
    let svc = AppServices::open_in(dir.clone(), true).unwrap();
    let (_acct, _) = svc.create_vault("dana", "supersecret123", "test").unwrap();

    assert!(!svc.read_snapshot().sync.any_syncing());
    {
        let _guard = svc.begin_sync_scope(true, true, true, false, false);
        let snap = svc.read_snapshot();
        assert!(snap.sync.syncing_balance);
        assert!(snap.sync.syncing_activity);
        assert!(snap.sync.syncing_profile);
        assert!(!snap.sync.syncing_items);
        assert!(snap.sync.any_syncing());
    }
    let after = svc.read_snapshot();
    assert!(!after.sync.any_syncing(), "SyncScopeGuard must clear all flags on drop");

    let _ = fs::remove_dir_all(&dir);
}
