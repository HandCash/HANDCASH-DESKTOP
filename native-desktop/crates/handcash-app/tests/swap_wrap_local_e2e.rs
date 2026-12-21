// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Local zero-real-coin end-to-end validation harness (Rust).
//!
//! Proves without holding real coins or touching any external chain:
//! 1. Real local HTTP Esplora chain twin (`LocalUtxoChainTwin`) with synthetic PoW mining,
//!    80-byte block headers, Merkle trees, Esplora `/merkle-proof`, `/outspend`, `/tx`, and
//!    CLTV/locktime enforcement across BTC (3 confs), LTC (6 confs), BCH (6 confs), DOGE (20 confs).
//! 2. BSV `HeaderChain` (PoW + MTP + cumulative-work reorg) + BRC-74 `Bump` + `verify_beef_spv`
//!    positive and adversarial SPV checks.
//! 3. Full two-party atomic HTLC swap (signed offer -> fee/route calculation -> BTC & LTC locks ->
//!    mining to burial depth -> SPV Merkle-proof verification -> watchtower presign -> claim ->
//!    secret extraction from on-chain spender -> counterparty watchtower claim -> final balances).
//! 4. HTLC swap abort & timelock refund (CLTV early-refund rejection -> chain time advance ->
//!    refund recovery) + BSV co-signed refund verification.
//! 5. Real local HTTP JSON-RPC 2.0 Arc EVM twin (`LocalArcEvmTwin`) proving native Arc USDC
//!    transfers, Labs wrap (`execute_arc_usdc_fractionalize`), `ArcReceiptProof`, BRC-255 `bntb`
//!    backing script & deposit-uniqueness checks, FIFO partial redeem (`execute_arc_usdc_redeem`)
//!    with BRC-212 burn-before-payout resilience, post-redeem replay refusal, AND UTXO (`ltc`)
//!    BNT-backed burial-proof verification.

use handcash_app::arc_usd::{
    decode_uint256_u128, execute_arc_usdc_fractionalize, execute_arc_usdc_redeem,
    get_arc_usdc_wrap_spendable, list_arc_usdc_wrap_claims, plan_arc_usdc_fractionalize,
    plan_arc_usdc_redeem, refresh_arc_usd_balance, sign_legacy_arc_tx, transfer_data_bytes,
    ArcRpcClient, LegacyArcTx, ARC_MAINNET_CHAIN_ID, ARC_TESTNET_CHAIN_ID, ARC_USDC_ERC20,
    ERC20_TRANSFER_TOPIC,
};
use handcash_app::coin_tx::{
    address_to_coin_locking_script, bsv_cosign_valid, bsv_refund_value, build_and_sign_coin_tx,
    coin_confirmations, cosign_bsv_refund, fill_claim, htlc_output, htlc_script,
    merkle_root_from_proof, nbits_to_target_be, presign_claim, read_secret, sign_htlc_spend,
    verify_coin_burial_proof, verify_coin_header_chain, verify_coin_header_pow, BurialRefusal,
    CoinBlockHeader, CoinBurialProof, CoinChainClient, CoinHeaderChain, CoinTx, CoinTxInput,
    CoinTxOutput, HtlcCoin, HtlcSpendPath, HtlcTerms, BSV_FEE_PER_BYTE,
};
use handcash_app::coin_wallet::{compute_coin_balance, read_coin_state, refresh_coin_wallet};
use handcash_app::machines::MarketCoin;
use handcash_app::multicoin::{derive_coin_private_key, derive_native_coin_address, keccak256};
use handcash_app::state::{now_ms, AppServices, LabFeature};
use handcash_app::swap_service::{
    route_swap, sign_swap_offer, swap_fee, taker_totals, verify_swap_offer, OfferPrice, SwapOffer,
};
use handcash_app::wrap_backing::{
    arc_deposit_outpoint, arc_reserve_hex, bnt_backing_script, check_backing_proof,
    read_backing_outputs, ArcReceiptProof, BackingChain, BackingCheckResult,
    BackingDepositRegistry, BackingOutpoint, BntBackingProof, BntBackingSpec,
};
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::bump::{Bump, BumpLeaf};
use handcash_bitcoin::header::{BlockHeader, HeaderChain, HeaderChainView};
use handcash_bitcoin::tx::Transaction;
use handcash_bitcoin::verify_beef_spv;
use handcash_primitives::encoding::{decode_hex, double_sha256, encode_hex, sha256};
use handcash_primitives::keys::SecretKeyBytes;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REGTEST_BITS: u32 = 0x207f_ffff;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!("hc-swap-wrap-e2e-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn rev32(mut b: [u8; 32]) -> [u8; 32] {
    b.reverse();
    b
}

fn build_merkle_root_and_proof(txids_display: &[String], target_idx: usize) -> ([u8; 32], Vec<String>) {
    assert!(!txids_display.is_empty());
    let mut level: Vec<[u8; 32]> = txids_display
        .iter()
        .map(|h| {
            let raw = decode_hex(h).unwrap();
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            rev32(arr)
        })
        .collect();
    let mut idx = target_idx;
    let mut path = Vec::new();
    while level.len() > 1 {
        if level.len() % 2 == 1 {
            let last = *level.last().unwrap();
            level.push(last);
        }
        let sib = level[idx ^ 1];
        path.push(encode_hex(&rev32(sib)));
        let mut next = Vec::with_capacity(level.len() / 2);
        for pair in level.chunks_exact(2) {
            let mut cat = [0u8; 64];
            cat[..32].copy_from_slice(&pair[0]);
            cat[32..].copy_from_slice(&pair[1]);
            next.push(double_sha256(&cat));
        }
        level = next;
        idx >>= 1;
    }
    (level[0], path)
}

fn mine_coin_header(
    coin: MarketCoin,
    height: u64,
    prev_hash_le: [u8; 32],
    merkle_root_le: [u8; 32],
    time: u32,
    bits: u32,
) -> CoinBlockHeader {
    let target_be = nbits_to_target_be(bits).unwrap();
    let mut raw = [0u8; 80];
    raw[0..4].copy_from_slice(&0x2000_0000u32.to_le_bytes());
    raw[4..36].copy_from_slice(&prev_hash_le);
    raw[36..68].copy_from_slice(&merkle_root_le);
    raw[68..72].copy_from_slice(&time.to_le_bytes());
    raw[72..76].copy_from_slice(&bits.to_le_bytes());
    for nonce in 0u32..1_000_000 {
        raw[76..80].copy_from_slice(&nonce.to_le_bytes());
        let hash_le = double_sha256(&raw);
        let hash_be = rev32(hash_le);
        if hash_be <= target_be {
            let hdr = CoinBlockHeader::from_hex(&encode_hex(&raw), height).unwrap();
            verify_coin_header_pow(coin, &hdr).unwrap();
            return hdr;
        }
    }
    panic!("failed to mine synthetic header");
}

// ---------------------------------------------------------------------------
// Real HTTP Esplora Local UTXO Chain Twin
// ---------------------------------------------------------------------------

struct MinedBlock {
    header: CoinBlockHeader,
    txids: Vec<String>,
}

struct StoredTx {
    tx: CoinTx,
    hex: String,
    block_height: Option<u64>,
    block_time: Option<u64>,
    pos: Option<usize>,
}

struct TwinState {
    coin: MarketCoin,
    blocks: Vec<MinedBlock>,
    header_chain: CoinHeaderChain,
    txs: HashMap<String, StoredTx>,
    mempool: Vec<String>,
    spent_by: HashMap<(String, u32), String>,
    next_time: u32,
    salt: u32,
}

impl TwinState {
    fn new(coin: MarketCoin, start_time: u32) -> Self {
        let cb = Self::make_coinbase(100);
        let (cb_hex, cb_id) = cb.serialize_for_chain(coin).unwrap();
        let (root_le, _) = build_merkle_root_and_proof(&[cb_id.clone()], 0);
        let genesis = mine_coin_header(coin, 100, [0u8; 32], root_le, start_time, REGTEST_BITS);
        let header_chain = CoinHeaderChain::from_checkpoint(coin, genesis.clone()).unwrap();
        let mut txs = HashMap::new();
        txs.insert(
            cb_id.clone(),
            StoredTx {
                tx: cb,
                hex: cb_hex,
                block_height: Some(100),
                block_time: Some(start_time as u64),
                pos: Some(0),
            },
        );
        Self {
            coin,
            blocks: vec![MinedBlock {
                header: genesis,
                txids: vec![cb_id],
            }],
            header_chain,
            txs,
            mempool: Vec::new(),
            spent_by: HashMap::new(),
            next_time: start_time,
            salt: 1,
        }
    }

