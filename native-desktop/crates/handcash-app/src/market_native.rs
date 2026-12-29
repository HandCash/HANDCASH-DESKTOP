// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust HandCash Market `purchaseMarketListing` handler for the native BRC-100 bridge.
//! Mirrors `src/wallet/brc100Handler.ts`, `src/wallet/marketListing.ts`, and `src/wallet/marketSettlement.ts`.

use crate::brc100_native::normalize_origin_host;
use crate::state::{now_ms, AppServices, SessionSummary};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::brc150::Brc150Verdict;
use handcash_bitcoin::signer::{
    address_to_locking_script, bip143_sighash, p2pkh_locking_script_from_pubkey,
    push_script_data, sign_p2pkh_input, SIGHASH_ANYONECANPAY, SIGHASH_FORKID, SIGHASH_SINGLE,
};
use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
use handcash_engine::{
    CancelMarketListingRequest, CustomInputAuth, CustomTxInput, ExecuteCustomInputsTxRequest,
    PurchaseMarketListingRequest, PurchaseTokenMarketListingRequest, SendBsvRequest,
    SendOutputSpec,
};
use handcash_machines::market_purchase::{
    may_abort_market_purchase, may_broadcast_market_purchase, MarketPurchaseEvent,
    MarketPurchaseMachine, MarketPurchasePath, MarketPurchaseState,
};
use handcash_machines::market_seller_settlement::{
    seller_may_confirm_broadcast, MarketSellerSettlePath, MarketSellerSettlementEvent,
    MarketSellerSettlementMachine, MarketSellerSettlementState,
};
use handcash_machines::Statechart;
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    anyone_private_key, compress_point, p2pkh_address_from_pubkey, parse_public_key_hex,
    sign_ecdsa_compact, sign_ecdsa_der, verify_ecdsa_der, Counterparty, KeyDeriver,
    SecretKeyBytes,
};
use handcash_shell::bridge_protocol::BridgeReply;
use handcash_storage::{NewOutputSpec, UtxoState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const MARKET_OFFER_MAGIC: &str = "1SAT-MARKET";
pub const MARKET_OFFER_VERSION: u8 = 2;
pub const MARKET_OFFER_SIGNATURE_PROTOCOL: (u8, &str) = (2, "1sat market offer");
pub const MARKET_OFFER_SIGNATURE_KEY_ID: &str = "1";
pub const MARKET_ITEM_VOUT: u32 = 0;
pub const MARKET_OFFER_VOUT: u32 = 1;
pub const MARKET_PROVENANCE_VERSION: u8 = 2;
pub const MARKET_MAX_PROVENANCE_JSON_BYTES: usize = 1_000_000;
pub const MARKET_FEE_IDENTITY_KEY: &str =
    "0365ee5b1907426b54e10ef9e4474c26f12329e67bdc63657ec61e9ed9c230b43d";
/// Legacy v1 static mainnet P2PKH address for `MARKET_FEE_IDENTITY_KEY`.
/// New v2 listings derive a fresh per-settlement BRC-29 fee address via `derive_market_fee_address`.
pub const MARKET_FEE_PAY_TO_ADDRESS: &str = "17M4gYpygf4GvbFuS65z4fV6712t9Kth4Y";
/// BRC-29 derivation prefix for per-listing marketplace fee outputs (matches BRC-CLOUD `brc29.js`).
pub const MARKET_FEE_DERIVATION_PREFIX: &str = "market-fee";
pub const MARKET_FEE_BASIS_POINTS: u64 = 500;
pub const MARKET_OFFER_DEPOSIT_SATS: u64 = 1;
pub const MARKET_PURCHASE_INTENT_PROTOCOL: &str = "HandCash-Market-Purchase-Intent-v1";
pub const MARKET_SETTLEMENT_RECEIPT_PROTOCOL: &str = "HandCash-Market-Settlement-Receipt-v1";
pub const MARKET_RECORD_SIGNATURE_PROTOCOL: (u8, &str) = (2, "1sat market record");
pub const MARKET_RECORD_SIGNATURE_KEY_ID: &str = "1";
pub const MARKET_SETTLEMENT_VERSION: u64 = 2;
pub const SELLER_SIGHASH_BYTE: u8 = 0xc3;
const MARKET_AUTHS_KEY_PREFIX: &str = "handcash.market.listingAuths.v1";
const MARKET_RECEIPTS_KEY_PREFIX: &str = "handcash.market.settlementReceipts.v1";
const BRC29_PROTOCOL: (u8, &str) = (2, "3241645161d8");
const PUBLIC_BRC_CLOUD_ORIGIN: &str = crate::health::PUBLIC_BRC_CLOUD_ORIGIN;
const PUBLIC_MESSAGEBOX_URL: &str = handcash_primitives::PUBLIC_BRC_CLOUD_MESSAGEBOX_URL;
const LISTING_DETAIL_TIMEOUT_SECS: u64 = 8;
const INTENT_TTL_MS: i64 = 15 * 60_000;

const OP_0: u8 = 0x00;
const OP_1NEGATE: u8 = 0x4f;
const OP_1: u8 = 0x51;
const OP_2DROP: u8 = 0x6d;
const OP_DROP: u8 = 0x75;
const OP_CHECKSIG: u8 = 0xac;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketOfferFields {
    pub magic: String,
    pub version: u8,
    pub item_vout: u32,
    pub seller_identity_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listing_key: Option<String>,
    pub pay_to: String,
    pub gross_price_sats: u64,
    pub fee_identity_key: String,
    pub fee_pay_to: String,
    pub fee_basis_points: u64,
    pub exact_fee_sats: u64,
    pub provenance_hash: String,
    pub provenance_size: u64,
    pub provenance_version: u8,
    pub expires_at: Option<i64>,
    pub nonce: String,
    pub deposit_sats: u64,
    pub messagebox: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalMarketListingAuth {
    pub outpoint: String,
    pub offer_outpoint: String,
    pub nonce: String,
    pub seller: String,
    pub origin: String,
    pub price_sats: u64,
    pub state: String,
    pub txid: String,
    pub updated_at: i64,
    #[serde(default = "default_ordinal_asset_type")]
    pub asset_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_amount: Option<u64>,
    #[serde(default)]
    pub provenance_hash: String,
    #[serde(default)]
    pub pay_to: String,
    #[serde(default)]
    pub item_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing_beef_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_keys: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<Value>,
}

fn default_ordinal_asset_type() -> String {
    "ordinal".to_string()
}

fn market_auths_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn market_auths_storage_key(summary: &SessionSummary) -> String {
    format!(
        "{MARKET_AUTHS_KEY_PREFIX}:{}:{}",
        summary.chain,
        summary.identity_key.to_ascii_lowercase()
    )
}

fn market_receipts_storage_key(summary: &SessionSummary) -> String {
    format!(
        "{MARKET_RECEIPTS_KEY_PREFIX}:{}:{}",
        summary.chain,
        summary.identity_key.to_ascii_lowercase()
    )
}

fn load_market_auths(
    services: &AppServices,
    summary: &SessionSummary,
) -> HashMap<String, LocalMarketListingAuth> {
    let _guard = market_auths_lock().lock().unwrap_or_else(|e| e.into_inner());
    services
        .durable
        .get(&market_auths_storage_key(summary))
        .and_then(|raw| serde_json::from_str::<HashMap<String, LocalMarketListingAuth>>(&raw).ok())
        .unwrap_or_default()
}

fn mutate_market_auths<R>(
    services: &AppServices,
    summary: &SessionSummary,
    f: impl FnOnce(&mut HashMap<String, LocalMarketListingAuth>) -> R,
) -> R {
    let _guard = market_auths_lock().lock().unwrap_or_else(|e| e.into_inner());
    let key = market_auths_storage_key(summary);
    let mut map = services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<HashMap<String, LocalMarketListingAuth>>(&raw).ok())
        .unwrap_or_default();
    let res = f(&mut map);
    if let Ok(raw) = serde_json::to_string(&map) {
        let _ = services.durable.set(&key, &raw, false);
    }
    res
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketSettlementReceipt {
    pub receipt_id: String,
    pub intent_id: String,
    pub outpoint: String,
    pub buyer: String,
    pub seller: String,
    pub settlement_txid: String,
    pub seller_output_index: u32,
    pub fee_output_index: u32,
    pub settled_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buyer_address: Option<String>,
    pub signature: String,
}

fn load_market_receipts(
    services: &AppServices,
    summary: &SessionSummary,
) -> HashMap<String, MarketSettlementReceipt> {
    let _guard = market_auths_lock().lock().unwrap_or_else(|e| e.into_inner());
    services
        .durable
        .get(&market_receipts_storage_key(summary))
        .and_then(|raw| serde_json::from_str::<HashMap<String, MarketSettlementReceipt>>(&raw).ok())
        .unwrap_or_default()
}

fn save_market_receipt(
    services: &AppServices,
    summary: &SessionSummary,
    receipt: &MarketSettlementReceipt,
) {
    let _guard = market_auths_lock().lock().unwrap_or_else(|e| e.into_inner());
    let key = market_receipts_storage_key(summary);
    let mut map = services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<HashMap<String, MarketSettlementReceipt>>(&raw).ok())
        .unwrap_or_default();
    map.insert(receipt.intent_id.clone(), receipt.clone());
    if let Ok(raw) = serde_json::to_string(&map) {
        let _ = services.durable.set(&key, &raw, false);
    }
}

pub fn is_token_market_filing(asset_type: &str) -> bool {
    matches!(asset_type, "bntft" | "bntnft" | "iptft" | "iptnft")
}

pub fn is_supported_market_asset_type(asset_type: &str) -> bool {
    asset_type == "ordinal" || is_token_market_filing(asset_type)
}

pub fn market_settlement_layout(asset_type: &str) -> &'static str {
    if is_token_market_filing(asset_type) {
        "token-v2"
    } else {
        "ordinal-v2"
    }
}

pub fn is_market_payout_index_pair(seller_output_index: u32, fee_output_index: u32) -> bool {
    (seller_output_index == 2 && fee_output_index == 3)
        || (seller_output_index == 0 && fee_output_index == 1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarketSettlementAmounts {
    pub price_sats: u64,
    pub seller_sats: u64,
    pub fee_sats: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketPurchaseIntent {
    pub intent_id: String,
    pub outpoint: String,
    pub buyer: String,
    pub seller: String,
    pub price_sats: u64,
    pub fee_sats: u64,
    pub total_sats: u64,
    pub provenance_hash: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub nonce: String,
    pub signature: String,
}

fn json_reply(status: u16, value: Value) -> BridgeReply {
    BridgeReply {
        status,
        body: value.to_string(),
    }
}

fn ensure_listing_broadcast_accepted(
    verdict: Option<&handcash_net::BroadcastVerdict>,
    label: &str,
) -> Result<(), BridgeReply> {
    crate::native_services::reject_if_proven_rejected(verdict, label)
        .map_err(|msg| err_reply(400, "MARKET_LISTING_REJECTED", &msg))
}

fn err_reply(status: u16, code: &str, description: &str) -> BridgeReply {
    json_reply(
        status,
        json!({
            "status": "error",
            "code": code,
            "description": description,
        }),
    )
}

/// 1:1 with `isMarketListingOrigin` in `src/wallet/marketListing.ts`.
/// Market listing methods are open to any connected app origin behind per-action
/// user confirmation, rather than restricted to hardcoded HandCash hosts.
pub fn is_market_listing_origin(_services: &AppServices, origin: &str) -> bool {
    !normalize_origin_host(origin).is_empty()
}

/// 1:1 with `calculateMarketSettlement` in `src/wallet/marketListing.ts`.
pub fn calculate_market_settlement(price_sats: u64) -> Result<MarketSettlementAmounts, BridgeReply> {
    if price_sats < 20 {
        return Err(err_reply(
            400,
            "INVALID_MARKET_PRICE",
            "Market price must be at least 20 satoshis.",
        ));
    }
    let fee_sats = (price_sats.saturating_mul(MARKET_FEE_BASIS_POINTS)) / 10_000;
    let seller_sats = price_sats
        .saturating_sub(fee_sats)
        .saturating_add(MARKET_OFFER_DEPOSIT_SATS);
    Ok(MarketSettlementAmounts {
        price_sats,
        seller_sats,
        fee_sats,
    })
}

/// Derive a fresh per-listing BRC-29 P2PKH fee address from `fee_identity_key` and listing `nonce`.
/// Matches `deriveMarketFeeOutput` in `BRC-CLOUD/src/brc29.js` and `deriveMarketFeeAddress` in TS.
pub fn derive_market_fee_address(fee_identity_key: &str, nonce: &str) -> Result<String, BridgeReply> {
    let key_hex = fee_identity_key.trim().to_ascii_lowercase();
    let _ = normalize_hex_exact(&key_hex, 33, "feeIdentityKey")?;
    let suffix = nonce.trim().to_ascii_lowercase();
    let _ = normalize_hex_exact(&suffix, 16, "offer nonce")?;
    let key_id = format!("{MARKET_FEE_DERIVATION_PREFIX} {suffix}");
    let anyone = KeyDeriver::new(anyone_private_key());
    let derived_pub = anyone
        .derive_public_key(
            BRC29_PROTOCOL,
            &key_id,
            Counterparty::PublicKeyHex(key_hex),
            false,
        )
        .map_err(|_| {
            err_reply(
                400,
                "MARKET_FEE_ADDRESS_MISMATCH",
                "Listing fee identity does not derive a valid BRC-29 market fee address.",
            )
        })?;
    Ok(p2pkh_address_from_pubkey(&derived_pub, false))
}

/// 1:1 with `marketFeePayToAddress` in `src/wallet/marketListing.ts`.
pub fn validate_market_fee_terms(listing: &Value) -> Result<String, BridgeReply> {
    let fee_key = listing
        .get("feeIdentityKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let fee_bps = listing
        .get("feeBasisPoints")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if !fee_key.eq_ignore_ascii_case(MARKET_FEE_IDENTITY_KEY) || fee_bps != MARKET_FEE_BASIS_POINTS {
        return Err(err_reply(
            400,
            "MARKET_FEE_TERMS_MISMATCH",
            "Listing market fee terms do not match this wallet.",
        ));
    }
    let pt = parse_public_key_hex(fee_key).map_err(|_| {
        err_reply(
            400,
            "MARKET_FEE_ADDRESS_MISMATCH",
            "Listing fee identity does not derive the configured market address.",
        )
    })?;
    let compressed = compress_point(&pt).map_err(|_| {
        err_reply(
            400,
            "MARKET_FEE_ADDRESS_MISMATCH",
            "Listing fee identity does not derive the configured market address.",
        )
    })?;
    let static_address = p2pkh_address_from_pubkey(&compressed, false);

    let mut nonce = listing
        .get("nonce")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if nonce.is_none() {
        if let Some(script_hex) = listing.get("offerLockingScript").and_then(Value::as_str) {
            if let Ok(parsed) = parse_market_offer(script_hex) {
                if !parsed.nonce.is_empty() {
                    nonce = Some(parsed.nonce);
                }
            }
        }
    }

    if let Some(nonce_val) = nonce {
        let derived = derive_market_fee_address(fee_key, &nonce_val)?;
        let advertised = listing
            .get("feePayTo")
            .or_else(|| listing.get("feePayoutAddress"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if advertised.is_none() || advertised == Some(derived.as_str()) {
            return Ok(derived);
        }
        if advertised == Some(static_address.as_str()) && static_address == MARKET_FEE_PAY_TO_ADDRESS {
            return Ok(static_address);
        }
        return Err(err_reply(
            400,
            "MARKET_FEE_ADDRESS_MISMATCH",
            "Listing fee address does not match the per-settlement BRC-29 fee derivation.",
        ));
    }

    if static_address != MARKET_FEE_PAY_TO_ADDRESS {
        return Err(err_reply(
            400,
            "MARKET_FEE_ADDRESS_MISMATCH",
            "Listing fee identity does not derive the configured market address.",
        ));
    }
    Ok(static_address)
}

/// Sighash byte of the first push of an unlocking script hex, or `None`.
/// 1:1 with `unlockSighashByte` in `src/wallet/offerSeal.ts`.
pub fn unlock_sighash_byte(unlocking_script_hex: &str) -> Option<u8> {
    let hex = unlocking_script_hex.trim();
    if hex.len() < 4 || hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = decode_hex(hex).ok()?;
    let len = *bytes.first()? as usize;
    if !(9..=0x4b).contains(&len) || bytes.len() < 1 + len {
        return None;
    }
    let sig = &bytes[1..1 + len];
    if sig.first().copied() != Some(0x30) {
        return None;
    }
    sig.last().copied()
}

/// 1:1 with `listingHasBuyerCompletableSettlement` in `src/wallet/marketSettlement.ts`.
pub fn listing_has_buyer_completable_settlement(
    listing: &Value,
    amounts: Option<MarketSettlementAmounts>,
) -> Option<(String, String)> {
    let asset_type = listing
        .get("assetType")
        .and_then(Value::as_str)
        .unwrap_or("ordinal");
    if !is_supported_market_asset_type(asset_type) {
        return None;
    }
    let expected_layout = market_settlement_layout(asset_type);
    let unlocks = listing.get("settlementUnlocks")?;
    if unlocks.get("version").and_then(Value::as_u64) != Some(MARKET_SETTLEMENT_VERSION) {
        return None;
    }
    if unlocks.get("layout").and_then(Value::as_str) != Some(expected_layout) {
        return None;
    }
    let item_unlock = unlocks.get("itemUnlockingScript").and_then(Value::as_str)?;
    let offer_unlock = unlocks.get("offerUnlockingScript").and_then(Value::as_str)?;
    if unlock_sighash_byte(item_unlock) != Some(SELLER_SIGHASH_BYTE)
        || unlock_sighash_byte(offer_unlock) != Some(SELLER_SIGHASH_BYTE)
    {
        return None;
    }
    if let Some(amt) = amounts {
        if unlocks.get("feeSats").and_then(Value::as_u64) != Some(amt.fee_sats)
            || unlocks.get("sellerSats").and_then(Value::as_u64) != Some(amt.seller_sats)
        {
            return None;
        }
    }
    Some((item_unlock.trim().to_string(), offer_unlock.trim().to_string()))
}

/// Canonical sorted-key JSON matching `deterministicJson` in `src/wallet/marketListing.ts`.
pub fn deterministic_json(value: &Value) -> Result<String, String> {
    match value {
        Value::Null => Ok("null".into()),
        Value::Bool(b) => Ok(if *b { "true".into() } else { "false".into() }),
        Value::Number(n) => Ok(n.to_string()),
        Value::String(s) => serde_json::to_string(s).map_err(|e| e.to_string()),
        Value::Array(arr) => {
            let mut parts = Vec::with_capacity(arr.len());
            for v in arr {
                parts.push(deterministic_json(v)?);
            }
            Ok(format!("[{}]", parts.join(",")))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut parts = Vec::with_capacity(keys.len());
            for k in keys {
                let ks = serde_json::to_string(k).map_err(|e| e.to_string())?;
                let vs = deterministic_json(&map[k])?;
                parts.push(format!("{ks}:{vs}"));
            }
            Ok(format!("{{{}}}", parts.join(",")))
        }
    }
}

pub fn hash_market_provenance(provenance: &Value) -> Result<(String, usize), String> {
    let canonical = deterministic_json(provenance)?;
    let bytes = canonical.as_bytes();
    Ok((encode_hex(&sha256(bytes)), bytes.len()))
}

/// 1:1 with `purchaseIntentPreimage` in `src/wallet/marketListing.ts`.
pub fn purchase_intent_preimage(intent: &MarketPurchaseIntent) -> String {
    let expires = intent
        .expires_at
        .map(|v| v.to_string())
        .unwrap_or_default();
    [
        MARKET_PURCHASE_INTENT_PROTOCOL.to_string(),
        intent.intent_id.clone(),
        intent.outpoint.clone(),
        intent.buyer.clone(),
        intent.seller.clone(),
        intent.price_sats.to_string(),
        intent.fee_sats.to_string(),
        intent.total_sats.to_string(),
        intent.provenance_hash.clone(),
        intent.created_at.to_string(),
        expires,
        intent.nonce.clone(),
    ]
    .join("\n")
}

fn compact_to_der(sig64: &[u8; 64]) -> Vec<u8> {
    fn encode_int(bytes: &[u8]) -> Vec<u8> {
        let mut s = bytes;
        while s.len() > 1 && s[0] == 0 {
            s = &s[1..];
        }
        let mut out = Vec::with_capacity(s.len() + 3);
        out.push(0x02);
        if s[0] & 0x80 != 0 {
            out.push((s.len() + 1) as u8);
            out.push(0x00);
        } else {
            out.push(s.len() as u8);
        }
        out.extend_from_slice(s);
        out
    }
    let r = encode_int(&sig64[..32]);
    let s = encode_int(&sig64[32..]);
    let mut der = Vec::with_capacity(2 + r.len() + s.len());
    der.push(0x30);
    der.push((r.len() + s.len()) as u8);
    der.extend_from_slice(&r);
    der.extend_from_slice(&s);
    der
}

pub fn sign_market_record(deriver: &KeyDeriver, preimage: &str) -> Result<String, BridgeReply> {
    let signer = deriver
        .derive_private_key(
            MARKET_RECORD_SIGNATURE_PROTOCOL,
            MARKET_RECORD_SIGNATURE_KEY_ID,
            Counterparty::Anyone,
        )
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Market key derivation failed: {e}")))?;
    let sig = sign_ecdsa_compact(&signer, preimage.as_bytes())
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Market record signature failed: {e}")))?;
    Ok(encode_hex(&sig))
}

pub fn verify_market_record(identity_key: &str, signature_hex: &str, preimage: &str) -> bool {
    let Ok(sig_bytes) = decode_hex(signature_hex.trim()) else {
        return false;
    };
    if sig_bytes.len() != 64 {
        return false;
    }
    let mut sig64 = [0u8; 64];
    sig64.copy_from_slice(&sig_bytes);
    let der = compact_to_der(&sig64);
    let digest = sha256(preimage.as_bytes());
    let anyone = KeyDeriver::new(anyone_private_key());
    if let Ok(child_pub) = anyone.derive_public_key(
        MARKET_RECORD_SIGNATURE_PROTOCOL,
        MARKET_RECORD_SIGNATURE_KEY_ID,
        Counterparty::PublicKeyHex(identity_key.to_string()),
        false,
    ) {
        if verify_ecdsa_der(&child_pub, &digest, &der).unwrap_or(false) {
            return true;
        }
    }
    // Legacy fallback: raw identity key signature (pre-1.3.596).
    if let Ok(pt) = parse_public_key_hex(identity_key) {
        if let Ok(pub33) = compress_point(&pt) {
            return verify_ecdsa_der(&pub33, &digest, &der).unwrap_or(false);
        }
    }
    false
}

pub fn create_market_purchase_intent(
    deriver: &KeyDeriver,
    buyer_identity_key: &str,
    listing: &Value,
    amounts: MarketSettlementAmounts,
) -> Result<MarketPurchaseIntent, BridgeReply> {
    let outpoint = listing
        .get("outpoint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "listing.outpoint is required"))?
        .to_string();
    let seller = listing
        .get("seller")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "listing.seller is required"))?
        .to_ascii_lowercase();
    let provenance_hash = listing
        .get("provenanceHash")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err_reply(400, "ITEM_ORIGIN_UNPROVEN", "listing.provenanceHash is required"))?
        .to_ascii_lowercase();
    let nonce = listing
        .get("nonce")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "listing.nonce is required"))?
        .to_ascii_lowercase();
    let created_at = now_ms();
    let random = SecretKeyBytes::random();
    let intent_id = encode_hex(&random.as_bytes()[..16]);
    let mut intent = MarketPurchaseIntent {
        intent_id,
        outpoint,
        buyer: buyer_identity_key.to_ascii_lowercase(),
        seller,
        price_sats: amounts.price_sats,
        fee_sats: amounts.fee_sats,
        total_sats: amounts.price_sats,
        provenance_hash,
        created_at,
        expires_at: Some(created_at + INTENT_TTL_MS),
        nonce,
        signature: String::new(),
    };
    let preimage = purchase_intent_preimage(&intent);
    intent.signature = sign_market_record(deriver, &preimage)?;
    Ok(intent)
}

pub fn verify_market_purchase_intent(
    intent: &MarketPurchaseIntent,
    listing: &Value,
    now: i64,
) -> bool {
    let Some(price_sats) = listing.get("priceSats").and_then(Value::as_u64) else {
        return false;
    };
    let Ok(amounts) = calculate_market_settlement(price_sats) else {
        return false;
    };
    let Some(outpoint) = listing.get("outpoint").and_then(Value::as_str) else {
        return false;
    };
    let Some(seller) = listing.get("seller").and_then(Value::as_str) else {
        return false;
    };
    let Some(prov_hash) = listing.get("provenanceHash").and_then(Value::as_str) else {
        return false;
    };
    let Some(nonce) = listing.get("nonce").and_then(Value::as_str) else {
        return false;
    };
    intent.outpoint == outpoint
        && intent.seller.eq_ignore_ascii_case(seller)
        && intent.price_sats == amounts.price_sats
        && intent.fee_sats == amounts.fee_sats
        && intent.total_sats == amounts.price_sats
        && intent.provenance_hash.eq_ignore_ascii_case(prov_hash)
        && intent.nonce.eq_ignore_ascii_case(nonce)
        && (now - intent.created_at).abs() <= INTENT_TTL_MS
        && intent.expires_at.is_some_and(|exp| exp > now)
        && verify_market_record(&intent.buyer, &intent.signature, &purchase_intent_preimage(intent))
}

/// 1:1 with `settlementReceiptPreimage` in `src/wallet/marketListing.ts`.
pub fn settlement_receipt_preimage(receipt: &MarketSettlementReceipt) -> String {
    let mut parts = vec![
        MARKET_SETTLEMENT_RECEIPT_PROTOCOL.to_string(),
        receipt.receipt_id.clone(),
        receipt.intent_id.clone(),
        receipt.outpoint.clone(),
        receipt.buyer.clone(),
        receipt.seller.clone(),
        receipt.settlement_txid.clone(),
        receipt.seller_output_index.to_string(),
        receipt.fee_output_index.to_string(),
        receipt.settled_at.to_string(),
    ];
    if let Some(ref addr) = receipt.buyer_address {
        if !addr.is_empty() {
            parts.push(addr.clone());
        }
    }
    parts.join("\n")
}

/// 1:1 with `createMarketSettlementReceipt` in `src/wallet/marketListing.ts`.
pub fn create_market_settlement_receipt(
    deriver: &KeyDeriver,
    seller_identity_key: &str,
    intent: &MarketPurchaseIntent,
    settlement_txid: &str,
    seller_output_index: u32,
    fee_output_index: u32,
    buyer_address: Option<String>,
) -> Result<MarketSettlementReceipt, BridgeReply> {
    if !seller_identity_key.eq_ignore_ascii_case(&intent.seller)
        || !is_market_payout_index_pair(seller_output_index, fee_output_index)
    {
        return Err(err_reply(
            400,
            "MARKET_RECEIPT_TERMS_MISMATCH",
            "Settlement receipt does not match the seller or exact output indices.",
        ));
    }
    let txid = settlement_txid.trim().to_ascii_lowercase();
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(err_reply(400, "INVALID_PARAM", "Invalid settlementTxid"));
    }
    let random = SecretKeyBytes::random();
    let mut receipt = MarketSettlementReceipt {
        receipt_id: encode_hex(&random.as_bytes()[..16]),
        intent_id: intent.intent_id.clone(),
        outpoint: intent.outpoint.clone(),
        buyer: intent.buyer.clone(),
        seller: intent.seller.clone(),
        settlement_txid: txid,
        seller_output_index,
        fee_output_index,
        settled_at: now_ms(),
        buyer_address: buyer_address.filter(|s| !s.trim().is_empty()),
        signature: String::new(),
    };
    let preimage = settlement_receipt_preimage(&receipt);
    receipt.signature = sign_market_record(deriver, &preimage)?;
    Ok(receipt)
}

/// 1:1 with `verifyMarketSettlementReceipt` in `src/wallet/marketListing.ts`.
pub fn verify_market_settlement_receipt(
    receipt: &MarketSettlementReceipt,
    intent: &MarketPurchaseIntent,
    now: i64,
) -> bool {
    receipt.intent_id == intent.intent_id
        && receipt.outpoint == intent.outpoint
        && receipt.buyer.eq_ignore_ascii_case(&intent.buyer)
        && receipt.seller.eq_ignore_ascii_case(&intent.seller)
        && receipt.settlement_txid.len() == 64
        && receipt.settlement_txid.bytes().all(|b| b.is_ascii_hexdigit())
        && is_market_payout_index_pair(receipt.seller_output_index, receipt.fee_output_index)
        && (now - receipt.settled_at).abs() <= INTENT_TTL_MS
        && verify_market_record(
            &receipt.seller,
            &receipt.signature,
            &settlement_receipt_preimage(receipt),
        )
}

/// Drive `MarketSellerSettlementMachine` to reconcile a broadcast settlement tx on the seller
/// side, retire the listed item & offer UTXOs, mark the durable listing auth `settled`,
/// and issue + persist a signed `MarketSettlementReceipt`.
///
/// Requires BOTH a cryptographically valid non-expired buyer `intent` AND explicit
/// `seller_consent == true` (`HC-S21-03`, `HC-S34-01`).
#[allow(clippy::too_many_arguments)]
pub fn settle_market_listing_as_seller(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    intent: &MarketPurchaseIntent,
    offer_outpoint: &str,
    settlement_txid: &str,
    asset_type: &str,
    buyer_address: Option<String>,
    seller_consent: bool,
) -> Result<MarketSettlementReceipt, BridgeReply> {
    let listing_key = format!("{}:{}", intent.outpoint, intent.nonce);
    let mut snap = MarketSellerSettlementMachine::initial(());
    let path = if !summary.identity_key.eq_ignore_ascii_case(&intent.seller) {
        MarketSellerSettlePath::Refuse {
            reason: "Active account is not the listing seller".into(),
        }
    } else if !seller_consent {
        MarketSellerSettlePath::Refuse {
            reason: "Explicit seller consent is required before signing a settlement receipt".into(),
        }
    } else {
        MarketSellerSettlePath::Execute
    };
    snap = MarketSellerSettlementMachine::transition(
        &snap,
        MarketSellerSettlementEvent::Start {
            listing_key,
            buyer_identity_key: intent.buyer.clone(),
            path,
        },
    );
    if snap.value == MarketSellerSettlementState::Refused {
        return Err(err_reply(
            400,
            "MARKET_SELLER_REFUSED",
            snap.context.error.as_deref().unwrap_or("Seller settlement refused"),
        ));
    }
    // Verify buyer intent cryptographic signature, expiry, and settlement math (`HC-S21-03`).
    let now = now_ms();
    let amounts_ok = calculate_market_settlement(intent.price_sats)
        .ok()
        .is_some_and(|a| {
            a.price_sats == intent.price_sats
                && a.fee_sats == intent.fee_sats
                && intent.total_sats == a.price_sats
        });
    let txid_ok = settlement_txid.len() == 64
        && settlement_txid.bytes().all(|b| b.is_ascii_hexdigit());
    let intent_sig_ok = intent.expires_at.is_none_or(|exp| exp > now)
        && verify_market_record(&intent.buyer, &intent.signature, &purchase_intent_preimage(intent));
    if !amounts_ok || !txid_ok || !intent_sig_ok {
        snap = MarketSellerSettlementMachine::transition(
            &snap,
            MarketSellerSettlementEvent::Fail {
                error: "Buyer purchase intent or settlement payment verification failed".into(),
            },
        );
        return Err(err_reply(
            400,
            "MARKET_SELLER_REFUSED",
            snap.context.error.as_deref().unwrap_or("Invalid buyer purchase intent"),
        ));
    }
    snap = MarketSellerSettlementMachine::transition(&snap, MarketSellerSettlementEvent::PaymentVerified);
    snap = MarketSellerSettlementMachine::transition(&snap, MarketSellerSettlementEvent::SellerConsentConfirmed);
    snap = MarketSellerSettlementMachine::transition(&snap, MarketSellerSettlementEvent::Validated);
    if snap.value == MarketSellerSettlementState::Refused {
        return Err(err_reply(
            400,
            "MARKET_SELLER_REFUSED",
            snap.context.error.as_deref().unwrap_or("Seller settlement refused"),
        ));
    }
    snap = MarketSellerSettlementMachine::transition(&snap, MarketSellerSettlementEvent::SellerInputsSigned);
    snap = MarketSellerSettlementMachine::transition(&snap, MarketSellerSettlementEvent::Delivered);
    if !seller_may_confirm_broadcast(&snap) {
        return Err(err_reply(500, "MARKET_STATE_ERROR", "Seller machine not awaiting broadcast"));
    }
    snap = MarketSellerSettlementMachine::transition(&snap, MarketSellerSettlementEvent::BroadcastConfirmed);
    if !handcash_machines::market_seller_settlement::seller_may_sign_receipt(&snap) {
        return Err(err_reply(400, "MARKET_SELLER_REFUSED", "Seller machine refused receipt signing"));
    }

    let (seller_output_index, fee_output_index) = if is_token_market_filing(asset_type) {
        (0, 1)
    } else {
        (2, 3)
    };
    let receipt = match create_market_settlement_receipt(
        deriver,
        &summary.identity_key,
        intent,
        settlement_txid,
        seller_output_index,
        fee_output_index,
        buyer_address,
    ) {
        Ok(r) => r,
        Err(reply) => {
            let _ = MarketSellerSettlementMachine::transition(
                &snap,
                MarketSellerSettlementEvent::Fail {
                    error: reply.body.clone(),
                },
            );
            return Err(reply);
        }
    };
    save_market_receipt(services, summary, &receipt);
    snap = MarketSellerSettlementMachine::transition(&snap, MarketSellerSettlementEvent::ProceedsInternalized);

    // Retire the listed item + offer UTXOs locally and mark durable listing auth settled.
    if let (Ok((itx, ivout)), Ok((otx, ovout))) = (parse_outpoint(&intent.outpoint), parse_outpoint(offer_outpoint)) {
        let _ = services.engine.reconcile_spent_outpoints(
            &summary.account_id,
            summary.generation,
            &[
                (format!("{itx}.{ivout}"), Some(settlement_txid.to_string())),
                (format!("{otx}.{ovout}"), Some(settlement_txid.to_string())),
            ],
        );
        let now = now_ms();
        let norm_op = format!("{itx}_{ivout}");
        mutate_market_auths(services, summary, |auths| {
            if let Some(auth) = auths.get_mut(&norm_op) {
                auth.state = "settled".into();
                auth.settled_txid = Some(settlement_txid.to_string());
                auth.updated_at = now;
            }
        });
    }
    snap = MarketSellerSettlementMachine::transition(&snap, MarketSellerSettlementEvent::ItemRetired);
    debug_assert_eq!(snap.value, MarketSellerSettlementState::Settled);
    Ok(receipt)
}

fn parse_outpoint(raw: &str) -> Result<(String, u32), BridgeReply> {
    let trimmed = raw.trim();
    let (txid_raw, vout_raw) = trimmed
        .rsplit_once('_')
        .or_else(|| trimmed.rsplit_once('.'))
        .ok_or_else(|| {
            err_reply(
                400,
                "INVALID_PARAM",
                "Listing outpoint must be a transaction id and output index",
            )
        })?;
    let txid = txid_raw.to_ascii_lowercase();
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(err_reply(
            400,
            "INVALID_PARAM",
            "Listing outpoint must be a transaction id and output index",
        ));
    }
    let vout: u32 = vout_raw.parse().map_err(|_| {
        err_reply(
            400,
            "INVALID_PARAM",
            "Listing outpoint must be a transaction id and output index",
        )
    })?;
    Ok((txid, vout))
}

