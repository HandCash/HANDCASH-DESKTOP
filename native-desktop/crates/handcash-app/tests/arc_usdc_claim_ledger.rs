// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Local test suite for experimental wrapped Arc USDC claim ledger and settlement mechanics.
//!
//! Covers BNT-backed claim unit accounting, FIFO drainage, replay protection,
//! legacy pre-FIFO store compatibility, receipt/backing proof verification,
//! burn-before-payout failure handling, persistence across restart, and
//! network/account isolation — without requiring live Arc RPC or payouts.

use handcash_app::arc_usd::{
    execute_arc_usdc_fractionalize, execute_arc_usdc_redeem, format_usdc_atoms,
    get_arc_usdc_wrap_spendable, list_arc_usdc_wrap_claims, parse_positive_atoms,
    plan_arc_usdc_fractionalize, plan_arc_usdc_redeem, refresh_arc_usd_balance, sign_legacy_arc_tx,
    transfer_data_bytes, ArcNetwork, ArcRpcClient, LegacyArcTx, WrapClaim, WrapDepositRef,
    WrapRedeem, WrapStore, ARC_MAINNET_CHAIN_ID, ARC_TESTNET_CHAIN_ID, ARC_USDC_ERC20,
    ARC_WRAP_STORE_BASE, ERC20_TRANSFER_TOPIC,
};
use handcash_app::machines::MarketCoin;
use handcash_app::multicoin::{derive_coin_private_key, derive_native_coin_address, keccak256};
use handcash_app::state::{AppServices, LabFeature, SessionSummary};
use handcash_app::wrap_backing::{
    arc_deposit_outpoint, arc_reserve_hex, backing_deposit_key, bnt_backing_script,
    check_arc_receipt_proof, check_backing_proof, read_backing_outputs, ArcReceiptLog,
    ArcReceiptProof, BackingChain, BackingCheckResult, BackingDepositRegistry, BackingOutpoint,
    BntBackingProof, BntBackingSpec,
};
use handcash_primitives::encoding::{decode_hex, encode_hex};
use handcash_primitives::keys::SecretKeyBytes;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!(
        "hc-arc-claim-ledger-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn wrap_store_key(summary: &SessionSummary) -> String {
    format!(
        "{ARC_WRAP_STORE_BASE}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.trim().to_ascii_lowercase()
    )
}

fn write_wrap_store(services: &AppServices, summary: &SessionSummary, store: &WrapStore) {
    let raw = serde_json::to_string(store).unwrap();
    assert!(services
        .durable
        .set(&wrap_store_key(summary), &raw, false));
}

fn read_wrap_store(services: &AppServices, summary: &SessionSummary) -> WrapStore {
    let raw = services
        .durable
        .get(&wrap_store_key(summary))
        .unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or_default()
}

fn pad_topic_addr(addr: &str) -> String {
    let clean = addr
        .trim()
        .strip_prefix("0x")
        .unwrap_or(addr.trim())
        .to_ascii_lowercase();
    format!("0x{:0>64}", clean)
}

fn decode_rlp_list(bytes: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    fn parse_len(b: &[u8], off: usize, len_of_len: usize) -> Result<(usize, usize), String> {
        if off + len_of_len > b.len() {
            return Err("truncated rlp length".into());
        }
        let mut len = 0usize;
        for &x in &b[off..off + len_of_len] {
            len = (len << 8) | x as usize;
        }
        Ok((len, off + len_of_len))
    }
    let b0 = *bytes.first().ok_or("empty rlp")?;
    let (payload_len, start) = if (0xc0..=0xf7).contains(&b0) {
        ((b0 - 0xc0) as usize, 1)
    } else if b0 >= 0xf8 {
        parse_len(bytes, 1, (b0 - 0xf7) as usize)?
    } else {
        return Err("not an rlp list".into());
    };
    let end = start + payload_len;
    if end > bytes.len() {
        return Err("truncated rlp list".into());
    }
    let mut out = Vec::new();
    let mut i = start;
    while i < end {
        let tag = bytes[i];
        if tag < 0x80 {
            out.push(vec![tag]);
            i += 1;
        } else if tag <= 0xb7 {
            let l = (tag - 0x80) as usize;
            out.push(bytes[i + 1..i + 1 + l].to_vec());
            i += 1 + l;
        } else if tag <= 0xbf {
            let (l, s) = parse_len(bytes, i + 1, (tag - 0xb7) as usize)?;
            out.push(bytes[s..s + l].to_vec());
            i = s + l;
        } else {
            return Err("unexpected nested list".into());
        }
    }
    Ok(out)
}

struct ArcTwinState {
    chain_id: u64,
    block_number: u64,
    balances: HashMap<String, u128>,
    nonces: HashMap<String, u64>,
    receipts: HashMap<String, Value>,
    default_sender: Option<String>,
    fail_send_raw: bool,
}

struct LocalArcTwin {
    rpc_url: String,
    state: Arc<Mutex<ArcTwinState>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LocalArcTwin {
    fn start(chain_id: u64) -> Self {
        let state = Arc::new(Mutex::new(ArcTwinState {
            chain_id,
            block_number: 50,
            balances: HashMap::new(),
            nonces: HashMap::new(),
            receipts: HashMap::new(),
            default_sender: None,
            fail_send_raw: false,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let rpc_url = format!("http://127.0.0.1:{port}");
        let st_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(25)) else {
                    continue;
                };
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let reply = handle_arc_rpc(&st_bg, &body);
                let resp = tiny_http::Response::from_string(reply.to_string()).with_header(
                    tiny_http::Header::from_bytes(b"Content-Type", b"application/json").unwrap(),
                );
                let _ = req.respond(resp);
            }
        });
        Self {
            rpc_url,
            state,
            stop,
            thread: Some(thread),
        }
    }

