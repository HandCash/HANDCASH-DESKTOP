// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust BRC-254 §10 Direct Offers for open BNT assets
//! (`createDirectOffer`, `buyDirectOffer`, `cancelDirectOffer`,
//! `collectDirectOfferProceeds`, `listDirectOffers`).

use crate::bnt_native::{
    bnt_activity_image_url, bnt_asset_id, bnt_basket, bnt_held_lock,
    bnt_utxo_derivation_json, deploy_matches_asset_id, derive_holder_privkey,
    derive_holder_privkey_for_row, derive_holder_pub, fresh_derivation, is_bnt_asset_id,
    is_countersigned_asset_id, load_effective_ledger, load_ledger, parse_bnt_script_output,
    parse_positive_u64, resolve_local_ipt_spend_auth, update_ledger, BntDeployFields, BntKind,
    BntMode, ParsedBntScript, ResolvedIptAuth, StoredBntDeploy, StoredBntRow,
};
use crate::state::{now_ms, AppServices, SessionSummary};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::signer::{
    address_to_locking_script, bip143_sighash, push_script_data, SIGHASH_ANYONECANPAY,
    SIGHASH_FORKID, SIGHASH_SINGLE,
};
use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
use handcash_engine::{
    CustomInputAuth, CustomTxInput, ExecuteCustomInputsTxRequest, SendOutputSpec,
};
use handcash_primitives::encoding::{decode_hex, encode_hex};
use handcash_primitives::keys::{
    p2pkh_address_from_pubkey, sign_ecdsa_der, verify_ecdsa_der, Counterparty, KeyDeriver,
    SecretKeyBytes,
};
use handcash_shell::bridge_protocol::BridgeReply;
use handcash_storage::{NewOutputSpec, UtxoRecord, UtxoState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const DIRECT_OFFER_PROTOCOL: &str = "handcash-direct-offer";
pub const DIRECT_OFFER_VERSION: u8 = 1;
pub const DIRECT_OFFER_BASKET: &str = "direct-offers";
pub const DIRECT_OFFER_MIN_SATS: u64 = 1;
const SELLER_SIGHASH_BYTE: u8 = (SIGHASH_SINGLE | SIGHASH_ANYONECANPAY | SIGHASH_FORKID) as u8; // 0xC3
const BRC29_PROTOCOL: (u8, &str) = (2, "3241645161d8");
const DIRECT_OFFERS_KEY_PREFIX: &str = "handcash.directOffers.v1";

fn ensure_offer_broadcast_accepted(
    verdict: Option<&handcash_net::BroadcastVerdict>,
) -> Result<(), DirectOfferRefusal> {
    crate::native_services::reject_if_proven_rejected(verdict, "Direct offer")
        .map_err(|msg| DirectOfferRefusal::new("BROADCAST_REJECTED", msg))
}

#[derive(Debug, Clone)]
pub struct DirectOfferRefusal {
    pub code: &'static str,
    pub message: String,
}

impl DirectOfferRefusal {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn to_reply(&self) -> BridgeReply {
        BridgeReply {
            status: 400,
            body: json!({
                "status": "error",
                "code": self.code,
                "description": self.message,
            })
            .to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedRemittance {
    derivation_prefix: String,
    derivation_suffix: String,
    sender_identity_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedWantAssetRemittance {
    asset_id: String,
    basket: String,
    amount: u64,
    locking_script_hex: String,
    derivation_prefix: String,
    derivation_suffix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sym: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dec: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredDirectOfferRecord {
    offer: Value,
    offer_id: String,
    role: String,  // "seller" | "buyer"
    state: String, // "listed" | "sold" | "collected" | "cancelled"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sold_txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    collect_txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancel_txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lot_remittance: Option<SavedRemittance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pay_to_remittance: Option<SavedRemittance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    want_asset_remittance: Option<SavedWantAssetRemittance>,
    updated_at: i64,
}

impl StoredDirectOfferRecord {
    fn to_public_json(&self) -> Value {
        let mut obj = json!({
            "offer": self.offer,
            "role": self.role,
            "state": self.state,
            "updatedAt": self.updated_at,
        });
        if let Some(ref txid) = self.sold_txid {
            obj["soldTxid"] = Value::String(txid.clone());
        }
        if let Some(ref txid) = self.collect_txid {
            obj["collectTxid"] = Value::String(txid.clone());
        }
        if let Some(ref txid) = self.cancel_txid {
            obj["cancelTxid"] = Value::String(txid.clone());
        }
        obj
    }
}

fn storage_key(summary: &SessionSummary) -> String {
    format!(
        "{DIRECT_OFFERS_KEY_PREFIX}:{}:{}",
        summary.chain,
        summary.identity_key.to_ascii_lowercase()
    )
}

fn load_records(services: &AppServices, summary: &SessionSummary) -> Vec<StoredDirectOfferRecord> {
    services
        .durable
        .get(&storage_key(summary))
        .and_then(|raw| serde_json::from_str::<Vec<StoredDirectOfferRecord>>(&raw).ok())
        .unwrap_or_default()
}

fn upsert_record(
    services: &AppServices,
    summary: &SessionSummary,
    record: StoredDirectOfferRecord,
) -> Result<(), String> {
    let key = storage_key(summary);
    services
        .durable
        .update_json::<Vec<StoredDirectOfferRecord>, _, _>(&key, Vec::new, |records| {
            records.retain(|r| !(r.offer_id == record.offer_id && r.role == record.role));
            records.push(record);
            Ok(())
        })
}

fn normalize_offer_id(raw: &str) -> Option<(String, String, u32)> {
    let norm = raw.trim().to_ascii_lowercase().replace('_', ".");
    let (txid, vout_str) = norm.split_once('.')?;
    if txid.len() != 64 || !txid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let vout = vout_str.parse::<u32>().ok()?;
    Some((format!("{txid}.{vout}"), txid.to_string(), vout))
}

fn is_compressed_pubkey_hex(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 66
        && b[0] == b'0'
        && (b[1] == b'2' || b[1] == b'3')
        && b.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Clone)]
enum ParsedWantRequest {
    Sats { sats: u64 },
    Asset {
        wire_kind: String, // "token" or "asset"
        asset_id: String,
        amount: u64,
        mode: BntMode,
        deploy_fields: Option<BntDeployFields>,
        want_linkage: Option<Value>,
        sym: Option<String>,
        dec: Option<u8>,
    },
}

struct CreatePlan {
    asset_id: String,
    amount: u64,
    deploy: StoredBntDeploy,
    chosen: Vec<StoredBntRow>,
    row_senders: HashMap<String, String>,
    want: ParsedWantRequest,
}

fn plan_create_direct_offer(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<CreatePlan, DirectOfferRefusal> {
    let give = body
        .get("give")
        .and_then(Value::as_object)
        .ok_or_else(|| DirectOfferRefusal::new("invalid-offer", "give object is required."))?;
    let raw_id = give
        .get("tokenId")
        .or_else(|| give.get("assetId"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if raw_id.is_empty() {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "give.tokenId (or give.assetId) is required.",
        ));
    }
    let ledger = load_effective_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &raw_id))
        .cloned()
        .ok_or_else(|| DirectOfferRefusal::new("not-held", "This wallet does not know that asset."))?;
    let script_give_id = bnt_asset_id(&deploy.txid, deploy.vout as u8)
        .map_err(|r| DirectOfferRefusal::new("invalid-offer", r.message))?;
    let amount = parse_positive_u64(give.get("amount"), "give.amount")
        .map_err(|_| DirectOfferRefusal::new("bad-amount", "Offer amounts must be positive whole units."))?;
    if deploy.fields.kind == BntKind::Item && amount != 1 {
        return Err(DirectOfferRefusal::new(
            "bad-amount",
            "An item moves whole: amount must be 1.",
        ));
    }

    let want_obj = body
        .get("want")
        .and_then(Value::as_object)
        .ok_or_else(|| DirectOfferRefusal::new("invalid-offer", "want object is required."))?;
    let want_kind = want_obj
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let want = match want_kind {
        "sats" => {
            let sats = parse_positive_u64(want_obj.get("sats"), "want.sats").map_err(|_| {
                DirectOfferRefusal::new("bad-amount", "want.sats must be at least 1 satoshi.")
            })?;
            if sats < DIRECT_OFFER_MIN_SATS {
                return Err(DirectOfferRefusal::new(
                    "bad-amount",
                    "want.sats must be at least 1 satoshi.",
                ));
            }
            ParsedWantRequest::Sats { sats }
        }
        "token" | "asset" => {
            let want_id = want_obj
                .get("tokenId")
                .or_else(|| want_obj.get("assetId"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if want_id.is_empty() {
                return Err(DirectOfferRefusal::new(
                    "invalid-offer",
                    "want.tokenId (or want.assetId) is required.",
                ));
            }
            if want_id == raw_id {
                return Err(DirectOfferRefusal::new(
                    "same-token",
                    "An offer must exchange two different assets.",
                ));
            }
            if !is_bnt_asset_id(&want_id) && !is_countersigned_asset_id(&want_id) {
                return Err(DirectOfferRefusal::new(
                    "invalid-offer",
                    "want.tokenId must be a 40-hex BNT asset id or IPT outpoint.",
                ));
            }
            let known_deploy = ledger.deploys.iter().find(|d| deploy_matches_asset_id(d, &want_id));
            let want_linkage = want_obj.get("wantLinkage").filter(|v| {
                v.as_object().is_some_and(|o| !o.is_empty())
                    || v.as_array().is_some_and(|a| !a.is_empty())
            }).cloned();
            let want_mode = known_deploy
                .map(|d| d.fields.mode)
                .unwrap_or_else(|| if is_countersigned_asset_id(&want_id) && !is_bnt_asset_id(&want_id) { BntMode::Countersign } else { BntMode::Open });
            if want_mode == BntMode::Countersign && want_linkage.is_none() {
                return Err(DirectOfferRefusal::new(
                    "countersigned-want",
                    "A direct offer cannot ask for a countersigned IPT asset without issuer linkage.",
                ));
            }
            let want_id = known_deploy
                .and_then(|d| bnt_asset_id(&d.txid, d.vout as u8).ok())
                .unwrap_or(want_id);
            let want_amount = parse_positive_u64(want_obj.get("amount"), "want.amount")
                .map_err(|_| {
                    DirectOfferRefusal::new("bad-amount", "Offer amounts must be positive whole units.")
                })?;
            let sym = want_obj
                .get("sym")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| known_deploy.and_then(|d| d.fields.sym.clone()));
            let dec = want_obj
                .get("dec")
                .and_then(Value::as_u64)
                .map(|n| n as u8)
                .or_else(|| known_deploy.and_then(|d| d.fields.dec));
            ParsedWantRequest::Asset {
                wire_kind: want_kind.to_string(),
                asset_id: want_id,
                amount: want_amount,
                mode: want_mode,
                deploy_fields: known_deploy.map(|d| d.fields.clone()),
                want_linkage,
                sym,
                dec,
            }
        }
        _ => {
            return Err(DirectOfferRefusal::new(
                "invalid-offer",
                "want.kind must be 'sats', 'token', or 'asset'.",
            ));
        }
    };

    let mut held: Vec<StoredBntRow> = ledger
        .rows
        .iter()
        .filter(|r| {
            !r.spent
                && (r.asset_id == deploy.asset_id || r.asset_id == script_give_id)
                && r.form != "authority"
                && r.basket != DIRECT_OFFER_BASKET
                && r.amount > 0
        })
        .cloned()
        .collect();
    held.sort_by(|a, b| b.amount.cmp(&a.amount).then_with(|| a.outpoint.cmp(&b.outpoint)));
    let mut chosen = Vec::new();
    let mut sum: u64 = 0;
    for row in held {
        if sum >= amount {
            break;
        }
        sum = sum.saturating_add(row.amount);
        chosen.push(row);
    }
    if sum < amount {
        return Err(DirectOfferRefusal::new(
            "INSUFFICIENT_FUNDS",
            format!("This wallet holds less than {amount} units of that asset."),
        ));
    }

    Ok(CreatePlan {
        asset_id: script_give_id,
        amount,
        deploy,
        chosen,
        row_senders: ledger.row_senders,
        want,
    })
}

/// Parse a single-push unlocking script (`<sig || sighash>`) and return `(der_sig, sighash_byte)`.
fn parse_single_push_sig(unlock_script: &[u8]) -> Option<(&[u8], u8)> {
    if unlock_script.len() < 3 {
        return None;
    }
    let (push_len, header_len) = match unlock_script[0] {
        1..=75 => (unlock_script[0] as usize, 1usize),
        0x4c => (*unlock_script.get(1)? as usize, 2usize),
        _ => return None,
    };
    if unlock_script.len() != header_len + push_len || push_len < 2 {
        return None;
    }
    let data = &unlock_script[header_len..];
    let sighash = *data.last()?;
    Some((&data[..data.len() - 1], sighash))
}

/// Verify a seller's `0xC3` (`SIGHASH_SINGLE|ANYONECANPAY|FORKID`) unlock on `vin 0` against `vout 0`.
fn verify_seller_0xc3_unlock(
    offer_txid: &str,
    offer_vout: u32,
    lot_locking_script: &[u8],
    seller_unlock_script: &[u8],
    price_sats: u64,
    price_locking_script: &[u8],
) -> Result<(), DirectOfferRefusal> {
    let Some((der_sig, sighash)) = parse_single_push_sig(seller_unlock_script) else {
        return Err(DirectOfferRefusal::new(
            "unbound-signature",
            "The offer signature is malformed or not a single checksig push.",
        ));
    };
    if sighash != SELLER_SIGHASH_BYTE {
        return Err(DirectOfferRefusal::new(
            "unbound-signature",
            "The offer signature does not use SIGHASH_SINGLE|ANYONECANPAY|FORKID (0xC3).",
        ));
    }
    let holder_pub = match parse_bnt_script_output(lot_locking_script) {
        Some(ParsedBntScript::Held { holder, .. }) => holder,
        _ => {
            return Err(DirectOfferRefusal::new(
                "invalid-offer",
                "Listed lot locking script is not a valid BNT/IPT held script.",
            ));
        }
    };
    let skeleton = Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: offer_txid.to_ascii_lowercase(),
            prev_vout: offer_vout,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            satoshis: price_sats,
            locking_script: price_locking_script.to_vec(),
        }],
        lock_time: 0,
    };
    let digest = bip143_sighash(
        &skeleton,
        0,
        lot_locking_script,
        1,
        SIGHASH_SINGLE | SIGHASH_ANYONECANPAY | SIGHASH_FORKID,
    )
    .map_err(|_| {
        DirectOfferRefusal::new("unbound-signature", "Failed to compute offer sighash.")
    })?;
    let valid = verify_ecdsa_der(&holder_pub, &digest, der_sig).unwrap_or(false);
    if !valid {
        return Err(DirectOfferRefusal::new(
            "unbound-signature",
            "The offer signature does not verify against the seller payout.",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum ParsedOfferWant {
    Sats {
        sats: u64,
        price_locking_script: Vec<u8>,
    },
    Asset {
        asset_id: String,
        amount: u64,
        mode: BntMode,
        locking_script: Vec<u8>,
        sym: Option<String>,
        dec: Option<u8>,
    },
}

struct ValidatedOffer {
    raw_offer: Value,
    offer_id: String,
    offer_txid: String,
    offer_vout: u32,
    seller: String,
    give_asset_id: String,
    give_amount: u64,
    give_filing: String,
    give_sym: Option<String>,
    give_dec: Option<u8>,
    want: ParsedOfferWant,
    seller_unlock_script: Vec<u8>,
    beef_bytes: Option<Vec<u8>>,
}

fn parse_and_validate_offer(body: &Value) -> Result<ValidatedOffer, DirectOfferRefusal> {
    let offer = body
        .get("offer")
        .and_then(Value::as_object)
        .ok_or_else(|| DirectOfferRefusal::new("invalid-offer", "offer object is required."))?;
    if offer.get("protocol").and_then(Value::as_str) != Some(DIRECT_OFFER_PROTOCOL) {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "Invalid direct offer protocol.",
        ));
    }
    if offer.get("v").and_then(Value::as_u64) != Some(DIRECT_OFFER_VERSION as u64) {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "Unsupported direct offer version.",
        ));
    }
    let raw_offer_id = offer
        .get("offerId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some((offer_id, offer_txid, offer_vout)) = normalize_offer_id(raw_offer_id) else {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "offerId must be <txid>.<vout>.",
        ));
    };
    let seller = offer
        .get("seller")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_compressed_pubkey_hex(&seller) {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "offer.seller must be a compressed public key.",
        ));
    }
    let pay_to = offer
        .get("payTo")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let pay_to_script = address_to_locking_script(&pay_to).map_err(|_| {
        DirectOfferRefusal::new("invalid-offer", "offer.payTo is not a valid address.")
    })?;

    let give = offer
        .get("give")
        .and_then(Value::as_object)
        .ok_or_else(|| DirectOfferRefusal::new("invalid-offer", "offer.give is required."))?;
    let give_asset_id = give
        .get("tokenId")
        .or_else(|| give.get("assetId"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_bnt_asset_id(&give_asset_id) {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "offer.give must name a 40-hex BNT asset id.",
        ));
    }
    let give_amount = parse_positive_u64(give.get("amount"), "give.amount")
        .map_err(|_| DirectOfferRefusal::new("bad-amount", "Invalid give amount."))?;
    let give_script_hex = give
        .get("lockingScript")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let give_locking_script = decode_hex(give_script_hex).map_err(|_| {
        DirectOfferRefusal::new("invalid-offer", "Invalid offer.give.lockingScript hex.")
    })?;
    let (parsed_mode, parsed_id, parsed_amt) = match parse_bnt_script_output(&give_locking_script) {
        Some(ParsedBntScript::Held { mode, asset_id, amount, .. }) => (mode, asset_id, amount),
        _ => {
            return Err(DirectOfferRefusal::new(
                "invalid-offer",
                "offer.give.lockingScript is not a valid BNT/IPT held script.",
            ));
        }
    };
    if parsed_id != give_asset_id || parsed_amt != give_amount {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "offer.give.lockingScript does not match assetId or amount.",
        ));
    }
    // Enforce optional direct-offer expiry (`HC-S22-02`, `HC-S22-05`).
    if let Some(exp_val) = offer.get("expiresAt") {
        if !exp_val.is_null() {
            let exp_ms = exp_val.as_i64().ok_or_else(|| {
                DirectOfferRefusal::new("invalid-offer", "offer.expiresAt must be an integer millisecond timestamp.")
            })?;
            if exp_ms <= 0 {
                return Err(DirectOfferRefusal::new("invalid-offer", "offer.expiresAt must be positive."));
            }
            if exp_ms <= now_ms() {
                return Err(DirectOfferRefusal::new("offer-expired", "This direct offer has expired."));
            }
        }
    }
    let give_filing = match give.get("filing") {
        None | Some(Value::Null) => {
            if parsed_mode == BntMode::Countersign { "iptft".to_string() } else { "bntft".to_string() }
        }
        Some(Value::String(s)) if matches!(s.trim(), "bntft" | "bntnft" | "iptft" | "iptnft") => {
            s.trim().to_string()
        }
        _ => {
            return Err(DirectOfferRefusal::new(
                "invalid-offer",
                "offer.give.filing must be bntft, bntnft, iptft, or iptnft.",
            ));
        }
    };
    if give_filing.starts_with("ipt") != (parsed_mode == BntMode::Countersign) {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "offer.give.filing does not match lockingScript mode.",
        ));
    }
    let give_sym = give
        .get("sym")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let give_dec = match give.get("dec") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let d = v.as_u64().ok_or_else(|| {
                DirectOfferRefusal::new("invalid-offer", "offer.give.dec must be 0..=18.")
            })?;
            if d > 18 {
                return Err(DirectOfferRefusal::new("invalid-offer", "offer.give.dec must be 0..=18."));
            }
            Some(d as u8)
        }
    };

    let want_obj = offer
        .get("want")
        .and_then(Value::as_object)
        .ok_or_else(|| DirectOfferRefusal::new("invalid-offer", "offer.want is required."))?;
    let want_kind = want_obj
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let (want, price_sats, price_script) = match want_kind {
        "sats" => {
            let sats = parse_positive_u64(want_obj.get("sats"), "want.sats")
                .map_err(|_| DirectOfferRefusal::new("bad-amount", "Invalid want.sats."))?;
            (
                ParsedOfferWant::Sats {
                    sats,
                    price_locking_script: pay_to_script.clone(),
                },
                sats,
                pay_to_script,
            )
        }
        "token" | "asset" => {
            let want_id = want_obj
                .get("tokenId")
                .or_else(|| want_obj.get("assetId"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if !is_bnt_asset_id(&want_id) {
                return Err(DirectOfferRefusal::new(
                    "invalid-offer",
                    "offer.want must name a 40-hex BNT asset id.",
                ));
            }
            if want_id == give_asset_id {
                return Err(DirectOfferRefusal::new(
                    "same-token",
                    "An offer must exchange two different assets.",
                ));
            }
            let want_amount = parse_positive_u64(want_obj.get("amount"), "want.amount")
                .map_err(|_| DirectOfferRefusal::new("bad-amount", "Invalid want.amount."))?;
            let want_script_hex = want_obj
                .get("lockingScript")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let want_locking_script = decode_hex(want_script_hex).map_err(|_| {
                DirectOfferRefusal::new("invalid-offer", "Invalid offer.want.lockingScript hex.")
            })?;
            let (w_mode, w_id, w_amt) = match parse_bnt_script_output(&want_locking_script) {
                Some(ParsedBntScript::Held { mode, asset_id, amount, .. }) => (mode, asset_id, amount),
                _ => {
                    return Err(DirectOfferRefusal::new(
                        "invalid-offer",
                        "offer.want.lockingScript is not a valid BNT/IPT held script.",
                    ));
                }
            };
            if w_id != want_id || w_amt != want_amount {
                return Err(DirectOfferRefusal::new(
                    "invalid-offer",
                    "offer.want.lockingScript does not match assetId or amount.",
                ));
            }
            if w_mode == BntMode::Countersign {
                let has_linkage = want_obj.get("wantLinkage").is_some_and(|v| {
                    v.as_object().is_some_and(|o| !o.is_empty())
                        || v.as_array().is_some_and(|a| !a.is_empty())
                });
                if !has_linkage {
                    return Err(DirectOfferRefusal::new(
                        "countersigned-want",
                        "A direct offer cannot ask for a countersigned IPT asset without issuer linkage.",
                    ));
                }
            }
            let sym = want_obj
                .get("sym")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let dec = match want_obj.get("dec") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let d = v.as_u64().ok_or_else(|| {
                        DirectOfferRefusal::new("invalid-offer", "offer.want.dec must be 0..=18.")
                    })?;
                    if d > 18 {
                        return Err(DirectOfferRefusal::new(
                            "invalid-offer",
                            "offer.want.dec must be 0..=18.",
                        ));
                    }
                    Some(d as u8)
                }
            };
            (
                ParsedOfferWant::Asset {
                    asset_id: want_id,
                    amount: want_amount,
                    mode: w_mode,
                    locking_script: want_locking_script.clone(),
                    sym,
                    dec,
                },
                1,
                want_locking_script,
            )
        }
        _ => {
            return Err(DirectOfferRefusal::new(
                "invalid-offer",
                "Unsupported offer.want.kind.",
            ));
        }
    };

    let unlock_hex = offer
        .get("sellerUnlockingScript")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let seller_unlock_script = decode_hex(unlock_hex).map_err(|_| {
        DirectOfferRefusal::new("unbound-signature", "Invalid sellerUnlockingScript hex.")
    })?;
    verify_seller_0xc3_unlock(
        &offer_txid,
        offer_vout,
        &give_locking_script,
        &seller_unlock_script,
        price_sats,
        &price_script,
    )?;

    let beef_bytes = match offer.get("beefB64").and_then(Value::as_str).map(str::trim) {
        Some(b64) if !b64.is_empty() => {
            let bytes = BASE64.decode(b64).map_err(|_| {
                DirectOfferRefusal::new("DIRECT_OFFER_UNPROVEN", "Invalid offer.beefB64.")
            })?;
            let parsed = Beef::from_bytes(&bytes).map_err(|_| {
                DirectOfferRefusal::new("DIRECT_OFFER_UNPROVEN", "Malformed offer BEEF.")
            })?;
            let parent = parsed.find_tx(&offer_txid).ok_or_else(|| {
                DirectOfferRefusal::new("DIRECT_OFFER_UNPROVEN", "Offer BEEF is missing the listed transaction.")
            })?;
            let prev_out = parent.outputs.get(offer_vout as usize).ok_or_else(|| {
                DirectOfferRefusal::new("DIRECT_OFFER_UNPROVEN", "Offer lot vout out of range in BEEF.")
            })?;
            if prev_out.satoshis != 1 || prev_out.locking_script != give_locking_script {
                return Err(DirectOfferRefusal::new(
                    "DIRECT_OFFER_SHAPE_MISMATCH",
                    "Offer lot in BEEF does not match offer.give.lockingScript.",
                ));
            }
            if let Some(deploy_str) = offer.get("deploy").and_then(Value::as_str) {
                let norm_dep = deploy_str.trim().to_ascii_lowercase().replace('.', "_");
                if let Some((dtxid, dvout_s)) = norm_dep.split_once('_') {
                    if let Ok(dvout) = dvout_s.parse::<u32>() {
                        let mut txs_map: std::collections::HashMap<String, Transaction> = std::collections::HashMap::new();
                        for entry in parsed.txs.values() {
                            if let Some(ref tx) = entry.tx {
                                if let Ok(tid) = tx.txid_hex() {
                                    txs_map.insert(tid, tx.clone());
                                }
                            }
                        }
                        if txs_map.contains_key(dtxid) {
                            crate::bnt_native::walk_bnt_ancestry(&offer_txid, dtxid, dvout, &txs_map).map_err(|e| {
                                DirectOfferRefusal::new("DIRECT_OFFER_UNPROVEN", format!("Offer BRC-255 provenance failed: {e}"))
                            })?;
                        }
                    }
                }
            }
            Some(bytes)
        }
        _ => None,
    };

    Ok(ValidatedOffer {
        raw_offer: Value::Object(offer.clone()),
        offer_id,
        offer_txid,
        offer_vout,
        seller,
        give_asset_id,
        give_amount,
        give_filing,
        give_sym,
        give_dec,
        want,
        seller_unlock_script,
        beef_bytes,
    })
}