fn overlay_listing_beef_bytes(listing: &Value, expected_txid: &str) -> Option<Vec<u8>> {
    let b64 = listing.get("listingBeefB64").and_then(Value::as_str)?.trim();
    if b64.is_empty() {
        return None;
    }
    let raw = BASE64.decode(b64).ok()?;
    let beef = Beef::from_bytes(&raw).ok()?;
    beef.find_tx(expected_txid)?;
    Some(raw)
}

async fn hydrate_market_listing_for_purchase(
    listing: &Value,
    amounts: MarketSettlementAmounts,
    item_txid: &str,
) -> Value {
    let has_unlocks = listing_has_buyer_completable_settlement(listing, Some(amounts)).is_some();
    let has_beef = overlay_listing_beef_bytes(listing, item_txid).is_some();
    if has_unlocks && has_beef {
        return listing.clone();
    }
    let Some(outpoint) = listing.get("outpoint").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
        return listing.clone();
    };
    let url = format!("{PUBLIC_BRC_CLOUD_ORIGIN}/v1/market/listings/{outpoint}");
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(LISTING_DETAIL_TIMEOUT_SECS))
        .build()
    else {
        return listing.clone();
    };
    let Ok(res) = client.get(&url).header("Accept", "application/json").send().await else {
        return listing.clone();
    };
    if !res.status().is_success() {
        return listing.clone();
    }
    let Ok(payload) = res.json::<Value>().await else {
        return listing.clone();
    };
    let Some(detail) = payload.get("listing").and_then(Value::as_object) else {
        return listing.clone();
    };
    let mut merged = listing.as_object().cloned().unwrap_or_default();
    for (k, v) in detail {
        if k == "outpoint" {
            continue;
        }
        if matches!(k.as_str(), "settlementUnlocks" | "listingBeefB64") {
            if !v.is_null() {
                merged.insert(k.clone(), v.clone());
            }
        } else if !merged.contains_key(k) {
            merged.insert(k.clone(), v.clone());
        }
    }
    Value::Object(merged)
}

/// Pre-consent validation for `purchaseMarketListing` (runs before user approval modal).
pub fn preflight_purchase_market_listing(
    _services: &AppServices,
    summary: &SessionSummary,
    _origin: &str,
    body: &Value,
) -> Result<(), BridgeReply> {
    if summary.chain != "main" {
        return Err(err_reply(
            400,
            "MARKET_CHAIN_MISMATCH",
            "Market settlement is mainnet only.",
        ));
    }
    let Some(listing) = body.get("listing").filter(|v| v.is_object()) else {
        return Err(err_reply(400, "INVALID_PARAM", "listing object is required"));
    };
    let asset_type = listing
        .get("assetType")
        .and_then(Value::as_str)
        .unwrap_or("ordinal");
    if !is_supported_market_asset_type(asset_type) {
        return Err(err_reply(
            400,
            "MARKET_ASSET_UNSUPPORTED",
            "Only 1Sat items and BNT/IPT tokens can be bought.",
        ));
    }
    let price_sats = listing
        .get("priceSats")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            err_reply(
                400,
                "INVALID_MARKET_PRICE",
                "Market price must be at least 20 satoshis.",
            )
        })?;
    let _ = calculate_market_settlement(price_sats)?;
    let _ = validate_market_fee_terms(listing)?;
    let provenance = body
        .get("provenance")
        .filter(|v| v.is_object())
        .ok_or_else(|| err_reply(400, "ITEM_ORIGIN_UNPROVEN", "Missing listing provenance"))?;
    let prov_ver = provenance
        .get("v")
        .or_else(|| provenance.get("version"))
        .and_then(Value::as_u64);
    let expected_ver = match asset_type {
        "bntft" | "bntnft" => 255,
        "iptft" | "iptnft" => 253,
        _ => 2,
    };
    if prov_ver != Some(expected_ver) {
        return Err(err_reply(
            400,
            "ITEM_ORIGIN_UNPROVEN",
            "Listing provenance version does not match asset type.",
        ));
    }
    // Enforce offer token terms, expiry, and BRC-150/BRC-255 provenance before consent (`HC-S04-03`, `HC-S21-01`, `HC-S21-02`).
    if listing.get("offerLockingScript").and_then(Value::as_str).is_some() {
        if let Err(reason) = verify_market_listing_terms_and_provenance(listing, provenance, None, now_ms()) {
            return Err(err_reply(400, "ITEM_ORIGIN_UNPROVEN", &reason));
        }
    }
    Ok(())
}