    fn credit(&self, addr: &str, atoms: u128) {
        let mut st = self.state.lock().unwrap();
        *st.balances.entry(addr.to_ascii_lowercase()).or_insert(0) += atoms;
    }

    fn set_default_sender(&self, addr: &str) {
        self.state.lock().unwrap().default_sender = Some(addr.to_ascii_lowercase());
    }

    fn set_fail_send_raw(&self, fail: bool) {
        self.state.lock().unwrap().fail_send_raw = fail;
    }

    fn set_chain_id(&self, chain_id: u64) {
        self.state.lock().unwrap().chain_id = chain_id;
    }

    fn balance_of(&self, addr: &str) -> u128 {
        *self
            .state
            .lock()
            .unwrap()
            .balances
            .get(&addr.to_ascii_lowercase())
            .unwrap_or(&0)
    }

    fn insert_custom_receipt(&self, tx_hash: &str, receipt: Value) {
        self.state
            .lock()
            .unwrap()
            .receipts
            .insert(tx_hash.to_ascii_lowercase(), receipt);
    }

    fn submit_signed_transfer(
        &self,
        from: &str,
        key: &SecretKeyBytes,
        to: &str,
        atoms: u128,
    ) -> String {
        let (nonce, chain_id) = {
            let mut st = self.state.lock().unwrap();
            st.default_sender = Some(from.to_ascii_lowercase());
            let n = *st.nonces.get(&from.to_ascii_lowercase()).unwrap_or(&0);
            (n, st.chain_id)
        };
        let data = transfer_data_bytes(to, atoms).unwrap();
        let raw = sign_legacy_arc_tx(
            &LegacyArcTx {
                nonce,
                gas_price: 1_000_000_000,
                gas_limit: 65_000,
                to: ARC_USDC_ERC20.into(),
                value: 0,
                data,
                chain_id,
            },
            key,
        )
        .unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let net = ArcNetwork::from_chain_id(chain_id).unwrap_or(ArcNetwork::Mainnet);
        let client = ArcRpcClient::with_url(net, &self.rpc_url).unwrap();
        rt.block_on(client.eth_send_raw_transaction(&raw)).unwrap()
    }
}