// ── Preflight checks (run BEFORE consent prompt) ───────────────────────────

pub fn preflight_create_direct_offer(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(), DirectOfferRefusal> {
    plan_create_direct_offer(services, summary, body).map(|_| ())
}

pub fn preflight_buy_direct_offer(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(), DirectOfferRefusal> {
    let validated = parse_and_validate_offer(body)?;
    let records = load_records(services, summary);
    if let Some(seller_rec) = records
        .iter()
        .find(|r| r.offer_id == validated.offer_id && r.role == "seller")
    {
        if seller_rec.state != "listed" {
            return Err(DirectOfferRefusal::new(
                "offer-not-listed",
                "This offer is no longer listed.",
            ));
        }
    }
    if let ParsedOfferWant::Asset {
        ref asset_id,
        amount,
        ..
    } = validated.want
    {
        let ledger = load_effective_ledger(services, summary);
        let avail: u64 = ledger
            .rows
            .iter()
            .filter(|r| {
                !r.spent
                    && r.asset_id == *asset_id
                    && r.form != "authority"
                    && r.basket != DIRECT_OFFER_BASKET
            })
            .map(|r| r.amount)
            .sum();
        if avail < amount {
            return Err(DirectOfferRefusal::new(
                "INSUFFICIENT_FUNDS",
                format!("This wallet holds less than {amount} units of the wanted token."),
            ));
        }
    }
    Ok(())
}

pub fn preflight_cancel_direct_offer(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(), DirectOfferRefusal> {
    let raw_id = body
        .get("offerId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some((offer_id, _, _)) = normalize_offer_id(raw_id) else {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "offerId must be <txid>.<vout>.",
        ));
    };
    let records = load_records(services, summary);
    let Some(rec) = records
        .iter()
        .find(|r| r.offer_id == offer_id && r.role == "seller")
    else {
        return Err(DirectOfferRefusal::new(
            "not-seller",
            "Only the wallet that listed this offer can cancel it.",
        ));
    };
    if rec.state != "listed" {
        return Err(DirectOfferRefusal::new(
            "offer-not-listed",
            "This offer is no longer listed.",
        ));
    }
    Ok(())
}

pub fn preflight_collect_direct_offer_proceeds(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(), DirectOfferRefusal> {
    let raw_id = body
        .get("offerId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some((offer_id, _, _)) = normalize_offer_id(raw_id) else {
        return Err(DirectOfferRefusal::new(
            "invalid-offer",
            "offerId must be <txid>.<vout>.",
        ));
    };
    let records = load_records(services, summary);
    if !records
        .iter()
        .any(|r| r.offer_id == offer_id && r.role == "seller")
    {
        return Err(DirectOfferRefusal::new(
            "not-seller",
            "Only the wallet that listed this offer can collect its proceeds.",
        ));
    }
    Ok(())
}

// ── Dispatch handlers ──────────────────────────────────────────────────────

pub fn list_direct_offers(services: &AppServices, summary: &SessionSummary) -> BridgeReply {
    let mut records = load_records(services, summary);
    records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let offers: Vec<Value> = records.iter().map(StoredDirectOfferRecord::to_public_json).collect();
    BridgeReply {
        status: 200,
        body: json!({ "offers": offers }).to_string(),
    }
}

pub fn create_direct_offer(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let plan = match plan_create_direct_offer(services, summary, body) {
        Ok(p) => p,
        Err(r) => return r.to_reply(),
    };
    let total_in_units: u64 = plan.chosen.iter().map(|r| r.amount).sum();
    let change_units = total_in_units.saturating_sub(plan.amount);
    let filing = bnt_basket(plan.deploy.fields.kind, plan.deploy.fields.mode);

    // Fresh BNT holder key for the listed lot (vout 0).
    let lot_rnd = SecretKeyBytes::random();
    let (lot_prefix, lot_suffix) = (
        BASE64.encode(&lot_rnd.as_bytes()[..16]),
        BASE64.encode(&lot_rnd.as_bytes()[16..32]),
    );
    let lot_holder_privkey =
        match derive_holder_privkey(deriver, plan.deploy.fields.mode, &lot_prefix, &lot_suffix) {
            Ok(k) => k,
            Err(r) => return r.to_reply(),
        };
    let lot_holder_pub = match lot_holder_privkey.public_key_compressed() {
        Ok(p) => p,
        Err(e) => {
            return DirectOfferRefusal::new("SIGN_FAILED", format!("Lot pubkey failed: {e}")).to_reply()
        }
    };
    let lot_locking_script = match bnt_held_lock(
        &plan.asset_id,
        plan.amount,
        &plan.deploy.fields,
        &lot_holder_pub,
    ) {
        Ok(s) => s,
        Err(r) => return r.to_reply(),
    };

    // Fresh BRC-29 payout address for the seller (`offer.payTo`).
    let rnd = SecretKeyBytes::random();
    let payout_prefix = BASE64.encode(&rnd.as_bytes()[..12]);
    let payout_suffix = BASE64.encode(&rnd.as_bytes()[12..24]);
    let payout_key_id = format!("{payout_prefix} {payout_suffix}");
    let payout_pub = match deriver.derive_public_key(
        BRC29_PROTOCOL,
        &payout_key_id,
        Counterparty::SelfParty,
        true,
    ) {
        Ok(p) => p,
        Err(e) => {
            return DirectOfferRefusal::new("SIGN_FAILED", format!("Payout key derivation failed: {e}"))
                .to_reply()
        }
    };
    let pay_to = p2pkh_address_from_pubkey(&payout_pub, false);

    // Build bound vout 0 (what the seller wants back) + optional want asset remittance.
    let (price_sats, price_script, want_json, want_asset_remittance) = match &plan.want {
        ParsedWantRequest::Sats { sats } => {
            let script = match address_to_locking_script(&pay_to) {
                Ok(s) => s,
                Err(e) => {
                    return DirectOfferRefusal::new("invalid-offer", format!("Invalid payTo: {e}"))
                        .to_reply()
                }
            };
            (*sats, script, json!({ "kind": "sats", "sats": *sats }), None)
        }
        ParsedWantRequest::Asset {
            wire_kind,
            asset_id,
            amount,
            mode: want_mode,
            deploy_fields: want_deploy_fields,
            want_linkage,
            sym,
            dec,
        } => {
            let (w_prefix, w_suffix) = fresh_derivation(&format!("direct-offer-want:{asset_id}"));
            let w_pub = match derive_holder_pub(deriver, *want_mode, &w_prefix, &w_suffix, None) {
                Ok(p) => p,
                Err(r) => return r.to_reply(),
            };
            let w_fields = want_deploy_fields.clone().unwrap_or_else(|| BntDeployFields {
                mode: *want_mode,
                kind: BntKind::Token,
                iss: vec![summary.identity_key.to_ascii_lowercase()],
                m: 1,
                bcn: None,
                rel: None,
                relk: None,
                k: None,
                sil: None,
                auth: false,
                max: None,
                size: None,
                sym: sym.clone(),
                name: None,
                dec: *dec,
                icon: None,
                ctype: None,
                c: None,
                csha: None,
                clen: None,
                col: None,
                hdl: None,
            });
            let w_basket = bnt_basket(w_fields.kind, w_fields.mode).to_string();
            let w_script = match bnt_held_lock(asset_id, *amount, &w_fields, &w_pub) {
                Ok(s) => s,
                Err(r) => return r.to_reply(),
            };
            let w_script_hex = encode_hex(&w_script);
            let mut w_json = json!({
                "kind": wire_kind,
                "filing": w_basket,
                "tokenId": asset_id,
                "assetId": asset_id,
                "amount": amount.to_string(),
                "lockingScript": w_script_hex,
            });
            if let Some(ref s) = sym {
                w_json["sym"] = Value::String(s.clone());
            }
            if let Some(d) = dec {
                w_json["dec"] = Value::from(*d);
            }
            if let Some(ref linkage) = want_linkage {
                w_json["wantLinkage"] = linkage.clone();
            }
            let rem = SavedWantAssetRemittance {
                asset_id: asset_id.clone(),
                basket: w_basket,
                amount: *amount,
                locking_script_hex: w_script_hex,
                derivation_prefix: w_prefix,
                derivation_suffix: w_suffix,
                sym: sym.clone(),
                dec: *dec,
            };
            (1u64, w_script, w_json, Some(rem))
        }
    };

    // Prepare custom BNT/IPT inputs (seller's existing rows to split into the exact lot).
    let ipt_give_auth = if plan.deploy.fields.mode == BntMode::Countersign {
        match resolve_local_ipt_spend_auth(services, summary, deriver, &plan.deploy, body) {
            Ok(Some(auth)) => Some(auth),
            Ok(None) => {
                return DirectOfferRefusal::new(
                    "IPT_COSIGN_REQUIRED",
                    "Listing a countersigned IPT held by a non-issuer requires issuer countersignature or a verified mined beacon release.",
                )
                .to_reply();
            }
            Err(r) => return r.to_reply(),
        }
    } else {
        None
    };
    let mut custom_inputs = Vec::with_capacity(plan.chosen.len());
    for row in &plan.chosen {
        let privkey = match derive_holder_privkey_for_row(
            deriver,
            plan.deploy.fields.mode,
            row,
            &plan.row_senders,
            &summary.identity_key,
        ) {
            Ok(k) => k,
            Err(r) => return r.to_reply(),
        };
        let auth = match &ipt_give_auth {
            None => CustomInputAuth::ChecksigAllForkid(privkey),
            Some(ResolvedIptAuth::LocalSingletonIssuer(ik)) => CustomInputAuth::CountersignedIpt {
                holder_key: privkey,
                issuer_keys: vec![ik.clone()],
                is_multisig: false,
            },
            Some(ResolvedIptAuth::ReleaseSecret(secret)) => CustomInputAuth::IptReleaseSecret {
                holder_key: privkey,
                release_secret: secret.clone(),
            },
            Some(ResolvedIptAuth::ReleaseKeys(keys)) => CustomInputAuth::IptReleaseKeys {
                holder_key: privkey,
                release_keys: keys.clone(),
            },
        };
        custom_inputs.push(CustomTxInput {
            txid: row.txid.clone(),
            vout: row.vout,
            satoshis: row.satoshis.max(1),
            auth,
            source_beef: None,
        });
    }

    let mut outputs = vec![SendOutputSpec {
        locking_script: lot_locking_script.clone(),
        satoshis: 1,
    }];
    let mut new_outputs = vec![NewOutputSpec {
        vout: 0,
        satoshis: 1,
        basket: DIRECT_OFFER_BASKET.to_string(),
        is_change: false,
        derivation_json: Some(bnt_utxo_derivation_json(
            Some(&plan.asset_id),
            &plan.deploy.fields,
            "held",
            plan.amount,
            &lot_prefix,
            &lot_suffix,
            &summary.identity_key,
            "Direct offer listed lot",
        )),
        script_bytes: Some(lot_locking_script.clone()),
    }];

    let change_info = if change_units > 0 {
        let chg_rnd = SecretKeyBytes::random();
        let (chg_prefix, chg_suffix) = (
            BASE64.encode(&chg_rnd.as_bytes()[..16]),
            BASE64.encode(&chg_rnd.as_bytes()[16..32]),
        );
        let chg_pub = match derive_holder_pub(deriver, plan.deploy.fields.mode, &chg_prefix, &chg_suffix, None) {
            Ok(p) => p,
            Err(r) => return r.to_reply(),
        };
        let chg_script = match bnt_held_lock(
            &plan.asset_id,
            change_units,
            &plan.deploy.fields,
            &chg_pub,
        ) {
            Ok(s) => s,
            Err(r) => return r.to_reply(),
        };
        outputs.push(SendOutputSpec {
            locking_script: chg_script.clone(),
            satoshis: 1,
        });
        new_outputs.push(NewOutputSpec {
            vout: 1,
            satoshis: 1,
            basket: filing.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(&plan.asset_id),
                &plan.deploy.fields,
                "held",
                change_units,
                &chg_prefix,
                &chg_suffix,
                &summary.identity_key,
                "BNT direct offer change",
            )),
            script_bytes: Some(chg_script.clone()),
        });
        Some((change_units, chg_script, chg_prefix, chg_suffix))
    } else {
        None
    };

    let sym_label = plan
        .deploy
        .fields
        .sym
        .as_deref()
        .or(plan.deploy.fields.name.as_deref())
        .unwrap_or("tokens");
    let desc = format!("List {} {sym_label} direct offer", plan.amount);

    let sent = services.engine.runtime_handle().block_on(async {
        let _ = services.seed_engine_from_toolbox_if_empty(summary).await;
        crate::native_services::ensure_send_allowed(services)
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
                    new_outputs,
                    description: desc.clone(),
                    tx_type: "direct-offer-list".to_string(),
                    app_origin: origin.clone(),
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
                "DIRECT_OFFER_FAILED"
            };
            return DirectOfferRefusal::new(code, err).to_reply();
        }
    };

    // Sign vin 0 (listed lot at sent.txid:0) SIGHASH_SINGLE|ANYONECANPAY|FORKID (0xC3) over vout 0.
    let skeleton = Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: sent.txid.clone(),
            prev_vout: 0,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            satoshis: price_sats,
            locking_script: price_script.clone(),
        }],
        lock_time: 0,
    };
    let digest = match bip143_sighash(
        &skeleton,
        0,
        &lot_locking_script,
        1,
        SIGHASH_SINGLE | SIGHASH_ANYONECANPAY | SIGHASH_FORKID,
    ) {
        Ok(d) => d,
        Err(e) => {
            return DirectOfferRefusal::new("SIGN_FAILED", format!("Offer sighash failed: {e}"))
                .to_reply()
        }
    };
    let mut sig = match sign_ecdsa_der(&lot_holder_privkey, &digest) {
        Ok(s) => s,
        Err(e) => {
            return DirectOfferRefusal::new("SIGN_FAILED", format!("Offer signing failed: {e}"))
                .to_reply()
        }
    };
    sig.push(SELLER_SIGHASH_BYTE);
    let mut seller_unlock = Vec::with_capacity(sig.len() + 2);
    push_script_data(&mut seller_unlock, &sig);
    let seller_unlock_hex = encode_hex(&seller_unlock);

    // Commit direct offer listing ONLY after an accepted (non-rejected) broadcast verdict (`HC-S22-01`).
    if let Err(r) = ensure_offer_broadcast_accepted(sent.broadcast_verdict.as_ref()) {
        return r.to_reply();
    }

    if let Err(r) = verify_seller_0xc3_unlock(
        &sent.txid,
        0,
        &lot_locking_script,
        &seller_unlock,
        price_sats,
        &price_script,
    ) {
        return r.to_reply();
    }

    // Update durable BNT ledger atomically: mark spent inputs, add listed lot in direct-offers and optional change in filing.
    let chosen_ops: HashSet<String> = plan.chosen.iter().map(|r| r.outpoint.clone()).collect();
    let offer_id = format!("{}.0", sent.txid);
    if let Err(err) = update_ledger(services, summary, |ledger| {
        for row in &mut ledger.rows {
            if chosen_ops.contains(&row.outpoint) {
                row.spent = true;
            }
        }
        ledger.rows.push(StoredBntRow {
            outpoint: offer_id.clone(),
            txid: sent.txid.clone(),
            vout: 0,
            satoshis: 1,
            asset_id: plan.asset_id.clone(),
            basket: DIRECT_OFFER_BASKET.to_string(),
            form: "held".to_string(),
            amount: plan.amount,
            authority: false,
            issued: None,
            locking_script_hex: encode_hex(&lot_locking_script),
            derivation_prefix: lot_prefix.clone(),
            derivation_suffix: lot_suffix.clone(),
            spent: false,
        });
        if let Some((chg_units, chg_script, chg_prefix, chg_suffix)) = change_info {
            ledger.rows.push(StoredBntRow {
                outpoint: format!("{}.1", sent.txid),
                txid: sent.txid.clone(),
                vout: 1,
                satoshis: 1,
                asset_id: plan.asset_id.clone(),
                basket: filing.to_string(),
                form: "held".to_string(),
                amount: chg_units,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&chg_script),
                derivation_prefix: chg_prefix,
                derivation_suffix: chg_suffix,
                spent: false,
            });
        }
        Ok(())
    }) {
        return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
    }

    let created_at = now_ms();
    let mut give_json = json!({
        "filing": filing,
        "tokenId": plan.asset_id,
        "assetId": plan.asset_id,
        "amount": plan.amount.to_string(),
        "dec": plan.deploy.fields.dec.unwrap_or(0),
        "lockingScript": encode_hex(&lot_locking_script),
    });
    if let Some(ref sym) = plan.deploy.fields.sym {
        give_json["sym"] = Value::String(sym.clone());
    }

    let offer_json = json!({
        "protocol": DIRECT_OFFER_PROTOCOL,
        "v": DIRECT_OFFER_VERSION,
        "offerId": offer_id,
        "seller": summary.identity_key.to_ascii_lowercase(),
        "payTo": pay_to,
        "give": give_json,
        "want": want_json,
        "sellerUnlockingScript": seller_unlock_hex,
        "proof": {
            "v": 255,
            "assetId": plan.asset_id,
            "kind": plan.deploy.fields.kind.as_str(),
            "amt": plan.amount.to_string(),
        },
        "beefB64": BASE64.encode(&sent.atomic_beef),
        "createdAt": created_at,
    });

    if let Err(err) = upsert_record(
        services,
        summary,
        StoredDirectOfferRecord {
            offer: offer_json.clone(),
            offer_id: offer_id.clone(),
            role: "seller".to_string(),
            state: "listed".to_string(),
            sold_txid: None,
            collect_txid: None,
            cancel_txid: None,
            lot_remittance: Some(SavedRemittance {
                derivation_prefix: lot_prefix,
                derivation_suffix: lot_suffix,
                sender_identity_key: summary.identity_key.to_ascii_lowercase(),
            }),
            pay_to_remittance: Some(SavedRemittance {
                derivation_prefix: payout_prefix,
                derivation_suffix: payout_suffix,
                sender_identity_key: summary.identity_key.to_ascii_lowercase(),
            }),
            want_asset_remittance,
            updated_at: created_at,
        },
    ) {
        return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
    }

    let mut item_payload = json!({
        "name": sym_label,
        "origin": plan.asset_id,
        "outpoint": offer_id,
        "tokenId": plan.asset_id,
        "isToken": plan.deploy.fields.kind == BntKind::Token,
        "amt": plan.amount.to_string(),
        "dec": plan.deploy.fields.dec.unwrap_or(0),
    });
    if let Some(icon_url) = bnt_activity_image_url(&plan.deploy.fields) {
        item_payload["imageUrl"] = Value::String(icon_url.clone());
        item_payload["icon"] = Value::String(icon_url);
    }
    services.record_app_activity(
        summary,
        json!({
            "id": format!("direct-offer-list:{}", sent.txid),
            "kind": "action",
            "method": "market-list",
            "origin": origin,
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "description": desc,
            "at": created_at,
            "item": item_payload,
        }),
    );

    BridgeReply {
        status: 200,
        body: json!({ "offer": offer_json }).to_string(),
    }
}