    fn make_coinbase(height: u64) -> CoinTx {
        let mut sig = vec![0x04];
        sig.extend_from_slice(&(height as u32).to_le_bytes());
        CoinTx {
            version: 2,
            inputs: vec![CoinTxInput {
                txid: "00".repeat(32),
                vout: 0xffff_ffff,
                script_sig: sig,
                sequence: 0xffff_ffff,
                witness: Vec::new(),
            }],
            outputs: vec![CoinTxOutput {
                value: 625_000_000,
                script_pub_key: vec![0x51],
            }],
            locktime: 0,
        }
    }

    fn tip_time(&self) -> u32 {
        self.blocks.last().unwrap().header.time
    }

    fn submit_tx(&mut self, raw_hex: &str) -> Result<String, String> {
        let tx = CoinTx::from_hex(raw_hex)?;
        let txid = tx.txid()?;
        if self.txs.contains_key(&txid) {
            return Ok(txid);
        }
        if tx.locktime >= 500_000_000 && tx.locktime > self.tip_time() {
            return Err(format!(
                "non-final: locktime {} > chain time {}",
                tx.locktime,
                self.tip_time()
            ));
        }
        for inp in &tx.inputs {
            let key = (inp.txid.clone(), inp.vout);
            if let Some(prev) = self.spent_by.get(&key) {
                if prev != &txid {
                    return Err(format!("double-spend of {}:{} by {prev}", inp.txid, inp.vout));
                }
            }
        }
        for inp in &tx.inputs {
            self.spent_by.insert((inp.txid.clone(), inp.vout), txid.clone());
        }
        self.txs.insert(
            txid.clone(),
            StoredTx {
                tx,
                hex: raw_hex.trim().to_ascii_lowercase(),
                block_height: None,
                block_time: None,
                pos: None,
            },
        );
        self.mempool.push(txid.clone());
        Ok(txid)
    }

    fn fund_script(&mut self, script: Vec<u8>, value: u64) -> String {
        self.salt += 1;
        let prev_txid = format!("{:08x}{}", self.salt, "aa".repeat(28));
        let tx = CoinTx {
            version: 2,
            inputs: vec![CoinTxInput {
                txid: prev_txid,
                vout: 0,
                script_sig: vec![0x51],
                sequence: 0xffff_ffff,
                witness: Vec::new(),
            }],
            outputs: vec![CoinTxOutput {
                value,
                script_pub_key: script,
            }],
            locktime: 0,
        };
        let (hex, _) = tx.serialize_for_chain(self.coin).unwrap();
        self.submit_tx(&hex).unwrap()
    }

    fn mine_block(&mut self) -> CoinBlockHeader {
        let prev = &self.blocks.last().unwrap().header;
        let height = prev.height + 1;
        let prev_hash_le = prev.hash_le();
        self.next_time = self.next_time.saturating_add(600);
        let cb = Self::make_coinbase(height);
        let (cb_hex, cb_id) = cb.serialize_for_chain(self.coin).unwrap();
        let mut txids = vec![cb_id.clone()];
        let pending = std::mem::take(&mut self.mempool);
        txids.extend(pending);
        let (root_le, _) = build_merkle_root_and_proof(&txids, 0);
        let hdr = mine_coin_header(self.coin, height, prev_hash_le, root_le, self.next_time, REGTEST_BITS);
        self.header_chain.append_header(hdr.clone()).unwrap();
        self.txs.insert(
            cb_id,
            StoredTx {
                tx: cb,
                hex: cb_hex,
                block_height: Some(height),
                block_time: Some(hdr.time as u64),
                pos: Some(0),
            },
        );
        for (i, id) in txids.iter().enumerate().skip(1) {
            if let Some(st) = self.txs.get_mut(id) {
                st.block_height = Some(height);
                st.block_time = Some(hdr.time as u64);
                st.pos = Some(i);
            }
        }
        self.blocks.push(MinedBlock {
            header: hdr.clone(),
            txids,
        });
        hdr
    }
}

struct LocalUtxoChainTwin {
    base_url: String,
    state: Arc<Mutex<TwinState>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LocalUtxoChainTwin {
    fn start(coin: MarketCoin, start_time: u32) -> Self {
        let state = Arc::new(Mutex::new(TwinState::new(coin, start_time)));
        let stop = Arc::new(AtomicBool::new(false));
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let st_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(25)) else {
                    continue;
                };
                let url = req.url().to_string();
                let method = req.method().as_str().to_string();
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let (code, ctype, payload) = handle_esplora_req(&st_bg, &method, &url, &body);
                let resp = tiny_http::Response::from_string(payload)
                    .with_status_code(code)
                    .with_header(
                        tiny_http::Header::from_bytes(b"Content-Type", ctype.as_bytes()).unwrap(),
                    );
                let _ = req.respond(resp);
            }
        });
        Self {
            base_url,
            state,
            stop,
            thread: Some(thread),
        }
    }

    fn client(&self) -> CoinChainClient {
        CoinChainClient::with_base_url(&self.base_url).unwrap()
    }

    fn fund_script(&self, script: Vec<u8>, value: u64) -> String {
        self.state.lock().unwrap().fund_script(script, value)
    }

    fn mine_blocks(&self, count: usize) {
        let mut st = self.state.lock().unwrap();
        for _ in 0..count {
            st.mine_block();
        }
    }

    fn advance_time(&self, secs: u32) {
        let mut st = self.state.lock().unwrap();
        st.next_time = st.next_time.saturating_add(secs);
    }

    fn tip_time(&self) -> u32 {
        self.state.lock().unwrap().tip_time()
    }

    fn header_chain(&self) -> CoinHeaderChain {
        self.state.lock().unwrap().header_chain.clone()
    }

    fn all_headers(&self) -> Vec<CoinBlockHeader> {
        self.state.lock().unwrap().blocks.iter().map(|b| b.header.clone()).collect()
    }

    fn burial_proof(&self, txid: &str) -> CoinBurialProof {
        let st = self.state.lock().unwrap();
        let entry = st.txs.get(txid).unwrap();
        let h = entry.block_height.unwrap();
        let pos = entry.pos.unwrap();
        let blk = st.blocks.iter().find(|b| b.header.height == h).unwrap();
        let (_, path) = build_merkle_root_and_proof(&blk.txids, pos);
        CoinBurialProof {
            tx: entry.hex.clone(),
            path,
            pos,
            height: h,
            header: encode_hex(&blk.header.raw),
        }
    }

    fn block_coinbase_txid(&self, height: u64) -> String {
        let st = self.state.lock().unwrap();
        st.blocks
            .iter()
            .find(|b| b.header.height == height)
            .unwrap()
            .txids[0]
            .clone()
    }
}

