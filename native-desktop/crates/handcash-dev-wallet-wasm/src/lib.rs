// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! WASM bindings for the HandCash Developer Server Wallet (`@handcash/dev-wallet`).
//!
//! Reuses `handcash-primitives` and `handcash-bitcoin` directly so every cryptographic
//! primitive, BRC-29 derivation, BIP-143 `SIGHASH_FORKID` signature, AtomicBEEF
//! serialization, BUMP Merkle proof, PoW header check, and `verify_beef_spv` verdict
//! matches HandCash Desktop bit-for-bit.

pub mod fixtures;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_bitcoin::beef::{verify_beef_spv, Beef, VerifiedBeef};
use handcash_bitcoin::header::{
    checkpoints_for_network, genesis_header, BlockHeader, HeaderChain, HeaderChainView, Network,
    BSV_POW_LIMIT_BE,
};
use handcash_bitcoin::signer::{
    build_and_sign_p2pkh_tx, p2pkh_locking_script_from_pubkey, SigningInputSpec,
};
use handcash_bitcoin::tx::TxOutput;
use handcash_bitcoin::BitcoinError;
use handcash_primitives::brc29_uri::{build_brc29_settlement_uri, Brc29UriRemittance};
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    p2pkh_address_from_pubkey, sign_ecdsa_compact, Counterparty, KeyDeriver, SecretKeyBytes,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use wasm_bindgen::prelude::*;

/// Canonical BRC-29 payment protocol (`[2, "3241645161d8"]`).
pub const BRC29_PROTOCOL: (u8, &str) = (2, "3241645161d8");
/// Canonical PeerPay messagebox encryption protocol (`[1, "messagebox"]`, keyID `"1"`).
pub const PEERPAY_PROTOCOL: (u8, &str) = (1, "messagebox");
/// BRC-104 HTTP authentication protocol version.
pub const BRC104_AUTH_VERSION: &str = "0.1";
/// Standard PeerPay inline BEEF byte budget matching HandCash Desktop.
pub const MAX_INLINE_BEEF_BYTES: usize = 160_000;
/// Default BSV fee rate (100 sat/kB = 0.1 sat/byte).
pub const DEFAULT_SAT_PER_KB: u64 = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuredError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope<T> {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<StructuredError>,
}

impl<T: Serialize> Envelope<T> {
    fn ok_json(data: T) -> String {
        serde_json::to_string(&Self {
            ok: true,
            data: Some(data),
            error: None,
        })
        .unwrap_or_else(|e| format!("{{{{\"ok\":false,\"error\":{{{{\"code\":\"INTERNAL_ERROR\",\"message\":\"{e}\"}}}}}}}}"))
    }

    fn err_json(code: impl Into<String>, message: impl Into<String>) -> String {
        serde_json::to_string(&Envelope::<Value> {
            ok: false,
            data: None,
            error: Some(StructuredError {
                code: code.into(),
                message: message.into(),
            }),
        })
        .unwrap_or_else(|_| "{\"ok\":false,\"error\":{\"code\":\"INTERNAL_ERROR\",\"message\":\"serialize failed\"}}".into())
    }
}

fn parse_network(raw: Option<&str>) -> Result<Network, StructuredError> {
    match raw.map(str::trim).unwrap_or("mainnet").to_ascii_lowercase().as_str() {
        "main" | "mainnet" => Ok(Network::Mainnet),
        "test" | "testnet" => Ok(Network::Testnet),
        other => Err(StructuredError {
            code: "INVALID_PARAM".into(),
            message: format!("unsupported network: {other}"),
        }),
    }
}

fn parse_secret_key(raw: &str) -> Result<SecretKeyBytes, StructuredError> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return SecretKeyBytes::from_hex(trimmed).map_err(|e| StructuredError {
            code: "INVALID_KEY".into(),
            message: e.to_string(),
        });
    }
    // Attempt Base58Check WIF (mainnet 0x80 or testnet 0xef, compressed or uncompressed).
    if let Ok(decoded) = bs58::decode(trimmed).with_check(None).into_vec() {
        if (decoded.len() == 33 || (decoded.len() == 34 && decoded[33] == 0x01))
            && (decoded[0] == 0x80 || decoded[0] == 0xef)
        {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&decoded[1..33]);
            return SecretKeyBytes::from_bytes(arr).map_err(|e| StructuredError {
                code: "INVALID_KEY".into(),
                message: e.to_string(),
            });
        }
    }
    Err(StructuredError {
        code: "INVALID_KEY".into(),
        message: "expected 64-char hex private key or Base58Check WIF".into(),
    })
}

