// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 100% Pure-Rust HandCash Desktop wallet built on Aeon UI + Dioxus Native.

#[cfg(test)]
mod aeon_adherence;
#[cfg(test)]
mod beta_p0_tests;
pub mod account_metadata;
pub mod activity_display;
pub mod app_identity_auth;
pub mod arc_usd;
pub mod bnt_native;
pub mod brc100_native;
pub mod browser_tabs;
pub mod coin_market;
pub mod coin_tx;
pub mod coin_wallet;
pub mod css_scope;
pub mod dev_keys;
pub mod device_peer;
pub mod direct_offer_native;
pub mod embedded_webview;
pub mod handle_card_3d;
pub mod handle_market_native;
pub mod health;
pub mod icons;
pub mod legacy_import;
pub mod machines;
pub mod market_native;
pub mod media_cache;
pub mod messagebox;
pub mod multicoin;
pub mod native_media_auth;
#[cfg(feature = "aeon")]
pub mod native_ui;
pub mod maker_track_record;
pub mod swap_service;
pub mod swap_settle;
pub mod native_services;
pub mod notes;
pub mod p2p_chat_calls;
#[cfg(test)]
mod parity;
pub mod platform;
pub mod scan_login;
pub mod service_directory;
#[cfg(feature = "aeon-servo")]
pub mod servo_browser;
pub mod shell;
pub mod solana;
pub mod solana_bridge;
pub mod sound;
pub mod startup;
pub mod state;
pub mod storage_registry;
pub mod support;
pub mod theme;
pub mod ui;
pub mod ui_helpers;
pub mod vault_rotation;
pub mod wrap_backing;
#[cfg(feature = "aeon")]
pub mod ux_simulator;

pub use startup::{HandCashBootstrapApp, StartupHandle, StartupPhase};
pub use state::{AppServices, SessionSummary, WalletSnapshot, APP_VERSION};
pub use ui::HandCashApp;