pub fn buy_direct_offer(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let validated = match parse_and_validate_offer(body) {
        Ok(v) => v,
        Err(r) => return r.to_reply(),
    };
    if let Some(pay_to) = validated.raw_offer.get("payTo").and_then(Value::as_str).map(str::trim) {
        let is_testnet = summary.chain.eq_ignore_ascii_case("test");
        let ok_prefix = if is_testnet {
            pay_to.starts_with('m') || pay_to.starts_with('n')
        } else {
            pay_to.starts_with('1')
        };
        if !ok_prefix {
            return DirectOfferRefusal::new(
                "invalid-offer",
                "offer.payTo network does not match active wallet chain.",
            )
            .to_reply();
        }
    }

    let records = load_records(services, summary);
    let seller_record = records
        .iter()
        .find(|r| r.offer_id == validated.offer_id && r.role == "seller")
        .cloned();
    if let Some(ref sr) = seller_record {
        if sr.state != "listed" {
            return DirectOfferRefusal::new("offer-not-listed", "This offer is no longer listed.")
                .to_reply();
        }
    }
    let is_self_purchase = seller_record.is_some();

    // Resolve listing BEEF (offer.beefB64 or local engine store).
    let listing_beef = match validated.beef_bytes.clone() {
        Some(b) => Some(b),
        None => services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &validated.offer_txid)
            .ok()
            .flatten()
            .map(|(_, bytes)| bytes),
    };
    if listing_beef.is_none() {
        return DirectOfferRefusal::new(
            "DIRECT_OFFER_UNPROVEN",
            "Offer BEEF is required to verify and spend the listed lot.",
        )
        .to_reply();
    }

    let ledger = load_effective_ledger(services, summary);
    let give_mode = if validated.give_filing.starts_with("ipt") {
        BntMode::Countersign
    } else {
        BntMode::Open
    };
    let give_deploy = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &validated.give_asset_id))
        .cloned();
    let lot_auth = if give_mode == BntMode::Countersign {
        let Some(ref deploy) = give_deploy else {
            return DirectOfferRefusal::new(
                "DIRECT_OFFER_UNPROVEN",
                "Countersigned IPT deploy metadata is required to settle this direct offer.",
            )
            .to_reply();
        };
        if let Some(cosigned_hex) = body
            .get("iptCosignedUnlock")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Ok(unlock) = decode_hex(cosigned_hex) else {
                return DirectOfferRefusal::new("invalid-offer", "Invalid iptCosignedUnlock hex.").to_reply();
            };
            CustomInputAuth::PreSigned(unlock)
        } else {
            match resolve_local_ipt_spend_auth(services, summary, deriver, deploy, body) {
                Ok(Some(ResolvedIptAuth::LocalSingletonIssuer(ik))) => {
                    CustomInputAuth::PreSignedHolderIptIssuer {
                        holder_unlock_script: validated.seller_unlock_script.clone(),
                        issuer_keys: vec![ik],
                        is_multisig: false,
                    }
                }
                Ok(Some(ResolvedIptAuth::ReleaseSecret(secret))) => {
                    CustomInputAuth::PreSignedHolderIptReleaseSecret {
                        holder_unlock_script: validated.seller_unlock_script.clone(),
                        release_secret: secret,
                    }
                }
                Ok(Some(ResolvedIptAuth::ReleaseKeys(keys))) => {
                    CustomInputAuth::PreSignedHolderIptReleaseKeys {
                        holder_unlock_script: validated.seller_unlock_script.clone(),
                        release_keys: keys,
                    }
                }
                Ok(None) => {
                    return DirectOfferRefusal::new(
                        "IPT_COSIGN_REQUIRED",
                        "Settling a countersigned IPT direct offer requires issuer countersignature or a verified mined beacon release.",
                    )
                    .to_reply();
                }
                Err(r) => return r.to_reply(),
            }
        }
    } else {
        CustomInputAuth::PreSigned(validated.seller_unlock_script.clone())
    };
    let give_fields = give_deploy.as_ref().map(|d| d.fields.clone()).unwrap_or_else(|| {
        let kind = if validated.give_filing.ends_with("nft") {
            BntKind::Item
        } else {
            BntKind::Token
        };
        BntDeployFields {
            mode: give_mode,
            kind,
            iss: vec![validated.seller.clone()],
            m: 1,
            bcn: None,
            rel: None,
            relk: None,
            k: None,
            sil: None,
            auth: false,
            max: None,
            size: None,
            sym: validated.give_sym.clone(),
            name: None,
            dec: validated.give_dec,
            icon: None,
            ctype: None,
            c: None,
            csha: None,
            clen: None,
            col: None,
            hdl: None,
        }
    });

    // Build custom inputs: vin 0 = seller's pre-signed 0xC3 lot (plus IPT issuer/release auth if countersigned), vin 1.. = buyer's want token inputs.
    let mut custom_inputs = vec![CustomTxInput {
        txid: validated.offer_txid.clone(),
        vout: validated.offer_vout,
        satoshis: 1,
        auth: lot_auth,
        source_beef: listing_beef,
    }];

    let mut buyer_want_chosen: Vec<StoredBntRow> = Vec::new();
    let mut buyer_want_change_info: Option<(String, String, BntDeployFields, u64, Vec<u8>, String, String)> = None;

    let (price_sats, price_script) = match &validated.want {
        ParsedOfferWant::Sats {
            sats,
            price_locking_script,
        } => (*sats, price_locking_script.clone()),
        ParsedOfferWant::Asset {
            asset_id,
            amount,
            mode: want_mode,
            locking_script,
            sym,
            dec,
            ..
        } => {
            let mut held: Vec<StoredBntRow> = ledger
                .rows
                .iter()
                .filter(|r| {
                    !r.spent
                        && r.asset_id == *asset_id
                        && r.form != "authority"
                        && r.basket != DIRECT_OFFER_BASKET
                        && r.amount > 0
                })
                .cloned()
                .collect();
            held.sort_by(|a, b| b.amount.cmp(&a.amount).then_with(|| a.outpoint.cmp(&b.outpoint)));
            let mut sum: u64 = 0;
            for row in held {
                if sum >= *amount {
                    break;
                }
                sum = sum.saturating_add(row.amount);
                buyer_want_chosen.push(row);
            }
            if sum < *amount {
                return DirectOfferRefusal::new(
                    "INSUFFICIENT_FUNDS",
                    format!("This wallet holds less than {amount} units of the wanted token."),
                )
                .to_reply();
            }
            let want_ipt_auth = if *want_mode == BntMode::Countersign {
                let Some(w_deploy) = ledger.deploys.iter().find(|d| d.asset_id == *asset_id) else {
                    return DirectOfferRefusal::new(
                        "DIRECT_OFFER_UNPROVEN",
                        "Countersigned IPT deploy metadata is required for the wanted asset.",
                    )
                    .to_reply();
                };
                match resolve_local_ipt_spend_auth(services, summary, deriver, w_deploy, body) {
                    Ok(Some(auth)) => Some(auth),
                    Ok(None) => {
                        return DirectOfferRefusal::new(
                            "IPT_COSIGN_REQUIRED",
                            "Spending a countersigned IPT to fulfill this offer requires issuer countersignature or a verified mined beacon release.",
                        )
                        .to_reply();
                    }
                    Err(r) => return r.to_reply(),
                }
            } else {
                None
            };
            for row in &buyer_want_chosen {
                let privkey = match derive_holder_privkey_for_row(
                    deriver,
                    *want_mode,
                    row,
                    &ledger.row_senders,
                    &summary.identity_key,
                ) {
                    Ok(k) => k,
                    Err(r) => return r.to_reply(),
                };
                let auth = match &want_ipt_auth {
                    None => CustomInputAuth::ChecksigAllForkid(privkey),
                    Some(ResolvedIptAuth::LocalSingletonIssuer(ik)) => CustomInputAuth::CountersignedIpt {
                        holder_key: privkey,
                        issuer_keys: vec![ik.clone()],
                        is_multisig: false,
                    },
                    Some(ResolvedIptAuth::ReleaseSecret(secret)) => CustomInputAuth::IptReleaseSecret {
                        holder_key: privkey,
                        release_secret: secret.clone(),
                    },
                    Some(ResolvedIptAuth::ReleaseKeys(keys)) => CustomInputAuth::IptReleaseKeys {
                        holder_key: privkey,
                        release_keys: keys.clone(),
                    },
                };
                custom_inputs.push(CustomTxInput {
                    txid: row.txid.clone(),
                    vout: row.vout,
                    satoshis: row.satoshis.max(1),
                    auth,
                    source_beef: None,
                });
            }
            if sum > *amount {
                let chg_units = sum - *amount;
                let want_deploy = ledger.deploys.iter().find(|d| d.asset_id == *asset_id);
                let want_fields = want_deploy.map(|d| d.fields.clone()).unwrap_or_else(|| BntDeployFields {
                    mode: BntMode::Open,
                    kind: BntKind::Token,
                    iss: vec![summary.identity_key.to_ascii_lowercase()],
                    m: 1,
                    bcn: None,
                    rel: None,
                    relk: None,
                    k: None,
                    sil: None,
                    auth: false,
                    max: None,
                    size: None,
                    sym: sym.clone(),
                    name: None,
                    dec: *dec,
                    icon: None,
                    ctype: None,
                    c: None,
                    csha: None,
                    clen: None,
                    col: None,
                    hdl: None,
                });
                let want_basket = bnt_basket(want_fields.kind, want_fields.mode).to_string();
                let (chg_prefix, chg_suffix) = fresh_derivation(&format!("direct-offer-buyer-chg:{asset_id}"));
                let chg_pub = match derive_holder_pub(deriver, *want_mode, &chg_prefix, &chg_suffix, None) {
                    Ok(p) => p,
                    Err(r) => return r.to_reply(),
                };
                let chg_script = match bnt_held_lock(asset_id, chg_units, &want_fields, &chg_pub) {
                    Ok(s) => s,
                    Err(r) => return r.to_reply(),
                };
                buyer_want_change_info = Some((
                    asset_id.clone(),
                    want_basket,
                    want_fields,
                    chg_units,
                    chg_script,
                    chg_prefix,
                    chg_suffix,
                ));
            }
            (1u64, locking_script.clone())
        }
    };

    // Fresh buyer BNT holder key for vout 1 (the bought token lot).
    let buyer_rnd = SecretKeyBytes::random();
    let (buyer_prefix, buyer_suffix) = (
        BASE64.encode(&buyer_rnd.as_bytes()[..16]),
        BASE64.encode(&buyer_rnd.as_bytes()[16..32]),
    );
    let buyer_pub = match derive_holder_pub(deriver, give_mode, &buyer_prefix, &buyer_suffix, None) {
        Ok(p) => p,
        Err(r) => return r.to_reply(),
    };
    let buyer_locking_script = match bnt_held_lock(
        &validated.give_asset_id,
        validated.give_amount,
        &give_fields,
        &buyer_pub,
    ) {
        Ok(s) => s,
        Err(r) => return r.to_reply(),
    };

    // Direct-token layout (BRC-254 §10):
    // vout 0 = seller payment (sats to payTo OR want.lockingScript), vout 1 = buyer received asset, vout 2? = buyer want change, last? = BSV change.
    let mut outputs = vec![
        SendOutputSpec {
            locking_script: price_script.clone(),
            satoshis: price_sats,
        },
        SendOutputSpec {
            locking_script: buyer_locking_script.clone(),
            satoshis: 1,
        },
    ];
    let mut new_outputs = Vec::new();

    // If self-purchase, file vout 0 (seller proceeds) immediately in the same atomic commit!
    if let Some(ref sr) = seller_record {
        match &validated.want {
            ParsedOfferWant::Sats { sats, .. } => {
                if let Some(ref rem) = sr.pay_to_remittance {
                    new_outputs.push(NewOutputSpec {
                        vout: 0,
                        satoshis: *sats,
                        basket: "default".to_string(),
                        is_change: false,
                        derivation_json: Some(
                            json!({
                                "type": "brc29",
                                "derivationPrefix": rem.derivation_prefix,
                                "derivationSuffix": rem.derivation_suffix,
                                "senderIdentityKey": rem.sender_identity_key,
                            })
                            .to_string(),
                        ),
                        script_bytes: Some(price_script.clone()),
                    });
                }
            }
            ParsedOfferWant::Asset { asset_id, amount, sym, dec, .. } => {
                if let Some(ref rem) = sr.want_asset_remittance {
                    let w_fields = ledger
                        .deploys
                        .iter()
                        .find(|d| d.asset_id == *asset_id)
                        .map(|d| d.fields.clone())
                        .unwrap_or_else(|| BntDeployFields {
                            mode: BntMode::Open,
                            kind: BntKind::Token,
                            iss: vec![summary.identity_key.to_ascii_lowercase()],
                            m: 1,
                            bcn: None,
                            rel: None,
                            relk: None,
                            k: None,
                            sil: None,
                            auth: false,
                            max: None,
                            size: None,
                            sym: sym.clone().or_else(|| rem.sym.clone()),
                            name: None,
                            dec: dec.or(rem.dec),
                            icon: None,
                            ctype: None,
                            c: None,
                            csha: None,
                            clen: None,
                            col: None,
                            hdl: None,
                        });
                    new_outputs.push(NewOutputSpec {
                        vout: 0,
                        satoshis: 1,
                        basket: rem.basket.clone(),
                        is_change: false,
                        derivation_json: Some(bnt_utxo_derivation_json(
                            Some(asset_id),
                            &w_fields,
                            "held",
                            *amount,
                            &rem.derivation_prefix,
                            &rem.derivation_suffix,
                            &summary.identity_key,
                            "Direct offer proceeds",
                        )),
                        script_bytes: Some(price_script.clone()),
                    });
                }
            }
        }
    }

    new_outputs.push(NewOutputSpec {
        vout: 1,
        satoshis: 1,
        basket: validated.give_filing.clone(),
        is_change: false,
        derivation_json: Some(bnt_utxo_derivation_json(
            Some(&validated.give_asset_id),
            &give_fields,
            "held",
            validated.give_amount,
            &buyer_prefix,
            &buyer_suffix,
            &summary.identity_key,
            "Direct offer purchase",
        )),
        script_bytes: Some(buyer_locking_script.clone()),
    });

    if let Some((ref w_id, ref w_basket, ref w_fields, chg_units, ref chg_script, ref chg_p, ref chg_s)) =
        buyer_want_change_info
    {
        outputs.push(SendOutputSpec {
            locking_script: chg_script.clone(),
            satoshis: 1,
        });
        new_outputs.push(NewOutputSpec {
            vout: 2,
            satoshis: 1,
            basket: w_basket.clone(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(w_id),
                w_fields,
                "held",
                chg_units,
                chg_p,
                chg_s,
                &summary.identity_key,
                "Direct offer swap change",
            )),
            script_bytes: Some(chg_script.clone()),
        });
    }

    let sym_label = validated
        .give_sym
        .as_deref()
        .or(give_fields.sym.as_deref())
        .unwrap_or("tokens");
    let desc = format!("Buy {} {sym_label} direct offer", validated.give_amount);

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
                    new_outputs,
                    description: desc.clone(),
                    tx_type: "market-purchase".to_string(),
                    app_origin: origin.clone(),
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
                "DIRECT_OFFER_BUY_FAILED"
            };
            return DirectOfferRefusal::new(code, err).to_reply();
        }
    };

    // Commit direct offer purchase ONLY after an accepted (non-rejected) broadcast verdict (`HC-S22-01`).
    if let Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) = &sent.broadcast_verdict {
        return DirectOfferRefusal::new("BROADCAST_REJECTED", format!("Direct offer purchase broadcast rejected: {reason}")).to_reply();
    }

    // Update durable BNT ledger atomically.
    let buyer_spent_ops: HashSet<String> = buyer_want_chosen.iter().map(|r| r.outpoint.clone()).collect();
    if let Err(err) = update_ledger(services, summary, |updated_ledger| {
        if !updated_ledger
            .deploys
            .iter()
            .any(|d| d.asset_id == validated.give_asset_id)
        {
            updated_ledger.deploys.push(StoredBntDeploy {
                asset_id: validated.give_asset_id.clone(),
                txid: validated.offer_txid.clone(),
                vout: validated.offer_vout,
                fields: give_fields.clone(),
                supply: validated.give_amount,
                created_at_ms: now_ms(),
                countersigned: give_fields.mode == BntMode::Countersign,
                phase: None,
                release_custody: None,
            });
        }
        if is_self_purchase {
            for row in &mut updated_ledger.rows {
                if row.outpoint == validated.offer_id {
                    row.spent = true;
                }
            }
        }
        for row in &mut updated_ledger.rows {
            if buyer_spent_ops.contains(&row.outpoint) {
                row.spent = true;
            }
        }
        // Buyer's received BNT output at vout 1.
        updated_ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.1", sent.txid),
            txid: sent.txid.clone(),
            vout: 1,
            satoshis: 1,
            asset_id: validated.give_asset_id.clone(),
            basket: validated.give_filing.clone(),
            form: "held".to_string(),
            amount: validated.give_amount,
            authority: false,
            issued: None,
            locking_script_hex: encode_hex(&buyer_locking_script),
            derivation_prefix: buyer_prefix,
            derivation_suffix: buyer_suffix,
            spent: false,
        });
        if let Some((w_id, w_basket, _, chg_units, chg_script, chg_p, chg_s)) = buyer_want_change_info {
            updated_ledger.rows.push(StoredBntRow {
                outpoint: format!("{}.2", sent.txid),
                txid: sent.txid.clone(),
                vout: 2,
                satoshis: 1,
                asset_id: w_id,
                basket: w_basket,
                form: "held".to_string(),
                amount: chg_units,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&chg_script),
                derivation_prefix: chg_p,
                derivation_suffix: chg_s,
                spent: false,
            });
        }
        if let Some(ref sr) = seller_record {
            if let Some(ref rem) = sr.want_asset_remittance {
                updated_ledger.rows.push(StoredBntRow {
                    outpoint: format!("{}.0", sent.txid),
                    txid: sent.txid.clone(),
                    vout: 0,
                    satoshis: 1,
                    asset_id: rem.asset_id.clone(),
                    basket: rem.basket.clone(),
                    form: "held".to_string(),
                    amount: rem.amount,
                    authority: false,
                    issued: None,
                    locking_script_hex: rem.locking_script_hex.clone(),
                    derivation_prefix: rem.derivation_prefix.clone(),
                    derivation_suffix: rem.derivation_suffix.clone(),
                    spent: false,
                });
            }
        }
        Ok(())
    }) {
        return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
    }

    let ts = now_ms();
    let settle = if let Some(mut sr) = seller_record {
        sr.state = "collected".to_string();
        sr.sold_txid = Some(sent.txid.clone());
        sr.collect_txid = Some(sent.txid.clone());
        sr.updated_at = ts;
        if let Err(err) = upsert_record(services, summary, sr) {
            return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
        }
        "selfCollect"
    } else {
        "peerCollect"
    };
    if let Err(err) = upsert_record(
        services,
        summary,
        StoredDirectOfferRecord {
            offer: validated.raw_offer.clone(),
            offer_id: validated.offer_id.clone(),
            role: "buyer".to_string(),
            state: "collected".to_string(),
            sold_txid: Some(sent.txid.clone()),
            collect_txid: Some(sent.txid.clone()),
            cancel_txid: None,
            lot_remittance: None,
            pay_to_remittance: None,
            want_asset_remittance: None,
            updated_at: ts,
        },
    ) {
        return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
    }

    let mut item_payload = json!({
        "name": sym_label,
        "origin": validated.give_asset_id,
        "outpoint": format!("{}.1", sent.txid),
        "tokenId": validated.give_asset_id,
        "isToken": give_fields.kind == BntKind::Token,
        "amt": validated.give_amount.to_string(),
        "dec": give_fields.dec.unwrap_or(0),
    });
    if let Some(icon_url) = bnt_activity_image_url(&give_fields) {
        item_payload["imageUrl"] = Value::String(icon_url.clone());
        item_payload["icon"] = Value::String(icon_url);
    }
    services.record_app_activity(
        summary,
        json!({
            "id": format!("direct-offer-buy:{}", sent.txid),
            "kind": "spent",
            "method": "market-purchase",
            "origin": origin,
            "txid": sent.txid,
            "sats": if is_self_purchase { 0 } else { price_sats },
            "status": "complete",
            "description": desc,
            "counterparty": validated.seller,
            "at": ts,
            "item": item_payload,
        }),
    );

    BridgeReply {
        status: 200,
        body: json!({
            "offerId": validated.offer_id,
            "txid": sent.txid,
            "settle": settle,
        })
        .to_string(),
    }
}