/// Map `handcash_bitcoin::BitcoinError` to stable machine-readable SDK error codes.
pub fn classify_bitcoin_error(err: &BitcoinError) -> StructuredError {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    let code = match err {
        BitcoinError::UnexpectedEof
        | BitcoinError::InvalidVarint
        | BitcoinError::InvalidMagic(_)
        | BitcoinError::TrailingBytes(_) => "BEEF_PARSE_ERROR",
        BitcoinError::InvalidHex(_) => {
            if lower.contains("txid") {
                "SUBJECT_MISMATCH"
            } else {
                "BEEF_PARSE_ERROR"
            }
        }
        BitcoinError::InvalidHeader(_) => "INVALID_HEADER_POW",
        BitcoinError::InvalidBump(_) => "INVALID_BUMP_MERKLE_PROOF",
        BitcoinError::SpvFailed(_) => {
            if lower.contains("empty beef") {
                "BEEF_PARSE_ERROR"
            } else if lower.contains("does not match expected subject")
                || lower.contains("requires an explicit subject txid")
            {
                "SUBJECT_MISMATCH"
            } else if lower.contains("missing verified header") {
                "MISSING_VERIFIED_HEADER"
            } else if lower.contains("merkle") || lower.contains("bump") {
                "INVALID_BUMP_MERKLE_PROOF"
            } else if lower.contains("not final") {
                "TX_NOT_FINAL"
            } else if lower.contains("duplicate input") {
                "DUPLICATE_INPUT"
            } else if lower.contains("out-of-range vout") {
                "OUT_OF_RANGE_VOUT"
            } else if lower.contains("signature") || lower.contains("sighash") || lower.contains("forkid") {
                "INVALID_SIGNATURE"
            } else if lower.contains("exceed inputs") || lower.contains("overflow") {
                "INVALID_VALUE_CONSERVATION"
            } else if lower.contains("missing tx")
                || lower.contains("txid-only stub")
                || lower.contains("missing transaction body")
                || lower.contains("missing parent")
                || lower.contains("cycle detected")
                || lower.contains("does not match beef key")
                || lower.contains("has no inputs")
                || lower.contains("has no outputs")
            {
                "INCOMPLETE_ANCESTRY"
            } else if lower.contains("insufficient funds") {
                "INSUFFICIENT_FUNDS"
            } else {
                "SPV_VERIFICATION_FAILED"
            }
        }
    };
    StructuredError {
        code: code.into(),
        message: msg,
    }
}

struct StaticHeaderView {
    headers: HashMap<u64, BlockHeader>,
}

impl StaticHeaderView {
    fn build(
        network: Network,
        supplied: &[BlockHeader],
        allow_unverified_test_headers: bool,
    ) -> Result<Self, StructuredError> {
        let mut headers = HashMap::new();
        for cp in checkpoints_for_network(network) {
            headers.insert(cp.height, cp);
        }
        for h in supplied {
            if !allow_unverified_test_headers {
                h.verify_pow(&BSV_POW_LIMIT_BE, None)
                    .map_err(|e| classify_bitcoin_error(&e))?;
            }
            headers.insert(h.height, h.clone());
        }
        Ok(Self { headers })
    }
}