impl Drop for LocalUtxoChainTwin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn handle_esplora_req(
    state: &Arc<Mutex<TwinState>>,
    method: &str,
    url: &str,
    body: &str,
) -> (u16, &'static str, String) {
    let path = url.split('?').next().unwrap_or(url);
    let mut st = state.lock().unwrap();
    if method == "POST" && path == "/tx" {
        return match st.submit_tx(body.trim()) {
            Ok(txid) => (200, "text/plain", txid),
            Err(e) => (400, "text/plain", e),
        };
    }
    if path == "/blocks/tip/height" {
        return (200, "text/plain", st.header_chain.tip_height().to_string());
    }
    if path == "/blocks" {
        let arr: Vec<Value> = st
            .blocks
            .iter()
            .rev()
            .take(10)
            .map(|b| {
                json!({
                    "id": b.header.hash_be_hex(),
                    "height": b.header.height,
                    "timestamp": b.header.time,
                })
            })
            .collect();
        return (200, "application/json", Value::Array(arr).to_string());
    }
    if path == "/fee-estimates" {
        return (200, "application/json", json!({"1": 2.0, "3": 2.0, "6": 1.0}).to_string());
    }
    if let Some(h_str) = path.strip_prefix("/block-height/") {
        if let Ok(h) = h_str.parse::<u64>() {
            if let Some(b) = st.blocks.iter().find(|b| b.header.height == h) {
                return (200, "text/plain", b.header.hash_be_hex());
            }
        }
        return (404, "text/plain", "block not found".into());
    }
    if let Some(rest) = path.strip_prefix("/block/") {
        if let Some(hash) = rest.strip_suffix("/header") {
            if let Some(b) = st.blocks.iter().find(|b| b.header.hash_be_hex().eq_ignore_ascii_case(hash)) {
                return (200, "text/plain", encode_hex(&b.header.raw));
            }
        }
        return (404, "text/plain", "header not found".into());
    }
    if let Some(rest) = path.strip_prefix("/address/") {
        if let Some(addr) = rest.strip_suffix("/utxo") {
            let Ok(want_script) = address_to_coin_locking_script(st.coin, addr) else {
                return (400, "text/plain", "bad address".into());
            };
            let mut rows = Vec::new();
            for (txid, entry) in &st.txs {
                for (vout, out) in entry.tx.outputs.iter().enumerate() {
                    if out.script_pub_key == want_script
                        && !st.spent_by.contains_key(&(txid.clone(), vout as u32))
                    {
                        rows.push(json!({
                            "txid": txid,
                            "vout": vout,
                            "value": out.value,
                            "status": {
                                "confirmed": entry.block_height.is_some(),
                                "block_height": entry.block_height,
                                "block_time": entry.block_time,
                            }
                        }));
                    }
                }
            }
            return (200, "application/json", Value::Array(rows).to_string());
        }
        if let Some(addr) = rest.strip_suffix("/txs") {
            let Ok(want_script) = address_to_coin_locking_script(st.coin, addr) else {
                return (400, "text/plain", "bad address".into());
            };
            let mut rows = Vec::new();
            for (txid, entry) in &st.txs {
                if entry.tx.outputs.iter().any(|o| o.script_pub_key == want_script) {
                    rows.push(json!({ "txid": txid }));
                }
            }
            return (200, "application/json", Value::Array(rows).to_string());
        }
    }
    if let Some(rest) = path.strip_prefix("/tx/") {
        if let Some(id) = rest.strip_suffix("/hex") {
            return match st.txs.get(&id.to_ascii_lowercase()) {
                Some(e) => (200, "text/plain", e.hex.clone()),
                None => (404, "text/plain", "not found".into()),
            };
        }
        if let Some(id) = rest.strip_suffix("/status") {
            return match st.txs.get(&id.to_ascii_lowercase()) {
                Some(e) => (
                    200,
                    "application/json",
                    json!({
                        "confirmed": e.block_height.is_some(),
                        "block_height": e.block_height,
                        "block_time": e.block_time,
                    })
                    .to_string(),
                ),
                None => (404, "text/plain", "not found".into()),
            };
        }
        if let Some(id) = rest.strip_suffix("/merkle-proof") {
            if let Some(e) = st.txs.get(&id.to_ascii_lowercase()) {
                if let (Some(h), Some(pos)) = (e.block_height, e.pos) {
                    if let Some(blk) = st.blocks.iter().find(|b| b.header.height == h) {
                        let (_, path) = build_merkle_root_and_proof(&blk.txids, pos);
                        return (
                            200,
                            "application/json",
                            json!({
                                "block_height": h,
                                "merkle": path,
                                "pos": pos,
                            })
                            .to_string(),
                        );
                    }
                }
            }
            return (404, "text/plain", "unconfirmed or missing".into());
        }
        if let Some((id, vout_s)) = rest.split_once("/outspend/") {
            if let Ok(vout) = vout_s.parse::<u32>() {
                let key = (id.to_ascii_lowercase(), vout);
                return match st.spent_by.get(&key) {
                    Some(sp) => (200, "application/json", json!({ "spent": true, "txid": sp }).to_string()),
                    None => (200, "application/json", json!({ "spent": false }).to_string()),
                };
            }
        }
    }
    (404, "text/plain", format!("unhandled route: {method} {path}"))
}

// ---------------------------------------------------------------------------
// Real HTTP JSON-RPC 2.0 Local Arc EVM Twin
// ---------------------------------------------------------------------------

fn decode_rlp_list(raw: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    if raw.is_empty() {
        return Err("empty rlp".into());
    }
    let (mut pos, end) = if raw[0] >= 0xc0 && raw[0] <= 0xf7 {
        (1usize, 1 + (raw[0] - 0xc0) as usize)
    } else if raw[0] > 0xf7 {
        let ll = (raw[0] - 0xf7) as usize;
        let mut len = 0usize;
        for &b in &raw[1..1 + ll] {
            len = (len << 8) | b as usize;
        }
        (1 + ll, 1 + ll + len)
    } else {
        return Err("not an rlp list".into());
    };
    if end > raw.len() {
        return Err("truncated rlp list".into());
    }
    let mut items = Vec::new();
    while pos < end {
        let b = raw[pos];
        if b < 0x80 {
            items.push(vec![b]);
            pos += 1;
        } else if b <= 0xb7 {
            let l = (b - 0x80) as usize;
            items.push(raw[pos + 1..pos + 1 + l].to_vec());
            pos += 1 + l;
        } else if b <= 0xbf {
            let ll = (b - 0xb7) as usize;
            let mut l = 0usize;
            for &x in &raw[pos + 1..pos + 1 + ll] {
                l = (l << 8) | x as usize;
            }
            items.push(raw[pos + 1 + ll..pos + 1 + ll + l].to_vec());
            pos += 1 + ll + l;
        } else {
            return Err("nested list not expected in legacy tx".into());
        }
    }
    Ok(items)
}

fn pad_topic_addr(addr: &str) -> String {
    let clean = addr.trim().strip_prefix("0x").unwrap_or(addr.trim()).to_ascii_lowercase();
    format!("0x{:0>64}", clean)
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

struct LocalArcEvmTwin {
    rpc_url: String,
    state: Arc<Mutex<ArcTwinState>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LocalArcEvmTwin {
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
        let k = addr.to_ascii_lowercase();
        *st.balances.entry(k).or_insert(0) += atoms;
    }

    fn set_default_sender(&self, addr: &str) {
        self.state.lock().unwrap().default_sender = Some(addr.to_ascii_lowercase());
    }

    fn set_fail_send_raw(&self, fail: bool) {
        self.state.lock().unwrap().fail_send_raw = fail;
    }

    fn balance_of(&self, addr: &str) -> u128 {
        *self.state.lock().unwrap().balances.get(&addr.to_ascii_lowercase()).unwrap_or(&0)
    }

    fn insert_custom_receipt(&self, tx_hash: &str, receipt: Value) {
        self.state
            .lock()
            .unwrap()
            .receipts
            .insert(tx_hash.to_ascii_lowercase(), receipt);
    }

    fn submit_signed_transfer(&self, from: &str, key: &SecretKeyBytes, to: &str, atoms: u128) -> String {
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
        let client = ArcRpcClient::with_url(
            handcash_app::arc_usd::ArcNetwork::Mainnet,
            &self.rpc_url,
        )
        .unwrap();
        rt.block_on(client.eth_send_raw_transaction(&raw)).unwrap()
    }
}

impl Drop for LocalArcEvmTwin {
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
    let params = req.get("params").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut st = state.lock().unwrap();
    match method {
        "eth_chainId" => json!({ "jsonrpc": "2.0", "id": id, "result": format!("0x{:x}", st.chain_id) }),
        "eth_blockNumber" => json!({ "jsonrpc": "2.0", "id": id, "result": format!("0x{:x}", st.block_number) }),
        "eth_gasPrice" => json!({ "jsonrpc": "2.0", "id": id, "result": "0x3b9aca00" }),
        "eth_estimateGas" => json!({ "jsonrpc": "2.0", "id": id, "result": "0xfde8" }),
        "eth_getTransactionCount" => {
            let addr = params.first().and_then(Value::as_str).unwrap_or_default().to_ascii_lowercase();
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
                return json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": "local twin payout disabled" } });
            }
            let raw_hex = params.first().and_then(Value::as_str).unwrap_or_default();
            let raw = decode_hex(raw_hex.strip_prefix("0x").unwrap_or(raw_hex)).unwrap();
            let items = decode_rlp_list(&raw).unwrap();
            assert_eq!(items.len(), 9, "legacy EIP-155 tx must have 9 RLP fields");
            let to_contract = format!("0x{}", encode_hex(&items[3]));
            assert!(to_contract.eq_ignore_ascii_case(ARC_USDC_ERC20));
            let calldata = &items[5];
            assert_eq!(&calldata[0..4], &[0xa9, 0x05, 0x9c, 0xbb]);
            let recipient = format!("0x{}", encode_hex(&calldata[16..36]));
            let atoms = decode_uint256_u128(&encode_hex(&calldata[36..68])).unwrap();
            let sender = st.default_sender.clone().unwrap_or_else(|| "0x".to_string() + &"00".repeat(20));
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
            let h = params.first().and_then(Value::as_str).unwrap_or_default().to_ascii_lowercase();
            let res = st.receipts.get(&h).cloned().unwrap_or(Value::Null);
            json!({ "jsonrpc": "2.0", "id": id, "result": res })
        }
        _ => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("unknown method {method}") } }),
    }
}