pub fn cancel_direct_offer(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let raw_id = body
        .get("offerId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some((offer_id, offer_txid, offer_vout)) = normalize_offer_id(raw_id) else {
        return DirectOfferRefusal::new("invalid-offer", "offerId must be <txid>.<vout>.")
            .to_reply();
    };
    let records = load_records(services, summary);
    let Some(mut rec) = records
        .into_iter()
        .find(|r| r.offer_id == offer_id && r.role == "seller")
    else {
        return DirectOfferRefusal::new(
            "not-seller",
            "Only the wallet that listed this offer can cancel it.",
        )
        .to_reply();
    };
    if rec.state != "listed" {
        return DirectOfferRefusal::new("offer-not-listed", "This offer is no longer listed.")
            .to_reply();
    }
    let validated = match parse_and_validate_offer(&json!({ "offer": rec.offer })) {
        Ok(v) => v,
        Err(r) => return r.to_reply(),
    };
    let Some(ref lot_rem) = rec.lot_remittance else {
        return DirectOfferRefusal::new(
            "not-seller",
            "Missing lot signing key metadata for this direct offer.",
        )
        .to_reply();
    };
    let cancel_mode = if validated.give_filing.starts_with("ipt") {
        BntMode::Countersign
    } else {
        BntMode::Open
    };
    let lot_privkey = match derive_holder_privkey(
        deriver,
        cancel_mode,
        &lot_rem.derivation_prefix,
        &lot_rem.derivation_suffix,
    ) {
        Ok(k) => k,
        Err(r) => return r.to_reply(),
    };

    let ledger = load_effective_ledger(services, summary);
    let cancel_deploy = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &validated.give_asset_id))
        .cloned();
    let cancel_auth = if cancel_mode == BntMode::Countersign {
        let Some(ref deploy) = cancel_deploy else {
            return DirectOfferRefusal::new(
                "DIRECT_OFFER_UNPROVEN",
                "Countersigned IPT deploy metadata is required to cancel this direct offer.",
            )
            .to_reply();
        };
        match resolve_local_ipt_spend_auth(services, summary, deriver, deploy, body) {
            Ok(Some(ResolvedIptAuth::LocalSingletonIssuer(ik))) => CustomInputAuth::CountersignedIpt {
                holder_key: lot_privkey,
                issuer_keys: vec![ik],
                is_multisig: false,
            },
            Ok(Some(ResolvedIptAuth::ReleaseSecret(secret))) => CustomInputAuth::IptReleaseSecret {
                holder_key: lot_privkey,
                release_secret: secret,
            },
            Ok(Some(ResolvedIptAuth::ReleaseKeys(keys))) => CustomInputAuth::IptReleaseKeys {
                holder_key: lot_privkey,
                release_keys: keys,
            },
            Ok(None) => {
                return DirectOfferRefusal::new(
                    "IPT_COSIGN_REQUIRED",
                    "Cancelling a countersigned IPT direct offer requires issuer countersignature or a verified mined beacon release.",
                )
                .to_reply();
            }
            Err(r) => return r.to_reply(),
        }
    } else {
        CustomInputAuth::ChecksigAllForkid(lot_privkey)
    };
    let give_fields = cancel_deploy.as_ref().map(|d| d.fields.clone()).unwrap_or_else(|| BntDeployFields {
        mode: cancel_mode,
        kind: if validated.give_filing.ends_with("nft") {
            BntKind::Item
        } else {
            BntKind::Token
        },
        iss: vec![summary.identity_key.to_ascii_lowercase()],
        m: 1,
        bcn: None,
        rel: None,
        relk: None,
        k: None,
        sil: None,
        auth: false,
        max: None,
        size: None,
        sym: validated.give_sym.clone(),
        name: None,
        dec: validated.give_dec,
        icon: None,
        ctype: None,
        c: None,
        csha: None,
        clen: None,
        col: None,
        hdl: None,
    });

    let (ret_prefix, ret_suffix) =
        fresh_derivation(&format!("direct-offer-cancel:{}", validated.give_asset_id));
    let ret_pub = match derive_holder_pub(deriver, cancel_mode, &ret_prefix, &ret_suffix, None) {
        Ok(p) => p,
        Err(r) => return r.to_reply(),
    };
    let ret_script = match bnt_held_lock(
        &validated.give_asset_id,
        validated.give_amount,
        &give_fields,
        &ret_pub,
    ) {
        Ok(s) => s,
        Err(r) => return r.to_reply(),
    };

    let sym_label = validated
        .give_sym
        .as_deref()
        .or(give_fields.sym.as_deref())
        .unwrap_or("tokens");
    let desc = format!("Cancel {} {sym_label} direct offer", validated.give_amount);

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
                    custom_inputs: vec![CustomTxInput {
                        txid: offer_txid.clone(),
                        vout: offer_vout,
                        satoshis: 1,
                        auth: cancel_auth,
                        source_beef: validated.beef_bytes.clone(),
                    }],
                    outputs: vec![SendOutputSpec {
                        locking_script: ret_script.clone(),
                        satoshis: 1,
                    }],
                    new_outputs: vec![NewOutputSpec {
                        vout: 0,
                        satoshis: 1,
                        basket: validated.give_filing.clone(),
                        is_change: false,
                        derivation_json: Some(bnt_utxo_derivation_json(
                            Some(&validated.give_asset_id),
                            &give_fields,
                            "held",
                            validated.give_amount,
                            &ret_prefix,
                            &ret_suffix,
                            &summary.identity_key,
                            "Cancelled direct offer return",
                        )),
                        script_bytes: Some(ret_script.clone()),
                    }],
                    description: desc.clone(),
                    tx_type: "market-cancel".to_string(),
                    app_origin: origin.clone(),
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
                "DIRECT_OFFER_CANCEL_FAILED"
            };
            return DirectOfferRefusal::new(code, err).to_reply();
        }
    };

    // Commit direct offer cancellation ONLY after an accepted (non-rejected) broadcast verdict (`HC-S22-01`).
    if let Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) = &sent.broadcast_verdict {
        return DirectOfferRefusal::new("BROADCAST_REJECTED", format!("Direct offer cancel broadcast rejected: {reason}")).to_reply();
    }

    if let Err(err) = update_ledger(services, summary, |updated_ledger| {
        for row in &mut updated_ledger.rows {
            if row.outpoint == offer_id {
                row.spent = true;
            }
        }
        updated_ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.0", sent.txid),
            txid: sent.txid.clone(),
            vout: 0,
            satoshis: 1,
            asset_id: validated.give_asset_id.clone(),
            basket: validated.give_filing.clone(),
            form: "held".to_string(),
            amount: validated.give_amount,
            authority: false,
            issued: None,
            locking_script_hex: encode_hex(&ret_script),
            derivation_prefix: ret_prefix,
            derivation_suffix: ret_suffix,
            spent: false,
        });
        Ok(())
    }) {
        return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
    }

    let ts = now_ms();
    rec.state = "cancelled".to_string();
    rec.cancel_txid = Some(sent.txid.clone());
    rec.updated_at = ts;
    if let Err(err) = upsert_record(services, summary, rec) {
        return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
    }

    services.record_app_activity(
        summary,
        json!({
            "id": format!("direct-offer-cancel:{}", sent.txid),
            "kind": "action",
            "method": "market-cancel",
            "origin": origin,
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "description": desc,
            "at": ts,
        }),
    );

    BridgeReply {
        status: 200,
        body: json!({
            "offerId": offer_id,
            "txid": sent.txid,
        })
        .to_string(),
    }
}