impl Drop for LocalArcTwin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn handle_arc_rpc(state: &Arc<Mutex<ArcTwinState>>, body: &str) -> Value {
    let req: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let id = req.get("id").cloned().unwrap_or(json!(1));
    let method = req.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = req
        .get("params")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut st = state.lock().unwrap();
    match method {
        "eth_chainId" => {
            json!({ "jsonrpc": "2.0", "id": id, "result": format!("0x{:x}", st.chain_id) })
        }
        "eth_blockNumber" => {
            json!({ "jsonrpc": "2.0", "id": id, "result": format!("0x{:x}", st.block_number) })
        }
        "eth_gasPrice" => json!({ "jsonrpc": "2.0", "id": id, "result": "0x3b9aca00" }),
        "eth_estimateGas" => json!({ "jsonrpc": "2.0", "id": id, "result": "0xfde8" }),
        "eth_getTransactionCount" => {
            let addr = params
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let nonce = *st.nonces.get(&addr).unwrap_or(&0);
            json!({ "jsonrpc": "2.0", "id": id, "result": format!("0x{:x}", nonce) })
        }
        "eth_call" => {
            let data = params
                .first()
                .and_then(|o| o.get("data"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let clean = data.strip_prefix("0x").unwrap_or(data).to_ascii_lowercase();
            if clean.starts_with("70a08231") && clean.len() >= 72 {
                let owner = format!("0x{}", &clean[clean.len() - 40..]);
                let bal = *st.balances.get(&owner).unwrap_or(&0);
                return json!({ "jsonrpc": "2.0", "id": id, "result": format!("0x{:064x}", bal) });
            }
            json!({ "jsonrpc": "2.0", "id": id, "result": "0x0" })
        }
        "eth_sendRawTransaction" => {
            if st.fail_send_raw {
                return json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": "payout rpc offline" } });
            }
            let raw_hex = params.first().and_then(Value::as_str).unwrap_or_default();
            let raw = decode_hex(raw_hex.strip_prefix("0x").unwrap_or(raw_hex)).unwrap();
            let items = decode_rlp_list(&raw).unwrap();
            let calldata = &items[5];
            let recipient = format!("0x{}", encode_hex(&calldata[16..36]));
            let atoms =
                handcash_app::arc_usd::decode_uint256_u128(&encode_hex(&calldata[36..68])).unwrap();
            let sender = st
                .default_sender
                .clone()
                .unwrap_or_else(|| "0x".to_string() + &"00".repeat(20));
            let have = *st.balances.get(&sender).unwrap_or(&0);
            if have < atoms {
                return json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": "insufficient USDC" } });
            }
            st.balances.insert(sender.clone(), have - atoms);
            *st.balances.entry(recipient.clone()).or_insert(0) += atoms;
            *st.nonces.entry(sender.clone()).or_insert(0) += 1;
            st.block_number += 1;
            let bn = st.block_number;
            let tx_hash = format!("0x{}", encode_hex(&keccak256(&raw)));
            let block_hash = format!("0x{}", encode_hex(&keccak256(&bn.to_be_bytes())));
            st.receipts.insert(
                tx_hash.clone(),
                json!({
                    "transactionHash": tx_hash,
                    "status": "0x1",
                    "blockNumber": format!("0x{:x}", bn),
                    "blockHash": block_hash,
                    "logs": [{
                        "address": ARC_USDC_ERC20,
                        "logIndex": "0x0",
                        "topics": [
                            ERC20_TRANSFER_TOPIC,
                            pad_topic_addr(&sender),
                            pad_topic_addr(&recipient),
                        ],
                        "data": format!("0x{:064x}", atoms),
                    }]
                }),
            );
            json!({ "jsonrpc": "2.0", "id": id, "result": tx_hash })
        }
        "eth_getTransactionReceipt" => {
            let h = params
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let res = st.receipts.get(&h).cloned().unwrap_or(Value::Null);
            json!({ "jsonrpc": "2.0", "id": id, "result": res })
        }
        _ => json!({ "jsonrpc": "2.0", "id": id, 
            "error": { "code": -32601, "message": format!("unknown method {method}") } }),
    }
}

fn make_valid_arc_proof(tx_hash: &str, log_index: u32, reserve_hex: &str, atoms: u128) -> ArcReceiptProof {
    ArcReceiptProof {
        kind: "arc-receipt".into(),
        tx_hash: tx_hash.to_string(),
        log_index,
        status: "0x1".into(),
        log: ArcReceiptLog {
            address: ARC_USDC_ERC20.into(),
            topics: vec![
                ERC20_TRANSFER_TOPIC.into(),
                pad_topic_addr(&format!("0x{}", "11".repeat(20))),
                pad_topic_addr(reserve_hex),
            ],
            data: format!("0x{:064x}", atoms),
        },
        block_number: Some(51),
        block_hash: Some(format!("0x{}", "aa".repeat(32))),
    }
}

fn receipt_json(log_addr: &str, log_index: &str, topic0: &str, to_addr: &str, atoms: u128, block_hex: &str, status: &str) -> Value {
    json!({
        "status": status,
        "blockNumber": block_hex,
        "blockHash": format!("0x{}", "bb".repeat(32)),
        "logs": [{
            "address": log_addr,
            "logIndex": log_index,
            "topics": [
                topic0,
                pad_topic_addr(&format!("0x{}", "44".repeat(20))),
                pad_topic_addr(to_addr),
            ],
            "data": format!("0x{:064x}", atoms),
        }]
    })
}

#[test]
fn lab_gate_locked_session_and_input_validation() {
    let dir = temp_dir("gates");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let tx_hash = format!("0x{}", "ab".repeat(32));
    let to_addr = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";

    // Lab disabled refuses all wrap/ledger endpoints.
    assert!(list_arc_usdc_wrap_claims(&svc)
        .unwrap_err()
        .contains("ARC_USDC_LAB"));
    assert!(get_arc_usdc_wrap_spendable(&svc)
        .unwrap_err()
        .contains("ARC_USDC_LAB"));
    assert!(plan_arc_usdc_fractionalize(
        &svc,
        ARC_MAINNET_CHAIN_ID,
        &tx_hash,
        0,
        "1000",
        Some(ARC_USDC_ERC20)
    )
    .unwrap_err()
    .contains("ARC_USDC_LAB"));
    assert!(plan_arc_usdc_redeem(&svc, ARC_MAINNET_CHAIN_ID, "1000", to_addr)
        .unwrap_err()
        .contains("ARC_USDC_LAB"));

    // With lab enabled but wallet locked, every endpoint refuses.
    svc.set_lab_enabled(LabFeature::ArcUsdc, true);
    assert!(list_arc_usdc_wrap_claims(&svc).is_err());
    assert!(get_arc_usdc_wrap_spendable(&svc).is_err());
    assert!(plan_arc_usdc_fractionalize(
        &svc,
        ARC_MAINNET_CHAIN_ID,
        &tx_hash,
        0,
        "1000",
        Some(ARC_USDC_ERC20)
    )
    .is_err());
    assert!(plan_arc_usdc_redeem(&svc, ARC_MAINNET_CHAIN_ID, "1000", to_addr).is_err());

    // Unlock wallet and verify strict input validation.
    svc.restore_vault_root_key_onboard("arc-gates", &"31".repeat(32), "main")
        .unwrap();
    for bad_atoms in ["", "0", "01", "-5", "1.5", "100a", " 0 "] {
        assert!(parse_positive_atoms(bad_atoms).is_err(), "should reject {bad_atoms:?}");
    }
    assert_eq!(parse_positive_atoms(" 123456 ").unwrap(), 123_456);
    assert_eq!(format_usdc_atoms(0), "0");
    assert_eq!(format_usdc_atoms(1_000_000), "1");
    assert_eq!(format_usdc_atoms(1_050_000), "1.05");

    for bad_tx in [
        "",
        "ab",
        &"ab".repeat(32), // missing 0x
        &format!("0x{}", "ab".repeat(31)),
        &format!("0x{}", "zz".repeat(32)),
    ] {
        assert!(plan_arc_usdc_fractionalize(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            bad_tx,
            0,
            "1000",
            Some(ARC_USDC_ERC20)
        )
        .unwrap_err()
        .contains("ARC_USDC_TX"));
    }
    assert!(plan_arc_usdc_redeem(&svc, ARC_MAINNET_CHAIN_ID, "1000", "0x1234").is_err());
    assert!(plan_arc_usdc_fractionalize(
        &svc,
        1,
        &tx_hash,
        0,
        "1000",
        Some(ARC_USDC_ERC20)
    )
    .unwrap_err()
    .contains("ARC_USDC_CHAIN"));
    assert!(plan_arc_usdc_fractionalize(
        &svc,
        ARC_MAINNET_CHAIN_ID,
        &tx_hash,
        0,
        "1000",
        Some("0x1111111111111111111111111111111111111111")
    )
    .unwrap_err()
    .contains("ARC_USDC_TOKEN"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_claim_fifo_drain_same_tx_multi_log_and_replay_guard() {
    let dir = temp_dir("fifo");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (summary, _) = svc
        .restore_vault_root_key_onboard("arc-fifo", &"32".repeat(32), "main")
        .unwrap();
    svc.set_lab_enabled(LabFeature::ArcUsdc, true);
    let rt = svc.engine.runtime_handle();

    let arc = LocalArcTwin::start(ARC_MAINNET_CHAIN_ID);
    let reserve_addr = svc.derive_account_coin_address(MarketCoin::ArcUsd).unwrap();
    let depositor_root = SecretKeyBytes::from_hex(&"42".repeat(32)).unwrap();
    let depositor_key = derive_coin_private_key(&depositor_root, MarketCoin::ArcUsd).unwrap();
    let depositor_addr =
        derive_native_coin_address(&depositor_root, MarketCoin::ArcUsd, false).unwrap();
    let recipient_root = SecretKeyBytes::from_hex(&"52".repeat(32)).unwrap();
    let recipient_addr =
        derive_native_coin_address(&recipient_root, MarketCoin::ArcUsd, false).unwrap();

    // Credit reserve balance on twin for payouts + depositor for deposits.
    arc.credit(&depositor_addr, 20_000_000);
    let tx1 = arc.submit_signed_transfer(&depositor_addr, &depositor_key, &reserve_addr, 1_000_000);
    let tx2 = arc.submit_signed_transfer(&depositor_addr, &depositor_key, &reserve_addr, 2_000_000);
    // Synthetic receipt containing two independent Transfer logs in the same tx (logIndex 0 and 1).
    let multi_log_tx = format!("0x{}", "77".repeat(32));
    arc.insert_custom_receipt(
        &multi_log_tx,
        json!({
            "status": "0x1",
            "blockNumber": "0x32",
            "blockHash": format!("0x{}", "88".repeat(32)),
            "logs": [
                {
                    "address": ARC_USDC_ERC20,
                    "logIndex": "0x0",
                    "topics": [ERC20_TRANSFER_TOPIC, pad_topic_addr(&depositor_addr), pad_topic_addr(&reserve_addr)],
                    "data": format!("0x{:064x}", 500_000u128),
                },
                {
                    "address": ARC_USDC_ERC20,
                    "logIndex": "0x1",
                    "topics": [ERC20_TRANSFER_TOPIC, pad_topic_addr(&depositor_addr), pad_topic_addr(&reserve_addr)],
                    "data": format!("0x{:064x}", 750_000u128),
                }
            ]
        }),
    );
    // Include extra reserve headroom for simulated Arc gas across 3 redeem payouts.
    arc.credit(&reserve_addr, 1_250_000 + 100_000);
    rt.block_on(refresh_arc_usd_balance(&svc, Some(&arc.rpc_url)))
        .unwrap();

    // Wrap 4 claims: 1_000_000 + 2_000_000 + 500_000 + 750_000 = 4_250_000
    let w1 = rt
        .block_on(execute_arc_usdc_fractionalize(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            &tx1,
            0,
            "1000000",
            Some(ARC_USDC_ERC20),
            Some(&arc.rpc_url),
        ))
        .unwrap();
    let asset_id = w1["assetId"].as_str().unwrap().to_string();
    let b1 = decode_hex(w1["backingScript"].as_str().unwrap()).unwrap();
    assert_eq!(read_backing_outputs(&[&b1])[0].asset_id, None);

    std::thread::sleep(Duration::from_millis(2));
    let w2 = rt
        .block_on(execute_arc_usdc_fractionalize(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            &tx2,
            0,
            "2000000",
            Some(ARC_USDC_ERC20),
            Some(&arc.rpc_url),
        ))
        .unwrap();
    assert_eq!(w2["assetId"], asset_id);
    let b2 = decode_hex(w2["backingScript"].as_str().unwrap()).unwrap();
    assert_eq!(
        read_backing_outputs(&[&b2])[0].asset_id.as_deref(),
        Some(asset_id.as_str())
    );

    std::thread::sleep(Duration::from_millis(2));
    let w3a = rt
        .block_on(execute_arc_usdc_fractionalize(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            &multi_log_tx,
            0,
            "500000",
            Some(ARC_USDC_ERC20),
            Some(&arc.rpc_url),
        ))
        .unwrap();
    assert_eq!(w3a["claim"]["id"], format!("arc-mainnet:{multi_log_tx}:0"));

    std::thread::sleep(Duration::from_millis(2));
    let w3b = rt
        .block_on(execute_arc_usdc_fractionalize(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            &multi_log_tx,
            1,
            "750000",
            Some(ARC_USDC_ERC20),
            Some(&arc.rpc_url),
        ))
        .unwrap();
    assert_eq!(w3b["claim"]["id"], format!("arc-mainnet:{multi_log_tx}:1"));
    assert_eq!(w3b["spendable"], "4250000");
    assert_eq!(
        list_arc_usdc_wrap_claims(&svc).unwrap()["claims"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    // Drain exactly the first claim (1_000_000) -> 3 claims left.
    arc.set_default_sender(&reserve_addr);
    let r1 = rt
        .block_on(execute_arc_usdc_redeem(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            "1000000",
            &recipient_addr,
            Some(&arc.rpc_url),
        ))
        .unwrap();
    assert_eq!(r1["spendable"], "3250000");
    assert_eq!(r1["assetId"], asset_id);
    assert_eq!(r1["network"], "arc-mainnet");
    assert_eq!(r1["to"], recipient_addr.to_ascii_lowercase());
    let after_r1 = read_wrap_store(&svc, &summary);
    assert_eq!(after_r1.claims.len(), 3);
    assert!(!after_r1.claims.contains_key(&format!("arc-mainnet:{tx1}:0")));
    assert!(after_r1.seen_deposits.contains_key(&format!("arc-mainnet:{tx1}:0")));
    assert_eq!(after_r1.redeems.len(), 1);

    // Drain spanning claim 2 (2_000_000) + part of claim 3a (200_000) -> 2 claims left (300_000 + 750_000).
    let r2 = rt
        .block_on(execute_arc_usdc_redeem(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            "2200000",
            &recipient_addr,
            Some(&arc.rpc_url),
        ))
        .unwrap();
    assert_eq!(r2["spendable"], "1050000");
    let after_r2 = read_wrap_store(&svc, &summary);
    assert_eq!(after_r2.claims.len(), 2);
    assert_eq!(after_r2.claims[&format!("arc-mainnet:{multi_log_tx}:0")].atoms, "300000");
    assert_eq!(after_r2.claims[&format!("arc-mainnet:{multi_log_tx}:1")].atoms, "750000");

    // Re-wrapping any drained claim must still fail due to seen_deposits.
    for (tx, idx, amt) in [(&tx1, 0, "1000000"), (&tx2, 0, "2000000")] {
        let err = rt
            .block_on(execute_arc_usdc_fractionalize(
                &svc,
                ARC_MAINNET_CHAIN_ID,
                tx,
                idx,
                amt,
                Some(ARC_USDC_ERC20),
                Some(&arc.rpc_url),
            ))
            .unwrap_err();
        assert!(err.contains("ARC_WRAP_ALREADY_WRAPPED"), "got: {err}");
    }

    // Attempting to over-redeem must fail without mutating ledger.
    let over_err = rt
        .block_on(execute_arc_usdc_redeem(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            "1050001",
            &recipient_addr,
            Some(&arc.rpc_url),
        ))
        .unwrap_err();
    assert!(over_err.contains("INSUFFICIENT_FUNDS"), "got: {over_err}");
    assert_eq!(get_arc_usdc_wrap_spendable(&svc).unwrap()["spendable"], "1050000");

    // Drain remaining exact balance to zero.
    let r3 = rt
        .block_on(execute_arc_usdc_redeem(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            "1050000",
            &recipient_addr,
            Some(&arc.rpc_url),
        ))
        .unwrap();
    assert_eq!(r3["spendable"], "0");
    assert_eq!(arc.balance_of(&recipient_addr), 4_250_000);
    let final_store = read_wrap_store(&svc, &summary);
    assert!(final_store.claims.is_empty());
    assert_eq!(final_store.seen_deposits.len(), 4);
    assert_eq!(final_store.redeems.len(), 3);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn redeem_burn_before_payout_failure_and_legacy_store_compat() {
    let dir = temp_dir("redeem-fail-legacy");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (summary, _) = svc
        .restore_vault_root_key_onboard("arc-legacy", &"33".repeat(32), "main")
        .unwrap();
    svc.set_lab_enabled(LabFeature::ArcUsdc, true);
    let rt = svc.engine.runtime_handle();
    let to_addr = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";

    // Empty store with spendable but no asset_id refuses redeem.
    let mut no_asset = WrapStore::default();
    no_asset.spendable = "1000".into();
    no_asset.claims.insert(
        "arc-mainnet:0x11:0".into(),
        WrapClaim {
            id: "arc-mainnet:0x11:0".into(),
            network: "arc-mainnet".into(),
            atoms: "1000".into(),
            deposit: WrapDepositRef {
                tx_hash: format!("0x{}", "11".repeat(32)),
                log_index: 0,
            },
            mint_txid: "22".repeat(32),
            asset_id: "aa".repeat(20),
            wrapped_at: 100,
            proof: None,
            backing_script: None,
        },
    );
    write_wrap_store(&svc, &summary, &no_asset);
    let err = rt
        .block_on(execute_arc_usdc_redeem(&svc, ARC_MAINNET_CHAIN_ID, "500", to_addr, None))
        .unwrap_err();
    assert!(err.contains("INSUFFICIENT_FUNDS"), "got: {err}");

    // Legacy pre-FIFO store (`fifo_drained = false`): spendable is clamped to claimed - redeemed.
    let legacy = WrapStore {
        asset_id: Some("aa".repeat(20)),
        claims: [( 
            "arc-mainnet:0xaa:0".into(),
            WrapClaim {
                id: "arc-mainnet:0xaa:0".into(),
                network: "arc-mainnet".into(),
                atoms: "5000".into(),
                deposit: WrapDepositRef {
                    tx_hash: format!("0x{}", "aa".repeat(32)),
                    log_index: 0,
                },
                mint_txid: "bb".repeat(32),
                asset_id: "aa".repeat(20),
                wrapped_at: 1,
                proof: None,
                backing_script: None,
            },
        )]
        .into_iter()
        .collect(),
        redeems: vec![WrapRedeem {
            atoms: "3200".into(),
            to: to_addr.to_ascii_lowercase(),
            tx_hash: format!("0x{}", "cc".repeat(32)),
            burn_txid: "dd".repeat(32),
            at: 2,
            asset_id: "aa".repeat(20),
            network: "arc-mainnet".into(),
        }],
        seen_deposits: Default::default(),
        fifo_drained: false,
        spendable: "99999".into(), // inflated spendable must be clamped
    };
    write_wrap_store(&svc, &summary, &legacy);
    assert_eq!(get_arc_usdc_wrap_spendable(&svc).unwrap()["spendable"], "1800");
    assert_eq!(list_arc_usdc_wrap_claims(&svc).unwrap()["spendable"], "1800");

    // Legacy store where redeemed > claimed saturates at 0 (no underflow).
    let mut over_redeemed = legacy.clone();
    over_redeemed.redeems.push(WrapRedeem {
        atoms: "9000".into(),
        to: to_addr.to_ascii_lowercase(),
        tx_hash: format!("0x{}", "ee".repeat(32)),
        burn_txid: "ff".repeat(32),
        at: 3,
        asset_id: "aa".repeat(20),
        network: "arc-mainnet".into(),
    });
    write_wrap_store(&svc, &summary, &over_redeemed);
    assert_eq!(get_arc_usdc_wrap_spendable(&svc).unwrap()["spendable"], "0");

    // Burn-before-payout failure: claim stays burned and no WrapRedeem is appended.
    let arc = LocalArcTwin::start(ARC_MAINNET_CHAIN_ID);
    let reserve_addr = svc.derive_account_coin_address(MarketCoin::ArcUsd).unwrap();
    arc.credit(&reserve_addr, 5000);
    rt.block_on(refresh_arc_usd_balance(&svc, Some(&arc.rpc_url)))
        .unwrap();
    arc.set_fail_send_raw(true);

    let mut fresh = WrapStore::default();
    fresh.asset_id = Some("aa".repeat(20));
    fresh.fifo_drained = true;
    fresh.spendable = "5000".into();
    fresh.claims.insert(
        "arc-mainnet:0x12:0".into(),
        WrapClaim {
            id: "arc-mainnet:0x12:0".into(),
            network: "arc-mainnet".into(),
            atoms: "5000".into(),
            deposit: WrapDepositRef {
                tx_hash: format!("0x{}", "12".repeat(32)),
                log_index: 0,
            },
            mint_txid: "34".repeat(32),
            asset_id: "aa".repeat(20),
            wrapped_at: 10,
            proof: None,
            backing_script: None,
        },
    );
    write_wrap_store(&svc, &summary, &fresh);

    let pay_err = rt
        .block_on(execute_arc_usdc_redeem(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            "1200",
            to_addr,
            Some(&arc.rpc_url),
        ))
        .unwrap_err();
    assert!(pay_err.contains("ARC_WRAP_PAYOUT_FAILED"), "got: {pay_err}");
    let after_fail = read_wrap_store(&svc, &summary);
    assert_eq!(after_fail.spendable, "3800");
    assert_eq!(after_fail.claims["arc-mainnet:0x12:0"].atoms, "3800");
    assert!(after_fail.redeems.is_empty(), "failed payout must not record a WrapRedeem");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fractionalize_rejects_all_adversarial_receipts() {
    let dir = temp_dir("adversarial");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    svc.restore_vault_root_key_onboard("arc-adv", &"34".repeat(32), "main")
        .unwrap();
    svc.set_lab_enabled(LabFeature::ArcUsdc, true);
    let rt = svc.engine.runtime_handle();
    let reserve_addr = svc.derive_account_coin_address(MarketCoin::ArcUsd).unwrap();
    let other_addr = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
    let arc = LocalArcTwin::start(ARC_MAINNET_CHAIN_ID);

    let cases: Vec<(u8, Value, u64, &str, &str)> = vec![
        (0x01, Value::Null, 0, "1000", "receipt not found"),
        (0x02, json!({"logs": []}), 0, "1000", "missing status"),
        (0x03, json!({"status": "0x0", "blockNumber": "0x32", "logs": []}), 0, "1000", "did not succeed"),
        (0x04, json!({"status": "0x1", "blockNumber": "0x0", "logs": []}), 0, "1000", "zero blockNumber"),
        (0x05, json!({"status": "0x1", "blockNumber": "0x999", "logs": []}), 0, "1000", "ahead of tip"),
        (0x06, json!({"status": "0x1", "blockNumber": "0x32"}), 0, "1000", "missing logs"),
        (
            0x07,
            receipt_json(ARC_USDC_ERC20, "0x0", ERC20_TRANSFER_TOPIC, &reserve_addr, 1000, "0x32", "0x1"),
            1,
            "1000",
            "logIndex 1 not in receipt",
        ),
        (
            0x08,
            receipt_json(ARC_USDC_ERC20, "0x0", &format!("0x{}", "99".repeat(32)), &reserve_addr, 1000, "0x32", "0x1"),
            0,
            "1000",
            "expected Transfer topic0",
        ),
        (
            0x09,
            receipt_json("0x1111111111111111111111111111111111111111", "0x0", ERC20_TRANSFER_TOPIC, &reserve_addr, 1000, "0x32", "0x1"),
            0,
            "1000",
            "ARC_USDC_TOKEN",
        ),
        (
            0x0a,
            receipt_json(ARC_USDC_ERC20, "0x0", ERC20_TRANSFER_TOPIC, other_addr, 1000, "0x32", "0x1"),
            0,
            "1000",
            "ARC_USDC_TO",
        ),
        (
            0x0b,
            receipt_json(ARC_USDC_ERC20, "0x0", ERC20_TRANSFER_TOPIC, &reserve_addr, 999, "0x32", "0x1"),
            0,
            "1000",
            "ARC_USDC_ATOMS",
        ),
        (
            0x0c,
            receipt_json(ARC_USDC_ERC20, "0x0", ERC20_TRANSFER_TOPIC, &reserve_addr, 2000, "0x32", "0x1"),
            0,
            "1000",
            "receipt amount 2000 != requested 1000",
        ),
    ];

    for (tag, receipt, log_idx, atoms, expected) in cases {
        let tx_hash = format!("0x{}", encode_hex(&[tag; 32]));
        arc.insert_custom_receipt(&tx_hash, receipt);
        let err = rt
            .block_on(execute_arc_usdc_fractionalize(
                &svc,
                ARC_MAINNET_CHAIN_ID,
                &tx_hash,
                log_idx,
                atoms,
                Some(ARC_USDC_ERC20),
                Some(&arc.rpc_url),
            ))
            .unwrap_err();
        assert!(
            err.contains(expected),
            "case {tag:#04x}: expected {expected:?}, got {err:?}"
        );
    }

    // Wrong RPC chainId must fail closed.
    arc.set_chain_id(ARC_TESTNET_CHAIN_ID);
    let tx_hash = format!("0x{}", "0d".repeat(32));
    let err = rt
        .block_on(execute_arc_usdc_fractionalize(
            &svc,
            ARC_MAINNET_CHAIN_ID,
            &tx_hash,
            0,
            "1000",
            Some(ARC_USDC_ERC20),
            Some(&arc.rpc_url),
        ))
        .unwrap_err();
    assert!(err.contains("ARC_USDC_NETWORK_MISMATCH"), "got: {err}");

    // No claims were persisted across all rejected attempts.
    assert_eq!(get_arc_usdc_wrap_spendable(&svc).unwrap()["spendable"], "0");
    assert!(list_arc_usdc_wrap_claims(&svc).unwrap()["claims"]
        .as_array()
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wrap_backing_proof_and_registry_edge_cases() {
    let reserve_hex = "ab".repeat(20);
    let tx_hash = format!("0x{}", "cd".repeat(32));
    let dep = arc_deposit_outpoint(&tx_hash, 3).unwrap();
    assert_eq!(dep.vout, 3);
    assert!(arc_deposit_outpoint("0x1234", 0).is_err());
    assert!(arc_deposit_outpoint(&tx_hash, u64::from(u32::MAX) + 1).is_err());
    assert_eq!(
        arc_reserve_hex("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed").unwrap(),
        "5aaeb6053f3e94c9b9a09f33669435e7ef1beaed"
    );

    // bnt_backing_script validation errors.
    assert!(bnt_backing_script(&BackingOutpoint { txid: "abcd".into(), vout: 0 }, None).is_err());
    assert!(bnt_backing_script(&dep, Some("abcd")).is_err());
    assert!(bnt_backing_script(&dep, Some("zz".repeat(20).as_str())).is_err());

    // read_backing_outputs skips malformed scripts.
    let valid = decode_hex(&bnt_backing_script(&dep, None).unwrap()).unwrap();
    let garbage: &[u8] = &[0x00, 0x6a, 0x04, 0x62, 0x6e, 0x74, 0x62, 0x24, 0x01];
    let wrong_prefix: &[u8] = &[0x00, 0x6a, 0x04, 0x6f, 0x74, 0x68, 0x72];
    let parsed = read_backing_outputs(&[garbage, wrong_prefix, &valid]);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].vout, 2);
    assert_eq!(parsed[0].deposit, dep);

    // check_arc_receipt_proof accepts valid & over-deposited proofs.
    let good = make_valid_arc_proof(&tx_hash, 3, &reserve_hex, 2_000);
    assert_eq!(check_arc_receipt_proof(&reserve_hex, &good, &dep, 2_000), BackingCheckResult::Ok);
    assert_eq!(check_arc_receipt_proof(&reserve_hex, &good, &dep, 1_500), BackingCheckResult::Ok);

    // Refusals.
    let mut bad_kind = good.clone();
    bad_kind.kind = "other".into();
    assert!(matches!(check_arc_receipt_proof(&reserve_hex, &bad_kind, &dep, 2_000), BackingCheckResult::Failed { missing: false, .. }));

    let mut bad_status = good.clone();
    bad_status.status = "0x0".into();
    assert!(matches!(check_arc_receipt_proof(&reserve_hex, &bad_status, &dep, 2_000), BackingCheckResult::Failed { .. }));

    let mut bad_tx = good.clone();
    bad_tx.tx_hash = format!("0x{}", "ef".repeat(32));
    assert!(matches!(check_arc_receipt_proof(&reserve_hex, &bad_tx, &dep, 2_000), BackingCheckResult::Failed { .. }));

    let mut bad_log_idx = good.clone();
    bad_log_idx.log_index = 4;
    assert!(matches!(check_arc_receipt_proof(&reserve_hex, &bad_log_idx, &dep, 2_000), BackingCheckResult::Failed { .. }));

    let mut missing_to = good.clone();
    missing_to.log.topics.truncate(2);
    assert!(matches!(check_arc_receipt_proof(&reserve_hex, &missing_to, &dep, 2_000), BackingCheckResult::Failed { .. }));

    // check_backing_proof rejects wrong reserve length & mismatched chain/proof kind.
    let bad_spec = BntBackingSpec { chain: BackingChain::Arc, reserve: "abcd".into() };
    assert!(matches!(
        check_backing_proof(&bad_spec, &BntBackingProof::ArcReceipt(good.clone()), &dep, 2_000, None),
        BackingCheckResult::Failed { .. }
    ));
    let ltc_spec = BntBackingSpec { chain: BackingChain::Ltc, reserve: "51".into() };
    assert!(matches!(
        check_backing_proof(&ltc_spec, &BntBackingProof::ArcReceipt(good), &dep, 2_000, None),
        BackingCheckResult::Failed { missing: false, .. }
    ));

    // BackingDepositRegistry enforces uniqueness and scopes by chain/reserve.
    let spec_a = BntBackingSpec { chain: BackingChain::Arc, reserve: reserve_hex.clone() };
    let spec_b = BntBackingSpec { chain: BackingChain::Arc, reserve: "ef".repeat(20) };
    let mut reg = BackingDepositRegistry::default();
    let mint1 = "11".repeat(32);
    let mint2 = "22".repeat(32);
    assert_ne!(backing_deposit_key(&spec_a, &dep), backing_deposit_key(&spec_b, &dep));
    reg.claim_deposit(&spec_a, &dep, &mint1).unwrap();
    // Idempotent for same issuance txid.
    reg.claim_deposit(&spec_a, &dep, &mint1.to_ascii_uppercase()).unwrap();
    assert_eq!(reg.issuance_of(&spec_a, &dep), Some(mint1.as_str()));
    // Refuses different issuance txid on same deposit.
    assert!(reg.claim_deposit(&spec_a, &dep, &mint2).is_err());
    // Same deposit outpoint under a different reserve is distinct.
    reg.claim_deposit(&spec_b, &dep, &mint2).unwrap();
}

#[test]
fn claims_and_seen_deposits_persist_across_restart_and_isolate_accounts() {
    let dir = temp_dir("persist");
    let tx_hash = format!("0x{}", "55".repeat(32));
    let dep_key = format!("arc-mainnet:{tx_hash}:0");

    let (sum_a, reserve_a, rpc_url, _arc) = {
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (sum_a, _) = svc
            .create_vault("arc-persist", "password12345", "main")
            .unwrap();
        svc.set_lab_enabled(LabFeature::ArcUsdc, true);
        let reserve_a = svc.derive_account_coin_address(MarketCoin::ArcUsd).unwrap();
        let arc = LocalArcTwin::start(ARC_MAINNET_CHAIN_ID);
        arc.insert_custom_receipt(
            &tx_hash,
            receipt_json(ARC_USDC_ERC20, "0x0", ERC20_TRANSFER_TOPIC, &reserve_a, 1_500_000, "0x32", "0x1"),
        );
        let rt = svc.engine.runtime_handle();
        let res = rt
            .block_on(execute_arc_usdc_fractionalize(
                &svc,
                ARC_MAINNET_CHAIN_ID,
                &tx_hash,
                0,
                "1500000",
                Some(ARC_USDC_ERC20),
                Some(&arc.rpc_url),
            ))
            .unwrap();
        assert_eq!(res["spendable"], "1500000");
        let rpc_url = arc.rpc_url.clone();
        (sum_a, reserve_a, rpc_url, arc)
    };

    // Reopen from same data dir: claim, spendable, and seen_deposits must survive.
    let svc2 = AppServices::open_in(dir.clone(), false).unwrap();
    svc2.unlock_with_password("password12345").unwrap();
    svc2.set_lab_enabled(LabFeature::ArcUsdc, true);
    let rt2 = svc2.engine.runtime_handle();
    let listed = list_arc_usdc_wrap_claims(&svc2).unwrap();
    assert_eq!(listed["spendable"], "1500000");
    assert_eq!(listed["claims"].as_array().unwrap().len(), 1);
    assert_eq!(listed["claims"][0]["id"], dep_key);
    let replay_err = rt2
        .block_on(execute_arc_usdc_fractionalize(
            &svc2,
            ARC_MAINNET_CHAIN_ID,
            &tx_hash,
            0,
            "1500000",
            Some(ARC_USDC_ERC20),
            Some(&rpc_url),
        ))
        .unwrap_err();
    assert!(replay_err.contains("ARC_WRAP_ALREADY_WRAPPED"), "got: {replay_err}");
    let _ = (sum_a, reserve_a);

    // A separate vault directory does not see the first wallet's claims.
    let dir_other = temp_dir("persist-other");
    let svc_other = AppServices::open_in(dir_other.clone(), false).unwrap();
    svc_other
        .restore_vault_root_key_onboard("arc-other", &"36".repeat(32), "main")
        .unwrap();
    svc_other.set_lab_enabled(LabFeature::ArcUsdc, true);
    assert_eq!(get_arc_usdc_wrap_spendable(&svc_other).unwrap()["spendable"], "0");
    assert!(list_arc_usdc_wrap_claims(&svc_other).unwrap()["claims"]
        .as_array()
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir_other);
}
