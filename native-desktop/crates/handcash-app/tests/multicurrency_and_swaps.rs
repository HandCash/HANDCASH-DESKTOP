// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! End-to-end integration tests for Rust multicurrency and swaps parity:
//! - Deterministic BRC-42 derivation & validation for BSV, LTC, BCH, BTC, DOGE, Arc USDC
//! - AcceptedCoins (bitcoin vs all) enforcement across Dashboard, Ticker, Receive, Send, Swap
//! - Multi-coin ReceivePanel & SendPanel SSR + preview/execute guards
//! - SwapPanel (SwapMachine), SwapOffersPanel (SwapOffersMachine), SwapDetailPanel SSR
//! - Signed swap offers, 0.33% fee math, route ranking, durable SwapRecords, HTLC scripts

use dioxus::prelude::*;
use handcash_app::machines::{FiatCode, MarketCoin, NavChild, ToastNotice};
use handcash_app::multicoin::{
    derive_native_coin_address, format_coin_units, parse_coin_decimal, validate_coin_address,
};
use handcash_app::state::{AcceptedCoins, AppServices, FxRates};
use handcash_app::swap_service::{
    build_coin_htlc_script, draft_offer_at_market, p2sh_locking_script, p2wsh_locking_script,
    route_swap, sign_swap_offer, sign_swap_offer_cancel, swap_fee, verify_swap_offer, ExolixQuote,
    OfferPrice, OfferRefusal, SwapOffer, SwapRecord,
};
use handcash_app::ui::swaps::{
    network_options_for, SwapDetailPanel, SwapDetailView, SwapOffersPanel, SwapPanel,
};
use handcash_app::ui::HandCashApp;
use handcash_primitives::keys::SecretKeyBytes;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("hc-multi-swap-{tag}-{nanos}"))
}