pub fn collect_direct_offer_proceeds(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let raw_id = body
        .get("offerId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some((offer_id, offer_txid, offer_vout)) = normalize_offer_id(raw_id) else {
        return DirectOfferRefusal::new("invalid-offer", "offerId must be <txid>.<vout>.")
            .to_reply();
    };
    let req_txid = body
        .get("txid")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let records = load_records(services, summary);
    let Some(mut rec) = records
        .into_iter()
        .find(|r| r.offer_id == offer_id && r.role == "seller")
    else {
        return DirectOfferRefusal::new(
            "not-seller",
            "Only the wallet that listed this offer can collect its proceeds.",
        )
        .to_reply();
    };

    let proceeds_kind = rec
        .offer
        .get("want")
        .and_then(|w| w.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("sats")
        .to_string();

    if rec.state == "collected" {
        if let Some(ref c_txid) = rec.collect_txid {
            if req_txid.as_deref().is_none_or(|t| t == c_txid.as_str()) {
                return BridgeReply {
                    status: 200,
                    body: json!({
                        "offerId": offer_id,
                        "txid": c_txid,
                        "proceeds": proceeds_kind,
                    })
                    .to_string(),
                };
            }
        }
    }

    let Some(settle_txid) = req_txid.or_else(|| rec.sold_txid.clone()) else {
        return DirectOfferRefusal::new("offer-not-sold", "Nobody has bought this offer yet.")
            .to_reply();
    };
    if settle_txid.len() != 64 || !settle_txid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return DirectOfferRefusal::new("invalid-offer", "txid must be a 64-hex transaction id.")
            .to_reply();
    }

    let validated = match parse_and_validate_offer(&json!({ "offer": rec.offer })) {
        Ok(v) => v,
        Err(r) => return r.to_reply(),
    };

    // Load settlement tx from local store or chain fetcher.
    let settle_tx = match services
        .engine
        .get_tx_source_bytes(&summary.account_id, summary.generation, &settle_txid)
        .ok()
        .flatten()
    {
        Some((kind, bytes)) => {
            if kind == "beef" {
                Beef::from_bytes(&bytes)
                    .ok()
                    .and_then(|b| b.find_tx(&settle_txid).cloned())
            } else {
                Transaction::from_bytes(&bytes).ok()
            }
        }
        None => services
            .engine
            .runtime_handle()
            .block_on(services.engine.fetch_tx_bytes_for_ingest(
                &summary.account_id,
                summary.generation,
                &settle_txid,
            ))
            .ok()
            .flatten()
            .and_then(|(kind, bytes)| {
                if matches!(kind, handcash_net::TxSourceKind::Beef) {
                    Beef::from_bytes(&bytes)
                        .ok()
                        .and_then(|b| b.find_tx(&settle_txid).cloned())
                } else {
                    Transaction::from_bytes(&bytes).ok()
                }
            }),
    };
    let Some(settle_tx) = settle_tx else {
        return DirectOfferRefusal::new(
            "offer-not-sold",
            "Settlement transaction not found on chain or in local wallet.",
        )
        .to_reply();
    };
    let spends_lot = settle_tx
        .inputs
        .iter()
        .any(|i| i.prev_txid.eq_ignore_ascii_case(&offer_txid) && i.prev_vout == offer_vout);
    if !spends_lot {
        return DirectOfferRefusal::new(
            "offer-not-sold",
            "That transaction does not spend this direct offer.",
        )
        .to_reply();
    }
    let Some(out0) = settle_tx.outputs.first() else {
        return DirectOfferRefusal::new(
            "DIRECT_OFFER_SHAPE_MISMATCH",
            "Settlement transaction has no output 0.",
        )
        .to_reply();
    };

    match &validated.want {
        ParsedOfferWant::Sats {
            sats,
            price_locking_script,
        } => {
            if out0.satoshis != *sats || out0.locking_script != *price_locking_script {
                return DirectOfferRefusal::new(
                    "DIRECT_OFFER_SHAPE_MISMATCH",
                    "Settlement output 0 does not pay the expected satoshis to payTo.",
                )
                .to_reply();
            }
            let derivation_json = rec.pay_to_remittance.as_ref().map(|rem| {
                json!({
                    "type": "brc29",
                    "derivationPrefix": rem.derivation_prefix,
                    "derivationSuffix": rem.derivation_suffix,
                    "senderIdentityKey": rem.sender_identity_key,
                })
                .to_string()
            });
            let _ = services.engine.runtime_handle().block_on(
                services.engine.upsert_utxo_with_script(
                    &summary.account_id,
                    summary.generation,
                    UtxoRecord {
                        outpoint: format!("{settle_txid}.0"),
                        txid: settle_txid.clone(),
                        vout: 0,
                        satoshis: *sats,
                        basket: "default".to_string(),
                        state: UtxoState::Spendable,
                        is_change: false,
                        derivation_json,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    Some(out0.locking_script.clone()),
                ),
            );
        }
        ParsedOfferWant::Asset {
            asset_id,
            amount,
            locking_script,
            sym,
            dec,
            ..
        } => {
            if out0.satoshis != 1 || out0.locking_script != *locking_script {
                return DirectOfferRefusal::new(
                    "DIRECT_OFFER_SHAPE_MISMATCH",
                    "Settlement output 0 does not match want.lockingScript.",
                )
                .to_reply();
            }
            if let Some(ref rem) = rec.want_asset_remittance {
                let ledger = load_ledger(services, summary);
                let w_fields = ledger
                    .deploys
                    .iter()
                    .find(|d| d.asset_id == *asset_id)
                    .map(|d| d.fields.clone())
                    .unwrap_or_else(|| BntDeployFields {
                        mode: BntMode::Open,
                        kind: BntKind::Token,
                        iss: vec![summary.identity_key.to_ascii_lowercase()],
                        m: 1,
                        bcn: None,
                        rel: None,
                        relk: None,
                        k: None,
                        sil: None,
                        auth: false,
                        max: None,
                        size: None,
                        sym: sym.clone().or_else(|| rem.sym.clone()),
                        name: None,
                        dec: dec.or(rem.dec),
                        icon: None,
                        ctype: None,
                        c: None,
                        csha: None,
                        clen: None,
                        col: None,
                        hdl: None,
                    });
                let _ = services.engine.runtime_handle().block_on(
                    services.engine.upsert_utxo_with_script(
                        &summary.account_id,
                        summary.generation,
                        UtxoRecord {
                            outpoint: format!("{settle_txid}.0"),
                            txid: settle_txid.clone(),
                            vout: 0,
                            satoshis: 1,
                            basket: rem.basket.clone(),
                            state: UtxoState::Spendable,
                            is_change: false,
                            derivation_json: Some(bnt_utxo_derivation_json(
                                Some(asset_id),
                                &w_fields,
                                "held",
                                *amount,
                                &rem.derivation_prefix,
                                &rem.derivation_suffix,
                                &summary.identity_key,
                                "Direct offer proceeds",
                            )),
                            script_blob_hash: None,
                            spent_by_txid: None,
                        },
                        Some(out0.locking_script.clone()),
                    ),
                );
                if let Err(err) = update_ledger(services, summary, |ledger| {
                    if !ledger.rows.iter().any(|r| r.outpoint == format!("{settle_txid}.0")) {
                        ledger.rows.push(StoredBntRow {
                            outpoint: format!("{settle_txid}.0"),
                            txid: settle_txid.clone(),
                            vout: 0,
                            satoshis: out0.satoshis.max(1),
                            asset_id: rem.asset_id.clone(),
                            basket: rem.basket.clone(),
                            form: "held".to_string(),
                            amount: rem.amount,
                            authority: false,
                            issued: None,
                            locking_script_hex: rem.locking_script_hex.clone(),
                            derivation_prefix: rem.derivation_prefix.clone(),
                            derivation_suffix: rem.derivation_suffix.clone(),
                            spent: false,
                        });
                    }
                    Ok(())
                }) {
                    return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
                }
            }
        }
    }

    // Mark listed lot spent atomically.
    if let Err(err) = update_ledger(services, summary, |ledger| {
        for row in &mut ledger.rows {
            if row.outpoint == offer_id {
                row.spent = true;
            }
        }
        Ok(())
    }) {
        return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
    }

    let ts = now_ms();
    rec.state = "collected".to_string();
    rec.sold_txid = Some(settle_txid.clone());
    rec.collect_txid = Some(settle_txid.clone());
    rec.updated_at = ts;
    if let Err(err) = upsert_record(services, summary, rec) {
        return DirectOfferRefusal::new("STORAGE_ERROR", err).to_reply();
    }

    services.record_app_activity(
        summary,
        json!({
            "id": format!("direct-offer-collect:{settle_txid}"),
            "kind": "earned",
            "method": "market-sale",
            "origin": origin,
            "txid": settle_txid,
            "sats": match &validated.want { ParsedOfferWant::Sats { sats, .. } => *sats, _ => 0 },
            "status": "complete",
            "description": "Collected direct offer proceeds",
            "at": ts,
        }),
    );

    BridgeReply {
        status: 200,
        body: json!({
            "offerId": offer_id,
            "txid": settle_txid,
            "proceeds": proceeds_kind,
        })
        .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brc100_native::dispatch_brc100_request;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn seed_funded_app(tag: &str) -> (Arc<AppServices>, std::path::PathBuf, HashMap<String, String>) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-direct-offer-{tag}-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("directofferuser", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();
        let p2pkh = handcash_bitcoin::signer::address_to_locking_script(&summary.address).unwrap();
        let funding_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "22".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
            ],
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
        let mut funding_beef = handcash_bitcoin::beef::Beef::default();
        funding_beef.bumps.push(funding_bump);
        funding_beef.merge_raw_tx(&funding_raw).unwrap();
        funding_beef.link_matching_bumps();
        let funding_beef_b64 = BASE64.encode(funding_beef.to_bytes().unwrap());
        let brc38_doc = json!({
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "provenTxs": [{
                    "provenTxId": 1,
                    "txid": funding_txid,
                    "height": 800_000,
                    "merkleRoot": funding_txid,
                    "rawTx": funding_raw_b64,
                    "merklePath": funding_bump_b64,
                }],
                "transactions": [{
                    "transactionId": 1,
                    "provenTxId": 1,
                    "txid": funding_txid,
                    "status": "completed",
                    "satoshis": 200_000,
                    "description": "seed funding",
                    "rawTx": funding_raw_b64,
                    "inputBEEF": funding_beef_b64,
                }],
                "outputs": (0..4).map(|vout| json!({
                    "outputId": vout + 1,
                    "transactionId": 1,
                    "txid": funding_txid,
                    "vout": vout,
                    "satoshis": 50_000,
                    "basketId": 1,
                    "spendable": true,
                    "change": true,
                })).collect::<Vec<_>>(),
            }
        });
        svc.engine
            .runtime_handle()
            .block_on(svc.engine.import_brc38(
                &summary.account_id,
                summary.generation,
                brc38_doc.to_string(),
            ))
            .expect("import funding");
        svc.engine.record_holding_checked(now_ms() as u64);

        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://brc-cloud.handcash.io".into());
        (svc, dir, headers)
    }

    #[test]
    fn step12_and_step13_direct_offer_sats_roundtrip_and_inventory() {
        let (svc, dir, headers) = seed_funded_app("sats-roundtrip");

        // Issue 10,000 REF BNT tokens.
        let issue_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/issueBntAsset",
            &headers,
            &json!({ "kind": "token", "sym": "REF", "supply": "10000" }).to_string(),
        );
        assert_eq!(issue_reply.status, 200, "issue failed: {}", issue_reply.body);
        let issued: Value = serde_json::from_str(&issue_reply.body).unwrap();
        let token_id = issued["assetId"].as_str().unwrap().to_string();

        // Step 12a: createDirectOffer (500 REF for 500 sats).
        let create_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/createDirectOffer",
            &headers,
            &json!({
                "give": { "tokenId": token_id, "amount": "500" },
                "want": { "kind": "sats", "sats": 500 }
            })
            .to_string(),
        );
        assert_eq!(create_reply.status, 200, "createDirectOffer failed: {}", create_reply.body);
        let made: Value = serde_json::from_str(&create_reply.body).unwrap();
        let offer = &made["offer"];
        assert_eq!(offer["protocol"].as_str(), Some("handcash-direct-offer"));
        assert_eq!(offer["v"].as_u64(), Some(1));
        assert_eq!(offer["give"]["tokenId"].as_str(), Some(token_id.as_str()));
        assert_eq!(offer["give"]["amount"].as_str(), Some("500"));
        assert_eq!(offer["want"]["kind"].as_str(), Some("sats"));
        assert_eq!(offer["want"]["sats"].as_u64(), Some(500));
        let unlock_hex = offer["sellerUnlockingScript"].as_str().unwrap();
        let push_len = usize::from_str_radix(&unlock_hex[0..2], 16).unwrap();
        assert_eq!(&unlock_hex[2 * push_len..2 * push_len + 2], "c3");
        let offer_id = offer["offerId"].as_str().unwrap().to_string();

        // While listed: lot is NOT in spendable p bntft inventory, balance is 9,500, listDirectOffers shows listed.
        let mid_outputs_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/listOutputs",
            &headers,
            &json!({ "basket": "p bntft all", "includeTags": true, "limit": 100, "offset": 0 }).to_string(),
        );
        assert_eq!(mid_outputs_reply.status, 200);
        let mid_outputs: Value = serde_json::from_str(&mid_outputs_reply.body).unwrap();
        let mid_rows = mid_outputs["outputs"].as_array().unwrap();
        assert!(!mid_rows.iter().any(|r| r["outpoint"].as_str().unwrap_or("").replace('_', ".") == offer_id));
        let mid_assets: Value = serde_json::from_str(
            &dispatch_brc100_request(&svc, "POST", "/listBntAssets", &headers, "{}").body,
        )
        .unwrap();
        let mid_ref = mid_assets["assets"].as_array().unwrap().iter().find(|a| a["assetId"].as_str() == Some(token_id.as_str())).unwrap();
        assert_eq!(mid_ref["balance"].as_str(), Some("9500"));

        // Tampered offer price must fail signature verification.
        let mut tampered = offer.clone();
        tampered["want"]["sats"] = json!(499);
        let bad_buy = dispatch_brc100_request(
            &svc,
            "POST",
            "/buyDirectOffer",
            &headers,
            &json!({ "offer": tampered }).to_string(),
        );
        assert_eq!(bad_buy.status, 400);
        assert!(bad_buy.body.contains("unbound-signature"), "unexpected: {}", bad_buy.body);

        // Step 12b: buyDirectOffer (self-purchase).
        let buy_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/buyDirectOffer",
            &headers,
            &json!({ "offer": offer }).to_string(),
        );
        assert_eq!(buy_reply.status, 200, "buyDirectOffer failed: {}", buy_reply.body);
        let bought: Value = serde_json::from_str(&buy_reply.body).unwrap();
        let buy_txid = bought["txid"].as_str().unwrap().to_string();
        assert_eq!(buy_txid.len(), 64);
        assert_eq!(bought["offerId"].as_str(), Some(offer_id.as_str()));
        assert_eq!(bought["settle"].as_str(), Some("selfCollect"));

        // Step 12c: listDirectOffers shows seller record collected (not listed).
        let listed_reply = dispatch_brc100_request(&svc, "POST", "/listDirectOffers", &headers, "{}");
        assert_eq!(listed_reply.status, 200);
        let listed: Value = serde_json::from_str(&listed_reply.body).unwrap();
        let mine = listed["offers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["offer"]["offerId"].as_str() == Some(offer_id.as_str()) && r["role"].as_str() == Some("seller"))
            .expect("seller record missing");
        assert_eq!(mine["state"].as_str(), Some("collected"));

        // collectDirectOfferProceeds is idempotent on already-collected self-purchase.
        let collect_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/collectDirectOfferProceeds",
            &headers,
            &json!({ "offerId": offer_id, "txid": buy_txid }).to_string(),
        );
        assert_eq!(collect_reply.status, 200, "collect failed: {}", collect_reply.body);
        let collected: Value = serde_json::from_str(&collect_reply.body).unwrap();
        assert_eq!(collected["proceeds"].as_str(), Some("sats"));

        // Step 13: inventory-after checks.
        let after_outputs: Value = serde_json::from_str(
            &dispatch_brc100_request(
                &svc,
                "POST",
                "/listOutputs",
                &headers,
                &json!({ "basket": "p bntft all", "includeTags": true, "limit": 100, "offset": 0 }).to_string(),
            )
            .body,
        )
        .unwrap();
        let token_rows = after_outputs["outputs"].as_array().unwrap();
        assert!(token_rows.iter().any(|r| r["outpoint"].as_str().unwrap_or("").starts_with(&buy_txid)));
        assert!(!token_rows.iter().any(|r| r["outpoint"].as_str().unwrap_or("").replace('_', ".") == offer_id));
        let after_assets: Value = serde_json::from_str(
            &dispatch_brc100_request(&svc, "POST", "/listBntAssets", &headers, "{}").body,
        )
        .unwrap();
        let bnt_row = after_assets["assets"].as_array().unwrap().iter().find(|a| a["assetId"].as_str() == Some(token_id.as_str())).unwrap();
        assert_eq!(bnt_row["balance"].as_str(), Some("10000"));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_offer_token_swap_and_cancel_roundtrip() {
        let (svc, dir, headers) = seed_funded_app("swap-and-cancel");

        let demo_id = serde_json::from_str::<Value>(
            &dispatch_brc100_request(
                &svc,
                "POST",
                "/issueBntAsset",
                &headers,
                &json!({ "kind": "token", "sym": "DEMO", "supply": "2000" }).to_string(),
            )
            .body,
        )
        .unwrap()["assetId"]
        .as_str()
        .unwrap()
        .to_string();
        let pair_id = serde_json::from_str::<Value>(
            &dispatch_brc100_request(
                &svc,
                "POST",
                "/issueBntAsset",
                &headers,
                &json!({ "kind": "token", "sym": "PAIR", "supply": "1000" }).to_string(),
            )
            .body,
        )
        .unwrap()["assetId"]
        .as_str()
        .unwrap()
        .to_string();

        // Same-asset swap refused.
        let same_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/createDirectOffer",
            &headers,
            &json!({
                "give": { "tokenId": demo_id, "amount": "100" },
                "want": { "kind": "token", "tokenId": demo_id, "amount": "50" }
            })
            .to_string(),
        );
        assert_eq!(same_reply.status, 400);
        assert!(same_reply.body.contains("same-token"));

        // Token-for-token direct offer + buy.
        let pair_offer_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/createDirectOffer",
            &headers,
            &json!({
                "give": { "tokenId": demo_id, "amount": "400" },
                "want": { "kind": "token", "tokenId": pair_id, "amount": "250", "sym": "PAIR" }
            })
            .to_string(),
        );
        assert_eq!(pair_offer_reply.status, 200, "token offer failed: {}", pair_offer_reply.body);
        let pair_offer = serde_json::from_str::<Value>(&pair_offer_reply.body).unwrap()["offer"].clone();
        assert_eq!(pair_offer["want"]["kind"].as_str(), Some("token"));
        assert_eq!(pair_offer["want"]["tokenId"].as_str(), Some(pair_id.as_str()));

        let buy_pair_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/buyDirectOffer",
            &headers,
            &json!({ "offer": pair_offer }).to_string(),
        );
        assert_eq!(buy_pair_reply.status, 200, "token swap buy failed: {}", buy_pair_reply.body);

        // Cancel flow: create offer -> cancel -> full balance restored + cannot buy cancelled offer.
        let cancel_offer_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/createDirectOffer",
            &headers,
            &json!({
                "give": { "tokenId": demo_id, "amount": "300" },
                "want": { "kind": "sats", "sats": 1000 }
            })
            .to_string(),
        );
        assert_eq!(cancel_offer_reply.status, 200, "create for cancel failed: {}", cancel_offer_reply.body);
        let cancel_offer = serde_json::from_str::<Value>(&cancel_offer_reply.body).unwrap()["offer"].clone();
        let cancel_offer_id = cancel_offer["offerId"].as_str().unwrap().to_string();

        let cancel_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/cancelDirectOffer",
            &headers,
            &json!({ "offerId": cancel_offer_id }).to_string(),
        );
        assert_eq!(cancel_reply.status, 200, "cancelDirectOffer failed: {}", cancel_reply.body);
        let cancelled: Value = serde_json::from_str(&cancel_reply.body).unwrap();
        assert_eq!(cancelled["txid"].as_str().unwrap().len(), 64);

        // Cancelled offer cannot be bought.
        let buy_cancelled = dispatch_brc100_request(
            &svc,
            "POST",
            "/buyDirectOffer",
            &headers,
            &json!({ "offer": cancel_offer }).to_string(),
        );
        assert_eq!(buy_cancelled.status, 400);
        assert!(buy_cancelled.body.contains("offer-not-listed"));

        // Balances restored to full supply for both tokens.
        let assets: Value = serde_json::from_str(
            &dispatch_brc100_request(&svc, "POST", "/listBntAssets", &headers, "{}").body,
        )
        .unwrap();
        let arr = assets["assets"].as_array().unwrap();
        assert_eq!(arr.iter().find(|a| a["assetId"].as_str() == Some(demo_id.as_str())).unwrap()["balance"].as_str(), Some("2000"));
        assert_eq!(arr.iter().find(|a| a["assetId"].as_str() == Some(pair_id.as_str())).unwrap()["balance"].as_str(), Some("1000"));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_offer_bridge_enforces_consent_and_preflight_refusals() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let (svc, dir, headers) = seed_funded_app("consent-gate");

        // Connect origin first.
        let s = Arc::clone(&svc);
        let h = headers.clone();
        let connect_worker = std::thread::spawn(move || {
            crate::brc100_native::handle_brc100_request(&s, "POST", "/waitForAuthentication", &h, "{}")
        });
        let connect_id = loop {
            if let Some(crate::brc100_native::PendingPermissionModal::Connect(v)) =
                crate::brc100_native::current_pending_permission()
            {
                break v.id;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(crate::brc100_native::resolve_pending_permission(connect_id, true));
        assert_eq!(connect_worker.join().unwrap().status, 200);

        // listDirectOffers is a silent connected read (no consent prompt, never UNKNOWN_METHOD).
        let list_reply = crate::brc100_native::handle_brc100_request(
            &svc,
            "POST",
            "/listDirectOffers",
            &headers,
            "{}",
        );
        assert_eq!(list_reply.status, 200, "listDirectOffers failed: {}", list_reply.body);
        assert!(!list_reply.body.contains("UNKNOWN_METHOD"));

        // Invalid createDirectOffer fails at preflight BEFORE prompting (never UNKNOWN_METHOD).
        let bad_create = crate::brc100_native::handle_brc100_request(
            &svc,
            "POST",
            "/createDirectOffer",
            &headers,
            &json!({ "give": {}, "want": {} }).to_string(),
        );
        assert_eq!(bad_create.status, 400);
        assert!(bad_create.body.contains("invalid-offer"));
        assert!(!bad_create.body.contains("UNKNOWN_METHOD"));

        // Valid createDirectOffer requires explicit interactive action approval (denying returns 403).
        let issue_reply = dispatch_brc100_request(
            &svc,
            "POST",
            "/issueBntAsset",
            &headers,
            &json!({ "kind": "token", "sym": "GATE", "supply": "1000" }).to_string(),
        );
        let token_id = serde_json::from_str::<Value>(&issue_reply.body).unwrap()["assetId"]
            .as_str()
            .unwrap()
            .to_string();
        let s2 = Arc::clone(&svc);
        let h2 = headers.clone();
        let body = json!({
            "give": { "tokenId": token_id, "amount": "100" },
            "want": { "kind": "sats", "sats": 250 }
        })
        .to_string();
        let create_worker = std::thread::spawn(move || {
            crate::brc100_native::handle_brc100_request(&s2, "POST", "/createDirectOffer", &h2, &body)
        });
        let action_id = loop {
            if let Some(crate::brc100_native::PendingPermissionModal::Action(v)) =
                crate::brc100_native::current_pending_permission()
            {
                assert!(
                    matches!(v.amount_primary.as_deref(), Some("250 sats" | "0.00000250 BSV")),
                    "unexpected amount_primary: {:?}",
                    v.amount_primary
                );
                assert!(
                    v.details.iter().any(|l| l.starts_with("Give:"))
                        && v.details.iter().any(|l| l.starts_with("Want:")),
                    "expected Give/Want consent details, got: {:?}",
                    v.details
                );
                break v.id;
            }
            if create_worker.is_finished() {
                let early = create_worker.join().unwrap();
                panic!("expected consent prompt for createDirectOffer, got {}: {}", early.status, early.body);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(crate::brc100_native::resolve_pending_permission(action_id, false));
        let denied = create_worker.join().unwrap();
        assert_eq!(denied.status, 403);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_offer_rejects_expired_and_malformed_terms() {
        let seller_sk = handcash_primitives::keys::SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let seller_pub = seller_sk.public_key_compressed().unwrap();
        let seller_hex = encode_hex(&seller_pub);
        let pay_to = p2pkh_address_from_pubkey(&seller_pub, false);
        let asset_id = "aa".repeat(20);
        let fields = BntDeployFields {
            mode: BntMode::Open,
            kind: BntKind::Token,
            iss: vec![seller_hex.clone()],
            m: 1,
            bcn: None,
            rel: None,
            relk: None,
            k: None,
            sil: None,
            auth: false,
            max: Some(1000),
            size: None,
            sym: Some("TKN".into()),
            name: None,
            dec: Some(2),
            icon: None,
            ctype: None,
            c: None,
            csha: None,
            clen: None,
            col: None,
            hdl: None,
        };
        let held_script = bnt_held_lock(&asset_id, 10, &fields, &seller_pub).unwrap();
        let base_offer = |expires_at: Option<i64>, filing: &str, dec: u64| {
            json!({
                "offer": {
                    "protocol": DIRECT_OFFER_PROTOCOL,
                    "v": DIRECT_OFFER_VERSION,
                    "offerId": format!("{}.0", "22".repeat(32)),
                    "seller": seller_hex,
                    "payTo": pay_to,
                    "expiresAt": expires_at,
                    "give": {
                        "tokenId": asset_id,
                        "amount": "10",
                        "lockingScript": encode_hex(&held_script),
                        "filing": filing,
                        "dec": dec,
                    },
                    "want": {
                        "kind": "sats",
                        "sats": 500,
                    },
                    "sellerUnlockScript": "00",
                }
            })
        };
        // Expired offer must fail with offer-expired (`HC-S22-02`).
        let err_exp = parse_and_validate_offer(&base_offer(Some(1), "bntft", 2)).err().unwrap();
        assert_eq!(err_exp.code, "offer-expired");
        // Invalid filing must fail (`HC-S22-05`).
        let err_filing = parse_and_validate_offer(&base_offer(Some(now_ms() + 60_000), "bogus", 2)).err().unwrap();
        assert_eq!(err_filing.code, "invalid-offer");
        // Excessive decimals must fail (`HC-S22-05`).
        let err_dec = parse_and_validate_offer(&base_offer(Some(now_ms() + 60_000), "bntft", 19)).err().unwrap();
        assert_eq!(err_dec.code, "invalid-offer");
    }

    #[test]
    fn ipt_direct_offer_create_buy_cancel_and_want_linkage_guard() {
        let (svc, dir, headers) = seed_funded_app("ipt-e2e");
        let summary = svc.current_session_summary().unwrap();
        let deriver = KeyDeriver::new(svc.active_root_secret().unwrap());

        // 1. Issue a singleton IPT token (`iptft`).
        let secret = [0x42u8; 32];
        let rel_hex = encode_hex(&handcash_primitives::keys::hash160(&secret));
        let issue_reply = crate::bnt_native::issue_countersigned_asset(
            &svc,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "IPTD", "supply": "500", "rel": rel_hex }),
            Some("handcash".into()),
        );
        assert_eq!(issue_reply.status, 200, "IPT issue failed: {}", issue_reply.body);
        let ipt_id = serde_json::from_str::<Value>(&issue_reply.body).unwrap()["assetId"]
            .as_str().unwrap().to_string();

        // 2. BRC-254 §10 rule 3: wanting a countersigned IPT WITHOUT wantLinkage MUST fail closed!
        let no_link = create_direct_offer(
            &svc,
            &summary,
            &deriver,
            &json!({
                "give": { "tokenId": ipt_id, "amount": "10" },
                "want": { "kind": "asset", "tokenId": "11".repeat(20), "amount": "5" }
            }),
            Some("handcash".into()),
        );
        assert_eq!(no_link.status, 200, "open-want should succeed: {}", no_link.body);
        // Cancel that open-want offer first.
        let open_want_id = serde_json::from_str::<Value>(&no_link.body).unwrap()["offer"]["offerId"].as_str().unwrap().to_string();
        let cancel_rep = cancel_direct_offer(
            &svc,
            &summary,
            &deriver,
            &json!({ "offerId": open_want_id }),
            Some("handcash".into()),
        );
        assert_eq!(cancel_rep.status, 200, "IPT direct offer cancel failed: {}", cancel_rep.body);

        // Issue a second IPT token so we can test wanting an IPT without vs with wantLinkage.
        let issue2 = crate::bnt_native::issue_countersigned_asset(
            &svc,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "IPT2", "supply": "100", "rel": rel_hex }),
            Some("handcash".into()),
        );
        assert_eq!(issue2.status, 200);
        let ipt2_id = serde_json::from_str::<Value>(&issue2.body).unwrap()["assetId"].as_str().unwrap().to_string();
        let bad_ipt_want = create_direct_offer(
            &svc,
            &summary,
            &deriver,
            &json!({
                "give": { "tokenId": ipt_id, "amount": "10" },
                "want": { "kind": "asset", "tokenId": ipt2_id, "amount": "5" }
            }),
            Some("handcash".into()),
        );
        assert_eq!(bad_ipt_want.status, 400);
        assert!(bad_ipt_want.body.contains("countersigned-want"), "unexpected: {}", bad_ipt_want.body);

        // 3. Create an IPT-for-sats direct offer and verify filing == iptft + full settlement!
        let created = create_direct_offer(
            &svc,
            &summary,
            &deriver,
            &json!({
                "give": { "tokenId": ipt_id, "amount": "50" },
                "want": { "kind": "sats", "sats": 500 }
            }),
            Some("handcash".into()),
        );
        assert_eq!(created.status, 200, "IPT direct offer create failed: {}", created.body);
        let created_val: Value = serde_json::from_str(&created.body).unwrap();
        assert_eq!(created_val["offer"]["give"]["filing"].as_str(), Some("iptft"));

        // Buy the IPT direct offer -> completes vin 0 with <issuerSig(0x41)> OP_1 <holderSig(0xC3)>!
        let bought = buy_direct_offer(
            &svc,
            &summary,
            &deriver,
            &json!({ "offer": created_val["offer"] }),
            Some("handcash".into()),
        );
        assert_eq!(bought.status, 200, "IPT direct offer buy failed: {}", bought.body);
        let buy_txid = serde_json::from_str::<Value>(&bought.body).unwrap()["txid"].as_str().unwrap().to_string();
        let (_, buy_beef_bytes) = svc.engine.get_tx_source_bytes(&summary.account_id, summary.generation, &buy_txid).unwrap().unwrap();
        let buy_beef = Beef::from_bytes(&buy_beef_bytes).unwrap();
        let buy_tx = buy_beef.find_tx(&buy_txid).unwrap();
        let parent_tx = buy_beef.find_tx(&buy_tx.inputs[0].prev_txid).unwrap();
        let prev_out = &parent_tx.outputs[buy_tx.inputs[0].prev_vout as usize];
        let Some(ParsedBntScript::Held { holder, rules, .. }) = parse_bnt_script_output(&prev_out.locking_script) else {
            panic!("expected IPT held parent output");
        };
        crate::bnt_native::verify_bnt_input_sig(buy_tx, 0, &prev_out.locking_script, 1, &holder, &rules)
            .expect("IPT direct offer settlement tx must pass full BRC-253 script verification");

        let _ = headers;
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn proven_rejected_blocks_direct_offer_before_unlock_verify() {
        let rejected = handcash_net::BroadcastVerdict::ProvenRejected {
            provider: "arcade".into(),
            status_code: 466,
            reason: "missing input".into(),
            conflict_txid: None,
            conflict_outpoints: vec![],
        };
        let err = ensure_offer_broadcast_accepted(Some(&rejected))
            .expect_err("ProvenRejected must block direct offer before unlock verification");
        assert_eq!(err.code, "BROADCAST_REJECTED");
        assert!(err.message.contains("missing input"));
        assert!(ensure_offer_broadcast_accepted(None).is_ok());
    }
}