#[cfg(test)]
mod tests {
    use super::*;
    use dioxus::prelude::*;
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-native-app-{tag}-{nanos}"))
    }

    fn render_with_services(services: Arc<AppServices>) -> String {
        let mut dom = VirtualDom::new(HandCashApp);
        dom.provide_root_context(services);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn renders_onboarding_and_unlocked_dashboard_with_aeon_ui() {
        let _perm_lock = brc100_native::lock_pending_permissions_for_test();
        let dir = temp_dir("ssr");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();

        let html_onboarding = render_with_services(Arc::clone(&svc));
        assert!(html_onboarding.contains("class=\"app-shell\""));
        assert!(html_onboarding.contains("data-aeon-scope=\"auth-shell\""));
        assert!(html_onboarding.contains("Create new wallet"));
        assert!(html_onboarding.contains("Sign in"));

        let (summary, phrase) = svc.create_vault("alice", "supersecret123", "main").unwrap();
        assert_eq!(summary.handle, "alice");
        assert!(phrase.is_some());

        let html_unlocked = render_with_services(Arc::clone(&svc));
        assert!(html_unlocked.contains("data-aeon-scope=\"dashboard\""));
        assert!(html_unlocked.contains("data-aeon-scope=\"wallet-hero\""));
        assert!(html_unlocked.contains("data-aeon-scope=\"fiat-currency\""));
        assert!(html_unlocked.contains("data-aeon-scope=\"wallet-account-menu\""));
        assert!(html_unlocked.contains("data-aeon-scope=\"wallet-nav\""));
        assert!(html_unlocked.contains("data-aeon-scope=\"dashboard-side\""));
        assert!(html_unlocked.contains("data-aeon-scope=\"what-is-bsv\""));
        assert!(html_unlocked.contains("Filters"));
        // TS `walletIdentityChip`: no claimed handle → short identity key, not the vault name.
        let ik = summary.identity_key.trim();
        let short_ik = format!("{}…{}", &ik[..8], &ik[ik.len() - 6..]);
        assert!(html_unlocked.contains(&short_ik));
        assert!(html_unlocked.contains("Copy pay address"));
        assert!(html_unlocked.contains("Your activity"));

        // Multi-account creation & switching
        let initial_accounts = svc.list_vault_accounts();
        assert_eq!(initial_accounts.len(), 1);
        let (created_row, switched_summary) = svc.create_vault_account().unwrap();
        assert_eq!(created_row.index, 1);
        assert_eq!(switched_summary.account_index, 1);
        assert_ne!(switched_summary.identity_key, summary.identity_key);
        assert_eq!(svc.list_vault_accounts().len(), 2);

        let back = svc.switch_vault_account(0).unwrap();
        assert_eq!(back.account_index, 0);
        assert_eq!(back.identity_key, summary.identity_key);

        // Fiat currency & FX formatting + collection view persistence
        svc.save_fiat_currency(machines::FiatCode::Eur);
        assert_eq!(svc.load_fiat_currency(), machines::FiatCode::Eur);
        let fx = state::FxRates::from_json_str(
            r#"{"perBsv":{"usd":50.0,"eur":45.0,"jpy":7500.0},"usdPerBsv":50.0,"fetchedAt":1700000000000}"#,
        )
        .unwrap();
        assert_eq!(
            fx.format_sats(100_000_000, machines::FiatCode::Usd)
                .as_deref(),
            Some("$50.00")
        );
        assert_eq!(
            fx.format_sats(100_000_000, machines::FiatCode::Eur)
                .as_deref(),
            Some("€45.00")
        );
        assert_eq!(
            fx.format_sats(100_000_000, machines::FiatCode::Jpy)
                .as_deref(),
            Some("¥7,500")
        );
        svc.save_collection_view(machines::CollectionView::List);
        assert_eq!(svc.load_collection_view(), machines::CollectionView::List);

        // Authenticity order: only complete BRC-150 proofs display as verified
        assert_eq!(ui::collectables::authenticity_display("brc150").1, "brc150");
        assert_eq!(
            ui::collectables::authenticity_display("indexer").1,
            "unproven"
        );
        assert_eq!(
            ui::collectables::authenticity_display("unproven").1,
            "unproven"
        );

        // Friends CRUD persisted to account-scoped durable store
        let pk = "02".to_string() + &"c".repeat(64);
        let added = svc.add_friend(&pk, Some("Bob")).unwrap();
        assert_eq!(added.label, "Bob");
        assert_eq!(svc.list_friends().len(), 1);
        let renamed = svc.update_friend_label(&added.id, "Robert").unwrap();
        assert_eq!(renamed.label, "Robert");
        svc.remove_friend(&added.id).unwrap();
        assert!(svc.list_friends().is_empty());

        svc.lock();
        let html_locked = render_with_services(Arc::clone(&svc));
        assert!(html_locked.contains("Welcome back"));
        assert!(html_locked.contains("HandCash password"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_recipient_and_payment_filters_work() {
        use crate::machines::{
            classify_recipient, PaymentFilters, PaymentKindFilter, PaymentStatusFilter,
            PaymentTimeFilter, RecipientKind,
        };
        use handcash_storage::ActivityRow;

        assert!(matches!(
            classify_recipient("$alice"),
            Some(RecipientKind::Handle(h)) if h == "alice"
        ));
        let pk = "02".to_string() + &"a".repeat(64);
        assert!(matches!(
            classify_recipient(&pk),
            Some(RecipientKind::IdentityKey(_))
        ));
        assert!(matches!(
            classify_recipient(&format!("peerpay:{pk}")),
            Some(RecipientKind::PeerPay { .. })
        ));
        assert!(classify_recipient("not-a-valid-recipient").is_none());

        let now = state::now_ms();
        let row = ActivityRow {
            activity_id: "tx-1".into(),
            txid: Some("b".repeat(64)),
            kind: "payment".into(),
            direction: "out".into(),
            satoshis: -500,
            status: "completed".into(),
            title: "Sent BSV".into(),
            counterparty: Some("$bob".into()),
            app_origin: Some("wallet".into()),
            sort_ts_ms: now - 10_000,
        };
        let mut f = PaymentFilters::default();
        assert!(f.matches(&row, now));
        f.kind = PaymentKindFilter::Spent;
        f.status = PaymentStatusFilter::Success;
        f.time = PaymentTimeFilter::H24;
        assert!(f.matches(&row, now));
        assert_eq!(f.active_count(), 3);
        f.kind = PaymentKindFilter::Earned;
        assert!(!f.matches(&row, now));
    }

    #[test]
    fn brc100_direct_handler_enforces_lock_and_reserved_keys_and_signs() {
        let _perm_lock = brc100_native::lock_pending_permissions_for_test();
        let dir = temp_dir("brc100");
        let svc = std::sync::Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        let mut headers = HashMap::new();
        headers.insert("origin".to_string(), "https://demo.example".to_string());

        // Locked state
        let locked =
            brc100_native::handle_brc100_request(&svc, "POST", "/isAuthenticated", &headers, "{}");
        assert_eq!(locked.status, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&locked.body).unwrap()["authenticated"],
            false
        );

        let denied = brc100_native::handle_brc100_request(
            &svc,
            "POST",
            "/waitForAuthentication",
            &headers,
            "{}",
        );
        assert_eq!(denied.status, 401);

        // Unlock via create
        let (summary, _) = svc
            .create_vault("bob_test", "password1234", "main")
            .unwrap();

        // Unapproved origin is not yet authenticated
        let unapproved =
            brc100_native::handle_brc100_request(&svc, "POST", "/isAuthenticated", &headers, "{}");
        assert_eq!(
            serde_json::from_str::<Value>(&unapproved.body).unwrap()["authenticated"],
            false
        );

        let call_with_approvals = |path: &'static str, body: String, expected_actions: &[bool]| {
            let svc_bg = std::sync::Arc::clone(&svc);
            let h_bg = headers.clone();
            let worker = std::thread::spawn(move || {
                brc100_native::handle_brc100_request(&svc_bg, "POST", path, &h_bg, &body)
            });
            for &expect_action in expected_actions {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                loop {
                    if let Some(modal) = brc100_native::current_pending_permission() {
                        let (is_action, id) = match modal {
                            brc100_native::PendingPermissionModal::Connect(v) => (false, v.id),
                            brc100_native::PendingPermissionModal::Action(v) => (true, v.id),
                        };
                        assert_eq!(is_action, expect_action);
                        assert!(brc100_native::resolve_pending_permission(id, true));
                        break;
                    }
                    assert!(std::time::Instant::now() < deadline, "permission prompt not published for {path}");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            worker.join().unwrap()
        };

        let id_key = call_with_approvals(
            "/getPublicKey",
            json!({ "identityKey": true }).to_string(),
            &[false],
        );
        assert_eq!(id_key.status, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&id_key.body).unwrap()["publicKey"],
            summary.identity_key
        );

        let authed =
            brc100_native::handle_brc100_request(&svc, "POST", "/isAuthenticated", &headers, "{}");
        assert_eq!(
            serde_json::from_str::<Value>(&authed.body).unwrap()["authenticated"],
            true
        );

        // Reserved key protocol must be refused (403)
        let reserved = brc100_native::handle_brc100_request(
            &svc,
            "POST",
            "/getPublicKey",
            &headers,
            &json!({ "protocolID": [2, "account"], "keyID": "account-1" }).to_string(),
        );
        assert_eq!(reserved.status, 403);

        // Sign + verify round-trip (sensitive signing requires explicit action consent)
        let sign_res = call_with_approvals(
            "/createSignature",
            json!({
                "protocolID": [1, "handcash demo"],
                "keyID": "k1",
                "counterparty": "self",
                "data": [1, 2, 3, 4],
            })
            .to_string(),
            &[true],
        );
        assert_eq!(sign_res.status, 200);
        let sig = serde_json::from_str::<Value>(&sign_res.body).unwrap()["signature"].clone();

        let verify_res = brc100_native::handle_brc100_request(
            &svc,
            "POST",
            "/verifySignature",
            &headers,
            &json!({
                "protocolID": [1, "handcash demo"],
                "keyID": "k1",
                "counterparty": "self",
                "forSelf": true,
                "data": [1, 2, 3, 4],
                "signature": sig,
            })
            .to_string(),
        );
        assert_eq!(verify_res.status, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&verify_res.body).unwrap()["valid"],
            true
        );

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bootstrap_renders_aeon_loading_screen_real_phases_ready_and_error() {
        // 1. Loading phase renders before AppServices exist.
        let (_tx, rx) = tokio::sync::watch::channel(StartupPhase::Loading {
            label: "Opening wallet storage…",
            step: 1,
            total: 3,
        });
        let mut dom_loading = VirtualDom::new(HandCashBootstrapApp);
        dom_loading.provide_root_context(StartupHandle { rx });
        dom_loading.rebuild_in_place();
        let html_loading = dioxus_ssr::render(&dom_loading);
        assert!(html_loading.contains("data-aeon-scope=\"startup-loading\""));
        assert!(html_loading.contains("Opening wallet storage…"));
        assert!(html_loading.contains("role=\"progressbar\""));

        // 2. open_in_with_progress emits real ordered phases.
        let dir = temp_dir("bootstrap");
        let mut phases: Vec<(&'static str, u8, u8)> = Vec::new();
        let svc = AppServices::open_in_with_progress(dir.clone(), false, |label, step, total| {
            phases.push((label, step, total));
        })
        .unwrap();
        assert_eq!(phases.len(), 2);
        assert_eq!(phases[0].1, 1);
        assert_eq!(phases[1].1, 2);

        // 3. Ready phase hands off to HandCashApp.
        let (_tx_r, rx_r) = tokio::sync::watch::channel(StartupPhase::Ready(Arc::clone(&svc)));
        let mut dom_ready = VirtualDom::new(HandCashBootstrapApp);
        dom_ready.provide_root_context(StartupHandle { rx: rx_r });
        dom_ready.rebuild_in_place();
        let html_ready = dioxus_ssr::render(&dom_ready);
        assert!(html_ready.contains("data-aeon-scope=\"auth-shell\""));

        // 4. Failed phase renders explicit startup error.
        let (_tx_e, rx_e) = tokio::sync::watch::channel(StartupPhase::Failed("disk full".into()));
        let mut dom_err = VirtualDom::new(HandCashBootstrapApp);
        dom_err.provide_root_context(StartupHandle { rx: rx_e });
        dom_err.rebuild_in_place();
        let html_err = dioxus_ssr::render(&dom_err);
        assert!(html_err.contains("startup-error"));
        assert!(html_err.contains("disk full"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multicurrency_derivation_accepted_coins_receive_send_and_swaps_e2e() {
        use crate::machines::{FiatCode, MarketCoin, NavChild, ToastNotice};
        use crate::multicoin::validate_coin_address;
        use crate::state::{AcceptedCoins, FxRates};
        use crate::swap_service::SwapRecord;
        use crate::ui::swaps::{
            network_options_for, SwapDetailPanel, SwapDetailView, SwapOffersPanel, SwapPanel,
        };

        let dir = temp_dir("multi-swap-e2e");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("multiswap", "passphrase123", "main").unwrap();

        // 1. All 6 coins derive exact TS-parity addresses
        let bsv = svc.derive_account_coin_address(MarketCoin::Bsv).unwrap();
        let ltc = svc.derive_account_coin_address(MarketCoin::Ltc).unwrap();
        let bch = svc.derive_account_coin_address(MarketCoin::Bch).unwrap();
        let btc = svc.derive_account_coin_address(MarketCoin::Btc).unwrap();
        let doge = svc.derive_account_coin_address(MarketCoin::Doge).unwrap();
        let usdc = svc.derive_account_coin_address(MarketCoin::ArcUsd).unwrap();
        // BSV uses privacy-preserving rotating receive addresses ([2, "bsv receive address"]), never root address.
        assert!(bsv.starts_with('1') && bsv != summary.address);
        assert_eq!(bsv, crate::coin_wallet::current_bsv_receive_address(&svc).unwrap().0);
        assert!(ltc.starts_with("ltc1q"));
        assert!(bch.starts_with("bitcoincash:q"));
        assert!(btc.starts_with("bc1q"));
        assert!(doge.starts_with('D'));
        assert!(usdc.starts_with("0x") && usdc.len() == 42);
        // BTC refuses 1... addresses (BSV collision guard)
        assert!(validate_coin_address(MarketCoin::Btc, &bsv).is_err());
        assert!(validate_coin_address(MarketCoin::Btc, &btc).is_ok());

        // 2. AcceptedCoins gates Swap hero button, ticker dots, and NetworkPicker
        svc.save_accepted_coins(AcceptedCoins::Bitcoin);
        let html_btc = render_with_services(Arc::clone(&svc));
        assert!(!html_btc.contains("btn-icon wallet-action--swap"));
        assert!(!html_btc.contains("class=\"bsv-carousel-dots\""));
        assert_eq!(network_options_for(AcceptedCoins::Bitcoin).len(), 1);

        svc.save_accepted_coins(AcceptedCoins::All);
        let html_all = render_with_services(Arc::clone(&svc));
        assert!(html_all.contains("btn-icon wallet-action--swap"));
        assert!(html_all.contains("class=\"bsv-carousel-dots\""));
        assert_eq!(network_options_for(AcceptedCoins::All).len(), 6);

        // 3. ReceivePanel renders multi-coin addresses and hides PeerPay for non-BSV
        #[component]
        fn ReceiveCheck(profile: SessionSummary, coin: MarketCoin) -> Element {
            let toast = use_signal(|| Option::<ToastNotice>::None);
            rsx! {
                crate::ui::panels::ReceivePanel {
                    profile,
                    initial_coin: coin,
                    accepted_coins: AcceptedCoins::All,
                    toast,
                }
            }
        }
        let mut dom_ltc = VirtualDom::new_with_props(
            ReceiveCheck,
            ReceiveCheckProps {
                profile: summary.clone(),
                coin: MarketCoin::Ltc,
            },
        );
        dom_ltc.provide_root_context(Arc::clone(&svc));
        dom_ltc.rebuild_in_place();
        let html_ltc = dioxus_ssr::render(&dom_ltc);
        assert!(html_ltc.contains("Receive LTC"));
        assert!(html_ltc.contains(&ltc));
        assert!(!html_ltc.contains("receive-mode-toggle"));

        // 4. SwapRecord durable roundtrip + SwapPanel / SwapOffersPanel / SwapDetailPanel SSR
        svc.set_lab_enabled(crate::state::LabFeature::P2pAtomicSwaps, true);
        let rec = SwapRecord {
            id: "exo-e2e-1".into(),
            via: "exolix".into(),
            from: "bsv".into(),
            to: "ltc".into(),
            pay: "100000000".into(),
            receive: "55000000".into(),
            deposit_address: bsv.clone(),
            payout: ltc.clone(),
            stage: "paid".into(),
            status: "exchanging".into(),
            txid: Some("a".repeat(64)),
            payout_txid: None,
            error: None,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_001_000,
        };
        svc.save_swap_record(rec.clone());
        assert_eq!(svc.list_swap_records().len(), 1);

        #[component]
        fn SwapCheck(rec: SwapRecord) -> Element {
            let svc = use_context::<Arc<AppServices>>();
            let snap = svc.read_snapshot();
            let nav_child = use_signal(|| Option::<NavChild>::None);
            let toast = use_signal(|| Option::<ToastNotice>::None);
            let detail = SwapDetailView::from_record(&rec);
            rsx! {
                div {
                    SwapPanel {
                        snap,
                        initial_from: MarketCoin::Bsv,
                        fiat_code: FiatCode::Usd,
                        fx_rates: FxRates::default(),
                        nav_child,
                        toast,
                    }
                    SwapOffersPanel {}
                    SwapDetailPanel { view: Some(detail) }
                }
            }
        }
        let mut dom_swap = VirtualDom::new_with_props(SwapCheck, SwapCheckProps { rec });
        dom_swap.provide_root_context(Arc::clone(&svc));
        dom_swap.rebuild_in_place();
        let html_swap = dioxus_ssr::render(&dom_swap);
        assert!(html_swap.contains("data-aeon-scope=\"swap\""));
        assert!(html_swap.contains("Browse swap offers"));
        assert!(html_swap.contains("Recent swaps"));
        assert!(html_swap.contains("BSV → LTC"));
        assert!(html_swap.contains("data-aeon-scope=\"swap-offers\""));
        assert!(html_swap.contains("data-aeon-scope=\"swap-detail\""));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