// ---------------------------------------------------------------------------
// E2E Test 1: Block Headers, Confirmations & SPV Merkle Proofs (All 4 UTXO Coins)
// ---------------------------------------------------------------------------

#[test]
fn local_e2e_block_headers_confirmations_and_spv_merkle_proofs_all_utxo_chains() {
    let dir = temp_dir("spv-all-utxo");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (summary, _) = svc
        .restore_vault_root_key_onboard("spv-test", &"11".repeat(32), "main")
        .unwrap();
    let rt = svc.engine.runtime_handle();

    for coin in [MarketCoin::Btc, MarketCoin::Ltc, MarketCoin::Bch, MarketCoin::Doge] {
        let twin = LocalUtxoChainTwin::start(coin, 1_750_000_000);
        let client = twin.client();
        let depth = coin_confirmations(coin);
        let addr = svc.derive_account_coin_address(coin).unwrap();
        let script = address_to_coin_locking_script(coin, &addr).unwrap();

        // 1. Broadcast deposit -> 0 confirmations -> unconfirmed / shallow
        let txid = twin.fund_script(script.clone(), 500_000);
        let pre_mine = rt.block_on(client.prove_burial(coin, &txid, 0, &script, 500_000, &twin.header_chain()));
        assert_eq!(
            pre_mine,
            Err(BurialRefusal::Shallow {
                confirmations: 0,
                required: depth,
            })
        );
        rt.block_on(refresh_coin_wallet(&svc, coin, Some(&twin.base_url))).unwrap();
        let (spend0, conf0) = compute_coin_balance(&read_coin_state(&svc, &summary, coin));
        assert_eq!(spend0, 0);
        assert_eq!(conf0, 500_000);

        // 2. Mine 1 block -> confirming (1 of `depth` confirmations)
        twin.mine_blocks(1);
        let conf1_err = rt.block_on(client.prove_burial(coin, &txid, 0, &script, 500_000, &twin.header_chain()));
        assert_eq!(
            conf1_err,
            Err(BurialRefusal::Shallow {
                confirmations: 1,
                required: depth,
            })
        );

        // 3. Mine remaining `depth - 1` blocks -> buried & spendable!
        twin.mine_blocks((depth - 1) as usize);
        let anchor = twin.header_chain();
        verify_coin_header_chain(coin, &twin.all_headers()).unwrap();
        let verified = rt
            .block_on(client.prove_burial(coin, &txid, 0, &script, 500_000, &anchor))
            .unwrap();
        assert_eq!(verified.value, 500_000);
        assert_eq!(verified.confirmations, depth);

        rt.block_on(refresh_coin_wallet(&svc, coin, Some(&twin.base_url))).unwrap();
        let (spend_ok, conf_ok) = compute_coin_balance(&read_coin_state(&svc, &summary, coin));
        assert_eq!(spend_ok, 500_000);
        assert_eq!(conf_ok, 0);

        // 4. Negative SPV tamper checks
        let good_proof = twin.burial_proof(&txid);
        // 4a. Tampered Merkle sibling
        let mut bad_merkle = good_proof.clone();
        bad_merkle.path = bad_merkle.path.iter().map(|_| "ff".repeat(32)).collect();
        assert!(matches!(
            verify_coin_burial_proof(coin, &bad_merkle, &txid, 0, &script, 500_000, &anchor, depth),
            Err(BurialRefusal::Merkle(_))
        ));
        // 4b. Under-backed value
        assert!(matches!(
            verify_coin_burial_proof(coin, &good_proof, &txid, 0, &script, 500_001, &anchor, depth),
            Err(BurialRefusal::UnderBacked { .. })
        ));
        // 4c. Wrong script
        assert!(matches!(
            verify_coin_burial_proof(coin, &good_proof, &txid, 0, &[0x51], 500_000, &anchor, depth),
            Err(BurialRefusal::WrongScript)
        ));
        // 4d. Coinbase deposit refused
        let cb_txid = twin.block_coinbase_txid(good_proof.height);
        let cb_proof = twin.burial_proof(&cb_txid);
        assert!(matches!(
            verify_coin_burial_proof(coin, &cb_proof, &cb_txid, 0, &[0x51], 1, &anchor, depth),
            Err(BurialRefusal::Coinbase)
        ));
        // 4e. Off-chain / forked header at same height refused
        let mut forked_raw = decode_hex(&good_proof.header).unwrap();
        // Re-mine a competing block at the same height with a different timestamp
        let alt_hdr = mine_coin_header(
            coin,
            good_proof.height,
            anchor.get(good_proof.height - 1).unwrap().hash_le(),
            merkle_root_from_proof(&txid, &good_proof.path, good_proof.pos).unwrap(),
            anchor.get(good_proof.height).unwrap().time + 17,
            REGTEST_BITS,
        );
        assert_ne!(alt_hdr.raw, forked_raw);
        forked_raw.copy_from_slice(&alt_hdr.raw);
        let mut off_chain = good_proof.clone();
        off_chain.header = encode_hex(&forked_raw);
        assert!(matches!(
            verify_coin_burial_proof(coin, &off_chain, &txid, 0, &script, 500_000, &anchor, depth),
            Err(BurialRefusal::OffChain(_))
        ));
    }

    // 5. CVE-2017-12842: 64-byte stripped transaction refused
    let twin = LocalUtxoChainTwin::start(MarketCoin::Btc, 1_750_000_000);
    let tx64 = CoinTx {
        version: 2,
        inputs: vec![CoinTxInput {
            txid: "22".repeat(32),
            vout: 0,
            script_sig: Vec::new(),
            sequence: 0xffff_ffff,
            witness: Vec::new(),
        }],
        outputs: vec![CoinTxOutput {
            value: 10_000,
            script_pub_key: vec![0x51, 0x51, 0x51, 0x51], // 4 + 1 + 41 + 1 + 8 + 1 + 4 + 4 = 64 bytes exact!
        }],
        locktime: 0,
    };
    assert_eq!(tx64.serialize_no_witness().unwrap().len(), 64);
    let tx64_id = tx64.txid().unwrap();
    let (hex64, _) = tx64.serialize_for_chain(MarketCoin::Btc).unwrap();
    let dummy_proof = CoinBurialProof {
        tx: hex64,
        path: Vec::new(),
        pos: 0,
        height: 100,
        header: encode_hex(&twin.header_chain().tip().raw),
    };
    assert!(matches!(
        verify_coin_burial_proof(MarketCoin::Btc, &dummy_proof, &tx64_id, 0, &[0x51, 0x51, 0x51, 0x51], 10_000, &twin.header_chain(), 1),
        Err(BurialRefusal::Malformed(ref m)) if m.contains("64-byte")
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// E2E Test 2: BSV HeaderChain (PoW + Reorg) + BRC-74 BUMP + verify_beef_spv
// ---------------------------------------------------------------------------

#[test]
fn local_e2e_bsv_header_chain_reorg_bump_and_atomic_beef_spv() {
    let regtest_limit = [0x7fu8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

    let mine_bsv_hdr = |height: u64, prev_hash: &str, merkle_root: &str, time: u32| -> BlockHeader {
        for nonce in 0u32..1_000_000 {
            let mut h = BlockHeader {
                height,
                hash: String::new(),
                version: 1,
                previous_hash: prev_hash.to_string(),
                merkle_root: merkle_root.to_string(),
                time,
                bits: REGTEST_BITS,
                nonce,
            };
            h.hash = h.computed_hash().unwrap();
            if h.verify_pow(&regtest_limit, None).is_ok() {
                return h;
            }
        }
        panic!("failed to mine regtest BSV header");
    };

    let cp = mine_bsv_hdr(100, &"00".repeat(32), &"11".repeat(32), 1_750_000_000);
    let mut chain = HeaderChain::with_checkpoint(cp.clone(), regtest_limit).unwrap();
    let tx0 = "aa".repeat(32);
    let tx1 = "bb".repeat(32);
    let (root_le, path) = build_merkle_root_and_proof(&[tx0.clone(), tx1.clone()], 1);
    let root_be = encode_hex(&rev32(root_le));
    let b101 = mine_bsv_hdr(101, &cp.hash, &root_be, 1_750_000_600);
    chain.append_header(b101.clone(), None).unwrap();
    assert_eq!(chain.tip().height, 101);

    // Construct BRC-74 BUMP for tx1 at offset 1 and verify computed root == mined block merkle root
    let tx1_le = rev32(decode_hex(&tx1).unwrap().try_into().unwrap());
    let sib_le = rev32(decode_hex(&path[0]).unwrap().try_into().unwrap());
    let bump = Bump {
        block_height: 101,
        path: vec![vec![
            BumpLeaf { offset: 0, hash: Some(sib_le), txid: false, duplicate: false },
            BumpLeaf { offset: 1, hash: Some(tx1_le), txid: true, duplicate: false },
        ]],
    };
    assert_eq!(bump.compute_merkle_root(&tx1).unwrap(), root_be);
    // Reorg: a longer competing branch from checkpoint (height 101..102) strictly beats height 101
    let fork101 = mine_bsv_hdr(101, &cp.hash, &"22".repeat(32), 1_750_000_610);
    let fork102 = mine_bsv_hdr(102, &fork101.hash, &"33".repeat(32), 1_750_001_210);
    let switched = chain.submit_branch(&[fork101, fork102.clone()], None).unwrap();
    assert!(switched);
    assert_eq!(chain.tip().height, 102);
    assert_eq!(chain.tip().hash, fork102.hash);

    // Full verify_beef_spv against real mainnet self-proving genesis header (BSV_POW_LIMIT_BE)
    let genesis_cb_hex = "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff4d04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73ffffffff0100f2052a01000000434104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000";
    let genesis_tx = Transaction::from_bytes(&decode_hex(genesis_cb_hex).unwrap()).unwrap();
    let genesis_txid = genesis_tx.txid_hex().unwrap();
    let genesis_hdr = BlockHeader {
        height: 0,
        hash: "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f".into(),
        version: 1,
        previous_hash: "00".repeat(32),
        merkle_root: genesis_txid.clone(),
        time: 1_231_006_505,
        bits: 0x1d00_ffff,
        nonce: 2_083_236_893,
    };
    assert!(genesis_hdr.self_proving());
    let genesis_bump = Bump {
        block_height: 0,
        path: vec![vec![BumpLeaf {
            offset: 0,
            hash: Some(rev32(decode_hex(&genesis_txid).unwrap().try_into().unwrap())),
            txid: true,
            duplicate: false,
        }]],
    };
    let mut beef = Beef::default();
    beef.bumps.push(genesis_bump);
    beef.txs.insert(
        genesis_txid.clone(),
        handcash_bitcoin::beef::BeefTx {
            txid: genesis_txid.clone(),
            tx: Some(genesis_tx),
            bump_index: Some(0),
            is_txid_only: false,
        },
    );
    struct SingleHdr(BlockHeader);
    impl HeaderChainView for SingleHdr {
        fn verified_header(&self, height: u64) -> Option<BlockHeader> {
            (height == self.0.height).then(|| self.0.clone())
        }
    }
    let spv_ok = verify_beef_spv(&beef, Some(&genesis_txid), &SingleHdr(genesis_hdr.clone())).unwrap();
    assert_eq!(spv_ok.mined_block_height, Some(0));
    // Forged PoW header (regtest bits) MUST be refused by verify_beef_spv
    assert!(verify_beef_spv(&beef, Some(&genesis_txid), &SingleHdr(cp)).is_err());
}

// ---------------------------------------------------------------------------
// E2E Test 3: Two-Party Atomic HTLC Swap (BTC <-> LTC) + Watchtower Claim
// ---------------------------------------------------------------------------

#[test]
fn local_e2e_two_party_atomic_htlc_swap_claim_and_watchtower() {
    let dir_maker = temp_dir("swap-maker");
    let dir_taker = temp_dir("swap-taker");
    let maker_svc = AppServices::open_in(dir_maker.clone(), false).unwrap();
    let taker_svc = AppServices::open_in(dir_taker.clone(), false).unwrap();
    let (maker_sum, _) = maker_svc
        .restore_vault_root_key_onboard("maker", &"31".repeat(32), "main")
        .unwrap();
    let (_taker_sum, _) = taker_svc
        .restore_vault_root_key_onboard("taker", &"41".repeat(32), "main")
        .unwrap();
    let maker_root = maker_svc.active_root_secret().unwrap();
    let taker_root = taker_svc.active_root_secret().unwrap();
    let rt = maker_svc.engine.runtime_handle();

    let btc_twin = LocalUtxoChainTwin::start(MarketCoin::Btc, 1_750_000_000);
    let ltc_twin = LocalUtxoChainTwin::start(MarketCoin::Ltc, 1_750_000_000);
    let btc_client = btc_twin.client();
    let ltc_client = ltc_twin.client();

    // 1. Maker signs canonical swap offer (gives 20 LTC for 1 BTC); Taker verifies & routes
    let now = now_ms();
    let offer = SwapOffer {
        v: 1,
        maker: maker_sum.identity_key.clone(),
        give: "ltc".into(),
        get: "btc".into(),
        price: OfferPrice {
            give: "2000000000".into(),
            get: "100000000".into(),
        },
        min_get: "100000".into(),
        max_get: "100000000".into(),
        created_at: now - 5_000,
        expires_at: now + 3_600_000,
        nonce: "ef".repeat(32),
        messagebox: None,
    };
    let signed = sign_swap_offer(offer, &maker_root).unwrap();
    verify_swap_offer(&signed, now).unwrap();
    let pay_btc = 1_000_000u128; // 0.01 BTC
    let routes = route_swap(MarketCoin::Btc, MarketCoin::Ltc, pay_btc, &[signed], None, now, None, &HashMap::new());
    assert_eq!(routes.len(), 1);
    let fee = swap_fee(MarketCoin::Ltc, MarketCoin::Btc, pay_btc, 20_000_000);
    let (taker_pays, taker_receives, fee_amt) = taker_totals(pay_btc, 20_000_000, fee);
    assert_eq!(taker_pays, pay_btc);
    assert!(fee_amt > 0 && taker_receives < 20_000_000);

    // 2. Fund Taker on BTC and Maker on LTC with synthetic UTXOs
    let taker_btc_addr = derive_native_coin_address(&taker_root, MarketCoin::Btc, false).unwrap();
    let maker_ltc_addr = derive_native_coin_address(&maker_root, MarketCoin::Ltc, false).unwrap();
    let maker_btc_addr = derive_native_coin_address(&maker_root, MarketCoin::Btc, false).unwrap();
    let taker_ltc_addr = derive_native_coin_address(&taker_root, MarketCoin::Ltc, false).unwrap();
    btc_twin.fund_script(address_to_coin_locking_script(MarketCoin::Btc, &taker_btc_addr).unwrap(), 2_000_000);
    ltc_twin.fund_script(address_to_coin_locking_script(MarketCoin::Ltc, &maker_ltc_addr).unwrap(), 30_000_000);
    btc_twin.mine_blocks(3);
    ltc_twin.mine_blocks(6);

    // 3. Build HTLC terms & scripts
    let secret = [0x77u8; 32];
    let secret_hash = sha256(&secret);
    let maker_btc_key = derive_coin_private_key(&maker_root, MarketCoin::Btc).unwrap();
    let taker_btc_key = derive_coin_private_key(&taker_root, MarketCoin::Btc).unwrap();
    let maker_ltc_key = derive_coin_private_key(&maker_root, MarketCoin::Ltc).unwrap();
    let taker_ltc_key = derive_coin_private_key(&taker_root, MarketCoin::Ltc).unwrap();
    let taker_locktime = btc_twin.tip_time() + 72 * 3600;
    let maker_locktime = ltc_twin.tip_time() + 48 * 3600;

    let btc_htlc = htlc_script(
        MarketCoin::Btc,
        &HtlcTerms {
            hash: secret_hash,
            claim_pub: maker_btc_key.public_key_compressed().unwrap(),
            refund_pub: taker_btc_key.public_key_compressed().unwrap(),
            locktime: taker_locktime,
            cosign_pub: None,
        },
    )
    .unwrap();
    let (btc_spk, _) = htlc_output(MarketCoin::Btc, &btc_htlc).unwrap();
    let ltc_htlc = htlc_script(
        MarketCoin::Ltc,
        &HtlcTerms {
            hash: secret_hash,
            claim_pub: taker_ltc_key.public_key_compressed().unwrap(),
            refund_pub: maker_ltc_key.public_key_compressed().unwrap(),
            locktime: maker_locktime,
            cosign_pub: None,
        },
    )
    .unwrap();
    let (ltc_spk, _) = htlc_output(MarketCoin::Ltc, &ltc_htlc).unwrap();

    // 4. Taker builds, signs, and broadcasts BTC lock; mines 3 blocks; Maker proves SPV burial
    let taker_utxos = rt.block_on(btc_client.address_utxos(MarketCoin::Btc, &taker_btc_addr)).unwrap();
    let (_, btc_lock_hex, btc_lock_txid, _) =
        build_and_sign_coin_tx(MarketCoin::Btc, &taker_root, &taker_utxos, &[(btc_spk.clone(), pay_btc as u64)], 2.0)
            .unwrap();
    assert_eq!(rt.block_on(btc_client.broadcast(MarketCoin::Btc, &btc_lock_hex)).unwrap(), btc_lock_txid);
    btc_twin.mine_blocks(3);
    let btc_burial = rt
        .block_on(btc_client.prove_burial(MarketCoin::Btc, &btc_lock_txid, 0, &btc_spk, pay_btc as u64, &btc_twin.header_chain()))
        .unwrap();
    assert_eq!(btc_burial.value, pay_btc as u64);

    // 5. Maker builds, signs, and broadcasts LTC lock; mines 6 blocks; Taker proves SPV burial
    let maker_utxos = rt.block_on(ltc_client.address_utxos(MarketCoin::Ltc, &maker_ltc_addr)).unwrap();
    let (_, ltc_lock_hex, ltc_lock_txid, _) = build_and_sign_coin_tx(
        MarketCoin::Ltc,
        &maker_root,
        &maker_utxos,
        &[(ltc_spk.clone(), taker_receives as u64)],
        2.0,
    )
    .unwrap();
    assert_eq!(rt.block_on(ltc_client.broadcast(MarketCoin::Ltc, &ltc_lock_hex)).unwrap(), ltc_lock_txid);
    ltc_twin.mine_blocks(6);
    let ltc_burial = rt
        .block_on(ltc_client.prove_burial(MarketCoin::Ltc, &ltc_lock_txid, 0, &ltc_spk, taker_receives as u64, &ltc_twin.header_chain()))
        .unwrap();
    assert_eq!(ltc_burial.value, taker_receives as u64);

    // 6. Maker pre-signs watchtower BTC claim BEFORE secret is revealed
    let btc_coin = HtlcCoin {
        txid: btc_lock_txid.clone(),
        vout: 0,
        amount: pay_btc as u64,
        script: btc_htlc.clone(),
    };
    let maker_btc_receive = address_to_coin_locking_script(MarketCoin::Btc, &maker_btc_addr).unwrap();
    let tower_tpl = presign_claim(MarketCoin::Btc, &btc_coin, &maker_btc_receive, &maker_btc_key, 8.0).unwrap();

    // 7. Taker claims Maker's LTC lock using 32-byte secret
    let ltc_coin = HtlcCoin {
        txid: ltc_lock_txid.clone(),
        vout: 0,
        amount: taker_receives as u64,
        script: ltc_htlc.clone(),
    };
    let taker_ltc_receive = address_to_coin_locking_script(MarketCoin::Ltc, &taker_ltc_addr).unwrap();
    let taker_claim = sign_htlc_spend(
        MarketCoin::Ltc,
        &[ltc_coin],
        &taker_ltc_receive,
        &taker_ltc_key,
        &HtlcSpendPath::Claim { preimage: secret },
        None,
        4.0,
    )
    .unwrap();
    rt.block_on(ltc_client.broadcast(MarketCoin::Ltc, &taker_claim.hex)).unwrap();
    ltc_twin.mine_blocks(1);

    // 8. Maker watches LTC lock outspend, extracts secret, fills watchtower BTC claim & broadcasts
    let ltc_spender = rt
        .block_on(ltc_client.outspend_tx(MarketCoin::Ltc, &ltc_lock_txid, 0))
        .unwrap()
        .expect("LTC lock must be spent by taker claim");
    let extracted_secret = read_secret(MarketCoin::Ltc, &ltc_spender, 0, &secret_hash)
        .expect("secret must be extracted from LTC claim witness");
    assert_eq!(extracted_secret, secret);

    let (maker_claim_hex, maker_claim_txid, maker_claim_val) =
        fill_claim(&tower_tpl, &extracted_secret, &encode_hex(&secret_hash)).unwrap();
    assert_eq!(rt.block_on(btc_client.broadcast(MarketCoin::Btc, &maker_claim_hex)).unwrap(), maker_claim_txid);
    btc_twin.mine_blocks(1);

    // 9. Verify both sides received their swapped coins on-chain
    let maker_btc_final = rt.block_on(btc_client.address_utxos(MarketCoin::Btc, &maker_btc_addr)).unwrap();
    let taker_ltc_final = rt.block_on(ltc_client.address_utxos(MarketCoin::Ltc, &taker_ltc_addr)).unwrap();
    assert_eq!(maker_btc_final.iter().map(|u| u.value).sum::<u64>(), maker_claim_val);
    assert_eq!(taker_ltc_final.iter().map(|u| u.value).sum::<u64>(), taker_claim.tx.outputs[0].value);

    let _ = std::fs::remove_dir_all(&dir_maker);
    let _ = std::fs::remove_dir_all(&dir_taker);
}

// ---------------------------------------------------------------------------
// E2E Test 4: HTLC Abort + Timelock Refund + BSV Co-Signed Refund
// ---------------------------------------------------------------------------

#[test]
fn local_e2e_htlc_abort_timelock_refund_and_bsv_cosigned_refund() {
    let btc_twin = LocalUtxoChainTwin::start(MarketCoin::Btc, 1_750_000_000);
    let btc_client = btc_twin.client();
    let rt = tokio::runtime::Runtime::new().unwrap();

    let taker_root = SecretKeyBytes::from_hex(&"51".repeat(32)).unwrap();
    let maker_root = SecretKeyBytes::from_hex(&"61".repeat(32)).unwrap();
    let taker_key = derive_coin_private_key(&taker_root, MarketCoin::Btc).unwrap();
    let maker_key = derive_coin_private_key(&maker_root, MarketCoin::Btc).unwrap();
    let taker_addr = derive_native_coin_address(&taker_root, MarketCoin::Btc, false).unwrap();
    let taker_spk = address_to_coin_locking_script(MarketCoin::Btc, &taker_addr).unwrap();

    let secret_hash = sha256(&[0x99u8; 32]);
    let locktime = btc_twin.tip_time() + 72 * 3600;
    let btc_htlc = htlc_script(
        MarketCoin::Btc,
        &HtlcTerms {
            hash: secret_hash,
            claim_pub: maker_key.public_key_compressed().unwrap(),
            refund_pub: taker_key.public_key_compressed().unwrap(),
            locktime,
            cosign_pub: None,
        },
    )
    .unwrap();
    let (htlc_spk, _) = htlc_output(MarketCoin::Btc, &btc_htlc).unwrap();
    let lock_txid = btc_twin.fund_script(htlc_spk, 400_000);
    btc_twin.mine_blocks(3);

    let coin = HtlcCoin {
        txid: lock_txid.clone(),
        vout: 0,
        amount: 400_000,
        script: btc_htlc,
    };
    let refund = sign_htlc_spend(
        MarketCoin::Btc,
        &[coin],
        &taker_spk,
        &taker_key,
        &HtlcSpendPath::Refund { locktime, cosigs: None },
        None,
        4.0,
    )
    .unwrap();
    // Early broadcast BEFORE locktime MUST be rejected by chain rules
    let early_err = rt.block_on(btc_client.broadcast(MarketCoin::Btc, &refund.hex)).unwrap_err();
    assert!(early_err.contains("non-final"), "expected non-final error, got: {early_err}");

    // Advance chain time past locktime -> refund lands and restores taker balance
    btc_twin.advance_time(73 * 3600);
    btc_twin.mine_blocks(1);
    let refunded_txid = rt.block_on(btc_client.broadcast(MarketCoin::Btc, &refund.hex)).unwrap();
    assert_eq!(refunded_txid, refund.txid);
    btc_twin.mine_blocks(1);
    let taker_utxos = rt.block_on(btc_client.address_utxos(MarketCoin::Btc, &taker_addr)).unwrap();
    assert_eq!(taker_utxos.iter().map(|u| u.value).sum::<u64>(), refund.tx.outputs[0].value);

    // BSV v1 co-signed refund check
    let bsv_terms = HtlcTerms {
        hash: secret_hash,
        claim_pub: maker_key.public_key_compressed().unwrap(),
        refund_pub: taker_key.public_key_compressed().unwrap(),
        locktime,
        cosign_pub: Some(maker_key.public_key_compressed().unwrap()),
    };
    let bsv_script = htlc_script(MarketCoin::Bsv, &bsv_terms).unwrap();
    let bsv_coin = HtlcCoin { txid: "aa".repeat(32), vout: 0, amount: 100_000, script: bsv_script };
    let val = bsv_refund_value(bsv_coin.amount);
    let bsv_to = address_to_coin_locking_script(MarketCoin::Bsv, &derive_native_coin_address(&taker_root, MarketCoin::Bsv, false).unwrap()).unwrap();
    let cosig = cosign_bsv_refund(&bsv_coin, &bsv_to, val, locktime, &maker_key).unwrap();
    assert!(bsv_cosign_valid(&bsv_coin, &bsv_to, val, locktime, &maker_key.public_key_compressed().unwrap(), &cosig));
    let bsv_refund = sign_htlc_spend(
        MarketCoin::Bsv,
        &[bsv_coin],
        &bsv_to,
        &taker_key,
        &HtlcSpendPath::Refund { locktime, cosigs: Some(vec![decode_hex(&cosig).unwrap()]) },
        Some(val),
        BSV_FEE_PER_BYTE,
    )
    .unwrap();
    assert_eq!(bsv_refund.tx.outputs[0].value, val);
}

// ---------------------------------------------------------------------------
// E2E Test 5: Full Arc USDC Wrap / Unwrap + BRC-255 Backing + UTXO Burial Wrap
// ---------------------------------------------------------------------------

#[test]
fn local_e2e_arc_usdc_wrap_unwrap_and_utxo_bnt_backing() {
    let dir = temp_dir("arc-wrap-e2e");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let (_summary, _) = svc
        .restore_vault_root_key_onboard("wrap-reserve", &"71".repeat(32), "main")
        .unwrap();
    svc.set_lab_enabled(LabFeature::ArcUsdc, true);
    let rt = svc.engine.runtime_handle();

    let arc_twin = LocalArcEvmTwin::start(ARC_MAINNET_CHAIN_ID);
    let reserve_addr = svc.derive_account_coin_address(MarketCoin::ArcUsd).unwrap();
    let depositor_root = SecretKeyBytes::from_hex(&"81".repeat(32)).unwrap();
    let depositor_key = derive_coin_private_key(&depositor_root, MarketCoin::ArcUsd).unwrap();
    let depositor_addr = derive_native_coin_address(&depositor_root, MarketCoin::ArcUsd, false).unwrap();
    let recipient_root = SecretKeyBytes::from_hex(&"91".repeat(32)).unwrap();
    let recipient_addr = derive_native_coin_address(&recipient_root, MarketCoin::ArcUsd, false).unwrap();

    // 1. Depositor holds 10 USDC on local Arc EVM twin and transfers two deposits to Reserve
    arc_twin.credit(&depositor_addr, 10_000_000);
    let dep_tx1 = arc_twin.submit_signed_transfer(&depositor_addr, &depositor_key, &reserve_addr, 1_500_000);
    let dep_tx2 = arc_twin.submit_signed_transfer(&depositor_addr, &depositor_key, &reserve_addr, 2_500_000);
    // Sync Reserve wallet's native Arc USD balance from local twin
    let (_, synced_atoms) = rt.block_on(refresh_arc_usd_balance(&svc, Some(&arc_twin.rpc_url))).unwrap();
    assert_eq!(synced_atoms, 4_000_000);

    // 2. Plan & execute wrap for both deposits -> verify ArcReceiptProof + bntb backing script
    let plan1 = plan_arc_usdc_fractionalize(&svc, ARC_MAINNET_CHAIN_ID, &dep_tx1, 0, "1500000", Some(ARC_USDC_ERC20)).unwrap();
    assert_eq!(plan1["status"], "planned");
    let w1 = rt
        .block_on(execute_arc_usdc_fractionalize(&svc, ARC_MAINNET_CHAIN_ID, &dep_tx1, 0, "1500000", Some(ARC_USDC_ERC20), Some(&arc_twin.rpc_url)))
        .unwrap();
    assert_eq!(w1["status"], "wrapped");
    assert_eq!(w1["spendable"], "1500000");
    let asset_id = w1["assetId"].as_str().unwrap().to_string();
    let bntb1 = decode_hex(w1["backingScript"].as_str().unwrap()).unwrap();
    let parsed_bntb1 = read_backing_outputs(&[&bntb1]);
    assert_eq!(parsed_bntb1.len(), 1);
    assert_eq!(parsed_bntb1[0].asset_id, None, "initial deploy bntb uses OP_0");
    assert_eq!(parsed_bntb1[0].deposit, arc_deposit_outpoint(&dep_tx1, 0).unwrap());

    // Verify the returned ArcReceiptProof via standalone BRC-255 backing verifier
    let proof1: ArcReceiptProof = serde_json::from_value(w1["proof"].clone()).unwrap();
    let arc_spec = BntBackingSpec {
        chain: BackingChain::Arc,
        reserve: arc_reserve_hex(&reserve_addr).unwrap(),
    };
    assert_eq!(
        check_backing_proof(&arc_spec, &BntBackingProof::ArcReceipt(proof1.clone()), &parsed_bntb1[0].deposit, 1_500_000, None),
        BackingCheckResult::Ok
    );
    let mut registry = BackingDepositRegistry::default();
    registry.claim_deposit(&arc_spec, &parsed_bntb1[0].deposit, w1["mintTxid"].as_str().unwrap()).unwrap();
    // Reusing same deposit for a different mint txid MUST fail
    assert!(registry.claim_deposit(&arc_spec, &parsed_bntb1[0].deposit, &"ff".repeat(32)).is_err());

    // Wrap second deposit -> backing script now carries explicit asset_id
    let w2 = rt
        .block_on(execute_arc_usdc_fractionalize(&svc, ARC_MAINNET_CHAIN_ID, &dep_tx2, 0, "2500000", Some(ARC_USDC_ERC20), Some(&arc_twin.rpc_url)))
        .unwrap();
    assert_eq!(w2["spendable"], "4000000");
    assert_eq!(w2["assetId"].as_str().unwrap(), asset_id);
    let bntb2 = decode_hex(w2["backingScript"].as_str().unwrap()).unwrap();
    let parsed_bntb2 = read_backing_outputs(&[&bntb2]);
    assert_eq!(parsed_bntb2[0].asset_id.as_deref(), Some(asset_id.as_str()));

    // Double-wrap of dep_tx1 MUST fail
    let dup_err = rt
        .block_on(execute_arc_usdc_fractionalize(&svc, ARC_MAINNET_CHAIN_ID, &dep_tx1, 0, "1500000", Some(ARC_USDC_ERC20), Some(&arc_twin.rpc_url)))
        .unwrap_err();
    assert!(dup_err.contains("ARC_WRAP_ALREADY_WRAPPED"));

    // 3. Partial FIFO redeem -> pays real EIP-155 Arc USDC transfer to recipient
    arc_twin.set_default_sender(&reserve_addr);
    let _rplan = plan_arc_usdc_redeem(&svc, ARC_MAINNET_CHAIN_ID, "2000000", &recipient_addr).unwrap();
    let red = rt
        .block_on(execute_arc_usdc_redeem(&svc, ARC_MAINNET_CHAIN_ID, "2000000", &recipient_addr, Some(&arc_twin.rpc_url)))
        .unwrap();
    assert_eq!(red["status"], "redeemed");
    assert_eq!(red["spendable"], "2000000");
    assert_eq!(arc_twin.balance_of(&recipient_addr), 2_000_000);
    assert_eq!(arc_twin.balance_of(&reserve_addr), 2_000_000);
    let listed = list_arc_usdc_wrap_claims(&svc).unwrap();
    assert_eq!(listed["claims"].as_array().unwrap().len(), 1);
    assert_eq!(listed["claims"][0]["atoms"], "2000000");
    assert_eq!(get_arc_usdc_wrap_spendable(&svc).unwrap()["spendable"], "2000000");

    // 4. Re-wrapping already-redeemed dep_tx1 MUST STILL be refused (seen_deposits replay guard)
    let replay_err = rt
        .block_on(execute_arc_usdc_fractionalize(&svc, ARC_MAINNET_CHAIN_ID, &dep_tx1, 0, "1500000", Some(ARC_USDC_ERC20), Some(&arc_twin.rpc_url)))
        .unwrap_err();
    assert!(replay_err.contains("ARC_WRAP_ALREADY_WRAPPED"), "got: {replay_err}");

    // 5. Negative receipt checks: missing status, status 0x0, and testnet chainId mismatch
    let bad_no_status = format!("0x{}", "1a".repeat(32));
    arc_twin.insert_custom_receipt(&bad_no_status, json!({ "logs": [] }));
    let err_no_status = rt
        .block_on(execute_arc_usdc_fractionalize(&svc, ARC_MAINNET_CHAIN_ID, &bad_no_status, 0, "100000", Some(ARC_USDC_ERC20), Some(&arc_twin.rpc_url)))
        .unwrap_err();
    assert!(err_no_status.contains("missing status"), "got: {err_no_status}");

    let bad_failed = format!("0x{}", "2b".repeat(32));
    arc_twin.insert_custom_receipt(&bad_failed, json!({ "status": "0x0", "blockNumber": "0x33", "logs": [] }));
    let err_failed = rt
        .block_on(execute_arc_usdc_fractionalize(&svc, ARC_MAINNET_CHAIN_ID, &bad_failed, 0, "100000", Some(ARC_USDC_ERC20), Some(&arc_twin.rpc_url)))
        .unwrap_err();
    assert!(err_failed.contains("did not succeed"), "got: {err_failed}");
    assert!(plan_arc_usdc_fractionalize(&svc, ARC_TESTNET_CHAIN_ID, &dep_tx1, 0, "100000", Some(ARC_USDC_ERC20)).is_err());

    // 6. BRC-212 burn-before-payout crash resilience: if payout RPC fails, claim stays burned
    arc_twin.set_fail_send_raw(true);
    let payout_err = rt
        .block_on(execute_arc_usdc_redeem(&svc, ARC_MAINNET_CHAIN_ID, "500000", &recipient_addr, Some(&arc_twin.rpc_url)))
        .unwrap_err();
    assert!(payout_err.contains("ARC_WRAP_PAYOUT_FAILED"), "got: {payout_err}");
    assert_eq!(get_arc_usdc_wrap_spendable(&svc).unwrap()["spendable"], "1500000");

    // 7. UTXO (LTC) BNT-backed wrap burial proof verification against real mined LocalUtxoChainTwin
    let ltc_twin = LocalUtxoChainTwin::start(MarketCoin::Ltc, 1_750_000_000);
    let ltc_reserve_addr = svc.derive_account_coin_address(MarketCoin::Ltc).unwrap();
    let ltc_reserve_spk = address_to_coin_locking_script(MarketCoin::Ltc, &ltc_reserve_addr).unwrap();
    let ltc_dep_txid = ltc_twin.fund_script(ltc_reserve_spk.clone(), 1_000_000);
    ltc_twin.mine_blocks(2); // shallow (2 of 6)
    let ltc_spec = BntBackingSpec {
        chain: BackingChain::Ltc,
        reserve: encode_hex(&ltc_reserve_spk),
    };
    let ltc_outpoint = BackingOutpoint { txid: ltc_dep_txid.clone(), vout: 0 };
    let ltc_bntb = decode_hex(&bnt_backing_script(&ltc_outpoint, None).unwrap()).unwrap();
    assert_eq!(read_backing_outputs(&[&ltc_bntb])[0].deposit, ltc_outpoint);
    let shallow_res = check_backing_proof(
        &ltc_spec,
        &BntBackingProof::UtxoBurial(ltc_twin.burial_proof(&ltc_dep_txid)),
        &ltc_outpoint,
        1_000_000,
        Some(&ltc_twin.header_chain()),
    );
    assert!(matches!(shallow_res, BackingCheckResult::Failed { missing: true, .. }));
    ltc_twin.mine_blocks(4); // now 6 of 6 buried!
    let buried_res = check_backing_proof(
        &ltc_spec,
        &BntBackingProof::UtxoBurial(ltc_twin.burial_proof(&ltc_dep_txid)),
        &ltc_outpoint,
        1_000_000,
        Some(&ltc_twin.header_chain()),
    );
    assert_eq!(buried_res, BackingCheckResult::Ok);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settled_ltc_swap_payout_after_zero_balance_transitions_confirming_to_spendable() {
    let dir = temp_dir("ltc-swap-payout");
    let svc = AppServices::open_in(dir.clone(), true).unwrap();
    let (_summary, _) = svc.create_vault("swapper", "supersecret123", "test").unwrap();
    let ltc_twin = LocalUtxoChainTwin::start(MarketCoin::Ltc, 1_750_000_000);
    let rt = tokio::runtime::Runtime::new().unwrap();

    // 1. Initial refresh on an empty wallet records zero balance.
    let empty_state = rt
        .block_on(refresh_coin_wallet(&svc, MarketCoin::Ltc, Some(&ltc_twin.base_url)))
        .expect("initial empty LTC refresh");
    assert_eq!(compute_coin_balance(&empty_state), (0, 0));

    // 2. External swap settles and pays 27_581_868 litoshis to the wallet's BIP-84 address.
    let ltc_addr = svc.derive_account_coin_address(MarketCoin::Ltc).unwrap();
    let ltc_spk = address_to_coin_locking_script(MarketCoin::Ltc, &ltc_addr).unwrap();
    let payout_sats = 27_581_868u64;
    let _payout_txid = ltc_twin.fund_script(ltc_spk, payout_sats);

    // 3. Before burial depth (2 of 6 confs), refresh shows the payout as confirming (not lost).
    ltc_twin.mine_blocks(2);
    let confirming_state = rt
        .block_on(refresh_coin_wallet(&svc, MarketCoin::Ltc, Some(&ltc_twin.base_url)))
        .expect("confirming LTC refresh");
    assert_eq!(compute_coin_balance(&confirming_state), (0, payout_sats));

    // 4. After burial depth (6 of 6 confs), refresh promotes the payout to spendable.
    ltc_twin.mine_blocks(4);
    let spendable_state = rt
        .block_on(refresh_coin_wallet(&svc, MarketCoin::Ltc, Some(&ltc_twin.base_url)))
        .expect("spendable LTC refresh");
    assert_eq!(compute_coin_balance(&spendable_state), (payout_sats, 0));

    let _ = std::fs::remove_dir_all(&dir);
}