/// Execute `purchaseMarketListing` in-process through `WalletEngine::purchase_market_listing`.
pub fn purchase_market_listing(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    if summary.chain != "main" {
        return err_reply(
            400,
            "MARKET_CHAIN_MISMATCH",
            "Market settlement is mainnet only.",
        );
    }
    let Some(raw_listing) = body.get("listing").filter(|v| v.is_object()) else {
        return err_reply(400, "INVALID_PARAM", "listing object is required");
    };
    let asset_type = raw_listing
        .get("assetType")
        .and_then(Value::as_str)
        .unwrap_or("ordinal");
    if !is_supported_market_asset_type(asset_type) {
        return err_reply(
            400,
            "MARKET_ASSET_UNSUPPORTED",
            "Only 1Sat items and BNT/IPT tokens can be bought.",
        );
    }
    let Some(provenance) = body.get("provenance").filter(|v| v.is_object()) else {
        return err_reply(400, "ITEM_ORIGIN_UNPROVEN", "Missing listing provenance");
    };
    let price_sats = match raw_listing.get("priceSats").and_then(Value::as_u64) {
        Some(p) => p,
        None => {
            return err_reply(
                400,
                "INVALID_MARKET_PRICE",
                "Market price must be at least 20 satoshis.",
            );
        }
    };
    let amounts = match calculate_market_settlement(price_sats) {
        Ok(a) => a,
        Err(reply) => return reply,
    };
    let fee_address = match validate_market_fee_terms(raw_listing) {
        Ok(addr) => addr,
        Err(reply) => return reply,
    };
    let expected_prov_hash = raw_listing
        .get("provenanceHash")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match hash_market_provenance(provenance) {
        Ok((actual_hash, _)) if !expected_prov_hash.is_empty() && actual_hash == expected_prov_hash => {}
        Ok(_) => {
            return err_reply(
                400,
                "ITEM_ORIGIN_UNPROVEN",
                "Listing provenance hash does not match signed advert.",
            );
        }
        Err(e) => {
            return err_reply(400, "ITEM_ORIGIN_UNPROVEN", &format!("Invalid provenance JSON: {e}"));
        }
    }
    let (item_txid, item_vout) = match raw_listing
        .get("outpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "listing.outpoint is required"))
        .and_then(parse_outpoint)
    {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let (offer_txid, offer_vout) = match raw_listing
        .get("offerOutpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "listing.offerOutpoint is required"))
        .and_then(parse_outpoint)
    {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    if item_txid != offer_txid {
        return err_reply(
            400,
            "INVALID_PARAM",
            "Market item and offer token must come from the same listing transaction",
        );
    }

    let intent = if let Some(raw_intent) = body.get("intent").filter(|v| v.is_object()) {
        let parsed: MarketPurchaseIntent = match serde_json::from_value(raw_intent.clone()) {
            Ok(i) => i,
            Err(_) => {
                return err_reply(
                    400,
                    "INVALID_PURCHASE_INTENT",
                    "Buyer-signed purchase intent is malformed.",
                );
            }
        };
        if !parsed.buyer.eq_ignore_ascii_case(&summary.identity_key)
            || !verify_market_purchase_intent(&parsed, raw_listing, now_ms())
        {
            return err_reply(
                400,
                "INVALID_PURCHASE_INTENT",
                "Buyer-signed purchase intent does not match this listing.",
            );
        }
        parsed
    } else {
        match create_market_purchase_intent(deriver, &summary.identity_key, raw_listing, amounts) {
            Ok(i) => i,
            Err(reply) => return reply,
        }
    };

    let listing_key = format!("{}:{}", intent.outpoint, intent.nonce);
    let mut purchase_snap = MarketPurchaseMachine::initial(());
    let listing = services
        .engine
        .runtime_handle()
        .block_on(hydrate_market_listing_for_purchase(raw_listing, amounts, &item_txid));

    let Some((item_unlock_hex, offer_unlock_hex)) =
        listing_has_buyer_completable_settlement(&listing, Some(amounts))
    else {
        purchase_snap = MarketPurchaseMachine::transition(
            &purchase_snap,
            MarketPurchaseEvent::Start {
                listing_key,
                path: MarketPurchasePath::Refuse {
                    reason: "MARKET_SELLER_TIMEOUT".into(),
                },
            },
        );
        debug_assert_eq!(purchase_snap.value, MarketPurchaseState::Failed);
        return err_reply(
            400,
            "MARKET_SELLER_TIMEOUT",
            "This listing was signed by an older wallet and cannot be bought safely. Ask the seller to list it again. Nothing was charged.",
        );
    };
    purchase_snap = MarketPurchaseMachine::transition(
        &purchase_snap,
        MarketPurchaseEvent::Start {
            listing_key,
            path: MarketPurchasePath::Execute,
        },
    );
    let Ok(item_unlocking_script) = decode_hex(&item_unlock_hex) else {
        let _ = MarketPurchaseMachine::transition(
            &purchase_snap,
            MarketPurchaseEvent::Fail { error: "Invalid listing itemUnlockingScript hex".into() },
        );
        return err_reply(400, "INVALID_PARAM", "Invalid listing itemUnlockingScript hex");
    };
    let Ok(offer_unlocking_script) = decode_hex(&offer_unlock_hex) else {
        let _ = MarketPurchaseMachine::transition(
            &purchase_snap,
            MarketPurchaseEvent::Fail { error: "Invalid listing offerUnlockingScript hex".into() },
        );
        return err_reply(400, "INVALID_PARAM", "Invalid listing offerUnlockingScript hex");
    };
    let pay_to = match listing.get("payTo").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        Some(addr) => addr,
        None => return err_reply(400, "INVALID_PARAM", "listing.payTo is required"),
    };
    let seller_locking_script = match address_to_locking_script(pay_to) {
        Ok(s) => s,
        Err(e) => return err_reply(400, "INVALID_PARAM", &format!("Invalid listing.payTo address: {e}")),
    };
    let fee_locking_script = match address_to_locking_script(&fee_address) {
        Ok(s) => s,
        Err(e) => return err_reply(400, "INVALID_PARAM", &format!("Invalid market fee address: {e}")),
    };

    let listing_beef = overlay_listing_beef_bytes(&listing, &item_txid)
        .or_else(|| body_beef_bytes(body, &item_txid))
        .or_else(|| {
            services
                .engine
                .get_tx_source_bytes(&summary.account_id, summary.generation, &item_txid)
                .ok()
                .flatten()
                .and_then(|(kind, bytes)| {
                    if kind == "beef" {
                        Beef::from_bytes(&bytes).ok().and_then(|b| b.find_tx(&item_txid).map(|_| bytes))
                    } else {
                        let mut b = Beef::default();
                        b.merge_raw_tx(&bytes).ok()?;
                        b.to_bytes().ok()
                    }
                })
        });
    let Some(listing_beef) = listing_beef else {
        let _ = MarketPurchaseMachine::transition(
            &purchase_snap,
            MarketPurchaseEvent::Fail { error: "MISSING_LISTING_BEEF".into() },
        );
        return err_reply(
            400,
            "MISSING_LISTING_BEEF",
            "Listing BEEF is unavailable for settlement.",
        );
    };

    // Verify the exact on-chain offer token in `listing_beef`, `expiresAt`, price/fee/seller
    // terms, and BRC-150/BRC-255 provenance bound to `(item_txid, item_vout)` BEFORE signing (`HC-S21-01`, `HC-S21-02`).
    if let Err(reason) = verify_market_listing_terms_and_provenance(
        &listing,
        provenance,
        Some((&listing_beef, &item_txid, item_vout, offer_vout)),
        now_ms(),
    ) {
        let _ = MarketPurchaseMachine::transition(
            &purchase_snap,
            MarketPurchaseEvent::Fail { error: reason.clone() },
        );
        return err_reply(400, "ITEM_ORIGIN_UNPROVEN", &reason);
    }

    purchase_snap = MarketPurchaseMachine::transition(&purchase_snap, MarketPurchaseEvent::Verified);
    purchase_snap = MarketPurchaseMachine::transition(
        &purchase_snap,
        MarketPurchaseEvent::Reserved {
            reference: intent.intent_id.clone(),
        },
    );
    purchase_snap = MarketPurchaseMachine::transition(&purchase_snap, MarketPurchaseEvent::SellerSigned);
    purchase_snap = MarketPurchaseMachine::transition(&purchase_snap, MarketPurchaseEvent::Signing);
    if !may_broadcast_market_purchase(&purchase_snap) {
        return err_reply(500, "MARKET_STATE_ERROR", "Purchase machine refused broadcast transition");
    }

    let item_name = listing
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| provenance.get("name").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Market item")
        .to_string();
    let item_origin = listing
        .get("origin")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let description = format!("Buy {item_name}");

    // Prepare optional BNT/IPT token purchase output if this is a BRC-254 token-v2 listing.
    let mut acquired_token_row: Option<(String, String, u64, String, String, String)> = None;
    let sent = if is_token_market_filing(asset_type) {
        let token_asset_id = provenance
            .get("assetId")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                listing
                    .get("assetId")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
            });
        let Some(token_asset_id) = token_asset_id else {
            return err_reply(400, "INVALID_PARAM", "Token listing provenance.assetId is required");
        };
        let token_amount: u64 = provenance
            .get("amt")
            .and_then(|v| v.as_str().and_then(|s| s.parse::<u64>().ok()).or_else(|| v.as_u64()))
            .unwrap_or(0);
        if token_amount == 0 {
            return err_reply(400, "INVALID_PARAM", "Token listing provenance.amt must be positive");
        }
        let mode = if asset_type.starts_with("ipt") {
            crate::bnt_native::BntMode::Countersign
        } else {
            crate::bnt_native::BntMode::Open
        };
        let kind = if asset_type.ends_with("nft") {
            crate::bnt_native::BntKind::Item
        } else {
            crate::bnt_native::BntKind::Token
        };
        let ledger = crate::bnt_native::load_effective_ledger(services, summary);
        let found_deploy = ledger
            .deploys
            .iter()
            .find(|d| crate::bnt_native::deploy_matches_asset_id(d, &token_asset_id))
            .cloned();
        let ipt_item_auth: Option<CustomInputAuth> = if mode == crate::bnt_native::BntMode::Countersign {
            let Some(ref deploy) = found_deploy else {
                return err_reply(
                    400,
                    "ITEM_ORIGIN_UNPROVEN",
                    "Countersigned IPT deploy metadata is required to settle this listing.",
                );
            };
            if let Some(cosigned_hex) = body
                .get("iptCosignedUnlock")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let Ok(unlock) = decode_hex(cosigned_hex) else {
                    return err_reply(400, "INVALID_PARAM", "Invalid iptCosignedUnlock hex");
                };
                Some(CustomInputAuth::PreSigned(unlock))
            } else {
                match crate::bnt_native::resolve_local_ipt_spend_auth(
                    services,
                    summary,
                    deriver,
                    deploy,
                    body,
                ) {
                    Ok(Some(crate::bnt_native::ResolvedIptAuth::LocalSingletonIssuer(ik))) => {
                        Some(CustomInputAuth::PreSignedHolderIptIssuer {
                            holder_unlock_script: item_unlocking_script.clone(),
                            issuer_keys: vec![ik],
                            is_multisig: false,
                        })
                    }
                    Ok(Some(crate::bnt_native::ResolvedIptAuth::ReleaseSecret(secret))) => {
                        Some(CustomInputAuth::PreSignedHolderIptReleaseSecret {
                            holder_unlock_script: item_unlocking_script.clone(),
                            release_secret: secret,
                        })
                    }
                    Ok(Some(crate::bnt_native::ResolvedIptAuth::ReleaseKeys(keys))) => {
                        Some(CustomInputAuth::PreSignedHolderIptReleaseKeys {
                            holder_unlock_script: item_unlocking_script.clone(),
                            release_keys: keys,
                        })
                    }
                    Ok(None) => {
                        return err_reply(
                            400,
                            "IPT_COSIGN_REQUIRED",
                            "Settling a countersigned IPT listing requires issuer countersignature or a verified mined beacon release.",
                        );
                    }
                    Err(r) => return r.to_reply(),
                }
            }
        } else {
            None
        };
        let deploy_fields = found_deploy
            .as_ref()
            .map(|d| d.fields.clone())
            .unwrap_or_else(|| crate::bnt_native::BntDeployFields {
                mode,
                kind,
                iss: vec![raw_listing.get("seller").and_then(Value::as_str).unwrap_or("").to_string()],
                m: 1,
                bcn: None,
                rel: None,
                relk: None,
                k: None,
                sil: None,
                auth: false,
                max: None,
                size: None,
                sym: listing.get("sym").and_then(Value::as_str).map(ToString::to_string),
                name: Some(item_name.clone()),
                dec: listing.get("dec").and_then(Value::as_u64).map(|n| n as u8),
                icon: None,
                ctype: None,
                c: None,
                csha: None,
                clen: None,
                col: None,
                hdl: None,
            });
        let (prefix, suffix) = crate::bnt_native::fresh_derivation(&format!("market-buy:{token_asset_id}"));
        let buyer_holder_pub = match crate::bnt_native::derive_holder_pub(deriver, mode, &prefix, &suffix, None) {
            Ok(p) => p,
            Err(r) => return r.to_reply(),
        };
        let script_asset_id = found_deploy
            .as_ref()
            .and_then(|d| crate::bnt_native::bnt_asset_id(&d.txid, d.vout as u8).ok())
            .unwrap_or_else(|| token_asset_id.clone());
        let buyer_token_script = match crate::bnt_native::bnt_held_lock(
            &script_asset_id,
            token_amount,
            &deploy_fields,
            &buyer_holder_pub,
        ) {
            Ok(s) => s,
            Err(r) => return r.to_reply(),
        };
        let deriv_json = crate::bnt_native::bnt_utxo_derivation_json(
            Some(&token_asset_id),
            &deploy_fields,
            "held",
            token_amount,
            &prefix,
            &suffix,
            &summary.identity_key,
            &description,
        );
        let buyer_token_spec = NewOutputSpec {
            vout: 2,
            satoshis: 1,
            basket: asset_type.to_string(),
            is_change: false,
            derivation_json: Some(deriv_json),
            script_bytes: Some(buyer_token_script.clone()),
        };
        acquired_token_row = Some((
            token_asset_id,
            asset_type.to_string(),
            token_amount,
            encode_hex(&buyer_token_script),
            prefix,
            suffix,
        ));
        services.engine.block_on(async {
            let _ = services.seed_engine_from_toolbox_if_empty(summary).await;
            crate::native_services::ensure_send_allowed(services).await?;
            services
                .engine
                .purchase_token_market_listing(
                    PurchaseTokenMarketListingRequest {
                        account_id: summary.account_id.clone(),
                        generation: summary.generation,
                        item_txid: item_txid.clone(),
                        item_vout,
                        offer_txid: offer_txid.clone(),
                        offer_vout,
                        item_unlocking_script,
                        offer_unlocking_script,
                        listing_beef,
                        price_sats: amounts.price_sats,
                        seller_sats: amounts.seller_sats,
                        fee_sats: amounts.fee_sats,
                        seller_locking_script,
                        fee_locking_script,
                        buyer_token_locking_script: buyer_token_script,
                        buyer_token_output_spec: buyer_token_spec,
                        description: description.clone(),
                        app_origin: Some("https://market.handcash.io".into()),
                        sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                        broadcast: true,
                        ipt_item_auth,
                    },
                    deriver,
                )
                .await
                .map_err(|e| e.to_string())
        })
    } else {
        services.engine.block_on(async {
            let _ = services.seed_engine_from_toolbox_if_empty(summary).await;
            crate::native_services::ensure_send_allowed(services).await?;
            services
                .engine
                .purchase_market_listing(
                    PurchaseMarketListingRequest {
                        account_id: summary.account_id.clone(),
                        generation: summary.generation,
                        item_txid: item_txid.clone(),
                        item_vout,
                        offer_txid: offer_txid.clone(),
                        offer_vout,
                        item_unlocking_script,
                        offer_unlocking_script,
                        listing_beef,
                        price_sats: amounts.price_sats,
                        seller_sats: amounts.seller_sats,
                        fee_sats: amounts.fee_sats,
                        seller_locking_script,
                        fee_locking_script,
                        item_origin: item_origin.clone(),
                        item_name: item_name.clone(),
                        description: description.clone(),
                        app_origin: Some("https://market.handcash.io".into()),
                        sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                        broadcast: true,
                    },
                    deriver,
                )
                .await
                .map_err(|e| e.to_string())
        })
    };

    match sent {
        Ok(res) => {
            // Commit purchase state ONLY after an accepted (non-rejected) broadcast verdict (`HC-S21-04`).
            if let Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) = &res.broadcast_verdict {
                let _ = MarketPurchaseMachine::transition(
                    &purchase_snap,
                    MarketPurchaseEvent::Fail { error: reason.clone() },
                );
                return err_reply(
                    400,
                    "MARKET_BROADCAST_REJECTED",
                    &format!("Market purchase broadcast rejected: {reason}"),
                );
            }
            purchase_snap = MarketPurchaseMachine::transition(&purchase_snap, MarketPurchaseEvent::Broadcasted);
            let now = now_ms();
            // If we bought a BNT/IPT token lot, persist it into the durable BNT ledger.
            if let Some((token_asset_id, basket, token_amount, script_hex, prefix, suffix)) = acquired_token_row {
                let mut ledger = crate::bnt_native::load_ledger(services, summary);
                ledger.rows.push(crate::bnt_native::StoredBntRow {
                    outpoint: format!("{}.2", res.txid),
                    txid: res.txid.clone(),
                    vout: 2,
                    satoshis: 1,
                    asset_id: token_asset_id,
                    basket,
                    form: "held".into(),
                    amount: token_amount,
                    authority: false,
                    issued: None,
                    locking_script_hex: script_hex,
                    derivation_prefix: prefix,
                    derivation_suffix: suffix,
                    spent: false,
                });
                crate::bnt_native::save_ledger(services, summary, &ledger);
            }
            // If self-buying our own listing, drive MarketSellerSettlementMachine to retire UTXOs and sign receipt.
            let mut receipt_opt: Option<MarketSettlementReceipt> = None;
            if raw_listing
                .get("seller")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case(&summary.identity_key))
            {
                if let Ok(r) = settle_market_listing_as_seller(
                    services,
                    summary,
                    deriver,
                    &intent,
                    &format!("{offer_txid}_{offer_vout}"),
                    &res.txid,
                    asset_type,
                    None,
                    true,
                ) {
                    receipt_opt = Some(r);
                }
            } else {
                mutate_market_auths(services, summary, |auths| {
                    if let Some(auth) = auths.get_mut(&format!("{item_txid}_{item_vout}")) {
                        auth.state = "settled".into();
                        auth.settled_txid = Some(res.txid.clone());
                        auth.updated_at = now;
                    }
                });
            }
            let buyer_vout = if is_token_market_filing(asset_type) { 2 } else { 1 };
            services.record_app_activity(
                summary,
                json!({
                    "id": format!("market-buy:{}", res.txid),
                    "kind": "spent",
                    "method": "market-purchase",
                    "origin": "wallet",
                    "txid": res.txid,
                    "sats": amounts.price_sats as i64,
                    "status": "complete",
                    "note": format!("Bought {item_name}"),
                    "at": now,
                }),
            );
            services.record_app_activity(
                summary,
                json!({
                    "id": format!("market-buy-item:{}", res.txid),
                    "kind": "earned",
                    "method": "market-purchase-receive",
                    "origin": "wallet",
                    "txid": res.txid,
                    "sats": 1,
                    "status": "complete",
                    "note": format!("Bought {item_name}"),
                    "item": {
                        "name": item_name,
                        "origin": item_origin,
                        "outpoint": format!("{}.{buyer_vout}", res.txid),
                    },
                    "at": now,
                }),
            );
            purchase_snap = MarketPurchaseMachine::transition(&purchase_snap, MarketPurchaseEvent::Committed);
            debug_assert_eq!(purchase_snap.value, MarketPurchaseState::Committed);
            let beef_nums: Vec<u8> = res.atomic_beef;
            let mut reply = json!({
                "saleId": intent.intent_id,
                "status": "broadcast",
                "txid": res.txid,
                "intent": intent,
                "beef": beef_nums,
            });
            if let Some(receipt) = receipt_opt {
                reply["receipt"] = serde_json::to_value(receipt).unwrap_or(Value::Null);
            }
            json_reply(200, reply)
        }
        Err(err) => {
            purchase_snap = MarketPurchaseMachine::transition(
                &purchase_snap,
                MarketPurchaseEvent::Fail { error: err.clone() },
            );
            if may_abort_market_purchase(&purchase_snap) {
                let _ = MarketPurchaseMachine::transition(&purchase_snap, MarketPurchaseEvent::Aborted);
            }
            let code = if err.to_ascii_lowercase().contains("insufficient") {
                "INSUFFICIENT_FUNDS"
            } else {
                "MARKET_PURCHASE_FAILED"
            };
            err_reply(400, code, &err)
        }
    }
}

fn write_minimal_push(out: &mut Vec<u8>, data: &[u8]) {
    if data.is_empty() {
        out.push(OP_0);
    } else if data.len() == 1 && data[0] == 0x81 {
        out.push(OP_1NEGATE);
    } else if data.len() == 1 && (1..=16).contains(&data[0]) {
        out.push(OP_1 - 1 + data[0]);
    } else {
        push_script_data(out, data);
    }
}

fn normalize_messagebox_url(raw: Option<&str>) -> Result<String, BridgeReply> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return Ok(PUBLIC_MESSAGEBOX_URL.to_string());
    }
    let cleaned = trimmed.trim_end_matches('/');
    if cleaned == PUBLIC_BRC_CLOUD_ORIGIN {
        return Ok(PUBLIC_MESSAGEBOX_URL.to_string());
    }
    if cleaned.starts_with('/') {
        return Ok(format!("{PUBLIC_BRC_CLOUD_ORIGIN}{cleaned}"));
    }
    if !cleaned.starts_with("https://") {
        return Err(err_reply(
            400,
            "INVALID_PARAM",
            "Offer messagebox must use HTTPS",
        ));
    }
    Ok(cleaned.to_string())
}

fn normalize_hex_exact(value: &str, bytes: usize, field: &str) -> Result<Vec<u8>, BridgeReply> {
    let lower = value.trim().to_ascii_lowercase();
    if lower.len() != bytes * 2 || !lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(err_reply(400, "INVALID_PARAM", &format!("Invalid {field}")));
    }
    decode_hex(&lower).map_err(|_| err_reply(400, "INVALID_PARAM", &format!("Invalid {field}")))
}

fn market_offer_field_bytes(fields: &MarketOfferFields) -> Result<Vec<Vec<u8>>, BridgeReply> {
    let seller_pub = normalize_hex_exact(&fields.seller_identity_key, 33, "sellerIdentityKey")?;
    let seller_addr = p2pkh_address_from_pubkey(&seller_pub, false);
    if fields.version == 2 {
        let Some(ref lk) = fields.listing_key else {
            return Err(err_reply(400, "INVALID_PARAM", "Offer listing key is missing"));
        };
        if lk.eq_ignore_ascii_case(&fields.seller_identity_key) {
            return Err(err_reply(400, "INVALID_PARAM", "Offer listing key is the seller identity key"));
        }
        if fields.pay_to.trim() == seller_addr {
            return Err(err_reply(400, "INVALID_PARAM", "Offer payTo is the seller identity address"));
        }
    }
    let pay_to_script = address_to_locking_script(fields.pay_to.trim())
        .map_err(|e| err_reply(400, "INVALID_PARAM", &format!("Invalid offer payTo: {e}")))?;
    let fee_pub = normalize_hex_exact(&fields.fee_identity_key, 33, "feeIdentityKey")?;
    let fee_addr = p2pkh_address_from_pubkey(&fee_pub, false);
    let nonce = normalize_hex_exact(&fields.nonce, 16, "offer nonce")?;
    let nonce_hex = encode_hex(&nonce);
    let actual_fee_addr = fields.fee_pay_to.trim();
    if fields.version == 1 {
        if fee_addr != actual_fee_addr {
            return Err(err_reply(
                400,
                "MARKET_FEE_ADDRESS_MISMATCH",
                "Offer fee address does not match fee identity",
            ));
        }
    } else {
        let derived_fee_addr = derive_market_fee_address(&fields.fee_identity_key, &nonce_hex)?;
        if actual_fee_addr != derived_fee_addr && actual_fee_addr != fee_addr {
            return Err(err_reply(
                400,
                "MARKET_FEE_ADDRESS_MISMATCH",
                "Offer fee address does not match derived BRC-29 fee identity",
            ));
        }
    }
    let fee_script = address_to_locking_script(actual_fee_addr)
        .map_err(|e| err_reply(400, "INVALID_PARAM", &format!("Invalid offer feePayTo: {e}")))?;
    if fields.gross_price_sats < 20 {
        return Err(err_reply(400, "INVALID_MARKET_PRICE", "Offer gross price must be at least 20 satoshis"));
    }
    let expected_fee = (fields.gross_price_sats.saturating_mul(fields.fee_basis_points)) / 10_000;
    if fields.exact_fee_sats != expected_fee {
        return Err(err_reply(400, "INVALID_PARAM", "Offer exact fee does not match basis points"));
    }
    if fields.provenance_size < 1 {
        return Err(err_reply(400, "INVALID_PARAM", "Invalid offer provenance size"));
    }
    let prov_hash = normalize_hex_exact(&fields.provenance_hash, 32, "provenance hash")?;
    let mut out = vec![
        fields.magic.as_bytes().to_vec(),
        vec![fields.version],
        fields.item_vout.to_be_bytes().to_vec(),
        seller_pub,
        fields.pay_to.trim().as_bytes().to_vec(),
        sha256(&pay_to_script).to_vec(),
        fields.gross_price_sats.to_be_bytes().to_vec(),
        fee_pub,
        fields.fee_pay_to.trim().as_bytes().to_vec(),
        sha256(&fee_script).to_vec(),
        (fields.fee_basis_points as u16).to_be_bytes().to_vec(),
        fields.exact_fee_sats.to_be_bytes().to_vec(),
        prov_hash,
        (fields.provenance_size as u32).to_be_bytes().to_vec(),
        vec![fields.provenance_version],
        (fields.expires_at.unwrap_or(0) as u64).to_be_bytes().to_vec(),
        nonce,
        fields.deposit_sats.to_be_bytes().to_vec(),
        fields.messagebox.trim().as_bytes().to_vec(),
    ];
    if fields.version == 2 {
        let lk = normalize_hex_exact(fields.listing_key.as_deref().unwrap_or(""), 33, "listingKey")?;
        out.push(lk);
    }
    Ok(out)
}

/// Final BRC-48 PushDrop wire format shared with `tm_1sat_market` and `src/wallet/marketOverlayProtocol.ts`.
pub fn encode_market_offer(
    fields: &MarketOfferFields,
    deriver: &KeyDeriver,
) -> Result<String, BridgeReply> {
    let ik = deriver
        .identity_key_hex()
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Identity key derivation failed: {e}")))?;
    if !ik.eq_ignore_ascii_case(&fields.seller_identity_key) {
        return Err(err_reply(
            400,
            "INVALID_PARAM",
            "Offer signing key does not match seller identity",
        ));
    }
    let field_bytes = market_offer_field_bytes(fields)?;
    let mut flat = Vec::new();
    for f in &field_bytes {
        flat.extend_from_slice(f);
    }
    let digest = sha256(&flat);
    let signer = if fields.version == 2 {
        deriver
            .derive_private_key(
                MARKET_OFFER_SIGNATURE_PROTOCOL,
                MARKET_OFFER_SIGNATURE_KEY_ID,
                Counterparty::Anyone,
            )
            .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Offer key derivation failed: {e}")))?
    } else {
        deriver.root_key().clone()
    };
    let sig_der = sign_ecdsa_der(&signer, &digest)
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Offer signature failed: {e}")))?;
    let lock_key_hex = if fields.version == 2 {
        fields.listing_key.as_deref().unwrap_or("")
    } else {
        fields.seller_identity_key.as_str()
    };
    let lock_key = normalize_hex_exact(lock_key_hex, 33, "offer lock key")?;

    let mut pushes = field_bytes;
    pushes.push(sig_der);

    let mut script = Vec::with_capacity(512);
    push_script_data(&mut script, &lock_key);
    script.push(OP_CHECKSIG);
    for p in &pushes {
        write_minimal_push(&mut script, p);
    }
    for _ in 0..(pushes.len() / 2) {
        script.push(OP_2DROP);
    }
    if pushes.len() % 2 == 1 {
        script.push(OP_DROP);
    }
    Ok(encode_hex(&script))
}