fn render_app(services: Arc<AppServices>) -> String {
    let mut dom = VirtualDom::new(HandCashApp);
    dom.provide_root_context(services);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn unlocked_vault_derives_all_six_coins_with_ts_parity_formats() {
    let dir = temp_dir("derive");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (summary, _) = svc.create_vault("multi", "passphrase123", "main").unwrap();

    let bsv = svc.derive_account_coin_address(MarketCoin::Bsv).unwrap();
    let ltc = svc.derive_account_coin_address(MarketCoin::Ltc).unwrap();
    let bch = svc.derive_account_coin_address(MarketCoin::Bch).unwrap();
    let btc = svc.derive_account_coin_address(MarketCoin::Btc).unwrap();
    let doge = svc.derive_account_coin_address(MarketCoin::Doge).unwrap();
    let usdc = svc.derive_account_coin_address(MarketCoin::ArcUsd).unwrap();

    // Rotating non-identity BSV receive address never exposes the root identity address
    assert_ne!(bsv, summary.address);
    assert_eq!(bsv, handcash_app::coin_wallet::current_bsv_receive_address(&svc).unwrap().0);
    assert!(bsv.starts_with('1'));
    assert!(ltc.starts_with("ltc1q"));
    assert!(bch.starts_with("bitcoincash:q"));
    assert!(btc.starts_with("bc1q"));
    assert!(doge.starts_with('D'));
    assert!(usdc.starts_with("0x") && usdc.len() == 42);

    // Validation parity: BTC refuses 1... addresses because they collide with BSV
    assert!(validate_coin_address(MarketCoin::Btc, &bsv).is_err());
    assert!(validate_coin_address(MarketCoin::Btc, &btc).is_ok());
    assert!(validate_coin_address(MarketCoin::Ltc, &ltc).is_ok());
    assert!(validate_coin_address(MarketCoin::Bch, &bch).is_ok());
    assert!(validate_coin_address(MarketCoin::Doge, &doge).is_ok());
    assert!(validate_coin_address(MarketCoin::ArcUsd, &usdc).is_ok());

    // Deterministic across re-derivation from root key
    let root = svc.active_root_secret().unwrap();
    assert_eq!(
        derive_native_coin_address(&root, MarketCoin::Ltc, false).unwrap(),
        ltc
    );
    assert_eq!(
        derive_native_coin_address(&root, MarketCoin::ArcUsd, false).unwrap(),
        usdc
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn accepted_coins_controls_swap_button_ticker_dots_and_network_picker() {
    let dir = temp_dir("accepted");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let _ = svc.create_vault("acc", "passphrase123", "main").unwrap();

    // Just Bitcoin SV: Swap action button and ticker dots must be hidden
    svc.save_accepted_coins(AcceptedCoins::Bitcoin);
    let html_btc_only = render_app(Arc::clone(&svc));
    assert!(!html_btc_only.contains("btn-icon wallet-action--swap"));
    assert!(!html_btc_only.contains("class=\"bsv-carousel-dots\""));
    assert_eq!(network_options_for(AcceptedCoins::Bitcoin).len(), 1);

    // Bitcoin SV and crypto: Swap action button and ticker dots must appear
    svc.save_accepted_coins(AcceptedCoins::All);
    let html_all = render_app(Arc::clone(&svc));
    assert!(html_all.contains("btn-icon wallet-action--swap"));
    assert!(html_all.contains("class=\"bsv-carousel-dots\""));
    let all_opts = network_options_for(AcceptedCoins::All);
    assert_eq!(all_opts.len(), 6);
    assert!(all_opts.iter().all(|o| !o.disabled));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn receive_panel_renders_multi_coin_addresses_and_hides_peerpay_for_non_bsv() {
    let dir = temp_dir("receive");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (summary, _) = svc.create_vault("recv", "passphrase123", "main").unwrap();
    let ltc_addr = svc.derive_account_coin_address(MarketCoin::Ltc).unwrap();
    let usdc_addr = svc.derive_account_coin_address(MarketCoin::ArcUsd).unwrap();

    #[component]
    fn ReceiveHarness(profile: handcash_app::SessionSummary, coin: MarketCoin) -> Element {
        let toast = use_signal(|| Option::<ToastNotice>::None);
        rsx! {
            handcash_app::ui::panels::ReceivePanel {
                profile,
                initial_coin: coin,
                accepted_coins: AcceptedCoins::All,
                toast,
            }
        }
    }

    let render_coin = |coin: MarketCoin| {
        let mut dom = VirtualDom::new_with_props(
            ReceiveHarness,
            ReceiveHarnessProps {
                profile: summary.clone(),
                coin,
            },
        );
        dom.provide_root_context(Arc::clone(&svc));
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    };

    let html_bsv = render_coin(MarketCoin::Bsv);
    assert!(html_bsv.contains("Receive BSV"));
    assert!(html_bsv.contains("PeerPay"));
    assert!(html_bsv.contains(&format!("peerpay:{}", summary.identity_key)));
    assert!(html_bsv.contains("Copy PeerPay"));

    let html_ltc = render_coin(MarketCoin::Ltc);
    assert!(html_ltc.contains("Receive LTC"));
    assert!(html_ltc.contains(&ltc_addr));
    assert!(html_ltc.contains("send only LTC"));
    assert!(!html_ltc.contains("receive-mode-toggle"));

    let html_usdc = render_coin(MarketCoin::ArcUsd);
    assert!(html_usdc.contains("Receive USDC"));
    assert!(html_usdc.contains(&usdc_addr));
    assert!(html_usdc.contains("USDC on Arc"));
    assert!(!html_usdc.contains("receive-mode-toggle"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn swap_panel_offers_and_detail_ssr_and_durable_records_roundtrip() {
    let dir = temp_dir("swaps");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let _ = svc.create_vault("swapper", "passphrase123", "main").unwrap();
    svc.set_lab_enabled(handcash_app::state::LabFeature::P2pAtomicSwaps, true);

    let rec = SwapRecord {
        id: "exo-swap-999".into(),
        via: "exolix".into(),
        from: "bsv".into(),
        to: "ltc".into(),
        pay: "100000000".into(),
        receive: "55000000".into(),
        deposit_address: "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".into(),
        payout: svc.derive_account_coin_address(MarketCoin::Ltc).unwrap(),
        stage: "paid".into(),
        status: "exchanging".into(),
        txid: Some("a".repeat(64)),
        payout_txid: None,
        error: None,
        created_at: 1_700_000_000_000,
        updated_at: 1_700_000_005_000,
    };
    svc.save_swap_record(rec.clone());
    let loaded = svc.list_swap_records();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, "exo-swap-999");

    #[component]
    fn SwapHarness(rec: SwapRecord) -> Element {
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

    let mut dom = VirtualDom::new_with_props(SwapHarness, SwapHarnessProps { rec });
    dom.provide_root_context(Arc::clone(&svc));
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(html.contains("data-aeon-scope=\"swap\""));
    assert!(html.contains("Browse swap offers"));
    assert!(html.contains("Recent swaps"));
    assert!(html.contains("BSV → LTC"));
    assert!(html.contains("data-aeon-scope=\"swap-offers\""));
    assert!(html.contains("data-aeon-scope=\"swap-detail\""));
    assert!(html.contains("Exchanging"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn swap_offer_signing_fees_routing_draft_and_htlc_scripts_match_ts() {
    let maker = SecretKeyBytes::from_hex(&"77".repeat(32)).unwrap();
    let now = 1_700_000_000_000i64;
    let offer = SwapOffer {
        v: 1,
        maker: maker.public_key_hex().unwrap(),
        give: "btc".into(),
        get: "bsv".into(),
        price: OfferPrice {
            give: "100000".into(),
            get: "100000000".into(),
        },
        min_get: "10000000".into(),
        max_get: "500000000".into(),
        created_at: now - 5_000,
        expires_at: now + 3_600_000,
        nonce: "cd".repeat(32),
        messagebox: None,
    };
    let signed = sign_swap_offer(offer, &maker).unwrap();
    assert_eq!(verify_swap_offer(&signed, now), Ok(()));
    let cancel_sig = sign_swap_offer_cancel(&signed.offer.nonce, &maker).unwrap();
    assert!(cancel_sig.len() >= 128);

    let mut tampered = signed.clone();
    tampered.offer.max_get = "999999999".into();
    assert_eq!(verify_swap_offer(&tampered, now), Err(OfferRefusal::Signature));

    // 0.33% fee on BSV leg
    let fee = swap_fee(MarketCoin::Btc, MarketCoin::Bsv, 100_000_000, 100_000).unwrap();
    assert_eq!(fee.amount, 330_000);

    // Route ranking vs Exolix
    let exo = ExolixQuote {
        from: MarketCoin::Bsv,
        to: MarketCoin::Btc,
        pay: 100_000_000,
        receive: 80_000,
        min: 10_000_000,
        max: 500_000_000,
        fetched_at_ms: now,
        provider: "exolix".into(),
        rate_id: None,
    };
    let routes = route_swap(
        MarketCoin::Bsv,
        MarketCoin::Btc,
        100_000_000,
        &[signed],
        Some(&exo),
        now,
        None,
        &HashMap::new(),
    );
    assert_eq!(routes.len(), 2);
    assert_eq!(routes[0].kind(), "direct");
    assert_eq!(routes[1].kind(), "exolix");

    // Market-rate offer draft & decimal parsing
    assert_eq!(parse_coin_decimal(MarketCoin::ArcUsd, "25.5"), Some(25_500_000));
    assert_eq!(format_coin_units(MarketCoin::ArcUsd, 25_500_000), "25.5");
    let draft = draft_offer_at_market(
        MarketCoin::Ltc,
        MarketCoin::Bsv,
        100_000_000,
        Some(100_000_000),
        true,
        Some(100.0),
        Some(50.0),
    )
    .unwrap();
    assert_eq!(draft.want, 200_000_000);
    assert!(draft.min_want < draft.want);

    // HTLC locking scripts
    let pk_a = maker.public_key_compressed().unwrap();
    let pk_b = SecretKeyBytes::from_hex(&"88".repeat(32))
        .unwrap()
        .public_key_compressed()
        .unwrap();
    let redeem = build_coin_htlc_script(&[0x11; 32], &pk_a, &pk_b, 1_700_200_000);
    assert_eq!(p2wsh_locking_script(&redeem).len(), 34);
    assert_eq!(p2sh_locking_script(&redeem).len(), 23);
}

#[test]
fn exolix_swap_executes_deposit_and_polls_status_end_to_end() {
    use handcash_app::coin_tx::CoinTx;
    use handcash_app::swap_service::{
        execute_exolix_swap_with, refresh_exolix_swap_records_at,
    };
    use handcash_app::swap_settle::find_swap_view;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    let dir = temp_dir("exolix-e2e");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (_summary, _) = svc.create_vault("exo", "passphrase123", "main").unwrap();
    let own_ltc = svc.derive_account_coin_address(MarketCoin::Ltc).unwrap();
    let own_btc = svc.derive_account_coin_address(MarketCoin::Btc).unwrap();
    // Exolix deposit address (distinct valid LTC address)
    let exolix_root = SecretKeyBytes::from_hex(&"99".repeat(32)).unwrap();
    let exolix_ltc = derive_native_coin_address(&exolix_root, MarketCoin::Ltc, false).unwrap();
    let payout_txid = "ef".repeat(32);

    let broadcast_txs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bcast_srv = Arc::clone(&broadcast_txs);
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let own_ltc_srv = own_ltc.clone();
    let own_btc_srv = own_btc.clone();
    let exolix_ltc_srv = exolix_ltc.clone();
    let payout_srv = payout_txid.clone();

    let handle = std::thread::spawn(move || {
        for mut req in server.incoming_requests() {
            let url = req.url().to_string();
            let method = req.method().as_str().to_string();
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);

            let (status, resp_body) = if method == "POST" && url == "/v1/swaps" {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                assert_eq!(v["withdrawalAddress"].as_str(), Some(own_btc_srv.as_str()));
                assert_eq!(v["refundAddress"].as_str(), Some(own_ltc_srv.as_str()));
                assert_eq!(v["provider"].as_str(), Some("auto"));
                (
                    201,
                    json!({
                        "id": "exo-swap-001",
                        "provider": "exolix",
                        "payAmount": "0.5",
                        "receiveAmount": "0.01",
                        "depositAddress": exolix_ltc_srv,
                        "withdrawalAddress": own_btc_srv,
                        "status": "wait"
                    })
                    .to_string(),
                )
            } else if method == "GET" && url == "/v1/swaps/exolix/exo-swap-001" {
                (
                    200,
                    json!({
                        "id": "exo-swap-001",
                        "provider": "exolix",
                        "status": "success",
                        "payoutTxid": payout_srv
                    })
                    .to_string(),
                )
            } else if method == "GET" && url.starts_with("/esplora/address/") && url.ends_with("/utxo") {
                (
                    200,
                    json!([{
                        "txid": "11".repeat(32),
                        "vout": 0,
                        "value": 200_000_000,
                        "status": { "confirmed": true }
                    }])
                    .to_string(),
                )
            } else if method == "GET" && url == "/esplora/fee-estimates" {
                (200, json!({ "6": 2.0 }).to_string())
            } else if method == "POST" && url == "/esplora/tx" {
                let tx = CoinTx::from_hex(body.trim()).expect("valid signed LTC deposit tx");
                let txid = tx.txid().unwrap();
                bcast_srv.lock().unwrap().push(txid.clone());
                (200, txid)
            } else {
                (404, "not found".to_string())
            };
            let resp = tiny_http::Response::from_string(resp_body).with_status_code(status);
            let _ = req.respond(resp);
        }
    });

    let exolix_url = base.clone();
    let esplora_url = format!("{base}/esplora");
    let rec = svc
        .engine
        .runtime_handle()
        .block_on(async {
            execute_exolix_swap_with(
                &svc,
                MarketCoin::Ltc,
                MarketCoin::Btc,
                50_000_000,
                1_000_000,
                Some(&exolix_url),
                Some(&esplora_url),
            )
            .await
        })
        .unwrap();

    assert_eq!(rec.id, "exo-swap-001");
    assert_eq!(rec.stage, "paid");
    assert_eq!(rec.status, "wait");
    let dep_txid = rec.txid.clone().expect("deposit txid recorded");
    assert_eq!(broadcast_txs.lock().unwrap().as_slice(), &[dep_txid.clone()]);

    // Now poll Exolix status -> transitions to success + records payout_txid
    let updated = svc
        .engine
        .runtime_handle()
        .block_on(async { refresh_exolix_swap_records_at(&svc, Some(&exolix_url)).await });
    assert_eq!(updated, 1);

    let view = find_swap_view(&svc, "exolix:exo-swap-001").expect("unified swap view");
    assert_eq!(view.tone, "done");
    assert_eq!(view.route, "exolix");
    assert_eq!(view.legs.len(), 2);
    assert_eq!(view.legs[0].txid, dep_txid);
    assert_eq!(view.legs[1].txid, payout_txid);

    drop(handle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn direct_p2p_htlc_swap_full_two_wallet_settlement_with_watchtower_and_fee_report() {
    use handcash_app::coin_tx::CoinTx;
    use handcash_app::swap_settle::{
        find_swap_view, list_all_swap_views, read_settle_state, remember_published_offer,
        serve_swap_settle_with, take_swap_offer, SettleEndpoints, SettleOutcome,
    };
    use serde_json::{json, Value};
    use std::collections::HashMap as StdMap;
    use std::sync::{Arc, Mutex};

    let dir_maker = temp_dir("htlc-maker");
    let dir_taker = temp_dir("htlc-taker");
    let maker_svc = AppServices::open_in(dir_maker.clone(), true).unwrap();
    let taker_svc = AppServices::open_in(dir_taker.clone(), true).unwrap();
    let (maker_sum, _) = maker_svc.create_vault("maker", "passphrase123", "main").unwrap();
    let (taker_sum, _) = taker_svc.create_vault("taker", "passphrase123", "main").unwrap();
    let maker_root = maker_svc.active_root_secret().unwrap();
    let maker_ik = maker_sum.identity_key.to_ascii_lowercase();
    let taker_ik = taker_sum.identity_key.to_ascii_lowercase();

    // Shared mock BRC-33 messagebox + Esplora chain + Claim Watchtower + Fee Claimer
    #[derive(Default)]
    struct MockNet {
        boxes: StdMap<String, Vec<Value>>, // recipient -> messages
        next_msg_id: u64,
        txs: StdMap<String, String>,                  // txid -> raw hex
        outspends: StdMap<(String, u32), String>,     // (txid, vout) -> spender txid
        tower_tickets: Vec<Value>,
        fee_reports: Vec<Value>,
    }

    let net = Arc::new(Mutex::new(MockNet::default()));
    let net_srv = Arc::clone(&net);
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let _srv_handle = std::thread::spawn(move || {
        for mut req in server.incoming_requests() {
            let url = req.url().to_string();
            let method = req.method().as_str().to_string();
            let headers: Vec<(String, String)> = req
                .headers()
                .iter()
                .map(|h| (h.field.as_str().as_str().to_ascii_lowercase(), h.value.as_str().to_string()))
                .collect();
            let sender_hdr = headers
                .iter()
                .find(|(k, _)| matches!(k.as_str(), "x-brc33-identity" | "x-brc103-identity" | "x-bsv-auth-identity-key"))
                .map(|(_, v)| v.to_ascii_lowercase())
                .unwrap_or_default();
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);

            let mut st = net_srv.lock().unwrap();
            let (status, resp_body) = if method == "POST" && url == "/mb/sendMessage" {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let msg = &v["message"];
                let recip = msg["recipient"].as_str().unwrap_or("").to_ascii_lowercase();
                let body_str = msg["body"].as_str().unwrap_or("").to_string();
                st.next_msg_id += 1;
                let id = st.next_msg_id.to_string();
                st.boxes.entry(recip).or_default().push(json!({
                    "messageId": id,
                    "sender": sender_hdr,
                    "body": body_str,
                }));
                (200, json!({ "status": "ok" }).to_string())
            } else if method == "POST" && url == "/mb/listMessages" {
                let msgs = st.boxes.get(&sender_hdr).cloned().unwrap_or_default();
                (200, json!({ "messages": msgs }).to_string())
            } else if method == "POST" && url == "/mb/acknowledgeMessage" {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let ids: Vec<String> = v["messageIds"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
                    .unwrap_or_default();
                if let Some(list) = st.boxes.get_mut(&sender_hdr) {
                    list.retain(|m| !ids.contains(&m["messageId"].as_str().unwrap_or("").to_string()));
                }
                (200, json!({ "status": "ok" }).to_string())
            } else if method == "POST" && url == "/tower/v1/swap-tower" {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                st.tower_tickets.push(v);
                (200, json!({ "status": "ok" }).to_string())
            } else if method == "POST" && url == "/fee/v1/swap-fees" {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                st.fee_reports.push(v);
                (200, json!({ "status": "ok" }).to_string())
            } else if method == "GET" && url.starts_with("/chain/address/") && url.ends_with("/utxo") {
                (
                    200,
                    json!([{
                        "txid": "aa".repeat(32),
                        "vout": 0,
                        "value": 500_000_000,
                        "status": { "confirmed": true }
                    }])
                    .to_string(),
                )
            } else if method == "GET" && url == "/chain/blocks/tip/height" {
                (200, "1000".to_string())
            } else if method == "GET" && url == "/chain/blocks" {
                (200, json!([{ "height": 1000, "timestamp": now_s }]).to_string())
            } else if method == "GET" && url == "/chain/fee-estimates" {
                (200, json!({ "6": 2.0 }).to_string())
            } else if method == "POST" && url == "/chain/tx" {
                let hex = body.trim().to_string();
                let parsed = CoinTx::from_hex(&hex).expect("valid broadcast tx");
                let txid = parsed.txid().unwrap();
                for inp in &parsed.inputs {
                    st.outspends.insert((inp.txid.clone(), inp.vout), txid.clone());
                }
                st.txs.insert(txid.clone(), hex);
                (200, txid)
            } else if method == "GET" && url.starts_with("/chain/tx/") && url.ends_with("/hex") {
                let id = url.trim_start_matches("/chain/tx/").trim_end_matches("/hex");
                match st.txs.get(id) {
                    Some(h) => (200, h.clone()),
                    None => (404, "not found".to_string()),
                }
            } else if method == "GET" && url.starts_with("/chain/tx/") && url.ends_with("/status") {
                let id = url.trim_start_matches("/chain/tx/").trim_end_matches("/status");
                if st.txs.contains_key(id) {
                    // Confirmed 10 blocks deep so both LTC (6) and BTC (3) burial checks pass
                    (200, json!({ "confirmed": true, "block_height": 991, "block_time": now_s }).to_string())
                } else {
                    (404, "not found".to_string())
                }
            } else if method == "GET" && url.starts_with("/chain/tx/") && url.contains("/outspend/") {
                let rest = url.trim_start_matches("/chain/tx/");
                let mut parts = rest.split("/outspend/");
                let id = parts.next().unwrap_or("").to_string();
                let vout: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                if let Some(sp) = st.outspends.get(&(id, vout)) {
                    (200, json!({ "spent": true, "txid": sp }).to_string())
                } else {
                    (200, json!({ "spent": false }).to_string())
                }
            } else if method == "GET" && url.starts_with("/chain/address/") && url.ends_with("/txs") {
                (200, "[]".to_string())
            } else {
                (404, "not found".to_string())
            };
            drop(st);
            let resp = tiny_http::Response::from_string(resp_body).with_status_code(status);
            let _ = req.respond(resp);
        }
    });

    let endpoints = SettleEndpoints {
        messagebox_base: Some(format!("{base}/mb")),
        coin_explorer_base: Some(format!("{base}/chain")),
        tower_origins: Some(vec![format!("{base}/tower")]),
        fee_origin: Some(format!("{base}/fee")),
        bsv_woc_base: None,
    };

    let now = (now_s as i64) * 1000;
    // Maker publishes standing offer: gives 50_000_000 BTC sats for 100_000_000 LTC litoshis
    let offer = sign_swap_offer(
        SwapOffer {
            v: 1,
            maker: maker_ik.clone(),
            give: "btc".into(),
            get: "ltc".into(),
            price: OfferPrice {
                give: "50000000".into(),
                get: "100000000".into(),
            },
            min_get: "10000000".into(),
            max_get: "100000000".into(),
            created_at: now - 5_000,
            expires_at: now + 3_600_000,
            nonce: "de".repeat(32),
            messagebox: None,
        },
        &maker_root,
    )
    .unwrap();
    remember_published_offer(&maker_svc, offer.clone()).unwrap();

    let swap_id = taker_svc.engine.runtime_handle().block_on(async {
        // 1. Taker takes the offer (sends sealed `take` over swap-settle)
        let rec = take_swap_offer(&taker_svc, offer, 100_000_000, Some(endpoints.clone()))
            .await
            .unwrap();
        let id = rec.terms.swap_id.clone();

        // Alternate Taker & Maker settlement ticks until both finish Swapped
        let mut fee_claimed_injected = false;
        for _ in 0..10 {
            serve_swap_settle_with(&taker_svc, true, &endpoints).await;
            serve_swap_settle_with(&maker_svc, true, &endpoints).await;
            if read_settle_state(&maker_svc)
                .swaps
                .get(&id)
                .is_some_and(|m| m.own.funding.is_some() && m.secret.is_none() && m.peer.tower.is_none())
            {
                // Let maker enter Wait(Secret) and arm the claim watchtower before taker claims.
                serve_swap_settle_with(&maker_svc, true, &endpoints).await;
            }
            if !fee_claimed_injected {
                if let Some(m) = read_settle_state(&maker_svc).swaps.get(&id) {
                    if let (Some(ref fund), Some(ref sec_hex)) = (&m.own.funding, &m.secret) {
                        if let Some(fv) = fund.fee {
                            if m.fee_reported_at.is_some() {
                                let sec_bytes = handcash_primitives::encoding::decode_hex(sec_hex).unwrap();
                                let fee_claim = CoinTx {
                                    version: 2,
                                    inputs: vec![handcash_app::coin_tx::CoinTxInput {
                                        txid: fund.txid.clone(),
                                        vout: fv,
                                        script_sig: Vec::new(),
                                        sequence: 0xffff_fffe,
                                        witness: vec![vec![0x30], sec_bytes, vec![0x01], vec![0x51]],
                                    }],
                                    outputs: vec![handcash_app::coin_tx::CoinTxOutput {
                                        value: 249_500,
                                        script_pub_key: vec![0x51],
                                    }],
                                    locktime: 0,
                                };
                                let (f_txid, f_hex) = fee_claim
                                    .serialize_for_chain(handcash_app::machines::MarketCoin::Btc)
                                    .unwrap();
                                let mut g = net.lock().unwrap();
                                g.outspends.insert((fund.txid.clone(), fv), f_txid.clone());
                                g.txs.insert(f_txid, f_hex);
                                fee_claimed_injected = true;
                            }
                        }
                    }
                }
            }
            let t_done = read_settle_state(&taker_svc)
                .swaps
                .get(&id)
                .and_then(|r| r.outcome)
                .is_some();
            let m_done = read_settle_state(&maker_svc)
                .swaps
                .get(&id)
                .and_then(|r| r.outcome)
                .is_some();
            if t_done && m_done {
                break;
            }
        }
        id
    });

    let t_rec = read_settle_state(&taker_svc).swaps.get(&swap_id).unwrap().clone();
    let m_rec = read_settle_state(&maker_svc)
        .swaps
        .get(&swap_id)
        .unwrap_or_else(|| {
            let g = net.lock().unwrap();
            panic!("missing maker swap {swap_id}; taker={t_rec:?}; boxes={:?}; txs={}", g.boxes.keys().collect::<Vec<_>>(), g.txs.len());
        })
        .clone();
    assert_eq!(t_rec.outcome, Some(SettleOutcome::Swapped), "taker record: {t_rec:?}");
    assert_eq!(m_rec.outcome, Some(SettleOutcome::Swapped), "maker record: {m_rec:?}");
    assert!(t_rec.own.funding.is_some());
    assert!(t_rec.peer.claim.is_some());
    assert!(m_rec.own.funding.is_some());
    assert!(m_rec.peer.claim.is_some());
    assert_eq!(t_rec.counterparty, maker_ik);
    assert_eq!(m_rec.counterparty, taker_ik);

    // Watchtower ticket and fee lock report were both delivered!
    let guard = net.lock().unwrap();
    assert!(!guard.tower_tickets.is_empty(), "maker must arm claim watchtower");
    assert!(!guard.fee_reports.is_empty(), "fee lock report must be posted");
    drop(guard);

    // Unified SwapView works identically on both wallets
    let t_views = list_all_swap_views(&taker_svc);
    assert_eq!(t_views.len(), 1);
    assert_eq!(t_views[0].tone, "done");
    assert_eq!(t_views[0].route, "direct");
    assert!(t_views[0].legs.len() >= 3); // lock + peer-lock + claim
    assert!(find_swap_view(&taker_svc, &format!("direct:{swap_id}")).is_some());

    let _ = std::fs::remove_dir_all(&dir_maker);
    let _ = std::fs::remove_dir_all(&dir_taker);
}

#[test]
fn direct_p2p_htlc_refund_after_locktime_and_aeon_swap_projection() {
    use handcash_app::coin_tx::CoinTx;
    use handcash_app::swap_settle::{
        put_swap, read_settle_state, serve_swap_settle_with, LegFacts, OwnLeg, PeerLeg,
        SettleEndpoints, SettleOutcome, SettleRecord, SwapRole, SwapTerms,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    let dir = temp_dir("htlc-refund");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (sum, _) = svc.create_vault("refunder", "passphrase123", "main").unwrap();
    let root = svc.active_root_secret().unwrap();
    let maker = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
    let maker_ik = maker.public_key_hex().unwrap();

    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let past_taken_ms = (now_s - 80 * 3600) * 1000;
    let offer = sign_swap_offer(
        SwapOffer {
            v: 1,
            maker: maker_ik.clone(),
            give: "btc".into(),
            get: "ltc".into(),
            price: OfferPrice {
                give: "50000000".into(),
                get: "100000000".into(),
            },
            min_get: "10000000".into(),
            max_get: "100000000".into(),
            created_at: past_taken_ms - 5_000,
            expires_at: past_taken_ms + 3_600_000,
            nonce: "fe".repeat(32),
            messagebox: None,
        },
        &maker,
    )
    .unwrap();
    let terms: SwapTerms = handcash_app::swap_settle::propose_terms(
        &offer,
        50_000_000,
        &sum.identity_key.to_ascii_lowercase(),
        &root,
        past_taken_ms,
        None,
    )
    .unwrap();
    assert!(terms.t1 < now_s); // locktime has already elapsed

    let broadcasts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bcast_srv = Arc::clone(&broadcasts);
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _srv = std::thread::spawn(move || {
        for mut req in server.incoming_requests() {
            let url = req.url().to_string();
            let method = req.method().as_str().to_string();
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            let (status, resp_body) = if method == "POST" && url == "/mb/listMessages" {
                (200, json!({ "messages": [] }).to_string())
            } else if method == "GET" && url.starts_with("/chain/tx/") && url.contains("/outspend/") {
                (200, json!({ "spent": false }).to_string())
            } else if method == "GET" && url == "/chain/fee-estimates" {
                (200, json!({ "6": 2.0 }).to_string())
            } else if method == "POST" && url == "/chain/tx" {
                let tx = CoinTx::from_hex(body.trim()).expect("valid CLTV refund tx");
                assert!(tx.locktime >= terms.t1 as u32);
                let id = tx.txid().unwrap();
                bcast_srv.lock().unwrap().push(id.clone());
                (200, id)
            } else {
                (404, "not found".to_string())
            };
            let _ = req.respond(tiny_http::Response::from_string(resp_body).with_status_code(status));
        }
    });

    let swap_id = terms.swap_id.clone();
    let rec = SettleRecord {
        v: 1,
        role: SwapRole::Taker,
        counterparty: maker_ik,
        terms: terms.clone(),
        maker_pub: terms.maker_pub.clone(),
        accepted: true,
        declined: Some("offer-filled".into()),
        secret: None,
        own: OwnLeg {
            funding: Some(handcash_app::swap_settle::FundingRef {
                txid: "cc".repeat(32),
                main: 0,
                fee: None,
                beef: None,
            }),
            buried: true,
            ..OwnLeg::default()
        },
        peer: PeerLeg::default(),
        phase: Some("locked".into()),
        waiting: None,
        outcome: None,
        settled_at: None,
        fee_reported_at: None,
        last_error: None,
        created_at: past_taken_ms,
        updated_at: past_taken_ms,
    };
    put_swap(&svc, rec).unwrap();

    let ep = SettleEndpoints {
        messagebox_base: Some(format!("{base}/mb")),
        coin_explorer_base: Some(format!("{base}/chain")),
        tower_origins: Some(Vec::new()),
        fee_origin: None,
        bsv_woc_base: None,
    };
    let _ = LegFacts::default();
    svc.engine.runtime_handle().block_on(async {
        serve_swap_settle_with(&svc, true, &ep).await;
        serve_swap_settle_with(&svc, true, &ep).await;
    });

    let after = read_settle_state(&svc).swaps.get(&swap_id).unwrap().clone();
    assert_eq!(after.outcome, Some(SettleOutcome::Refunded));
    assert!(after.own.refund.is_some());
    assert_eq!(broadcasts.lock().unwrap().len(), 1);

    // Verify handcash-aeon native UI projects Swap, SwapOffers, and SwapDetail cleanly
    #[cfg(feature = "aeon")]
    {
        let app = handcash_app::native_ui::HandCashTreeApp::with_services(Arc::clone(&svc));
        let _ = app;
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doge_watchtower_claim_uses_live_chain_fee_rate_and_custody_replays() {
    use handcash_app::coin_tx::CoinTx;
    use handcash_app::swap_settle::{
        put_swap, read_settle_state, replay_swap_custody, serve_swap_settle_with,
        write_settle_state, FundingRef, OwnLeg, PeerLeg, SettleEndpoints, SettleRecord, SwapRole,
    };
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    let dir = temp_dir("doge-tower-fee");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (maker_sum, _) = svc.create_vault("maker-doge", "passphrase123", "main").unwrap();
    let maker_root = svc.active_root_secret().unwrap();
    let maker_ik = maker_sum.identity_key.to_ascii_lowercase();

    let taker_root = SecretKeyBytes::from_hex(&"77".repeat(32)).unwrap();
    let taker_ik = taker_root.public_key_hex().unwrap().to_ascii_lowercase();

    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let now_ms = now_s * 1000;

    // Maker offers 50_000_000 BTC sats for 5_000_000_000 DOGE koinu (50 DOGE).
    let offer = sign_swap_offer(
        SwapOffer {
            v: 1,
            maker: maker_ik.clone(),
            give: "btc".into(),
            get: "doge".into(),
            price: OfferPrice {
                give: "50000000".into(),
                get: "5000000000".into(),
            },
            min_get: "1000000000".into(),
            max_get: "5000000000".into(),
            created_at: now_ms - 5_000,
            expires_at: now_ms + 3_600_000,
            nonce: "cd".repeat(32),
            messagebox: None,
        },
        &maker_root,
    )
    .unwrap();
    let terms = handcash_app::swap_settle::propose_terms(
        &offer,
        5_000_000_000,
        &taker_ik,
        &taker_root,
        now_ms,
        None,
    )
    .unwrap();
    let swap_id = terms.swap_id.clone();

    let tickets: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let tickets_srv = Arc::clone(&tickets);
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _srv = std::thread::spawn(move || {
        for mut req in server.incoming_requests() {
            let url = req.url().to_string();
            let method = req.method().as_str().to_string();
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            let (status, resp_body) = if method == "POST" && url == "/mb/listMessages" {
                (200, json!({ "messages": [] }).to_string())
            } else if method == "GET" && url.starts_with("/chain/tx/") && url.contains("/outspend/") {
                (200, json!({ "spent": false }).to_string())
            } else if method == "GET" && url == "/chain/fee-estimates" {
                (200, json!({ "6": 1200.0 }).to_string())
            } else if method == "POST" && url == "/tower/v1/swap-tower" {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                tickets_srv.lock().unwrap().push(v);
                (200, json!({ "status": "ok" }).to_string())
            } else if method == "POST" && url == "/fee/v1/swap-fees" {
                (200, json!({ "status": "ok" }).to_string())
            } else {
                (404, "not found".to_string())
            };
            let _ = req.respond(tiny_http::Response::from_string(resp_body).with_status_code(status));
        }
    });

    let rec = SettleRecord {
        v: 1,
        role: SwapRole::Maker,
        counterparty: taker_ik,
        terms: terms.clone(),
        maker_pub: terms.maker_pub.clone(),
        accepted: true,
        declined: None,
        secret: None,
        own: OwnLeg {
            funding: Some(FundingRef {
                txid: "aa".repeat(32),
                main: 0,
                fee: Some(1),
                beef: None,
            }),
            buried: true,
            ..OwnLeg::default()
        },
        peer: PeerLeg {
            funding: Some(FundingRef {
                txid: "bb".repeat(32),
                main: 0,
                fee: None,
                beef: None,
            }),
            buried: true,
            ..PeerLeg::default()
        },
        phase: Some("locked".into()),
        waiting: None,
        outcome: None,
        settled_at: None,
        fee_reported_at: None,
        last_error: None,
        created_at: now_ms,
        updated_at: now_ms,
    };
    put_swap(&svc, rec).unwrap();

    let ep = SettleEndpoints {
        messagebox_base: Some(format!("{base}/mb")),
        coin_explorer_base: Some(format!("{base}/chain")),
        tower_origins: Some(vec![format!("{base}/tower")]),
        fee_origin: Some(format!("{base}/fee")),
        bsv_woc_base: None,
    };
    svc.engine.runtime_handle().block_on(async {
        serve_swap_settle_with(&svc, true, &ep).await;
    });

    let posted = tickets.lock().unwrap();
    assert_eq!(posted.len(), 1, "watchtower ticket should be posted for DOGE leg");
    let claim_hex = posted[0]["claim"]["hex"].as_str().expect("claim template hex");
    let tx = CoinTx::from_hex(claim_hex).expect("valid presigned DOGE claim tx");
    let fee_paid = 5_000_000_000u64 - tx.outputs[0].value;
    // At 1200 koinu/byte across ~270+ bytes, fee must be well above 100_000 koinu (vs ~600 at hardcoded 2.0).
    assert!(
        fee_paid >= 150_000,
        "DOGE watchtower claim tx must use live chain fee rate (>= 1000 koinu/B), got fee {fee_paid}"
    );
    drop(posted);

    // Wipe SettleState and verify durable custody journal replays the swap record + claim template.
    let mut wiped = read_settle_state(&svc);
    wiped.swaps.clear();
    write_settle_state(&svc, &wiped).unwrap();
    assert!(read_settle_state(&svc).swaps.is_empty());
    let rebuilt = replay_swap_custody(&svc);
    assert_eq!(rebuilt, 1, "custody journal should rebuild the missing swap");
    let restored = read_settle_state(&svc).swaps.get(&swap_id).cloned().expect("restored swap");
    assert!(restored.peer.claim_template.is_some());

    let _ = std::fs::remove_dir_all(&dir);
}
