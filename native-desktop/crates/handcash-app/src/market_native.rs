// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust HandCash Market `purchaseMarketListing` handler for the native BRC-100 bridge.
//! Mirrors `src/wallet/brc100Handler.ts`, `src/wallet/marketListing.ts`, and `src/wallet/marketSettlement.ts`.

use crate::brc100_native::normalize_origin_host;
use crate::state::{now_ms, AppServices, LabFeature, SessionSummary};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::signer::address_to_locking_script;
use handcash_engine::PurchaseMarketListingRequest;
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    anyone_private_key, compress_point, p2pkh_address_from_pubkey, parse_public_key_hex,
    sign_ecdsa_compact, verify_ecdsa_der, Counterparty, KeyDeriver, SecretKeyBytes,
};
use handcash_shell::bridge_protocol::BridgeReply;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

pub const MARKET_FEE_IDENTITY_KEY: &str =
    "0365ee5b1907426b54e10ef9e4474c26f12329e67bdc63657ec61e9ed9c230b43d";
pub const MARKET_FEE_PAY_TO_ADDRESS: &str = "17M4gYpygf4GvbFuS65z4fV6712t9Kth4Y";
pub const MARKET_FEE_BASIS_POINTS: u64 = 500;
pub const MARKET_OFFER_DEPOSIT_SATS: u64 = 1;
pub const MARKET_PURCHASE_INTENT_PROTOCOL: &str = "HandCash-Market-Purchase-Intent-v1";
pub const MARKET_RECORD_SIGNATURE_PROTOCOL: (u8, &str) = (2, "1sat market record");
pub const MARKET_RECORD_SIGNATURE_KEY_ID: &str = "1";
pub const MARKET_SETTLEMENT_VERSION: u64 = 2;
pub const SELLER_SIGHASH_BYTE: u8 = 0xc3;
const PUBLIC_BRC_CLOUD_ORIGIN: &str = "https://brc-cloud.bcryderman.workers.dev";
const LISTING_DETAIL_TIMEOUT_SECS: u64 = 8;
const INTENT_TTL_MS: i64 = 15 * 60_000;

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
pub fn is_market_listing_origin(services: &AppServices, origin: &str) -> bool {
    let host = normalize_origin_host(origin);
    let bare = host.split(':').next().unwrap_or(&host).to_ascii_lowercase();
    if bare == "localhost" || bare == "127.0.0.1" {
        return services.lab_enabled(LabFeature::LocalHandCashHosts);
    }
    matches!(
        bare.as_str(),
        "handcash.io"
            | "www.handcash.io"
            | "market.handcash.io"
            | "preprod-market.handcash.io"
            | "market-v2.handcash.io"
            | "handcash-market-v2.pages.dev"
            | "brc-cloud.bcryderman.workers.dev"
    )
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
    let derived = p2pkh_address_from_pubkey(&compressed, false);
    if derived != MARKET_FEE_PAY_TO_ADDRESS {
        return Err(err_reply(
            400,
            "MARKET_FEE_ADDRESS_MISMATCH",
            "Listing fee identity does not derive the configured market address.",
        ));
    }
    Ok(derived)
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
    if let Some(asset_type) = listing.get("assetType").and_then(Value::as_str) {
        if asset_type != "ordinal" {
            return None;
        }
    }
    let unlocks = listing.get("settlementUnlocks")?;
    if unlocks.get("version").and_then(Value::as_u64) != Some(MARKET_SETTLEMENT_VERSION) {
        return None;
    }
    if unlocks.get("layout").and_then(Value::as_str) != Some("ordinal-v2") {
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
    services: &AppServices,
    summary: &SessionSummary,
    origin: &str,
    body: &Value,
) -> Result<(), BridgeReply> {
    if !is_market_listing_origin(services, origin) {
        return Err(err_reply(
            403,
            "MARKET_ORIGIN_DENIED",
            "Market listing is only available to HandCash market hosts.",
        ));
    }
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
    if let Some(asset_type) = listing.get("assetType").and_then(Value::as_str) {
        if asset_type != "ordinal" {
            return Err(err_reply(
                400,
                "MARKET_ASSET_UNSUPPORTED",
                "Only 1Sat item listings can be bought.",
            ));
        }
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
        .ok_or_else(|| err_reply(400, "ITEM_ORIGIN_UNPROVEN", "Missing BRC-150 provenance"))?;
    if provenance.get("version").and_then(Value::as_u64) != Some(2) {
        return Err(err_reply(
            400,
            "ITEM_ORIGIN_UNPROVEN",
            "Listing provenance must be BRC-150 v2.",
        ));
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
    let Some(provenance) = body.get("provenance").filter(|v| v.is_object()) else {
        return err_reply(400, "ITEM_ORIGIN_UNPROVEN", "Missing BRC-150 provenance");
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

    let listing = services
        .engine
        .runtime_handle()
        .block_on(hydrate_market_listing_for_purchase(raw_listing, amounts, &item_txid));

    let Some((item_unlock_hex, offer_unlock_hex)) =
        listing_has_buyer_completable_settlement(&listing, Some(amounts))
    else {
        return err_reply(
            400,
            "MARKET_SELLER_TIMEOUT",
            "This listing was signed by an older wallet and cannot be bought safely. Ask the seller to list it again. Nothing was charged.",
        );
    };
    let Ok(item_unlocking_script) = decode_hex(&item_unlock_hex) else {
        return err_reply(400, "INVALID_PARAM", "Invalid listing itemUnlockingScript hex");
    };
    let Ok(offer_unlocking_script) = decode_hex(&offer_unlock_hex) else {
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

    let Some(listing_beef) = overlay_listing_beef_bytes(&listing, &item_txid) else {
        return err_reply(
            400,
            "MISSING_LISTING_BEEF",
            "Listing BEEF is unavailable for settlement.",
        );
    };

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

    let sent = services.engine.runtime_handle().block_on(async {
        let _ = services.seed_engine_from_toolbox_if_empty(summary).await;
        crate::native_services::ensure_holding_fresh(services).await?;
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
    });

    match sent {
        Ok(res) => {
            let now = now_ms();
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
                        "outpoint": format!("{}.1", res.txid),
                    },
                    "at": now,
                }),
            );
            let beef_nums: Vec<u8> = res.atomic_beef;
            json_reply(
                200,
                json!({
                    "saleId": intent.intent_id,
                    "status": "broadcast",
                    "txid": res.txid,
                    "intent": intent,
                    "beef": beef_nums,
                }),
            )
        }
        Err(err) => {
            let code = if err.to_ascii_lowercase().contains("insufficient") {
                "INSUFFICIENT_FUNDS"
            } else {
                "MARKET_PURCHASE_FAILED"
            };
            err_reply(400, code, &err)
        }
    }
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
        let prov = json!({"version": 2, "origin": "x"});
        let (h, _) = hash_market_provenance(&prov).unwrap();
        let listing = sample_listing(1_000, &h);
        assert_eq!(validate_market_fee_terms(&listing).unwrap(), MARKET_FEE_PAY_TO_ADDRESS);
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
}