/// Parse and validate a BRC-48 PushDrop market offer script (strict MINIMALDATA).
pub fn parse_market_offer(locking_script_hex: &str) -> Result<MarketOfferFields, String> {
    let bytes = decode_hex(locking_script_hex.trim())
        .map_err(|_| "Invalid market offer script hex".to_string())?;
    if bytes.len() < 36 || bytes[0] != 0x21 || bytes[34] != OP_CHECKSIG {
        return Err("Invalid market offer PushDrop header".into());
    }
    let lock_key = &bytes[1..34];
    let mut pos = 35usize;
    let mut pushes: Vec<Vec<u8>> = Vec::new();
    while pos < bytes.len() {
        let op = bytes[pos];
        if op == OP_2DROP || op == OP_DROP {
            break;
        }
        pos += 1;
        match op {
            OP_0 => pushes.push(Vec::new()),
            OP_1NEGATE => pushes.push(vec![0x81]),
            0x51..=0x60 => pushes.push(vec![op - 0x50]),
            1..=75 => {
                let len = op as usize;
                if pos + len > bytes.len() {
                    return Err("Truncated push in market offer".into());
                }
                let data = &bytes[pos..pos + len];
                if len == 1 && (data[0] == 0x81 || (1..=16).contains(&data[0])) {
                    return Err("Market offer uses non-minimal data pushes".into());
                }
                pushes.push(data.to_vec());
                pos += len;
            }
            0x4c => {
                if pos >= bytes.len() {
                    return Err("Truncated PUSHDATA1 in market offer".into());
                }
                let len = bytes[pos] as usize;
                pos += 1;
                if len <= 75 || pos + len > bytes.len() {
                    return Err("Non-minimal or truncated PUSHDATA1 in market offer".into());
                }
                pushes.push(bytes[pos..pos + len].to_vec());
                pos += len;
            }
            0x4d => {
                if pos + 2 > bytes.len() {
                    return Err("Truncated PUSHDATA2 in market offer".into());
                }
                let len = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                pos += 2;
                if len <= 0xff || pos + len > bytes.len() {
                    return Err("Non-minimal or truncated PUSHDATA2 in market offer".into());
                }
                pushes.push(bytes[pos..pos + len].to_vec());
                pos += len;
            }
            _ => return Err(format!("Unexpected opcode 0x{op:02x} in market offer")),
        }
    }
    let expected_drops = pushes.len() / 2;
    let expected_odd = pushes.len() % 2;
    let tail = &bytes[pos..];
    if tail.len() != expected_drops + expected_odd
        || !tail[..expected_drops].iter().all(|&b| b == OP_2DROP)
        || (expected_odd == 1 && tail[expected_drops] != OP_DROP)
    {
        return Err("Invalid PushDrop trailing drops in market offer".into());
    }
    if pushes.len() < 20 {
        return Err("Invalid market offer field count".into());
    }
    let version = if pushes[1].len() == 1 { pushes[1][0] } else { 0 };
    let expected_signed = match version {
        1 => 19,
        2 => 20,
        _ => return Err("Unsupported market offer version".into()),
    };
    if pushes.len() != expected_signed + 1 {
        return Err("Invalid market offer field count".into());
    }
    let read_u16 = |b: &[u8]| -> Result<u64, String> {
        if b.len() != 2 {
            return Err("Invalid u16 field width".into());
        }
        Ok(u16::from_be_bytes([b[0], b[1]]) as u64)
    };
    let read_u32 = |b: &[u8]| -> Result<u32, String> {
        if b.len() != 4 {
            return Err("Invalid u32 field width".into());
        }
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let read_u64 = |b: &[u8]| -> Result<u64, String> {
        if b.len() != 8 {
            return Err("Invalid u64 field width".into());
        }
        Ok(u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    };
    let magic = String::from_utf8(pushes[0].clone()).map_err(|_| "Invalid magic utf8")?;
    if magic != MARKET_OFFER_MAGIC {
        return Err("Invalid market offer magic".into());
    }
    let item_vout = read_u32(&pushes[2])?;
    let seller_identity_key = encode_hex(&pushes[3]);
    let pay_to = String::from_utf8(pushes[4].clone()).map_err(|_| "Invalid payTo utf8")?;
    let gross_price_sats = read_u64(&pushes[6])?;
    let fee_identity_key = encode_hex(&pushes[7]);
    let fee_pay_to = String::from_utf8(pushes[8].clone()).map_err(|_| "Invalid feePayTo utf8")?;
    let fee_basis_points = read_u16(&pushes[10])?;
    let exact_fee_sats = read_u64(&pushes[11])?;
    let provenance_hash = encode_hex(&pushes[12]);
    let provenance_size = read_u32(&pushes[13])? as u64;
    let provenance_version = if pushes[14].len() == 1 { pushes[14][0] } else { 0 };
    let expires_raw = read_u64(&pushes[15])?;
    let expires_at = if expires_raw == 0 { None } else { Some(expires_raw as i64) };
    let nonce = encode_hex(&pushes[16]);
    let deposit_sats = read_u64(&pushes[17])?;
    let messagebox = String::from_utf8(pushes[18].clone()).map_err(|_| "Invalid messagebox utf8")?;
    let listing_key = if version == 2 {
        Some(encode_hex(&pushes[19]))
    } else {
        None
    };
    let expected_lock = if version == 2 {
        listing_key.as_deref().unwrap_or("")
    } else {
        seller_identity_key.as_str()
    };
    if encode_hex(lock_key) != expected_lock {
        return Err("Market offer lock key mismatch".into());
    }
    // Verify seller signature over concatenated signed fields.
    let mut flat = Vec::new();
    for f in &pushes[..expected_signed] {
        flat.extend_from_slice(f);
    }
    let digest = sha256(&flat);
    let sig_der = &pushes[expected_signed];
    let sig_ok = if version == 2 {
        let anyone = KeyDeriver::new(anyone_private_key());
        anyone
            .derive_public_key(
                MARKET_OFFER_SIGNATURE_PROTOCOL,
                MARKET_OFFER_SIGNATURE_KEY_ID,
                Counterparty::PublicKeyHex(seller_identity_key.clone()),
                false,
            )
            .ok()
            .and_then(|pk| verify_ecdsa_der(&pk, &digest, sig_der).ok())
            .unwrap_or(false)
    } else {
        decode_hex(&seller_identity_key)
            .ok()
            .and_then(|pk| verify_ecdsa_der(&pk, &digest, sig_der).ok())
            .unwrap_or(false)
    };
    if !sig_ok {
        return Err("Invalid market offer seller signature".into());
    }
    Ok(MarketOfferFields {
        magic,
        version,
        item_vout,
        seller_identity_key,
        listing_key,
        pay_to,
        gross_price_sats,
        fee_identity_key,
        fee_pay_to,
        fee_basis_points,
        exact_fee_sats,
        provenance_hash,
        provenance_size,
        provenance_version,
        expires_at,
        nonce,
        deposit_sats,
        messagebox,
    })
}

/// Pre-sign list-time seller unlocks in the `ordinal-v2` layout:
/// - `vin 2` (listed item, 1 sat) -> `vout 2` (`seller_sats` to `pay_to`), full P2PKH unlock
/// - `vin 3` (offer token, 1 sat) -> `vout 3` (`fee_sats` to `fee_pay_to`), checksig-only unlock
/// Both use `SIGHASH_SINGLE | SIGHASH_FORKID | SIGHASH_ANYONECANPAY` (`0xc3`).
pub fn build_market_settlement_unlocks(
    listing_txid: &str,
    item_locking_script: &[u8],
    offer_locking_script: &[u8],
    pay_to: &str,
    price_sats: u64,
    fee_pay_to: &str,
    listing_privkey: &SecretKeyBytes,
) -> Result<Value, BridgeReply> {
    let amounts = calculate_market_settlement(price_sats)?;
    let seller_script = address_to_locking_script(pay_to)
        .map_err(|e| err_reply(400, "INVALID_PARAM", &format!("Invalid payTo address: {e}")))?;
    let fee_script = address_to_locking_script(fee_pay_to)
        .map_err(|e| err_reply(400, "INVALID_PARAM", &format!("Invalid feePayTo address: {e}")))?;
    let dummy_txid = "00".repeat(32);
    let mut skeleton = Transaction {
        version: 1,
        inputs: vec![
            TxInput {
                prev_txid: dummy_txid.clone(),
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            },
            TxInput {
                prev_txid: dummy_txid,
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            },
            TxInput {
                prev_txid: listing_txid.to_ascii_lowercase(),
                prev_vout: MARKET_ITEM_VOUT,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            },
            TxInput {
                prev_txid: listing_txid.to_ascii_lowercase(),
                prev_vout: MARKET_OFFER_VOUT,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            },
        ],
        outputs: vec![
            TxOutput { satoshis: 0, locking_script: vec![0x6a] },
            TxOutput { satoshis: 0, locking_script: vec![0x6a] },
            TxOutput { satoshis: amounts.seller_sats, locking_script: seller_script },
            TxOutput { satoshis: amounts.fee_sats, locking_script: fee_script },
        ],
        lock_time: 0,
    };
    let sighash = SIGHASH_SINGLE | SIGHASH_FORKID | SIGHASH_ANYONECANPAY;
    sign_p2pkh_input(&mut skeleton, 2, listing_privkey, item_locking_script, 1, sighash)
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Failed to sign listed item unlock: {e}")))?;
    let item_unlock_hex = encode_hex(&skeleton.inputs[2].unlocking_script);

    let offer_digest = bip143_sighash(
        &skeleton,
        3,
        offer_locking_script,
        MARKET_OFFER_DEPOSIT_SATS,
        sighash,
    )
    .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Failed to hash offer unlock: {e}")))?;
    let mut offer_sig = sign_ecdsa_der(listing_privkey, &offer_digest)
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Failed to sign offer unlock: {e}")))?;
    offer_sig.push(SELLER_SIGHASH_BYTE);
    let mut offer_unlock = Vec::with_capacity(offer_sig.len() + 2);
    push_script_data(&mut offer_unlock, &offer_sig);
    let offer_unlock_hex = encode_hex(&offer_unlock);

    Ok(json!({
        "version": MARKET_SETTLEMENT_VERSION,
        "layout": "ordinal-v2",
        "itemUnlockingScript": item_unlock_hex,
        "offerUnlockingScript": offer_unlock_hex,
        "itemSighash": "SINGLE|ANYONECANPAY",
        "offerSighash": "SINGLE|ANYONECANPAY",
        "sellerSats": amounts.seller_sats,
        "feeSats": amounts.fee_sats,
    }))
}

/// Build BRC-254 `token-v2` list-time settlement unlocks (`vin 0` = token lot -> `vout 0` seller,
/// `vin 1` = BRC-48 offer -> `vout 1` fee), both signed `SIGHASH_SINGLE|ANYONECANPAY|FORKID` (`0xC3`).
pub fn build_token_market_settlement_unlocks(
    listing_txid: &str,
    lot_locking_script: &[u8],
    offer_locking_script: &[u8],
    pay_to: &str,
    price_sats: u64,
    fee_pay_to: &str,
    lot_holder_privkey: &SecretKeyBytes,
    listing_privkey: &SecretKeyBytes,
) -> Result<Value, BridgeReply> {
    let amounts = calculate_market_settlement(price_sats)?;
    let seller_script = address_to_locking_script(pay_to)
        .map_err(|e| err_reply(400, "INVALID_PARAM", &format!("Invalid payTo address: {e}")))?;
    let fee_script = address_to_locking_script(fee_pay_to)
        .map_err(|e| err_reply(400, "INVALID_PARAM", &format!("Invalid feePayTo address: {e}")))?;
    let skeleton = Transaction {
        version: 1,
        inputs: vec![
            TxInput {
                prev_txid: listing_txid.to_ascii_lowercase(),
                prev_vout: MARKET_ITEM_VOUT,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            },
            TxInput {
                prev_txid: listing_txid.to_ascii_lowercase(),
                prev_vout: MARKET_OFFER_VOUT,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            },
        ],
        outputs: vec![
            TxOutput { satoshis: amounts.seller_sats, locking_script: seller_script },
            TxOutput { satoshis: amounts.fee_sats, locking_script: fee_script },
        ],
        lock_time: 0,
    };
    let sighash = SIGHASH_SINGLE | SIGHASH_FORKID | SIGHASH_ANYONECANPAY;
    let lot_digest = bip143_sighash(&skeleton, 0, lot_locking_script, 1, sighash)
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Failed to hash token lot unlock: {e}")))?;
    let mut lot_sig = sign_ecdsa_der(lot_holder_privkey, &lot_digest)
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Failed to sign token lot unlock: {e}")))?;
    lot_sig.push(SELLER_SIGHASH_BYTE);
    let mut lot_unlock = Vec::with_capacity(lot_sig.len() + 2);
    push_script_data(&mut lot_unlock, &lot_sig);
    let item_unlock_hex = encode_hex(&lot_unlock);

    let offer_digest = bip143_sighash(
        &skeleton,
        1,
        offer_locking_script,
        MARKET_OFFER_DEPOSIT_SATS,
        sighash,
    )
    .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Failed to hash offer unlock: {e}")))?;
    let mut offer_sig = sign_ecdsa_der(listing_privkey, &offer_digest)
        .map_err(|e| err_reply(500, "SIGN_FAILED", &format!("Failed to sign offer unlock: {e}")))?;
    offer_sig.push(SELLER_SIGHASH_BYTE);
    let mut offer_unlock = Vec::with_capacity(offer_sig.len() + 2);
    push_script_data(&mut offer_unlock, &offer_sig);
    let offer_unlock_hex = encode_hex(&offer_unlock);

    Ok(json!({
        "version": MARKET_SETTLEMENT_VERSION,
        "layout": "token-v2",
        "itemUnlockingScript": item_unlock_hex,
        "offerUnlockingScript": offer_unlock_hex,
        "itemSighash": "SINGLE|ANYONECANPAY",
        "offerSighash": "SINGLE|ANYONECANPAY",
        "sellerSats": amounts.seller_sats,
        "feeSats": amounts.fee_sats,
    }))
}

fn body_beef_bytes(body: &Value, expected_txid: &str) -> Option<Vec<u8>> {
    let raw = if let Some(arr) = body.get("beef").and_then(Value::as_array) {
        let mut bytes = Vec::with_capacity(arr.len());
        for v in arr {
            let n = v.as_u64()?;
            if n > 255 {
                return None;
            }
            bytes.push(n as u8);
        }
        bytes
    } else if let Some(b64) = body.get("beef").and_then(Value::as_str) {
        BASE64.decode(b64.trim()).ok()?
    } else {
        return None;
    };
    let beef = Beef::from_bytes(&raw).ok()?;
    beef.find_tx(expected_txid)?;
    Some(raw)
}

/// Pre-consent validation for `createMarketListingAdvert`.
pub fn preflight_create_market_listing_advert(
    _services: &AppServices,
    summary: &SessionSummary,
    _origin: &str,
    body: &Value,
) -> Result<(), BridgeReply> {
    if summary.chain != "main" {
        return Err(err_reply(
            400,
            "MARKET_CHAIN_MISMATCH",
            "Market settlement is mainnet only.",
        ));
    }
    if let Some(asset_type) = body.get("assetType").and_then(Value::as_str) {
        if !is_supported_market_asset_type(asset_type) {
            return Err(err_reply(
                400,
                "UNSUPPORTED_TOKEN_FORMAT",
                "Only 1Sat items and BNT/IPT tokens can be listed on the market.",
            ));
        }
    }
    let raw_outpoint = body
        .get("outpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "outpoint is required"))?;
    let _ = parse_outpoint(raw_outpoint)?;
    let price_sats = body
        .get("priceSats")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            err_reply(
                400,
                "INVALID_MARKET_PRICE",
                "Listing price must be at least 20 satoshis",
            )
        })?;
    let _ = calculate_market_settlement(price_sats)?;
    if let Some(exp) = body.get("expiresAt").and_then(Value::as_i64) {
        if exp <= now_ms() {
            return Err(err_reply(
                400,
                "INVALID_PARAM",
                "Listing expiry must be in the future",
            ));
        }
    }
    let _ = normalize_messagebox_url(body.get("messagebox").and_then(Value::as_str))?;
    Ok(())
}

/// Execute `createMarketListingAdvert` natively through `WalletEngine::send_bsv`.
pub fn create_market_listing_advert(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    if summary.chain != "main" {
        return err_reply(
            400,
            "MARKET_CHAIN_MISMATCH",
            "Market settlement is mainnet only.",
        );
    }
    let requested_asset_type = body.get("assetType").and_then(Value::as_str);
    if let Some(asset_type) = requested_asset_type {
        if !is_supported_market_asset_type(asset_type) {
            return err_reply(
                400,
                "UNSUPPORTED_TOKEN_FORMAT",
                "Only 1Sat items and BNT/IPT tokens can be listed on the market.",
            );
        }
    }
    let (item_txid, item_vout) = match body
        .get("outpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "outpoint is required"))
        .and_then(parse_outpoint)
    {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    // Route BNT/IPT token listings to the BRC-254 token-v2 listing path.
    let dot_outpoint_probe = format!("{item_txid}.{item_vout}");
    let inferred_token = requested_asset_type.is_some_and(is_token_market_filing) || {
        let ledger = crate::bnt_native::load_effective_ledger(services, summary);
        ledger.rows.iter().any(|r| !r.spent && r.outpoint == dot_outpoint_probe && r.form == "held")
    };
    if inferred_token {
        return create_token_market_listing_advert(services, summary, deriver, body, &item_txid, item_vout);
    }
    let price_sats = match body.get("priceSats").and_then(Value::as_u64) {
        Some(p) => p,
        None => {
            return err_reply(
                400,
                "INVALID_MARKET_PRICE",
                "Listing price must be at least 20 satoshis",
            );
        }
    };
    let amounts = match calculate_market_settlement(price_sats) {
        Ok(a) => a,
        Err(reply) => return reply,
    };
    let listed_at = now_ms();
    let expires_at = body.get("expiresAt").and_then(Value::as_i64);
    if let Some(exp) = expires_at {
        if exp <= listed_at {
            return err_reply(400, "INVALID_PARAM", "Listing expiry must be in the future");
        }
    }
    let messagebox = match normalize_messagebox_url(body.get("messagebox").and_then(Value::as_str)) {
        Ok(u) => u,
        Err(reply) => return reply,
    };
    let dot_outpoint = format!("{item_txid}.{item_vout}");
    let underscore_outpoint = format!("{item_txid}_{item_vout}");

    // 1. Load held 1Sat tip and build/verify BRC-150 v2 provenance.
    let prep = services.engine.block_on(async {
        let _ = services.seed_engine_from_toolbox_if_empty(summary).await;
        crate::native_services::ensure_holding_fresh(services)
            .await
            .map_err(|e| err_reply(400, "ACCOUNT_HELD_ELSEWHERE", &e))?;
        let rows = services
            .engine
            .get_utxos_by_outpoints(&summary.account_id, summary.generation, &[dot_outpoint.clone()])
            .map_err(|e| err_reply(500, "STORAGE_ERROR", &e.to_string()))?;
        let tip_utxo = rows
            .into_iter()
            .find(|r| r.outpoint == dot_outpoint)
            .ok_or_else(|| err_reply(400, "ITEM_NOT_HELD", &format!("Item is not held in this wallet: {dot_outpoint}")))?;
        if tip_utxo.state != UtxoState::Spendable || tip_utxo.basket != "1sat" || tip_utxo.satoshis != 1 {
            return Err(err_reply(
                400,
                "ITEM_NOT_HELD",
                &format!("Item is no longer spendable or not a 1-sat ordinal: {dot_outpoint}"),
            ));
        }
        let (verdict, full_beef_bytes) = services
            .engine
            .build_brc150_provenance_beef(
                &summary.account_id,
                summary.generation,
                dot_outpoint.clone(),
                None,
                None,
            )
            .await
            .map_err(|e| err_reply(400, "ITEM_ORIGIN_UNPROVEN", &e.to_string()))?;
        match verdict {
            Brc150Verdict::Proven {
                origin_outpoint,
                path,
                name,
                ..
            } => {
                if full_beef_bytes.is_empty() {
                    return Err(err_reply(
                        400,
                        "ITEM_ORIGIN_UNPROVEN",
                        "Could not serialize BRC-150 provenance BEEF.",
                    ));
                }
                Ok((tip_utxo, origin_outpoint, path, name, full_beef_bytes))
            }
            Brc150Verdict::Unproven { reason, .. } => Err(err_reply(
                400,
                "ITEM_ORIGIN_UNPROVEN",
                &format!("A complete BRC-150 proof could not be built for this item: {reason}"),
            )),
        }
    });
    let (tip_utxo, origin_dot, path_dots, proven_name, prov_beef_bytes) = match prep {
        Ok(v) => v,
        Err(reply) => return reply,
    };

    let origin_underscore = origin_dot.replace('.', "_").to_ascii_lowercase();
    let path_underscores: Vec<String> = path_dots
        .iter()
        .map(|p| p.replace('.', "_").to_ascii_lowercase())
        .collect();
    let provenance = json!({
        "v": MARKET_PROVENANCE_VERSION,
        "origin": origin_underscore,
        "tip": underscore_outpoint,
        "path": path_underscores,
        "beefB64": BASE64.encode(&prov_beef_bytes),
    });
    let (provenance_hash, provenance_size) = match hash_market_provenance(&provenance) {
        Ok(v) => v,
        Err(e) => return err_reply(400, "ITEM_ORIGIN_UNPROVEN", &format!("Invalid provenance JSON: {e}")),
    };
    if provenance_size > MARKET_MAX_PROVENANCE_JSON_BYTES {
        return err_reply(
            400,
            "ITEM_PROVENANCE_TOO_LARGE",
            "This item's BRC-150 proof is too large for the market overlay.",
        );
    }

    // 2. Plan fresh BRC-29 seller listing key + payout address (never the identity key).
    let rnd1 = SecretKeyBytes::random();
    let rnd2 = SecretKeyBytes::random();
    let listing_prefix = BASE64.encode(&rnd1.as_bytes()[..12]);
    let listing_suffix = BASE64.encode(&rnd1.as_bytes()[12..24]);
    let payout_suffix = BASE64.encode(&rnd2.as_bytes()[12..24]);
    let listing_key_id = format!("{listing_prefix} {listing_suffix}");
    let payout_key_id = format!("{listing_prefix} {payout_suffix}");
    let listing_privkey = match deriver.derive_private_key(BRC29_PROTOCOL, &listing_key_id, Counterparty::SelfParty) {
        Ok(k) => k,
        Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Listing key derivation failed: {e}")),
    };
    let listing_pub = match listing_privkey.public_key_compressed() {
        Ok(p) => p,
        Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Listing pubkey failed: {e}")),
    };
    let listing_key_hex = encode_hex(&listing_pub);
    let item_locking_script = p2pkh_locking_script_from_pubkey(&listing_pub);
    let payout_pub = match deriver.derive_public_key(BRC29_PROTOCOL, &payout_key_id, Counterparty::SelfParty, true) {
        Ok(p) => p,
        Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Payout key derivation failed: {e}")),
    };
    let pay_to = p2pkh_address_from_pubkey(&payout_pub, false);
    let nonce = encode_hex(&rnd2.as_bytes()[..16]);
    let fee_pay_to = match derive_market_fee_address(MARKET_FEE_IDENTITY_KEY, &nonce) {
        Ok(addr) => addr,
        Err(reply) => return reply,
    };

    let fields = MarketOfferFields {
        magic: MARKET_OFFER_MAGIC.to_string(),
        version: MARKET_OFFER_VERSION,
        item_vout: MARKET_ITEM_VOUT,
        seller_identity_key: summary.identity_key.to_ascii_lowercase(),
        listing_key: Some(listing_key_hex.clone()),
        pay_to: pay_to.clone(),
        gross_price_sats: price_sats,
        fee_identity_key: MARKET_FEE_IDENTITY_KEY.to_string(),
        fee_pay_to: fee_pay_to.clone(),
        fee_basis_points: MARKET_FEE_BASIS_POINTS,
        exact_fee_sats: amounts.fee_sats,
        provenance_hash: provenance_hash.clone(),
        provenance_size: provenance_size as u64,
        provenance_version: MARKET_PROVENANCE_VERSION,
        expires_at,
        nonce: nonce.clone(),
        deposit_sats: MARKET_OFFER_DEPOSIT_SATS,
        messagebox: messagebox.clone(),
    };
    let offer_locking_script_hex = match encode_market_offer(&fields, deriver) {
        Ok(hex) => hex,
        Err(reply) => return reply,
    };
    let offer_locking_script = match decode_hex(&offer_locking_script_hex) {
        Ok(b) => b,
        Err(_) => return err_reply(500, "ENCODE_FAILED", "Failed to decode offer locking script"),
    };

    let item_name = proven_name
        .or_else(|| {
            tip_utxo
                .derivation_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.get("name").and_then(Value::as_str).map(ToString::to_string))
        })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Collectable".to_string());

    let seller_keys_json = json!({
        "listing": {
            "derivationPrefix": listing_prefix,
            "derivationSuffix": listing_suffix,
            "senderIdentityKey": summary.identity_key.to_ascii_lowercase(),
        },
        "payout": {
            "derivationPrefix": listing_prefix,
            "derivationSuffix": payout_suffix,
            "senderIdentityKey": summary.identity_key.to_ascii_lowercase(),
        },
    });
    let item_deriv_json = json!({
        "type": "brc29",
        "derivationPrefix": listing_prefix,
        "derivationSuffix": listing_suffix,
        "origin": origin_underscore,
        "name": item_name,
        "tags": ["ordinal", "market-held", format!("origin:{origin_dot}")],
        "provenance": provenance,
    })
    .to_string();
    let offer_deriv_json = json!({
        "type": "brc29",
        "derivationPrefix": listing_prefix,
        "derivationSuffix": listing_suffix,
        "tags": ["brc48", format!("nonce:{nonce}"), format!("origin:{origin_dot}")],
        "fields": fields,
        "sellerKeys": seller_keys_json,
    })
    .to_string();

    // 3. Build, sign, commit, and broadcast the listing transaction (vin 0 = item, vout 0 = held item, vout 1 = BRC-48 offer).
    let sent = services.engine.block_on(async {
        services
            .engine
            .send_bsv(
                SendBsvRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    outputs: vec![
                        SendOutputSpec {
                            locking_script: item_locking_script.clone(),
                            satoshis: 1,
                        },
                        SendOutputSpec {
                            locking_script: offer_locking_script.clone(),
                            satoshis: MARKET_OFFER_DEPOSIT_SATS,
                        },
                    ],
                    description: "Create 1Sat market offer".to_string(),
                    counterparty: None,
                    app_origin: Some("https://market.handcash.io".into()),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    extra_inputs: vec![tip_utxo],
                    extra_new_outputs: vec![
                        NewOutputSpec {
                            vout: MARKET_ITEM_VOUT,
                            satoshis: 1,
                            basket: "1sat".to_string(),
                            is_change: false,
                            derivation_json: Some(item_deriv_json),
                            script_bytes: Some(item_locking_script.clone()),
                        },
                        NewOutputSpec {
                            vout: MARKET_OFFER_VOUT,
                            satoshis: MARKET_OFFER_DEPOSIT_SATS,
                            basket: "market-offers".to_string(),
                            is_change: false,
                            derivation_json: Some(offer_deriv_json),
                            script_bytes: Some(offer_locking_script.clone()),
                        },
                    ],
                    tx_type: Some("market-list".to_string()),
                    mark_items_dirty: true,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    });
    let sent = match sent {
        Ok(s) => s,
        Err(err) => {
            let code = if err.to_ascii_lowercase().contains("insufficient") {
                "INSUFFICIENT_FUNDS"
            } else {
                "MARKET_LISTING_FAILED"
            };
            return err_reply(400, code, &err);
        }
    };

    // Pre-sign settlement unlocks ONLY after an accepted (non-rejected) broadcast verdict.
    if let Err(reply) = ensure_listing_broadcast_accepted(sent.broadcast_verdict.as_ref(), "Market listing") {
        return reply;
    }

    // 4. Pre-sign list-time settlement unlocks (ordinal-v2, SINGLE|ANYONECANPAY).
    let settlement_unlocks = match build_market_settlement_unlocks(
        &sent.txid,
        &item_locking_script,
        &offer_locking_script,
        &pay_to,
        price_sats,
        &fee_pay_to,
        &listing_privkey,
    ) {
        Ok(u) => u,
        Err(reply) => return reply,
    };

    // 5. Merge provenance BEEF into listing AtomicBEEF so overlay & buyers have full parent chain.
    // Fill any still-missing ancestors of unproven inputs as BRC-96 txid-only stubs so
    // BRC-CLOUD marketOverlay (`Beef.verifyValid(true)`) accepts listings even when a funding
    // or item parent was hydrated as raw tx without a BUMP yet, then prune to BRC-95 AtomicBEEF.
    let advert_beef: Vec<u8> = Beef::from_bytes(&sent.atomic_beef)
        .ok()
        .and_then(|mut merged| {
            if let Ok(prov_b) = Beef::from_bytes(&prov_beef_bytes) {
                merged.merge_beef(prov_b);
            }
            merged.fill_missing_inputs_as_txid_only(&sent.txid);
            merged.to_atomic_bytes(&sent.txid).ok()
        })
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| sent.atomic_beef.clone());

    let listed_outpoint = format!("{}_{MARKET_ITEM_VOUT}", sent.txid);
    let offer_outpoint = format!("{}_{MARKET_OFFER_VOUT}", sent.txid);
    let advert_beef_b64 = BASE64.encode(&advert_beef);
    mutate_market_auths(services, summary, |auths| {
        auths.insert(
            listed_outpoint.clone(),
            LocalMarketListingAuth {
                outpoint: listed_outpoint.clone(),
                offer_outpoint: offer_outpoint.clone(),
                nonce: nonce.clone(),
                seller: summary.identity_key.to_ascii_lowercase(),
                origin: origin_underscore.clone(),
                price_sats,
                state: "active".into(),
                txid: sent.txid.clone(),
                updated_at: listed_at,
                asset_type: "ordinal".into(),
                asset_id: None,
                token_amount: None,
                provenance_hash: provenance_hash.clone(),
                pay_to: pay_to.clone(),
                item_name: item_name.clone(),
                listing_beef_b64: Some(advert_beef_b64.clone()),
                seller_keys: Some(seller_keys_json.clone()),
                settled_txid: None,
                publish: None,
            },
        );
    });

    services.record_app_activity(
        summary,
        json!({
            "id": format!("market-list:{}", sent.txid),
            "kind": "action",
            "method": "market-list",
            "origin": "wallet",
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "note": format!("Listed {item_name} for {price_sats} sats"),
            "item": {
                "name": item_name,
                "origin": origin_underscore,
                "outpoint": format!("{}.0", sent.txid),
            },
            "at": listed_at,
        }),
    );
    services.notify_snapshot_changed();

    let advert = json!({
        "outpoint": listed_outpoint,
        "offerOutpoint": offer_outpoint,
        "offerLockingScript": offer_locking_script_hex,
        "assetType": "ordinal",
        "seller": fields.seller_identity_key,
        "payTo": fields.pay_to,
        "priceSats": fields.gross_price_sats,
        "feeIdentityKey": fields.fee_identity_key,
        "feePayTo": fields.fee_pay_to,
        "feeBasisPoints": fields.fee_basis_points,
        "exactFeeSats": fields.exact_fee_sats,
        "depositSats": fields.deposit_sats,
        "messagebox": fields.messagebox,
        "origin": origin_underscore,
        "provenanceHash": fields.provenance_hash,
        "provenanceSize": fields.provenance_size,
        "provenanceVersion": fields.provenance_version,
        "listedAt": listed_at,
        "expiresAt": fields.expires_at,
        "nonce": fields.nonce,
        "listingBeefB64": BASE64.encode(&advert_beef),
        "settlementUnlocks": settlement_unlocks,
    });

    json_reply(
        200,
        json!({
            "listing": advert,
            "provenance": provenance,
            "txid": sent.txid,
            "beef": advert_beef,
            "token": {
                "outpoint": offer_outpoint,
                "outputIndex": MARKET_OFFER_VOUT,
                "satoshis": MARKET_OFFER_DEPOSIT_SATS,
                "lockingScript": offer_locking_script_hex,
                "fields": fields,
            },
        }),
    )
}

/// BRC-254 `token-v2` listing creation for BNT (`bntft`/`bntnft`) and IPT (`iptft`/`iptnft`).
fn create_token_market_listing_advert(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    item_txid: &str,
    item_vout: u32,
) -> BridgeReply {
    let price_sats = match body.get("priceSats").and_then(Value::as_u64) {
        Some(p) => p,
        None => {
            return err_reply(
                400,
                "INVALID_MARKET_PRICE",
                "Listing price must be at least 20 satoshis",
            );
        }
    };
    let amounts = match calculate_market_settlement(price_sats) {
        Ok(a) => a,
        Err(reply) => return reply,
    };
    let listed_at = now_ms();
    let expires_at = body.get("expiresAt").and_then(Value::as_i64);
    if let Some(exp) = expires_at {
        if exp <= listed_at {
            return err_reply(400, "INVALID_PARAM", "Listing expiry must be in the future");
        }
    }
    let messagebox = match normalize_messagebox_url(body.get("messagebox").and_then(Value::as_str)) {
        Ok(u) => u,
        Err(reply) => return reply,
    };

    let dot_outpoint = format!("{item_txid}.{item_vout}");
    let ledger = crate::bnt_native::load_effective_ledger(services, summary);
    let Some(lot_row) = ledger
        .rows
        .iter()
        .find(|r| !r.spent && r.outpoint == dot_outpoint && matches!(r.form.as_str(), "held" | "deploy") && r.amount > 0)
        .cloned()
    else {
        return err_reply(
            400,
            "ITEM_NOT_HELD",
            &format!("Token lot is not held or already spent: {dot_outpoint}"),
        );
    };
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| crate::bnt_native::deploy_matches_asset_id(d, &lot_row.asset_id))
        .cloned()
    else {
        return err_reply(400, "ITEM_ORIGIN_UNPROVEN", "Token deploy metadata is missing");
    };
    let filing = crate::bnt_native::bnt_basket(deploy.fields.kind, deploy.fields.mode);
    if let Some(req_at) = body.get("assetType").and_then(Value::as_str) {
        if req_at != filing {
            return err_reply(
                400,
                "INVALID_PARAM",
                &format!("assetType {req_at} does not match token filing {filing}"),
            );
        }
    }
    let listed_amount: u64 = body
        .get("amount")
        .and_then(|v| v.as_str().and_then(|s| s.parse::<u64>().ok()).or_else(|| v.as_u64()))
        .unwrap_or(lot_row.amount);
    if listed_amount == 0 || listed_amount > lot_row.amount {
        return err_reply(400, "INVALID_PARAM", "Listed token amount must be between 1 and held lot amount");
    }
    if deploy.fields.kind == crate::bnt_native::BntKind::Item && listed_amount != 1 {
        return err_reply(400, "INVALID_PARAM", "NFT item listing amount must be 1");
    }
    let change_amount = lot_row.amount.saturating_sub(listed_amount);

    // Build fresh holder key for listed lot, fresh BRC-29 listing key for offer token, and payout address.
    let (lot_prefix, lot_suffix) =
        crate::bnt_native::fresh_derivation(&format!("market-lot:{}", deploy.asset_id));
    let lot_holder_privkey = match crate::bnt_native::derive_holder_privkey(
        deriver,
        deploy.fields.mode,
        &lot_prefix,
        &lot_suffix,
    ) {
        Ok(k) => k,
        Err(r) => return r.to_reply(),
    };
    let lot_holder_pub = match lot_holder_privkey.public_key_compressed() {
        Ok(p) => p,
        Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Lot pubkey failed: {e}")),
    };
    let script_asset_id = match crate::bnt_native::bnt_asset_id(&deploy.txid, deploy.vout as u8) {
        Ok(id) => id,
        Err(r) => return r.to_reply(),
    };
    let lot_locking_script = match crate::bnt_native::bnt_held_lock(
        &script_asset_id,
        listed_amount,
        &deploy.fields,
        &lot_holder_pub,
    ) {
        Ok(s) => s,
        Err(r) => return r.to_reply(),
    };

    let rnd1 = SecretKeyBytes::random();
    let rnd2 = SecretKeyBytes::random();
    let listing_prefix = BASE64.encode(&rnd1.as_bytes()[..12]);
    let listing_suffix = BASE64.encode(&rnd1.as_bytes()[12..24]);
    let payout_suffix = BASE64.encode(&rnd2.as_bytes()[12..24]);
    let listing_key_id = format!("{listing_prefix} {listing_suffix}");
    let payout_key_id = format!("{listing_prefix} {payout_suffix}");
    let listing_privkey = match deriver.derive_private_key(BRC29_PROTOCOL, &listing_key_id, Counterparty::SelfParty) {
        Ok(k) => k,
        Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Listing key derivation failed: {e}")),
    };
    let listing_pub = match listing_privkey.public_key_compressed() {
        Ok(p) => p,
        Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Listing pubkey failed: {e}")),
    };
    let listing_key_hex = encode_hex(&listing_pub);
    let payout_pub = match deriver.derive_public_key(BRC29_PROTOCOL, &payout_key_id, Counterparty::SelfParty, true) {
        Ok(p) => p,
        Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Payout key derivation failed: {e}")),
    };
    let pay_to = p2pkh_address_from_pubkey(&payout_pub, false);
    let nonce = encode_hex(&rnd2.as_bytes()[..16]);

    // Build BRC-254 listing proof (v: 255 for open BNT, v: 253 for countersigned IPT).
    let provenance = if deploy.fields.mode == crate::bnt_native::BntMode::Open {
        json!({
            "v": 255,
            "assetId": deploy.asset_id,
            "kind": deploy.fields.kind.as_str(),
            "amt": listed_amount.to_string(),
            "package": {
                "deployTxid": deploy.txid,
                "deployVout": deploy.vout,
                "sourceOutpoint": dot_outpoint,
            },
        })
    } else {
        json!({
            "v": 253,
            "assetId": deploy.asset_id,
            "kind": deploy.fields.kind.as_str(),
            "amt": listed_amount.to_string(),
        })
    };
    let (provenance_hash, provenance_size) = match hash_market_provenance(&provenance) {
        Ok(v) => v,
        Err(e) => return err_reply(400, "ITEM_ORIGIN_UNPROVEN", &format!("Invalid token proof JSON: {e}")),
    };
    let fee_pay_to = match derive_market_fee_address(MARKET_FEE_IDENTITY_KEY, &nonce) {
        Ok(addr) => addr,
        Err(reply) => return reply,
    };

    let fields = MarketOfferFields {
        magic: MARKET_OFFER_MAGIC.to_string(),
        version: MARKET_OFFER_VERSION,
        item_vout: MARKET_ITEM_VOUT,
        seller_identity_key: summary.identity_key.to_ascii_lowercase(),
        listing_key: Some(listing_key_hex.clone()),
        pay_to: pay_to.clone(),
        gross_price_sats: price_sats,
        fee_identity_key: MARKET_FEE_IDENTITY_KEY.to_string(),
        fee_pay_to: fee_pay_to.clone(),
        fee_basis_points: MARKET_FEE_BASIS_POINTS,
        exact_fee_sats: amounts.fee_sats,
        provenance_hash: provenance_hash.clone(),
        provenance_size: provenance_size as u64,
        provenance_version: MARKET_PROVENANCE_VERSION,
        expires_at,
        nonce: nonce.clone(),
        deposit_sats: MARKET_OFFER_DEPOSIT_SATS,
        messagebox: messagebox.clone(),
    };
    let offer_locking_script_hex = match encode_market_offer(&fields, deriver) {
        Ok(hex) => hex,
        Err(reply) => return reply,
    };
    let offer_locking_script = match decode_hex(&offer_locking_script_hex) {
        Ok(b) => b,
        Err(_) => return err_reply(500, "ENCODE_FAILED", "Failed to decode offer locking script"),
    };

    let item_name = deploy
        .fields
        .name
        .clone()
        .or_else(|| deploy.fields.sym.clone())
        .unwrap_or_else(|| format!("{filing} {}", &deploy.asset_id[..8.min(deploy.asset_id.len())]));
    let seller_keys_json = json!({
        "lotHolder": {
            "derivationPrefix": lot_prefix,
            "derivationSuffix": lot_suffix,
            "mode": deploy.fields.mode.as_str(),
        },
        "listing": {
            "derivationPrefix": listing_prefix,
            "derivationSuffix": listing_suffix,
            "senderIdentityKey": summary.identity_key.to_ascii_lowercase(),
        },
        "payout": {
            "derivationPrefix": listing_prefix,
            "derivationSuffix": payout_suffix,
            "senderIdentityKey": summary.identity_key.to_ascii_lowercase(),
        },
    });

    let mut outputs = vec![
        SendOutputSpec {
            locking_script: lot_locking_script.clone(),
            satoshis: 1,
        },
        SendOutputSpec {
            locking_script: offer_locking_script.clone(),
            satoshis: MARKET_OFFER_DEPOSIT_SATS,
        },
    ];
    let mut extra_new_outputs = vec![
        NewOutputSpec {
            vout: MARKET_ITEM_VOUT,
            satoshis: 1,
            basket: filing.to_string(),
            is_change: false,
            derivation_json: Some(crate::bnt_native::bnt_utxo_derivation_json(
                Some(&deploy.asset_id),
                &deploy.fields,
                "held",
                listed_amount,
                &lot_prefix,
                &lot_suffix,
                &summary.identity_key,
                "Listed token lot",
            )),
            script_bytes: Some(lot_locking_script.clone()),
        },
        NewOutputSpec {
            vout: MARKET_OFFER_VOUT,
            satoshis: MARKET_OFFER_DEPOSIT_SATS,
            basket: "market-offers".to_string(),
            is_change: false,
            derivation_json: Some(
                json!({
                    "type": "brc29",
                    "derivationPrefix": listing_prefix,
                    "derivationSuffix": listing_suffix,
                    "tags": ["brc48", format!("nonce:{nonce}"), format!("{filing}:{}", deploy.asset_id)],
                    "fields": fields,
                    "sellerKeys": seller_keys_json,
                })
                .to_string(),
            ),
            script_bytes: Some(offer_locking_script.clone()),
        },
    ];

    let mut token_change_row: Option<(String, String, Vec<u8>)> = None;
    if change_amount > 0 {
        let (chg_prefix, chg_suffix) =
            crate::bnt_native::fresh_derivation(&format!("market-lot-chg:{}", deploy.asset_id));
        let chg_pub = match crate::bnt_native::derive_holder_pub(
            deriver,
            deploy.fields.mode,
            &chg_prefix,
            &chg_suffix,
            None,
        ) {
            Ok(p) => p,
            Err(r) => return r.to_reply(),
        };
        let chg_script = match crate::bnt_native::bnt_held_lock(
            &script_asset_id,
            change_amount,
            &deploy.fields,
            &chg_pub,
        ) {
            Ok(s) => s,
            Err(r) => return r.to_reply(),
        };
        outputs.push(SendOutputSpec {
            locking_script: chg_script.clone(),
            satoshis: 1,
        });
        extra_new_outputs.push(NewOutputSpec {
            vout: 2,
            satoshis: 1,
            basket: filing.to_string(),
            is_change: false,
            derivation_json: Some(crate::bnt_native::bnt_utxo_derivation_json(
                Some(&deploy.asset_id),
                &deploy.fields,
                "held",
                change_amount,
                &chg_prefix,
                &chg_suffix,
                &summary.identity_key,
                "Token listing change",
            )),
            script_bytes: Some(chg_script.clone()),
        });
        token_change_row = Some((chg_prefix, chg_suffix, chg_script));
    }

    // Spend the seller's real held BNT/IPT UTXO (never conjure an unbacked output).
    let lot_row_privkey = match crate::bnt_native::derive_holder_privkey_for_row(
        deriver,
        deploy.fields.mode,
        &lot_row,
        &ledger.row_senders,
        &summary.identity_key,
    ) {
        Ok(k) => k,
        Err(r) => return r.to_reply(),
    };
    let lot_input_auth = if deploy.fields.mode == crate::bnt_native::BntMode::Open {
        CustomInputAuth::ChecksigAllForkid(lot_row_privkey)
    } else {
        match crate::bnt_native::resolve_local_ipt_spend_auth(services, summary, deriver, &deploy, body) {
            Ok(Some(crate::bnt_native::ResolvedIptAuth::LocalSingletonIssuer(ik))) => {
                CustomInputAuth::CountersignedIpt {
                    holder_key: lot_row_privkey,
                    issuer_keys: vec![ik],
                    is_multisig: false,
                }
            }
            Ok(Some(crate::bnt_native::ResolvedIptAuth::ReleaseSecret(secret))) => {
                CustomInputAuth::IptReleaseSecret {
                    holder_key: lot_row_privkey,
                    release_secret: secret,
                }
            }
            Ok(Some(crate::bnt_native::ResolvedIptAuth::ReleaseKeys(keys))) => {
                CustomInputAuth::IptReleaseKeys {
                    holder_key: lot_row_privkey,
                    release_keys: keys,
                }
            }
            Ok(None) => {
                return err_reply(
                    400,
                    "IPT_COSIGN_REQUIRED",
                    "Listing a countersigned IPT held by a non-issuer requires issuer countersignature or a verified mined beacon release.",
                );
            }
            Err(r) => return r.to_reply(),
        }
    };
    let custom_inputs = vec![CustomTxInput {
        txid: lot_row.txid.clone(),
        vout: lot_row.vout,
        satoshis: lot_row.satoshis.max(1),
        auth: lot_input_auth,
        source_beef: None,
    }];

    let sent = services.engine.runtime_handle().block_on(async {
        let _ = services.seed_engine_from_toolbox_if_empty(summary).await;
        crate::native_services::ensure_holding_fresh(services)
            .await
            .map_err(|e| e.to_string())?;
        services
            .engine
            .execute_custom_inputs_tx(
                ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs,
                    outputs,
                    new_outputs: extra_new_outputs,
                    description: format!("List {listed_amount} {item_name} ({filing})"),
                    tx_type: "market-list".to_string(),
                    app_origin: Some("https://market.handcash.io".into()),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    });
    let sent = match sent {
        Ok(s) => s,
        Err(err) => {
            let code = if err.to_ascii_lowercase().contains("insufficient") {
                "INSUFFICIENT_FUNDS"
            } else {
                "MARKET_LISTING_FAILED"
            };
            return err_reply(400, code, &err);
        }
    };

    // Pre-sign settlement unlocks and mutate the BNT/IPT ledger ONLY after an accepted broadcast verdict.
    if let Err(reply) = ensure_listing_broadcast_accepted(sent.broadcast_verdict.as_ref(), "Market token listing") {
        return reply;
    }

    let settlement_unlocks = match build_token_market_settlement_unlocks(
        &sent.txid,
        &lot_locking_script,
        &offer_locking_script,
        &pay_to,
        price_sats,
        &fee_pay_to,
        &lot_holder_privkey,
        &listing_privkey,
    ) {
        Ok(u) => u,
        Err(reply) => return reply,
    };

    // Update durable BNT/IPT ledger: mark old lot spent, add listed lot (vout 0) and optional change (vout 2).
    let mut updated_ledger = crate::bnt_native::load_ledger(services, summary);
    for row in &mut updated_ledger.rows {
        if row.outpoint == dot_outpoint {
            row.spent = true;
        }
    }
    updated_ledger.rows.push(crate::bnt_native::StoredBntRow {
        outpoint: format!("{}.{MARKET_ITEM_VOUT}", sent.txid),
        txid: sent.txid.clone(),
        vout: MARKET_ITEM_VOUT,
        satoshis: 1,
        asset_id: deploy.asset_id.clone(),
        basket: filing.to_string(),
        form: "held".into(),
        amount: listed_amount,
        authority: false,
        issued: None,
        locking_script_hex: encode_hex(&lot_locking_script),
        derivation_prefix: lot_prefix,
        derivation_suffix: lot_suffix,
        spent: false,
    });
    if let Some((chg_prefix, chg_suffix, chg_script)) = token_change_row {
        updated_ledger.rows.push(crate::bnt_native::StoredBntRow {
            outpoint: format!("{}.2", sent.txid),
            txid: sent.txid.clone(),
            vout: 2,
            satoshis: 1,
            asset_id: deploy.asset_id.clone(),
            basket: filing.to_string(),
            form: "held".into(),
            amount: change_amount,
            authority: false,
            issued: None,
            locking_script_hex: encode_hex(&chg_script),
            derivation_prefix: chg_prefix,
            derivation_suffix: chg_suffix,
            spent: false,
        });
    }
    crate::bnt_native::save_ledger(services, summary, &updated_ledger);

    let listed_outpoint = format!("{}_{MARKET_ITEM_VOUT}", sent.txid);
    let offer_outpoint = format!("{}_{MARKET_OFFER_VOUT}", sent.txid);
    let advert_beef_b64 = BASE64.encode(&sent.atomic_beef);
    mutate_market_auths(services, summary, |auths| {
        auths.insert(
            listed_outpoint.clone(),
            LocalMarketListingAuth {
                outpoint: listed_outpoint.clone(),
                offer_outpoint: offer_outpoint.clone(),
                nonce: nonce.clone(),
                seller: summary.identity_key.to_ascii_lowercase(),
                origin: deploy.asset_id.clone(),
                price_sats,
                state: "active".into(),
                txid: sent.txid.clone(),
                updated_at: listed_at,
                asset_type: filing.to_string(),
                asset_id: Some(deploy.asset_id.clone()),
                token_amount: Some(listed_amount),
                provenance_hash: provenance_hash.clone(),
                pay_to: pay_to.clone(),
                item_name: item_name.clone(),
                listing_beef_b64: Some(advert_beef_b64.clone()),
                seller_keys: Some(seller_keys_json.clone()),
                settled_txid: None,
                publish: None,
            },
        );
    });

    services.record_app_activity(
        summary,
        json!({
            "id": format!("market-list:{}", sent.txid),
            "kind": "action",
            "method": "market-list",
            "origin": "wallet",
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "note": format!("Listed {listed_amount} {item_name} for {price_sats} sats"),
            "at": listed_at,
        }),
    );
    services.notify_snapshot_changed();

    let advert = json!({
        "outpoint": listed_outpoint,
        "offerOutpoint": offer_outpoint,
        "offerLockingScript": offer_locking_script_hex,
        "assetType": filing,
        "assetId": deploy.asset_id,
        "amount": listed_amount.to_string(),
        "seller": fields.seller_identity_key,
        "payTo": fields.pay_to,
        "priceSats": fields.gross_price_sats,
        "feeIdentityKey": fields.fee_identity_key,
        "feePayTo": fields.fee_pay_to,
        "feeBasisPoints": fields.fee_basis_points,
        "exactFeeSats": fields.exact_fee_sats,
        "depositSats": fields.deposit_sats,
        "messagebox": fields.messagebox,
        "origin": deploy.asset_id,
        "provenanceHash": fields.provenance_hash,
        "provenanceSize": fields.provenance_size,
        "provenanceVersion": fields.provenance_version,
        "listedAt": listed_at,
        "expiresAt": fields.expires_at,
        "nonce": fields.nonce,
        "listingBeefB64": advert_beef_b64,
        "settlementUnlocks": settlement_unlocks,
    });

    json_reply(
        200,
        json!({
            "listing": advert,
            "provenance": provenance,
            "txid": sent.txid,
            "beef": sent.atomic_beef,
            "token": {
                "outpoint": offer_outpoint,
                "outputIndex": MARKET_OFFER_VOUT,
                "satoshis": MARKET_OFFER_DEPOSIT_SATS,
                "lockingScript": offer_locking_script_hex,
                "fields": fields,
            },
        }),
    )
}

/// Pre-consent validation for `createCancelMarketListingAdvert`.
pub fn preflight_create_cancel_market_listing_advert(
    services: &AppServices,
    summary: &SessionSummary,
    _origin: &str,
    body: &Value,
) -> Result<(), BridgeReply> {
    if summary.chain != "main" {
        return Err(err_reply(
            400,
            "MARKET_CHAIN_MISMATCH",
            "Market settlement is mainnet only.",
        ));
    }
    let raw_outpoint = body
        .get("outpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "outpoint is required"))?;
    let (txid, vout) = parse_outpoint(raw_outpoint)?;
    let norm_op = format!("{txid}_{vout}");
    let auths = load_market_auths(services, summary);
    let Some(auth) = auths.get(&norm_op) else {
        return Err(err_reply(
            400,
            "LISTING_NOT_FOUND",
            "No local market listing authorization found for this outpoint.",
        ));
    };
    if let Some(nonce) = body.get("nonce").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if !auth.nonce.eq_ignore_ascii_case(nonce) {
            return Err(err_reply(
                400,
                "LISTING_NONCE_MISMATCH",
                "Listing nonce does not match local authorization.",
            ));
        }
    }
    if !auth.seller.eq_ignore_ascii_case(&summary.identity_key) {
        return Err(err_reply(
            403,
            "MARKET_SELLER_MISMATCH",
            "Only the seller who created this listing can cancel it.",
        ));
    }
    if !matches!(auth.state.as_str(), "active" | "reserved" | "publish_failed") {
        return Err(err_reply(
            400,
            "LISTING_NOT_CANCELLABLE",
            &format!("Listing is already in state '{}' and cannot be cancelled.", auth.state),
        ));
    }
    Ok(())
}

/// Execute `createCancelMarketListingAdvert` natively through `WalletEngine::cancel_market_listing`.
pub fn create_cancel_market_listing_advert(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    if summary.chain != "main" {
        return err_reply(
            400,
            "MARKET_CHAIN_MISMATCH",
            "Market settlement is mainnet only.",
        );
    }
    let (item_txid, item_vout) = match body
        .get("outpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "outpoint is required"))
        .and_then(parse_outpoint)
    {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let norm_op = format!("{item_txid}_{item_vout}");
    let auths = load_market_auths(services, summary);
    let Some(auth) = auths.get(&norm_op).cloned() else {
        return err_reply(
            400,
            "LISTING_NOT_FOUND",
            "No local market listing authorization found for this outpoint.",
        );
    };
    if let Some(nonce) = body.get("nonce").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if !auth.nonce.eq_ignore_ascii_case(nonce) {
            return err_reply(
                400,
                "LISTING_NONCE_MISMATCH",
                "Listing nonce does not match local authorization.",
            );
        }
    }
    if !auth.seller.eq_ignore_ascii_case(&summary.identity_key) {
        return err_reply(
            403,
            "MARKET_SELLER_MISMATCH",
            "Only the seller who created this listing can cancel it.",
        );
    }
    if !matches!(auth.state.as_str(), "active" | "reserved" | "publish_failed") {
        return err_reply(
            400,
            "LISTING_NOT_CANCELLABLE",
            &format!("Listing is already in state '{}' and cannot be cancelled.", auth.state),
        );
    }
    let (offer_txid, offer_vout) = match parse_outpoint(&auth.offer_outpoint) {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let listing_beef = auth
        .listing_beef_b64
        .as_deref()
        .and_then(|b64| BASE64.decode(b64.trim()).ok())
        .or_else(|| body_beef_bytes(body, &item_txid))
        .or_else(|| {
            services
                .engine
                .get_tx_source_bytes(&summary.account_id, summary.generation, &item_txid)
                .ok()
                .flatten()
                .and_then(|(kind, bytes)| {
                    if kind == "beef" {
                        Some(bytes)
                    } else {
                        let mut b = Beef::default();
                        b.merge_raw_tx(&bytes).ok()?;
                        b.to_bytes().ok()
                    }
                })
        });
    let Some(listing_beef) = listing_beef else {
        return err_reply(
            400,
            "MISSING_LISTING_BEEF",
            "Listing BEEF is unavailable for cancellation.",
        );
    };

    // Derive seller listing key (for offer token) and item/lot signing key.
    let Some(seller_keys) = auth.seller_keys.as_ref() else {
        return err_reply(
            400,
            "MISSING_SELLER_KEYS",
            "Listing seller keys are unavailable for cancellation.",
        );
    };
    let list_prefix = seller_keys
        .get("listing")
        .and_then(|l| l.get("derivationPrefix"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let list_suffix = seller_keys
        .get("listing")
        .and_then(|l| l.get("derivationSuffix"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if list_prefix.is_empty() || list_suffix.is_empty() {
        return err_reply(400, "MISSING_SELLER_KEYS", "Listing key derivation metadata is incomplete.");
    }
    let offer_signing_key = match deriver.derive_private_key(
        BRC29_PROTOCOL,
        &format!("{list_prefix} {list_suffix}"),
        Counterparty::SelfParty,
    ) {
        Ok(k) => k,
        Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Offer key derivation failed: {e}")),
    };

    let is_token = is_token_market_filing(&auth.asset_type);
    let (item_signing_key, return_locking_script, return_output_spec, returned_token_meta) = if is_token {
        let lot_prefix = seller_keys
            .get("lotHolder")
            .and_then(|l| l.get("derivationPrefix"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let lot_suffix = seller_keys
            .get("lotHolder")
            .and_then(|l| l.get("derivationSuffix"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let mode = if auth.asset_type.starts_with("ipt") {
            crate::bnt_native::BntMode::Countersign
        } else {
            crate::bnt_native::BntMode::Open
        };
        let kind = if auth.asset_type.ends_with("nft") {
            crate::bnt_native::BntKind::Item
        } else {
            crate::bnt_native::BntKind::Token
        };
        let lot_sk = match crate::bnt_native::derive_holder_privkey(deriver, mode, lot_prefix, lot_suffix) {
            Ok(k) => k,
            Err(r) => return r.to_reply(),
        };
        let asset_id = auth.asset_id.clone().unwrap_or_else(|| auth.origin.clone());
        let amount = auth.token_amount.unwrap_or(1);
        let ledger = crate::bnt_native::load_effective_ledger(services, summary);
        let cancel_found_deploy = ledger
            .deploys
            .iter()
            .find(|d| crate::bnt_native::deploy_matches_asset_id(d, &asset_id))
            .cloned();
        let cancel_script_aid = cancel_found_deploy
            .as_ref()
            .and_then(|d| crate::bnt_native::bnt_asset_id(&d.txid, d.vout as u8).ok())
            .unwrap_or_else(|| asset_id.clone());
        let deploy_fields = cancel_found_deploy
            .map(|d| d.fields)
            .unwrap_or_else(|| crate::bnt_native::BntDeployFields {
                mode,
                kind,
                iss: vec![summary.identity_key.clone()],
                m: 1,
                bcn: None,
                rel: None,
                relk: None,
                k: None,
                sil: None,
                auth: false,
                max: None,
                size: None,
                sym: None,
                name: Some(auth.item_name.clone()),
                dec: None,
                icon: None,
                ctype: None,
                c: None,
                csha: None,
                clen: None,
                col: None,
                hdl: None,
            });
        let (ret_prefix, ret_suffix) = crate::bnt_native::fresh_derivation(&format!("market-cancel:{asset_id}"));
        let ret_pub = match crate::bnt_native::derive_holder_pub(deriver, mode, &ret_prefix, &ret_suffix, None) {
            Ok(p) => p,
            Err(r) => return r.to_reply(),
        };
        let ret_script = match crate::bnt_native::bnt_held_lock(&cancel_script_aid, amount, &deploy_fields, &ret_pub) {
            Ok(s) => s,
            Err(r) => return r.to_reply(),
        };
        let deriv_json = crate::bnt_native::bnt_utxo_derivation_json(
            Some(&asset_id),
            &deploy_fields,
            "held",
            amount,
            &ret_prefix,
            &ret_suffix,
            &summary.identity_key,
            "Returned token lot",
        );
        let spec = NewOutputSpec {
            vout: 0,
            satoshis: 1,
            basket: auth.asset_type.clone(),
            is_change: false,
            derivation_json: Some(deriv_json),
            script_bytes: Some(ret_script.clone()),
        };
        (lot_sk, ret_script.clone(), spec, Some((asset_id, auth.asset_type.clone(), amount, encode_hex(&ret_script), ret_prefix, ret_suffix)))
    } else {
        let rnd = SecretKeyBytes::random();
        let ret_prefix = BASE64.encode(&rnd.as_bytes()[..12]);
        let ret_suffix = BASE64.encode(&rnd.as_bytes()[12..24]);
        let ret_pub = match deriver.derive_public_key(
            BRC29_PROTOCOL,
            &format!("{ret_prefix} {ret_suffix}"),
            Counterparty::SelfParty,
            true,
        ) {
            Ok(p) => p,
            Err(e) => return err_reply(500, "SIGN_FAILED", &format!("Return key derivation failed: {e}")),
        };
        let ret_script = p2pkh_locking_script_from_pubkey(&ret_pub);
        let deriv_json = json!({
            "type": "brc29",
            "derivationPrefix": ret_prefix,
            "derivationSuffix": ret_suffix,
            "origin": auth.origin,
            "name": auth.item_name,
            "tags": ["ordinal", format!("origin:{}", auth.origin.replace('_', "."))],
        })
        .to_string();
        let spec = NewOutputSpec {
            vout: 0,
            satoshis: 1,
            basket: "1sat".to_string(),
            is_change: false,
            derivation_json: Some(deriv_json),
            script_bytes: Some(ret_script.clone()),
        };
        (offer_signing_key.clone(), ret_script, spec, None)
    };

    let sent = if is_token && auth.asset_type.starts_with("ipt") {
        let asset_id = auth.asset_id.clone().unwrap_or_else(|| auth.origin.clone());
        let ledger = crate::bnt_native::load_effective_ledger(services, summary);
        let Some(deploy) = ledger
            .deploys
            .iter()
            .find(|d| crate::bnt_native::deploy_matches_asset_id(d, &asset_id))
            .cloned()
        else {
            return err_reply(
                400,
                "ITEM_ORIGIN_UNPROVEN",
                "Countersigned IPT deploy metadata is required to cancel this listing.",
            );
        };
        let ipt_cancel_auth = match crate::bnt_native::resolve_local_ipt_spend_auth(
            services,
            summary,
            deriver,
            &deploy,
            body,
        ) {
            Ok(Some(crate::bnt_native::ResolvedIptAuth::LocalSingletonIssuer(ik))) => {
                CustomInputAuth::CountersignedIpt {
                    holder_key: item_signing_key,
                    issuer_keys: vec![ik],
                    is_multisig: false,
                }
            }
            Ok(Some(crate::bnt_native::ResolvedIptAuth::ReleaseSecret(secret))) => {
                CustomInputAuth::IptReleaseSecret {
                    holder_key: item_signing_key,
                    release_secret: secret,
                }
            }
            Ok(Some(crate::bnt_native::ResolvedIptAuth::ReleaseKeys(keys))) => {
                CustomInputAuth::IptReleaseKeys {
                    holder_key: item_signing_key,
                    release_keys: keys,
                }
            }
            Ok(None) => {
                return err_reply(
                    400,
                    "IPT_COSIGN_REQUIRED",
                    "Cancelling a countersigned IPT listing requires issuer countersignature or a verified mined beacon release.",
                );
            }
            Err(r) => return r.to_reply(),
        };
        let custom_inputs = vec![
            CustomTxInput {
                txid: item_txid.clone(),
                vout: item_vout,
                satoshis: 1,
                auth: ipt_cancel_auth,
                source_beef: Some(listing_beef.clone()),
            },
            CustomTxInput {
                txid: offer_txid.clone(),
                vout: offer_vout,
                satoshis: MARKET_OFFER_DEPOSIT_SATS,
                auth: CustomInputAuth::ChecksigAllForkid(offer_signing_key),
                source_beef: Some(listing_beef),
            },
        ];
        services.engine.runtime_handle().block_on(async {
            let _ = services.seed_engine_from_toolbox_if_empty(summary).await;
            crate::native_services::ensure_holding_fresh(services)
                .await
                .map_err(|e| e.to_string())?;
            services
                .engine
                .execute_custom_inputs_tx(
                    ExecuteCustomInputsTxRequest {
                        account_id: summary.account_id.clone(),
                        generation: summary.generation,
                        custom_inputs,
                        outputs: vec![SendOutputSpec {
                            locking_script: return_locking_script,
                            satoshis: 1,
                        }],
                        new_outputs: vec![return_output_spec],
                        description: format!("Cancel listing for {}", auth.item_name),
                        tx_type: "market-cancel".to_string(),
                        app_origin: Some("https://market.handcash.io".into()),
                        sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                        broadcast: true,
                        net_satoshis_override: None,
                    },
                    deriver,
                )
                .await
                .map_err(|e| e.to_string())
        })
    } else {
        services.engine.runtime_handle().block_on(async {
            let _ = services.seed_engine_from_toolbox_if_empty(summary).await;
            crate::native_services::ensure_holding_fresh(services)
                .await
                .map_err(|e| e.to_string())?;
            services
                .engine
                .cancel_market_listing(
                    CancelMarketListingRequest {
                        account_id: summary.account_id.clone(),
                        generation: summary.generation,
                        item_txid: item_txid.clone(),
                        item_vout,
                        offer_txid: offer_txid.clone(),
                        offer_vout,
                        item_signing_key,
                        item_is_p2pkh: !is_token,
                        offer_signing_key,
                        listing_beef,
                        return_locking_script,
                        return_output_spec,
                        description: format!("Cancel listing for {}", auth.item_name),
                        app_origin: Some("https://market.handcash.io".into()),
                        sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                        broadcast: true,
                    },
                    deriver,
                )
                .await
                .map_err(|e| e.to_string())
        })
    };

    match sent {
        Ok(res) => {
            // Commit cancellation state ONLY after an accepted (non-rejected) broadcast verdict (`HC-S21-05`).
            if let Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) = &res.broadcast_verdict {
                return err_reply(
                    400,
                    "MARKET_CANCEL_REJECTED",
                    &format!("Market listing cancel broadcast rejected: {reason}"),
                );
            }
            let now = now_ms();
            let _ = services.engine.reconcile_spent_outpoints(
                &summary.account_id,
                summary.generation,
                &[
                    (format!("{item_txid}.{item_vout}"), Some(res.txid.clone())),
                    (format!("{offer_txid}.{offer_vout}"), Some(res.txid.clone())),
                ],
            );
            if let Some((asset_id, basket, amount, script_hex, prefix, suffix)) = returned_token_meta {
                let mut ledger = crate::bnt_native::load_ledger(services, summary);
                let listed_dot = format!("{item_txid}.{item_vout}");
                for row in &mut ledger.rows {
                    if row.outpoint == listed_dot {
                        row.spent = true;
                    }
                }
                ledger.rows.push(crate::bnt_native::StoredBntRow {
                    outpoint: format!("{}.0", res.txid),
                    txid: res.txid.clone(),
                    vout: 0,
                    satoshis: 1,
                    asset_id,
                    basket,
                    form: "held".into(),
                    amount,
                    authority: false,
                    issued: None,
                    locking_script_hex: script_hex,
                    derivation_prefix: prefix,
                    derivation_suffix: suffix,
                    spent: false,
                });
                crate::bnt_native::save_ledger(services, summary, &ledger);
            }
            mutate_market_auths(services, summary, |map| {
                if let Some(a) = map.get_mut(&norm_op) {
                    a.state = "cancelled".into();
                    a.updated_at = now;
                }
            });
            services.record_app_activity(
                summary,
                json!({
                    "id": format!("market-cancel:{}", res.txid),
                    "kind": "action",
                    "method": "market-cancel",
                    "origin": "wallet",
                    "txid": res.txid,
                    "sats": 0,
                    "status": "complete",
                    "note": format!("Cancelled listing for {}", auth.item_name),
                    "at": now,
                }),
            );
            services.notify_snapshot_changed();
            json_reply(
                200,
                json!({
                    "action": "cancel",
                    "itemOutpoint": auth.outpoint,
                    "offerOutpoint": auth.offer_outpoint,
                    "txid": res.txid,
                    "beef": res.atomic_beef,
                }),
            )
        }
        Err(err) => {
            let code = if err.to_ascii_lowercase().contains("insufficient") {
                "INSUFFICIENT_FUNDS"
            } else {
                "MARKET_CANCEL_FAILED"
            };
            err_reply(400, code, &err)
        }
    }
}

/// `getMarketSettlementReceipt` endpoint: read-only lookup returning a previously signed
/// and persisted `MarketSettlementReceipt` for a cryptographically verified `intent`.
///
/// Never signs fresh receipts on demand (`HC-S21-03`, `HC-S34-01`) — signing requires an
/// explicit seller-approved settlement via `settle_market_listing_as_seller(..., seller_consent=true)`.
pub fn get_market_settlement_receipt(
    services: &AppServices,
    summary: &SessionSummary,
    _deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    let Some(raw_intent) = body.get("intent").filter(|v| v.is_object()) else {
        return err_reply(400, "INVALID_PARAM", "intent object is required");
    };
    let intent: MarketPurchaseIntent = match serde_json::from_value(raw_intent.clone()) {
        Ok(i) => i,
        Err(_) => return err_reply(400, "INVALID_PURCHASE_INTENT", "Malformed purchase intent"),
    };
    if !verify_market_record(&intent.buyer, &intent.signature, &purchase_intent_preimage(&intent)) {
        return err_reply(400, "INVALID_PURCHASE_INTENT", "Invalid purchase intent signature");
    }
    let now = now_ms();
    let receipts = load_market_receipts(services, summary);
    if let Some(receipt) = receipts.get(&intent.intent_id) {
        if verify_market_settlement_receipt(receipt, &intent, now) {
            return json_reply(200, serde_json::to_value(receipt).unwrap_or(Value::Null));
        }
    }
    json_reply(200, Value::Null)
}

/// Standalone `createMarketPurchaseIntent` BRC-100 endpoint.
pub fn create_market_purchase_intent_endpoint(
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    if summary.chain != "main" {
        return err_reply(400, "MARKET_CHAIN_MISMATCH", "Market settlement is mainnet only.");
    }
    let Some(listing) = body.get("listing").filter(|v| v.is_object()) else {
        return err_reply(400, "INVALID_PARAM", "listing object is required");
    };
    let price_sats = match listing.get("priceSats").and_then(Value::as_u64) {
        Some(p) => p,
        None => return err_reply(400, "INVALID_MARKET_PRICE", "Market price must be at least 20 satoshis."),
    };
    let amounts = match calculate_market_settlement(price_sats) {
        Ok(a) => a,
        Err(reply) => return reply,
    };
    if let Err(reply) = validate_market_fee_terms(listing) {
        return reply;
    }
    match create_market_purchase_intent(deriver, &summary.identity_key, listing, amounts) {
        Ok(intent) => json_reply(200, serde_json::to_value(intent).unwrap_or_else(|_| json!({}))),
        Err(reply) => reply,
    }
}

/// Shared market listing verification enforcing exact offer token parsing, `expiresAt`,
/// listing term bindings, and BRC-150 / BRC-255 provenance bound to the listed outpoint
/// (`HC-S04-03`, `HC-S21-01`, `HC-S21-02`).
fn verify_market_listing_terms_and_provenance(
    listing: &Value,
    provenance: &Value,
    beef_ctx: Option<(&[u8], &str, u32, u32)>,
    now: i64,
) -> Result<(), String> {
    let asset_type = listing
        .get("assetType")
        .and_then(Value::as_str)
        .unwrap_or("ordinal");
    if !is_supported_market_asset_type(asset_type) {
        return Err("MARKET_ASSET_UNSUPPORTED".into());
    }
    let prov_ver = provenance
        .get("v")
        .or_else(|| provenance.get("version"))
        .and_then(Value::as_u64);
    let expected_ver = match asset_type {
        "bntft" | "bntnft" => 255,
        "iptft" | "iptnft" => 253,
        _ => 2,
    };
    if prov_ver != Some(expected_ver) {
        return Err("INVALID_PROVENANCE_VERSION".into());
    }

    let beef_parsed = match beef_ctx {
        Some((bytes, _, _, _)) => Some(Beef::from_bytes(bytes).map_err(|_| "INVALID_LISTING_BEEF".to_string())?),
        None => None,
    };
    let offer_hex_owned: String = if let (Some(ref beef), Some((_, txid, _, offer_vout))) = (&beef_parsed, beef_ctx) {
        let tx = beef
            .find_tx(txid)
            .ok_or_else(|| "INVALID_LISTING_BEEF: listing tx missing".to_string())?;
        let offer_out = tx
            .outputs
            .get(offer_vout as usize)
            .ok_or_else(|| "INVALID_LISTED_OUTPUT: offer vout out of range".to_string())?;
        encode_hex(&offer_out.locking_script)
    } else {
        listing
            .get("offerLockingScript")
            .and_then(Value::as_str)
            .ok_or_else(|| "INVALID_LISTED_OUTPUT: missing offerLockingScript".to_string())?
            .to_string()
    };
    let token = parse_market_offer(&offer_hex_owned)
        .map_err(|e| format!("INVALID_LISTED_OUTPUT: {e}"))?;

    if let Some(exp) = token.expires_at {
        if exp <= now {
            return Err("LISTING_EXPIRED".into());
        }
    }
    if let Some(listing_exp) = listing.get("expiresAt").and_then(Value::as_i64) {
        if listing_exp > 0 && listing_exp <= now {
            return Err("LISTING_EXPIRED".into());
        }
    }

    if let Some(price) = listing.get("priceSats").and_then(Value::as_u64) {
        if price != token.gross_price_sats {
            return Err("OFFER_TERMS_MISMATCH: priceSats".into());
        }
    }
    if let Some(pay_to) = listing.get("payTo").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if pay_to != token.pay_to {
            return Err("OFFER_TERMS_MISMATCH: payTo".into());
        }
    }
    if let Some(seller) = listing.get("seller").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if !seller.eq_ignore_ascii_case(&token.seller_identity_key) {
            return Err("OFFER_TERMS_MISMATCH: seller".into());
        }
    }
    if let Some(outpoint_raw) = listing.get("outpoint").and_then(Value::as_str) {
        if let Ok((_, ivout)) = parse_outpoint(outpoint_raw) {
            if ivout != token.item_vout {
                return Err("OFFER_TERMS_MISMATCH: item_vout".into());
            }
        }
    }

    let (actual_hash, actual_size) = hash_market_provenance(provenance)
        .map_err(|_| "PROVENANCE_COMMITMENT_MISMATCH".to_string())?;
    let listed_hash = listing
        .get("provenanceHash")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if actual_hash != listed_hash
        || actual_hash != token.provenance_hash
        || actual_size as u64 != token.provenance_size
    {
        return Err("PROVENANCE_COMMITMENT_MISMATCH".into());
    }

    if is_token_market_filing(asset_type) {
        let asset_id = provenance
            .get("assetId")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let amt = provenance
            .get("amt")
            .and_then(|v| v.as_str().and_then(|s| s.parse::<u64>().ok()).or_else(|| v.as_u64()))
            .unwrap_or(0);
        let expected_kind = if asset_type.ends_with("nft") { "item" } else { "token" };
        let expected_mode = if asset_type.starts_with("ipt") {
            crate::bnt_native::BntMode::Countersign
        } else {
            crate::bnt_native::BntMode::Open
        };
        let kind_ok = provenance.get("kind").and_then(Value::as_str) == Some(expected_kind);
        if !crate::bnt_native::is_countersigned_asset_id(&asset_id) || amt == 0 || !kind_ok {
            return Err("INVALID_TOKEN_PROOF".into());
        }
        let mut token_txs: HashMap<String, Transaction> = HashMap::new();
        if let Some(ref beef) = beef_parsed {
            for entry in beef.txs.values() {
                if let Some(ref tx) = entry.tx {
                    if let Ok(tid) = tx.txid_hex() {
                        token_txs.insert(tid, tx.clone());
                    }
                }
            }
        }
        if let Some(b64) = provenance.get("beefB64").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            let bytes = BASE64.decode(b64).map_err(|_| "INVALID_TOKEN_PROOF: bad beefB64".to_string())?;
            let pbeef = Beef::from_bytes(&bytes).map_err(|_| "INVALID_TOKEN_PROOF: malformed beef".to_string())?;
            for entry in pbeef.txs.values() {
                if let Some(ref tx) = entry.tx {
                    if let Ok(tid) = tx.txid_hex() {
                        token_txs.entry(tid).or_insert_with(|| tx.clone());
                    }
                }
            }
        }
        if let Some((_, item_txid, item_vout, _)) = beef_ctx {
            let ltx = token_txs
                .get(item_txid)
                .ok_or_else(|| "INVALID_TOKEN_PROOF: listed token tx missing from BEEF".to_string())?;
            let lot_out = ltx
                .outputs
                .get(item_vout as usize)
                .ok_or_else(|| "INVALID_TOKEN_PROOF: listed token vout out of range".to_string())?;
            if lot_out.satoshis < 1 {
                return Err("INVALID_TOKEN_PROOF: listed token output carries 0 sats".into());
            }
            let parsed = crate::bnt_native::parse_bnt_script_output(&lot_out.locking_script)
                .ok_or_else(|| "INVALID_TOKEN_PROOF: listed output is not a canonical BNT/IPT script".to_string())?;
            match parsed {
                crate::bnt_native::ParsedBntScript::Held { mode, asset_id: aid, amount, .. } => {
                    if mode != expected_mode || amount != amt || (!aid.eq_ignore_ascii_case(&asset_id) && !asset_id.contains('_')) {
                        return Err("INVALID_TOKEN_PROOF: listed lot script does not match provenance terms".into());
                    }
                }
                crate::bnt_native::ParsedBntScript::Deploy { mode, supply, .. } => {
                    if mode != expected_mode || supply != amt {
                        return Err("INVALID_TOKEN_PROOF: listed deploy script does not match provenance terms".into());
                    }
                }
                crate::bnt_native::ParsedBntScript::Authority { .. } => {
                    return Err("INVALID_TOKEN_PROOF: authority output cannot be sold as held lot".into());
                }
            }
            if let Some(pkg) = provenance.get("package") {
                if let (Some(dtxid), Some(dvout)) = (
                    pkg.get("deployTxid").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()),
                    pkg.get("deployVout").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()),
                ) {
                    if token_txs.contains_key(&dtxid) {
                        crate::bnt_native::walk_bnt_ancestry(item_txid, &dtxid, dvout, &token_txs)
                            .map_err(|e| format!("INVALID_TOKEN_PROOF: {e}"))?;
                    }
                }
            }
        }
        return Ok(());
    }

    let beef_b64 = provenance
        .get("beefB64")
        .and_then(Value::as_str)
        .ok_or_else(|| "INVALID_PROVENANCE_BEEF".to_string())?;
    let beef_bytes = BASE64
        .decode(beef_b64.trim())
        .map_err(|_| "INVALID_PROVENANCE_BEEF".to_string())?;
    let beef = Beef::from_bytes(&beef_bytes).map_err(|_| "INVALID_PROVENANCE_BEEF".to_string())?;
    let tip = provenance.get("tip").and_then(Value::as_str).unwrap_or("");
    if let Some(listed_op) = listing.get("outpoint").and_then(Value::as_str) {
        let norm_listed = listed_op.trim().to_ascii_lowercase().replace('_', ".");
        let norm_tip = tip.trim().to_ascii_lowercase().replace('_', ".");
        if norm_tip != norm_listed {
            // A listing tx spends the pre-listing item tip (`vin[0] == norm_tip`) into the held item output (`vout 0 == 1 sat`).
            let spend_linked = (|| -> Option<bool> {
                let (listed_txid, listed_vout_s) = norm_listed.split_once('.')?;
                let listed_vout: u32 = listed_vout_s.parse().ok()?;
                let (tip_txid, tip_vout_s) = norm_tip.split_once('.')?;
                let tip_vout: u32 = tip_vout_s.parse().ok()?;
                if listed_vout != MARKET_ITEM_VOUT {
                    return Some(false);
                }
                let lbeef: Beef = if let Some((b, _, _, _)) = beef_ctx {
                    Beef::from_bytes(b).ok()?
                } else {
                    let b64 = listing.get("listingBeefB64").and_then(Value::as_str)?;
                    let raw = BASE64.decode(b64.trim()).ok()?;
                    Beef::from_bytes(&raw).ok()?
                };
                let ltx = lbeef.find_tx(listed_txid)?;
                let vin0 = ltx.inputs.first()?;
                let out0 = ltx.outputs.get(listed_vout as usize)?;
                Some(
                    vin0.prev_txid.eq_ignore_ascii_case(tip_txid)
                        && vin0.prev_vout == tip_vout
                        && out0.satoshis == 1,
                )
            })()
            .unwrap_or(false);
            if !spend_linked {
                return Err("PROVENANCE_TIP_MISMATCH".into());
            }
        }
    }
    let expected_origin = provenance.get("origin").and_then(Value::as_str);
    match handcash_bitcoin::brc150::verify_lineage(
        tip,
        expected_origin,
        &beef,
        handcash_bitcoin::brc150::DEFAULT_MAX_HOPS,
    ) {
        Brc150Verdict::Proven { .. } => Ok(()),
        Brc150Verdict::Unproven { reason, .. } => Err(reason),
    }
}

/// Standalone `verifyMarketListingProvenance` BRC-100 endpoint.
pub fn verify_market_listing_provenance(body: &Value) -> BridgeReply {
    let fail = |reason: &str| json_reply(200, json!({ "verified": false, "reason": reason }));
    let Some(listing) = body.get("listing").filter(|v| v.is_object()) else {
        return fail("INVALID_LISTING");
    };
    let Some(provenance) = body.get("provenance").filter(|v| v.is_object()) else {
        return fail("INVALID_PROVENANCE_VERSION");
    };
    match verify_market_listing_terms_and_provenance(listing, provenance, None, now_ms()) {
        Ok(()) => json_reply(200, json!({ "verified": true, "reason": Value::Null })),
        Err(reason) => fail(&reason),
    }
}

/// `getMarketListingStatus` endpoint (backed by durable storage).
pub fn get_market_listing_status(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> BridgeReply {
    let outpoint = body
        .get("outpoint")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase().replace('.', "_"))
        .unwrap_or_default();
    let auths = load_market_auths(services, summary);
    if let Some(auth) = auths.get(&outpoint) {
        json_reply(
            200,
            json!({
                "outpoint": auth.outpoint,
                "offerOutpoint": auth.offer_outpoint,
                "nonce": auth.nonce,
                "seller": auth.seller,
                "origin": auth.origin,
                "assetType": auth.asset_type,
                "priceSats": auth.price_sats,
                "state": auth.state,
                "txid": auth.txid,
                "publish": auth.publish,
                "updatedAt": auth.updated_at,
            }),
        )
    } else {
        json_reply(200, json!({ "outpoint": outpoint, "state": "unknown" }))
    }
}

/// `markMarketListingPublished` endpoint (backed by durable storage).
pub fn mark_market_listing_published(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> BridgeReply {
    let txid = body
        .get("txid")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !txid.is_empty() {
        let now = now_ms();
        mutate_market_auths(services, summary, |auths| {
            if let Some(auth) = auths.values_mut().find(|a| a.txid == txid) {
                auth.state = "active".into();
                auth.publish = Some(json!({ "kind": "published", "at": now }));
                auth.updated_at = now;
            }
        });
    }
    json_reply(200, json!({ "ok": true }))
}

/// `markMarketListingPublishFailed` endpoint (backed by durable storage).
pub fn mark_market_listing_publish_failed(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> BridgeReply {
    let txid = body
        .get("txid")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let reason = body
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Could not publish listing")
        .to_string();
    if !txid.is_empty() {
        let now = now_ms();
        mutate_market_auths(services, summary, |auths| {
            if let Some(auth) = auths.values_mut().find(|a| a.txid == txid) {
                auth.state = "publish_failed".into();
                auth.publish = Some(json!({ "kind": "unpublished", "reason": reason, "at": now }));
                auth.updated_at = now;
            }
        });
    }
    json_reply(200, json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_listing(price_sats: u64, prov_hash: &str) -> Value {
        let amt = calculate_market_settlement(price_sats).unwrap();
        // Minimal valid DER sig push (9 bytes: 0x30 ... 0xc3) for unlock_sighash_byte.
        let sig_hex = "093007020101020101c3";
        json!({
            "outpoint": format!("{}_0", "a".repeat(64)),
            "offerOutpoint": format!("{}_1", "a".repeat(64)),
            "assetType": "ordinal",
            "seller": MARKET_FEE_IDENTITY_KEY,
            "payTo": MARKET_FEE_PAY_TO_ADDRESS,
            "priceSats": price_sats,
            "feeIdentityKey": MARKET_FEE_IDENTITY_KEY,
            "feePayTo": MARKET_FEE_PAY_TO_ADDRESS,
            "feeBasisPoints": MARKET_FEE_BASIS_POINTS,
            "exactFeeSats": amt.fee_sats,
            "depositSats": 1,
            "origin": format!("{}_0", "b".repeat(64)),
            "provenanceHash": prov_hash,
            "nonce": "0123456789abcdef0123456789abcdef",
            "settlementUnlocks": {
                "version": 2,
                "layout": "ordinal-v2",
                "itemUnlockingScript": sig_hex,
                "offerUnlockingScript": sig_hex,
                "itemSighash": "SINGLE|ANYONECANPAY",
                "offerSighash": "SINGLE|ANYONECANPAY",
                "sellerSats": amt.seller_sats,
                "feeSats": amt.fee_sats,
            }
        })
    }

    #[test]
    fn settlement_math_matches_ts() {
        assert!(calculate_market_settlement(19).is_err());
        let amt = calculate_market_settlement(1_000).unwrap();
        assert_eq!(amt.price_sats, 1_000);
        assert_eq!(amt.fee_sats, 50);
        assert_eq!(amt.seller_sats, 951); // 1000 - 50 + 1 deposit
    }

    #[test]
    fn fee_terms_and_sighash_checks() {
        // Golden vector verified against BRC-CLOUD src/brc29.js deriveMarketFeeOutput.
        let golden_nonce = "0123456789abcdeffedcba9876543210";
        let golden_addr = derive_market_fee_address(MARKET_FEE_IDENTITY_KEY, golden_nonce).unwrap();
        assert_eq!(golden_addr, "1EpwBuYiywJYGXNRWfdbRtLLkjL38CJfxE");
        assert_ne!(golden_addr, MARKET_FEE_PAY_TO_ADDRESS);

        let prov = json!({"version": 2, "origin": "x"});
        let (h, _) = hash_market_provenance(&prov).unwrap();
        // Legacy v1 listing explicitly committing static address remains accepted.
        let listing = sample_listing(1_000, &h);
        assert_eq!(validate_market_fee_terms(&listing).unwrap(), MARKET_FEE_PAY_TO_ADDRESS);

        // v2 listing with derived BRC-29 fee address (feePayTo or feePayoutAddress).
        let mut v2_listing = listing.clone();
        v2_listing["nonce"] = json!(golden_nonce);
        v2_listing["feePayTo"] = json!(golden_addr.clone());
        assert_eq!(validate_market_fee_terms(&v2_listing).unwrap(), golden_addr);

        // Overlay index response shape (feePayoutAddress without feePayTo).
        let mut indexed_listing = v2_listing.clone();
        indexed_listing.as_object_mut().unwrap().remove("feePayTo");
        indexed_listing["feePayoutAddress"] = json!(golden_addr.clone());
        assert_eq!(validate_market_fee_terms(&indexed_listing).unwrap(), golden_addr);

        // Mismatched fee address must fail closed.
        let mut bad_fee = v2_listing.clone();
        let other_addr = derive_market_fee_address(MARKET_FEE_IDENTITY_KEY, &"aa".repeat(16)).unwrap();
        bad_fee["feePayTo"] = json!(other_addr);
        assert!(validate_market_fee_terms(&bad_fee).is_err());

        let amt = calculate_market_settlement(1_000).unwrap();
        assert!(listing_has_buyer_completable_settlement(&listing, Some(amt)).is_some());

        // Wrong sighash byte (0x41 instead of 0xc3) must fail closed.
        let mut bad = listing.clone();
        bad["settlementUnlocks"]["itemUnlockingScript"] = json!("09300702010102010141");
        assert!(listing_has_buyer_completable_settlement(&bad, Some(amt)).is_none());
    }

    #[test]
    fn purchase_intent_signs_and_verifies_roundtrip() {
        let key = SecretKeyBytes::from_bytes([7u8; 32]).unwrap();
        let deriver = KeyDeriver::new(key);
        let buyer_ik = deriver.identity_key_hex().unwrap();
        let prov = json!({"b": 1, "a": 2, "version": 2});
        assert_eq!(deterministic_json(&prov).unwrap(), "{\"a\":2,\"b\":1,\"version\":2}");
        let (h, _) = hash_market_provenance(&prov).unwrap();
        let listing = sample_listing(1_000, &h);
        let amt = calculate_market_settlement(1_000).unwrap();
        let intent = create_market_purchase_intent(&deriver, &buyer_ik, &listing, amt).unwrap();
        assert!(verify_market_purchase_intent(&intent, &listing, intent.created_at + 1000));
        // Tampered price fails verification.
        let mut tampered = intent.clone();
        tampered.price_sats += 1;
        assert!(!verify_market_purchase_intent(&tampered, &listing, intent.created_at + 1000));
    }

    #[test]
    fn encode_and_parse_market_offer_roundtrip_and_minimal_push() {
        let root = SecretKeyBytes::from_bytes([11u8; 32]).unwrap();
        let deriver = KeyDeriver::new(root);
        let seller_ik = deriver.identity_key_hex().unwrap();
        let listing_sk = deriver
            .derive_private_key(BRC29_PROTOCOL, "pref suff1", Counterparty::SelfParty)
            .unwrap();
        let listing_pk = encode_hex(&listing_sk.public_key_compressed().unwrap());
        let payout_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "pref suff2", Counterparty::SelfParty, true)
            .unwrap();
        let pay_to = p2pkh_address_from_pubkey(&payout_pk, false);

        let fields = MarketOfferFields {
            magic: MARKET_OFFER_MAGIC.into(),
            version: MARKET_OFFER_VERSION,
            item_vout: MARKET_ITEM_VOUT,
            seller_identity_key: seller_ik.clone(),
            listing_key: Some(listing_pk.clone()),
            pay_to: pay_to.clone(),
            gross_price_sats: 100_000,
            fee_identity_key: MARKET_FEE_IDENTITY_KEY.into(),
            fee_pay_to: MARKET_FEE_PAY_TO_ADDRESS.into(),
            fee_basis_points: MARKET_FEE_BASIS_POINTS,
            exact_fee_sats: 5_000,
            provenance_hash: "ab".repeat(32),
            provenance_size: 321,
            provenance_version: 2,
            expires_at: None,
            nonce: "cd".repeat(16),
            deposit_sats: 1,
            messagebox: PUBLIC_MESSAGEBOX_URL.into(),
        };

        let script_hex = encode_market_offer(&fields, &deriver).expect("encode offer");
        // Version=2 must be pushed as OP_2 (0x52) immediately after 1SAT-MARKET push.
        let magic_push = format!("0b{}", encode_hex(MARKET_OFFER_MAGIC.as_bytes()));
        assert!(script_hex.contains(&format!("{magic_push}52")));
        let parsed = parse_market_offer(&script_hex).expect("parse offer");
        assert_eq!(parsed, fields);

        // Refuses identity key as listing key.
        let mut bad = fields.clone();
        bad.listing_key = Some(seller_ik.clone());
        assert!(encode_market_offer(&bad, &deriver).is_err());

        // Refuses identity address as payTo.
        let mut bad2 = fields.clone();
        bad2.pay_to = p2pkh_address_from_pubkey(&decode_hex(&seller_ik).unwrap(), false);
        assert!(encode_market_offer(&bad2, &deriver).is_err());
    }

    #[test]
    fn settlement_unlocks_verify_with_bip143() {
        let root = SecretKeyBytes::from_bytes([19u8; 32]).unwrap();
        let deriver = KeyDeriver::new(root);
        let seller_ik = deriver.identity_key_hex().unwrap();
        let listing_sk = deriver
            .derive_private_key(BRC29_PROTOCOL, "p1 s1", Counterparty::SelfParty)
            .unwrap();
        let listing_pub = listing_sk.public_key_compressed().unwrap();
        let item_script = p2pkh_locking_script_from_pubkey(&listing_pub);
        let payout_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "p1 s2", Counterparty::SelfParty, true)
            .unwrap();
        let pay_to = p2pkh_address_from_pubkey(&payout_pk, false);
        let fields = MarketOfferFields {
            magic: MARKET_OFFER_MAGIC.into(),
            version: MARKET_OFFER_VERSION,
            item_vout: MARKET_ITEM_VOUT,
            seller_identity_key: seller_ik,
            listing_key: Some(encode_hex(&listing_pub)),
            pay_to: pay_to.clone(),
            gross_price_sats: 1_000,
            fee_identity_key: MARKET_FEE_IDENTITY_KEY.into(),
            fee_pay_to: MARKET_FEE_PAY_TO_ADDRESS.into(),
            fee_basis_points: MARKET_FEE_BASIS_POINTS,
            exact_fee_sats: 50,
            provenance_hash: "ef".repeat(32),
            provenance_size: 200,
            provenance_version: 2,
            expires_at: None,
            nonce: "12".repeat(16),
            deposit_sats: 1,
            messagebox: PUBLIC_MESSAGEBOX_URL.into(),
        };
        let offer_script = decode_hex(&encode_market_offer(&fields, &deriver).unwrap()).unwrap();
        let listing_txid = "42".repeat(32);
        let unlocks = build_market_settlement_unlocks(
            &listing_txid,
            &item_script,
            &offer_script,
            &pay_to,
            1_000,
            MARKET_FEE_PAY_TO_ADDRESS,
            &listing_sk,
        )
        .expect("unlocks");
        let item_unlock = decode_hex(unlocks["itemUnlockingScript"].as_str().unwrap()).unwrap();
        let offer_unlock = decode_hex(unlocks["offerUnlockingScript"].as_str().unwrap()).unwrap();

        // Assemble a full buyer ordinal-v2 settlement tx with distinct buyer pads/outputs/change.
        let seller_script = address_to_locking_script(&pay_to).unwrap();
        let fee_script = address_to_locking_script(MARKET_FEE_PAY_TO_ADDRESS).unwrap();
        let buyer_tx = Transaction {
            version: 1,
            inputs: vec![
                TxInput { prev_txid: "aa".repeat(32), prev_vout: 0, unlocking_script: vec![1, 2], sequence: 0xffff_ffff },
                TxInput { prev_txid: "bb".repeat(32), prev_vout: 1, unlocking_script: vec![3, 4], sequence: 0xffff_ffff },
                TxInput { prev_txid: listing_txid.clone(), prev_vout: 0, unlocking_script: item_unlock, sequence: 0xffff_ffff },
                TxInput { prev_txid: listing_txid, prev_vout: 1, unlocking_script: offer_unlock.clone(), sequence: 0xffff_ffff },
                TxInput { prev_txid: "cc".repeat(32), prev_vout: 2, unlocking_script: vec![5, 6], sequence: 0xffff_ffff },
            ],
            outputs: vec![
                TxOutput { satoshis: 10, locking_script: vec![0x51] },
                TxOutput { satoshis: 1, locking_script: vec![0x52] },
                TxOutput { satoshis: 951, locking_script: seller_script },
                TxOutput { satoshis: 50, locking_script: fee_script },
                TxOutput { satoshis: 4_000, locking_script: vec![0x53] },
            ],
            lock_time: 0,
        };
        // Verify vin 2 (P2PKH) against the buyer tx.
        assert!(handcash_bitcoin::signer::verify_p2pkh_input(&buyer_tx, 2, &item_script, 1).unwrap());
        // Verify vin 3 (checksig-only PushDrop) against the buyer tx.
        let sig_len = offer_unlock[0] as usize;
        let sig_full = &offer_unlock[1..1 + sig_len];
        assert_eq!(*sig_full.last().unwrap(), SELLER_SIGHASH_BYTE);
        let digest = bip143_sighash(
            &buyer_tx,
            3,
            &offer_script,
            1,
            SIGHASH_SINGLE | SIGHASH_FORKID | SIGHASH_ANYONECANPAY,
        )
        .unwrap();
        assert!(verify_ecdsa_der(&listing_pub, &digest, &sig_full[..sig_full.len() - 1]).unwrap());
    }

    #[test]
    fn token_v2_settlement_unlocks_verify_with_bip143() {
        let root = SecretKeyBytes::from_bytes([29u8; 32]).unwrap();
        let deriver = KeyDeriver::new(root);
        let seller_ik = deriver.identity_key_hex().unwrap();
        let lot_sk = crate::bnt_native::derive_holder_privkey(
            &deriver,
            crate::bnt_native::BntMode::Open,
            "lot-p1",
            "lot-s1",
        )
        .unwrap();
        let lot_pub = lot_sk.public_key_compressed().unwrap();
        let asset_id = "ab".repeat(20);
        let deploy_fields = crate::bnt_native::BntDeployFields {
            mode: crate::bnt_native::BntMode::Open,
            kind: crate::bnt_native::BntKind::Token,
            iss: vec![seller_ik.clone()],
            m: 1,
            bcn: None,
            rel: None,
            relk: None,
            k: None,
            sil: None,
            auth: false,
            max: None,
            size: None,
            sym: Some("TEST".into()),
            name: Some("Test Token".into()),
            dec: Some(0),
            icon: None,
            ctype: None,
            c: None,
            csha: None,
            clen: None,
            col: None,
            hdl: None,
        };
        let lot_script = crate::bnt_native::bnt_held_lock(&asset_id, 500, &deploy_fields, &lot_pub).unwrap();

        let listing_sk = deriver
            .derive_private_key(BRC29_PROTOCOL, "tp1 ts1", Counterparty::SelfParty)
            .unwrap();
        let listing_pub = listing_sk.public_key_compressed().unwrap();
        let payout_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "tp1 ts2", Counterparty::SelfParty, true)
            .unwrap();
        let pay_to = p2pkh_address_from_pubkey(&payout_pk, false);

        let proof = json!({
            "v": 255,
            "assetId": asset_id,
            "kind": "token",
            "amt": "500",
            "package": { "deployTxid": "11".repeat(32), "deployVout": 0 }
        });
        let (prov_hash, prov_size) = hash_market_provenance(&proof).unwrap();
        let fields = MarketOfferFields {
            magic: MARKET_OFFER_MAGIC.into(),
            version: MARKET_OFFER_VERSION,
            item_vout: MARKET_ITEM_VOUT,
            seller_identity_key: seller_ik,
            listing_key: Some(encode_hex(&listing_pub)),
            pay_to: pay_to.clone(),
            gross_price_sats: 2_000,
            fee_identity_key: MARKET_FEE_IDENTITY_KEY.into(),
            fee_pay_to: MARKET_FEE_PAY_TO_ADDRESS.into(),
            fee_basis_points: MARKET_FEE_BASIS_POINTS,
            exact_fee_sats: 100,
            provenance_hash: prov_hash.clone(),
            provenance_size: prov_size as u64,
            provenance_version: 2,
            expires_at: None,
            nonce: "34".repeat(16),
            deposit_sats: 1,
            messagebox: PUBLIC_MESSAGEBOX_URL.into(),
        };
        let offer_hex = encode_market_offer(&fields, &deriver).unwrap();
        let offer_script = decode_hex(&offer_hex).unwrap();
        let listing_txid = "55".repeat(32);
        let unlocks = build_token_market_settlement_unlocks(
            &listing_txid,
            &lot_script,
            &offer_script,
            &pay_to,
            2_000,
            MARKET_FEE_PAY_TO_ADDRESS,
            &lot_sk,
            &listing_sk,
        )
        .expect("token unlocks");
        assert_eq!(unlocks["layout"].as_str(), Some("token-v2"));
        let listing = json!({
            "assetType": "bntft",
            "offerLockingScript": offer_hex,
            "provenanceHash": prov_hash,
            "settlementUnlocks": unlocks,
        });
        let amounts = calculate_market_settlement(2_000).unwrap();
        assert!(listing_has_buyer_completable_settlement(&listing, Some(amounts)).is_some());

        // Verify provenance endpoint accepts BNT v255 token proof.
        let vreply = verify_market_listing_provenance(&json!({
            "listing": listing,
            "provenance": proof,
        }));
        assert_eq!(vreply.status, 200);
        let vjson: Value = serde_json::from_str(&vreply.body).unwrap();
        assert_eq!(vjson["verified"], Value::Bool(true));

        // Verify both token-v2 unlocks against a full buyer settlement tx (vin 0=lot, vin 1=offer, vout 0=seller, vout 1=fee, vout 2=buyer).
        let item_unlock = decode_hex(unlocks["itemUnlockingScript"].as_str().unwrap()).unwrap();
        let offer_unlock = decode_hex(unlocks["offerUnlockingScript"].as_str().unwrap()).unwrap();
        let buyer_tx = Transaction {
            version: 1,
            inputs: vec![
                TxInput { prev_txid: listing_txid.clone(), prev_vout: 0, unlocking_script: item_unlock.clone(), sequence: 0xffff_ffff },
                TxInput { prev_txid: listing_txid, prev_vout: 1, unlocking_script: offer_unlock.clone(), sequence: 0xffff_ffff },
                TxInput { prev_txid: "cc".repeat(32), prev_vout: 0, unlocking_script: vec![1, 2], sequence: 0xffff_ffff },
            ],
            outputs: vec![
                TxOutput { satoshis: 1_901, locking_script: address_to_locking_script(&pay_to).unwrap() },
                TxOutput { satoshis: 100, locking_script: address_to_locking_script(MARKET_FEE_PAY_TO_ADDRESS).unwrap() },
                TxOutput { satoshis: 1, locking_script: vec![0x51] },
                TxOutput { satoshis: 5_000, locking_script: vec![0x52] },
            ],
            lock_time: 0,
        };
        let lot_sig_len = item_unlock[0] as usize;
        let lot_sig_full = &item_unlock[1..1 + lot_sig_len];
        assert_eq!(*lot_sig_full.last().unwrap(), SELLER_SIGHASH_BYTE);
        let lot_digest = bip143_sighash(
            &buyer_tx,
            0,
            &lot_script,
            1,
            SIGHASH_SINGLE | SIGHASH_FORKID | SIGHASH_ANYONECANPAY,
        )
        .unwrap();
        assert!(verify_ecdsa_der(&lot_pub, &lot_digest, &lot_sig_full[..lot_sig_full.len() - 1]).unwrap());

        let off_sig_len = offer_unlock[0] as usize;
        let off_sig_full = &offer_unlock[1..1 + off_sig_len];
        assert_eq!(*off_sig_full.last().unwrap(), SELLER_SIGHASH_BYTE);
        let off_digest = bip143_sighash(
            &buyer_tx,
            1,
            &offer_script,
            1,
            SIGHASH_SINGLE | SIGHASH_FORKID | SIGHASH_ANYONECANPAY,
        )
        .unwrap();
        assert!(verify_ecdsa_der(&listing_pub, &off_digest, &off_sig_full[..off_sig_full.len() - 1]).unwrap());
    }

    #[test]
    fn settlement_receipt_create_and_verify_roundtrip() {
        let seller_deriver = KeyDeriver::new(SecretKeyBytes::from_bytes([31u8; 32]).unwrap());
        let buyer_deriver = KeyDeriver::new(SecretKeyBytes::from_bytes([32u8; 32]).unwrap());
        let seller_ik = seller_deriver.identity_key_hex().unwrap();
        let buyer_ik = buyer_deriver.identity_key_hex().unwrap();
        let amounts = calculate_market_settlement(1_000).unwrap();
        let listing = json!({
            "outpoint": format!("{}_0", "7".repeat(64)),
            "seller": seller_ik,
            "priceSats": 1_000,
            "provenanceHash": "8".repeat(64),
            "nonce": "9".repeat(32),
        });
        let intent = create_market_purchase_intent(&buyer_deriver, &buyer_ik, &listing, amounts).unwrap();
        let txid = "f".repeat(64);
        // Ordinal-v2 payout indices (2, 3)
        let receipt = create_market_settlement_receipt(
            &seller_deriver,
            &seller_ik,
            &intent,
            &txid,
            2,
            3,
            Some(MARKET_FEE_PAY_TO_ADDRESS.into()),
        )
        .unwrap();
        assert!(verify_market_settlement_receipt(&receipt, &intent, now_ms()));
        // Token-v2 payout indices (0, 1)
        let token_receipt = create_market_settlement_receipt(
            &seller_deriver,
            &seller_ik,
            &intent,
            &txid,
            0,
            1,
            None,
        )
        .unwrap();
        assert!(verify_market_settlement_receipt(&token_receipt, &intent, now_ms()));
        // Invalid payout indices rejected
        assert!(create_market_settlement_receipt(&seller_deriver, &seller_ik, &intent, &txid, 1, 2, None).is_err());
    }

    #[test]
    fn durable_market_auths_and_receipt_endpoint_survive_reload() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-market-durable-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("muser", "password1234", "main").unwrap();
        let deriver = KeyDeriver::new(svc.active_root_secret().unwrap());

        let txid = "a".repeat(64);
        let outpoint = format!("{txid}_0");
        let offer_outpoint = format!("{txid}_1");
        let nonce = "b".repeat(32);
        mutate_market_auths(&svc, &summary, |map| {
            map.insert(
                outpoint.clone(),
                LocalMarketListingAuth {
                    outpoint: outpoint.clone(),
                    offer_outpoint: offer_outpoint.clone(),
                    nonce: nonce.clone(),
                    seller: summary.identity_key.to_ascii_lowercase(),
                    origin: format!("{}_0", "c".repeat(64)),
                    price_sats: 1_000,
                    state: "active".into(),
                    txid: txid.clone(),
                    updated_at: now_ms(),
                    asset_type: "ordinal".into(),
                    asset_id: None,
                    token_amount: None,
                    provenance_hash: "d".repeat(64),
                    pay_to: MARKET_FEE_PAY_TO_ADDRESS.into(),
                    item_name: "Durable Item".into(),
                    listing_beef_b64: None,
                    seller_keys: None,
                    settled_txid: Some("e".repeat(64)),
                    publish: None,
                },
            );
        });

        // Reopen a fresh AppServices pointing at the same dir to prove durable persistence.
        drop(svc);
        let svc2 = AppServices::open_in(dir.clone(), false).unwrap();
        let status_reply = get_market_listing_status(&svc2, &summary, &json!({ "outpoint": outpoint }));
        assert_eq!(status_reply.status, 200);
        let status_json: Value = serde_json::from_str(&status_reply.body).unwrap();
        assert_eq!(status_json["state"].as_str(), Some("active"));

        let pub_fail = mark_market_listing_publish_failed(&svc2, &summary, &json!({ "txid": txid, "reason": "overlay timeout" }));
        assert_eq!(pub_fail.status, 200);
        let status2: Value = serde_json::from_str(&get_market_listing_status(&svc2, &summary, &json!({ "outpoint": outpoint })).body).unwrap();
        assert_eq!(status2["state"].as_str(), Some("publish_failed"));

        let pub_ok = mark_market_listing_published(&svc2, &summary, &json!({ "txid": txid }));
        assert_eq!(pub_ok.status, 200);
        let status3: Value = serde_json::from_str(&get_market_listing_status(&svc2, &summary, &json!({ "outpoint": outpoint })).body).unwrap();
        assert_eq!(status3["state"].as_str(), Some("active"));

        // Test unauthenticated getMarketSettlementReceipt refuses to act as a signing oracle (`HC-S21-03`, `HC-S34-01`).
        let amounts = calculate_market_settlement(1_000).unwrap();
        let listing = json!({
            "outpoint": outpoint,
            "seller": summary.identity_key,
            "priceSats": 1_000,
            "provenanceHash": "d".repeat(64),
            "nonce": nonce,
        });
        let intent = create_market_purchase_intent(&deriver, &summary.identity_key, &listing, amounts).unwrap();
        let oracle_reply = get_market_settlement_receipt(&svc2, &summary, &deriver, &json!({ "intent": intent }));
        assert_eq!(oracle_reply.status, 200);
        assert_eq!(oracle_reply.body, "null", "read-only receipt endpoint must not sign on demand");

        // Refuses signing without explicit seller consent.
        assert!(settle_market_listing_as_seller(
            &svc2,
            &summary,
            &deriver,
            &intent,
            &offer_outpoint,
            &"e".repeat(64),
            "ordinal",
            None,
            false,
        )
        .is_err());

        // Refuses tampered buyer intent signature even when seller_consent=true.
        let mut bad_intent = intent.clone();
        bad_intent.price_sats = 999;
        assert!(settle_market_listing_as_seller(
            &svc2,
            &summary,
            &deriver,
            &bad_intent,
            &offer_outpoint,
            &"e".repeat(64),
            "ordinal",
            None,
            true,
        )
        .is_err());

        // Explicit seller-consented settlement persists receipt; getMarketSettlementReceipt then returns it.
        let settled_receipt = settle_market_listing_as_seller(
            &svc2,
            &summary,
            &deriver,
            &intent,
            &offer_outpoint,
            &"e".repeat(64),
            "ordinal",
            None,
            true,
        )
        .expect("explicitly consented settlement succeeds");
        assert!(verify_market_settlement_receipt(&settled_receipt, &intent, now_ms()));
        let r_reply = get_market_settlement_receipt(&svc2, &summary, &deriver, &json!({ "intent": intent }));
        assert_eq!(r_reply.status, 200);
        let receipt: MarketSettlementReceipt = serde_json::from_str(&r_reply.body).expect("persisted receipt");
        assert!(verify_market_settlement_receipt(&receipt, &intent, now_ms()));
        assert_eq!(receipt.settlement_txid, "e".repeat(64));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn market_endpoints_and_origin_allowlist_match_live_brc_cloud() {
        assert_eq!(PUBLIC_BRC_CLOUD_ORIGIN, "https://brc-cloud.bcryderman.workers.dev");
        assert_eq!(PUBLIC_MESSAGEBOX_URL, "https://brc-cloud.bcryderman.workers.dev/v1/messagebox");

        let dir = std::env::temp_dir().join(format!(
            "hc-market-origins-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        assert!(is_market_listing_origin(&svc, "https://brc-cloud.handcash.io"));
        assert!(is_market_listing_origin(&svc, "https://market.handcash.io"));
        assert!(is_market_listing_origin(&svc, "https://brc-cloud.bcryderman.workers.dev"));
        assert!(is_market_listing_origin(&svc, "https://compliance-test.example"));
        assert!(is_market_listing_origin(&svc, "http://localhost:3000"));
        assert!(!is_market_listing_origin(&svc, ""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_market_listing_rejects_expired_tampered_terms_and_unproven_tip() {
        let root = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root);
        let seller_pub = deriver.identity_key_hex().unwrap();
        let listing_pub = deriver
            .derive_public_key(BRC29_PROTOCOL, "p1 s1", Counterparty::SelfParty, true)
            .unwrap();
        let payout_pub = deriver
            .derive_public_key(BRC29_PROTOCOL, "p1 s2", Counterparty::SelfParty, true)
            .unwrap();
        let pay_to = p2pkh_address_from_pubkey(&payout_pub, false);
        let other_pub = SecretKeyBytes::from_hex(&"44".repeat(32))
            .unwrap()
            .public_key_compressed()
            .unwrap();
        let other_pay_to = p2pkh_address_from_pubkey(&other_pub, false);

        let proof = json!({
            "v": 2,
            "tip": format!("{}.0", "aa".repeat(32)),
            "beefB64": "AA=="
        });
        let (prov_hash, prov_size) = hash_market_provenance(&proof).unwrap();
        let nonce = "11".repeat(16);
        let amounts = calculate_market_settlement(1_000).unwrap();
        let fee_pay_to = derive_market_fee_address(&seller_pub, &nonce).unwrap();
        let fields = MarketOfferFields {
            magic: MARKET_OFFER_MAGIC.into(),
            version: MARKET_OFFER_VERSION,
            item_vout: MARKET_ITEM_VOUT,
            seller_identity_key: seller_pub.clone(),
            listing_key: Some(encode_hex(&listing_pub)),
            pay_to: pay_to.clone(),
            gross_price_sats: amounts.price_sats,
            fee_identity_key: seller_pub.clone(),
            fee_pay_to,
            fee_basis_points: MARKET_FEE_BASIS_POINTS,
            exact_fee_sats: amounts.fee_sats,
            provenance_hash: prov_hash.clone(),
            provenance_size: prov_size as u64,
            provenance_version: 150,
            expires_at: Some(now_ms() + 60_000),
            nonce,
            deposit_sats: MARKET_OFFER_DEPOSIT_SATS,
            messagebox: PUBLIC_MESSAGEBOX_URL.into(),
        };
        let offer_hex = encode_market_offer(&fields, &deriver).unwrap();
        let outpoint = format!("{}_0", "aa".repeat(32));

        // 1. Tampered priceSats must be refused (`HC-S21-01`).
        let bad_price = verify_market_listing_provenance(&json!({
            "listing": {
                "outpoint": outpoint,
                "seller": seller_pub,
                "priceSats": 2_000,
                "payTo": pay_to,
                "provenanceHash": prov_hash,
                "provenanceSize": prov_size,
                "nonce": fields.nonce,
                "offerLockingScript": offer_hex,
                "expiresAt": fields.expires_at,
            },
            "provenance": proof,
        }));
        assert_eq!(bad_price.status, 200);
        let bp_val: Value = serde_json::from_str(&bad_price.body).unwrap();
        assert_eq!(bp_val["verified"], Value::Bool(false));
        assert_eq!(bp_val["reason"], Value::String("OFFER_TERMS_MISMATCH: priceSats".into()));

        // 2. Tampered payTo must be refused (`HC-S21-01`).
        let bad_payto = verify_market_listing_provenance(&json!({
            "listing": {
                "outpoint": outpoint,
                "seller": seller_pub,
                "priceSats": 1_000,
                "payTo": other_pay_to,
                "provenanceHash": prov_hash,
                "provenanceSize": prov_size,
                "nonce": fields.nonce,
                "offerLockingScript": offer_hex,
                "expiresAt": fields.expires_at,
            },
            "provenance": proof,
        }));
        assert_eq!(bad_payto.status, 200);
        let bpt_val: Value = serde_json::from_str(&bad_payto.body).unwrap();
        assert_eq!(bpt_val["verified"], Value::Bool(false));
        assert_eq!(bpt_val["reason"], Value::String("OFFER_TERMS_MISMATCH: payTo".into()));

        // 3. Unproven 1Sat BEEF must fail closed (`HC-S04-03`, `HC-S21-02`).
        let bad_proof = verify_market_listing_provenance(&json!({
            "listing": {
                "outpoint": outpoint,
                "seller": seller_pub,
                "priceSats": 1_000,
                "payTo": pay_to,
                "provenanceHash": prov_hash,
                "provenanceSize": prov_size,
                "nonce": fields.nonce,
                "offerLockingScript": offer_hex,
                "expiresAt": fields.expires_at,
            },
            "provenance": proof,
        }));
        assert_eq!(bad_proof.status, 200);
        let bpr_val: Value = serde_json::from_str(&bad_proof.body).unwrap();
        assert_eq!(bpr_val["verified"], Value::Bool(false));
        assert_eq!(bpr_val["reason"], Value::String("INVALID_PROVENANCE_BEEF".into()));

        // 4. Expired offer must fail with LISTING_EXPIRED (`HC-S21-01`).
        let mut expired_fields = fields.clone();
        expired_fields.expires_at = Some(1);
        let expired_hex = encode_market_offer(&expired_fields, &deriver).unwrap();
        let expired = verify_market_listing_provenance(&json!({
            "listing": {
                "outpoint": outpoint,
                "seller": seller_pub,
                "priceSats": 1_000,
                "payTo": pay_to,
                "provenanceHash": prov_hash,
                "provenanceSize": prov_size,
                "nonce": expired_fields.nonce,
                "offerLockingScript": expired_hex,
                "expiresAt": 1,
            },
            "provenance": proof,
        }));
        assert_eq!(expired.status, 200);
        let exp_val: Value = serde_json::from_str(&expired.body).unwrap();
        assert_eq!(exp_val["verified"], Value::Bool(false));
        assert_eq!(exp_val["reason"], Value::String("LISTING_EXPIRED".into()));
    }

    #[test]
    fn ipt_token_market_list_buy_cancel_and_non_issuer_refusal() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-ipt-market-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("iptmarketuser", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();
        let deriver = KeyDeriver::new(svc.active_root_secret().unwrap());
        let p2pkh = address_to_locking_script(&summary.address).unwrap();
        let funding_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "33".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: (0..6)
                .map(|_| TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() })
                .collect(),
            lock_time: 0,
        };
        let funding_raw = funding_tx.to_bytes().unwrap();
        let funding_txid = funding_tx.txid_hex().unwrap();
        let funding_raw_b64 = BASE64.encode(&funding_raw);
        let mut funding_txid_be = [0u8; 32];
        funding_txid_be.copy_from_slice(&decode_hex(&funding_txid).unwrap());
        let funding_bump = handcash_bitcoin::bump::Bump {
            block_height: 800_000,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(handcash_bitcoin::reverse_32(funding_txid_be)),
                txid: true,
                duplicate: false,
            }]],
        };
        let funding_bump_b64 = BASE64.encode(funding_bump.to_bytes());
        let mut funding_beef = Beef::default();
        funding_beef.bumps.push(funding_bump);
        funding_beef.merge_raw_tx(&funding_raw).unwrap();
        funding_beef.link_matching_bumps();
        let funding_beef_b64 = BASE64.encode(funding_beef.to_bytes().unwrap());
        let brc38_doc = json!({
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "provenTxs": [{ "provenTxId": 1, "txid": funding_txid, "height": 800_000, "merkleRoot": funding_txid, "rawTx": funding_raw_b64, "merklePath": funding_bump_b64 }],
                "transactions": [{ "transactionId": 1, "provenTxId": 1, "txid": funding_txid, "status": "completed", "satoshis": 300_000, "description": "seed", "rawTx": funding_raw_b64, "inputBEEF": funding_beef_b64 }],
                "outputs": (0..6).map(|vout| json!({ "outputId": vout + 1, "transactionId": 1, "txid": funding_txid, "vout": vout, "satoshis": 50_000, "basketId": 1, "spendable": true, "change": true })).collect::<Vec<_>>(),
            }
        });
        svc.engine.runtime_handle().block_on(svc.engine.import_brc38(&summary.account_id, summary.generation, brc38_doc.to_string())).unwrap();
        svc.engine.record_holding_checked(now_ms() as u64);

        // 1. Issue a singleton IPT token (`iptft`).
        let secret = [0x55u8; 32];
        let rel_hex = encode_hex(&handcash_primitives::keys::hash160(&secret));
        let issue_rep = crate::bnt_native::issue_countersigned_asset(
            &svc,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "IPTM", "supply": "200", "rel": rel_hex }),
            Some("handcash".into()),
        );
        assert_eq!(issue_rep.status, 200, "IPT issue failed: {}", issue_rep.body);
        let issue_val: Value = serde_json::from_str(&issue_rep.body).unwrap();
        let ipt_asset_id = issue_val["assetId"].as_str().unwrap().to_string();
        let held_op = format!("{}.0", issue_val["txid"].as_str().unwrap());

        // 2. List 40 units via create_token_market_listing_advert -> MUST spend held IPT UTXO!
        let list_rep = create_market_listing_advert(
            &svc,
            &summary,
            &deriver,
            &json!({ "outpoint": held_op, "priceSats": 2_000, "amount": "40", "assetType": "iptft" }),
        );
        assert_eq!(list_rep.status, 200, "IPT market list failed: {}", list_rep.body);
        let list_val: Value = serde_json::from_str(&list_rep.body).unwrap();
        let list_txid = list_val["txid"].as_str().unwrap().to_string();
        let (_, list_beef_bytes) = svc.engine.get_tx_source_bytes(&summary.account_id, summary.generation, &list_txid).unwrap().unwrap();
        let list_beef = Beef::from_bytes(&list_beef_bytes).unwrap();
        let list_tx = list_beef.find_tx(&list_txid).unwrap();
        assert_eq!(format!("{}.{}", list_tx.inputs[0].prev_txid, list_tx.inputs[0].prev_vout), held_op, "listing tx MUST spend seller held IPT UTXO");
        let list_parent = list_beef.find_tx(&list_tx.inputs[0].prev_txid).unwrap();
        let list_prev_out = &list_parent.outputs[list_tx.inputs[0].prev_vout as usize];
        let Some(crate::bnt_native::ParsedBntScript::Deploy { holder: lh, rules: lr, .. } | crate::bnt_native::ParsedBntScript::Held { holder: lh, rules: lr, .. }) =
            crate::bnt_native::parse_bnt_script_output(&list_prev_out.locking_script)
        else { panic!("expected IPT parent output") };
        crate::bnt_native::verify_bnt_input_sig(list_tx, 0, &list_prev_out.locking_script, 1, &lh, &lr)
            .expect("IPT listing tx input 0 must pass full BRC-253 script verification");

        // 3. Purchase the listed IPT lot via execute_market_purchase -> completes vin 0 with <issuerSig(0x41)> OP_1 <holderSig(0xC3)>!
        let amounts = calculate_market_settlement(2_000).unwrap();
        let intent = create_market_purchase_intent(&deriver, &summary.identity_key, &list_val["listing"], amounts).unwrap();
        let buy_rep = purchase_market_listing(
            &svc,
            &summary,
            &deriver,
            &json!({
                "listing": list_val["listing"],
                "provenance": list_val["provenance"],
                "intent": intent,
            }),
        );
        assert_eq!(buy_rep.status, 200, "IPT market purchase failed: {}", buy_rep.body);
        let buy_val: Value = serde_json::from_str(&buy_rep.body).unwrap();
        let buy_txid = buy_val["txid"].as_str().unwrap().to_string();
        let (_, buy_beef_bytes) = svc.engine.get_tx_source_bytes(&summary.account_id, summary.generation, &buy_txid).unwrap().unwrap();
        let buy_beef = Beef::from_bytes(&buy_beef_bytes).unwrap();
        let buy_tx = buy_beef.find_tx(&buy_txid).unwrap();
        let buy_parent = buy_beef.find_tx(&buy_tx.inputs[0].prev_txid).unwrap();
        let buy_prev_out = &buy_parent.outputs[buy_tx.inputs[0].prev_vout as usize];
        let Some(crate::bnt_native::ParsedBntScript::Held { holder: bh, rules: br, .. }) =
            crate::bnt_native::parse_bnt_script_output(&buy_prev_out.locking_script)
        else { panic!("expected IPT listed lot output") };
        crate::bnt_native::verify_bnt_input_sig(buy_tx, 0, &buy_prev_out.locking_script, 1, &bh, &br)
            .expect("IPT purchase tx input 0 must pass full BRC-253 script verification");

        // 4. List change lot (160 units -> list 30) and cancel via cancel_market_listing!
        let change_op = format!("{list_txid}.2");
        let list2_rep = create_market_listing_advert(
            &svc,
            &summary,
            &deriver,
            &json!({ "outpoint": change_op, "priceSats": 1_500, "amount": "30", "assetType": "iptft" }),
        );
        assert_eq!(list2_rep.status, 200, "second IPT list failed: {}", list2_rep.body);
        let list2_val: Value = serde_json::from_str(&list2_rep.body).unwrap();
        let list2_outpoint = list2_val["listing"]["outpoint"].as_str().unwrap().to_string();
        let cancel_rep = create_cancel_market_listing_advert(
            &svc,
            &summary,
            &deriver,
            &json!({ "outpoint": list2_outpoint }),
        );
        assert_eq!(cancel_rep.status, 200, "IPT market cancel failed: {}", cancel_rep.body);
        let cancel_txid = serde_json::from_str::<Value>(&cancel_rep.body).unwrap()["txid"].as_str().unwrap().to_string();
        let (_, cancel_beef_bytes) = svc.engine.get_tx_source_bytes(&summary.account_id, summary.generation, &cancel_txid).unwrap().unwrap();
        let cancel_beef = Beef::from_bytes(&cancel_beef_bytes).unwrap();
        let cancel_tx = cancel_beef.find_tx(&cancel_txid).unwrap();
        let cancel_parent = cancel_beef.find_tx(&cancel_tx.inputs[0].prev_txid).unwrap();
        let cancel_prev_out = &cancel_parent.outputs[cancel_tx.inputs[0].prev_vout as usize];
        let Some(crate::bnt_native::ParsedBntScript::Held { holder: ch, rules: cr, .. }) =
            crate::bnt_native::parse_bnt_script_output(&cancel_prev_out.locking_script)
        else { panic!("expected IPT listed lot output on cancel") };
        crate::bnt_native::verify_bnt_input_sig(cancel_tx, 0, &cancel_prev_out.locking_script, 1, &ch, &cr)
            .expect("IPT cancel tx input 0 must pass full BRC-253 script verification");

        // 5. Adversarial: non-issuer wallet MUST fail closed with IPT_COSIGN_REQUIRED when listing unreleased IPT!
        let other_ik = SecretKeyBytes::random().public_key_hex().unwrap();
        let _ = crate::bnt_native::update_ledger(&svc, &summary, |led| {
            for d in &mut led.deploys {
                if d.asset_id == ipt_asset_id {
                    d.fields.iss = vec![other_ik.clone()];
                }
            }
            Ok(())
        });
        let returned_op = format!("{cancel_txid}.0");
        let refused_list = create_market_listing_advert(
            &svc,
            &summary,
            &deriver,
            &json!({ "outpoint": returned_op, "priceSats": 1_000, "amount": "10", "assetType": "iptft" }),
        );
        assert_eq!(refused_list.status, 400);
        assert!(refused_list.body.contains("IPT_COSIGN_REQUIRED"), "unexpected: {}", refused_list.body);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn proven_rejected_blocks_market_listing_before_signing() {
        let rejected = handcash_net::BroadcastVerdict::ProvenRejected {
            provider: "arcade".into(),
            status_code: 466,
            reason: "double spend".into(),
            conflict_txid: None,
            conflict_outpoints: vec![],
        };
        let err = ensure_listing_broadcast_accepted(Some(&rejected), "Market listing")
            .expect_err("ProvenRejected must block listing before signing/ledger mutation");
        assert_eq!(err.status, 400);
        assert!(err.body.contains("MARKET_LISTING_REJECTED"));
        assert!(err.body.contains("double spend"));

        assert!(ensure_listing_broadcast_accepted(None, "Market listing").is_ok());
        assert!(ensure_listing_broadcast_accepted(
            Some(&handcash_net::BroadcastVerdict::Accepted {
                provider: "arcade".into(),
                status_code: 200,
            }),
            "Market token listing"
        )
        .is_ok());
    }
}