impl HeaderChainView for StaticHeaderView {
    fn verified_header(&self, height: u64) -> Option<BlockHeader> {
        self.headers.get(&height).cloned()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyBeefRequest {
    beef_base64: String,
    #[serde(default)]
    subject_txid: Option<String>,
    #[serde(default)]
    network: Option<String>,
    #[serde(default)]
    headers: Vec<BlockHeader>,
    #[serde(default)]
    rejected_txids: Vec<String>,
    #[serde(default)]
    allow_unverified_test_headers: bool,
}

#[wasm_bindgen]
pub fn verify_beef_spv_json(req_json: &str) -> String {
    let req: VerifyBeefRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let network = match parse_network(req.network.as_deref()) {
        Ok(n) => n,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let raw = match BASE64.decode(req.beef_base64.trim()) {
        Ok(b) => b,
        Err(e) => return Envelope::<Value>::err_json("BEEF_PARSE_ERROR", format!("invalid base64: {e}")),
    };
    let beef = match Beef::from_bytes(&raw) {
        Ok(b) => b,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    let header_view = match StaticHeaderView::build(network, &req.headers, req.allow_unverified_test_headers) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let verified = match verify_beef_spv(&beef, req.subject_txid.as_deref(), &header_view) {
        Ok(v) => v,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    if !req.rejected_txids.is_empty() {
        let rejected: HashSet<String> = req
            .rejected_txids
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        for txid in beef.txs.keys() {
            if rejected.contains(&txid.to_ascii_lowercase()) {
                return Envelope::<Value>::err_json(
                    "REJECTED_ANCESTOR",
                    format!("BEEF contains previously rejected transaction {txid}"),
                );
            }
        }
    }
    Envelope::ok_json(verified)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyIncomingPaymentRequest {
    beef_base64: String,
    #[serde(default)]
    subject_txid: Option<String>,
    #[serde(default)]
    network: Option<String>,
    #[serde(default)]
    headers: Vec<BlockHeader>,
    #[serde(default)]
    rejected_txids: Vec<String>,
    #[serde(default)]
    allow_unverified_test_headers: bool,
    #[serde(default)]
    expected_locking_script_hex: Option<String>,
    #[serde(default)]
    recipient_private_key: Option<String>,
    #[serde(default)]
    sender_identity_key: Option<String>,
    #[serde(default)]
    derivation_prefix: Option<String>,
    #[serde(default)]
    derivation_suffix: Option<String>,
    #[serde(default)]
    expected_output_index: Option<u32>,
    #[serde(default)]
    min_satoshis: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VerifiedIncomingPayment {
    verified: VerifiedBeef,
    txid: String,
    vout: u32,
    satoshis: u64,
    locking_script_hex: String,
    atomic_beef_base64: String,
}

#[wasm_bindgen]
pub fn verify_incoming_payment_json(req_json: &str) -> String {
    let req: VerifyIncomingPaymentRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let network = match parse_network(req.network.as_deref()) {
        Ok(n) => n,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let raw = match BASE64.decode(req.beef_base64.trim()) {
        Ok(b) => b,
        Err(e) => return Envelope::<Value>::err_json("BEEF_PARSE_ERROR", format!("invalid base64: {e}")),
    };
    let beef = match Beef::from_bytes(&raw) {
        Ok(b) => b,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    let header_view = match StaticHeaderView::build(network, &req.headers, req.allow_unverified_test_headers) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let verified = match verify_beef_spv(&beef, req.subject_txid.as_deref(), &header_view) {
        Ok(v) => v,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    if !req.rejected_txids.is_empty() {
        let rejected: HashSet<String> = req
            .rejected_txids
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        for txid in beef.txs.keys() {
            if rejected.contains(&txid.to_ascii_lowercase()) {
                return Envelope::<Value>::err_json(
                    "REJECTED_ANCESTOR",
                    format!("BEEF contains previously rejected transaction {txid}"),
                );
            }
        }
    }

    let expected_script: Vec<u8> = if let Some(ref hex_script) = req.expected_locking_script_hex {
        match decode_hex(hex_script.trim()) {
            Ok(b) => b,
            Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid expectedLockingScriptHex: {e}")),
        }
    } else if let (Some(priv_raw), Some(sender_ik), Some(dp), Some(ds)) = (
        req.recipient_private_key.as_deref(),
        req.sender_identity_key.as_deref(),
        req.derivation_prefix.as_deref(),
        req.derivation_suffix.as_deref(),
    ) {
        let sk = match parse_secret_key(priv_raw) {
            Ok(k) => k,
            Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
        };
        let deriver = KeyDeriver::new(sk);
        let key_id = format!("{} {}", dp.trim(), ds.trim());
        match deriver.derive_public_key(
            BRC29_PROTOCOL,
            &key_id,
            Counterparty::PublicKeyHex(sender_ik.trim().to_ascii_lowercase()),
            true,
        ) {
            Ok(pub_bytes) => p2pkh_locking_script_from_pubkey(&pub_bytes),
            Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("BRC-29 derivation failed: {e}")),
        }
    } else {
        return Envelope::<Value>::err_json(
            "INVALID_PARAM",
            "supply either expectedLockingScriptHex or (recipientPrivateKey, senderIdentityKey, derivationPrefix, derivationSuffix)",
        );
    };

    let Some(tx) = beef.find_tx(&verified.subject_txid) else {
        return Envelope::<Value>::err_json("INCOMPLETE_ANCESTRY", "subject tx missing from BEEF");
    };
    let min_sats = req.min_satoshis.unwrap_or(1);
    let matched = if let Some(idx) = req.expected_output_index {
        tx.outputs
            .get(idx as usize)
            .filter(|o| o.locking_script == expected_script && o.satoshis >= min_sats)
            .map(|o| (idx, o.satoshis))
    } else {
        tx.outputs
            .iter()
            .enumerate()
            .find(|(_, o)| o.locking_script == expected_script && o.satoshis >= min_sats)
            .map(|(idx, o)| (idx as u32, o.satoshis))
    };
    let Some((vout, satoshis)) = matched else {
        return Envelope::<Value>::err_json(
            "OUTPUT_MISMATCH",
            "no output in verified transaction matches expected script and minimum satoshis",
        );
    };
    let normalized_atomic = match beef.to_atomic_bytes(&verified.subject_txid) {
        Ok(b) => b,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    Envelope::ok_json(VerifiedIncomingPayment {
        txid: verified.subject_txid.clone(),
        verified,
        vout,
        satoshis,
        locking_script_hex: encode_hex(&expected_script),
        atomic_beef_base64: BASE64.encode(&normalized_atomic),
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeriveIdentityRequest {
    private_key: String,
    #[serde(default)]
    network: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct IdentityInfo {
    identity_key: String,
    p2pkh_address: String,
    locking_script_hex: String,
}

#[wasm_bindgen]
pub fn derive_identity_key_json(req_json: &str) -> String {
    let req: DeriveIdentityRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let network = match parse_network(req.network.as_deref()) {
        Ok(n) => n,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let sk = match parse_secret_key(&req.private_key) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let pub_bytes = match sk.public_key_compressed() {
        Ok(p) => p,
        Err(e) => return Envelope::<Value>::err_json("INVALID_KEY", e.to_string()),
    };
    let testnet = matches!(network, Network::Testnet);
    Envelope::ok_json(IdentityInfo {
        identity_key: encode_hex(&pub_bytes),
        p2pkh_address: p2pkh_address_from_pubkey(&pub_bytes, testnet),
        locking_script_hex: encode_hex(&p2pkh_locking_script_from_pubkey(&pub_bytes)),
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Brc29ScriptRequest {
    sender_private_key: String,
    recipient_identity_key: String,
    derivation_prefix: String,
    derivation_suffix: String,
    #[serde(default)]
    network: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Brc29ScriptInfo {
    public_key_hex: String,
    locking_script_hex: String,
    address: String,
}

#[wasm_bindgen]
pub fn derive_brc29_payment_script_json(req_json: &str) -> String {
    let req: Brc29ScriptRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let network = match parse_network(req.network.as_deref()) {
        Ok(n) => n,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let sk = match parse_secret_key(&req.sender_private_key) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let deriver = KeyDeriver::new(sk);
    let key_id = format!("{} {}", req.derivation_prefix.trim(), req.derivation_suffix.trim());
    let pub_bytes = match deriver.derive_public_key(
        BRC29_PROTOCOL,
        &key_id,
        Counterparty::PublicKeyHex(req.recipient_identity_key.trim().to_ascii_lowercase()),
        false,
    ) {
        Ok(p) => p,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", e.to_string()),
    };
    let script = p2pkh_locking_script_from_pubkey(&pub_bytes);
    Envelope::ok_json(Brc29ScriptInfo {
        public_key_hex: encode_hex(&pub_bytes),
        locking_script_hex: encode_hex(&script),
        address: p2pkh_address_from_pubkey(&pub_bytes, matches!(network, Network::Testnet)),
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpendUtxoInput {
    txid: String,
    vout: u32,
    satoshis: u64,
    locking_script_hex: String,
    beef_base64: String,
    #[serde(default)]
    derivation_prefix: Option<String>,
    #[serde(default)]
    derivation_suffix: Option<String>,
    #[serde(default)]
    sender_identity_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildPayoutRequest {
    sender_private_key: String,
    recipient_identity_key: String,
    satoshis: u64,
    derivation_prefix: String,
    derivation_suffix: String,
    inputs: Vec<SpendUtxoInput>,
    #[serde(default)]
    change_derivation_prefix: Option<String>,
    #[serde(default)]
    change_derivation_suffix: Option<String>,
    #[serde(default)]
    fee_rate_sat_per_kb: Option<u64>,
    #[serde(default)]
    network: Option<String>,
    #[serde(default)]
    headers: Vec<BlockHeader>,
    #[serde(default)]
    allow_unverified_test_headers: bool,
    #[serde(default)]
    skip_self_spv: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChangeOutputInfo {
    vout: u32,
    satoshis: u64,
    locking_script_hex: String,
    derivation_prefix: Option<String>,
    derivation_suffix: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuiltPayoutResult {
    txid: String,
    output_index: u32,
    satoshis: u64,
    fee_satoshis: u64,
    atomic_beef_base64: String,
    atomic_beef_bytes: usize,
    ef_hex: String,
    raw_tx_hex: String,
    brc29_uri: String,
    remittance: Value,
    change_output: Option<ChangeOutputInfo>,
}

#[wasm_bindgen]
pub fn build_brc29_payout_json(req_json: &str) -> String {
    let req: BuildPayoutRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    if req.satoshis == 0 {
        return Envelope::<Value>::err_json("INVALID_PARAM", "satoshis must be > 0");
    }
    if req.inputs.is_empty() {
        return Envelope::<Value>::err_json("INSUFFICIENT_FUNDS", "no spendable inputs provided");
    }
    let network = match parse_network(req.network.as_deref()) {
        Ok(n) => n,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let root = match parse_secret_key(&req.sender_private_key) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let sender_ik = match root.public_key_hex() {
        Ok(k) => k.to_ascii_lowercase(),
        Err(e) => return Envelope::<Value>::err_json("INVALID_KEY", e.to_string()),
    };
    let recipient_ik = req.recipient_identity_key.trim().to_ascii_lowercase();
    let deriver = KeyDeriver::new(root.clone());

    let dp = req.derivation_prefix.trim().to_string();
    let ds = req.derivation_suffix.trim().to_string();
    let key_id = format!("{dp} {ds}");
    let pay_pub = match deriver.derive_public_key(
        BRC29_PROTOCOL,
        &key_id,
        Counterparty::PublicKeyHex(recipient_ik.clone()),
        false,
    ) {
        Ok(p) => p,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("recipient BRC-29 derivation failed: {e}")),
    };
    let pay_script = p2pkh_locking_script_from_pubkey(&pay_pub);

    // Optional BRC-29 self-change script; falls back to root P2PKH if not specified.
    let (change_script, change_dp, change_ds) = match (
        req.change_derivation_prefix.as_deref(),
        req.change_derivation_suffix.as_deref(),
    ) {
        (Some(cdp), Some(cds)) if !cdp.trim().is_empty() && !cds.trim().is_empty() => {
            let c_key_id = format!("{} {}", cdp.trim(), cds.trim());
            let c_pub = match deriver.derive_public_key(BRC29_PROTOCOL, &c_key_id, Counterparty::SelfParty, true) {
                Ok(p) => p,
                Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("change derivation failed: {e}")),
            };
            (
                p2pkh_locking_script_from_pubkey(&c_pub),
                Some(cdp.trim().to_string()),
                Some(cds.trim().to_string()),
            )
        }
        _ => {
            let root_pub = match root.public_key_compressed() {
                Ok(p) => p,
                Err(e) => return Envelope::<Value>::err_json("INVALID_KEY", e.to_string()),
            };
            (p2pkh_locking_script_from_pubkey(&root_pub), None, None)
        }
    };

    let mut signing_inputs = Vec::with_capacity(req.inputs.len());
    let mut merged_beef = Beef::default();
    for inp in &req.inputs {
        let script = match decode_hex(inp.locking_script_hex.trim()) {
            Ok(s) => s,
            Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid input lockingScriptHex: {e}")),
        };
        let beef_bytes = match BASE64.decode(inp.beef_base64.trim()) {
            Ok(b) => b,
            Err(e) => return Envelope::<Value>::err_json("BEEF_PARSE_ERROR", format!("invalid input beefBase64: {e}")),
        };
        let parsed_beef = match Beef::from_bytes(&beef_bytes) {
            Ok(b) => b,
            Err(e) => {
                let se = classify_bitcoin_error(&e);
                return Envelope::<Value>::err_json(se.code, se.message);
            }
        };
        merged_beef.merge_beef(parsed_beef);

        let privkey = match (
            inp.derivation_prefix.as_deref(),
            inp.derivation_suffix.as_deref(),
        ) {
            (Some(idp), Some(ids)) if !idp.trim().is_empty() && !ids.trim().is_empty() => {
                let cp = match inp.sender_identity_key.as_deref().map(str::trim) {
                    Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case(&sender_ik) => {
                        Counterparty::PublicKeyHex(s.to_ascii_lowercase())
                    }
                    _ => Counterparty::SelfParty,
                };
                let ikid = format!("{} {}", idp.trim(), ids.trim());
                match deriver.derive_private_key(BRC29_PROTOCOL, &ikid, cp) {
                    Ok(k) => k,
                    Err(e) => return Envelope::<Value>::err_json("INVALID_KEY", format!("input key derivation failed: {e}")),
                }
            }
            _ => root.clone(),
        };
        signing_inputs.push(SigningInputSpec {
            prev_txid: inp.txid.trim().to_ascii_lowercase(),
            prev_vout: inp.vout,
            satoshis: inp.satoshis,
            locking_script: script,
            privkey,
        });
    }

    let fee_rate = req.fee_rate_sat_per_kb.unwrap_or(DEFAULT_SAT_PER_KB).max(1);
    let outputs = vec![TxOutput {
        satoshis: req.satoshis,
        locking_script: pay_script,
    }];
    let (tx, fee_sats, change_sats) = match build_and_sign_p2pkh_tx(
        &signing_inputs,
        outputs,
        Some(change_script.clone()),
        fee_rate,
    ) {
        Ok(v) => v,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };

    let raw_tx = match tx.to_bytes() {
        Ok(b) => b,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    let txid = match merged_beef.merge_raw_tx(&raw_tx) {
        Ok(id) => id,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    merged_beef.link_matching_bumps();
    let pruned = match merged_beef.prune_for_roots(&[txid.clone()]) {
        Ok(p) => p,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    let atomic_beef = match pruned.to_atomic_bytes(&txid) {
        Ok(b) => b,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };
    let ef_bytes = match pruned.ef_bytes_for(&txid) {
        Ok(b) => b,
        Err(e) => {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    };

    if !req.skip_self_spv {
        let header_view = match StaticHeaderView::build(network, &req.headers, req.allow_unverified_test_headers) {
            Ok(v) => v,
            Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
        };
        let parsed_atomic = match Beef::from_bytes(&atomic_beef) {
            Ok(b) => b,
            Err(e) => {
                let se = classify_bitcoin_error(&e);
                return Envelope::<Value>::err_json(se.code, se.message);
            }
        };
        if let Err(e) = verify_beef_spv(&parsed_atomic, Some(&txid), &header_view) {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    }

    let brc29_uri = match build_brc29_settlement_uri(
        &recipient_ik,
        &sender_ik,
        &txid,
        &Brc29UriRemittance {
            derivation_prefix: dp.clone(),
            derivation_suffix: ds.clone(),
            output_index: 0,
        },
        Some(req.satoshis),
    ) {
        Ok(u) => u,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", e.to_string()),
    };

    let change_output = change_sats.map(|sats| ChangeOutputInfo {
        vout: 1,
        satoshis: sats,
        locking_script_hex: encode_hex(&change_script),
        derivation_prefix: change_dp,
        derivation_suffix: change_ds,
    });
    let remittance = json!({
        "protocol": "brc29",
        "senderIdentityKey": sender_ik,
        "recipientIdentityKey": recipient_ik,
        "derivationPrefix": dp,
        "derivationSuffix": ds,
        "outputIndex": 0,
        "satoshis": req.satoshis,
        "brc29Uri": brc29_uri,
    });
    Envelope::ok_json(BuiltPayoutResult {
        txid,
        output_index: 0,
        satoshis: req.satoshis,
        fee_satoshis: fee_sats,
        atomic_beef_bytes: atomic_beef.len(),
        atomic_beef_base64: BASE64.encode(&atomic_beef),
        ef_hex: encode_hex(&ef_bytes),
        raw_tx_hex: encode_hex(&raw_tx),
        brc29_uri,
        remittance,
        change_output,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PeerPayCryptoRequest {
    private_key: String,
    counterparty_identity_key: String,
    payload: String,
}

#[wasm_bindgen]
pub fn encrypt_peerpay_message_json(req_json: &str) -> String {
    let req: PeerPayCryptoRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let sk = match parse_secret_key(&req.private_key) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let deriver = KeyDeriver::new(sk);
    let ct = match deriver.encrypt(
        PEERPAY_PROTOCOL,
        "1",
        Counterparty::PublicKeyHex(req.counterparty_identity_key.trim().to_ascii_lowercase()),
        req.payload.as_bytes(),
    ) {
        Ok(c) => c,
        Err(e) => return Envelope::<Value>::err_json("CRYPTO_ERROR", e.to_string()),
    };
    Envelope::ok_json(json!({ "encryptedMessage": BASE64.encode(&ct) }))
}

#[wasm_bindgen]
pub fn decrypt_peerpay_message_json(req_json: &str) -> String {
    let req: PeerPayCryptoRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let sk = match parse_secret_key(&req.private_key) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let parsed: Value = match serde_json::from_str(req.payload.trim()) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid encryptedMessage JSON: {e}")),
    };
    let Some(enc_b64) = parsed.get("encryptedMessage").and_then(Value::as_str) else {
        return Envelope::<Value>::err_json("INVALID_PARAM", "missing encryptedMessage field");
    };
    let ct = match BASE64.decode(enc_b64.trim()) {
        Ok(b) => b,
        Err(e) => return Envelope::<Value>::err_json("CRYPTO_ERROR", format!("invalid base64: {e}")),
    };
    let deriver = KeyDeriver::new(sk);
    let pt = match deriver.decrypt(
        PEERPAY_PROTOCOL,
        "1",
        Counterparty::PublicKeyHex(req.counterparty_identity_key.trim().to_ascii_lowercase()),
        &ct,
    ) {
        Ok(p) => p,
        Err(e) => return Envelope::<Value>::err_json("CRYPTO_ERROR", e.to_string()),
    };
    let text = match String::from_utf8(pt) {
        Ok(s) => s,
        Err(e) => return Envelope::<Value>::err_json("CRYPTO_ERROR", e.to_string()),
    };
    Envelope::ok_json(json!({ "plaintext": text }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageIdRequest {
    sender_identity_key: String,
    recipient_identity_key: String,
    txid: String,
    output_index: u32,
    message_box: String,
}

#[wasm_bindgen]
pub fn deterministic_peerpay_message_id_json(req_json: &str) -> String {
    let req: MessageIdRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let key = match serde_json::to_vec(&(
        "peerpay-notice-v1",
        req.sender_identity_key.trim().to_ascii_lowercase(),
        req.recipient_identity_key.trim().to_ascii_lowercase(),
        req.txid.trim().to_ascii_lowercase(),
        req.output_index,
        req.message_box.trim(),
    )) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json("INTERNAL_ERROR", e.to_string()),
    };
    Envelope::ok_json(json!({ "messageId": encode_hex(&sha256(&key)) }))
}

// ─── BRC-103 / BRC-104 & BRC-33 Messagebox Authentication ────────────────────

fn write_brc104_varint(out: &mut Vec<u8>, value: i64) {
    if value < 0 {
        out.push(0xff);
        out.extend_from_slice(&(value as u64).to_le_bytes());
    } else {
        let v = value as u64;
        if v < 0xfd {
            out.push(v as u8);
        } else if v <= 0xffff {
            out.push(0xfd);
            out.extend_from_slice(&(v as u16).to_le_bytes());
        } else if v <= 0xffff_ffff {
            out.push(0xfe);
            out.extend_from_slice(&(v as u32).to_le_bytes());
        } else {
            out.push(0xff);
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
}

fn write_brc104_optional_text(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        write_brc104_varint(out, -1);
    } else {
        write_brc104_varint(out, s.len() as i64);
        out.extend_from_slice(s.as_bytes());
    }
}

fn serialize_brc104_request(
    request_id: &[u8; 32],
    method: &str,
    pathname: &str,
    search: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + body.len());
    out.extend_from_slice(request_id);
    write_brc104_varint(&mut out, method.len() as i64);
    out.extend_from_slice(method.as_bytes());
    write_brc104_optional_text(&mut out, pathname);
    write_brc104_optional_text(&mut out, search);
    let mut sorted: Vec<(String, &str)> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.as_str()))
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    write_brc104_varint(&mut out, sorted.len() as i64);
    for (k, v) in sorted {
        write_brc104_varint(&mut out, k.len() as i64);
        out.extend_from_slice(k.as_bytes());
        write_brc104_varint(&mut out, v.len() as i64);
        out.extend_from_slice(v.as_bytes());
    }
    if body.is_empty() {
        write_brc104_varint(&mut out, -1);
    } else {
        write_brc104_varint(&mut out, body.len() as i64);
        out.extend_from_slice(body);
    }
    out
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyBrc103HandshakeRequest {
    private_key: String,
    client_nonce_base64: String,
    initial_response: Value,
}

#[wasm_bindgen]
pub fn verify_brc103_initial_response_json(req_json: &str) -> String {
    let req: VerifyBrc103HandshakeRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let sk = match parse_secret_key(&req.private_key) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let resp = &req.initial_response;
    if resp.get("version").and_then(Value::as_str) != Some(BRC104_AUTH_VERSION) {
        return Envelope::<Value>::err_json("AUTH_FAILED", "BRC-103 version mismatch");
    }
    if resp.get("messageType").and_then(Value::as_str) != Some("initialResponse") {
        return Envelope::<Value>::err_json("AUTH_FAILED", "not initialResponse");
    }
    let Some(peer_ik) = resp.get("identityKey").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()) else {
        return Envelope::<Value>::err_json("AUTH_FAILED", "missing server identityKey");
    };
    let Some(server_nonce) = resp.get("initialNonce").and_then(Value::as_str).map(str::trim) else {
        return Envelope::<Value>::err_json("AUTH_FAILED", "missing server initialNonce");
    };
    if resp.get("yourNonce").and_then(Value::as_str).map(str::trim) != Some(req.client_nonce_base64.trim()) {
        return Envelope::<Value>::err_json("AUTH_FAILED", "yourNonce mismatch");
    }
    let Some(sig_hex) = resp.get("signature").and_then(Value::as_str).map(str::trim) else {
        return Envelope::<Value>::err_json("AUTH_FAILED", "missing server signature");
    };
    let Ok(sig_der) = decode_hex(sig_hex) else {
        return Envelope::<Value>::err_json("AUTH_FAILED", "invalid server signature hex");
    };
    let Ok(c_bytes) = BASE64.decode(req.client_nonce_base64.trim()) else {
        return Envelope::<Value>::err_json("INVALID_PARAM", "invalid clientNonceBase64");
    };
    let Ok(s_bytes) = BASE64.decode(server_nonce) else {
        return Envelope::<Value>::err_json("AUTH_FAILED", "invalid server initialNonce base64");
    };
    let mut preimage = Vec::with_capacity(c_bytes.len() + s_bytes.len());
    preimage.extend_from_slice(&c_bytes);
    preimage.extend_from_slice(&s_bytes);
    let deriver = KeyDeriver::new(sk);
    let key_id = format!("{} {server_nonce}", req.client_nonce_base64.trim());
    let ok = deriver
        .verify_signature(
            (2, "auth message signature"),
            &key_id,
            Counterparty::PublicKeyHex(peer_ik.clone()),
            false,
            Some(&preimage),
            None,
            &sig_der,
        )
        .unwrap_or(false);
    if !ok {
        return Envelope::<Value>::err_json("AUTH_FAILED", "BRC-103 handshake signature verification failed");
    }
    Envelope::ok_json(json!({
        "peerIdentityKey": peer_ik,
        "peerNonce": server_nonce,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignBrc104Request {
    private_key: String,
    peer_identity_key: String,
    peer_nonce: String,
    request_nonce: String,
    request_id_base64: String,
    method: String,
    pathname: String,
    #[serde(default)]
    search: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
    body_base64: String,
}

#[wasm_bindgen]
pub fn sign_brc104_request_json(req_json: &str) -> String {
    let req: SignBrc104Request = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let sk = match parse_secret_key(&req.private_key) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let own_ik = match sk.public_key_hex() {
        Ok(k) => k.to_ascii_lowercase(),
        Err(e) => return Envelope::<Value>::err_json("INVALID_KEY", e.to_string()),
    };
    let Ok(req_id_vec) = BASE64.decode(req.request_id_base64.trim()) else {
        return Envelope::<Value>::err_json("INVALID_PARAM", "invalid requestIdBase64");
    };
    let Ok(request_id): Result<[u8; 32], _> = req_id_vec.try_into() else {
        return Envelope::<Value>::err_json("INVALID_PARAM", "requestId must be 32 bytes");
    };
    let Ok(body) = BASE64.decode(req.body_base64.trim()) else {
        return Envelope::<Value>::err_json("INVALID_PARAM", "invalid bodyBase64");
    };
    let payload = serialize_brc104_request(
        &request_id,
        &req.method,
        &req.pathname,
        &req.search,
        &req.headers,
        &body,
    );
    let deriver = KeyDeriver::new(sk);
    let sig_der = match deriver.create_signature(
        (2, "auth message signature"),
        &format!("{} {}", req.request_nonce, req.peer_nonce),
        Counterparty::PublicKeyHex(req.peer_identity_key.trim().to_ascii_lowercase()),
        Some(&payload),
        None,
    ) {
        Ok(s) => s,
        Err(e) => return Envelope::<Value>::err_json("CRYPTO_ERROR", e.to_string()),
    };
    Envelope::ok_json(json!({
        "headers": {
            "x-bsv-auth-version": BRC104_AUTH_VERSION,
            "x-bsv-auth-identity-key": own_ik,
            "x-bsv-auth-nonce": req.request_nonce,
            "x-bsv-auth-your-nonce": req.peer_nonce,
            "x-bsv-auth-signature": encode_hex(&sig_der),
            "x-bsv-auth-request-id": req.request_id_base64,
        }
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Brc33AuthHeadersRequest {
    private_key: String,
    method: String,
    message_box: String,
    timestamp_ms: i64,
    nonce_hex: String,
}

#[wasm_bindgen]
pub fn build_brc33_auth_headers_json(req_json: &str) -> String {
    let req: Brc33AuthHeadersRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let sk = match parse_secret_key(&req.private_key) {
        Ok(k) => k,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let ik = match sk.public_key_hex() {
        Ok(k) => k.to_ascii_lowercase(),
        Err(e) => return Envelope::<Value>::err_json("INVALID_KEY", e.to_string()),
    };
    let preimage = format!("BRC-33-lite\n{}\n{}\n{}", req.method, req.message_box.trim(), req.timestamp_ms);
    let authrite_preimage = format!(
        "BRC-103-identity\n{}\n{}\n{}\n{}",
        req.method,
        req.message_box.trim(),
        req.timestamp_ms,
        req.nonce_hex
    );
    let Ok(sig) = sign_ecdsa_compact(&sk, preimage.as_bytes()) else {
        return Envelope::<Value>::err_json("CRYPTO_ERROR", "failed to sign BRC-33 headers");
    };
    let Ok(authrite_sig) = sign_ecdsa_compact(&sk, authrite_preimage.as_bytes()) else {
        return Envelope::<Value>::err_json("CRYPTO_ERROR", "failed to sign BRC-103 headers");
    };
    Envelope::ok_json(json!({
        "headers": {
            "X-BRC33-Identity": ik,
            "X-BRC33-Timestamp": req.timestamp_ms.to_string(),
            "X-BRC33-Signature": encode_hex(&sig),
            "X-BRC103-Identity": ik,
            "X-BRC103-Timestamp": req.timestamp_ms.to_string(),
            "X-BRC103-Nonce": req.nonce_hex,
            "X-BRC103-Signature": encode_hex(&authrite_sig),
        }
    }))
}

// ─── Checkpoints, Header Chain & Sample BEEF Fixtures ────────────────────────

#[wasm_bindgen]
pub fn default_checkpoints_json(network: &str) -> String {
    let net = match parse_network(Some(network)) {
        Ok(n) => n,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    Envelope::ok_json(checkpoints_for_network(net))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyHeadersRequest {
    #[serde(default)]
    network: Option<String>,
    #[serde(default)]
    checkpoint: Option<BlockHeader>,
    headers: Vec<BlockHeader>,
    #[serde(default)]
    now_secs: Option<u64>,
}

#[wasm_bindgen]
pub fn verify_header_chain_json(req_json: &str) -> String {
    let req: VerifyHeadersRequest = match serde_json::from_str(req_json) {
        Ok(v) => v,
        Err(e) => return Envelope::<Value>::err_json("INVALID_PARAM", format!("invalid JSON: {e}")),
    };
    let network = match parse_network(req.network.as_deref()) {
        Ok(n) => n,
        Err(e) => return Envelope::<Value>::err_json(e.code, e.message),
    };
    let mut chain = if let Some(cp) = req.checkpoint {
        match HeaderChain::with_checkpoint_and_network(cp, network, BSV_POW_LIMIT_BE) {
            Ok(c) => c,
            Err(e) => {
                let se = classify_bitcoin_error(&e);
                return Envelope::<Value>::err_json(se.code, se.message);
            }
        }
    } else {
        HeaderChain::for_network(network)
    };
    for hdr in req.headers {
        if hdr.height == chain.tip().height && hdr.hash.eq_ignore_ascii_case(&chain.tip().hash) {
            continue;
        }
        if hdr.height <= chain.tip().height {
            if let Err(e) = chain.link_below_checkpoint(hdr) {
                let se = classify_bitcoin_error(&e);
                return Envelope::<Value>::err_json(se.code, se.message);
            }
        } else if let Err(e) = chain.append_header(hdr, req.now_secs) {
            let se = classify_bitcoin_error(&e);
            return Envelope::<Value>::err_json(se.code, se.message);
        }
    }
    let tip = chain.tip().clone();
    Envelope::ok_json(json!({
        "tipHeight": tip.height,
        "tipHash": tip.hash,
        "tipWorkHex": chain.tip_work().to_hex(),
        "genesisHash": genesis_header(network).hash,
    }))
}

#[wasm_bindgen]
pub fn generate_sample_beef_fixtures_json() -> String {
    Envelope::ok_json(fixtures::generate_sample_fixtures())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_sample_beef_fixtures_match_expected_verdicts_and_error_codes() {
        for fx in fixtures::generate_sample_fixtures() {
            let req = json!({
                "beefBase64": fx.beef_base64,
                "subjectTxid": fx.subject_txid,
                "network": fx.network,
                "headers": fx.headers,
            });
            let out: Value = serde_json::from_str(&verify_beef_spv_json(&req.to_string())).unwrap();
            assert_eq!(
                out["ok"].as_bool(),
                Some(fx.expected_valid),
                "fixture {} verdict mismatch: {out}",
                fx.id
            );
            if !fx.expected_valid {
                assert_eq!(
                    out["error"]["code"].as_str(),
                    fx.expected_error_code.as_deref(),
                    "fixture {} error code mismatch: {out}",
                    fx.id
                );
            } else {
                assert_eq!(
                    out["data"]["minedBlockHeight"].as_u64(),
                    fx.expected_mined_height,
                    "fixture {} mined height mismatch",
                    fx.id
                );
            }
        }
    }

    #[test]
    fn brc29_payout_and_peerpay_roundtrip() {
        let sender_hex = "11".repeat(32);
        let recipient_hex = "22".repeat(32);
        let recipient_info: Value = serde_json::from_str(&derive_identity_key_json(
            &json!({ "privateKey": recipient_hex }).to_string(),
        ))
        .unwrap();
        let recipient_ik = recipient_info["data"]["identityKey"].as_str().unwrap().to_string();

        // Use the valid unconfirmed AtomicBEEF fixture (pays key 0x11..11, 49,500 sats at vout 0).
        let fx = fixtures::generate_sample_fixtures()
            .into_iter()
            .find(|f| f.id == "pass-valid-unconfirmed-atomic-beef")
            .unwrap();
        let sender_info: Value = serde_json::from_str(&derive_identity_key_json(
            &json!({ "privateKey": sender_hex }).to_string(),
        ))
        .unwrap();
        let sender_script = sender_info["data"]["lockingScriptHex"].as_str().unwrap();

        let payout_req = json!({
            "senderPrivateKey": sender_hex,
            "recipientIdentityKey": recipient_ik,
            "satoshis": 10_000,
            "derivationPrefix": "payout-prefix-1",
            "derivationSuffix": "payout-suffix-1",
            "inputs": [{
                "txid": fx.subject_txid.clone().unwrap(),
                "vout": 0,
                "satoshis": 49_500,
                "lockingScriptHex": sender_script,
                "beefBase64": fx.beef_base64,
            }],
            "headers": fx.headers,
        });
        let built: Value = serde_json::from_str(&build_brc29_payout_json(&payout_req.to_string())).unwrap();
        assert_eq!(built["ok"].as_bool(), Some(true), "payout failed: {built}");
        let atomic_b64 = built["data"]["atomicBeefBase64"].as_str().unwrap();
        let sender_ik = built["data"]["remittance"]["senderIdentityKey"].as_str().unwrap();

        // Recipient verifies incoming payment via verify_incoming_payment_json.
        let verify_req = json!({
            "beefBase64": atomic_b64,
            "recipientPrivateKey": recipient_hex,
            "senderIdentityKey": sender_ik,
            "derivationPrefix": "payout-prefix-1",
            "derivationSuffix": "payout-suffix-1",
            "minSatoshis": 10_000,
            "headers": fx.headers,
        });
        let verified: Value = serde_json::from_str(&verify_incoming_payment_json(&verify_req.to_string())).unwrap();
        assert_eq!(verified["ok"].as_bool(), Some(true), "verify failed: {verified}");
        assert_eq!(verified["data"]["satoshis"].as_u64(), Some(10_000));

        // Encrypt & decrypt PeerPay notice.
        let enc: Value = serde_json::from_str(&encrypt_peerpay_message_json(
            &json!({
                "privateKey": sender_hex,
                "counterpartyIdentityKey": recipient_ik,
                "payload": "{\"amount\":10000}",
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(enc["ok"].as_bool(), Some(true));
        let dec: Value = serde_json::from_str(&decrypt_peerpay_message_json(
            &json!({
                "privateKey": recipient_hex,
                "counterpartyIdentityKey": sender_ik,
                "payload": enc["data"].to_string(),
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(dec["data"]["plaintext"].as_str(), Some("{\"amount\":10000}"));
    }
}
