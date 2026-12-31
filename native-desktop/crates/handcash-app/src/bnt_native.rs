// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust BRC-255 (BNT) asset issuance, minting, transfer, and listing
//! for the native BRC-100 bridge (`issueBntAsset`, `mintBntAsset`, `transferBntAsset`, `listBntAssets`).

use crate::state::{now_ms, AppServices, SessionSummary};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{hash160, Counterparty, KeyDeriver};
use handcash_shell::bridge_protocol::BridgeReply;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const BNT_MIN_SILENCE_SECONDS: u64 = 604_800;
pub const BNT_MAX_ICON_BYTES: usize = 96 * 1024;
pub const BNT_MAX_CONTENT_BYTES: usize = 1024 * 1024;
pub const HANDLE_CARD_MODEL_TYPE: &str = "model/gltf-binary";
/// Well-known NUMS point nobody holds (`src/wallet/bnt/wallet.ts:BNT_BURN_HOLDER`).
pub const BNT_BURN_HOLDER: &str = "0250929b74c1a04954b78b4b6035e97a5e078a5a0f28ec96d547bfee9ace803ac0";

const BNT_LEDGER_KEY_PREFIX: &str = "handcash.bnt.nativeLedger.v1";

/// Unified read-only BNT/IPT holding projection carried in `WalletSnapshot` so
/// Collectables/Inventory updates reactively across ledger, AccountStore, BRC-39
/// restore, BRC-100 internalizeAction, legacy ToolboxDb, and `bnt` messagebox.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotBntAsset {
    pub asset_id: String,
    pub kind: String,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sym: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub dec: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default)]
    pub issuers: Vec<String>,
    pub balance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<String>,
    pub outputs: usize,
    pub authority: bool,
    pub deploy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    pub supply_policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_max: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_issued_units: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_issued_members: Option<String>,
    /// BRC-253 IPT beacon lifecycle phase (`live`, `ended`, `released`, `unknown`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipt_phase: Option<String>,
    /// BRC-253 IPT transfer/acceptance status (`issuer-accepted`, `proposal-pending`, `released`, `refused`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipt_status: Option<String>,
    /// Number of durable pending holder proposals awaiting remote issuer countersignature.
    #[serde(default)]
    pub ipt_pending_count: usize,
    /// True when the active account is listed as an issuer for this IPT asset.
    #[serde(default)]
    pub ipt_is_issuer: bool,
    /// Latest known beacon outpoint (`txid_vout`) for this IPT asset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipt_beacon_tip: Option<String>,
}
const BNT_MARKER: &[u8; 3] = b"bnt";
const IPT_MARKER: &[u8; 3] = b"ipt";

const OP_0: u8 = 0x00;
const OP_PUSHDATA1: u8 = 0x4c;
const OP_PUSHDATA2: u8 = 0x4d;
const OP_PUSHDATA4: u8 = 0x4e;
const OP_1: u8 = 0x51;
const OP_IF: u8 = 0x63;
const OP_ELSE: u8 = 0x67;
const OP_ENDIF: u8 = 0x68;
const OP_2DROP: u8 = 0x6d;
const OP_DROP: u8 = 0x75;
const OP_EQUAL: u8 = 0x87;
const OP_HASH160: u8 = 0xa9;
const OP_CHECKSIG: u8 = 0xac;
const OP_CHECKSIGVERIFY: u8 = 0xad;
const OP_CHECKMULTISIG: u8 = 0xae;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BntRefusal {
    pub reason: &'static str,
    pub message: String,
}

impl BntRefusal {
    pub fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }

    pub fn code(&self) -> String {
        format!("BNT_{}", self.reason.to_ascii_uppercase().replace('-', "_"))
    }

    pub fn to_reply(&self) -> BridgeReply {
        BridgeReply {
            status: 400,
            body: json!({
                "status": "error",
                "code": self.code(),
                "description": self.message,
            })
            .to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BntMode {
    Open,
    Countersign,
}

impl BntMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Countersign => "countersign",
        }
    }

    fn marker(self) -> &'static [u8; 3] {
        match self {
            Self::Open => BNT_MARKER,
            Self::Countersign => IPT_MARKER,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BntKind {
    Token,
    Item,
}

impl BntKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Token => "token",
            Self::Item => "item",
        }
    }
}

pub fn bnt_basket(kind: BntKind, mode: BntMode) -> &'static str {
    match (kind, mode) {
        (BntKind::Token, BntMode::Open) => "bntft",
        (BntKind::Item, BntMode::Open) => "bntnft",
        (BntKind::Token, BntMode::Countersign) => "iptft",
        (BntKind::Item, BntMode::Countersign) => "iptnft",
    }
}

/// 1:1 with `rowTags` in `src/wallet/bnt/wallet.ts`.
pub fn bnt_row_tags(
    asset_id: &str,
    fields: &BntDeployFields,
    form: &str,
    amount: u64,
) -> Vec<String> {
    let is_ipt = fields.mode == BntMode::Countersign;
    let basket = bnt_basket(fields.kind, fields.mode);
    let mut tags = vec![
        if is_ipt { "ipt".to_string() } else { "bnt".to_string() },
        format!("{basket}:{asset_id}"),
        if form == "authority" {
            if is_ipt { "ipt-authority".to_string() } else { "bnt-authority".to_string() }
        } else {
            format!("amt:{amount}")
        },
    ];
    if let Some(ref sym) = fields.sym {
        let s = sym.trim();
        if !s.is_empty() {
            tags.push(format!("sym:{s}"));
        }
    }
    if let Some(ref name) = fields.name {
        let n = name.trim();
        if !n.is_empty() {
            tags.push(format!("name:{n}"));
        }
    }
    if let Some(ref col) = fields.col {
        let c = col.trim();
        if !c.is_empty() {
            tags.push(format!("collection:{c}"));
        }
    }
    if let Some(creator) = fields.iss.first() {
        tags.push(format!("creator:{creator}"));
    }
    tags
}

/// 1:1 with `rowInstructions` in `src/wallet/bnt/wallet.ts`.
pub fn bnt_row_custom_instructions(
    asset_id: Option<&str>,
    fields: &BntDeployFields,
    form: &str,
    amount: u64,
    derivation_prefix: &str,
    derivation_suffix: &str,
    sender_identity_key: &str,
) -> String {
    let mut obj = json!({
        "kind": fields.kind.as_str(),
        "mode": fields.mode.as_str(),
        "form": form,
        "amt": amount.to_string(),
        "derivationPrefix": derivation_prefix,
        "derivationSuffix": derivation_suffix,
        "senderIdentityKey": sender_identity_key,
    });
    if let Some(id) = asset_id {
        obj["asset"] = Value::String(id.to_string());
    }
    if let Some(ref sym) = fields.sym {
        obj["sym"] = Value::String(sym.clone());
    }
    if let Some(dec) = fields.dec {
        obj["dec"] = Value::from(dec);
    }
    if let Some(ref name) = fields.name {
        obj["name"] = Value::String(name.clone());
    }
    if let Some(ref col) = fields.col {
        obj["col"] = Value::String(col.clone());
    }
    obj.to_string()
}

pub(crate) fn bnt_utxo_derivation_json(
    asset_id: Option<&str>,
    fields: &BntDeployFields,
    form: &str,
    amount: u64,
    derivation_prefix: &str,
    derivation_suffix: &str,
    sender_identity_key: &str,
    output_description: &str,
) -> String {
    let ci = bnt_row_custom_instructions(
        asset_id,
        fields,
        form,
        amount,
        derivation_prefix,
        derivation_suffix,
        sender_identity_key,
    );
    let tags = bnt_row_tags(asset_id.unwrap_or("deploy"), fields, form, amount);
    let mut obj = json!({
        "p": if fields.mode == BntMode::Countersign { "ipt" } else { "bnt" },
        "op": form,
        "kind": fields.kind.as_str(),
        "mode": fields.mode.as_str(),
        "amt": amount.to_string(),
        "tags": tags,
        "customInstructions": ci,
        "outputDescription": output_description,
        "derivationPrefix": derivation_prefix,
        "derivationSuffix": derivation_suffix,
        "senderIdentityKey": sender_identity_key,
    });
    if let Some(id) = asset_id {
        obj["id"] = Value::String(id.to_string());
        obj["tokenId"] = Value::String(id.to_string());
    }
    if let Some(ref sym) = fields.sym {
        obj["sym"] = Value::String(sym.clone());
    }
    if let Some(dec) = fields.dec {
        obj["dec"] = Value::from(dec);
    }
    if let Some(ref name) = fields.name {
        obj["name"] = Value::String(name.clone());
    }
    obj.to_string()
}

#[derive(Debug, Clone)]
pub struct BntBasketOutput {
    pub outpoint: String,
    pub satoshis: u64,
    pub locking_script_hex: String,
    pub tags: Vec<String>,
    pub custom_instructions: String,
    pub output_description: String,
}

/// Return all unspent BNT/IPT ledger rows matching `basket` formatted for BRC-100 `listOutputs`.
pub fn list_bnt_outputs_for_basket(
    services: &AppServices,
    summary: &SessionSummary,
    basket: &str,
) -> Vec<BntBasketOutput> {
    let ledger = load_effective_ledger(services, summary);
    let mut out = Vec::new();
    for row in &ledger.rows {
        if row.spent || row.basket != basket {
            continue;
        }
        let Some(deploy) = ledger
            .deploys
            .iter()
            .find(|d| row_matches_deploy(row, d))
        else {
            continue;
        };
        let tags = bnt_row_tags(&row.asset_id, &deploy.fields, &row.form, row.amount);
        let row_sender = ledger
            .row_senders
            .get(&normalize_outpoint_key(&row.outpoint))
            .or_else(|| ledger.row_senders.get(&row.outpoint))
            .map(String::as_str)
            .unwrap_or(summary.identity_key.as_str());
        let ci = bnt_row_custom_instructions(
            Some(&row.asset_id),
            &deploy.fields,
            &row.form,
            row.amount,
            &row.derivation_prefix,
            &row.derivation_suffix,
            row_sender,
        );
        let desc = format!(
            "{} {} {}",
            if deploy.fields.mode == BntMode::Countersign { "IPT" } else { "BNT" },
            deploy.fields.kind.as_str(),
            row.form
        );
        out.push(BntBasketOutput {
            outpoint: row.outpoint.clone(),
            satoshis: 1,
            locking_script_hex: row.locking_script_hex.clone(),
            tags,
            custom_instructions: ci,
            output_description: desc,
        });
    }
    out
}

fn bnt_icon_data_url(icon: Option<&BntMedia>) -> Option<String> {
    let media = icon?;
    if media.bytes.is_empty() || media.media_type.trim().is_empty() {
        return None;
    }
    Some(format!(
        "data:{};base64,{}",
        media.media_type.trim(),
        BASE64.encode(&media.bytes)
    ))
}

pub(crate) fn bnt_activity_image_url(fields: &BntDeployFields) -> Option<String> {
    if let Some(url) = bnt_icon_data_url(fields.icon.as_ref()) {
        return Some(url);
    }
    if fields.kind == BntKind::Item {
        if let (Some(ctype), Some(bytes)) = (fields.ctype.as_deref(), fields.c.as_deref()) {
            let ct = ctype.trim();
            if ct.to_ascii_lowercase().starts_with("image/")
                && !bytes.is_empty()
                && bytes.len() <= 256 * 1024
            {
                return Some(format!("data:{ct};base64,{}", BASE64.encode(bytes)));
            }
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BntMedia {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BntDeployFields {
    pub mode: BntMode,
    pub kind: BntKind,
    pub iss: Vec<String>,
    pub m: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bcn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relk: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sil: Option<u64>,
    #[serde(default)]
    pub auth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sym: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dec: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<BntMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub c: Option<Vec<u8>>,
    /// BRC-255 non-critical 32-byte SHA-256 digest (64 lowercase hex) of off-chain item content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csha: Option<String>,
    /// BRC-255 non-critical exact byte length of off-chain item content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clen: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdl: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedIssueBnt {
    pub fields: BntDeployFields,
    pub supply: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BntIssued {
    pub units: u64,
    pub members: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredBntDeploy {
    pub asset_id: String,
    pub txid: String,
    pub vout: u32,
    pub fields: BntDeployFields,
    pub supply: u64,
    pub created_at_ms: i64,
    #[serde(default)]
    pub countersigned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_custody: Option<String>,
}

fn default_one_sat() -> u64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredBntRow {
    pub outpoint: String,
    pub txid: String,
    pub vout: u32,
    #[serde(default = "default_one_sat")]
    pub satoshis: u64,
    pub asset_id: String,
    pub basket: String,
    pub form: String,
    pub amount: u64,
    pub authority: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued: Option<BntIssued>,
    pub locking_script_hex: String,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
    pub spent: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BntLedger {
    pub deploys: Vec<StoredBntDeploy>,
    pub rows: Vec<StoredBntRow>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub row_senders: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dropped_assets: Vec<String>,
    /// Verified BRC-52 `serverCertificate` delegations: lowercase dev pubkey -> lowercase root certifier pubkey.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub delegated_issuers: std::collections::HashMap<String, String>,
}

pub(crate) fn delegated_issuer_root(
    services: &AppServices,
    chain: &str,
    issuer_key: &str,
) -> Option<String> {
    let target = handcash_bitcoin::issuer::normalize_issuer_identity_key(issuer_key)?;
    let summary = services.current_session_summary()?;
    if summary.chain != chain {
        return None;
    }
    with_ledger(services, &summary, |ledger| {
        ledger.delegated_issuers.get(&target).cloned()
    })
}

fn is_compressed_pubkey_hex(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 66 {
        return false;
    }
    if !(b[0] == b'0' && (b[1] == b'2' || b[1] == b'3')) {
        return false;
    }
    b.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_bnt_asset_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_countersigned_asset_id(s: &str) -> bool {
    if is_bnt_asset_id(s) {
        return true;
    }
    let Some((txid, vout)) = s.split_once('_') else {
        return false;
    };
    txid.len() == 64
        && txid.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && !vout.is_empty()
        && vout.bytes().all(|c| c.is_ascii_digit())
}

fn is_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn has_url_scheme(s: &str) -> bool {
    let bytes = s.as_bytes();
    for i in 0..bytes.len().saturating_sub(3) {
        if bytes[i] == b':' && bytes[i + 1] == b'/' && bytes[i + 2] == b'/' && i > 0 {
            let mut start = i;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric()
                    || matches!(bytes[start - 1], b'+' | b'.' | b'-'))
            {
                start -= 1;
            }
            if start < i && bytes[start].is_ascii_alphabetic() {
                return true;
            }
        }
    }
    false
}

fn check_text(name: &str, value: Option<&str>) -> Result<(), BntRefusal> {
    let Some(v) = value else { return Ok(()) };
    if v.trim().is_empty() || v.len() > 256 {
        return Err(BntRefusal::new(
            "bad-asset-args",
            format!("{name} is 1 to 256 characters."),
        ));
    }
    if has_url_scheme(v) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            format!("{name} may not contain a URL."),
        ));
    }
    Ok(())
}

pub(crate) fn parse_positive_u64(val: Option<&Value>, label: &str) -> Result<u64, BntRefusal> {
    let text = match val {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => {
            if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    format!("{label} must be a whole number from 1 to 2^64-1."),
                ));
            }
        }
        _ => String::new(),
    };
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            format!("{label} must be a whole number from 1 to 2^64-1."),
        ));
    }
    let parsed = text.parse::<u64>().map_err(|_| {
        BntRefusal::new(
            "bad-asset-args",
            format!("{label} must be a whole number from 1 to 2^64-1."),
        )
    })?;
    if parsed == 0 {
        return Err(BntRefusal::new(
            "bad-asset-args",
            format!("{label} must be a whole number from 1 to 2^64-1."),
        ));
    }
    Ok(parsed)
}

fn parse_media(val: Option<&Value>, max_bytes: usize, what: &str) -> Result<Option<BntMedia>, BntRefusal> {
    let Some(v) = val else { return Ok(None) };
    if v.is_null() {
        return Ok(None);
    }
    let media_type = v
        .get("mediaType")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let b64 = v.get("base64").and_then(Value::as_str).unwrap_or("");
    let bytes = BASE64.decode(b64.trim()).unwrap_or_default();
    if media_type.is_empty() || bytes.is_empty() || bytes.len() > max_bytes {
        return Err(BntRefusal::new(
            "bad-asset-args",
            format!(
                "The {what} needs a media type and 1 byte to {} KiB.",
                max_bytes / 1024
            ),
        ));
    }
    check_text(&format!("{what} media type"), Some(media_type))?;
    Ok(Some(BntMedia {
        media_type: media_type.to_string(),
        bytes,
    }))
}

fn outpoint_bytes(outpoint: &str) -> Result<[u8; 36], BntRefusal> {
    let Some((txid, vout_str)) = outpoint.split_once('_') else {
        return Err(BntRefusal::new("bad-asset-args", "bcn is a txid_vout outpoint."));
    };
    if !is_hex_64(txid) {
        return Err(BntRefusal::new("bad-asset-args", "bcn is a txid_vout outpoint."));
    }
    let vout: u32 = vout_str
        .parse()
        .map_err(|_| BntRefusal::new("bad-asset-args", "bcn is a txid_vout outpoint."))?;
    let mut raw = decode_hex(txid)
        .map_err(|_| BntRefusal::new("bad-asset-args", "bcn is a txid_vout outpoint."))?;
    raw.reverse();
    let mut out = [0u8; 36];
    out[..32].copy_from_slice(&raw);
    out[32..36].copy_from_slice(&vout.to_le_bytes());
    Ok(out)
}

/// 1:1 with `bntIssueFields` in `src/wallet/bnt/wallet.ts`.
pub fn validate_issue_bnt_args(
    body: &Value,
    identity_key: &str,
) -> Result<ValidatedIssueBnt, BntRefusal> {
    let mode = match body.get("mode") {
        None | Some(Value::Null) => BntMode::Open,
        Some(Value::String(s)) if s == "open" => BntMode::Open,
        Some(Value::String(s)) if s == "countersign" => BntMode::Countersign,
        _ => {
            return Err(BntRefusal::new(
                "unsupported-mode",
                "Mode is \"open\" or \"countersign\".",
            ))
        }
    };

    let kind = match body.get("kind") {
        None | Some(Value::Null) => BntKind::Token,
        Some(Value::String(s)) if s == "token" => BntKind::Token,
        Some(Value::String(s)) if s == "item" => BntKind::Item,
        _ => {
            return Err(BntRefusal::new(
                "bad-asset-args",
                "kind must be \"token\" or \"item\".",
            ))
        }
    };

    let supply = match (kind, body.get("supply")) {
        (BntKind::Item, None | Some(Value::Null)) => 1,
        (_, raw) => parse_positive_u64(raw, "supply")?,
    };
    if kind == BntKind::Item && supply != 1 {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "An item has a supply of exactly 1.",
        ));
    }

    let sym = body
        .get("sym")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if kind == BntKind::Token && sym.is_none() {
        return Err(BntRefusal::new("bad-asset-args", "A token needs a symbol."));
    }
    if kind == BntKind::Item && name.is_none() {
        return Err(BntRefusal::new("bad-asset-args", "An item needs a name."));
    }
    check_text("sym", sym.as_deref())?;
    check_text("name", name.as_deref())?;

    let dec = match body.get("dec") {
        None | Some(Value::Null) => None,
        Some(v) => {
            if kind == BntKind::Item {
                return Err(BntRefusal::new("bad-asset-args", "An item has no decimals."));
            }
            let n = v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                .ok_or_else(|| BntRefusal::new("bad-asset-args", "dec is 0 to 18."))?;
            if n > 18 {
                return Err(BntRefusal::new("bad-asset-args", "dec is 0 to 18."));
            }
            Some(n as u8)
        }
    };

    let icon = parse_media(body.get("icon"), BNT_MAX_ICON_BYTES, "icon")?;
    let content = if kind == BntKind::Item {
        parse_media(body.get("content"), BNT_MAX_CONTENT_BYTES, "content")?
    } else {
        if body.get("content").is_some_and(|v| !v.is_null()) {
            return Err(BntRefusal::new(
                "bad-asset-args",
                "Only an item carries content.",
            ));
        }
        None
    };
    let raw_csha = body
        .get("contentSha256")
        .or_else(|| body.get("csha"))
        .filter(|v| !v.is_null());
    let raw_clen = body
        .get("contentLength")
        .or_else(|| body.get("clen"))
        .filter(|v| !v.is_null());
    let raw_ctype = body
        .get("contentType")
        .or_else(|| body.get("ctype"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if kind != BntKind::Item && (raw_csha.is_some() || raw_clen.is_some() || raw_ctype.is_some()) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "Only an item carries content metadata.",
        ));
    }
    let csha = match raw_csha {
        None => None,
        Some(v) => {
            let hex = v
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if !is_hex_64(&hex) {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "csha must be a 64-character hex SHA-256 digest.",
                ));
            }
            Some(hex)
        }
    };
    let clen = match raw_clen {
        None => None,
        Some(v) => {
            let n = parse_positive_u64(Some(v), "clen")?;
            if n > crate::media_cache::MAX_OFFCHAIN_3D_BYTES as u64 {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "clen exceeds maximum off-chain media size.",
                ));
            }
            Some(n)
        }
    };
    if let Some(ct) = raw_ctype {
        if ct.len() > 128 {
            return Err(BntRefusal::new(
                "bad-asset-args",
                "content media type is too long.",
            ));
        }
        check_text("content media type", Some(ct))?;
    }
    if let Some(ref media) = content {
        if let Some(ref h) = csha {
            if encode_hex(&sha256(&media.bytes)) != *h {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "csha does not match inline content bytes.",
                ));
            }
        }
        if let Some(len) = clen {
            if media.bytes.len() as u64 != len {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "clen does not match inline content length.",
                ));
            }
        }
    } else if (csha.is_some() || clen.is_some()) && raw_ctype.is_none() {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "Off-chain content requires contentType (ctype).",
        ));
    }

    let collection = match body.get("collection") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let c = v
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if kind != BntKind::Item || !is_bnt_asset_id(&c) {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "collection is the 40-hex asset id of a token whose authority you hold, on an item.",
                ));
            }
            Some(c)
        }
    };

    let raw_auth = match body.get("auth") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        _ => return Err(BntRefusal::new("bad-asset-args", "auth is true or false.")),
    };
    if kind == BntKind::Item && raw_auth == Some(true) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "An item is never a mint authority.",
        ));
    }

    let max = match body.get("max") {
        None | Some(Value::Null) => None,
        raw => Some(parse_positive_u64(raw, "max")?),
    };
    let size = match body.get("size") {
        None | Some(Value::Null) => None,
        raw => Some(parse_positive_u64(raw, "size")?),
    };
    if (max.is_some() || size.is_some()) && (kind != BntKind::Token || raw_auth == Some(false)) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "max and size cap minting, so they go on a token with a mint authority.",
        ));
    }
    if let Some(m_cap) = max {
        if supply > m_cap {
            return Err(BntRefusal::new(
                "bad-asset-args",
                format!("supply {supply} is over max {m_cap}."),
            ));
        }
    }
    let auth = raw_auth == Some(true) || max.is_some() || size.is_some();

    let own_ik = identity_key.trim().to_ascii_lowercase();
    let (iss, m, bcn, rel, relk, k, sil) = if mode == BntMode::Countersign {
        let mut iss_keys = Vec::new();
        match body.get("iss") {
            Some(Value::Array(arr)) => {
                for item in arr {
                    let s = item
                        .as_str()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .unwrap_or_default();
                    if !is_compressed_pubkey_hex(&s) {
                        return Err(BntRefusal::new(
                            "bad-asset-args",
                            "iss names 1 to 5 distinct compressed identity keys.",
                        ));
                    }
                    iss_keys.push(s);
                }
            }
            Some(Value::String(s)) => {
                let k = s.trim().to_ascii_lowercase();
                if !is_compressed_pubkey_hex(&k) {
                    return Err(BntRefusal::new(
                        "bad-asset-args",
                        "iss names 1 to 5 distinct compressed identity keys.",
                    ));
                }
                iss_keys.push(k);
            }
            None | Some(Value::Null) => iss_keys.push(own_ik.clone()),
            _ => {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "iss names 1 to 5 distinct compressed identity keys.",
                ))
            }
        }
        let uniq: HashSet<&str> = iss_keys.iter().map(String::as_str).collect();
        let n = iss_keys.len();
        if n == 0 || n > 5 || uniq.len() != n {
            return Err(BntRefusal::new(
                "bad-asset-args",
                "iss names 1 to 5 distinct compressed identity keys.",
            ));
        }
        let m_val = body
            .get("m")
            .and_then(Value::as_u64)
            .unwrap_or(if n == 1 { 1 } else { (n as u64 / 2) + 1 }) as u32;
        if m_val < 1 || (m_val as usize) > n || (n > 1 && 2 * (m_val as usize) <= n) {
            return Err(BntRefusal::new(
                "bad-asset-args",
                "m is a majority of iss (2m > n).",
            ));
        }
        let bcn_str = body
            .get("bcn")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BntRefusal::new(
                    "bad-asset-args",
                    "A countersigned asset names its beacon (bcn).",
                )
            })?;
        outpoint_bytes(&bcn_str)?;
        let sil_val = body
            .get("sil")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                BntRefusal::new(
                    "bad-asset-args",
                    format!("sil is at least {BNT_MIN_SILENCE_SECONDS} seconds."),
                )
            })?;
        if sil_val < BNT_MIN_SILENCE_SECONDS {
            return Err(BntRefusal::new(
                "bad-asset-args",
                format!("sil is at least {BNT_MIN_SILENCE_SECONDS} seconds."),
            ));
        }
        let rel_val = body
            .get("rel")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let relk_val = body.get("relk").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .collect::<Vec<_>>()
        });
        let k_val = body.get("k").and_then(Value::as_u64).map(|v| v as u32);
        let has_hash = rel_val.is_some();
        let has_keys = relk_val.is_some() || k_val.is_some();
        if has_hash == has_keys {
            return Err(BntRefusal::new(
                "bad-asset-args",
                "A countersigned asset has exactly one release: rel, or relk with k.",
            ));
        }
        if let Some(ref r) = rel_val {
            if !is_bnt_asset_id(r) {
                return Err(BntRefusal::new("bad-asset-args", "rel is 20 bytes of hex."));
            }
        }
        if let Some(ref rk) = relk_val {
            let uniq_r: HashSet<&str> = rk.iter().map(String::as_str).collect();
            if rk.is_empty()
                || rk.len() > 5
                || uniq_r.len() != rk.len()
                || !rk.iter().all(|s| is_compressed_pubkey_hex(s))
            {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "relk names 1 to 5 distinct compressed keys.",
                ));
            }
            let kv = k_val.unwrap_or(0);
            if kv < 1 || (kv as usize) > rk.len() {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "k is 1 to the number of release keys.",
                ));
            }
            // BRC-253 release-key disjointness (`HC-S18-07`): release keys must be disjoint from
            // both issuer identity keys and derived `ipt issuer` clause keys.
            let mut forbidden: HashSet<String> = iss_keys.iter().cloned().collect();
            for ik in &iss_keys {
                if let Ok(derived) = bnt_issuer_key_of(ik, BntMode::Countersign) {
                    forbidden.insert(encode_hex(&derived));
                }
            }
            if rk.iter().any(|k| forbidden.contains(k)) {
                return Err(BntRefusal::new(
                    "bad-asset-args",
                    "A release key may not also be an issuer key.",
                ));
            }
        }
        (iss_keys, m_val, Some(bcn_str), rel_val, relk_val, k_val, Some(sil_val))
    } else {
        if !is_compressed_pubkey_hex(&own_ik) {
            return Err(BntRefusal::new(
                "bad-asset-args",
                "Active identity key is not a valid compressed public key.",
            ));
        }
        (vec![own_ik], 1, None, None, None, None, None)
    };

    let hdl = body
        .get("hdl")
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_start_matches('$').to_string())
        .filter(|s| !s.is_empty());
    check_text("hdl", hdl.as_deref())?;

    let (ctype, c) = match content {
        Some(media) => (Some(media.media_type), Some(media.bytes)),
        None => (raw_ctype.map(ToString::to_string), None),
    };

    Ok(ValidatedIssueBnt {
        fields: BntDeployFields {
            mode,
            kind,
            iss,
            m,
            bcn,
            rel,
            relk,
            k,
            sil,
            auth,
            max,
            size,
            sym,
            name,
            dec,
            icon,
            ctype,
            c,
            csha,
            clen,
            col: collection,
            hdl,
        },
        supply,
    })
}

// ── Handle identity key card IPT packer, minter, and on-chain token reader (BRC-255 §2) ──

const GLB_MAGIC: [u8; 4] = *b"glTF";

#[derive(Debug, Clone)]
pub struct HandleCardIptArgs {
    pub handle: String,
    pub iss: Vec<String>,
    pub m: u32,
    pub bcn: String,
    pub sil: u64,
    pub rel: Option<String>,
    pub relk: Option<Vec<String>>,
    pub k: Option<u32>,
    pub image_media_type: String,
    pub image_bytes: Vec<u8>,
    pub glb: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleCardTokenData {
    pub handle: String,
    pub name: String,
    pub model_media_type: String,
    /// Inline GLB bytes for legacy on-chain deploys; empty for hybrid off-chain `csha` deploys.
    pub glb: Vec<u8>,
    /// 64 lowercase hex SHA-256 digest of the 3D GLB model (`csha` for hybrid deploys, or sha256(c) for legacy).
    pub model_sha256: Option<String>,
    /// Exact byte length of the 3D GLB model (`clen` for hybrid deploys, or c.len() for legacy).
    pub model_byte_len: Option<u64>,
    pub image_media_type: String,
    pub image_bytes: Vec<u8>,
}

/// Resolved 3D model reference from a BNT/IPT item deploy payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BntModelRef {
    Inline {
        media_type: String,
        bytes: Vec<u8>,
    },
    OffChain {
        media_type: String,
        sha256_hex: String,
        byte_len: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintedHandleCardIpt {
    pub asset_id: String,
    pub txid: String,
    pub outpoint: String,
    pub basket: String,
}

/// Pack a handle's 3D GLB model and card image into BRC-255 countersigned IPT deploy fields.
/// Rust mirror of `handleCardIptFields` in `src/wallet/bnt/handleCard.ts`.
pub fn handle_card_ipt_fields(args: HandleCardIptArgs) -> Result<BntDeployFields, BntRefusal> {
    let handle = args.handle.trim().trim_start_matches('$').to_string();
    if handle.is_empty() {
        return Err(BntRefusal::new("bad-asset-args", "A handle card names its handle."));
    }
    check_text("hdl", Some(&handle))?;
    let img_ct = args.image_media_type.trim().to_string();
    if !img_ct.to_ascii_lowercase().starts_with("image/") {
        return Err(BntRefusal::new("bad-asset-args", "The card picture is an image."));
    }
    check_text("icon media type", Some(&img_ct))?;
    if args.image_bytes.is_empty() || args.image_bytes.len() > BNT_MAX_ICON_BYTES {
        return Err(BntRefusal::new("bad-asset-args", "The card picture is 1 byte to 96 KiB."));
    }
    if args.glb.len() < 4 || !args.glb.starts_with(&GLB_MAGIC) {
        return Err(BntRefusal::new("bad-asset-args", "The card model is a GLB (glTF binary)."));
    }
    if args.glb.len() > BNT_MAX_CONTENT_BYTES {
        return Err(BntRefusal::new("bad-asset-args", "The card model is at most 1 MiB."));
    }
    let has_rel = args.rel.is_some();
    let has_relk = args.relk.is_some() || args.k.is_some();
    if has_rel == has_relk {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "A countersigned asset has exactly one release: rel, or relk with k.",
        ));
    }
    if args.sil < BNT_MIN_SILENCE_SECONDS {
        return Err(BntRefusal::new(
            "bad-asset-args",
            format!("sil is at least {BNT_MIN_SILENCE_SECONDS} seconds."),
        ));
    }
    let glb_sha256 = encode_hex(&sha256(&args.glb));
    let glb_len = args.glb.len() as u64;
    let fields = BntDeployFields {
        mode: BntMode::Countersign,
        kind: BntKind::Item,
        iss: args.iss.into_iter().map(|k| k.trim().to_ascii_lowercase()).collect(),
        m: args.m,
        bcn: Some(args.bcn),
        rel: args.rel.map(|r| r.trim().to_ascii_lowercase()),
        relk: args
            .relk
            .map(|ks| ks.into_iter().map(|k| k.trim().to_ascii_lowercase()).collect()),
        k: args.k,
        sil: Some(args.sil),
        auth: false,
        max: None,
        size: None,
        sym: None,
        name: Some(format!("${handle} identity key")),
        dec: None,
        icon: Some(BntMedia {
            media_type: img_ct,
            bytes: args.image_bytes,
        }),
        ctype: Some(HANDLE_CARD_MODEL_TYPE.to_string()),
        c: None,
        csha: Some(glb_sha256),
        clen: Some(glb_len),
        col: None,
        hdl: Some(handle),
    };
    // Validate canonical DAG-CBOR encoding round-trip.
    let encoded = encode_bnt_payload(&fields)?;
    if decode_bnt_payload(&encoded).is_none() {
        return Err(BntRefusal::new("bad-asset-args", "Handle card IPT payload failed BRC-255 decode check."));
    }
    Ok(fields)
}

fn read_handle_card_from_fields(
    mode: BntMode,
    supply: u64,
    fields: &BntDeployFields,
) -> Option<HandleCardTokenData> {
    if mode != BntMode::Countersign || supply != 1 || fields.kind != BntKind::Item {
        return None;
    }
    let handle = fields.hdl.clone()?;
    let icon = fields.icon.clone()?;
    let ctype = fields.ctype.clone()?;
    if ctype != HANDLE_CARD_MODEL_TYPE {
        return None;
    }
    if !icon.media_type.to_ascii_lowercase().starts_with("image/") {
        return None;
    }
    let (glb, model_sha256, model_byte_len) = if let Some(ref inline_glb) = fields.c {
        if !inline_glb.starts_with(&GLB_MAGIC) {
            return None;
        }
        (
            inline_glb.clone(),
            Some(encode_hex(&sha256(inline_glb))),
            Some(inline_glb.len() as u64),
        )
    } else if let Some(ref csha) = fields.csha {
        if !is_hex_64(csha) {
            return None;
        }
        (Vec::new(), Some(csha.clone()), fields.clen)
    } else {
        return None;
    };
    Some(HandleCardTokenData {
        name: fields
            .name
            .clone()
            .unwrap_or_else(|| format!("${handle} identity key")),
        handle,
        model_media_type: ctype,
        glb,
        model_sha256,
        model_byte_len,
        image_media_type: icon.media_type,
        image_bytes: icon.bytes,
    })
}

fn read_bnt_model_from_fields(fields: &BntDeployFields) -> Option<(String, Vec<u8>)> {
    match read_bnt_model_ref_from_fields(fields)? {
        BntModelRef::Inline { media_type, bytes } => Some((media_type, bytes)),
        BntModelRef::OffChain { .. } => None,
    }
}

pub fn read_bnt_model_ref_from_fields(fields: &BntDeployFields) -> Option<BntModelRef> {
    if fields.kind != BntKind::Item {
        return None;
    }
    let ctype = fields.ctype.as_deref()?;
    let base_ct = ctype.trim().to_ascii_lowercase();
    let base_ct = base_ct
        .split(';')
        .next()
        .unwrap_or(&base_ct)
        .trim()
        .to_string();
    if !matches!(base_ct.as_str(), "model/gltf-binary" | "model/gltf+json") {
        return None;
    }
    if let Some(bytes) = fields.c.as_ref().filter(|b| !b.is_empty()) {
        if base_ct == "model/gltf-binary" && !bytes.starts_with(&GLB_MAGIC) {
            return None;
        }
        return Some(BntModelRef::Inline {
            media_type: base_ct,
            bytes: bytes.clone(),
        });
    }
    if let Some(ref csha) = fields.csha {
        let norm = csha.trim().to_ascii_lowercase();
        if is_hex_64(&norm) {
            return Some(BntModelRef::OffChain {
                media_type: base_ct,
                sha256_hex: norm,
                byte_len: fields.clen,
            });
        }
    }
    None
}

fn row_matches_asset_id(row: &StoredBntRow, asset_id: &str) -> bool {
    let needle = asset_id.trim().replace('.', "_");
    if needle.is_empty() {
        return false;
    }
    if row.asset_id.replace('.', "_").eq_ignore_ascii_case(&needle) {
        return true;
    }
    if row.txid.len() == 64 {
        if format!("{}_{}", row.txid, row.vout).eq_ignore_ascii_case(&needle) {
            return true;
        }
        if row.vout <= u8::MAX as u32 {
            if let Ok(hash_id) = bnt_asset_id(&row.txid, row.vout as u8) {
                if hash_id.eq_ignore_ascii_case(&needle) {
                    return true;
                }
            }
        }
    }
    false
}

/// Read back the embedded handle, GLB 3D model, and card image directly from a minted IPT deploy locking script.
pub fn read_handle_card_from_deploy_script(script: &[u8]) -> Option<HandleCardTokenData> {
    let ParsedBntScript::Deploy { mode, supply, fields, .. } = parse_bnt_script_output(script)? else {
        return None;
    };
    read_handle_card_from_fields(mode, supply, &fields)
}

/// Hydrate off-chain (`csha`/`clen`) handle card GLB bytes from the verified local disk cache.
fn hydrate_handle_card_glb(services: &AppServices, mut card: HandleCardTokenData) -> HandleCardTokenData {
    if card.glb.is_empty() {
        if let Some(ref csha) = card.model_sha256 {
            if let Ok(Some(bytes)) = crate::media_cache::read_verified_cached_glb(
                &services.media_cache_dir(),
                csha,
                card.model_byte_len,
            ) {
                card.glb = bytes;
            }
        }
    }
    card
}

/// Read back a minted handle card IPT token from the account's effective BNT ledger
/// (durable ledger + internalized AccountStore/ToolboxDb deploys) by asset ID.
pub fn read_handle_card_token(
    services: &AppServices,
    summary: &SessionSummary,
    asset_id: &str,
) -> Option<HandleCardTokenData> {
    let ledger = load_effective_ledger(services, summary);
    if let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, asset_id))
    {
        let mode = if deploy.countersigned {
            BntMode::Countersign
        } else {
            deploy.fields.mode
        };
        if let Some(card) = read_handle_card_from_fields(mode, deploy.supply, &deploy.fields) {
            return Some(hydrate_handle_card_glb(services, card));
        }
    }
    let row = ledger
        .rows
        .iter()
        .find(|r| r.form == "deploy" && row_matches_asset_id(r, asset_id))?;
    let script = decode_hex(&row.locking_script_hex).ok()?;
    read_handle_card_from_deploy_script(&script).map(|card| hydrate_handle_card_glb(services, card))
}

/// Read back any embedded or off-chain (`csha`) 3D model reference from a BNT/IPT item deploy script.
pub fn read_bnt_model_ref_from_deploy_script(script: &[u8]) -> Option<BntModelRef> {
    let ParsedBntScript::Deploy { fields, .. } = parse_bnt_script_output(script)? else { return None; };
    read_bnt_model_ref_from_fields(&fields)
}

/// Read back any embedded or off-chain (`csha`) 3D model reference from the account's effective BNT ledger
/// (durable ledger + internalized AccountStore/ToolboxDb deploys) by asset ID.
pub fn read_bnt_model_ref(services: &AppServices, summary: &SessionSummary, asset_id: &str) -> Option<BntModelRef> {
    let ledger = load_effective_ledger(services, summary);
    if let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, asset_id))
    {
        if let Some(model) = read_bnt_model_ref_from_fields(&deploy.fields) {
            return Some(model);
        }
    }
    let row = ledger
        .rows
        .iter()
        .find(|r| r.form == "deploy" && row_matches_asset_id(r, asset_id))?;
    let script = decode_hex(&row.locking_script_hex).ok()?;
    read_bnt_model_ref_from_deploy_script(&script)
}

/// Read back any embedded 3D model (model/gltf-binary or model/gltf+json) from a BNT/IPT item deploy script.
pub fn read_bnt_model_from_deploy_script(script: &[u8]) -> Option<(String, Vec<u8>)> {
    let ParsedBntScript::Deploy { fields, .. } = parse_bnt_script_output(script)? else { return None; };
    read_bnt_model_from_fields(&fields)
}

/// Read back any embedded or cached off-chain (`csha`/`clen`) 3D model from the account's effective BNT ledger
/// (durable ledger + internalized AccountStore/ToolboxDb deploys) by asset ID.
pub fn read_bnt_model_bytes(services: &AppServices, summary: &SessionSummary, asset_id: &str) -> Option<(String, Vec<u8>)> {
    let model_ref = read_bnt_model_ref(services, summary, asset_id)?;
    match model_ref {
        BntModelRef::Inline { media_type, bytes } => Some((media_type, bytes)),
        BntModelRef::OffChain { media_type, sha256_hex, byte_len } => {
            let bytes = crate::media_cache::read_verified_cached_glb(
                &services.media_cache_dir(),
                &sha256_hex,
                byte_len,
            )
            .ok()??;
            Some((media_type, bytes))
        }
    }
}

/// Pack the fetched GLB model and card image via `handle_card_ipt_fields` and mint the
/// countersigned handle IPT token on-chain via `issue_countersigned_asset`.
pub fn issue_handle_card_ipt(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    handle: &str,
    glb: Vec<u8>,
    image_media_type: String,
    image_bytes: Vec<u8>,
    origin: Option<String>,
) -> Result<MintedHandleCardIpt, String> {
    let clean_handle = handcash_engine::handle_market::normalize_handle_name(handle);
    let own_ik = summary.identity_key.trim().to_ascii_lowercase();
    let default_rel_key = bnt_default_release_key_of(&own_ik).map_err(|e| e.message)?;
    let placeholder_bcn = format!("{}_0", "00".repeat(32));
    let glb_for_cache = glb.clone();
    let packed = handle_card_ipt_fields(HandleCardIptArgs {
        handle: clean_handle,
        iss: vec![own_ik.clone()],
        m: 1,
        bcn: placeholder_bcn,
        sil: BNT_MIN_SILENCE_SECONDS,
        rel: None,
        relk: Some(vec![default_rel_key.clone()]),
        k: Some(1),
        image_media_type,
        image_bytes,
        glb,
    })
    .map_err(|e| e.message)?;

    let icon = packed.icon.as_ref().ok_or_else(|| "Missing packed icon".to_string())?;
    let csha = packed.csha.as_ref().ok_or_else(|| "Missing packed GLB SHA-256".to_string())?;
    let clen = packed.clen.ok_or_else(|| "Missing packed GLB byte length".to_string())?;
    // Pre-seed the content-addressed local disk cache before broadcasting the hybrid deploy tx.
    if let Err(err) = crate::media_cache::write_verified_cached_glb(
        &services.media_cache_dir(),
        csha,
        &glb_for_cache,
    ) {
        eprintln!("[handle-ipt] local 3D GLB cache pre-seed skipped: {err}");
    }
    let body = json!({
        "mode": "countersign",
        "kind": "item",
        "supply": "1",
        "name": packed.name,
        "hdl": packed.hdl,
        "iss": packed.iss,
        "m": packed.m,
        "sil": packed.sil,
        "relk": packed.relk,
        "k": packed.k,
        "icon": {
            "mediaType": icon.media_type,
            "base64": base64::engine::general_purpose::STANDARD.encode(&icon.bytes),
        },
        "contentType": packed.ctype,
        "contentSha256": csha,
        "contentLength": clen,
    });

    let reply = issue_countersigned_asset(services, summary, deriver, &body, origin);
    let parsed: Value = serde_json::from_str(&reply.body)
        .map_err(|e| format!("Invalid issue_countersigned_asset reply: {e}"))?;
    if reply.status != 200 {
        let desc = parsed
            .get("description")
            .or_else(|| parsed.get("message"))
            .and_then(Value::as_str)
            .unwrap_or(&reply.body);
        return Err(format!("Handle card IPT mint failed ({}): {desc}", reply.status));
    }
    let asset_id = parsed
        .get("assetId")
        .and_then(Value::as_str)
        .ok_or_else(|| "Handle card IPT mint returned no assetId".to_string())?
        .to_string();
    let txid = parsed
        .get("txid")
        .and_then(Value::as_str)
        .ok_or_else(|| "Handle card IPT mint returned no txid".to_string())?
        .to_string();
    let basket = parsed
        .get("basket")
        .and_then(Value::as_str)
        .unwrap_or(bnt_basket(BntKind::Item, BntMode::Countersign))
        .to_string();
    Ok(MintedHandleCardIpt {
        outpoint: format!("{txid}_0"),
        asset_id,
        txid,
        basket,
    })
}

// ── Canonical DAG-CBOR encoder (RFC 8949 deterministic map order) ──────────

enum CborVal {
    Uint(u64),
    Bool(bool),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<CborVal>),
    Map(Vec<(String, CborVal)>),
}

fn write_cbor_head(out: &mut Vec<u8>, major: u8, n: u64) {
    let mt = major << 5;
    if n < 24 {
        out.push(mt | (n as u8));
    } else if n <= u8::MAX as u64 {
        out.push(mt | 24);
        out.push(n as u8);
    } else if n <= u16::MAX as u64 {
        out.push(mt | 25);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else if n <= u32::MAX as u64 {
        out.push(mt | 26);
        out.extend_from_slice(&(n as u32).to_be_bytes());
    } else {
        out.push(mt | 27);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

fn encode_cbor_val(out: &mut Vec<u8>, val: &CborVal) {
    match val {
        CborVal::Uint(n) => write_cbor_head(out, 0, *n),
        CborVal::Bool(b) => out.push(if *b { 0xf5 } else { 0xf4 }),
        CborVal::Bytes(b) => {
            write_cbor_head(out, 2, b.len() as u64);
            out.extend_from_slice(b);
        }
        CborVal::Text(s) => {
            write_cbor_head(out, 3, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
        CborVal::Array(items) => {
            write_cbor_head(out, 4, items.len() as u64);
            for item in items {
                encode_cbor_val(out, item);
            }
        }
        CborVal::Map(entries) => {
            let mut sorted: Vec<(&String, &CborVal)> =
                entries.iter().map(|(k, v)| (k, v)).collect();
            sorted.sort_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| a.as_bytes().cmp(b.as_bytes())));
            write_cbor_head(out, 5, sorted.len() as u64);
            for (k, v) in sorted {
                write_cbor_head(out, 3, k.len() as u64);
                out.extend_from_slice(k.as_bytes());
                encode_cbor_val(out, v);
            }
        }
    }
}

pub fn encode_bnt_payload(fields: &BntDeployFields) -> Result<Vec<u8>, BntRefusal> {
    let mut map: Vec<(String, CborVal)> = Vec::new();
    map.push(("v".into(), CborVal::Uint(1)));
    map.push(("mode".into(), CborVal::Text(fields.mode.as_str().into())));
    if fields.iss.len() == 1 {
        let raw = decode_hex(&fields.iss[0])
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid issuer key hex."))?;
        map.push(("iss".into(), CborVal::Bytes(raw)));
    } else {
        let mut arr = Vec::with_capacity(fields.iss.len());
        for k in &fields.iss {
            let raw = decode_hex(k)
                .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid issuer key hex."))?;
            arr.push(CborVal::Bytes(raw));
        }
        map.push(("iss".into(), CborVal::Array(arr)));
    }
    if fields.kind != BntKind::Token {
        map.push(("kind".into(), CborVal::Text(fields.kind.as_str().into())));
    }
    if fields.m != 1 {
        map.push(("m".into(), CborVal::Uint(fields.m as u64)));
    }
    if let Some(ref bcn) = fields.bcn {
        map.push(("bcn".into(), CborVal::Bytes(outpoint_bytes(bcn)?.to_vec())));
    }
    if let Some(ref rel) = fields.rel {
        let raw = decode_hex(rel)
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid rel hex."))?;
        map.push(("rel".into(), CborVal::Bytes(raw)));
    }
    if let Some(ref relk) = fields.relk {
        let mut arr = Vec::with_capacity(relk.len());
        for k in relk {
            let raw = decode_hex(k)
                .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid relk hex."))?;
            arr.push(CborVal::Bytes(raw));
        }
        map.push(("relk".into(), CborVal::Array(arr)));
    }
    if let Some(k) = fields.k {
        map.push(("k".into(), CborVal::Uint(k as u64)));
    }
    if let Some(sil) = fields.sil {
        map.push(("sil".into(), CborVal::Uint(sil)));
    }
    if fields.auth {
        map.push(("auth".into(), CborVal::Bool(true)));
    }
    if let Some(max) = fields.max {
        map.push(("max".into(), CborVal::Uint(max)));
    }
    if let Some(size) = fields.size {
        map.push(("size".into(), CborVal::Uint(size)));
    }
    if let Some(ref sym) = fields.sym {
        map.push(("sym".into(), CborVal::Text(sym.clone())));
    }
    if let Some(ref name) = fields.name {
        map.push(("name".into(), CborVal::Text(name.clone())));
    }
    if let Some(dec) = fields.dec {
        map.push(("dec".into(), CborVal::Uint(dec as u64)));
    }
    if let Some(ref icon) = fields.icon {
        map.push((
            "icon".into(),
            CborVal::Array(vec![
                CborVal::Text(icon.media_type.clone()),
                CborVal::Bytes(icon.bytes.clone()),
            ]),
        ));
    }
    if let Some(ref ctype) = fields.ctype {
        map.push(("ctype".into(), CborVal::Text(ctype.clone())));
    }
    if let Some(ref c) = fields.c {
        map.push(("c".into(), CborVal::Bytes(c.clone())));
    }
    if let Some(ref csha) = fields.csha {
        let raw = decode_hex(csha)
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid csha hex."))?;
        if raw.len() != 32 {
            return Err(BntRefusal::new("bad-asset-args", "csha must be 32 bytes."));
        }
        map.push(("csha".into(), CborVal::Bytes(raw)));
    }
    if let Some(clen) = fields.clen {
        map.push(("clen".into(), CborVal::Uint(clen)));
    }
    if let Some(ref col) = fields.col {
        let raw = decode_hex(col)
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid col hex."))?;
        map.push(("col".into(), CborVal::Bytes(raw)));
    }
    if let Some(ref hdl) = fields.hdl {
        map.push(("hdl".into(), CborVal::Text(hdl.clone())));
    }

    let mut out = Vec::new();
    encode_cbor_val(&mut out, &CborVal::Map(map));
    Ok(out)
}

// ── BRC-255 Bitcoin Script builders ────────────────────────────────────────

fn push_data(script: &mut Vec<u8>, data: &[u8]) {
    let len = data.len();
    if len == 0 {
        script.push(OP_0);
    } else if len <= 75 {
        script.push(len as u8);
        script.extend_from_slice(data);
    } else if len <= u8::MAX as usize {
        script.push(OP_PUSHDATA1);
        script.push(len as u8);
        script.extend_from_slice(data);
    } else if len <= u16::MAX as usize {
        script.push(OP_PUSHDATA2);
        script.extend_from_slice(&(len as u16).to_le_bytes());
        script.extend_from_slice(data);
    } else {
        script.push(OP_PUSHDATA4);
        script.extend_from_slice(&(len as u32).to_le_bytes());
        script.extend_from_slice(data);
    }
}

fn push_script_number(script: &mut Vec<u8>, n: u64) {
    if n == 0 {
        script.push(OP_0);
        return;
    }
    if n <= 16 {
        script.push(OP_1 + (n as u8) - 1);
        return;
    }
    let mut bytes = Vec::with_capacity(9);
    let mut v = n;
    while v > 0 {
        bytes.push((v & 0xff) as u8);
        v >>= 8;
    }
    if bytes.last().copied().unwrap_or(0) & 0x80 != 0 {
        bytes.push(0x00);
    }
    push_data(script, &bytes);
}

/// Derive the BRC-255 §3 / BRC-253 §2 issuer clause public key from an issuer identity key.
/// Uses `[2, "bnt issuer"]` for open mode and `[2, "ipt issuer"]` for countersigned mode,
/// key ID `"1"`, counterparty `"anyone"` (`HC-S18-03`, `HC-S18-07`).
pub fn bnt_issuer_key_of(identity_key_hex: &str, mode: BntMode) -> Result<[u8; 33], BntRefusal> {
    let id = identity_key_hex.trim().to_ascii_lowercase();
    if !is_compressed_pubkey_hex(&id) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "An issuer identity is a compressed public key.",
        ));
    }
    let proto = if mode == BntMode::Countersign {
        "ipt issuer"
    } else {
        "bnt issuer"
    };
    let anyone = KeyDeriver::new(handcash_primitives::keys::anyone_private_key());
    anyone
        .derive_public_key((2, proto), "1", Counterparty::PublicKeyHex(id), false)
        .map_err(|e| BntRefusal::new("bad-asset-args", format!("Issuer key derivation failed: {e}")))
}

/// Derive this wallet's BRC-255 / BRC-253 issuer private key (`HC-S18-03`, `HC-S18-06`).
pub fn bnt_issuer_private_key(
    deriver: &KeyDeriver,
    mode: BntMode,
) -> Result<handcash_primitives::keys::SecretKeyBytes, BntRefusal> {
    let proto = if mode == BntMode::Countersign {
        "ipt issuer"
    } else {
        "bnt issuer"
    };
    deriver
        .derive_private_key((2, proto), "1", Counterparty::Anyone)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Issuer private key derivation failed: {e}")))
}

/// Derive a distinct default BRC-253 release public key disjoint from both `identity_key`
/// and `bnt_issuer_key_of(identity_key, Countersign)` (`HC-S18-07`).
pub fn bnt_default_release_key_of(identity_key_hex: &str) -> Result<String, BntRefusal> {
    let id = identity_key_hex.trim().to_ascii_lowercase();
    if !is_compressed_pubkey_hex(&id) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "Identity key must be a compressed public key.",
        ));
    }
    let anyone = KeyDeriver::new(handcash_primitives::keys::anyone_private_key());
    let pk = anyone
        .derive_public_key((2, "ipt release"), "1", Counterparty::PublicKeyHex(id), false)
        .map_err(|e| BntRefusal::new("bad-asset-args", format!("Release key derivation failed: {e}")))?;
    Ok(encode_hex(&pk))
}

/// `<33-byte pubkey> OP_CHECKSIG` P2PK locking script (issuer coins, BRC-255 §3).
pub fn p2pk_lock(pub_key: &[u8; 33]) -> Vec<u8> {
    let mut s = Vec::with_capacity(35);
    push_data(&mut s, pub_key);
    s.push(OP_CHECKSIG);
    s
}

/// `OP_m <k1..kn> OP_n OP_CHECKMULTISIG` locking script (shared issuer coins, BRC-255 §3).
pub fn multisig_lock(m: u32, keys: &[[u8; 33]]) -> Result<Vec<u8>, BntRefusal> {
    let n = keys.len();
    if n == 0 || n > 5 || m < 1 || (m as usize) > n || (n > 1 && 2 * (m as usize) <= n) {
        return Err(BntRefusal::new("bad-asset-args", "Invalid issuer multisig set."));
    }
    let mut s = Vec::with_capacity(3 + n * 34);
    s.push(OP_1 + (m as u8) - 1);
    for k in keys {
        push_data(&mut s, k);
    }
    s.push(OP_1 + (n as u8) - 1);
    s.push(OP_CHECKMULTISIG);
    Ok(s)
}

fn derived_issuer_clause_keys(fields: &BntDeployFields) -> Result<Vec<[u8; 33]>, BntRefusal> {
    let mut out = Vec::with_capacity(fields.iss.len());
    for k in &fields.iss {
        out.push(bnt_issuer_key_of(k, fields.mode)?);
    }
    Ok(out)
}

fn push_clause(script: &mut Vec<u8>, fields: &BntDeployFields, holder_pub: &[u8; 33]) -> Result<(), BntRefusal> {
    push_data(script, holder_pub);
    if fields.mode == BntMode::Open {
        script.push(OP_CHECKSIG);
        return Ok(());
    }
    let issuer_keys = derived_issuer_clause_keys(fields)?;
    // Release-key disjointness (`HC-S18-07`) is enforced on new issuance in
    // `validate_issue_bnt_args`; `push_clause` must still encode already-issued
    // on-chain scripts so existing tokens can be transferred or burned.
    script.push(OP_CHECKSIGVERIFY);
    script.push(OP_IF);
    if issuer_keys.len() == 1 && fields.m == 1 {
        push_data(script, &issuer_keys[0]);
        script.push(OP_CHECKSIG);
    } else {
        script.push(OP_1 + (fields.m as u8) - 1);
        for k in &issuer_keys {
            push_data(script, k);
        }
        script.push(OP_1 + (issuer_keys.len() as u8) - 1);
        script.push(OP_CHECKMULTISIG);
    }
    script.push(OP_ELSE);
    if let Some(ref rel) = fields.rel {
        script.push(OP_HASH160);
        let raw = decode_hex(rel)
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid rel hash."))?;
        push_data(script, &raw);
        script.push(OP_EQUAL);
    } else if let (Some(ref relk), Some(k)) = (&fields.relk, fields.k) {
        script.push(OP_1 + (k as u8) - 1);
        for rk in relk {
            let raw = decode_hex(rk)
                .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid relk key."))?;
            push_data(script, &raw);
        }
        script.push(OP_1 + (relk.len() as u8) - 1);
        script.push(OP_CHECKMULTISIG);
    }
    script.push(OP_ENDIF);
    Ok(())
}

pub fn bnt_asset_id(txid_hex: &str, vout: u8) -> Result<String, BntRefusal> {
    let mut raw = decode_hex(txid_hex.trim())
        .map_err(|_| BntRefusal::new("invalid-build", "Invalid deploy txid."))?;
    if raw.len() != 32 {
        return Err(BntRefusal::new("invalid-build", "Invalid deploy txid length."));
    }
    raw.reverse();
    raw.push(vout);
    Ok(encode_hex(&hash160(&raw)))
}

/// BRC-253 §9 singleton issuer beacon locking script (`OP_IF <issuer checksig/multisig> OP_ELSE <release clause> OP_ENDIF`).
pub fn bnt_beacon_lock(fields: &BntDeployFields) -> Result<Vec<u8>, BntRefusal> {
    if fields.mode != BntMode::Countersign {
        return Err(BntRefusal::new("bad-asset-args", "Only countersigned IPT assets have a beacon."));
    }
    let issuer_keys = derived_issuer_clause_keys(fields)?;
    // Release-key disjointness (`HC-S18-07`) is enforced on new issuance in
    // `validate_issue_bnt_args`; `bnt_beacon_lock` must still reconstruct
    // already-issued beacons during transfer/burn/spend.
    let mut s = Vec::with_capacity(96);
    s.push(OP_IF);
    if issuer_keys.len() == 1 && fields.m == 1 {
        push_data(&mut s, &issuer_keys[0]);
        s.push(OP_CHECKSIG);
    } else {
        s.push(OP_1 + (fields.m as u8) - 1);
        for k in &issuer_keys {
            push_data(&mut s, k);
        }
        s.push(OP_1 + (issuer_keys.len() as u8) - 1);
        s.push(OP_CHECKMULTISIG);
    }
    s.push(OP_ELSE);
    if let Some(ref rel) = fields.rel {
        s.push(OP_HASH160);
        let raw = decode_hex(rel)
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid rel hash."))?;
        push_data(&mut s, &raw);
        s.push(OP_EQUAL);
    } else if let (Some(ref relk), Some(k)) = (&fields.relk, fields.k) {
        s.push(OP_1 + (k as u8) - 1);
        for rk in relk {
            let raw = decode_hex(rk)
                .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid relk key."))?;
            push_data(&mut s, &raw);
        }
        s.push(OP_1 + (relk.len() as u8) - 1);
        s.push(OP_CHECKMULTISIG);
    }
    s.push(OP_ENDIF);
    Ok(s)
}

/// BRC-253 §9 `OP_0 OP_RETURN "ipt retire" <genesis_outpoint_36_bytes>` locking script.
pub fn ipt_retire_op_return(genesis_beacon: &str) -> Result<Vec<u8>, BntRefusal> {
    let norm = genesis_beacon.trim().to_ascii_lowercase().replace('.', "_");
    let Some((txid_hex, vout_s)) = norm.split_once('_') else {
        return Err(BntRefusal::new("bad-asset-args", "Invalid genesis beacon outpoint."));
    };
    let mut txid_le = decode_hex(txid_hex)
        .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid genesis beacon txid."))?;
    if txid_le.len() != 32 {
        return Err(BntRefusal::new("bad-asset-args", "Invalid genesis beacon txid length."));
    }
    txid_le.reverse();
    let vout: u32 = vout_s
        .parse()
        .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid genesis beacon vout."))?;
    let mut outpoint_bytes = Vec::with_capacity(36);
    outpoint_bytes.extend_from_slice(&txid_le);
    outpoint_bytes.extend_from_slice(&vout.to_le_bytes());
    let mut s = Vec::with_capacity(52);
    s.push(OP_0);
    s.push(0x6a); // OP_RETURN
    push_data(&mut s, b"ipt retire");
    push_data(&mut s, &outpoint_bytes);
    Ok(s)
}

/// BRC-253 §§4-6 holder-signed `SIGHASH_ALL|ANYONECANPAY|FORKID` (0xC1) IPT transfer proposal.
#[derive(Debug, Clone)]
pub struct IptProposal {
    pub request_id: String,
    pub ef_bytes: Vec<u8>,
    pub input_outpoints: Vec<String>,
    pub amount: u64,
}

pub const IPT_HOLDER_SIGHASH: u32 = 0xC1;

/// Build a holder-signed BRC-253 IPT transfer proposal (BRC-30 EF bytes + sha256 requestId).
pub fn build_ipt_proposal_ef(
    inputs: &[(&str, u32, &[u8], &handcash_primitives::keys::SecretKeyBytes)],
    outputs: &[(u64, Vec<u8>)],
    amount: u64,
) -> Result<IptProposal, BntRefusal> {
    if inputs.is_empty() || outputs.is_empty() {
        return Err(BntRefusal::new("bad-asset-args", "IPT proposal requires inputs and outputs."));
    }
    let mut tx = handcash_bitcoin::tx::Transaction {
        version: 1,
        inputs: inputs
            .iter()
            .map(|(txid, vout, _, _)| handcash_bitcoin::tx::TxInput {
                prev_txid: txid.trim().to_ascii_lowercase(),
                prev_vout: *vout,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            })
            .collect(),
        outputs: outputs
            .iter()
            .map(|(sats, script)| handcash_bitcoin::tx::TxOutput {
                satoshis: *sats,
                locking_script: script.clone(),
            })
            .collect(),
        lock_time: 0,
    };
    for (vin, (_, _, prev_script, holder_key)) in inputs.iter().enumerate() {
        let digest = handcash_bitcoin::signer::bip143_sighash(
            &tx,
            vin,
            prev_script,
            1,
            IPT_HOLDER_SIGHASH,
        )
        .map_err(|e| BntRefusal::new("invalid-build", format!("IPT proposal sighash failed: {e}")))?;
        let mut sig = handcash_primitives::keys::sign_ecdsa_der(holder_key, &digest)
            .map_err(|e| BntRefusal::new("invalid-build", format!("IPT holder sign failed: {e}")))?;
        sig.push(IPT_HOLDER_SIGHASH as u8);
        let mut unlock = Vec::with_capacity(sig.len() + 2);
        push_data(&mut unlock, &sig);
        tx.inputs[vin].unlocking_script = unlock;
    }
    // Serialize in BRC-30 Extended Format (`version + 0000000000EF + inputs-with-prevouts + outputs + locktime`).
    let mut ef = Vec::new();
    ef.extend_from_slice(&tx.version.to_le_bytes());
    ef.extend_from_slice(&[0, 0, 0, 0, 0, 0xef]);
    handcash_bitcoin::write_varint(&mut ef, tx.inputs.len() as u64);
    for (vin, inp) in tx.inputs.iter().enumerate() {
        let mut prev_raw = decode_hex(&inp.prev_txid)
            .map_err(|_| BntRefusal::new("invalid-build", "Invalid proposal input txid."))?;
        prev_raw.reverse();
        ef.extend_from_slice(&prev_raw);
        ef.extend_from_slice(&inp.prev_vout.to_le_bytes());
        handcash_bitcoin::write_varint(&mut ef, inp.unlocking_script.len() as u64);
        ef.extend_from_slice(&inp.unlocking_script);
        ef.extend_from_slice(&inp.sequence.to_le_bytes());
        ef.extend_from_slice(&1u64.to_le_bytes());
        let prev_script = inputs[vin].2;
        handcash_bitcoin::write_varint(&mut ef, prev_script.len() as u64);
        ef.extend_from_slice(prev_script);
    }
    handcash_bitcoin::write_varint(&mut ef, tx.outputs.len() as u64);
    for out in &tx.outputs {
        ef.extend_from_slice(&out.satoshis.to_le_bytes());
        handcash_bitcoin::write_varint(&mut ef, out.locking_script.len() as u64);
        ef.extend_from_slice(&out.locking_script);
    }
    ef.extend_from_slice(&tx.lock_time.to_le_bytes());
    let request_id = encode_hex(&handcash_primitives::encoding::sha256(&ef));
    let input_outpoints = inputs
        .iter()
        .map(|(txid, vout, _, _)| format!("{txid}.{vout}"))
        .collect();
    Ok(IptProposal {
        request_id,
        ef_bytes: ef,
        input_outpoints,
        amount,
    })
}

/// Validate a BRC-253 IPT transfer proposal's EF structure, requestId, and 0xC1 holder signatures.
pub fn validate_ipt_proposal_ef(
    ef: &[u8],
    expected_prev_scripts: &[&[u8]],
) -> Result<String, BntRefusal> {
    if ef.is_empty() || ef.len() > 1024 * 1024 {
        return Err(BntRefusal::new("bad-asset-args", "Invalid IPT proposal EF size."));
    }
    let tx = handcash_bitcoin::tx::Transaction::from_ef_bytes(ef)
        .map_err(|e| BntRefusal::new("bad-asset-args", format!("Invalid IPT proposal EF: {e}")))?;
    if tx.inputs.is_empty() || tx.inputs.len() != expected_prev_scripts.len() || tx.outputs.is_empty() {
        return Err(BntRefusal::new("bad-asset-args", "IPT proposal input/output mismatch."));
    }
    for (vin, inp) in tx.inputs.iter().enumerate() {
        if inp.sequence != 0xffff_ffff {
            return Err(BntRefusal::new("bad-asset-args", "IPT inputs must have final sequences."));
        }
        let mut pos = 0usize;
        let sig = read_script_push(&inp.unlocking_script, &mut pos)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Missing holder signature in IPT proposal."))?;
        if pos != inp.unlocking_script.len() || sig.len() < 2 || sig[sig.len() - 1] != IPT_HOLDER_SIGHASH as u8 {
            return Err(BntRefusal::new("bad-asset-args", "IPT holder must sign with ALL|ANYONECANPAY|FORKID (0xC1)."));
        }
        let prev_script = expected_prev_scripts[vin];
        let parsed = parse_bnt_script_output(prev_script)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "IPT source output is not a valid BNT/IPT script."))?;
        let holder_pub = match parsed {
            ParsedBntScript::Held { holder, .. } | ParsedBntScript::Deploy { holder, .. } => holder,
            _ => return Err(BntRefusal::new("bad-asset-args", "IPT source output is not a held script.")),
        };
        let digest = handcash_bitcoin::signer::bip143_sighash(
            &tx,
            vin,
            prev_script,
            1,
            IPT_HOLDER_SIGHASH,
        )
        .map_err(|e| BntRefusal::new("bad-asset-args", format!("IPT proposal sighash failed: {e}")))?;
        if !handcash_primitives::keys::verify_ecdsa_der(&holder_pub, &digest, &sig[..sig.len() - 1]).unwrap_or(false) {
            return Err(BntRefusal::new("bad-asset-args", "Invalid IPT holder signature."));
        }
    }
    Ok(encode_hex(&handcash_primitives::encoding::sha256(ef)))
}

pub fn bnt_deploy_lock(
    supply: u64,
    payload: &[u8],
    fields: &BntDeployFields,
    holder_pub: &[u8; 33],
) -> Result<Vec<u8>, BntRefusal> {
    let mut s = Vec::with_capacity(payload.len() + 64);
    push_data(&mut s, fields.mode.marker());
    push_script_number(&mut s, supply);
    push_data(&mut s, payload);
    s.push(OP_2DROP);
    s.push(OP_DROP);
    push_clause(&mut s, fields, holder_pub)?;
    Ok(s)
}

pub fn bnt_held_lock(
    asset_id: &str,
    amount: u64,
    fields: &BntDeployFields,
    holder_pub: &[u8; 33],
) -> Result<Vec<u8>, BntRefusal> {
    let id_bytes = decode_hex(asset_id)
        .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid assetId hex."))?;
    if id_bytes.len() != 20 {
        return Err(BntRefusal::new("bad-asset-args", "assetId must be 20 bytes."));
    }
    let mut tag = Vec::with_capacity(23);
    tag.extend_from_slice(fields.mode.marker());
    tag.extend_from_slice(&id_bytes);
    let mut s = Vec::with_capacity(80);
    push_data(&mut s, &tag);
    push_script_number(&mut s, amount);
    s.push(OP_2DROP);
    push_clause(&mut s, fields, holder_pub)?;
    Ok(s)
}

/// Extract the 33-byte compressed holder public key from an open BNT script (`... <33-byte pubkey> OP_CHECKSIG`).
#[allow(dead_code)]
pub(crate) fn bnt_open_holder_pubkey(script: &[u8]) -> Option<[u8; 33]> {
    if script.len() < 35 {
        return None;
    }
    let n = script.len();
    if script[n - 35] != 0x21 || script[n - 1] != OP_CHECKSIG {
        return None;
    }
    let prefix = script[n - 34];
    if prefix != 0x02 && prefix != 0x03 {
        return None;
    }
    let mut pubkey = [0u8; 33];
    pubkey.copy_from_slice(&script[n - 34..n - 1]);
    Some(pubkey)
}

/// Parse an open BNT held locking script (`<"bnt"||assetId20> <amount> OP_2DROP <33-byte pubkey> OP_CHECKSIG`).
#[allow(dead_code)]
pub(crate) fn parse_open_bnt_held_script(script: &[u8]) -> Option<(String, u64, [u8; 33])> {
    // Minimum length: 1 + 23 + 1 + 1 + 35 = 61 bytes
    if script.len() < 61 || script[0] != 23 || &script[1..4] != BNT_MARKER {
        return None;
    }
    let asset_id = encode_hex(&script[4..24]);
    let mut pos = 24usize;
    let op = *script.get(pos)?;
    let amount: u64 = if op == OP_0 {
        pos += 1;
        0
    } else if (OP_1..=0x60).contains(&op) {
        pos += 1;
        (op - OP_1 + 1) as u64
    } else if (1..=9).contains(&op) {
        let len = op as usize;
        pos += 1;
        let bytes = script.get(pos..pos + len)?;
        pos += len;
        if bytes.is_empty() || (bytes[bytes.len() - 1] & 0x80) != 0 {
            return None;
        }
        let mut val: u64 = 0;
        for (i, &b) in bytes.iter().enumerate() {
            if i < 8 {
                val |= (b as u64) << (i * 8);
            } else if b != 0 {
                return None;
            }
        }
        val
    } else {
        return None;
    };
    if *script.get(pos)? != OP_2DROP {
        return None;
    }
    pos += 1;
    if script.len() != pos + 35 {
        return None;
    }
    let holder_pub = bnt_open_holder_pubkey(&script[pos..])?;
    Some((asset_id, amount, holder_pub))
}

// ── BRC-255 CBOR payload decoder & script reader (deploy / held / authority) ──

/// Strict RFC 8949 / DAG-CBOR head decoder rejecting non-minimal encodings and indefinite lengths (`HC-S17-01`, `HC-S18-08`).
fn read_cbor_head(bytes: &[u8], pos: &mut usize) -> Option<(u8, u64)> {
    let b = *bytes.get(*pos)?;
    *pos += 1;
    let major = b >> 5;
    let ai = b & 0x1f;
    let val = if ai < 24 {
        ai as u64
    } else if ai == 24 {
        let v = *bytes.get(*pos)? as u64;
        *pos += 1;
        if v < 24 {
            return None;
        }
        v
    } else if ai == 25 {
        let s = bytes.get(*pos..*pos + 2)?;
        *pos += 2;
        let v = u16::from_be_bytes([s[0], s[1]]) as u64;
        if v <= u8::MAX as u64 {
            return None;
        }
        v
    } else if ai == 26 {
        let s = bytes.get(*pos..*pos + 4)?;
        *pos += 4;
        let v = u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as u64;
        if v <= u16::MAX as u64 {
            return None;
        }
        v
    } else if ai == 27 {
        let s = bytes.get(*pos..*pos + 8)?;
        *pos += 8;
        let v = u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
        if v <= u32::MAX as u64 {
            return None;
        }
        v
    } else {
        return None;
    };
    Some((major, val))
}

fn decode_cbor_val(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<CborVal> {
    if depth > 8 {
        return None;
    }
    let (major, val) = read_cbor_head(bytes, pos)?;
    match major {
        0 => Some(CborVal::Uint(val)),
        2 => {
            let len = usize::try_from(val).ok()?;
            let slice = bytes.get(*pos..*pos + len)?;
            *pos += len;
            Some(CborVal::Bytes(slice.to_vec()))
        }
        3 => {
            let len = usize::try_from(val).ok()?;
            let slice = bytes.get(*pos..*pos + len)?;
            *pos += len;
            let s = std::str::from_utf8(slice).ok()?.to_string();
            Some(CborVal::Text(s))
        }
        4 => {
            let count = usize::try_from(val).ok()?;
            if count > 256 {
                return None;
            }
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                out.push(decode_cbor_val(bytes, pos, depth + 1)?);
            }
            Some(CborVal::Array(out))
        }
        5 => {
            let count = usize::try_from(val).ok()?;
            if count > 256 {
                return None;
            }
            let mut out: Vec<(String, CborVal)> = Vec::with_capacity(count);
            let mut prev_key: Option<String> = None;
            for _ in 0..count {
                let k = match decode_cbor_val(bytes, pos, depth + 1)? {
                    CborVal::Text(s) => s,
                    _ => return None,
                };
                // Enforce canonical DAG-CBOR deterministic map key ordering (length-first, then lexicographic)
                // which simultaneously rejects duplicate keys (`HC-S17-01`, `HC-S18-08`).
                if let Some(ref prev) = prev_key {
                    let ord = prev.len().cmp(&k.len()).then_with(|| prev.as_bytes().cmp(k.as_bytes()));
                    if ord != std::cmp::Ordering::Less {
                        return None;
                    }
                }
                prev_key = Some(k.clone());
                let v = decode_cbor_val(bytes, pos, depth + 1)?;
                out.push((k, v));
            }
            Some(CborVal::Map(out))
        }
        7 => match val {
            20 => Some(CborVal::Bool(false)),
            21 => Some(CborVal::Bool(true)),
            _ => None,
        },
        _ => None,
    }
}

pub fn decode_bnt_payload(bytes: &[u8]) -> Option<BntDeployFields> {
    if bytes.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let CborVal::Map(entries) = decode_cbor_val(bytes, &mut pos, 0)? else {
        return None;
    };
    // Zero trailing bytes allowed (`HC-S17-01`, `HC-S18-08`).
    if pos != bytes.len() {
        return None;
    }
    let mut version: Option<u64> = None;
    let mut mode: Option<BntMode> = None;
    let mut kind = BntKind::Token;
    let mut iss: Vec<String> = Vec::new();
    let mut m: u32 = 1;
    let mut bcn: Option<String> = None;
    let mut rel: Option<String> = None;
    let mut relk: Option<Vec<String>> = None;
    let mut k: Option<u32> = None;
    let mut sil: Option<u64> = None;
    let mut auth = false;
    let mut max: Option<u64> = None;
    let mut size: Option<u64> = None;
    let mut sym: Option<String> = None;
    let mut name: Option<String> = None;
    let mut dec: Option<u8> = None;
    let mut icon: Option<BntMedia> = None;
    let mut ctype: Option<String> = None;
    let mut c: Option<Vec<u8>> = None;
    let mut csha: Option<String> = None;
    let mut clen: Option<u64> = None;
    let mut col: Option<String> = None;
    let mut hdl: Option<String> = None;
    let mut crit: Option<Vec<String>> = None;

    for (key, val) in entries {
        match key.as_str() {
            "v" => match val {
                CborVal::Uint(1) => version = Some(1),
                _ => return None,
            },
            "mode" => match val {
                CborVal::Text(s) if s == "open" => mode = Some(BntMode::Open),
                CborVal::Text(s) if s == "countersign" => mode = Some(BntMode::Countersign),
                _ => return None,
            },
            "kind" => match val {
                CborVal::Text(s) if s == "token" => kind = BntKind::Token,
                CborVal::Text(s) if s == "item" => kind = BntKind::Item,
                _ => return None,
            },
            "iss" => match val {
                CborVal::Bytes(b) if b.len() == 33 && (b[0] == 0x02 || b[0] == 0x03) => {
                    iss = vec![encode_hex(&b)];
                }
                CborVal::Array(arr) if !arr.is_empty() && arr.len() <= 5 => {
                    let mut out = Vec::with_capacity(arr.len());
                    for v in arr {
                        match v {
                            CborVal::Bytes(b) if b.len() == 33 && (b[0] == 0x02 || b[0] == 0x03) => {
                                out.push(encode_hex(&b));
                            }
                            _ => return None,
                        }
                    }
                    iss = out;
                }
                _ => return None,
            },
            "m" => match val {
                CborVal::Uint(n) if (1..=5).contains(&n) => m = n as u32,
                _ => return None,
            },
            "bcn" => match val {
                CborVal::Bytes(b) if b.len() == 36 => {
                    let mut tx_raw = b[..32].to_vec();
                    tx_raw.reverse();
                    let vout = u32::from_le_bytes([b[32], b[33], b[34], b[35]]);
                    bcn = Some(format!("{}_{vout}", encode_hex(&tx_raw)));
                }
                _ => return None,
            },
            "rel" => match val {
                CborVal::Bytes(b) if b.len() == 20 => rel = Some(encode_hex(&b)),
                _ => return None,
            },
            "relk" => match val {
                CborVal::Array(arr) if !arr.is_empty() && arr.len() <= 5 => {
                    let mut list = Vec::with_capacity(arr.len());
                    for v in arr {
                        match v {
                            CborVal::Bytes(b) if b.len() == 33 && (b[0] == 0x02 || b[0] == 0x03) => {
                                list.push(encode_hex(&b));
                            }
                            _ => return None,
                        }
                    }
                    relk = Some(list);
                }
                _ => return None,
            },
            "k" => match val {
                CborVal::Uint(n) if (1..=5).contains(&n) => k = Some(n as u32),
                _ => return None,
            },
            "sil" => match val {
                CborVal::Uint(n) if n >= BNT_MIN_SILENCE_SECONDS => sil = Some(n),
                _ => return None,
            },
            "auth" => match val {
                CborVal::Bool(true) => auth = true,
                _ => return None,
            },
            "max" => match val {
                CborVal::Uint(n) if n >= 1 => max = Some(n),
                _ => return None,
            },
            "size" => match val {
                CborVal::Uint(n) if n >= 1 => size = Some(n),
                _ => return None,
            },
            "sym" => match val {
                CborVal::Text(s) if !s.trim().is_empty() && check_text("sym", Some(&s)).is_ok() => {
                    sym = Some(s);
                }
                _ => return None,
            },
            "name" => match val {
                CborVal::Text(s) if !s.trim().is_empty() && check_text("name", Some(&s)).is_ok() => {
                    name = Some(s);
                }
                _ => return None,
            },
            "dec" => match val {
                CborVal::Uint(n) if n <= 18 => dec = Some(n as u8),
                _ => return None,
            },
            "icon" => match val {
                CborVal::Array(mut arr) if arr.len() == 2 => {
                    let bytes = match arr.pop() {
                        Some(CborVal::Bytes(b)) if !b.is_empty() && b.len() <= BNT_MAX_ICON_BYTES => b,
                        _ => return None,
                    };
                    let media_type = match arr.pop() {
                        Some(CborVal::Text(t)) if !t.trim().is_empty() && t.len() <= 128 => t,
                        _ => return None,
                    };
                    icon = Some(BntMedia { media_type, bytes });
                }
                _ => return None,
            },
            "ctype" => match val {
                CborVal::Text(s) if !s.trim().is_empty() && s.len() <= 128 => ctype = Some(s),
                _ => return None,
            },
            "c" => match val {
                CborVal::Bytes(b) if !b.is_empty() && b.len() <= BNT_MAX_CONTENT_BYTES => c = Some(b),
                _ => return None,
            },
            "csha" => match val {
                CborVal::Bytes(b) if b.len() == 32 => csha = Some(encode_hex(&b)),
                _ => return None,
            },
            "clen" => match val {
                CborVal::Uint(n) if n >= 1 => clen = Some(n),
                _ => return None,
            },
            "col" => match val {
                CborVal::Bytes(b) if b.len() == 20 => col = Some(encode_hex(&b)),
                _ => return None,
            },
            "hdl" => match val {
                CborVal::Text(s) if !s.trim().is_empty() && s.len() <= 256 => hdl = Some(s),
                _ => return None,
            },
            "crit" => match val {
                CborVal::Array(arr) if !arr.is_empty() => {
                    let mut keys = Vec::with_capacity(arr.len());
                    for v in arr {
                        match v {
                            CborVal::Text(s) if !s.is_empty() => keys.push(s),
                            _ => return None,
                        }
                    }
                    crit = Some(keys);
                }
                _ => return None,
            },
            // Unknown non-critical extension keys are ignored unless listed in `crit`.
            _ => {}
        }
    }

    // Reject any unknown critical extension (`HC-S17-01`, `HC-S18-08`).
    if let Some(ref crit_keys) = crit {
        // Native verifier supports only core v1 fields (no unknown crit extensions).
        if !crit_keys.is_empty() {
            return None;
        }
    }

    if version != Some(1) {
        return None;
    }
    let mode = mode?;
    let uniq_iss: HashSet<&str> = iss.iter().map(String::as_str).collect();
    if iss.is_empty() || iss.len() > 5 || uniq_iss.len() != iss.len() {
        return None;
    }
    if m < 1 || (m as usize) > iss.len() || (iss.len() > 1 && 2 * (m as usize) <= iss.len()) {
        return None;
    }
    match mode {
        BntMode::Open => {
            if iss.len() != 1 || m != 1 || bcn.is_some() || rel.is_some() || relk.is_some() || k.is_some() || sil.is_some() {
                return None;
            }
        }
        BntMode::Countersign => {
            if bcn.is_none() || sil.unwrap_or(0) < BNT_MIN_SILENCE_SECONDS {
                return None;
            }
            let has_rel = rel.is_some();
            let has_relk = relk.is_some() || k.is_some();
            if has_rel == has_relk {
                return None;
            }
            if let Some(ref rk) = relk {
                let kv = k?;
                let uniq_rk: HashSet<&str> = rk.iter().map(String::as_str).collect();
                if rk.is_empty() || rk.len() > 5 || uniq_rk.len() != rk.len() || kv < 1 || (kv as usize) > rk.len() {
                    return None;
                }
                let mut forbidden: HashSet<String> = iss.iter().cloned().collect();
                for ik in &iss {
                    if let Ok(derived) = bnt_issuer_key_of(ik, BntMode::Countersign) {
                        forbidden.insert(encode_hex(&derived));
                    }
                }
                if rk.iter().any(|r| forbidden.contains(r)) {
                    return None;
                }
            }
        }
    }
    match kind {
        BntKind::Token => {
            if sym.is_none() || c.is_some() || ctype.is_some() || csha.is_some() || clen.is_some() || col.is_some() {
                return None;
            }
            if (max.is_some() || size.is_some()) && !auth {
                return None;
            }
        }
        BntKind::Item => {
            if name.is_none() || dec.is_some() || auth || max.is_some() || size.is_some() {
                return None;
            }
            if let Some(ref inline_c) = c {
                if let Some(ref h) = csha {
                    if encode_hex(&sha256(inline_c)) != *h {
                        return None;
                    }
                }
                if let Some(len) = clen {
                    if inline_c.len() as u64 != len {
                        return None;
                    }
                }
            }
        }
    }

    Some(BntDeployFields {
        mode,
        kind,
        iss,
        m,
        bcn,
        rel,
        relk,
        k,
        sil,
        auth,
        max,
        size,
        sym,
        name,
        dec,
        icon,
        ctype,
        c,
        csha,
        clen,
        col,
        hdl,
    })
}

/// Minimal Bitcoin script data push reader (`HC-S17-02`, `HC-S18-09`).
fn read_script_push<'a>(script: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let op = *script.get(*pos)?;
    *pos += 1;
    if op == OP_0 {
        return Some(&[]);
    }
    if (1..=75).contains(&op) {
        let len = op as usize;
        let slice = script.get(*pos..*pos + len)?;
        *pos += len;
        return Some(slice);
    }
    if op == OP_PUSHDATA1 {
        let len = *script.get(*pos)? as usize;
        if len <= 75 {
            return None;
        }
        *pos += 1;
        let slice = script.get(*pos..*pos + len)?;
        *pos += len;
        return Some(slice);
    }
    if op == OP_PUSHDATA2 {
        let len = u16::from_le_bytes([*script.get(*pos)?, *script.get(*pos + 1)?]) as usize;
        if len <= u8::MAX as usize {
            return None;
        }
        *pos += 2;
        let slice = script.get(*pos..*pos + len)?;
        *pos += len;
        return Some(slice);
    }
    if op == OP_PUSHDATA4 {
        let len = u32::from_le_bytes([
            *script.get(*pos)?,
            *script.get(*pos + 1)?,
            *script.get(*pos + 2)?,
            *script.get(*pos + 3)?,
        ]) as usize;
        if len <= u16::MAX as usize {
            return None;
        }
        *pos += 4;
        let slice = script.get(*pos..*pos + len)?;
        *pos += len;
        return Some(slice);
    }
    None
}

/// Minimal Bitcoin Script non-negative integer reader (`HC-S17-02`, `HC-S18-09`).
fn read_script_u64(script: &[u8], pos: &mut usize) -> Option<u64> {
    let op = *script.get(*pos)?;
    if op == OP_0 {
        *pos += 1;
        return Some(0);
    }
    if (OP_1..=0x60).contains(&op) {
        *pos += 1;
        return Some((op - OP_1 + 1) as u64);
    }
    if (1..=9).contains(&op) {
        let len = op as usize;
        *pos += 1;
        let bytes = script.get(*pos..*pos + len)?;
        *pos += len;
        if bytes.is_empty() || (bytes[bytes.len() - 1] & 0x80) != 0 {
            return None;
        }
        // Reject non-minimal script numbers (trailing 0x00 not needed for sign bit, or 1..=16 encoded as 1-byte push).
        if bytes[bytes.len() - 1] == 0x00 {
            if bytes.len() == 1 || (bytes[bytes.len() - 2] & 0x80) == 0 {
                return None;
            }
        }
        let mut val = 0u64;
        for (i, &b) in bytes.iter().enumerate() {
            if i < 8 {
                val |= (b as u64) << (i * 8);
            } else if b != 0 {
                return None;
            }
        }
        if val <= 16 {
            return None;
        }
        return Some(val);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedBntRelease {
    Hash([u8; 20]),
    Keys { k: u32, keys: Vec<[u8; 33]> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedBntRules {
    Open,
    Countersign {
        issuer_m: u32,
        issuer_keys: Vec<[u8; 33]>,
        release: ParsedBntRelease,
    },
}

fn expected_rules_for_fields(fields: &BntDeployFields) -> Option<ParsedBntRules> {
    if fields.mode == BntMode::Open {
        return Some(ParsedBntRules::Open);
    }
    let issuer_keys = derived_issuer_clause_keys(fields).ok()?;
    let release = if let Some(ref rel) = fields.rel {
        let raw = decode_hex(rel).ok()?;
        let arr: [u8; 20] = raw.try_into().ok()?;
        ParsedBntRelease::Hash(arr)
    } else if let (Some(ref relk), Some(k)) = (&fields.relk, fields.k) {
        let mut keys = Vec::with_capacity(relk.len());
        for rk in relk {
            let raw = decode_hex(rk).ok()?;
            let arr: [u8; 33] = raw.try_into().ok()?;
            keys.push(arr);
        }
        ParsedBntRelease::Keys { k, keys }
    } else {
        return None;
    };
    Some(ParsedBntRules::Countersign {
        issuer_m: fields.m,
        issuer_keys,
        release,
    })
}

fn read_compressed_pubkey_push(script: &[u8], pos: &mut usize) -> Option<[u8; 33]> {
    let slice = read_script_push(script, pos)?;
    if slice.len() != 33 || (slice[0] != 0x02 && slice[0] != 0x03) {
        return None;
    }
    let mut out = [0u8; 33];
    out.copy_from_slice(slice);
    Some(out)
}

fn read_small_int_op(script: &[u8], pos: &mut usize) -> Option<u32> {
    let op = *script.get(*pos)?;
    if (OP_1..=0x60).contains(&op) {
        *pos += 1;
        Some((op - OP_1 + 1) as u32)
    } else {
        None
    }
}

fn read_sig_part(script: &[u8], pos: &mut usize, require_majority: bool) -> Option<(u32, Vec<[u8; 33]>)> {
    if script.get(*pos) == Some(&0x21) {
        let pk = read_compressed_pubkey_push(script, pos)?;
        if *script.get(*pos)? != OP_CHECKSIG {
            return None;
        }
        *pos += 1;
        return Some((1, vec![pk]));
    }
    let m = read_small_int_op(script, pos)?;
    let mut keys = Vec::new();
    while script.get(*pos) == Some(&0x21) && keys.len() < 5 {
        keys.push(read_compressed_pubkey_push(script, pos)?);
    }
    let n = read_small_int_op(script, pos)?;
    if *script.get(*pos)? != OP_CHECKMULTISIG {
        return None;
    }
    *pos += 1;
    if keys.is_empty() || keys.len() != n as usize || m < 1 || m > n || n > 5 {
        return None;
    }
    if require_majority && n > 1 && 2 * m <= n {
        return None;
    }
    let uniq: HashSet<[u8; 33]> = keys.iter().copied().collect();
    if uniq.len() != keys.len() {
        return None;
    }
    Some((m, keys))
}

/// Exact BRC-255 / BRC-253 clause parser enforcing zero trailing bytes (`HC-S17-02`, `HC-S17-03`, `HC-S18-09`).
fn parse_bnt_clause_exact(clause: &[u8], expected_mode: BntMode) -> Option<([u8; 33], ParsedBntRules)> {
    let mut pos = 0usize;
    let holder = read_compressed_pubkey_push(clause, &mut pos)?;
    if expected_mode == BntMode::Open {
        if *clause.get(pos)? != OP_CHECKSIG {
            return None;
        }
        pos += 1;
        if pos != clause.len() {
            return None;
        }
        return Some((holder, ParsedBntRules::Open));
    }
    if *clause.get(pos)? != OP_CHECKSIGVERIFY || *clause.get(pos + 1)? != OP_IF {
        return None;
    }
    pos += 2;
    let (issuer_m, issuer_keys) = read_sig_part(clause, &mut pos, true)?;
    if *clause.get(pos)? != OP_ELSE {
        return None;
    }
    pos += 1;
    let release = if *clause.get(pos)? == OP_HASH160 {
        pos += 1;
        let h = read_script_push(clause, &mut pos)?;
        if h.len() != 20 || *clause.get(pos)? != OP_EQUAL {
            return None;
        }
        pos += 1;
        let mut arr = [0u8; 20];
        arr.copy_from_slice(h);
        ParsedBntRelease::Hash(arr)
    } else {
        // Key-set release is always OP_k <keys> OP_j OP_CHECKMULTISIG.
        let k = read_small_int_op(clause, &mut pos)?;
        let mut rkeys = Vec::new();
        while clause.get(pos) == Some(&0x21) && rkeys.len() < 5 {
            rkeys.push(read_compressed_pubkey_push(clause, &mut pos)?);
        }
        let j = read_small_int_op(clause, &mut pos)?;
        if *clause.get(pos)? != OP_CHECKMULTISIG {
            return None;
        }
        pos += 1;
        if rkeys.is_empty() || rkeys.len() != j as usize || k < 1 || k > j || j > 5 {
            return None;
        }
        let uniq: HashSet<[u8; 33]> = rkeys.iter().copied().collect();
        if uniq.len() != rkeys.len() {
            return None;
        }
        if rkeys.iter().any(|rk| issuer_keys.contains(rk)) {
            return None;
        }
        ParsedBntRelease::Keys { k, keys: rkeys }
    };
    if *clause.get(pos)? != OP_ENDIF {
        return None;
    }
    pos += 1;
    // Zero trailing bytes allowed (`HC-S17-03`, `HC-S18-09`).
    if pos != clause.len() {
        return None;
    }
    Some((
        holder,
        ParsedBntRules::Countersign {
            issuer_m,
            issuer_keys,
            release,
        },
    ))
}

#[derive(Debug, Clone)]
pub(crate) enum ParsedBntScript {
    Deploy {
        mode: BntMode,
        supply: u64,
        fields: BntDeployFields,
        holder: [u8; 33],
        rules: ParsedBntRules,
    },
    Held {
        mode: BntMode,
        asset_id: String,
        amount: u64,
        holder: [u8; 33],
        rules: ParsedBntRules,
    },
    Authority {
        mode: BntMode,
        asset_id: String,
        issued: Option<BntIssued>,
        holder: [u8; 33],
        rules: ParsedBntRules,
    },
}

pub(crate) fn parse_bnt_script_output(script: &[u8]) -> Option<ParsedBntScript> {
    let mut pos = 0usize;
    let head = read_script_push(script, &mut pos)?;
    if head.len() == 3 && (head == BNT_MARKER || head == IPT_MARKER) {
        let mode = if head == IPT_MARKER {
            BntMode::Countersign
        } else {
            BntMode::Open
        };
        let supply = read_script_u64(script, &mut pos)?;
        if supply == 0 {
            return None;
        }
        let payload = read_script_push(script, &mut pos)?;
        if *script.get(pos)? != OP_2DROP || *script.get(pos + 1)? != OP_DROP {
            return None;
        }
        pos += 2;
        let (holder, rules) = parse_bnt_clause_exact(&script[pos..], mode)?;
        let fields = decode_bnt_payload(payload)?;
        if fields.mode != mode {
            return None;
        }
        let expected = expected_rules_for_fields(&fields)?;
        if rules != expected {
            return None;
        }
        if fields.kind == BntKind::Item && supply != 1 {
            return None;
        }
        if let Some(max) = fields.max {
            if supply > max {
                return None;
            }
        }
        return Some(ParsedBntScript::Deploy {
            mode,
            supply,
            fields,
            holder,
            rules,
        });
    }
    if head.len() == 23 && (&head[..3] == BNT_MARKER || &head[..3] == IPT_MARKER) {
        let mode = if &head[..3] == IPT_MARKER {
            BntMode::Countersign
        } else {
            BntMode::Open
        };
        let asset_id = encode_hex(&head[3..23]);
        let amount = read_script_u64(script, &mut pos)?;
        if amount > 0 {
            if *script.get(pos)? != OP_2DROP {
                return None;
            }
            pos += 1;
            let (holder, rules) = parse_bnt_clause_exact(&script[pos..], mode)?;
            return Some(ParsedBntScript::Held {
                mode,
                asset_id,
                amount,
                holder,
                rules,
            });
        }
        // Authority output: `<marker||assetId> OP_0 [<units> <members> OP_2DROP] OP_2DROP <clause>`
        let mut issued = None;
        if script.get(pos) != Some(&OP_2DROP) {
            let units = read_script_u64(script, &mut pos)?;
            if units == 0 {
                return None;
            }
            let members = read_script_u64(script, &mut pos)?;
            if *script.get(pos)? != OP_2DROP {
                return None;
            }
            pos += 1;
            issued = Some(BntIssued { units, members });
        }
        if *script.get(pos)? != OP_2DROP {
            return None;
        }
        pos += 1;
        let (holder, rules) = parse_bnt_clause_exact(&script[pos..], mode)?;
        return Some(ParsedBntScript::Authority {
            mode,
            asset_id,
            issued,
            holder,
            rules,
        });
    }
    None
}

pub fn bnt_authority_lock(
    asset_id: &str,
    issued: Option<BntIssued>,
    fields: &BntDeployFields,
    holder_pub: &[u8; 33],
) -> Result<Vec<u8>, BntRefusal> {
    let id_bytes = decode_hex(asset_id)
        .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid assetId hex."))?;
    if id_bytes.len() != 20 {
        return Err(BntRefusal::new("bad-asset-args", "assetId must be 20 bytes."));
    }
    let mut tag = Vec::with_capacity(23);
    tag.extend_from_slice(fields.mode.marker());
    tag.extend_from_slice(&id_bytes);
    let mut s = Vec::with_capacity(96);
    push_data(&mut s, &tag);
    s.push(OP_0);
    if let Some(iss) = issued {
        push_script_number(&mut s, iss.units);
        push_script_number(&mut s, iss.members);
        s.push(OP_2DROP);
    }
    s.push(OP_2DROP);
    push_clause(&mut s, fields, holder_pub)?;
    Ok(s)
}

// ── Durable account-scoped BNT ledger ──────────────────────────────────────

fn ledger_key(summary: &SessionSummary) -> String {
    format!(
        "{BNT_LEDGER_KEY_PREFIX}:{}:{}",
        summary.chain,
        summary.identity_key.to_ascii_lowercase()
    )
}

pub(crate) fn with_ledger<R>(
    services: &AppServices,
    summary: &SessionSummary,
    f: impl FnOnce(&BntLedger) -> R,
) -> R {
    let key = ledger_key(summary);
    if let Some(fp) = services.durable.file_fingerprint(&key) {
        if let Some(cached) = services.cached_bnt_ledger(&key, fp) {
            return f(&cached);
        }
        let parsed = std::sync::Arc::new(
            services
                .durable
                .get(&key)
                .and_then(|raw| serde_json::from_str::<BntLedger>(&raw).ok())
                .unwrap_or_default(),
        );
        services.store_bnt_ledger(&key, fp, std::sync::Arc::clone(&parsed));
        return f(&parsed);
    }
    let ledger = services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<BntLedger>(&raw).ok())
        .unwrap_or_default();
    f(&ledger)
}

pub(crate) fn load_ledger(services: &AppServices, summary: &SessionSummary) -> BntLedger {
    with_ledger(services, summary, Clone::clone)
}

fn format_bnt_scan_amount(amount: u64, dec: u8) -> String {
    if dec == 0 || dec > 18 {
        return amount.to_string();
    }
    let factor = 10u64.saturating_pow(dec as u32);
    let whole = amount / factor;
    let frac = amount % factor;
    if frac == 0 {
        return whole.to_string();
    }
    let frac_str = format!("{:0width$}", frac, width = dec as usize);
    let trimmed = frac_str.trim_end_matches('0');
    format!("{whole}.{trimmed}")
}

fn short_bnt_asset_id(asset_id: &str) -> String {
    if asset_id.len() > 12 {
        format!("{}…{}", &asset_id[..6], &asset_id[asset_id.len() - 4..])
    } else {
        asset_id.to_string()
    }
}

/// Read-only inspection of any BNT/IPT outputs present in `tx`, annotated with
/// metadata from the local ledger when known.
pub(crate) fn inspect_tx_bnt_outputs(
    services: &AppServices,
    summary: &SessionSummary,
    txid: &str,
    tx: &handcash_bitcoin::tx::Transaction,
) -> Vec<crate::state::RecoverableBntOutput> {
    let ledger = load_ledger(services, summary);
    let mut found = Vec::new();
    for (vout, out) in tx.outputs.iter().enumerate() {
        let Some(parsed) = parse_bnt_script_output(&out.locking_script) else {
            continue;
        };
        let outpoint = format!("{txid}.{vout}");
        let row = match parsed {
            ParsedBntScript::Deploy {
                mode,
                supply,
                fields,
                ..
            } => {
                let mode_str = if mode == BntMode::Countersign { "IPT" } else { "BNT" };
                let dec = fields.dec.unwrap_or(0);
                let label = fields
                    .sym
                    .as_deref()
                    .or(fields.name.as_deref())
                    .map(|s| format!("{s} ({mode_str} deploy)"))
                    .unwrap_or_else(|| format!("{mode_str} deploy"));
                crate::state::RecoverableBntOutput {
                    outpoint,
                    vout: vout as u32,
                    mode: mode_str.to_string(),
                    kind: "deploy".to_string(),
                    asset_id: String::new(),
                    label,
                    amount_display: format_bnt_scan_amount(supply, dec),
                    amount: supply,
                    satoshis: out.satoshis,
                }
            }
            ParsedBntScript::Held {
                mode,
                asset_id,
                amount,
                ..
            } => {
                let mode_str = if mode == BntMode::Countersign { "IPT" } else { "BNT" };
                let deploy = ledger
                    .deploys
                    .iter()
                    .find(|d| deploy_matches_asset_id(d, &asset_id));
                let dec = deploy.and_then(|d| d.fields.dec).unwrap_or(0);
                let label = deploy
                    .and_then(|d| d.fields.sym.as_deref().or(d.fields.name.as_deref()))
                    .map(|s| format!("{s} ({mode_str})"))
                    .unwrap_or_else(|| format!("{mode_str} {}", short_bnt_asset_id(&asset_id)));
                crate::state::RecoverableBntOutput {
                    outpoint,
                    vout: vout as u32,
                    mode: mode_str.to_string(),
                    kind: "held".to_string(),
                    asset_id,
                    label,
                    amount_display: format_bnt_scan_amount(amount, dec),
                    amount,
                    satoshis: out.satoshis,
                }
            }
            ParsedBntScript::Authority { mode, asset_id, .. } => {
                let mode_str = if mode == BntMode::Countersign { "IPT" } else { "BNT" };
                let deploy = ledger
                    .deploys
                    .iter()
                    .find(|d| deploy_matches_asset_id(d, &asset_id));
                let label = deploy
                    .and_then(|d| d.fields.sym.as_deref().or(d.fields.name.as_deref()))
                    .map(|s| format!("{s} ({mode_str} authority)"))
                    .unwrap_or_else(|| format!("{mode_str} authority {}", short_bnt_asset_id(&asset_id)));
                crate::state::RecoverableBntOutput {
                    outpoint,
                    vout: vout as u32,
                    mode: mode_str.to_string(),
                    kind: "authority".to_string(),
                    asset_id,
                    label,
                    amount_display: "authority".to_string(),
                    amount: 0,
                    satoshis: out.satoshis,
                }
            }
        };
        found.push(row);
    }
    found
}

pub(crate) fn deploy_matches_asset_id(deploy: &StoredBntDeploy, asset_id: &str) -> bool {
    let needle = asset_id.trim().replace('.', "_");
    if needle.is_empty() {
        return false;
    }
    if deploy.asset_id.replace('.', "_").eq_ignore_ascii_case(&needle) {
        return true;
    }
    if deploy.txid.len() == 64 {
        if format!("{}_{}", deploy.txid, deploy.vout).eq_ignore_ascii_case(&needle) {
            return true;
        }
        if deploy.vout <= u8::MAX as u32 {
            if let Ok(hash_id) = bnt_asset_id(&deploy.txid, deploy.vout as u8) {
                if hash_id.eq_ignore_ascii_case(&needle) {
                    return true;
                }
            }
        }
    }
    false
}

pub(crate) fn row_matches_deploy(row: &StoredBntRow, deploy: &StoredBntDeploy) -> bool {
    deploy_matches_asset_id(deploy, &row.asset_id)
}

fn upsert_deploy_and_mark_spent(
    ledger: &mut BntLedger,
    deploy: &StoredBntDeploy,
    spent_rows: &[StoredBntRow],
) {
    if !ledger
        .deploys
        .iter()
        .any(|d| deploy_matches_asset_id(d, &deploy.asset_id))
    {
        ledger.deploys.push(deploy.clone());
    }
    for spent_row in spent_rows {
        let norm = normalize_outpoint_key(&spent_row.outpoint);
        if let Some(existing) = ledger
            .rows
            .iter_mut()
            .find(|r| normalize_outpoint_key(&r.outpoint) == norm)
        {
            existing.spent = true;
            if existing.form != "deploy" {
                existing.locking_script_hex.clear();
            }
        } else {
            let mut recorded = spent_row.clone();
            recorded.spent = true;
            if recorded.form != "deploy" {
                recorded.locking_script_hex.clear();
            }
            ledger.rows.push(recorded);
        }
    }
}

fn extract_row_sender_identity_key(
    derivation_json: Option<&str>,
    custom_instructions_direct: Option<&str>,
    own_ik: &str,
) -> Option<String> {
    let deriv_val: Option<Value> = derivation_json
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let ci_val: Option<Value> = custom_instructions_direct
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .or_else(|| {
            deriv_val
                .as_ref()?
                .get("customInstructions")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
        });
    for src in [ci_val.as_ref(), deriv_val.as_ref()].into_iter().flatten() {
        if let Some(s) = src
            .get("senderIdentityKey")
            .and_then(Value::as_str)
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| is_compressed_pubkey_hex(v) && !v.eq_ignore_ascii_case(own_ik))
        {
            return Some(s);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn hydrate_discovered_row_into_ledger(
    ledger: &mut BntLedger,
    own_ik: &str,
    outpoint: &str,
    txid: &str,
    vout: u32,
    satoshis: u64,
    basket: &str,
    derivation_json: Option<&str>,
    custom_instructions_direct: Option<&str>,
    direct_tags: &[String],
    script_bytes: Option<&[u8]>,
) {
    let parsed_script = script_bytes.and_then(parse_bnt_script_output);

    let deriv_val: Option<Value> = derivation_json
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let ci_val: Option<Value> = custom_instructions_direct
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .or_else(|| {
            deriv_val
                .as_ref()?
                .get("customInstructions")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
        });
    let mut tags: Vec<String> = direct_tags.to_vec();
    if let Some(arr) = deriv_val
        .as_ref()
        .and_then(|v| v.get("tags"))
        .and_then(Value::as_array)
    {
        for t in arr {
            if let Some(s) = t.as_str() {
                tags.push(s.to_string());
            }
        }
    }

    let pick_str = |keys: &[&str]| -> Option<String> {
        for src in [ci_val.as_ref(), deriv_val.as_ref()].into_iter().flatten() {
            for k in keys {
                if let Some(s) = src
                    .get(*k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.to_string());
                }
            }
        }
        None
    };

    let mut asset_id: Option<String> = match &parsed_script {
        Some(ParsedBntScript::Deploy { .. }) => {
            if txid.len() == 64 && vout <= u8::MAX as u32 {
                bnt_asset_id(txid, vout as u8).ok()
            } else {
                None
            }
        }
        Some(ParsedBntScript::Held { asset_id, .. })
        | Some(ParsedBntScript::Authority { asset_id, .. }) => Some(asset_id.clone()),
        None => None,
    };
    if asset_id.is_none() {
        asset_id = pick_str(&["asset", "assetId", "id", "tokenId"])
            .map(|s| s.to_ascii_lowercase().replace('.', "_"))
            .filter(|s| is_countersigned_asset_id(s));
    }
    if asset_id.is_none() {
        for tag in &tags {
            for prefix in ["bntft:", "bntnft:", "iptft:", "iptnft:", "bnt:"] {
                if let Some(rest) = tag.strip_prefix(prefix) {
                    let cand = rest.trim().to_ascii_lowercase().replace('.', "_");
                    if is_countersigned_asset_id(&cand) {
                        asset_id = Some(cand);
                        break;
                    }
                }
            }
            if asset_id.is_some() {
                break;
            }
        }
    }
    let Some(asset_id) = asset_id else {
        return;
    };

    let (form, amount, authority, issued, mode, script_fields) = match parsed_script {
        Some(ParsedBntScript::Deploy {
            mode,
            supply,
            fields,
            ..
        }) => (
            "deploy".to_string(),
            supply,
            fields.auth,
            None,
            mode,
            Some(fields),
        ),
        Some(ParsedBntScript::Held {
            mode, amount, ..
        }) => ("held".to_string(), amount, false, None, mode, None),
        Some(ParsedBntScript::Authority {
            mode, issued, ..
        }) => ("authority".to_string(), 0, true, issued, mode, None),
        None => {
            let default_mode = if matches!(basket, "iptft" | "iptnft") {
                BntMode::Countersign
            } else {
                BntMode::Open
            };
            let form_raw = pick_str(&["form", "op"]).unwrap_or_default();
            if form_raw.eq_ignore_ascii_case("authority")
                || tags
                    .iter()
                    .any(|t| t == "bnt-authority" || t == "ipt-authority")
            {
                ("authority".to_string(), 0, true, None, default_mode, None)
            } else {
                let amt = pick_str(&["amt", "amount"])
                    .and_then(|s| s.parse::<u64>().ok())
                    .or_else(|| {
                        for src in [ci_val.as_ref(), deriv_val.as_ref()].into_iter().flatten() {
                            if let Some(n) = src
                                .get("amt")
                                .or_else(|| src.get("amount"))
                                .and_then(Value::as_u64)
                            {
                                return Some(n);
                            }
                        }
                        None
                    })
                    .or_else(|| {
                        tags.iter().find_map(|t| {
                            t.strip_prefix("amt:")
                                .and_then(|n| n.trim().parse::<u64>().ok())
                        })
                    })
                    .unwrap_or_else(|| {
                        if matches!(basket, "bntnft" | "iptnft") {
                            1
                        } else {
                            0
                        }
                    });
                let form = if form_raw.eq_ignore_ascii_case("deploy") {
                    "deploy".to_string()
                } else {
                    "held".to_string()
                };
                (form, amt, false, None, default_mode, None)
            }
        }
    };

    let derivation_prefix = pick_str(&["derivationPrefix"]).unwrap_or_default();
    let derivation_suffix = pick_str(&["derivationSuffix"]).unwrap_or_default();
    let sender_ik = pick_str(&["senderIdentityKey"])
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| is_compressed_pubkey_hex(s));
    let norm_op = normalize_outpoint_key(outpoint);
    if let Some(sender) = sender_ik {
        if !sender.eq_ignore_ascii_case(own_ik) {
            ledger.row_senders.entry(norm_op).or_insert(sender);
        }
    }

    // Synthesize fallback deploy metadata for received open BNT assets whose deploy
    // output was never in this wallet's UTXO set (e.g. received from a peer & restored).
    let kind = script_fields
        .as_ref()
        .map(|f| f.kind)
        .or_else(|| {
            pick_str(&["kind"]).and_then(|k| match k.to_ascii_lowercase().as_str() {
                "item" => Some(BntKind::Item),
                "token" => Some(BntKind::Token),
                _ => None,
            })
        })
        .unwrap_or_else(|| {
            if matches!(basket, "bntnft" | "iptnft") {
                BntKind::Item
            } else {
                BntKind::Token
            }
        });
    let sym = script_fields
        .as_ref()
        .and_then(|f| f.sym.clone())
        .or_else(|| pick_str(&["sym", "symbol"]))
        .or_else(|| {
            tags.iter().find_map(|t| {
                t.strip_prefix("sym:")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
        });
    let name = script_fields
        .as_ref()
        .and_then(|f| f.name.clone())
        .or_else(|| pick_str(&["name"]))
        .or_else(|| {
            tags.iter().find_map(|t| {
                t.strip_prefix("name:")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
        });
    let dec = script_fields.as_ref().and_then(|f| f.dec).or_else(|| {
        for src in [ci_val.as_ref(), deriv_val.as_ref()].into_iter().flatten() {
            if let Some(d) = src
                .get("dec")
                .or_else(|| src.get("decimals"))
                .and_then(Value::as_u64)
            {
                return Some(d.min(18) as u8);
            }
        }
        None
    });
    let col = script_fields
        .as_ref()
        .and_then(|f| f.col.clone())
        .or_else(|| pick_str(&["col", "collection"]))
        .or_else(|| {
            tags.iter().find_map(|t| {
                t.strip_prefix("collection:")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
        });
    let mut iss: Vec<String> = script_fields
        .as_ref()
        .map(|f| f.iss.clone())
        .unwrap_or_default();
    if iss.is_empty() {
        for tag in &tags {
            if let Some(creator) = tag.strip_prefix("creator:") {
                let k = creator.trim().to_ascii_lowercase();
                if is_compressed_pubkey_hex(&k) && !iss.contains(&k) {
                    iss.push(k);
                }
            }
        }
    }

    if let Some(existing) = ledger
        .deploys
        .iter_mut()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
    {
        if existing.txid.is_empty() {
            if existing.fields.sym.is_none() {
                existing.fields.sym = sym;
            }
            if existing.fields.name.is_none() {
                existing.fields.name = name;
            }
            if existing.fields.dec.is_none() {
                existing.fields.dec = dec;
            }
            if existing.fields.col.is_none() {
                existing.fields.col = col;
            }
            if existing.fields.iss.is_empty() && !iss.is_empty() {
                existing.fields.iss = iss;
            }
            if authority {
                existing.fields.auth = true;
            }
        }
    } else if mode == BntMode::Open && is_bnt_asset_id(&asset_id) {
        ledger.deploys.push(StoredBntDeploy {
            asset_id: asset_id.clone(),
            txid: String::new(),
            vout: 0,
            fields: BntDeployFields {
                mode: BntMode::Open,
                kind,
                iss,
                m: 1,
                bcn: None,
                rel: None,
                relk: None,
                k: None,
                sil: None,
                auth: authority,
                max: None,
                size: None,
                sym,
                name,
                dec,
                icon: None,
                ctype: None,
                c: None,
                csha: None,
                clen: None,
                col,
                hdl: None,
            },
            supply: amount,
            created_at_ms: 0,
            countersigned: false,
            phase: None,
            release_custody: None,
        });
    }

    ledger.rows.push(StoredBntRow {
        outpoint: outpoint.to_string(),
        txid: txid.to_ascii_lowercase(),
        vout,
        satoshis: satoshis.max(1),
        asset_id,
        basket: basket.to_string(),
        form,
        amount,
        authority,
        issued,
        locking_script_hex: script_bytes.map(encode_hex).unwrap_or_default(),
        derivation_prefix,
        derivation_suffix,
        spent: false,
    });
}

/// Unified read-only BNT/IPT ledger combining durable `handcash.bnt.nativeLedger.v1`
/// with recovered deploys and active UTXOs from `AccountStore` SQLite (BRC-39/BRC-38
/// restores, `internalizeAction`, TS-created assets) and legacy `ToolboxDb`.
pub(crate) fn load_effective_ledger(
    services: &AppServices,
    summary: &SessionSummary,
) -> BntLedger {
    let mut ledger = load_ledger(services, summary);
    let mut seen_outpoints: HashSet<String> = ledger
        .rows
        .iter()
        .map(|r| normalize_outpoint_key(&r.outpoint))
        .collect();

    let engine_has_state = services
        .engine
        .has_wallet_state(&summary.account_id, summary.generation)
        .unwrap_or(false);
    let engine_bnt_rows = if engine_has_state {
        services
            .engine
            .list_all_bnt_basket_utxos_sync(&summary.account_id, summary.generation)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let toolbox_bnt_rows = services
        .toolbox
        .open_if_exists(&summary.toolbox_db_name)
        .ok()
        .flatten()
        .map(|tb| tb.read_bnt_outputs())
        .unwrap_or_default();

    // Pass 1: recover full deploy records from all deploy scripts (including spent deploy UTXOs).
    let mut maybe_recover_deploy = |txid: &str, vout: u32, script_bytes: Option<&[u8]>| {
        if let Some(ParsedBntScript::Deploy {
            mode,
            supply,
            fields,
            ..
        }) = script_bytes.and_then(parse_bnt_script_output)
        {
            if txid.len() == 64 && vout <= u8::MAX as u32 {
                if let Ok(aid40) = bnt_asset_id(txid, vout as u8) {
                    let aid40_low = aid40.to_ascii_lowercase();
                    let ipt_id = format!("{}_{}", txid.to_ascii_lowercase(), vout);
                    if !ledger
                        .deploys
                        .iter()
                        .any(|d| deploy_matches_asset_id(d, &aid40_low) || deploy_matches_asset_id(d, &ipt_id))
                    {
                        let canonical_id = if mode == BntMode::Countersign {
                            ipt_id
                        } else {
                            aid40_low
                        };
                        ledger.deploys.push(StoredBntDeploy {
                            asset_id: canonical_id,
                            txid: txid.to_ascii_lowercase(),
                            vout,
                            countersigned: mode == BntMode::Countersign,
                            phase: if mode == BntMode::Countersign {
                                Some("active".to_string())
                            } else {
                                None
                            },
                            release_custody: if mode == BntMode::Countersign {
                                Some("issuer-only".to_string())
                            } else {
                                None
                            },
                            fields,
                            supply,
                            created_at_ms: 0,
                        });
                    }
                }
            }
        }
    };
    for (utxo, script_bytes) in &engine_bnt_rows {
        maybe_recover_deploy(&utxo.txid, utxo.vout, script_bytes.as_deref());
    }
    for row in &toolbox_bnt_rows {
        maybe_recover_deploy(&row.txid, row.vout, row.locking_script.as_deref());
    }

    // Pass 2: hydrate active UTXOs from AccountStore SQLite and legacy ToolboxDb.
    // Also backfill `row_senders` for rows already stored in durable `ledger.rows`
    // (e.g. internalized BNT outputs saved before `senderIdentityKey` was persisted)
    // so holder key derivation uses the sender counterparty rather than SelfParty.
    for (utxo, script_bytes) in &engine_bnt_rows {
        let norm = normalize_outpoint_key(&utxo.outpoint);
        if !ledger.row_senders.contains_key(&norm) {
            if let Some(sender) = extract_row_sender_identity_key(
                utxo.derivation_json.as_deref(),
                None,
                &summary.identity_key,
            ) {
                ledger.row_senders.insert(norm.clone(), sender);
            }
        }
        if !seen_outpoints.insert(norm) {
            continue;
        }
        if !matches!(
            utxo.state,
            handcash_storage::UtxoState::Spendable
                | handcash_storage::UtxoState::Reserved
                | handcash_storage::UtxoState::UnconfirmedChange
        ) {
            continue;
        }
        hydrate_discovered_row_into_ledger(
            &mut ledger,
            &summary.identity_key,
            &utxo.outpoint,
            &utxo.txid,
            utxo.vout,
            utxo.satoshis,
            &utxo.basket,
            utxo.derivation_json.as_deref(),
            None,
            &[],
            script_bytes.as_deref(),
        );
    }
    for row in &toolbox_bnt_rows {
        let norm = normalize_outpoint_key(&row.outpoint);
        if !ledger.row_senders.contains_key(&norm) {
            if let Some(sender) = extract_row_sender_identity_key(
                None,
                Some(row.custom_instructions.as_str()),
                &summary.identity_key,
            ) {
                ledger.row_senders.insert(norm.clone(), sender);
            }
        }
        if !seen_outpoints.insert(norm) {
            continue;
        }
        hydrate_discovered_row_into_ledger(
            &mut ledger,
            &summary.identity_key,
            &row.outpoint,
            &row.txid,
            row.vout,
            1,
            &row.basket,
            None,
            Some(row.custom_instructions.as_str()),
            &row.tags,
            row.locking_script.as_deref(),
        );
    }

    ledger
}

pub(crate) fn update_ledger<F, R>(
    services: &AppServices,
    summary: &SessionSummary,
    f: F,
) -> Result<R, String>
where
    F: FnOnce(&mut BntLedger) -> Result<R, String>,
{
    let key = ledger_key(summary);
    let out = services.durable.update_json(&key, BntLedger::default, |ledger| {
        let res = f(ledger)?;
        // Reclaim dead multi-KB/MB script hex left on spent non-deploy rows (deploy scripts
        // remain intact for handle/model lookups).
        for row in &mut ledger.rows {
            if row.spent && row.form != "deploy" && !row.locking_script_hex.is_empty() {
                row.locking_script_hex.clear();
            }
        }
        Ok(res)
    })?;
    services.invalidate_bnt_ledger(&key);
    services.notify_snapshot_changed();
    Ok(out)
}

pub(crate) fn save_ledger(services: &AppServices, summary: &SessionSummary, ledger: &BntLedger) {
    let key = ledger_key(summary);
    if let Ok(raw) = serde_json::to_string(ledger) {
        if services.durable.try_set(&key, &raw, false).is_ok() {
            services.invalidate_bnt_ledger(&key);
            services.notify_snapshot_changed();
        }
    }
}

pub(crate) fn fresh_derivation(seed: &str) -> (String, String) {
    let h = sha256(format!("{seed}:{}", now_ms()).as_bytes());
    let prefix = BASE64.encode(&h[..16]);
    let suffix = BASE64.encode(&h[16..32]);
    (prefix, suffix)
}

pub(crate) fn derive_holder_pub(
    deriver: &KeyDeriver,
    mode: BntMode,
    prefix: &str,
    suffix: &str,
    recipient_hex: Option<&str>,
) -> Result<[u8; 33], BntRefusal> {
    let proto = if mode == BntMode::Open {
        "bnt holder"
    } else {
        "ipt holder"
    };
    let key_id = format!("{prefix} {suffix}");
    let cp = Counterparty::parse(recipient_hex, true);
    let for_self = recipient_hex.is_none();
    deriver
        .derive_public_key((2, proto), &key_id, cp, for_self)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Key derivation failed: {e}")))
}

pub(crate) fn derive_holder_privkey(
    deriver: &KeyDeriver,
    mode: BntMode,
    prefix: &str,
    suffix: &str,
) -> Result<handcash_primitives::keys::SecretKeyBytes, BntRefusal> {
    let proto = if mode == BntMode::Open {
        "bnt holder"
    } else {
        "ipt holder"
    };
    let key_id = format!("{prefix} {suffix}");
    deriver
        .derive_private_key((2, proto), &key_id, Counterparty::SelfParty)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Holder private key derivation failed: {e}")))
}

pub(crate) fn derive_holder_privkey_for_row(
    deriver: &KeyDeriver,
    mode: BntMode,
    row: &StoredBntRow,
    row_senders: &std::collections::HashMap<String, String>,
    own_ik: &str,
) -> Result<handcash_primitives::keys::SecretKeyBytes, BntRefusal> {
    if row.derivation_prefix.is_empty() || row.derivation_suffix.is_empty() {
        return Err(BntRefusal::new(
            "invalid-build",
            "Missing BNT holder key derivation metadata for input output.",
        ));
    }
    let proto = if mode == BntMode::Open {
        "bnt holder"
    } else {
        "ipt holder"
    };
    let key_id = format!("{} {}", row.derivation_prefix, row.derivation_suffix);
    let norm_op = normalize_outpoint_key(&row.outpoint);
    let sender = row_senders
        .get(&norm_op)
        .or_else(|| row_senders.get(&row.outpoint))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_compressed_pubkey_hex(s) && !s.eq_ignore_ascii_case(own_ik));
    let primary_cp = match sender.as_deref() {
        Some(s) => Counterparty::parse(Some(s), true),
        None => Counterparty::SelfParty,
    };
    let primary = deriver
        .derive_private_key((2, proto), &key_id, primary_cp)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Holder private key derivation failed: {e}")))?;

    let expected_holder = (!row.locking_script_hex.is_empty())
        .then(|| decode_hex(&row.locking_script_hex).ok())
        .flatten()
        .and_then(|bytes| parse_bnt_script_output(&bytes))
        .map(|p| match p {
            ParsedBntScript::Deploy { holder, .. }
            | ParsedBntScript::Held { holder, .. }
            | ParsedBntScript::Authority { holder, .. } => holder,
        });
    if let Some(expected) = expected_holder {
        if primary.public_key_compressed().ok() == Some(expected) {
            return Ok(primary);
        }
        if sender.is_some() {
            if let Ok(self_key) = deriver.derive_private_key((2, proto), &key_id, Counterparty::SelfParty) {
                if self_key.public_key_compressed().ok() == Some(expected) {
                    return Ok(self_key);
                }
            }
        }
        return Err(BntRefusal::new(
            "invalid-build",
            "Derived BNT holder key does not match input locking script.",
        ));
    }
    Ok(primary)
}

// ── Preflight checks (run BEFORE consent prompt) ───────────────────────────

pub fn preflight_mint_bnt(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(), BntRefusal> {
    plan_mint_bnt(services, summary, body).map(|_| ())
}

fn plan_mint_bnt(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(String, u64, StoredBntDeploy, StoredBntRow, Option<BntIssued>), BntRefusal> {
    let asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_bnt_asset_id(&asset_id) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "assetId is a 40-hex BNT asset id.",
        ));
    }
    let amount = parse_positive_u64(body.get("amount"), "amount")?;
    let ledger = load_effective_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
        .cloned()
        .ok_or_else(|| BntRefusal::new("not-held", "This wallet does not know that asset."))?;
    if !deploy.fields.auth {
        return Err(BntRefusal::new(
            "fixed-supply",
            "This asset has a fixed supply; nothing more can be minted.",
        ));
    }
    let authority = ledger
        .rows
        .iter()
        .find(|r| !r.spent && row_matches_deploy(r, &deploy) && r.authority)
        .cloned()
        .ok_or_else(|| {
            BntRefusal::new(
                "not-held",
                "This wallet does not hold the asset's mint authority.",
            )
        })?;
    let next_issued = if deploy.fields.max.is_some() || deploy.fields.size.is_some() {
        let cur = authority.issued.unwrap_or(BntIssued {
            units: deploy.supply,
            members: 0,
        });
        let units = cur.units.checked_add(amount).ok_or_else(|| {
            BntRefusal::new("over-cap", "Mint amount overflows 2^64-1.")
        })?;
        if let Some(max) = deploy.fields.max {
            if units > max {
                return Err(BntRefusal::new(
                    "over-cap",
                    format!(
                        "At most {} more can be minted; the cap is {max}.",
                        max.saturating_sub(cur.units)
                    ),
                ));
            }
        }
        Some(BntIssued {
            units,
            members: cur.members,
        })
    } else {
        None
    };
    Ok((asset_id, amount, deploy, authority, next_issued))
}

pub fn preflight_transfer_bnt(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(), BntRefusal> {
    plan_transfer_bnt(services, summary, body).map(|_| ())
}

fn plan_transfer_bnt(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<
    (
        String,
        String,
        u64,
        StoredBntDeploy,
        Vec<StoredBntRow>,
        std::collections::HashMap<String, String>,
    ),
    BntRefusal,
> {
    let asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_bnt_asset_id(&asset_id) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "assetId is a 40-hex BNT asset id.",
        ));
    }
    let recipient = body
        .get("recipient")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_compressed_pubkey_hex(&recipient) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "recipient is an identity key.",
        ));
    }
    let ledger = load_effective_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
        .cloned()
        .ok_or_else(|| BntRefusal::new("not-held", "This wallet does not know that asset."))?;
    if deploy.fields.mode == BntMode::Countersign || deploy.countersigned {
        return Err(BntRefusal::new(
            "unsupported-mode",
            "Countersigned IPT assets must be transferred via transferCountersignedAsset.",
        ));
    }
    let amount = match (deploy.fields.kind, body.get("amount")) {
        (BntKind::Item, None | Some(Value::Null)) => 1,
        (_, raw) => parse_positive_u64(raw, "amount")?,
    };
    if deploy.fields.kind == BntKind::Item && amount != 1 {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "An item moves whole: amount is 1.",
        ));
    }
    let mut held: Vec<StoredBntRow> = ledger
        .rows
        .iter()
        .filter(|r| {
            !r.spent
                && row_matches_deploy(r, &deploy)
                && r.form != "authority"
                && r.basket != "direct-offers"
                && r.amount > 0
        })
        .cloned()
        .collect();
    held.sort_by(|a, b| b.amount.cmp(&a.amount));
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
        return Err(BntRefusal::new(
            "insufficient",
            format!("This wallet holds less than {amount} of that asset."),
        ));
    }
    Ok((asset_id, recipient, amount, deploy, chosen, ledger.row_senders))
}

// ── Dispatch handlers ──────────────────────────────────────────────────────

const BNT_ISSUER_BASKET: &str = "bntissuer";
const IPT_ISSUER_BASKET: &str = "iptissuer";
const IPT_BEACON_BASKET: &str = "iptbeacon";

fn issuer_coin_basket(mode: BntMode) -> &'static str {
    if mode == BntMode::Countersign {
        IPT_ISSUER_BASKET
    } else {
        BNT_ISSUER_BASKET
    }
}

/// Locate or mint a 1-sat issuer P2PK coin (`<bnt_issuer_key_of(ik, mode)> OP_CHECKSIG`)
/// so every BNT/IPT deploy transaction is cryptographically signed by the issuer (`HC-S18-03`).
fn ensure_issuer_coin(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    mode: BntMode,
    origin: Option<String>,
) -> Result<(String, u32, u64, handcash_primitives::keys::SecretKeyBytes, Vec<u8>), String> {
    let issuer_priv = bnt_issuer_private_key(deriver, mode).map_err(|r| r.message)?;
    let issuer_pub = issuer_priv
        .public_key_compressed()
        .map_err(|e| format!("Issuer pubkey derivation failed: {e}"))?;
    let issuer_script = p2pk_lock(&issuer_pub);
    let basket = issuer_coin_basket(mode);
    let existing = services
        .engine
        .runtime_handle()
        .block_on(services.engine.list_utxos_by_basket(
            &summary.account_id,
            summary.generation,
            basket.to_string(),
        ))
        .unwrap_or_default();
    for (u, script_opt) in existing {
        if matches!(
            u.state,
            handcash_storage::UtxoState::Spendable | handcash_storage::UtxoState::UnconfirmedChange
        ) && u.satoshis >= 1
            && script_opt.as_deref() == Some(issuer_script.as_slice())
        {
            return Ok((u.txid, u.vout, u.satoshis, issuer_priv, issuer_script));
        }
    }
    let outputs = vec![handcash_engine::SendOutputSpec {
        locking_script: issuer_script.clone(),
        satoshis: 1,
    }];
    let new_outputs = vec![handcash_storage::NewOutputSpec {
        vout: 0,
        satoshis: 1,
        basket: basket.to_string(),
        is_change: false,
        derivation_json: Some(
            json!({
                "type": "bnt-issuer-coin",
                "mode": mode.as_str(),
                "publicKey": encode_hex(&issuer_pub),
            })
            .to_string(),
        ),
        script_bytes: Some(issuer_script.clone()),
    }];
    let funded = services
        .engine
        .runtime_handle()
        .block_on(services.create_brc100_action_with_outputs_async(
            outputs,
            new_outputs,
            format!("Prepare {} issuer coin", if mode == BntMode::Countersign { "IPT" } else { "BNT" }),
            origin,
            true,
            false,
            false,
        ))?;
    Ok((funded.txid, 0, 1, issuer_priv, issuer_script))
}

pub fn issue_bnt_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let validated = match validate_issue_bnt_args(body, &summary.identity_key) {
        Ok(v) => v,
        Err(refusal) => return refusal.to_reply(),
    };
    let payload = match encode_bnt_payload(&validated.fields) {
        Ok(p) => p,
        Err(refusal) => return refusal.to_reply(),
    };
    let (prefix, suffix) = fresh_derivation("bnt-issue");
    let holder_pub = match derive_holder_pub(deriver, validated.fields.mode, &prefix, &suffix, None) {
        Ok(p) => p,
        Err(refusal) => return refusal.to_reply(),
    };
    let deploy_script =
        match bnt_deploy_lock(validated.supply, &payload, &validated.fields, &holder_pub) {
            Ok(s) => s,
            Err(refusal) => return refusal.to_reply(),
        };

    let (issuer_txid, issuer_vout, issuer_sats, issuer_priv, issuer_script) =
        match ensure_issuer_coin(services, summary, deriver, validated.fields.mode, origin.clone()) {
            Ok(v) => v,
            Err(e) => {
                return BridgeReply {
                    status: 400,
                    body: json!({
                        "status": "error",
                        "code": "ACTION_FAILED",
                        "description": e,
                    })
                    .to_string(),
                }
            }
        };

    let label = match validated.fields.kind {
        BntKind::Item => validated
            .fields
            .name
            .clone()
            .unwrap_or_else(|| "item".into()),
        BntKind::Token => format!(
            "{} {}",
            validated.supply,
            validated.fields.sym.as_deref().unwrap_or("tokens")
        ),
    };
    let basket = bnt_basket(validated.fields.kind, validated.fields.mode);
    let issuer_basket = issuer_coin_basket(validated.fields.mode);

    let outputs = vec![
        handcash_engine::SendOutputSpec {
            locking_script: deploy_script.clone(),
            satoshis: 1,
        },
        handcash_engine::SendOutputSpec {
            locking_script: issuer_script.clone(),
            satoshis: 1,
        },
    ];
    let deploy_desc = format!(
        "{} {} deploy",
        if validated.fields.mode == BntMode::Countersign { "IPT" } else { "BNT" },
        validated.fields.kind.as_str()
    );
    let extra_new_outputs = vec![
        handcash_storage::NewOutputSpec {
            vout: 0,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                None,
                &validated.fields,
                "deploy",
                validated.supply,
                &prefix,
                &suffix,
                &summary.identity_key,
                &deploy_desc,
            )),
            script_bytes: Some(deploy_script.clone()),
        },
        handcash_storage::NewOutputSpec {
            vout: 1,
            satoshis: 1,
            basket: issuer_basket.to_string(),
            is_change: false,
            derivation_json: Some(
                json!({
                    "type": "bnt-issuer-coin",
                    "mode": validated.fields.mode.as_str(),
                })
                .to_string(),
            ),
            script_bytes: Some(issuer_script.clone()),
        },
    ];
    // Spend the issuer coin signed ALL|FORKID (`HC-S18-03`) so the deploy satisfies BRC-255 §3.
    let sent = match services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs: vec![handcash_engine::CustomTxInput {
                        txid: issuer_txid.clone(),
                        vout: issuer_vout,
                        satoshis: issuer_sats,
                        auth: handcash_engine::CustomInputAuth::ChecksigAllForkid(issuer_priv),
                        source_beef: None,
                    }],
                    outputs,
                    new_outputs: extra_new_outputs,
                    description: format!(
                        "Issue {label} ({})",
                        if validated.fields.mode == BntMode::Countersign { "IPT" } else { "BNT" }
                    ),
                    tx_type: "issue-bnt".to_string(),
                    app_origin: origin.clone(),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    }) {
        Ok(res) => res,
        Err(e) => {
            return BridgeReply {
                status: 400,
                body: json!({
                    "status": "error",
                    "code": "ACTION_FAILED",
                    "description": e,
                })
                .to_string(),
            }
        }
    };

    let asset_id = match bnt_asset_id(&sent.txid, 0) {
        Ok(id) => id,
        Err(refusal) => return refusal.to_reply(),
    };
    // Stamp the finalized assetId into the stored SQLite UTXO derivation_json so listOutputs/activity see it.
    let _ = services
        .engine
        .runtime_handle()
        .block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{}.0", sent.txid),
                txid: sent.txid.clone(),
                vout: 0,
                satoshis: 1,
                basket: basket.to_string(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    Some(&asset_id),
                    &validated.fields,
                    "deploy",
                    validated.supply,
                    &prefix,
                    &suffix,
                    &summary.identity_key,
                    &deploy_desc,
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(deploy_script.clone()),
        ));
    let initial_issued = if validated.fields.auth
        && (validated.fields.max.is_some() || validated.fields.size.is_some())
    {
        Some(BntIssued {
            units: validated.supply,
            members: 0,
        })
    } else {
        None
    };

    if let Err(err) = update_ledger(services, summary, |ledger| {
        ledger.deploys.push(StoredBntDeploy {
            asset_id: asset_id.clone(),
            txid: sent.txid.clone(),
            vout: 0,
            fields: validated.fields.clone(),
            supply: validated.supply,
            created_at_ms: now_ms(),
            countersigned: validated.fields.mode == BntMode::Countersign,
            phase: if validated.fields.mode == BntMode::Countersign {
                Some("active".to_string())
            } else {
                None
            },
            release_custody: if validated.fields.mode == BntMode::Countersign {
                Some("issuer-only".to_string())
            } else {
                None
            },
        });
        ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.0", sent.txid),
            txid: sent.txid.clone(),
            vout: 0,
            satoshis: 1,
            asset_id: asset_id.clone(),
            basket: basket.to_string(),
            form: "deploy".to_string(),
            amount: validated.supply,
            authority: validated.fields.auth,
            issued: initial_issued,
            locking_script_hex: encode_hex(&deploy_script),
            derivation_prefix: prefix,
            derivation_suffix: suffix,
            spent: false,
        });
        Ok(())
    }) {
        return BridgeReply {
            status: 500,
            body: json!({ "code": "STORAGE_ERROR", "description": err }).to_string(),
        };
    }

    let item_method = if validated.fields.kind == BntKind::Item {
        "mint-collectable"
    } else {
        "mint-token"
    };
    let mut item_payload = json!({
        "name": validated.fields.sym.as_deref().or(validated.fields.name.as_deref()).unwrap_or("Token"),
        "origin": asset_id,
        "outpoint": format!("{}.0", sent.txid),
        "tokenId": if validated.fields.kind == BntKind::Token { Value::String(asset_id.clone()) } else { Value::Null },
        "isToken": validated.fields.kind == BntKind::Token,
        "amt": validated.supply.to_string(),
        "dec": validated.fields.dec.unwrap_or(0),
    });
    if let Some(ref sym) = validated.fields.sym {
        item_payload["symbol"] = Value::String(sym.clone());
    }
    if let Some(icon_url) = bnt_activity_image_url(&validated.fields) {
        item_payload["imageUrl"] = Value::String(icon_url.clone());
        item_payload["icon"] = Value::String(icon_url);
    }
    services.record_app_activity(
        summary,
        json!({
            "id": format!("bnt-issue:{}", sent.txid),
            "kind": "earned",
            "method": item_method,
            "origin": origin,
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "description": format!("Issued {label}"),
            "at": now_ms(),
            "item": item_payload,
        }),
    );

    BridgeReply {
        status: 200,
        body: json!({
            "assetId": asset_id,
            "txid": sent.txid,
            "kind": validated.fields.kind.as_str(),
            "supply": validated.supply.to_string(),
            "basket": basket,
        })
        .to_string(),
    }
}

/// Decode a bundled BNT deploy ancestor from an internalized AtomicBEEF and persist
/// both the `StoredBntDeploy` metadata (icon, GLB model, name, issuer, collection) and
/// the `StoredBntRow` into the durable BNT ledger so UI snapshots render internalized
/// `bntnft` / `bntft` assets identically to self-minted ones.
pub(crate) fn persist_internalized_bnt_output(
    services: &AppServices,
    summary: &SessionSummary,
    beef: &handcash_bitcoin::beef::Beef,
    txid: &str,
    vout: u32,
    tx_out: &handcash_bitcoin::tx::TxOutput,
    basket: &str,
    custom_instructions: Option<&str>,
    tags: &[String],
    description: &str,
    origin: Option<&str>,
) -> bool {
    if basket != "bntnft" && basket != "bntft" {
        return false;
    }
    let Some(parsed) = parse_bnt_script_output(&tx_out.locking_script) else {
        return false;
    };

    let ci_json: Option<Value> = custom_instructions
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok());

    let parse_deploy_outpoint = |raw: &str| -> Option<(String, u32)> {
        let norm = raw.trim().to_ascii_lowercase().replace('.', "_");
        let (dtx, dv_str) = norm.split_once('_')?;
        if dtx.len() != 64 || !dtx.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let dv: u32 = dv_str.parse().ok()?;
        if dv > u8::MAX as u32 {
            return None;
        }
        Some((dtx.to_string(), dv))
    };

    let ci_deploy = ci_json
        .as_ref()
        .and_then(|v| v.get("deploy"))
        .and_then(Value::as_str)
        .and_then(parse_deploy_outpoint)
        .or_else(|| {
            tags.iter().find_map(|t| {
                t.strip_prefix("deploy:").and_then(parse_deploy_outpoint)
            })
        });

    let (form, amount, authority, issued, asset_id, deploy_txid, deploy_vout, deploy_fields, deploy_supply) =
        match parsed {
            ParsedBntScript::Deploy {
                supply,
                fields,
                ..
            } => {
                let aid = match bnt_asset_id(txid, vout as u8) {
                    Ok(a) => a,
                    Err(_) => return false,
                };
                let auth = fields.auth;
                (
                    "deploy".to_string(),
                    supply,
                    auth,
                    None,
                    aid,
                    txid.to_ascii_lowercase(),
                    vout,
                    fields,
                    supply,
                )
            }
            ParsedBntScript::Held {
                asset_id: script_asset_id,
                amount,
                ..
            } => {
                let Some((dtxid, dvout)) = ci_deploy else {
                    return false;
                };
                let Some(deploy_tx) = beef.find_tx(&dtxid) else {
                    return false;
                };
                let Some(deploy_out) = deploy_tx.outputs.get(dvout as usize) else {
                    return false;
                };
                let Some(ParsedBntScript::Deploy {
                    supply,
                    fields,
                    ..
                }) = parse_bnt_script_output(&deploy_out.locking_script)
                else {
                    return false;
                };
                let aid = bnt_asset_id(&dtxid, dvout as u8).unwrap_or(script_asset_id);
                (
                    "held".to_string(),
                    amount,
                    false,
                    None,
                    aid,
                    dtxid,
                    dvout,
                    fields,
                    supply,
                )
            }
            ParsedBntScript::Authority {
                asset_id: script_asset_id,
                issued,
                ..
            } => {
                let Some((dtxid, dvout)) = ci_deploy else {
                    return false;
                };
                let Some(deploy_tx) = beef.find_tx(&dtxid) else {
                    return false;
                };
                let Some(deploy_out) = deploy_tx.outputs.get(dvout as usize) else {
                    return false;
                };
                let Some(ParsedBntScript::Deploy {
                    supply,
                    fields,
                    ..
                }) = parse_bnt_script_output(&deploy_out.locking_script)
                else {
                    return false;
                };
                let aid = bnt_asset_id(&dtxid, dvout as u8).unwrap_or(script_asset_id);
                (
                    "authority".to_string(),
                    0,
                    true,
                    issued,
                    aid,
                    dtxid,
                    dvout,
                    fields,
                    supply,
                )
            }
        };

    let deriv_prefix = ci_json
        .as_ref()
        .and_then(|v| v.get("derivationPrefix"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let deriv_suffix = ci_json
        .as_ref()
        .and_then(|v| v.get("derivationSuffix"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let sender_ik = ci_json
        .as_ref()
        .and_then(|v| v.get("senderIdentityKey"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_compressed_pubkey_hex(s) && !s.eq_ignore_ascii_case(&summary.identity_key));
    let outpoint = format!("{txid}.{vout}");
    let row_basket = bnt_basket(deploy_fields.kind, deploy_fields.mode).to_string();
    let verified_delegations: Vec<(String, String)> = ci_json
        .as_ref()
        .and_then(|v| v.get("serverCertificate"))
        .and_then(|raw_cert| {
            let root = raw_cert
                .get("certifier")
                .and_then(Value::as_str)
                .and_then(handcash_bitcoin::issuer::normalize_issuer_identity_key)?;
            let pairs: Vec<(String, String)> = deploy_fields
                .iss
                .iter()
                .filter_map(|raw_iss| {
                    let dev = handcash_bitcoin::issuer::normalize_issuer_identity_key(raw_iss)?;
                    if dev == root {
                        return None;
                    }
                    if handcash_bitcoin::issuer::verify_server_certificate_delegation(
                        raw_cert, &dev, &root,
                    ) {
                        Some((dev, root.clone()))
                    } else {
                        None
                    }
                })
                .collect();
            Some(pairs)
        })
        .unwrap_or_default();

    if update_ledger(services, summary, |ledger| {
        for (dev, root) in &verified_delegations {
            ledger.delegated_issuers.insert(dev.clone(), root.clone());
        }
        if !ledger
            .deploys
            .iter()
            .any(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
        {
            ledger.deploys.push(StoredBntDeploy {
                asset_id: asset_id.clone(),
                txid: deploy_txid.clone(),
                vout: deploy_vout,
                fields: deploy_fields.clone(),
                supply: deploy_supply,
                created_at_ms: now_ms(),
                countersigned: deploy_fields.mode == BntMode::Countersign,
                phase: if deploy_fields.mode == BntMode::Countersign {
                    Some("active".to_string())
                } else {
                    None
                },
                release_custody: if deploy_fields.mode == BntMode::Countersign {
                    Some("issuer-only".to_string())
                } else {
                    None
                },
            });
        }
        if let Some(existing) = ledger
            .rows
            .iter_mut()
            .find(|r| r.outpoint.eq_ignore_ascii_case(&outpoint))
        {
            existing.asset_id = asset_id.clone();
            existing.basket = row_basket.clone();
            existing.form = form.clone();
            existing.amount = amount;
            existing.authority = authority;
            existing.issued = issued;
            existing.locking_script_hex = encode_hex(&tx_out.locking_script);
            if !deriv_prefix.is_empty() {
                existing.derivation_prefix = deriv_prefix.clone();
            }
            if !deriv_suffix.is_empty() {
                existing.derivation_suffix = deriv_suffix.clone();
            }
        } else {
            ledger.rows.push(StoredBntRow {
                outpoint: outpoint.clone(),
                txid: txid.to_string(),
                vout,
                satoshis: tx_out.satoshis,
                asset_id: asset_id.clone(),
                basket: row_basket.clone(),
                form: form.clone(),
                amount,
                authority,
                issued,
                locking_script_hex: encode_hex(&tx_out.locking_script),
                derivation_prefix: deriv_prefix.clone(),
                derivation_suffix: deriv_suffix.clone(),
                spent: false,
            });
        }
        if let Some(ref sender) = sender_ik {
            ledger
                .row_senders
                .insert(normalize_outpoint_key(&outpoint), sender.clone());
        }
        Ok(())
    })
    .is_err()
    {
        return false;
    }

    let item_method = if deploy_fields.kind == BntKind::Item {
        "receive-collectable"
    } else {
        "receive-token"
    };
    let mut item_payload = json!({
        "name": deploy_fields.name.as_deref().or(deploy_fields.sym.as_deref()).unwrap_or("Token"),
        "origin": asset_id,
        "outpoint": outpoint,
        "tokenId": if deploy_fields.kind == BntKind::Token { Value::String(asset_id.clone()) } else { Value::Null },
        "isToken": deploy_fields.kind == BntKind::Token,
        "amt": amount.to_string(),
        "dec": deploy_fields.dec.unwrap_or(0),
    });
    if let Some(ref sym) = deploy_fields.sym {
        item_payload["symbol"] = Value::String(sym.clone());
    }
    if let Some(icon_url) = bnt_activity_image_url(&deploy_fields) {
        item_payload["imageUrl"] = Value::String(icon_url.clone());
        item_payload["icon"] = Value::String(icon_url);
    }
    services.record_app_activity(
        summary,
        json!({
            "id": format!("internalize-bnt:{txid}:{vout}"),
            "kind": "earned",
            "method": item_method,
            "origin": origin,
            "txid": txid,
            "sats": 0,
            "status": "complete",
            "description": description,
            "at": now_ms(),
            "item": item_payload,
        }),
    );
    true
}

pub fn mint_bnt_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let (asset_id, amount, deploy, authority, next_issued) =
        match plan_mint_bnt(services, summary, body) {
            Ok(v) => v,
            Err(refusal) => return refusal.to_reply(),
        };
    let (prefix_m, suffix_m) = fresh_derivation("bnt-mint-held");
    let (prefix_a, suffix_a) = fresh_derivation("bnt-mint-auth");
    let holder_m = match derive_holder_pub(deriver, deploy.fields.mode, &prefix_m, &suffix_m, None) {
        Ok(p) => p,
        Err(refusal) => return refusal.to_reply(),
    };
    let holder_a = match derive_holder_pub(deriver, deploy.fields.mode, &prefix_a, &suffix_a, None) {
        Ok(p) => p,
        Err(refusal) => return refusal.to_reply(),
    };
    let held_script = match bnt_held_lock(&asset_id, amount, &deploy.fields, &holder_m) {
        Ok(s) => s,
        Err(refusal) => return refusal.to_reply(),
    };
    let auth_script = match bnt_authority_lock(&asset_id, next_issued, &deploy.fields, &holder_a) {
        Ok(s) => s,
        Err(refusal) => return refusal.to_reply(),
    };

    let label = format!(
        "{amount} {}",
        deploy.fields.sym.as_deref().unwrap_or("tokens")
    );
    let mut outputs = vec![
        handcash_engine::SendOutputSpec {
            locking_script: held_script.clone(),
            satoshis: 1,
        },
        handcash_engine::SendOutputSpec {
            locking_script: auth_script.clone(),
            satoshis: 1,
        },
    ];
    let basket = bnt_basket(deploy.fields.kind, deploy.fields.mode);
    let mut extra_new_outputs = vec![
        handcash_storage::NewOutputSpec {
            vout: 0,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(&asset_id),
                &deploy.fields,
                "held",
                amount,
                &prefix_m,
                &suffix_m,
                &summary.identity_key,
                "BNT minted units",
            )),
            script_bytes: Some(held_script.clone()),
        },
        handcash_storage::NewOutputSpec {
            vout: 1,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(&asset_id),
                &deploy.fields,
                "authority",
                0,
                &prefix_a,
                &suffix_a,
                &summary.identity_key,
                "BNT authority",
            )),
            script_bytes: Some(auth_script.clone()),
        },
    ];
    // When spending a deploy UTXO that carries both initial supply and mint authority,
    // carry its existing units forward so BRC-255 §4 conservation (`outs - ins == amount`) holds.
    let carry_info = if authority.amount > 0 {
        let (prefix_c, suffix_c) = fresh_derivation("bnt-mint-carry");
        let holder_c = match derive_holder_pub(deriver, deploy.fields.mode, &prefix_c, &suffix_c, None) {
            Ok(p) => p,
            Err(refusal) => return refusal.to_reply(),
        };
        let carry_script = match bnt_held_lock(&asset_id, authority.amount, &deploy.fields, &holder_c) {
            Ok(s) => s,
            Err(refusal) => return refusal.to_reply(),
        };
        outputs.push(handcash_engine::SendOutputSpec {
            locking_script: carry_script.clone(),
            satoshis: 1,
        });
        extra_new_outputs.push(handcash_storage::NewOutputSpec {
            vout: 2,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(&asset_id),
                &deploy.fields,
                "held",
                authority.amount,
                &prefix_c,
                &suffix_c,
                &summary.identity_key,
                "BNT carried deploy units",
            )),
            script_bytes: Some(carry_script.clone()),
        });
        Some((authority.amount, carry_script, prefix_c, suffix_c))
    } else {
        None
    };
    // Spend the real authority UTXO via `execute_custom_inputs_tx` (`HC-S18-01`, `HC-S18-05`)
    // instead of funding purely from BSV change.
    let ledger_snap = load_effective_ledger(services, summary);
    let auth_holder_key = match derive_holder_privkey_for_row(
        deriver,
        deploy.fields.mode,
        &authority,
        &ledger_snap.row_senders,
        &summary.identity_key,
    ) {
        Ok(k) => k,
        Err(refusal) => return refusal.to_reply(),
    };
    let auth_input_auth = if deploy.fields.mode == BntMode::Countersign {
        let issuer_priv = match bnt_issuer_private_key(deriver, BntMode::Countersign) {
            Ok(k) => k,
            Err(refusal) => return refusal.to_reply(),
        };
        let is_multisig = deploy.fields.iss.len() > 1 || deploy.fields.m > 1;
        handcash_engine::CustomInputAuth::CountersignedIpt {
            holder_key: auth_holder_key,
            issuer_keys: vec![issuer_priv],
            is_multisig,
        }
    } else {
        handcash_engine::CustomInputAuth::ChecksigAllForkid(auth_holder_key)
    };
    let sent = match services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs: vec![handcash_engine::CustomTxInput {
                        txid: authority.txid.clone(),
                        vout: authority.vout,
                        satoshis: authority.satoshis.max(1),
                        auth: auth_input_auth,
                        source_beef: None,
                    }],
                    outputs,
                    new_outputs: extra_new_outputs,
                    description: format!("Mint {label} (BNT)"),
                    tx_type: "mint-bnt".to_string(),
                    app_origin: origin.clone(),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    }) {
        Ok(res) => res,
        Err(e) => {
            return BridgeReply {
                status: 400,
                body: json!({
                    "status": "error",
                    "code": "ACTION_FAILED",
                    "description": e,
                })
                .to_string(),
            }
        }
    };

    // Explicitly mark the spent authority UTXO as Spent in SQLite (`HC-S18-05`).
    let _ = services
        .engine
        .runtime_handle()
        .block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: authority.outpoint.clone(),
                txid: authority.txid.clone(),
                vout: authority.vout,
                satoshis: authority.satoshis.max(1),
                basket: authority.basket.clone(),
                state: handcash_storage::UtxoState::Spent,
                is_change: false,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: Some(sent.txid.clone()),
            },
            None,
        ));

    if let Err(err) = update_ledger(services, summary, |ledger| {
        if !ledger
            .deploys
            .iter()
            .any(|d| deploy_matches_asset_id(d, &deploy.asset_id))
        {
            ledger.deploys.push(deploy.clone());
        }
        let auth_norm = normalize_outpoint_key(&authority.outpoint);
        let mut found_auth = false;
        for row in &mut ledger.rows {
            if normalize_outpoint_key(&row.outpoint) == auth_norm {
                row.authority = false;
                row.spent = true;
                if row.form != "deploy" {
                    row.locking_script_hex.clear();
                }
                found_auth = true;
            }
        }
        if !found_auth {
            let mut spent_auth = authority.clone();
            spent_auth.authority = false;
            spent_auth.spent = true;
            if spent_auth.form != "deploy" {
                spent_auth.locking_script_hex.clear();
            }
            ledger.rows.push(spent_auth);
        }
        ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.0", sent.txid),
            txid: sent.txid.clone(),
            vout: 0,
            satoshis: 1,
            asset_id: asset_id.clone(),
            basket: basket.to_string(),
            form: "held".to_string(),
            amount,
            authority: false,
            issued: None,
            locking_script_hex: encode_hex(&held_script),
            derivation_prefix: prefix_m,
            derivation_suffix: suffix_m,
            spent: false,
        });
        ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.1", sent.txid),
            txid: sent.txid.clone(),
            vout: 1,
            satoshis: 1,
            asset_id: asset_id.clone(),
            basket: basket.to_string(),
            form: "authority".to_string(),
            amount: 0,
            authority: true,
            issued: next_issued,
            locking_script_hex: encode_hex(&auth_script),
            derivation_prefix: prefix_a,
            derivation_suffix: suffix_a,
            spent: false,
        });
        if let Some((carry_amt, carry_script, prefix_c, suffix_c)) = carry_info {
            ledger.rows.push(StoredBntRow {
                outpoint: format!("{}.2", sent.txid),
                txid: sent.txid.clone(),
                vout: 2,
                satoshis: 1,
                asset_id: asset_id.clone(),
                basket: basket.to_string(),
                form: "held".to_string(),
                amount: carry_amt,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&carry_script),
                derivation_prefix: prefix_c,
                derivation_suffix: suffix_c,
                spent: false,
            });
        }
        Ok(())
    }) {
        return BridgeReply {
            status: 500,
            body: json!({ "code": "STORAGE_ERROR", "description": err }).to_string(),
        };
    }

    let mut mint_item_payload = json!({
        "name": deploy.fields.sym.as_deref().unwrap_or("Token"),
        "symbol": deploy.fields.sym.as_deref().unwrap_or("Token"),
        "origin": asset_id,
        "outpoint": format!("{}.0", sent.txid),
        "tokenId": asset_id,
        "isToken": true,
        "amt": amount.to_string(),
        "dec": deploy.fields.dec.unwrap_or(0),
    });
    if let Some(icon_url) = bnt_activity_image_url(&deploy.fields) {
        mint_item_payload["imageUrl"] = Value::String(icon_url.clone());
        mint_item_payload["icon"] = Value::String(icon_url);
    }
    services.record_app_activity(
        summary,
        json!({
            "id": format!("bnt-mint:{}", sent.txid),
            "kind": "earned",
            "method": "mint-token",
            "origin": origin,
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "description": format!("Minted {label}"),
            "at": now_ms(),
            "item": mint_item_payload,
        }),
    );

    let mut resp = json!({
        "assetId": asset_id,
        "txid": sent.txid,
        "amount": amount.to_string(),
    });
    if let Some(iss) = next_issued {
        resp["issued"] = json!({
            "units": iss.units.to_string(),
            "members": iss.members.to_string(),
        });
    }
    BridgeReply {
        status: 200,
        body: resp.to_string(),
    }
}

/// True when `parent_txid` (or an unconfirmed descendant) has a wallet-owned `bntnft` or `bntft`
/// output that can anchor a lossless BNT self-transfer CPFP.
pub fn has_bnt_cpfp_candidate(
    services: &AppServices,
    summary: &SessionSummary,
    parent_txid: &str,
) -> bool {
    services
        .engine
        .list_cpfp_bnt_candidates_for_tx(&summary.account_id, summary.generation, parent_txid)
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

/// Accelerate an unconfirmed insufficient-fee BNT (`bntnft` / `bntft`) transaction that has no
/// `default`-basket change output by performing a lossless self-transfer of the BNT output
/// funded by the wallet's BSV UTXOs at a CPFP package fee rate.
pub fn cpfp_self_transfer_bnt_for_tx(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    parent_txid: &str,
    target_sat_per_kb: u64,
) -> Result<Option<handcash_engine::CpfpResult>, String> {
    let needle = parent_txid.trim().to_ascii_lowercase();
    if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let candidates = services
        .engine
        .list_cpfp_bnt_candidates_for_tx(&summary.account_id, summary.generation, &needle)
        .map_err(|e| e.to_string())?;
    let Some(anchor_utxo) = candidates.into_iter().next() else {
        return Ok(None);
    };

    if anchor_utxo.state == handcash_storage::UtxoState::Quarantined {
        let thawed = services
            .engine
            .thaw_quarantined_utxo_for_cpfp(
                &summary.account_id,
                summary.generation,
                &anchor_utxo.outpoint,
            )
            .map_err(|e| e.to_string())?;
        if !thawed {
            return Ok(Some(handcash_engine::CpfpResult::Unavailable {
                parent_txid: needle,
                reason: "The BNT output on this transaction is quarantined and cannot be spent for CPFP.".into(),
            }));
        }
    }

    let ledger = load_effective_ledger(services, summary);
    let Some(row) = ledger
        .rows
        .iter()
        .find(|r| {
            !r.spent
                && r.outpoint.eq_ignore_ascii_case(&anchor_utxo.outpoint)
                && r.form != "authority"
                && r.amount > 0
        })
        .cloned()
    else {
        return Ok(Some(handcash_engine::CpfpResult::Unavailable {
            parent_txid: needle,
            reason: "The BNT output on this transaction is missing its token metadata and cannot be self-transferred for CPFP.".into(),
        }));
    };
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| row_matches_deploy(&row, d))
        .cloned()
    else {
        return Ok(Some(handcash_engine::CpfpResult::Unavailable {
            parent_txid: needle,
            reason: "Token deploy metadata for this BNT output is not available locally for CPFP.".into(),
        }));
    };
    if deploy.fields.mode == BntMode::Countersign || deploy.countersigned {
        return Ok(Some(handcash_engine::CpfpResult::Unavailable {
            parent_txid: needle,
            reason: "Countersigned IPT outputs require issuer countersigning and cannot be self-transferred for CPFP.".into(),
        }));
    }

    let (parent_bytes, parent_fee_sats, child_sat_per_kb) = services
        .engine
        .estimate_cpfp_package_and_rate(
            &summary.account_id,
            summary.generation,
            &needle,
            &anchor_utxo.txid,
            target_sat_per_kb,
        )
        .map_err(|e| e.to_string())?;

    let asset_id = deploy.asset_id.clone();
    let amount = row.amount;
    let (prefix_p, suffix_p) = fresh_derivation("bnt-cpfp");
    let pay_holder = derive_holder_pub(deriver, deploy.fields.mode, &prefix_p, &suffix_p, None)
        .map_err(|r| r.message)?;
    let pay_script = bnt_held_lock(&asset_id, amount, &deploy.fields, &pay_holder)
        .map_err(|r| r.message)?;
    let holder_key = derive_holder_privkey_for_row(
        deriver,
        deploy.fields.mode,
        &row,
        &ledger.row_senders,
        &summary.identity_key,
    )
    .map_err(|r| r.message)?;

    let basket = bnt_basket(deploy.fields.kind, deploy.fields.mode);
    let outputs = vec![handcash_engine::SendOutputSpec {
        locking_script: pay_script.clone(),
        satoshis: 1,
    }];
    let new_outputs = vec![handcash_storage::NewOutputSpec {
        vout: 0,
        satoshis: 1,
        basket: basket.to_string(),
        is_change: false,
        derivation_json: Some(bnt_utxo_derivation_json(
            Some(&asset_id),
            &deploy.fields,
            "held",
            amount,
            &prefix_p,
            &suffix_p,
            &summary.identity_key,
            "BNT CPFP self-transfer",
        )),
        script_bytes: Some(pay_script.clone()),
    }];
    let custom_inputs = vec![handcash_engine::CustomTxInput {
        txid: row.txid.clone(),
        vout: row.vout,
        satoshis: row.satoshis.max(1),
        auth: handcash_engine::CustomInputAuth::ChecksigAllForkid(holder_key),
        source_beef: None,
    }];

    let sent = services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs,
                    outputs,
                    new_outputs,
                    description: format!("CPFP fee bump for {}…", &needle[..12]),
                    tx_type: "cpfp".to_string(),
                    app_origin: Some("wallet".to_string()),
                    sat_per_kb: child_sat_per_kb,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    })?;

    let _ = services
        .engine
        .runtime_handle()
        .block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: row.outpoint.clone(),
                txid: row.txid.clone(),
                vout: row.vout,
                satoshis: 1,
                basket: row.basket.clone(),
                state: handcash_storage::UtxoState::Spent,
                is_change: false,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: Some(sent.txid.clone()),
            },
            None,
        ));

    let _ = update_ledger(services, summary, |l| {
        upsert_deploy_and_mark_spent(l, &deploy, std::slice::from_ref(&row));
        l.rows.push(StoredBntRow {
            outpoint: format!("{}.0", sent.txid),
            txid: sent.txid.clone(),
            vout: 0,
            satoshis: 1,
            asset_id: asset_id.clone(),
            basket: basket.to_string(),
            form: "held".to_string(),
            amount,
            authority: false,
            issued: None,
            locking_script_hex: encode_hex(&pay_script),
            derivation_prefix: prefix_p.clone(),
            derivation_suffix: suffix_p.clone(),
            spent: false,
        });
        Ok(())
    });

    let child_bytes = (sent.fee_sats.saturating_mul(1_000) / child_sat_per_kb.max(1)).max(250);
    let package_bytes = parent_bytes.saturating_add(child_bytes).max(1);
    let package_fee = parent_fee_sats.saturating_add(sent.fee_sats);
    let package_sat_per_kb = package_fee.saturating_mul(1_000) / package_bytes;

    Ok(Some(handcash_engine::CpfpResult::Broadcasted {
        parent_txid: needle,
        child_txid: sent.txid,
        child_fee_sats: sent.fee_sats,
        package_sat_per_kb,
        delivery: sent.delivery_state,
    }))
}

pub fn transfer_bnt_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let (asset_id, recipient, amount, deploy, chosen, row_senders) =
        match plan_transfer_bnt(services, summary, body) {
            Ok(v) => v,
            Err(refusal) => return refusal.to_reply(),
        };
    let total: u64 = chosen.iter().map(|r| r.amount).sum();
    let to_self = recipient.eq_ignore_ascii_case(&summary.identity_key);
    let (prefix_p, suffix_p) = fresh_derivation("bnt-pay");
    let pay_holder = match derive_holder_pub(
        deriver,
        deploy.fields.mode,
        &prefix_p,
        &suffix_p,
        if to_self { None } else { Some(recipient.as_str()) },
    ) {
        Ok(p) => p,
        Err(refusal) => return refusal.to_reply(),
    };
    let pay_script = match bnt_held_lock(&asset_id, amount, &deploy.fields, &pay_holder) {
        Ok(s) => s,
        Err(refusal) => return refusal.to_reply(),
    };

    let mut outputs = vec![handcash_engine::SendOutputSpec {
        locking_script: pay_script.clone(),
        satoshis: 1,
    }];
    let change_info = if total > amount {
        let (prefix_c, suffix_c) = fresh_derivation("bnt-change");
        let change_holder =
            match derive_holder_pub(deriver, deploy.fields.mode, &prefix_c, &suffix_c, None) {
                Ok(p) => p,
                Err(refusal) => return refusal.to_reply(),
            };
        let change_script =
            match bnt_held_lock(&asset_id, total - amount, &deploy.fields, &change_holder) {
                Ok(s) => s,
                Err(refusal) => return refusal.to_reply(),
            };
        outputs.push(handcash_engine::SendOutputSpec {
            locking_script: change_script.clone(),
            satoshis: 1,
        });
        Some((total - amount, change_script, prefix_c, suffix_c))
    } else {
        None
    };

    let label = match deploy.fields.kind {
        BntKind::Item => deploy
            .fields
            .name
            .clone()
            .unwrap_or_else(|| "item".into()),
        BntKind::Token => format!(
            "{amount} {}",
            deploy.fields.sym.as_deref().unwrap_or("tokens")
        ),
    };
    let basket = bnt_basket(deploy.fields.kind, deploy.fields.mode);
    let mut extra_new_outputs = Vec::new();
    if to_self {
        extra_new_outputs.push(handcash_storage::NewOutputSpec {
            vout: 0,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(&asset_id),
                &deploy.fields,
                "held",
                amount,
                &prefix_p,
                &suffix_p,
                &summary.identity_key,
                "BNT units",
            )),
            script_bytes: Some(pay_script.clone()),
        });
    }
    if let Some((change_amt, ref change_script, ref prefix_c, ref suffix_c)) = change_info {
        extra_new_outputs.push(handcash_storage::NewOutputSpec {
            vout: 1,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(&asset_id),
                &deploy.fields,
                "held",
                change_amt,
                prefix_c,
                suffix_c,
                &summary.identity_key,
                "BNT change",
            )),
            script_bytes: Some(change_script.clone()),
        });
    }
    let mut custom_inputs: Vec<handcash_engine::CustomTxInput> = Vec::with_capacity(chosen.len());
    for row in &chosen {
        let holder_key = match derive_holder_privkey_for_row(
            deriver,
            deploy.fields.mode,
            row,
            &row_senders,
            &summary.identity_key,
        ) {
            Ok(k) => k,
            Err(refusal) => return refusal.to_reply(),
        };
        custom_inputs.push(handcash_engine::CustomTxInput {
            txid: row.txid.clone(),
            vout: row.vout,
            satoshis: row.satoshis.max(1),
            auth: handcash_engine::CustomInputAuth::ChecksigAllForkid(holder_key),
            source_beef: None,
        });
    }
    let is_burn = recipient.eq_ignore_ascii_case(BNT_BURN_HOLDER);
    let sent = match services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs,
                    outputs,
                    new_outputs: extra_new_outputs,
                    description: if is_burn {
                        format!("Burn {label} (BNT)")
                    } else {
                        format!("Send {label} (BNT)")
                    },
                    tx_type: "transfer-bnt".to_string(),
                    app_origin: origin.clone(),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    }) {
        Ok(res) => res,
        Err(e) => {
            return BridgeReply {
                status: 400,
                body: json!({
                    "status": "error",
                    "code": "ACTION_FAILED",
                    "description": e,
                })
                .to_string(),
            }
        }
    };

    for spent_row in &chosen {
        let _ = services
            .engine
            .runtime_handle()
            .block_on(services.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                handcash_storage::UtxoRecord {
                    outpoint: spent_row.outpoint.clone(),
                    txid: spent_row.txid.clone(),
                    vout: spent_row.vout,
                    satoshis: 1,
                    basket: spent_row.basket.clone(),
                    state: handcash_storage::UtxoState::Spent,
                    is_change: false,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: Some(sent.txid.clone()),
                },
                None,
            ));
    }
    if let Err(err) = update_ledger(services, summary, |ledger| {
        upsert_deploy_and_mark_spent(ledger, &deploy, &chosen);
        if to_self {
            ledger.rows.push(StoredBntRow {
                outpoint: format!("{}.0", sent.txid),
                txid: sent.txid.clone(),
                vout: 0,
                satoshis: 1,
                asset_id: asset_id.clone(),
                basket: basket.to_string(),
                form: "held".to_string(),
                amount,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&pay_script),
                derivation_prefix: prefix_p.clone(),
                derivation_suffix: suffix_p.clone(),
                spent: false,
            });
        }
        if let Some((change_amt, change_script, prefix_c, suffix_c)) = change_info {
            ledger.rows.push(StoredBntRow {
                outpoint: format!("{}.1", sent.txid),
                txid: sent.txid.clone(),
                vout: 1,
                satoshis: 1,
                asset_id: asset_id.clone(),
                basket: basket.to_string(),
                form: "held".to_string(),
                amount: change_amt,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&change_script),
                derivation_prefix: prefix_c,
                derivation_suffix: suffix_c,
                spent: false,
            });
        }
        Ok(())
    }) {
        return BridgeReply {
            status: 500,
            body: json!({ "code": "STORAGE_ERROR", "description": err }).to_string(),
        };
    }

    let delivered = if to_self {
        true
    } else if recipient.eq_ignore_ascii_case(BNT_BURN_HOLDER) {
        false
    } else {
        deliver_bnt_transfer_to_peer_box(
            services,
            summary,
            deriver,
            &recipient,
            &asset_id,
            &deploy,
            &sent.txid,
            &sent.atomic_beef,
            &prefix_p,
            &suffix_p,
        )
    };

    let transfer_method = if deploy.fields.kind == BntKind::Item {
        if is_burn { "burn-collectable" } else { "send-collectable" }
    } else if is_burn {
        "burn-token"
    } else {
        "send-token"
    };
    let receive_method = if deploy.fields.kind == BntKind::Item {
        "receive-collectable"
    } else {
        "receive-token"
    };
    let mut transfer_item_payload = json!({
        "name": deploy.fields.sym.as_deref().or(deploy.fields.name.as_deref()).unwrap_or("Token"),
        "symbol": deploy.fields.sym.as_deref(),
        "origin": asset_id,
        "tokenId": if deploy.fields.kind == BntKind::Token { Value::String(asset_id.clone()) } else { Value::Null },
        "isToken": deploy.fields.kind == BntKind::Token,
        "amt": amount.to_string(),
        "dec": deploy.fields.dec.unwrap_or(0),
    });
    if let Some(icon_url) = bnt_activity_image_url(&deploy.fields) {
        transfer_item_payload["imageUrl"] = Value::String(icon_url.clone());
        transfer_item_payload["icon"] = Value::String(icon_url);
    }
    let activity_at = now_ms();
    let rejected = matches!(
        sent.delivery_state,
        handcash_engine::SendDeliveryState::Rejected { .. }
    );
    services.record_app_activity(
        summary,
        json!({
            "id": format!("bnt-transfer:{}", sent.txid),
            "kind": "spent",
            "method": transfer_method,
            "origin": origin,
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "description": if is_burn {
                format!("Burned {label}")
            } else {
                format!("Sent {label}")
            },
            "counterparty": recipient,
            "at": activity_at,
            "item": transfer_item_payload,
        }),
    );
    if to_self && !rejected {
        services.record_app_activity(
            summary,
            json!({
                "id": format!("bnt-receive:{}", sent.txid),
                "kind": "earned",
                "method": receive_method,
                "origin": "handcash",
                "txid": sent.txid,
                "sats": 0,
                "status": "complete",
                "description": format!("Received {label}"),
                "from": summary.identity_key,
                "counterparty": summary.identity_key,
                "at": activity_at.saturating_add(1),
                "item": transfer_item_payload,
            }),
        );
    }
    services.bump_patch();

    BridgeReply {
        status: 200,
        body: json!({
            "assetId": asset_id,
            "txid": sent.txid,
            "amount": amount.to_string(),
            "recipient": recipient,
            "delivered": delivered,
        })
        .to_string(),
    }
}

fn merge_source_into_bnt_history(
    kind_is_beef: bool,
    bytes: &[u8],
    txs_by_id: &mut std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
    beef: &mut handcash_bitcoin::beef::Beef,
) -> bool {
    if kind_is_beef {
        if let Ok(parsed) = handcash_bitcoin::beef::Beef::from_bytes(bytes) {
            for entry in parsed.txs.values() {
                if let Some(ref tx) = entry.tx {
                    if let Ok(tid) = tx.txid_hex() {
                        txs_by_id.entry(tid).or_insert_with(|| tx.clone());
                    }
                }
            }
            beef.merge_beef(parsed);
            return true;
        }
        false
    } else if let Ok(tx) = handcash_bitcoin::tx::Transaction::from_bytes(bytes) {
        if let Ok(tid) = tx.txid_hex() {
            txs_by_id.entry(tid).or_insert_with(|| tx.clone());
        }
        let _ = beef.merge_raw_tx(bytes);
        true
    } else {
        false
    }
}

/// Bounded BFS ancestry crawl for BNT and countersigned IPT assets, mirroring BRC-150:
/// checks local SQLite blobs first, then falls back to network fetching and persists any
/// fetched blobs locally. Stops at non-asset (funding) inputs and the deploy tx.
fn crawl_bnt_ancestry_into(
    services: &AppServices,
    summary: &SessionSummary,
    subject_txid: &str,
    deploy_txid: &str,
    asset_id: &str,
    txs_by_id: &mut std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
    beef: &mut handcash_bitcoin::beef::Beef,
) {
    const MAX_CRAWL_TXS: usize = 128;
    const MAX_NET_FETCHES: usize = 64;
    const MAX_DEPLOY_PARENTS: usize = 8;

    let subj_low = subject_txid.trim().to_ascii_lowercase();
    let deploy_low = deploy_txid.trim().to_ascii_lowercase();
    let asset_low = asset_id.trim().to_ascii_lowercase();
    let mut net_fetches = 0usize;

    fn hydrate_one_bnt_tx(
        services: &AppServices,
        summary: &SessionSummary,
        tid: &str,
        txs_by_id: &mut std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
        beef: &mut handcash_bitcoin::beef::Beef,
        net_fetches: &mut usize,
        max_net_fetches: usize,
    ) -> bool {
        let key = tid.trim().to_ascii_lowercase();
        if key.len() != 64 {
            return false;
        }
        if txs_by_id.contains_key(&key) {
            return true;
        }
        if let Ok(Some((kind, bytes))) = services.engine.get_tx_source_bytes(
            &summary.account_id,
            summary.generation,
            &key,
        ) {
            if merge_source_into_bnt_history(kind == "beef", &bytes, txs_by_id, beef) {
                return txs_by_id.contains_key(&key);
            }
        }
        if !services.is_network_disabled() && *net_fetches < max_net_fetches {
            *net_fetches += 1;
            if let Ok(Some((kind, bytes))) = services.engine.block_on(
                services.engine.fetch_tx_bytes_for_ingest(
                    &summary.account_id,
                    summary.generation,
                    &key,
                ),
            ) {
                let is_beef = kind == handcash_net::TxSourceKind::Beef;
                let kind_label = if is_beef { "beef" } else { "raw_tx" };
                if merge_source_into_bnt_history(is_beef, &bytes, txs_by_id, beef) {
                    let _ = services.engine.block_on(services.engine.upsert_tx_blob(
                        &summary.account_id,
                        summary.generation,
                        key.clone(),
                        kind_label.to_string(),
                        bytes,
                    ));
                    return txs_by_id.contains_key(&key);
                }
            }
        }
        false
    }

    let _ = hydrate_one_bnt_tx(services, summary, &subj_low, txs_by_id, beef, &mut net_fetches, MAX_NET_FETCHES);
    let _ = hydrate_one_bnt_tx(services, summary, &deploy_low, txs_by_id, beef, &mut net_fetches, MAX_NET_FETCHES);

    let deploy_parents: Vec<String> = txs_by_id
        .get(&deploy_low)
        .map(|dtx| {
            dtx.inputs
                .iter()
                .map(|inp| inp.prev_txid.trim().to_ascii_lowercase())
                .filter(|pid| pid.len() == 64 && !txs_by_id.contains_key(pid))
                .take(MAX_DEPLOY_PARENTS)
                .collect()
        })
        .unwrap_or_default();
    for pid in deploy_parents {
        let _ = hydrate_one_bnt_tx(services, summary, &pid, txs_by_id, beef, &mut net_fetches, MAX_NET_FETCHES);
    }

    let mut queue = std::collections::VecDeque::new();
    let mut visited: HashSet<String> = HashSet::new();
    if subj_low != deploy_low {
        queue.push_back(subj_low);
    }
    while let Some(cur_id) = queue.pop_front() {
        if cur_id == deploy_low || visited.len() >= MAX_CRAWL_TXS {
            continue;
        }
        if !visited.insert(cur_id.clone()) {
            continue;
        }
        if !hydrate_one_bnt_tx(services, summary, &cur_id, txs_by_id, beef, &mut net_fetches, MAX_NET_FETCHES) {
            continue;
        }
        let inputs: Vec<(String, u32)> = txs_by_id
            .get(&cur_id)
            .map(|tx| {
                tx.inputs
                    .iter()
                    .map(|inp| (inp.prev_txid.trim().to_ascii_lowercase(), inp.prev_vout))
                    .collect()
            })
            .unwrap_or_default();
        for (pid, pvout) in inputs {
            if pid.len() != 64 || pid == deploy_low || visited.contains(&pid) {
                continue;
            }
            if !txs_by_id.contains_key(&pid) {
                if visited.len() + queue.len() >= MAX_CRAWL_TXS {
                    continue;
                }
                if !hydrate_one_bnt_tx(services, summary, &pid, txs_by_id, beef, &mut net_fetches, MAX_NET_FETCHES) {
                    continue;
                }
            }
            let is_asset_parent = txs_by_id
                .get(&pid)
                .and_then(|ptx| ptx.outputs.get(pvout as usize))
                .and_then(|out| parse_bnt_script_output(&out.locking_script))
                .is_some_and(|parsed| match parsed {
                    ParsedBntScript::Held { asset_id: aid, .. }
                    | ParsedBntScript::Authority { asset_id: aid, .. } => {
                        aid.eq_ignore_ascii_case(&asset_low)
                    }
                    ParsedBntScript::Deploy { .. } => false,
                });
            if is_asset_parent && !visited.contains(&pid) {
                queue.push_back(pid);
            }
        }
    }

    beef.link_matching_bumps();
}

/// Build a BNT transfer wire JSON string guaranteed to stay within `max_wire_bytes`
/// (leaving headroom under `messagebox::MAX_ASSET_WIRE_BODY_BYTES = 240_000`) by
/// progressively shedding oversized `proof.deploys`, non-subject `proof.txs`, and
/// falling back from `full_atomic_beef` to the compact `atomic_beef`.
/// Omitting optional `proof.deploys` / `proof.txs` is safe because recipients
/// crawl missing BNT/IPT ancestry from local storage and the network on ingest.
#[allow(clippy::too_many_arguments)]
fn build_bounded_bnt_transfer_wire(
    asset_id: &str,
    deploy_txid: &str,
    deploy_vout: u32,
    sender_ik: &str,
    prefix: &str,
    suffix: &str,
    subject_txid: &str,
    txs_ef: Vec<String>,
    deploys_ef: Vec<String>,
    full_atomic_beef: Option<&[u8]>,
    atomic_beef: &[u8],
    max_wire_bytes: usize,
) -> String {
    let mut wire = json!({
        "v": 1,
        "t": "transfer",
        "asset": asset_id,
        "deploy": format!("{deploy_txid}_{deploy_vout}"),
        "senderIdentityKey": sender_ik.to_ascii_lowercase(),
        "outputs": [{
            "vout": 0,
            "derivationPrefix": prefix,
            "derivationSuffix": suffix,
        }],
        "proof": {
            "v": 1,
            "subject": subject_txid,
            "txs": txs_ef,
            "deploys": deploys_ef,
        },
    });
    let b64_len = |b: &[u8]| b.len().div_ceil(3) * 4;
    let chosen_beef = full_atomic_beef
        .filter(|b| !b.is_empty() && b64_len(b) <= max_wire_bytes)
        .or_else(|| (!atomic_beef.is_empty() && b64_len(atomic_beef) <= max_wire_bytes).then_some(atomic_beef));
    if let Some(b) = chosen_beef {
        wire["beef"] = Value::String(BASE64.encode(b));
    }
    let mut wire_str = wire.to_string();
    if wire_str.len() <= max_wire_bytes {
        return wire_str;
    }
    // Step 1: drop oversized deploy EF/raw entries first; recipients can crawl deploy from chain.
    if let Some(deploys) = wire
        .get_mut("proof")
        .and_then(|p| p.get_mut("deploys"))
        .and_then(Value::as_array_mut)
    {
        deploys.clear();
        wire_str = wire.to_string();
        if wire_str.len() <= max_wire_bytes {
            log::info!(
                "[bnt] omitted oversized proof.deploys for {} to stay within {max_wire_bytes} bytes (final={} bytes)",
                &subject_txid[..subject_txid.len().min(12)],
                wire_str.len()
            );
            return wire_str;
        }
    }
    // Step 2: if full_atomic_beef pushed the serialized JSON over budget, fall back to compact atomic_beef.
    if full_atomic_beef.is_some() && !atomic_beef.is_empty() && atomic_beef.len() < full_atomic_beef.unwrap().len() {
        let compact_b64 = BASE64.encode(atomic_beef);
        wire["beef"] = Value::String(compact_b64);
        wire_str = wire.to_string();
        if wire_str.len() <= max_wire_bytes {
            return wire_str;
        }
    }
    // Step 3: trim non-subject ancestor entries from proof.txs (keeping subject EF if it fits).
    let txs_len = wire
        .get("proof")
        .and_then(|p| p.get("txs"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if txs_len > 1 {
        if let Some(txs) = wire
            .get_mut("proof")
            .and_then(|p| p.get_mut("txs"))
            .and_then(Value::as_array_mut)
        {
            txs.truncate(1);
        }
        wire_str = wire.to_string();
        if wire_str.len() <= max_wire_bytes {
            return wire_str;
        }
    }
    if txs_len > 0 {
        if let Some(txs) = wire
            .get_mut("proof")
            .and_then(|p| p.get_mut("txs"))
            .and_then(Value::as_array_mut)
        {
            txs.clear();
        }
        wire_str = wire.to_string();
        if wire_str.len() <= max_wire_bytes {
            return wire_str;
        }
    }
    // Step 4: last resort — omit beef only if the compact atomic_beef itself cannot fit.
    log::warn!(
        "[bnt] omitting beef from transfer wire for {} (atomic_beef={} bytes, b64={} bytes, max={max_wire_bytes}); recipient will reject without BEEF",
        &subject_txid[..subject_txid.len().min(12)],
        atomic_beef.len(),
        b64_len(atomic_beef),
    );
    if let Some(obj) = wire.as_object_mut() {
        obj.remove("beef");
    }
    wire.to_string()
}

/// Rebuild a BNT/IPT transfer wire JSON body from a local transaction and the sender's
/// BRC-29 derivation prefix/suffix so `resend_brc29_payment_notice` can recover when a stored
/// `asset_notice.wire_body` is missing (for example after an older oversized notice dropped it).
pub(crate) fn rebuild_bnt_transfer_wire_from_local_tx(
    services: &AppServices,
    summary: &SessionSummary,
    txid: &str,
    prefix: &str,
    suffix: &str,
    atomic_beef: &[u8],
) -> Option<(String, String, String)> {
    if atomic_beef.is_empty() || prefix.trim().is_empty() || suffix.trim().is_empty() {
        return None;
    }
    const MAX_WIRE_BEEF_BYTES: usize = 220_000;
    let mut full_beef = handcash_bitcoin::beef::Beef::from_bytes(atomic_beef).unwrap_or_default();
    full_beef.link_matching_bumps();
    let subject_tx = full_beef
        .find_tx(txid)
        .cloned()
        .or_else(|| handcash_bitcoin::tx::Transaction::from_bytes(atomic_beef).ok())?;

    let mut held_match: Option<(BntMode, String)> = None;
    for (vout, out) in subject_tx.outputs.iter().enumerate() {
        if let Some(ParsedBntScript::Held { mode, asset_id, .. }) =
            parse_bnt_script_output(&out.locking_script)
        {
            if vout == 0 {
                held_match = Some((mode, asset_id));
                break;
            }
            if held_match.is_none() {
                held_match = Some((mode, asset_id));
            }
        }
    }
    let (mode, asset_id) = held_match?;
    let ledger = load_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))?
        .clone();

    let mut txs_by_id: std::collections::HashMap<String, handcash_bitcoin::tx::Transaction> =
        std::collections::HashMap::new();
    for entry in full_beef.txs.values() {
        if let Some(ref tx) = entry.tx {
            if let Ok(tid) = tx.txid_hex() {
                txs_by_id.entry(tid).or_insert_with(|| tx.clone());
            }
        }
    }
    txs_by_id
        .entry(txid.to_ascii_lowercase())
        .or_insert(subject_tx);
    crawl_bnt_ancestry_into(
        services,
        summary,
        txid,
        &deploy.txid,
        &asset_id,
        &mut txs_by_id,
        &mut full_beef,
    );
    let full_atomic_beef = full_beef.to_atomic_bytes(txid).ok();

    let mut txs_ef: Vec<String> = Vec::new();
    let mut deploys_ef: Vec<String> = Vec::new();
    let deploy_tid_low = deploy.txid.to_ascii_lowercase();
    let mut seen_ef: HashSet<String> = HashSet::new();
    let mut deploy_included = false;
    if let Ok(ef) = full_beef.ef_bytes_for(txid) {
        txs_ef.push(encode_hex(&ef));
        seen_ef.insert(txid.to_ascii_lowercase());
    }
    if let Ok(def) = full_beef.ef_bytes_for(&deploy.txid) {
        deploys_ef.push(encode_hex(&def));
        seen_ef.insert(deploy_tid_low.clone());
        deploy_included = true;
    } else if let Some(dtx) = full_beef.find_tx(&deploy.txid) {
        if let Ok(raw) = dtx.to_bytes() {
            deploys_ef.push(encode_hex(&raw));
            seen_ef.insert(deploy_tid_low.clone());
            deploy_included = true;
        }
    }
    for (tid, entry) in &full_beef.txs {
        let low = tid.to_ascii_lowercase();
        if seen_ef.contains(&low) {
            continue;
        }
        if let Ok(ef) = full_beef.ef_bytes_for(&low) {
            txs_ef.push(encode_hex(&ef));
            seen_ef.insert(low);
        } else if let Some(ref atx) = entry.tx {
            if let Ok(raw) = atx.to_bytes() {
                txs_ef.push(encode_hex(&raw));
                seen_ef.insert(low);
            }
        }
    }
    if !deploy_included {
        if let Ok(Some((kind, bytes))) = services.engine.get_tx_source_bytes(
            &summary.account_id,
            summary.generation,
            &deploy.txid,
        ) {
            if kind == "beef" {
                if let Ok(dbeef) = handcash_bitcoin::beef::Beef::from_bytes(&bytes) {
                    if let Ok(def) = dbeef.ef_bytes_for(&deploy.txid) {
                        deploys_ef.push(encode_hex(&def));
                        seen_ef.insert(deploy_tid_low.clone());
                    } else if let Some(dtx) = dbeef.find_tx(&deploy.txid) {
                        if let Ok(raw) = dtx.to_bytes() {
                            deploys_ef.push(encode_hex(&raw));
                            seen_ef.insert(deploy_tid_low.clone());
                        }
                    }
                    for (tid, entry) in &dbeef.txs {
                        let low = tid.to_ascii_lowercase();
                        if seen_ef.contains(&low) {
                            continue;
                        }
                        if let Ok(ef) = dbeef.ef_bytes_for(&low) {
                            txs_ef.push(encode_hex(&ef));
                            seen_ef.insert(low);
                        } else if let Some(ref ptx) = entry.tx {
                            if let Ok(raw) = ptx.to_bytes() {
                                txs_ef.push(encode_hex(&raw));
                                seen_ef.insert(low);
                            }
                        }
                    }
                }
            } else if let Ok(dtx) = handcash_bitcoin::tx::Transaction::from_bytes(&bytes) {
                if let Ok(raw) = dtx.to_bytes() {
                    deploys_ef.push(encode_hex(&raw));
                }
            }
        }
    }
    let wire_str = build_bounded_bnt_transfer_wire(
        &asset_id,
        &deploy.txid,
        deploy.vout,
        &summary.identity_key,
        prefix,
        suffix,
        txid,
        txs_ef,
        deploys_ef,
        full_atomic_beef.as_deref(),
        atomic_beef,
        MAX_WIRE_BEEF_BYTES,
    );
    let mode_kind = if mode == BntMode::Countersign {
        "ipt"
    } else {
        "bnt"
    };
    let raw_label = deploy
        .fields
        .sym
        .as_deref()
        .or(deploy.fields.name.as_deref())
        .unwrap_or(if mode_kind == "ipt" {
            "IPT asset"
        } else {
            "BNT asset"
        });
    let label = format!("{raw_label} ({})", mode_kind.to_ascii_uppercase());
    Some((wire_str, label, mode_kind.to_string()))
}

/// Recover `(wire_json, asset_label, mode_kind, prefix, suffix)` for an already-sent BNT/IPT
/// transfer when both `asset_notice.wire_body` and `notice_journal` are missing, by matching
/// the on-chain `ParsedBntScript::Held.holder` pubkey against `fresh_derivation("bnt-pay")`
/// around the activity row's timestamp (`at`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn recover_bnt_transfer_wire_from_activity(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    txid: &str,
    recipient_ik: &str,
    approx_ts_ms: i64,
    atomic_beef: &[u8],
) -> Option<(String, String, String, String, String)> {
    let recipient = recipient_ik.trim().to_ascii_lowercase();
    if atomic_beef.is_empty()
        || recipient.len() != 66
        || recipient.eq_ignore_ascii_case(&summary.identity_key)
        || recipient.eq_ignore_ascii_case(BNT_BURN_HOLDER)
    {
        return None;
    }
    let mut full_beef = handcash_bitcoin::beef::Beef::from_bytes(atomic_beef).unwrap_or_default();
    full_beef.link_matching_bumps();
    let subject_tx = full_beef
        .find_tx(txid)
        .cloned()
        .or_else(|| handcash_bitcoin::tx::Transaction::from_bytes(atomic_beef).ok())?;

    let mut held_match: Option<(BntMode, [u8; 33])> = None;
    for (vout, out) in subject_tx.outputs.iter().enumerate() {
        if let Some(ParsedBntScript::Held { mode, holder, .. }) =
            parse_bnt_script_output(&out.locking_script)
        {
            if vout == 0 {
                held_match = Some((mode, holder));
                break;
            }
            if held_match.is_none() {
                held_match = Some((mode, holder));
            }
        }
    }
    let (mode, target_holder) = held_match?;
    // Search backwards from `approx_ts_ms` first (`fresh_derivation("bnt-pay")` runs before
    // broadcast and messagebox delivery, which finishes before `activity_at = now_ms()`).
    let mut matched: Option<(String, String)> = None;
    for back_ms in 0..=90_000i64 {
        let ts = approx_ts_ms.saturating_sub(back_ms);
        let h = sha256(format!("bnt-pay:{ts}").as_bytes());
        let prefix = BASE64.encode(&h[..16]);
        let suffix = BASE64.encode(&h[16..32]);
        if let Ok(pub_key) =
            derive_holder_pub(deriver, mode, &prefix, &suffix, Some(recipient.as_str()))
        {
            if pub_key == target_holder {
                matched = Some((prefix, suffix));
                break;
            }
        }
    }
    if matched.is_none() {
        for fwd_ms in 1..=2_000i64 {
            let ts = approx_ts_ms.saturating_add(fwd_ms);
            let h = sha256(format!("bnt-pay:{ts}").as_bytes());
            let prefix = BASE64.encode(&h[..16]);
            let suffix = BASE64.encode(&h[16..32]);
            if let Ok(pub_key) =
                derive_holder_pub(deriver, mode, &prefix, &suffix, Some(recipient.as_str()))
            {
                if pub_key == target_holder {
                    matched = Some((prefix, suffix));
                    break;
                }
            }
        }
    }
    let (prefix, suffix) = matched?;
    let (wire_str, label, mode_kind) =
        rebuild_bnt_transfer_wire_from_local_tx(services, summary, txid, &prefix, &suffix, atomic_beef)?;
    Some((wire_str, label, mode_kind, prefix, suffix))
}

/// Best-effort BRC-33 messagebox delivery of a BNT transfer wire message (`BNT_BOX = "bnt"`).
/// Wire-compatible with both Rust `ingest_inbound_bnt_transfer_wire` and TS `ingestTransfer`.
#[allow(clippy::too_many_arguments)]
fn deliver_bnt_transfer_to_peer_box(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    recipient_ik: &str,
    asset_id: &str,
    deploy: &StoredBntDeploy,
    subject_txid: &str,
    atomic_beef: &[u8],
    prefix: &str,
    suffix: &str,
) -> bool {
    if services.is_network_disabled() || deploy.txid.len() != 64 {
        return false;
    }
    const MAX_WIRE_BEEF_BYTES: usize = 220_000;
    let mut full_beef = handcash_bitcoin::beef::Beef::from_bytes(atomic_beef).unwrap_or_default();
    full_beef.link_matching_bumps();
    let mut txs_by_id: std::collections::HashMap<String, handcash_bitcoin::tx::Transaction> =
        std::collections::HashMap::new();
    for entry in full_beef.txs.values() {
        if let Some(ref tx) = entry.tx {
            if let Ok(tid) = tx.txid_hex() {
                txs_by_id.entry(tid).or_insert_with(|| tx.clone());
            }
        }
    }
    crawl_bnt_ancestry_into(
        services,
        summary,
        subject_txid,
        &deploy.txid,
        asset_id,
        &mut txs_by_id,
        &mut full_beef,
    );
    let full_atomic_beef = full_beef.to_atomic_bytes(subject_txid).ok();

    let mut txs_ef: Vec<String> = Vec::new();
    let mut deploys_ef: Vec<String> = Vec::new();
    let deploy_tid_low = deploy.txid.to_ascii_lowercase();
    let mut seen_ef: HashSet<String> = HashSet::new();
    let mut deploy_included = false;
    if let Ok(ef) = full_beef.ef_bytes_for(subject_txid) {
        txs_ef.push(encode_hex(&ef));
        seen_ef.insert(subject_txid.to_ascii_lowercase());
    }
    if let Ok(def) = full_beef.ef_bytes_for(&deploy.txid) {
        deploys_ef.push(encode_hex(&def));
        seen_ef.insert(deploy_tid_low.clone());
        deploy_included = true;
    } else if let Some(dtx) = full_beef.find_tx(&deploy.txid) {
        if let Ok(raw) = dtx.to_bytes() {
            deploys_ef.push(encode_hex(&raw));
            seen_ef.insert(deploy_tid_low.clone());
            deploy_included = true;
        }
    }
    // Include all intermediate ancestor EF/raw transactions so recipients can verify full BRC-255/BRC-253 ancestry (`HC-S18-11`).
    for (tid, entry) in &full_beef.txs {
        let low = tid.to_ascii_lowercase();
        if seen_ef.contains(&low) {
            continue;
        }
        if let Ok(ef) = full_beef.ef_bytes_for(&low) {
            txs_ef.push(encode_hex(&ef));
            seen_ef.insert(low);
        } else if let Some(ref atx) = entry.tx {
            if let Ok(raw) = atx.to_bytes() {
                txs_ef.push(encode_hex(&raw));
                seen_ef.insert(low);
            }
        }
    }
    if !deploy_included {
        if let Ok(Some((kind, bytes))) = services.engine.get_tx_source_bytes(
            &summary.account_id,
            summary.generation,
            &deploy.txid,
        ) {
            if kind == "beef" {
                if let Ok(dbeef) = handcash_bitcoin::beef::Beef::from_bytes(&bytes) {
                    if let Ok(def) = dbeef.ef_bytes_for(&deploy.txid) {
                        deploys_ef.push(encode_hex(&def));
                        seen_ef.insert(deploy_tid_low.clone());
                    } else if let Some(dtx) = dbeef.find_tx(&deploy.txid) {
                        if let Ok(raw) = dtx.to_bytes() {
                            deploys_ef.push(encode_hex(&raw));
                            seen_ef.insert(deploy_tid_low.clone());
                        }
                    }
                    for (tid, entry) in &dbeef.txs {
                        let low = tid.to_ascii_lowercase();
                        if seen_ef.contains(&low) {
                            continue;
                        }
                        if let Ok(ef) = dbeef.ef_bytes_for(&low) {
                            txs_ef.push(encode_hex(&ef));
                            seen_ef.insert(low);
                        } else if let Some(ref ptx) = entry.tx {
                            if let Ok(raw) = ptx.to_bytes() {
                                txs_ef.push(encode_hex(&raw));
                                seen_ef.insert(low);
                            }
                        }
                    }
                }
            } else if let Ok(dtx) = handcash_bitcoin::tx::Transaction::from_bytes(&bytes) {
                if let Ok(raw) = dtx.to_bytes() {
                    deploys_ef.push(encode_hex(&raw));
                }
            }
        }
    }
    let wire_str = build_bounded_bnt_transfer_wire(
        asset_id,
        &deploy.txid,
        deploy.vout,
        &summary.identity_key,
        prefix,
        suffix,
        subject_txid,
        txs_ef,
        deploys_ef,
        full_atomic_beef.as_deref(),
        atomic_beef,
        MAX_WIRE_BEEF_BYTES,
    );
    let label = deploy
        .fields
        .sym
        .as_deref()
        .or(deploy.fields.name.as_deref())
        .unwrap_or("BNT asset");
    crate::native_services::journal_owed_notice_typed(
        services,
        &summary.chain,
        &summary.identity_key,
        subject_txid,
        0,
        1,
        &recipient_ik.to_ascii_lowercase(),
        prefix,
        suffix,
        None,
        Some("bnt"),
    );
    crate::messagebox::upsert_asset_notice(
        services,
        &summary.chain,
        &summary.identity_key,
        crate::messagebox::StoredAssetNotice {
            txid: subject_txid.to_ascii_lowercase(),
            kind: "bnt".into(),
            box_name: crate::messagebox::BNT_BOX.into(),
            recipient_identity_key: recipient_ik.to_ascii_lowercase(),
            messagebox: None,
            label: format!("{label} (BNT)"),
            status: "pending".into(),
            created_at_ms: now_ms(),
            delivered_at_ms: None,
            recipient_acked_at_ms: None,
            attempts: 0,
            next_retry_at_ms: None,
            last_error: None,
            auto_resent_after_delivery: false,
            wire_body: Some(wire_str.clone()),
        },
    );
    let fallback = crate::messagebox::default_messagebox_base(services);
    let Ok(sealed) = crate::messagebox::seal_peer_message(
        deriver.root_key(),
        recipient_ik,
        &wire_str,
        &crate::messagebox::iso_utc_from_ms(now_ms()),
    ) else {
        let _ = crate::messagebox::record_asset_notice_failure(
            services,
            &summary.chain,
            &summary.identity_key,
            subject_txid,
            "seal failed",
            now_ms(),
        );
        return false;
    };
    let ok = services.engine.runtime_handle().block_on(async {
        let Ok(client) = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
        else {
            return false;
        };
        crate::messagebox::send_message(
            &client,
            &fallback,
            deriver.root_key(),
            recipient_ik,
            crate::messagebox::BNT_BOX,
            &sealed,
        )
        .await
    });
    if ok {
        crate::messagebox::record_asset_notice_delivered(
            services,
            &summary.chain,
            &summary.identity_key,
            subject_txid,
            false,
        );
    } else {
        let _ = crate::messagebox::record_asset_notice_failure(
            services,
            &summary.chain,
            &summary.identity_key,
            subject_txid,
            "messagebox delivery failed",
            now_ms(),
        );
    }
    ok
}

fn resolve_burn_target(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(BntMode, String), BntRefusal> {
    let raw_asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase().replace('.', "_"))
        .unwrap_or_default();
    if !is_countersigned_asset_id(&raw_asset_id) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "This token cannot be burned: assetId must be a 40-hex BNT asset id or an IPT asset id (<txid>_<vout>).",
        ));
    }
    let ledger = load_effective_ledger(services, summary);
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &raw_asset_id))
        .cloned()
    else {
        let has_held_row = ledger.rows.iter().any(|r| {
            !r.spent
                && r.asset_id
                    .trim()
                    .to_ascii_lowercase()
                    .replace('.', "_")
                    == raw_asset_id
        });
        if has_held_row {
            return Err(BntRefusal::new(
                "missing-deploy",
                "This token cannot be burned yet because its deploy metadata is missing from the wallet. Refresh or re-import its deploy record first.",
            ));
        }
        return Err(BntRefusal::new(
            "not-held",
            "This wallet does not know that asset.",
        ));
    };
    if deploy.fields.mode == BntMode::Countersign || deploy.countersigned {
        return Ok((BntMode::Countersign, deploy.asset_id));
    }
    let canonical_id = if is_bnt_asset_id(&deploy.asset_id) {
        deploy.asset_id.to_ascii_lowercase()
    } else if deploy.txid.len() == 64 && deploy.vout <= u8::MAX as u32 {
        bnt_asset_id(&deploy.txid, deploy.vout as u8)?
    } else {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "This token cannot be burned: missing 40-hex BNT asset id.",
        ));
    };
    Ok((BntMode::Open, canonical_id))
}

/// Preflight a BNT or countersigned IPT burn before execution.
pub fn preflight_burn_bnt(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<BntMode, BntRefusal> {
    let (mode, resolved_id) = resolve_burn_target(services, summary, body)?;
    let mut req = match body.as_object() {
        Some(map) => map.clone(),
        None => serde_json::Map::new(),
    };
    req.insert("assetId".to_string(), Value::String(resolved_id));
    req.insert(
        "recipient".to_string(),
        Value::String(BNT_BURN_HOLDER.to_string()),
    );
    let req_val = Value::Object(req);
    match mode {
        BntMode::Countersign => plan_transfer_countersigned(services, summary, &req_val).map(|_| mode),
        BntMode::Open => plan_transfer_bnt(services, summary, &req_val).map(|_| mode),
    }
}

/// Burn open BNT or countersigned IPT units/items by sending to `BNT_BURN_HOLDER`.
pub fn burn_bnt_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let (mode, resolved_id) = match resolve_burn_target(services, summary, body) {
        Ok(v) => v,
        Err(refusal) => return refusal.to_reply(),
    };
    let mut req = match body.as_object() {
        Some(map) => map.clone(),
        None => serde_json::Map::new(),
    };
    req.insert("assetId".to_string(), Value::String(resolved_id));
    req.insert(
        "recipient".to_string(),
        Value::String(BNT_BURN_HOLDER.to_string()),
    );
    let req_val = Value::Object(req);
    match mode {
        BntMode::Countersign => {
            transfer_countersigned_asset(services, summary, deriver, &req_val, origin)
        }
        BntMode::Open => transfer_bnt_asset(services, summary, deriver, &req_val, origin),
    }
}

struct AggBntAsset {
    asset_id: String,
    kind: String,
    mode: String,
    sym: Option<String>,
    name: Option<String>,
    dec: u8,
    collection: Option<String>,
    issuers: Vec<String>,
    balance: u128,
    outputs: usize,
    authority: bool,
    deploy: String,
    image_url: Option<String>,
    supply_policy: String,
    supply_max: Option<String>,
    supply_size: Option<String>,
    supply_issued_units: Option<String>,
    supply_issued_members: Option<String>,
    ipt_phase: Option<String>,
    ipt_status: Option<String>,
    ipt_pending_count: usize,
    ipt_is_issuer: bool,
    ipt_beacon_tip: Option<String>,
}

impl AggBntAsset {
    fn into_snapshot(self) -> SnapshotBntAsset {
        SnapshotBntAsset {
            asset_id: self.asset_id,
            kind: self.kind,
            mode: self.mode,
            sym: self.sym,
            name: self.name,
            dec: self.dec,
            collection: self.collection,
            issuers: self.issuers,
            balance: self.balance.to_string(),
            locked: None,
            outputs: self.outputs,
            authority: self.authority,
            deploy: self.deploy,
            image_url: self.image_url,
            supply_policy: self.supply_policy,
            supply_max: self.supply_max,
            supply_size: self.supply_size,
            supply_issued_units: self.supply_issued_units,
            supply_issued_members: self.supply_issued_members,
            ipt_phase: self.ipt_phase,
            ipt_status: self.ipt_status,
            ipt_pending_count: self.ipt_pending_count,
            ipt_is_issuer: self.ipt_is_issuer,
            ipt_beacon_tip: self.ipt_beacon_tip,
        }
    }
}

fn normalize_outpoint_key(op: &str) -> String {
    op.trim().to_ascii_lowercase().replace('_', ".")
}

fn normalize_bnt_asset_key(id: &str) -> String {
    id.trim().to_ascii_lowercase().replace('.', "_")
}

/// Extract the canonical BNT/IPT asset id from a discovered wallet UTXO or legacy Toolbox row.
fn extract_bnt_asset_id_from_row(
    txid: &str,
    vout: u32,
    derivation_json: Option<&str>,
    custom_instructions_direct: Option<&str>,
    direct_tags: &[String],
    script_bytes: Option<&[u8]>,
) -> Option<String> {
    let parsed_script = script_bytes.and_then(parse_bnt_script_output);
    match &parsed_script {
        Some(ParsedBntScript::Deploy { .. }) => {
            if txid.len() == 64 && vout <= u8::MAX as u32 {
                if let Ok(aid) = bnt_asset_id(txid, vout as u8) {
                    return Some(aid);
                }
            }
        }
        Some(ParsedBntScript::Held { asset_id, .. })
        | Some(ParsedBntScript::Authority { asset_id, .. }) => return Some(asset_id.clone()),
        None => {}
    }
    let deriv_val: Option<Value> = derivation_json
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let ci_val: Option<Value> = custom_instructions_direct
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .or_else(|| {
            deriv_val
                .as_ref()?
                .get("customInstructions")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
        });
    for src in [ci_val.as_ref(), deriv_val.as_ref()].into_iter().flatten() {
        for k in ["asset", "assetId", "id", "tokenId"] {
            if let Some(s) = src
                .get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let low = s.to_ascii_lowercase();
                if is_bnt_asset_id(&low) {
                    return Some(low);
                }
            }
        }
    }
    let mut tags: Vec<String> = direct_tags.to_vec();
    if let Some(arr) = deriv_val
        .as_ref()
        .and_then(|v| v.get("tags"))
        .and_then(Value::as_array)
    {
        for t in arr {
            if let Some(s) = t.as_str() {
                tags.push(s.to_string());
            }
        }
    }
    for tag in &tags {
        for prefix in ["bntft:", "bntnft:", "iptft:", "iptnft:", "bnt:"] {
            if let Some(rest) = tag.strip_prefix(prefix) {
                let cand = rest.trim().to_ascii_lowercase();
                if is_bnt_asset_id(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    None
}

/// Drop an invalid/old-format BNT or IPT asset record from this wallet locally.
///
/// Marks matching durable ledger rows spent, records the asset id (and any deploy
/// aliases) in `dropped_assets` so legacy ToolboxDb / cache rows do not reappear,
/// and quarantines matching active UTXOs in `AccountStore`. Nothing is signed or
/// broadcast on chain.
pub fn drop_bnt_asset(
    services: &AppServices,
    summary: &SessionSummary,
    asset_id: &str,
) -> Result<usize, BntRefusal> {
    let target = normalize_bnt_asset_key(asset_id);
    if target.is_empty() {
        return Err(BntRefusal::new("bad-asset-args", "Missing assetId."));
    }
    let mut target_ids: HashSet<String> = HashSet::new();
    target_ids.insert(target.clone());
    let mut dropped_outpoints: HashSet<String> = HashSet::new();
    let mut dropped_rows = 0usize;

    update_ledger(services, summary, |ledger| {
        for deploy in &ledger.deploys {
            let aid = normalize_bnt_asset_key(&deploy.asset_id);
            let ipt_id = format!("{}_{}", deploy.txid.to_ascii_lowercase(), deploy.vout);
            let bnt_id = if deploy.txid.len() == 64 && deploy.vout <= u8::MAX as u32 {
                bnt_asset_id(&deploy.txid, deploy.vout as u8)
                    .ok()
                    .map(|s| s.to_ascii_lowercase())
            } else {
                None
            };
            let matched = aid == target
                || ipt_id == target
                || bnt_id.as_deref() == Some(target.as_str());
            if matched {
                target_ids.insert(aid);
                target_ids.insert(ipt_id);
                if let Some(b) = bnt_id {
                    target_ids.insert(b);
                }
            }
        }
        for id in &target_ids {
            if !ledger
                .dropped_assets
                .iter()
                .any(|existing| normalize_bnt_asset_key(existing) == *id)
            {
                ledger.dropped_assets.push(id.clone());
            }
        }
        for row in &mut ledger.rows {
            let row_id = normalize_bnt_asset_key(&row.asset_id);
            if !row.spent && target_ids.contains(&row_id) {
                row.spent = true;
                if row.form != "deploy" {
                    row.locking_script_hex.clear();
                }
                dropped_outpoints.insert(normalize_outpoint_key(&row.outpoint));
                dropped_rows += 1;
            }
        }
        Ok(())
    })
    .map_err(|e| BntRefusal::new("storage-error", e))?;

    let mut quarantined = 0usize;
    let engine_has_state = services
        .engine
        .has_wallet_state(&summary.account_id, summary.generation)
        .unwrap_or(false);
    if engine_has_state {
        let engine_bnt_rows = services
            .engine
            .list_all_bnt_basket_utxos_sync(&summary.account_id, summary.generation)
            .unwrap_or_default();
        for (utxo, script_bytes) in engine_bnt_rows {
            if !matches!(
                utxo.state,
                handcash_storage::UtxoState::Spendable
                    | handcash_storage::UtxoState::Reserved
                    | handcash_storage::UtxoState::UnconfirmedChange
            ) {
                continue;
            }
            let norm_op = normalize_outpoint_key(&utxo.outpoint);
            let matched = dropped_outpoints.contains(&norm_op)
                || extract_bnt_asset_id_from_row(
                    &utxo.txid,
                    utxo.vout,
                    utxo.derivation_json.as_deref(),
                    None,
                    &[],
                    script_bytes.as_deref(),
                )
                .map(|id| normalize_bnt_asset_key(&id))
                .is_some_and(|id| target_ids.contains(&id));
            if matched
                && services
                    .engine
                    .quarantine_utxo(&summary.account_id, summary.generation, &utxo.outpoint)
                    .is_ok()
            {
                quarantined += 1;
            }
        }
    }
    // Always refresh the snapshot so already-quarantined or legacy/ToolboxDb rows
    // disappear immediately after being recorded in `dropped_assets`.
    services.notify_snapshot_changed();
    Ok(dropped_rows + quarantined)
}

fn merge_discovered_bnt_row(
    agg: &mut std::collections::BTreeMap<String, AggBntAsset>,
    ledger_deploys: &std::collections::HashMap<String, &StoredBntDeploy>,
    txid: &str,
    vout: u32,
    basket: &str,
    derivation_json: Option<&str>,
    custom_instructions_direct: Option<&str>,
    direct_tags: &[String],
    script_bytes: Option<&[u8]>,
) {
    let parsed_script = script_bytes.and_then(parse_bnt_script_output);

    // Parse derivation_json / customInstructions / tags.
    let deriv_val: Option<Value> = derivation_json
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let ci_val: Option<Value> = custom_instructions_direct
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .or_else(|| {
            deriv_val
                .as_ref()?
                .get("customInstructions")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
        });
    let mut tags: Vec<String> = direct_tags.to_vec();
    if let Some(arr) = deriv_val
        .as_ref()
        .and_then(|v| v.get("tags"))
        .and_then(Value::as_array)
    {
        for t in arr {
            if let Some(s) = t.as_str() {
                tags.push(s.to_string());
            }
        }
    }

    let pick_str = |keys: &[&str]| -> Option<String> {
        for src in [ci_val.as_ref(), deriv_val.as_ref()].into_iter().flatten() {
            for k in keys {
                if let Some(s) = src
                    .get(*k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.to_string());
                }
            }
        }
        None
    };

    // 1. Determine asset_id.
    let mut asset_id: Option<String> = match &parsed_script {
        Some(ParsedBntScript::Deploy { .. }) => {
            if txid.len() == 64 && vout <= u8::MAX as u32 {
                bnt_asset_id(txid, vout as u8).ok()
            } else {
                None
            }
        }
        Some(ParsedBntScript::Held { asset_id, .. })
        | Some(ParsedBntScript::Authority { asset_id, .. }) => Some(asset_id.clone()),
        None => None,
    };
    if asset_id.is_none() {
        asset_id = pick_str(&["asset", "assetId", "id", "tokenId"])
            .map(|s| s.to_ascii_lowercase().replace('.', "_"))
            .filter(|s| is_countersigned_asset_id(s));
    }
    if asset_id.is_none() {
        for tag in &tags {
            for prefix in ["bntft:", "bntnft:", "iptft:", "iptnft:", "bnt:"] {
                if let Some(rest) = tag.strip_prefix(prefix) {
                    let cand = rest.trim().to_ascii_lowercase().replace('.', "_");
                    if is_countersigned_asset_id(&cand) {
                        asset_id = Some(cand);
                        break;
                    }
                }
            }
            if asset_id.is_some() {
                break;
            }
        }
    }
    let Some(asset_id) = asset_id else {
        return;
    };

    // 2. Determine form, amount, authority, and deploy fields.
    let mut is_authority = false;
    let mut is_authority_only = false;
    let mut amount: u64 = 0;
    let mut script_fields: Option<BntDeployFields> = None;
    let mut script_mode: Option<BntMode> = None;
    let mut script_issued: Option<BntIssued> = None;

    match parsed_script {
        Some(ParsedBntScript::Deploy {
            mode,
            supply,
            fields,
            ..
        }) => {
            amount = supply;
            is_authority = fields.auth;
            script_mode = Some(mode);
            script_fields = Some(fields);
        }
        Some(ParsedBntScript::Held {
            mode, amount: amt, ..
        }) => {
            amount = amt;
            script_mode = Some(mode);
        }
        Some(ParsedBntScript::Authority {
            mode, issued, ..
        }) => {
            is_authority = true;
            is_authority_only = true;
            script_mode = Some(mode);
            script_issued = issued;
        }
        None => {
            let form = pick_str(&["form", "op"]).unwrap_or_default();
            if form.eq_ignore_ascii_case("authority")
                || tags
                    .iter()
                    .any(|t| t == "bnt-authority" || t == "ipt-authority")
            {
                is_authority = true;
                is_authority_only = true;
            } else {
                amount = pick_str(&["amt", "amount"])
                    .and_then(|s| s.parse::<u64>().ok())
                    .or_else(|| {
                        for src in [ci_val.as_ref(), deriv_val.as_ref()].into_iter().flatten() {
                            if let Some(n) = src
                                .get("amt")
                                .or_else(|| src.get("amount"))
                                .and_then(Value::as_u64)
                            {
                                return Some(n);
                            }
                        }
                        None
                    })
                    .or_else(|| {
                        tags.iter()
                            .find_map(|t| t.strip_prefix("amt:").and_then(|n| n.trim().parse::<u64>().ok()))
                    })
                    .unwrap_or_else(|| {
                        if matches!(basket, "bntnft" | "iptnft") {
                            1
                        } else {
                            0
                        }
                    });
            }
        }
    }

    let ledger_deploy = ledger_deploys.get(&asset_id).copied();
    let canonical_asset_id = ledger_deploy
        .map(|d| d.asset_id.to_ascii_lowercase())
        .unwrap_or_else(|| asset_id.clone());
    let default_kind = if matches!(basket, "bntnft" | "iptnft") {
        "item"
    } else {
        "token"
    };
    let default_mode = if matches!(basket, "iptft" | "iptnft") {
        "countersign"
    } else {
        "open"
    };

    let kind = ledger_deploy
        .map(|d| d.fields.kind.as_str().to_string())
        .or_else(|| script_fields.as_ref().map(|f| f.kind.as_str().to_string()))
        .or_else(|| pick_str(&["kind"]).map(|s| s.to_ascii_lowercase()))
        .unwrap_or_else(|| default_kind.to_string());
    let mode = ledger_deploy
        .map(|d| d.fields.mode.as_str().to_string())
        .or_else(|| script_mode.map(|m| m.as_str().to_string()))
        .or_else(|| pick_str(&["mode"]).map(|s| s.to_ascii_lowercase()))
        .unwrap_or_else(|| default_mode.to_string());
    let sym = ledger_deploy
        .and_then(|d| d.fields.sym.clone())
        .or_else(|| script_fields.as_ref().and_then(|f| f.sym.clone()))
        .or_else(|| pick_str(&["sym", "symbol"]))
        .or_else(|| {
            tags.iter()
                .find_map(|t| t.strip_prefix("sym:").map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
        });
    let name = ledger_deploy
        .and_then(|d| d.fields.name.clone())
        .or_else(|| script_fields.as_ref().and_then(|f| f.name.clone()))
        .or_else(|| pick_str(&["name"]))
        .or_else(|| {
            tags.iter()
                .find_map(|t| t.strip_prefix("name:").map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
        });
    let dec = ledger_deploy
        .and_then(|d| d.fields.dec)
        .or_else(|| script_fields.as_ref().and_then(|f| f.dec))
        .or_else(|| {
            for src in [ci_val.as_ref(), deriv_val.as_ref()].into_iter().flatten() {
                if let Some(d) = src
                    .get("dec")
                    .or_else(|| src.get("decimals"))
                    .and_then(Value::as_u64)
                {
                    return Some(d.min(18) as u8);
                }
            }
            None
        })
        .unwrap_or(0);
    let collection = ledger_deploy
        .and_then(|d| d.fields.col.clone())
        .or_else(|| script_fields.as_ref().and_then(|f| f.col.clone()))
        .or_else(|| pick_str(&["col", "collection"]))
        .or_else(|| {
            tags.iter()
                .find_map(|t| t.strip_prefix("collection:").map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
        });
    let mut issuers: Vec<String> = ledger_deploy
        .map(|d| d.fields.iss.clone())
        .or_else(|| script_fields.as_ref().map(|f| f.iss.clone()))
        .unwrap_or_default();
    if issuers.is_empty() {
        for tag in &tags {
            if let Some(creator) = tag.strip_prefix("creator:") {
                let k = creator.trim().to_ascii_lowercase();
                if is_compressed_pubkey_hex(&k) && !issuers.contains(&k) {
                    issuers.push(k);
                }
            }
        }
    }
    let image_url = ledger_deploy
        .and_then(|d| bnt_activity_image_url(&d.fields))
        .or_else(|| script_fields.as_ref().and_then(bnt_activity_image_url));
    let deploy_ref = ledger_deploy
        .map(|d| format!("{}_{}", d.txid, d.vout))
        .unwrap_or_else(|| format!("{txid}_{vout}"));
    let (supply_policy, supply_max, supply_size) = if let Some(f) = ledger_deploy
        .map(|d| &d.fields)
        .or(script_fields.as_ref())
    {
        if !f.auth {
            ("fixed".to_string(), None, None)
        } else if f.max.is_none() && f.size.is_none() {
            ("open".to_string(), None, None)
        } else {
            (
                "capped".to_string(),
                f.max.map(|m| m.to_string()),
                f.size.map(|s| s.to_string()),
            )
        }
    } else {
        ("fixed".to_string(), None, None)
    };

    let entry = agg.entry(canonical_asset_id.clone()).or_insert_with(|| AggBntAsset {
        asset_id: canonical_asset_id,
        kind: kind.clone(),
        mode: mode.clone(),
        sym: sym.clone(),
        name: name.clone(),
        dec,
        collection: collection.clone(),
        issuers: issuers.clone(),
        balance: 0,
        outputs: 0,
        authority: false,
        deploy: deploy_ref.clone(),
        image_url: image_url.clone(),
        supply_policy: supply_policy.clone(),
        supply_max: supply_max.clone(),
        supply_size: supply_size.clone(),
        supply_issued_units: None,
        supply_issued_members: None,
        ipt_phase: None,
        ipt_status: None,
        ipt_pending_count: 0,
        ipt_is_issuer: false,
        ipt_beacon_tip: None,
    });
    if !is_authority_only {
        entry.balance = entry.balance.saturating_add(amount as u128);
    }
    entry.outputs += 1;
    if is_authority {
        entry.authority = true;
    }
    if entry.sym.is_none() {
        entry.sym = sym;
    }
    if entry.name.is_none() {
        entry.name = name;
    }
    if entry.dec == 0 && dec > 0 {
        entry.dec = dec;
    }
    if entry.collection.is_none() {
        entry.collection = collection;
    }
    if entry.issuers.is_empty() && !issuers.is_empty() {
        entry.issuers = issuers;
    }
    if entry.image_url.is_none() {
        entry.image_url = image_url;
    }
    if let Some(iss) = script_issued {
        entry.supply_issued_units = Some(iss.units.to_string());
        entry.supply_issued_members = Some(iss.members.to_string());
    }
}

/// Unified read-only BNT/IPT holdings reader for `WalletSnapshot` and `listBntAssets`.
/// Combines the native durable BNT ledger with any active BNT/IPT UTXOs stored in
/// `AccountStore` (BRC-39/BRC-38 restores, BRC-100 `internalizeAction`) and legacy
/// `ToolboxDb` fallback, deduplicated by normalized outpoint.
pub fn read_bnt_assets_for_snapshot(
    services: &AppServices,
    summary: &SessionSummary,
) -> Vec<SnapshotBntAsset> {
    let (mut agg, mut seen_outpoints, dropped_set) = with_ledger(services, summary, |ledger| {
        let dropped_set: HashSet<String> = ledger
            .dropped_assets
            .iter()
            .map(|id| normalize_bnt_asset_key(id))
            .collect();
        let mut agg: std::collections::BTreeMap<String, AggBntAsset> = std::collections::BTreeMap::new();
        let mut seen_outpoints: HashSet<String> = HashSet::with_capacity(ledger.rows.len());
        let mut active_by_asset: HashMap<String, Vec<&StoredBntRow>> = HashMap::new();

        // Track every outpoint already represented (including spent rows) in the native ledger
        // so spent ledger rows are never resurrected from a lagging cache, and index active rows
        // once to avoid O(deploys * rows) scans on heavy token accounts.
        for row in &ledger.rows {
            seen_outpoints.insert(normalize_outpoint_key(&row.outpoint));
            if !row.spent && row.basket != "direct-offers" {
                active_by_asset
                    .entry(row.asset_id.to_ascii_lowercase())
                    .or_default()
                    .push(row);
            }
        }

        let mut ipt_beacon_store: Option<IptBeaconStore> = None;
        let mut ipt_proposals: Option<Vec<IptPendingProposal>> = None;

        // 1. Native durable BNT/IPT ledger rows.
        for deploy in &ledger.deploys {
            if dropped_set.contains(&normalize_bnt_asset_key(&deploy.asset_id)) {
                continue;
            }
            let id_low = deploy.asset_id.to_ascii_lowercase();
            let Some(active_rows) = active_by_asset.get(&id_low) else {
                continue;
            };
            if active_rows.is_empty() {
                continue;
            }
            let balance: u128 = active_rows
                .iter()
                .filter(|r| r.form != "authority")
                .map(|r| r.amount as u128)
                .sum();
            let has_authority = active_rows.iter().any(|r| r.authority);
            let issued = active_rows.iter().find_map(|r| r.issued);
            let (supply_policy, supply_max, supply_size) = if !deploy.fields.auth {
                ("fixed".to_string(), None, None)
            } else if deploy.fields.max.is_none() && deploy.fields.size.is_none() {
                ("open".to_string(), None, None)
            } else {
                (
                    "capped".to_string(),
                    deploy.fields.max.map(|m| m.to_string()),
                    deploy.fields.size.map(|s| s.to_string()),
                )
            };
            let (ipt_phase, ipt_status, ipt_pending_count, ipt_is_issuer, ipt_beacon_tip) =
                if deploy.fields.mode == BntMode::Countersign || deploy.countersigned {
                    let beacons = ipt_beacon_store
                        .get_or_insert_with(|| load_ipt_beacon_store(services, summary));
                    let proposals = ipt_proposals
                        .get_or_insert_with(|| load_pending_ipt_proposals(services, summary));
                    compute_ipt_snapshot_status_with_stores(summary, deploy, beacons, proposals)
                } else {
                    (None, None, 0, false, None)
                };
            agg.insert(
                id_low.clone(),
                AggBntAsset {
                    asset_id: id_low,
                    kind: deploy.fields.kind.as_str().to_string(),
                    mode: deploy.fields.mode.as_str().to_string(),
                    sym: deploy.fields.sym.clone(),
                    name: deploy.fields.name.clone(),
                    dec: deploy.fields.dec.unwrap_or(0),
                    collection: deploy.fields.col.clone(),
                    issuers: deploy.fields.iss.clone(),
                    balance,
                    outputs: active_rows.len(),
                    authority: has_authority,
                    deploy: format!("{}_{}", deploy.txid, deploy.vout),
                    image_url: bnt_activity_image_url(&deploy.fields),
                    supply_policy,
                    supply_max,
                    supply_size,
                    supply_issued_units: issued.map(|i| i.units.to_string()),
                    supply_issued_members: issued.map(|i| i.members.to_string()),
                    ipt_phase,
                    ipt_status,
                    ipt_pending_count,
                    ipt_is_issuer,
                    ipt_beacon_tip,
                },
            );
        }
        (agg, seen_outpoints, dropped_set)
    });

    let mut recovered_deploys: Vec<StoredBntDeploy> = Vec::new();
    let engine_has_state = services
        .engine
        .has_wallet_state(&summary.account_id, summary.generation)
        .unwrap_or(false);
    let engine_bnt_rows = if engine_has_state {
        services
            .engine
            .list_all_bnt_basket_utxos_sync(&summary.account_id, summary.generation)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let toolbox_bnt_rows = services
        .toolbox
        .open_if_exists(&summary.toolbox_db_name)
        .ok()
        .flatten()
        .map(|tb| tb.read_bnt_outputs())
        .unwrap_or_default();
    with_ledger(services, summary, |ledger| {
        // Recover deploy metadata from any BNT/IPT UTXO (including spent deploy outputs)
    // across AccountStore and legacy ToolboxDb so BRC-39 / internalized BNT & IPT items
    // keep their name, issuer identity key, icon image, and embedded GLB model.
    let mut maybe_recover_deploy = |txid: &str, vout: u32, script_bytes: Option<&[u8]>| {
        if let Some(ParsedBntScript::Deploy {
            mode,
            supply,
            fields,
            ..
        }) = script_bytes.and_then(parse_bnt_script_output)
        {
            if txid.len() == 64 && vout <= u8::MAX as u32 {
                if let Ok(aid) = bnt_asset_id(txid, vout as u8) {
                    let aid40_low = aid.to_ascii_lowercase();
                    let ipt_id = format!("{}_{}", txid.to_ascii_lowercase(), vout);
                    let exists_in_ledger = ledger
                        .deploys
                        .iter()
                        .any(|d| deploy_matches_asset_id(d, &aid40_low) || deploy_matches_asset_id(d, &ipt_id));
                    let exists_in_recovered = recovered_deploys
                        .iter()
                        .any(|d| deploy_matches_asset_id(d, &aid40_low) || deploy_matches_asset_id(d, &ipt_id));
                    if !exists_in_ledger && !exists_in_recovered {
                        let is_ipt = mode == BntMode::Countersign;
                        let canonical_id = if is_ipt { ipt_id } else { aid40_low };
                        recovered_deploys.push(StoredBntDeploy {
                            asset_id: canonical_id,
                            txid: txid.to_ascii_lowercase(),
                            vout,
                            countersigned: is_ipt,
                            phase: if is_ipt {
                                Some("active".to_string())
                            } else {
                                None
                            },
                            release_custody: if is_ipt {
                                Some("issuer-only".to_string())
                            } else {
                                None
                            },
                            fields,
                            supply,
                            created_at_ms: 0,
                        });
                    }
                }
            }
        }
    };
    for (utxo, script_bytes) in &engine_bnt_rows {
        maybe_recover_deploy(&utxo.txid, utxo.vout, script_bytes.as_deref());
    }
    for row in &toolbox_bnt_rows {
        maybe_recover_deploy(&row.txid, row.vout, row.locking_script.as_deref());
    }
    let mut combined_deploys: std::collections::HashMap<String, &StoredBntDeploy> =
        std::collections::HashMap::new();
    for d in ledger.deploys.iter().chain(recovered_deploys.iter()) {
        let id_low = d.asset_id.to_ascii_lowercase().replace('.', "_");
        combined_deploys.entry(id_low).or_insert(d);
        if d.txid.len() == 64 {
            let ipt_id = format!("{}_{}", d.txid.to_ascii_lowercase(), d.vout);
            combined_deploys.entry(ipt_id).or_insert(d);
            if d.vout <= u8::MAX as u32 {
                if let Ok(aid40) = bnt_asset_id(&d.txid, d.vout as u8) {
                    combined_deploys.entry(aid40.to_ascii_lowercase()).or_insert(d);
                }
            }
        }
    }

    // 2. AccountStore SQLite UTXOs across all BNT/IPT baskets (BRC-39/BRC-38 restores,
    //    BRC-100 `internalizeAction`, or external writes not mirrored in durable ledger).
    for (utxo, script_bytes) in &engine_bnt_rows {
        let norm = normalize_outpoint_key(&utxo.outpoint);
        if !seen_outpoints.insert(norm) {
            continue;
        }
        if !matches!(
            utxo.state,
            handcash_storage::UtxoState::Spendable
                | handcash_storage::UtxoState::Reserved
                | handcash_storage::UtxoState::UnconfirmedChange
        ) {
            continue;
        }
        merge_discovered_bnt_row(
            &mut agg,
            &combined_deploys,
            &utxo.txid,
            utxo.vout,
            &utxo.basket,
            utxo.derivation_json.as_deref(),
            None,
            &[],
            script_bytes.as_deref(),
        );
    }

    // 3. Legacy ToolboxDb fallback for existing TS Beta wallets (deduplicated against
    //    all ledger and AccountStore outpoints, including spent ones).
    for row in &toolbox_bnt_rows {
        let norm = normalize_outpoint_key(&row.outpoint);
        if !seen_outpoints.insert(norm) {
            continue;
        }
        merge_discovered_bnt_row(
            &mut agg,
            &combined_deploys,
            &row.txid,
            row.vout,
            &row.basket,
            None,
            Some(row.custom_instructions.as_str()),
            &row.tags,
            row.locking_script.as_deref(),
        );
    }
    });

    let mut out: Vec<SnapshotBntAsset> = agg
        .into_values()
        .filter(|a| {
            a.outputs > 0
                && (a.balance > 0 || a.authority)
                && !dropped_set.contains(&normalize_bnt_asset_key(&a.asset_id))
        })
        .map(AggBntAsset::into_snapshot)
        .collect();
    out.sort_by(|a, b| {
        let la = a
            .sym
            .as_deref()
            .or(a.name.as_deref())
            .unwrap_or(a.asset_id.as_str())
            .to_ascii_lowercase();
        let lb = b
            .sym
            .as_deref()
            .or(b.name.as_deref())
            .unwrap_or(b.asset_id.as_str())
            .to_ascii_lowercase();
        la.cmp(&lb).then_with(|| a.asset_id.cmp(&b.asset_id))
    });
    out
}

pub fn list_bnt_assets(services: &AppServices, summary: &SessionSummary) -> BridgeReply {
    let holdings = read_bnt_assets_for_snapshot(services, summary);
    let mut assets = Vec::with_capacity(holdings.len());
    for a in holdings {
        let mut supply = json!({ "policy": a.supply_policy });
        if let Some(ref m) = a.supply_max {
            supply["max"] = Value::String(m.clone());
        }
        if let Some(ref sz) = a.supply_size {
            supply["size"] = Value::String(sz.clone());
        }
        if let (Some(ref u), Some(ref mem)) = (&a.supply_issued_units, &a.supply_issued_members) {
            supply["issued"] = json!({
                "units": u,
                "members": mem,
            });
        }
        let mut obj = json!({
            "assetId": a.asset_id,
            "kind": a.kind,
            "mode": a.mode,
            "issuers": a.issuers,
            "balance": a.balance,
            "outputs": a.outputs,
            "authority": a.authority,
            "deploy": a.deploy,
            "supply": supply,
        });
        if let Some(ref sym) = a.sym {
            obj["sym"] = Value::String(sym.clone());
        }
        if let Some(ref name) = a.name {
            obj["name"] = Value::String(name.clone());
        }
        if a.dec > 0 {
            obj["dec"] = Value::from(a.dec);
        }
        if let Some(ref col) = a.collection {
            obj["collection"] = Value::String(col.clone());
        }
        if let Some(ref img) = a.image_url {
            obj["imageUrl"] = Value::String(img.clone());
        }
        assets.push(obj);
    }
    BridgeReply {
        status: 200,
        body: json!({ "assets": assets }).to_string(),
    }
}

#[derive(Debug, Clone)]
enum UnlockChunk {
    Op0,
    Op1,
    Data(Vec<u8>),
}

fn read_unlock_chunks(script: &[u8]) -> Option<Vec<UnlockChunk>> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < script.len() {
        let op = script[pos];
        if op == OP_0 {
            pos += 1;
            out.push(UnlockChunk::Op0);
        } else if op == OP_1 {
            pos += 1;
            out.push(UnlockChunk::Op1);
        } else {
            let data = read_script_push(script, &mut pos)?;
            out.push(UnlockChunk::Data(data.to_vec()));
        }
        if out.len() > 32 {
            return None;
        }
    }
    Some(out)
}

fn verify_bnt_ecdsa_sig(
    tx: &handcash_bitcoin::tx::Transaction,
    vin: usize,
    prev_script: &[u8],
    prev_satoshis: u64,
    pubkey: &[u8; 33],
    sig_with_hash_type: &[u8],
    require_all_forkid: bool,
) -> Result<(), String> {
    if sig_with_hash_type.len() < 9 {
        return Err("signature too short".into());
    }
    let Some(&last_byte) = sig_with_hash_type.last() else {
        return Err("signature too short".into());
    };
    let hash_type = last_byte as u32;
    if (hash_type & 0x40) == 0 {
        return Err("signature missing SIGHASH_FORKID".into());
    }
    if require_all_forkid && hash_type != 0x41 {
        return Err(format!("expected SIGHASH_ALL|FORKID (0x41), got 0x{hash_type:02x}"));
    }
    let digest = handcash_bitcoin::signer::bip143_sighash(
        tx,
        vin,
        prev_script,
        prev_satoshis,
        hash_type,
    )
    .map_err(|e| format!("bip143 sighash failed: {e}"))?;
    let der = &sig_with_hash_type[..sig_with_hash_type.len() - 1];
    if !handcash_primitives::keys::verify_ecdsa_der(pubkey, &digest, der).unwrap_or(false) {
        return Err("ECDSA signature verification failed".into());
    }
    Ok(())
}

fn verify_multisig_sigs(
    tx: &handcash_bitcoin::tx::Transaction,
    vin: usize,
    prev_script: &[u8],
    prev_satoshis: u64,
    keys: &[[u8; 33]],
    m: u32,
    sigs: &[&[u8]],
    require_all_forkid: bool,
) -> Result<(), String> {
    if sigs.len() != m as usize {
        return Err(format!("expected {m} multisig signatures, got {}", sigs.len()));
    }
    let mut key_idx = 0usize;
    for sig in sigs {
        let mut matched = false;
        while key_idx < keys.len() {
            let ok = verify_bnt_ecdsa_sig(
                tx,
                vin,
                prev_script,
                prev_satoshis,
                &keys[key_idx],
                sig,
                require_all_forkid,
            )
            .is_ok();
            key_idx += 1;
            if ok {
                matched = true;
                break;
            }
        }
        if !matched {
            return Err("multisig verification failed".into());
        }
    }
    Ok(())
}

/// Verify a BRC-255 / BRC-253 unlocking script against `prev_script` and `prev_satoshis` (`HC-S18-02`).
pub(crate) fn verify_bnt_input_sig(
    tx: &handcash_bitcoin::tx::Transaction,
    vin: usize,
    prev_script: &[u8],
    prev_satoshis: u64,
    holder: &[u8; 33],
    rules: &ParsedBntRules,
) -> Result<(), String> {
    let chunks = read_unlock_chunks(&tx.inputs[vin].unlocking_script)
        .ok_or_else(|| format!("input {vin}: non-canonical unlocking script"))?;
    match rules {
        ParsedBntRules::Open => {
            if chunks.len() != 1 {
                return Err(format!("input {vin}: open BNT unlock requires 1 signature"));
            }
            let UnlockChunk::Data(sig) = &chunks[0] else {
                return Err(format!("input {vin}: open BNT unlock missing signature bytes"));
            };
            verify_bnt_ecdsa_sig(tx, vin, prev_script, prev_satoshis, holder, sig, false)
        }
        ParsedBntRules::Countersign {
            issuer_m,
            issuer_keys,
            release,
        } => {
            if chunks.len() < 3 {
                return Err(format!("input {vin}: countersigned IPT unlock too short"));
            }
            let Some(UnlockChunk::Data(holder_sig)) = chunks.last() else {
                return Err(format!("input {vin}: missing holder signature"));
            };
            verify_bnt_ecdsa_sig(tx, vin, prev_script, prev_satoshis, holder, holder_sig, false)?;
            let branch = &chunks[chunks.len() - 2];
            let prefix = &chunks[..chunks.len() - 2];
            match branch {
                UnlockChunk::Op1 => {
                    // Issuer branch (`OP_1`).
                    if issuer_keys.len() == 1 && *issuer_m == 1 {
                        if prefix.len() != 1 {
                            return Err(format!("input {vin}: single-issuer unlock requires 1 sig"));
                        }
                        let UnlockChunk::Data(isig) = &prefix[0] else {
                            return Err(format!("input {vin}: invalid issuer signature"));
                        };
                        verify_bnt_ecdsa_sig(
                            tx,
                            vin,
                            prev_script,
                            prev_satoshis,
                            &issuer_keys[0],
                            isig,
                            true,
                        )
                    } else {
                        if prefix.is_empty() || !matches!(prefix[0], UnlockChunk::Op0) {
                            return Err(format!("input {vin}: issuer multisig missing OP_0 dummy"));
                        }
                        let mut sigs = Vec::with_capacity(prefix.len() - 1);
                        for c in &prefix[1..] {
                            let UnlockChunk::Data(b) = c else {
                                return Err(format!("input {vin}: invalid issuer multisig sig"));
                            };
                            sigs.push(b.as_slice());
                        }
                        verify_multisig_sigs(
                            tx,
                            vin,
                            prev_script,
                            prev_satoshis,
                            issuer_keys,
                            *issuer_m,
                            &sigs,
                            true,
                        )
                    }
                }
                UnlockChunk::Op0 => {
                    // Release branch (`OP_0`).
                    match release {
                        ParsedBntRelease::Hash(expected_hash) => {
                            if prefix.len() != 1 {
                                return Err(format!("input {vin}: hash release requires 1 preimage"));
                            }
                            let UnlockChunk::Data(preimage) = &prefix[0] else {
                                return Err(format!("input {vin}: invalid release preimage"));
                            };
                            if hash160(preimage) != *expected_hash {
                                return Err(format!("input {vin}: release preimage hash mismatch"));
                            }
                            Ok(())
                        }
                        ParsedBntRelease::Keys { k, keys } => {
                            if prefix.is_empty() || !matches!(prefix[0], UnlockChunk::Op0) {
                                return Err(format!("input {vin}: release multisig missing OP_0 dummy"));
                            }
                            let mut sigs = Vec::with_capacity(prefix.len() - 1);
                            for c in &prefix[1..] {
                                let UnlockChunk::Data(b) = c else {
                                    return Err(format!("input {vin}: invalid release multisig sig"));
                                };
                                sigs.push(b.as_slice());
                            }
                            verify_multisig_sigs(
                                tx,
                                vin,
                                prev_script,
                                prev_satoshis,
                                keys,
                                *k,
                                &sigs,
                                false,
                            )
                        }
                    }
                }
                _ => Err(format!("input {vin}: invalid IPT branch selector")),
            }
        }
    }
}

/// Verify BRC-255 §3: at least one input of the deploy tx spends an issuer coin locked to the
/// derived issuer clause key(s), signed `SIGHASH_ALL|FORKID` (`HC-S18-02`, `HC-S18-03`).
pub(crate) fn verify_deploy_signed_by_issuer(
    tx: &handcash_bitcoin::tx::Transaction,
    txs_by_id: &std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
    fields: &BntDeployFields,
) -> Result<(), String> {
    let issuer_keys = derived_issuer_clause_keys(fields).map_err(|r| r.message)?;
    let expected_lock = if issuer_keys.len() == 1 && fields.m == 1 {
        p2pk_lock(&issuer_keys[0])
    } else {
        multisig_lock(fields.m, &issuer_keys).map_err(|r| r.message)?
    };
    for (vin, inp) in tx.inputs.iter().enumerate() {
        let pid = inp.prev_txid.trim().to_ascii_lowercase();
        let Some(parent) = txs_by_id.get(&pid) else {
            continue;
        };
        let Some(prev_out) = parent.outputs.get(inp.prev_vout as usize) else {
            continue;
        };
        if prev_out.locking_script != expected_lock || prev_out.satoshis < 1 {
            continue;
        }
        let Some(chunks) = read_unlock_chunks(&inp.unlocking_script) else {
            continue;
        };
        let sig_ok = if issuer_keys.len() == 1 && fields.m == 1 {
            matches!(chunks.as_slice(), [UnlockChunk::Data(sig)] if verify_bnt_ecdsa_sig(
                tx,
                vin,
                &prev_out.locking_script,
                prev_out.satoshis,
                &issuer_keys[0],
                sig,
                true,
            ).is_ok())
        } else if !chunks.is_empty() && matches!(chunks[0], UnlockChunk::Op0) {
            let sigs: Option<Vec<&[u8]>> = chunks[1..]
                .iter()
                .map(|c| match c {
                    UnlockChunk::Data(b) => Some(b.as_slice()),
                    _ => None,
                })
                .collect();
            sigs.is_some_and(|s| {
                verify_multisig_sigs(
                    tx,
                    vin,
                    &prev_out.locking_script,
                    prev_out.satoshis,
                    &issuer_keys,
                    fields.m,
                    &s,
                    true,
                )
                .is_ok()
            })
        } else {
            false
        };
        if sig_ok {
            return Ok(());
        }
    }
    Err("INVALID: deploy tx has no input signed ALL|FORKID by issuer key(s)".into())
}

#[derive(Debug, Clone)]
pub(crate) struct VerifiedBntDeploy {
    pub asset_id: String,
    pub supply: u64,
    pub fields: BntDeployFields,
    pub rules: ParsedBntRules,
}

/// Verify a BRC-255/253 deploy output (`HC-S18-02`, `HC-S18-03`, `HC-S18-10`).
pub(crate) fn verify_bnt_deploy_tx(
    deploy_tx: &handcash_bitcoin::tx::Transaction,
    deploy_vout: u32,
    txs_by_id: &std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
) -> Result<VerifiedBntDeploy, String> {
    let d_out = deploy_tx
        .outputs
        .get(deploy_vout as usize)
        .ok_or_else(|| "INVALID: deploy vout out of range".to_string())?;
    if d_out.satoshis < 1 {
        return Err("INVALID: deploy output carries 0 satoshis".into());
    }
    let Some(ParsedBntScript::Deploy {
        supply,
        fields,
        rules,
        ..
    }) = parse_bnt_script_output(&d_out.locking_script)
    else {
        return Err("INVALID: deploy output is not a canonical BRC-255 deploy script".into());
    };
    verify_deploy_signed_by_issuer(deploy_tx, txs_by_id, &fields)?;
    let txid = deploy_tx
        .txid_hex()
        .map_err(|_| "INVALID: cannot hash deploy tx".to_string())?;
    let asset_id = bnt_asset_id(&txid, deploy_vout as u8).map_err(|r| format!("INVALID: {}", r.message))?;
    Ok(VerifiedBntDeploy {
        asset_id,
        supply,
        fields,
        rules,
    })
}

/// Verify one BRC-255 §4 transaction hop (closure, conservation, mint caps, item uniqueness,
/// real satoshis >= 1, and ECDSA input signatures) and return parent txids of asset inputs (`HC-S18-02`).
pub(crate) fn verify_bnt_tx_hop(
    tx: &handcash_bitcoin::tx::Transaction,
    deploy_txid: &str,
    deploy_vout: u32,
    deploy: &VerifiedBntDeploy,
    txs_by_id: &std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
) -> Result<Vec<String>, String> {
    let mut in_amount: u128 = 0;
    let mut in_authorities: usize = 0;
    let mut in_issued: Option<BntIssued> = None;
    let mut asset_input_parents: Vec<String> = Vec::new();
    let capped = deploy.fields.max.is_some() || deploy.fields.size.is_some();

    for (vin, inp) in tx.inputs.iter().enumerate() {
        let pid = inp.prev_txid.trim().to_ascii_lowercase();
        let Some(parent) = txs_by_id.get(&pid) else {
            continue;
        };
        let Some(prev_out) = parent.outputs.get(inp.prev_vout as usize) else {
            return Err(format!("INVALID: input {vin} references out-of-range parent vout"));
        };
        let Some(parsed) = parse_bnt_script_output(&prev_out.locking_script) else {
            continue;
        };
        match parsed {
            ParsedBntScript::Deploy {
                supply,
                fields,
                holder,
                rules,
                ..
            } => {
                if pid != deploy_txid || inp.prev_vout != deploy_vout {
                    continue;
                }
                if prev_out.satoshis < 1 {
                    return Err(format!("INVALID: input {vin} parent deploy carries 0 satoshis"));
                }
                if rules != deploy.rules {
                    return Err(format!("INVALID: input {vin} deploy clause rules mismatch"));
                }
                verify_bnt_input_sig(tx, vin, &prev_out.locking_script, prev_out.satoshis, &holder, &rules)
                    .map_err(|e| format!("INVALID: {e}"))?;
                in_amount = in_amount.saturating_add(supply as u128);
                if fields.auth {
                    in_authorities += 1;
                    if capped {
                        in_issued = Some(BntIssued {
                            units: supply,
                            members: 0,
                        });
                    }
                }
                asset_input_parents.push(pid);
            }
            ParsedBntScript::Held {
                asset_id,
                amount,
                holder,
                rules,
                ..
            } => {
                if asset_id != deploy.asset_id {
                    continue;
                }
                if prev_out.satoshis < 1 {
                    return Err(format!("INVALID: input {vin} parent held output carries 0 satoshis"));
                }
                if rules != deploy.rules {
                    return Err(format!("INVALID: input {vin} spends asset under mismatched clause"));
                }
                verify_bnt_input_sig(tx, vin, &prev_out.locking_script, prev_out.satoshis, &holder, &rules)
                    .map_err(|e| format!("INVALID: {e}"))?;
                in_amount = in_amount.saturating_add(amount as u128);
                asset_input_parents.push(pid);
            }
            ParsedBntScript::Authority {
                asset_id,
                issued,
                holder,
                rules,
                ..
            } => {
                if asset_id != deploy.asset_id {
                    continue;
                }
                if prev_out.satoshis < 1 {
                    return Err(format!("INVALID: input {vin} parent authority carries 0 satoshis"));
                }
                if rules != deploy.rules {
                    return Err(format!("INVALID: input {vin} authority clause mismatch"));
                }
                verify_bnt_input_sig(tx, vin, &prev_out.locking_script, prev_out.satoshis, &holder, &rules)
                    .map_err(|e| format!("INVALID: {e}"))?;
                in_authorities += 1;
                in_issued = issued;
                asset_input_parents.push(pid);
            }
        }
    }

    let aid_bytes = decode_hex(&deploy.asset_id).map_err(|_| "INVALID: bad asset id".to_string())?;
    let mut bnt_prefix = Vec::with_capacity(24);
    bnt_prefix.push(23);
    bnt_prefix.extend_from_slice(BNT_MARKER);
    bnt_prefix.extend_from_slice(&aid_bytes);
    let mut ipt_prefix = Vec::with_capacity(24);
    ipt_prefix.push(23);
    ipt_prefix.extend_from_slice(IPT_MARKER);
    ipt_prefix.extend_from_slice(&aid_bytes);

    let mut out_amount: u128 = 0;
    let mut out_authorities: usize = 0;
    let mut out_issued: Option<BntIssued> = None;
    let mut asset_outputs_count: usize = 0;

    for (vout, out) in tx.outputs.iter().enumerate() {
        let marked = out.locking_script.starts_with(&bnt_prefix)
            || out.locking_script.starts_with(&ipt_prefix);
        let parsed = parse_bnt_script_output(&out.locking_script);
        if matches!(parsed, Some(ParsedBntScript::Deploy { .. })) || !marked {
            continue;
        }
        let Some(parsed) = parsed else {
            return Err(format!("INVALID: output {vout} names asset {} with non-canonical script", deploy.asset_id));
        };
        if out.satoshis < 1 {
            return Err(format!("INVALID: output {vout} carries 0 satoshis"));
        }
        match parsed {
            ParsedBntScript::Held { amount, rules, .. } => {
                if rules != deploy.rules {
                    return Err(format!("INVALID: output {vout} clause rules mismatch"));
                }
                out_amount = out_amount.saturating_add(amount as u128);
                asset_outputs_count += 1;
            }
            ParsedBntScript::Authority { issued, rules, .. } => {
                if rules != deploy.rules {
                    return Err(format!("INVALID: output {vout} authority clause rules mismatch"));
                }
                if capped != issued.is_some() {
                    return Err(format!("INVALID: output {vout} capped authority issued-count mismatch"));
                }
                out_authorities += 1;
                out_issued = issued;
                asset_outputs_count += 1;
            }
            ParsedBntScript::Deploy { .. } => {}
        }
    }

    if asset_input_parents.is_empty() && asset_outputs_count == 0 {
        return Err("INVALID: transaction is unrelated to asset".into());
    }
    if asset_input_parents.is_empty() {
        return Err("INVALID: conjured asset outputs without spending asset inputs".into());
    }
    if in_authorities > 1 || out_authorities > 1 {
        return Err("INVALID: multiple authority inputs or outputs".into());
    }
    if out_authorities > 0 && in_authorities == 0 {
        return Err("INVALID: authority written without spending an authority".into());
    }
    let mints = in_authorities > 0;
    if mints {
        if out_amount < in_amount {
            return Err(format!("INVALID: mint transaction drops supply ({out_amount} < {in_amount})"));
        }
    } else if out_amount != in_amount {
        return Err(format!("INVALID: token conservation violated ({out_amount} != {in_amount})"));
    }
    if capped && mints {
        let before = in_issued
            .ok_or_else(|| "INVALID: capped authority input missing issued counter".to_string())?;
        let delta = out_amount - in_amount;
        let next_units = (before.units as u128)
            .checked_add(delta)
            .and_then(|v| u64::try_from(v).ok())
            .ok_or_else(|| "INVALID: minted units overflow".to_string())?;
        if let Some(max) = deploy.fields.max {
            if next_units > max {
                return Err(format!("INVALID: minted units {next_units} exceed cap {max}"));
            }
        }
        if let Some(written) = out_issued {
            if written.units != next_units {
                return Err(format!("INVALID: authority issued units {} != expected {next_units}", written.units));
            }
        }
    }
    if deploy.fields.kind == BntKind::Item && out_amount != 1 {
        return Err(format!("INVALID: item transfer must conserve exactly 1 unit, got {out_amount}"));
    }
    Ok(asset_input_parents)
}

/// Walk full BRC-255 ancestry from `subject_txid` back to `(deploy_txid, deploy_vout)`,
/// verifying deploy issuer signature, exact scripts/clauses, input signatures, and token
/// conservation at every hop (`HC-S18-02`).
pub(crate) fn walk_bnt_ancestry(
    subject_txid: &str,
    deploy_txid: &str,
    deploy_vout: u32,
    txs_by_id: &std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
) -> Result<VerifiedBntDeploy, String> {
    const MAX_WALK: usize = 2048;
    let deploy_tx = txs_by_id
        .get(deploy_txid)
        .ok_or_else(|| "RETRY: deploy transaction missing from BNT delivery".to_string())?;
    let verified_deploy = verify_bnt_deploy_tx(deploy_tx, deploy_vout, txs_by_id)?;
    let mut queue = std::collections::VecDeque::new();
    let mut visited: HashSet<String> = HashSet::new();
    queue.push_back(subject_txid.to_ascii_lowercase());
    while let Some(cur_id) = queue.pop_front() {
        if cur_id == deploy_txid {
            continue;
        }
        if !visited.insert(cur_id.clone()) {
            continue;
        }
        if visited.len() > MAX_WALK {
            return Err("INVALID: BNT ancestry exceeds walk limit".into());
        }
        let tx = txs_by_id
            .get(&cur_id)
            .ok_or_else(|| format!("INVALID: missing ancestor transaction {cur_id}"))?;
        let parents = verify_bnt_tx_hop(tx, deploy_txid, deploy_vout, &verified_deploy, txs_by_id)?;
        for p in parents {
            if p != deploy_txid && !visited.contains(&p) {
                queue.push_back(p);
            }
        }
    }
    Ok(verified_deploy)
}

/// Ingest an inbound BRC-255/BRC-253 transfer wire message (`{"v":1,"t":"transfer",...}`)
/// delivered via BRC-33 messagebox (`BNT_BOX = "bnt"`), wire-compatible with
/// `src/wallet/bnt/wallet.ts:ingestTransfer`.
/// Enforces BEEF SPV verification, full ancestry walk to issuer-signed deploy, token conservation,
/// exact canonical scripts/DAG-CBOR, and real output satoshis (`HC-S18-02`, `HC-S18-10`).
pub fn ingest_inbound_bnt_transfer_wire(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender_ik: &str,
    wire_json: &str,
) -> Result<bool, String> {
    let res = ingest_inbound_bnt_transfer_wire_inner(services, summary, deriver, sender_ik, wire_json);
    if let Err(ref err) = res {
        log::warn!(
            "[bnt] ingest_inbound_bnt_transfer_wire rejected (sender={}): {err}",
            sender_ik.trim()
        );
    }
    res
}

fn ingest_inbound_bnt_transfer_wire_inner(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender_ik: &str,
    wire_json: &str,
) -> Result<bool, String> {
    let wire: Value = serde_json::from_str(wire_json)
        .map_err(|_| "INVALID: malformed BNT wire JSON".to_string())?;
    if wire.get("v").and_then(Value::as_u64) != Some(1)
        || wire.get("t").and_then(Value::as_str) != Some("transfer")
    {
        return Err("INVALID: unsupported BNT wire message type".to_string());
    }
    let from = sender_ik.trim().to_ascii_lowercase();
    let wire_sender = wire
        .get("senderIdentityKey")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_compressed_pubkey_hex(&from) || wire_sender != from {
        return Err("INVALID: sender identity mismatch".to_string());
    }
    let asset_id = wire
        .get("asset")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_bnt_asset_id(s))
        .ok_or_else(|| "INVALID: bad assetId".to_string())?;
    let deploy_str = wire
        .get("deploy")
        .and_then(Value::as_str)
        .ok_or_else(|| "INVALID: missing deploy outpoint".to_string())?;
    let deploy_norm = deploy_str.trim().to_ascii_lowercase().replace('.', "_");
    let (deploy_txid, deploy_vout_str) = deploy_norm
        .split_once('_')
        .ok_or_else(|| "INVALID: malformed deploy outpoint".to_string())?;
    let deploy_vout: u32 = deploy_vout_str
        .parse()
        .map_err(|_| "INVALID: bad deploy vout".to_string())?;
    if deploy_txid.len() != 64 || deploy_vout > u8::MAX as u32 {
        return Err("INVALID: invalid deploy coordinates".to_string());
    }
    let expected_asset = bnt_asset_id(deploy_txid, deploy_vout as u8)
        .map_err(|_| "INVALID: bad deploy txid".to_string())?;
    if expected_asset != asset_id {
        return Err("INVALID: deploy outpoint does not match assetId".to_string());
    }
    let outputs_spec = wire
        .get("outputs")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= 64)
        .ok_or_else(|| "INVALID: missing transfer outputs".to_string())?;

    // Require BEEF SPV verification before trusting any inbound BNT/IPT transaction (`HC-S18-02`).
    let beef_b64 = wire
        .get("beef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "INVALID: missing BEEF SPV proof in BNT delivery".to_string())?;
    let beef_bytes = BASE64
        .decode(beef_b64)
        .map_err(|_| "INVALID: malformed base64 BEEF in BNT delivery".to_string())?;
    let beef = handcash_bitcoin::beef::Beef::from_bytes(&beef_bytes)
        .map_err(|e| format!("INVALID: malformed BEEF in BNT delivery: {e}"))?;
    let mut txs_by_id: std::collections::HashMap<String, handcash_bitcoin::tx::Transaction> =
        std::collections::HashMap::new();
    let proof = wire.get("proof");
    let proof_subject_id = proof
        .and_then(|p| p.get("subject"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .or_else(|| beef.atomic_txid.clone().map(|s| s.to_ascii_lowercase()));
    let subject_txid = proof_subject_id
        .ok_or_else(|| "INVALID: missing subject txid in BNT delivery".to_string())?;
    if subject_txid == deploy_txid {
        return Err("INVALID: deploy tx cannot be credited as a transfer".to_string());
    }
    // Enforce unified W1.1 verify_beef_spv against the active anchored header chain (`HC-S18-02`).
    services
        .engine
        .block_on(services.engine.verify_beef_spv_for_active(
            beef_bytes.clone(),
            &subject_txid,
            false,
        ))
        .map_err(|e| format!("INVALID: BNT BEEF SPV verification failed: {e}"))?;
    let mut history_beef = beef.clone();
    for entry in beef.txs.into_values() {
        if let Some(tx) = entry.tx {
            if let Ok(tid) = tx.txid_hex() {
                txs_by_id.insert(tid, tx);
            }
        }
    }
    // Also hydrate optional deploy/ancestor EF txs from `proof` and crawl missing
    // BNT/IPT ancestry from local storage and network (mirroring BRC-150).
    if let Some(p) = proof {
        for field in ["txs", "deploys"] {
            if let Some(arr) = p.get(field).and_then(Value::as_array) {
                for hex_val in arr.iter().take(256) {
                    let Some(hex_str) = hex_val.as_str() else {
                        continue;
                    };
                    let Ok(raw) = decode_hex(hex_str.trim()) else {
                        continue;
                    };
                    let parsed_tx = handcash_bitcoin::tx::Transaction::from_ef_bytes(&raw)
                        .or_else(|_| handcash_bitcoin::tx::Transaction::from_bytes(&raw));
                    if let Ok(tx) = parsed_tx {
                        if let Ok(raw_tx) = tx.to_bytes() {
                            let _ = history_beef.merge_raw_tx(&raw_tx);
                        }
                        if let Ok(tid) = tx.txid_hex() {
                            txs_by_id.entry(tid).or_insert(tx);
                        }
                    }
                }
            }
        }
    }
    crawl_bnt_ancestry_into(
        services,
        summary,
        &subject_txid,
        deploy_txid,
        &asset_id,
        &mut txs_by_id,
        &mut history_beef,
    );

    let subject_tx = txs_by_id
        .get(&subject_txid)
        .cloned()
        .ok_or_else(|| "INVALID: subject transaction missing from BNT delivery".to_string())?;

    // Walk full BRC-255 ancestry from subject_tx back to issuer-signed deploy, enforcing
    // token conservation, exact scripts/clauses, real satoshis >= 1, and signatures (`HC-S18-02`).
    let verified_deploy = walk_bnt_ancestry(&subject_txid, deploy_txid, deploy_vout, &txs_by_id)?;
    if verified_deploy.asset_id != asset_id {
        return Err("INVALID: verified deploy assetId mismatch".to_string());
    }

    let ledger = load_ledger(services, summary);
    let deploy_record = ledger
        .deploys
        .iter()
        .find(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
        .cloned()
        .unwrap_or_else(|| StoredBntDeploy {
            asset_id: asset_id.clone(),
            txid: deploy_txid.to_string(),
            vout: deploy_vout,
            countersigned: verified_deploy.fields.mode == BntMode::Countersign,
            phase: if verified_deploy.fields.mode == BntMode::Countersign {
                Some("active".to_string())
            } else {
                None
            },
            release_custody: if verified_deploy.fields.mode == BntMode::Countersign {
                Some("issuer-only".to_string())
            } else {
                None
            },
            fields: verified_deploy.fields.clone(),
            supply: verified_deploy.supply,
            created_at_ms: now_ms(),
        });

    // Verify every claimed output belongs to this asset and derives our holder pubkey.
    let is_self_sender = from.eq_ignore_ascii_case(&summary.identity_key);
    let counterparty = if is_self_sender {
        Counterparty::SelfParty
    } else {
        Counterparty::parse(Some(from.as_str()), true)
    };
    let proto = if deploy_record.fields.mode == BntMode::Countersign {
        "ipt holder"
    } else {
        "bnt holder"
    };
    let mut verified_rows: Vec<(u32, u64, String, u64, bool, Option<BntIssued>, Vec<u8>, String, String)> =
        Vec::new();
    let mut seen_vouts = HashSet::new();
    for spec in outputs_spec {
        let vout = spec
            .get("vout")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| "INVALID: bad output vout".to_string())?;
        if !seen_vouts.insert(vout) {
            return Err("INVALID: duplicate output vout".to_string());
        }
        let prefix = spec
            .get("derivationPrefix")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .ok_or_else(|| "INVALID: missing derivationPrefix".to_string())?
            .to_string();
        let suffix = spec
            .get("derivationSuffix")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .ok_or_else(|| "INVALID: missing derivationSuffix".to_string())?
            .to_string();
        let tx_out = subject_tx
            .outputs
            .get(vout as usize)
            .ok_or_else(|| "INVALID: output vout out of range".to_string())?;
        if tx_out.satoshis < 1 {
            return Err("INVALID: output carries 0 satoshis".to_string());
        }
        let parsed = parse_bnt_script_output(&tx_out.locking_script)
            .ok_or_else(|| "INVALID: output is not a valid BNT script".to_string())?;
        let (form, amount, authority, issued, script_mode, script_asset, script_holder, script_rules) = match parsed {
            ParsedBntScript::Held {
                mode,
                asset_id: aid,
                amount,
                holder,
                rules,
            } => ("held".to_string(), amount, false, None, mode, aid, holder, rules),
            ParsedBntScript::Authority {
                mode,
                asset_id: aid,
                issued,
                holder,
                rules,
            } => ("authority".to_string(), 0, true, issued, mode, aid, holder, rules),
            ParsedBntScript::Deploy { .. } => {
                return Err("INVALID: deploy output in transfer delivery".to_string());
            }
        };
        if script_asset != asset_id || script_mode != deploy_record.fields.mode || script_rules != verified_deploy.rules {
            return Err("INVALID: output asset, mode, or clause rules mismatch".to_string());
        }
        let key_id = format!("{prefix} {suffix}");
        let expected_holder = deriver
            .derive_public_key((2, proto), &key_id, counterparty.clone(), true)
            .map_err(|e| format!("INVALID: holder key derivation failed: {e}"))?;
        if expected_holder != script_holder {
            return Err("INVALID: holder key does not match derived key".to_string());
        }
        verified_rows.push((
            vout,
            tx_out.satoshis,
            form,
            amount,
            authority,
            issued,
            tx_out.locking_script.clone(),
            prefix,
            suffix,
        ));
    }

    let basket = bnt_basket(deploy_record.fields.kind, deploy_record.fields.mode);
    let existing_ops: HashSet<String> = ledger
        .rows
        .iter()
        .map(|r| normalize_outpoint_key(&r.outpoint))
        .collect();
    let mut added_count = 0usize;
    let mut total_received: u64 = 0;

    let mut new_rows: Vec<(String, StoredBntRow)> = Vec::new();
    for (vout, out_satoshis, form, amount, authority, issued, script_bytes, prefix, suffix) in verified_rows {
        let outpoint = format!("{subject_txid}.{vout}");
        let norm_op = normalize_outpoint_key(&outpoint);
        if existing_ops.contains(&norm_op) {
            continue;
        }
        let desc = format!(
            "{} {} {form}",
            if deploy_record.fields.mode == BntMode::Countersign {
                "IPT"
            } else {
                "BNT"
            },
            deploy_record.fields.kind.as_str()
        );
        let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: outpoint.clone(),
                txid: subject_txid.clone(),
                vout,
                satoshis: out_satoshis,
                basket: basket.to_string(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    Some(&asset_id),
                    &deploy_record.fields,
                    &form,
                    amount,
                    &prefix,
                    &suffix,
                    &from,
                    &desc,
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(script_bytes.clone()),
        ));
        new_rows.push((
            norm_op,
            StoredBntRow {
                outpoint: outpoint.clone(),
                txid: subject_txid.clone(),
                vout,
                satoshis: out_satoshis,
                asset_id: asset_id.clone(),
                basket: basket.to_string(),
                form: form.clone(),
                amount,
                authority,
                issued,
                locking_script_hex: encode_hex(&script_bytes),
                derivation_prefix: prefix,
                derivation_suffix: suffix,
                spent: false,
            },
        ));
        if form != "authority" {
            total_received = total_received.saturating_add(amount);
        }
        added_count += 1;
    }

    if added_count == 0 {
        return Ok(false);
    }

    let persisted = update_ledger(services, summary, |ledger| {
        if !ledger
            .deploys
            .iter()
            .any(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
        {
            ledger.deploys.push(deploy_record.clone());
        }
        let mut added = 0usize;
        for (norm_op, row) in new_rows {
            if ledger
                .rows
                .iter()
                .any(|r| normalize_outpoint_key(&r.outpoint) == norm_op)
            {
                continue;
            }
            ledger.rows.push(row);
            if !is_self_sender {
                ledger.row_senders.insert(norm_op, from.clone());
            }
            added += 1;
        }
        Ok(added)
    })?;
    // Persist the SPV-verified BEEF (and deploy blob when absent) into the local tx store
    // even on idempotent re-delivery (`persisted == 0`) so already-imported wallets self-heal
    // and future spends/P2P transfers of this BNT/IPT output have its parent and history.
    if persisted > 0
        || services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &subject_txid)
            .ok()
            .flatten()
            .is_none()
    {
        let store_beef = history_beef
            .to_atomic_bytes(&subject_txid)
            .unwrap_or_else(|_| beef_bytes.clone());
        let _ = services.engine.block_on(services.engine.upsert_tx_blob(
            &summary.account_id,
            summary.generation,
            subject_txid.clone(),
            "beef".to_string(),
            store_beef,
        ));
    }
    if services
        .engine
        .get_tx_source_bytes(&summary.account_id, summary.generation, deploy_txid)
        .ok()
        .flatten()
        .is_none()
    {
        if let Ok(deploy_blob) = history_beef.to_atomic_bytes(deploy_txid) {
            let _ = services.engine.block_on(services.engine.upsert_tx_blob(
                &summary.account_id,
                summary.generation,
                deploy_txid.to_string(),
                "beef".to_string(),
                deploy_blob,
            ));
        } else if let Some(dtx) = txs_by_id.get(deploy_txid) {
            if let Ok(raw) = dtx.to_bytes() {
                let _ = services.engine.block_on(services.engine.upsert_tx_blob(
                    &summary.account_id,
                    summary.generation,
                    deploy_txid.to_string(),
                    "raw_tx".to_string(),
                    raw,
                ));
            }
        }
    }

    if persisted == 0 {
        return Ok(false);
    }

    let method = if deploy_record.fields.kind == BntKind::Item {
        "receive-collectable"
    } else {
        "receive-token"
    };
    let label = deploy_record
        .fields
        .sym
        .as_deref()
        .or(deploy_record.fields.name.as_deref())
        .unwrap_or("Token");
    let mut item_payload = json!({
        "name": label,
        "symbol": deploy_record.fields.sym.as_deref(),
        "origin": asset_id,
        "tokenId": if deploy_record.fields.kind == BntKind::Token { Value::String(asset_id.clone()) } else { Value::Null },
        "isToken": deploy_record.fields.kind == BntKind::Token,
        "amt": total_received.to_string(),
        "dec": deploy_record.fields.dec.unwrap_or(0),
    });
    if let Some(icon_url) = bnt_activity_image_url(&deploy_record.fields) {
        item_payload["imageUrl"] = Value::String(icon_url.clone());
        item_payload["icon"] = Value::String(icon_url);
    }
    services.record_app_activity(
        summary,
        json!({
            "id": format!("bnt-receive:{subject_txid}"),
            "kind": "earned",
            "method": method,
            "origin": "handcash",
            "txid": subject_txid,
            "sats": 0,
            "status": "complete",
            "description": format!("Received {total_received} {label}"),
            "from": from,
            "at": now_ms(),
            "item": item_payload,
        }),
    );
    Ok(true)
}

// ── Countersigned IPT handlers (`issueCountersignedAsset`, `transferCountersignedAsset`, `retireCountersignedAsset`, `listCountersignedAssets`) ──

pub fn validate_issue_countersigned_args(
    body: &Value,
    identity_key: &str,
) -> Result<ValidatedIssueBnt, BntRefusal> {
    let mut normalized = match body.as_object() {
        Some(map) => map.clone(),
        None => serde_json::Map::new(),
    };
    normalized.insert("mode".to_string(), Value::String("countersign".to_string()));
    let own_ik = identity_key.trim().to_ascii_lowercase();
    if !normalized.contains_key("iss") || normalized.get("iss").is_some_and(Value::is_null) {
        normalized.insert("iss".to_string(), json!([own_ik]));
    }
    if !normalized.contains_key("m") || normalized.get("m").is_some_and(Value::is_null) {
        normalized.insert("m".to_string(), json!(1));
    }
    if !normalized.contains_key("sil") || normalized.get("sil").is_some_and(Value::is_null) {
        normalized.insert("sil".to_string(), json!(BNT_MIN_SILENCE_SECONDS));
    }
    if !normalized.contains_key("bcn") || normalized.get("bcn").is_some_and(Value::is_null) {
        let seed = format!("ipt-beacon:{}:{}", own_ik, now_ms());
        let h = handcash_primitives::encoding::sha256(seed.as_bytes());
        normalized.insert("bcn".to_string(), Value::String(format!("{}_0", encode_hex(&h))));
    }
    let has_rel = normalized.get("rel").is_some_and(|v| !v.is_null());
    let has_relk = normalized.get("relk").is_some_and(|v| !v.is_null());
    if !has_rel && !has_relk {
        // Default release key MUST be disjoint from issuer identity and derived `ipt issuer` key (`HC-S18-07`).
        let default_rel_key = bnt_default_release_key_of(&own_ik)?;
        normalized.insert("relk".to_string(), json!([default_rel_key]));
        normalized.insert("k".to_string(), json!(1));
    }
    validate_issue_bnt_args(&Value::Object(normalized), identity_key)
}

pub fn issue_countersigned_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let mut validated = match validate_issue_countersigned_args(body, &summary.identity_key) {
        Ok(v) => v,
        Err(refusal) => return refusal.to_reply(),
    };
    // When caller did not supply an existing beacon outpoint, create and track a real on-chain
    // `iptbeacon` UTXO first (`HC-S18-06`).
    let caller_provided_bcn = body
        .get("bcn")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if !caller_provided_bcn {
        let beacon_script = match bnt_beacon_lock(&validated.fields) {
            Ok(s) => s,
            Err(refusal) => return refusal.to_reply(),
        };
        let beacon_outputs = vec![handcash_engine::SendOutputSpec {
            locking_script: beacon_script.clone(),
            satoshis: 1,
        }];
        let beacon_new_outputs = vec![handcash_storage::NewOutputSpec {
            vout: 0,
            satoshis: 1,
            basket: IPT_BEACON_BASKET.to_string(),
            is_change: false,
            derivation_json: Some(
                json!({
                    "type": "ipt-beacon",
                    "issuers": validated.fields.iss,
                })
                .to_string(),
            ),
            script_bytes: Some(beacon_script),
        }];
        let beacon_sent = match services
            .engine
            .runtime_handle()
            .block_on(services.create_brc100_action_with_outputs_async(
                beacon_outputs,
                beacon_new_outputs,
                "Create IPT beacon".to_string(),
                origin.clone(),
                true,
                false,
                false,
            )) {
            Ok(res) => res,
            Err(e) => {
                return BridgeReply {
                    status: 400,
                    body: json!({
                        "status": "error",
                        "code": "ACTION_FAILED",
                        "description": format!("Failed to create IPT beacon UTXO: {e}"),
                    })
                    .to_string(),
                }
            }
        };
        validated.fields.bcn = Some(format!("{}_0", beacon_sent.txid));
    }

    let payload = match encode_bnt_payload(&validated.fields) {
        Ok(p) => p,
        Err(refusal) => return refusal.to_reply(),
    };
    let (prefix, suffix) = fresh_derivation("ipt-issue");
    let holder_pub = match derive_holder_pub(deriver, BntMode::Countersign, &prefix, &suffix, None) {
        Ok(p) => p,
        Err(refusal) => return refusal.to_reply(),
    };
    let deploy_script =
        match bnt_deploy_lock(validated.supply, &payload, &validated.fields, &holder_pub) {
            Ok(s) => s,
            Err(refusal) => return refusal.to_reply(),
        };

    let (issuer_txid, issuer_vout, issuer_sats, issuer_priv, issuer_script) =
        match ensure_issuer_coin(services, summary, deriver, BntMode::Countersign, origin.clone()) {
            Ok(v) => v,
            Err(e) => {
                return BridgeReply {
                    status: 400,
                    body: json!({
                        "status": "error",
                        "code": "ACTION_FAILED",
                        "description": e,
                    })
                    .to_string(),
                }
            }
        };

    let label = match validated.fields.kind {
        BntKind::Item => validated
            .fields
            .name
            .clone()
            .unwrap_or_else(|| "item".into()),
        BntKind::Token => format!(
            "{} {}",
            validated.supply,
            validated.fields.sym.as_deref().unwrap_or("tokens")
        ),
    };
    let basket = bnt_basket(validated.fields.kind, BntMode::Countersign);
    let deploy_desc = format!("IPT {} deploy", validated.fields.kind.as_str());
    let outputs = vec![
        handcash_engine::SendOutputSpec {
            locking_script: deploy_script.clone(),
            satoshis: 1,
        },
        handcash_engine::SendOutputSpec {
            locking_script: issuer_script.clone(),
            satoshis: 1,
        },
    ];
    let extra_new_outputs = vec![
        handcash_storage::NewOutputSpec {
            vout: 0,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                None,
                &validated.fields,
                "deploy",
                validated.supply,
                &prefix,
                &suffix,
                &summary.identity_key,
                &deploy_desc,
            )),
            script_bytes: Some(deploy_script.clone()),
        },
        handcash_storage::NewOutputSpec {
            vout: 1,
            satoshis: 1,
            basket: IPT_ISSUER_BASKET.to_string(),
            is_change: false,
            derivation_json: Some(
                json!({
                    "type": "bnt-issuer-coin",
                    "mode": "countersign",
                })
                .to_string(),
            ),
            script_bytes: Some(issuer_script.clone()),
        },
    ];
    let sent = match services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs: vec![handcash_engine::CustomTxInput {
                        txid: issuer_txid.clone(),
                        vout: issuer_vout,
                        satoshis: issuer_sats,
                        auth: handcash_engine::CustomInputAuth::ChecksigAllForkid(issuer_priv),
                        source_beef: None,
                    }],
                    outputs,
                    new_outputs: extra_new_outputs,
                    description: format!("Issue {label} (IPT)"),
                    tx_type: "issue-ipt".to_string(),
                    app_origin: origin.clone(),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    }) {
        Ok(res) => res,
        Err(e) => {
            return BridgeReply {
                status: 400,
                body: json!({
                    "status": "error",
                    "code": "ACTION_FAILED",
                    "description": e,
                })
                .to_string(),
            }
        }
    };

    let asset_id = format!("{}_0", sent.txid);
    let _ = services
        .engine
        .runtime_handle()
        .block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{}.0", sent.txid),
                txid: sent.txid.clone(),
                vout: 0,
                satoshis: 1,
                basket: basket.to_string(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    Some(&asset_id),
                    &validated.fields,
                    "deploy",
                    validated.supply,
                    &prefix,
                    &suffix,
                    &summary.identity_key,
                    &deploy_desc,
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(deploy_script.clone()),
        ));

    if let Err(err) = update_ledger(services, summary, |ledger| {
        ledger.deploys.push(StoredBntDeploy {
            asset_id: asset_id.clone(),
            txid: sent.txid.clone(),
            vout: 0,
            fields: validated.fields.clone(),
            supply: validated.supply,
            created_at_ms: now_ms(),
            countersigned: true,
            phase: Some("active".to_string()),
            release_custody: Some("issuer-only".to_string()),
        });
        ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.0", sent.txid),
            txid: sent.txid.clone(),
            vout: 0,
            satoshis: 1,
            asset_id: asset_id.clone(),
            basket: basket.to_string(),
            form: "deploy".to_string(),
            amount: validated.supply,
            authority: validated.fields.auth,
            issued: None,
            locking_script_hex: encode_hex(&deploy_script),
            derivation_prefix: prefix,
            derivation_suffix: suffix,
            spent: false,
        });
        Ok(())
    }) {
        return BridgeReply {
            status: 500,
            body: json!({ "code": "STORAGE_ERROR", "description": err }).to_string(),
        };
    }
    if let Some(ref genesis_bcn) = validated.fields.bcn {
        upsert_ipt_beacon(
            services,
            summary,
            StoredIptBeacon {
                genesis: genesis_bcn.clone(),
                asset_id: asset_id.clone(),
                sil: validated.fields.sil.unwrap_or(BNT_MIN_SILENCE_SECONDS),
                tip_outpoint: genesis_bcn.clone(),
                tip_time_sec: (now_ms().max(0) as u64) / 1000,
                retired: false,
                released: false,
                release_secret_hex: None,
                release_keys_priv_hex: Vec::new(),
                updated_at_ms: now_ms(),
            },
        );
    }

    let item_method = if validated.fields.kind == BntKind::Item {
        "mint-collectable"
    } else {
        "mint-token"
    };
    let mut item_payload = json!({
        "name": validated.fields.sym.as_deref().or(validated.fields.name.as_deref()).unwrap_or("Token"),
        "origin": asset_id,
        "outpoint": format!("{}.0", sent.txid),
        "tokenId": if validated.fields.kind == BntKind::Token { Value::String(asset_id.clone()) } else { Value::Null },
        "isToken": validated.fields.kind == BntKind::Token,
        "amt": validated.supply.to_string(),
        "dec": validated.fields.dec.unwrap_or(0),
    });
    if let Some(ref sym) = validated.fields.sym {
        item_payload["symbol"] = Value::String(sym.clone());
    }
    if let Some(icon_url) = bnt_activity_image_url(&validated.fields) {
        item_payload["imageUrl"] = Value::String(icon_url.clone());
        item_payload["icon"] = Value::String(icon_url);
    }
    services.record_app_activity(
        summary,
        json!({
            "id": format!("ipt-issue:{}", sent.txid),
            "kind": "earned",
            "method": item_method,
            "origin": origin,
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "description": format!("Issued {label}"),
            "at": now_ms(),
            "item": item_payload,
        }),
    );

    let acceptor = validated
        .fields
        .iss
        .first()
        .cloned()
        .unwrap_or_else(|| summary.identity_key.clone());
    BridgeReply {
        status: 200,
        body: json!({
            "assetId": asset_id,
            "txid": sent.txid,
            "kind": validated.fields.kind.as_str(),
            "supply": validated.supply.to_string(),
            "basket": basket,
            "acceptor": acceptor,
            "releaseCustody": "issuer-only",
            "phase": "active",
        })
        .to_string(),
    }
}

fn plan_transfer_countersigned(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<
    (
        String,
        String,
        u64,
        StoredBntDeploy,
        Vec<StoredBntRow>,
        std::collections::HashMap<String, String>,
    ),
    BntRefusal,
> {
    let asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase().replace('.', "_"))
        .unwrap_or_default();
    if !is_countersigned_asset_id(&asset_id) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "assetId is an IPT asset id (<txid>_<vout>).",
        ));
    }
    let recipient = body
        .get("recipient")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_compressed_pubkey_hex(&recipient) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "recipient is an identity key.",
        ));
    }
    let ledger = load_effective_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
        .cloned()
        .ok_or_else(|| BntRefusal::new("not-held", "This wallet does not know that IPT asset."))?;
    let amount = match (deploy.fields.kind, body.get("amount")) {
        (BntKind::Item, None | Some(Value::Null)) => 1,
        (_, raw) => parse_positive_u64(raw, "amount")?,
    };
    if deploy.fields.kind == BntKind::Item && amount != 1 {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "An item moves whole: amount is 1.",
        ));
    }
    let mut held: Vec<StoredBntRow> = ledger
        .rows
        .iter()
        .filter(|r| !r.spent && row_matches_deploy(r, &deploy) && r.form != "authority" && r.amount > 0)
        .cloned()
        .collect();
    held.sort_by(|a, b| b.amount.cmp(&a.amount));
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
        return Err(BntRefusal::new(
            "insufficient",
            format!("This wallet holds less than {amount} of that asset."),
        ));
    }
    Ok((deploy.asset_id.clone(), recipient, amount, deploy, chosen, ledger.row_senders))
}

pub fn preflight_transfer_countersigned(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<(), BntRefusal> {
    plan_transfer_countersigned(services, summary, body).map(|_| ())
}

pub fn transfer_countersigned_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let (asset_id, recipient, amount, deploy, chosen, row_senders) =
        match plan_transfer_countersigned(services, summary, body) {
            Ok(v) => v,
            Err(refusal) => return refusal.to_reply(),
        };
    let script_asset_id = if deploy.txid.len() == 64 && deploy.vout <= u8::MAX as u32 {
        match bnt_asset_id(&deploy.txid, deploy.vout as u8) {
            Ok(id) => id,
            Err(refusal) => return refusal.to_reply(),
        }
    } else if is_bnt_asset_id(&deploy.asset_id) {
        deploy.asset_id.to_ascii_lowercase()
    } else {
        return BntRefusal::new(
            "invalid-build",
            "Countersigned IPT deploy is missing its deploy outpoint.",
        )
        .to_reply();
    };
    let total: u64 = chosen.iter().map(|r| r.amount).sum();
    let to_self = recipient.eq_ignore_ascii_case(&summary.identity_key);
    let (prefix_p, suffix_p) = fresh_derivation("ipt-pay");
    let pay_holder = match derive_holder_pub(
        deriver,
        BntMode::Countersign,
        &prefix_p,
        &suffix_p,
        if to_self { None } else { Some(recipient.as_str()) },
    ) {
        Ok(p) => p,
        Err(refusal) => return refusal.to_reply(),
    };
    let pay_script = match bnt_held_lock(&script_asset_id, amount, &deploy.fields, &pay_holder) {
        Ok(s) => s,
        Err(refusal) => return refusal.to_reply(),
    };

    let mut outputs = vec![handcash_engine::SendOutputSpec {
        locking_script: pay_script.clone(),
        satoshis: 1,
    }];
    let change_info = if total > amount {
        let (prefix_c, suffix_c) = fresh_derivation("ipt-change");
        let change_holder =
            match derive_holder_pub(deriver, BntMode::Countersign, &prefix_c, &suffix_c, None) {
                Ok(p) => p,
                Err(refusal) => return refusal.to_reply(),
            };
        let change_script =
            match bnt_held_lock(&script_asset_id, total - amount, &deploy.fields, &change_holder) {
                Ok(s) => s,
                Err(refusal) => return refusal.to_reply(),
            };
        outputs.push(handcash_engine::SendOutputSpec {
            locking_script: change_script.clone(),
            satoshis: 1,
        });
        Some((total - amount, change_script, prefix_c, suffix_c))
    } else {
        None
    };

    let label = match deploy.fields.kind {
        BntKind::Item => deploy
            .fields
            .name
            .clone()
            .unwrap_or_else(|| "item".into()),
        BntKind::Token => format!(
            "{amount} {}",
            deploy.fields.sym.as_deref().unwrap_or("tokens")
        ),
    };
    let basket = bnt_basket(deploy.fields.kind, BntMode::Countersign);
    let mut extra_new_outputs = Vec::new();
    if to_self {
        extra_new_outputs.push(handcash_storage::NewOutputSpec {
            vout: 0,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(&asset_id),
                &deploy.fields,
                "held",
                amount,
                &prefix_p,
                &suffix_p,
                &summary.identity_key,
                "IPT units",
            )),
            script_bytes: Some(pay_script.clone()),
        });
    }
    if let Some((change_amt, ref change_script, ref prefix_c, ref suffix_c)) = change_info {
        extra_new_outputs.push(handcash_storage::NewOutputSpec {
            vout: 1,
            satoshis: 1,
            basket: basket.to_string(),
            is_change: false,
            derivation_json: Some(bnt_utxo_derivation_json(
                Some(&asset_id),
                &deploy.fields,
                "held",
                change_amt,
                prefix_c,
                suffix_c,
                &summary.identity_key,
                "IPT change",
            )),
            script_bytes: Some(change_script.clone()),
        });
    }
    // Determine whether this wallet can execute the countersigned IPT UTXO spend directly
    // (holds singleton issuer key, release secret/keys, or verified mined beacon release)
    // or must submit a BRC-253 holder-signed 0xC1 proposal to remote issuer(s).
    let mut release_secret_bytes: Option<Vec<u8>> = body
        .get("releaseSecret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|h| decode_hex(h).ok());
    let mut release_key_secrets: Vec<handcash_primitives::keys::SecretKeyBytes> = body
        .get("releaseKeys")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(|h| handcash_primitives::keys::SecretKeyBytes::from_hex(h.trim()).ok())
                .collect()
        })
        .unwrap_or_default();

    // Optional explicit BRC-253 §9/§11.6 beacon release proof chain verification.
    if let Some(chain_arr) = body.get("beaconChain").and_then(Value::as_array) {
        let mut chain_txs = Vec::with_capacity(chain_arr.len());
        for item in chain_arr {
            let Some(hex_s) = item.as_str() else {
                return BntRefusal::new("bad-asset-args", "beaconChain entries must be hex transactions.").to_reply();
            };
            let raw = match decode_hex(hex_s.trim()) {
                Ok(r) => r,
                Err(_) => return BntRefusal::new("bad-asset-args", "Invalid hex in beaconChain.").to_reply(),
            };
            let tx = match handcash_bitcoin::tx::Transaction::from_ef_bytes(&raw) {
                Ok(t) => t,
                Err(e) => return BntRefusal::new("bad-asset-args", format!("Invalid tx in beaconChain: {e}")).to_reply(),
            };
            chain_txs.push(tx);
        }
        match verify_ipt_beacon_release_from_engine(services, summary, &deploy.fields, &chain_txs, body) {
            Ok(IptReleaseProof::HashSecret(secret)) => {
                release_secret_bytes = Some(secret);
            }
            Ok(IptReleaseProof::DisclosedKeys(keys)) => {
                release_key_secrets = keys;
            }
            Err(refusal) => return refusal.to_reply(),
        }
    } else if release_secret_bytes.is_none() && release_key_secrets.is_empty() {
        // Auto-apply a previously verified durable mined release for this IPT asset.
        if let Some(beacon) = load_ipt_beacon_for_deploy(services, summary, &deploy) {
            if beacon.released {
                if let Some(ref s_hex) = beacon.release_secret_hex {
                    if let Ok(sec) = decode_hex(s_hex) {
                        release_secret_bytes = Some(sec);
                    }
                }
                if !beacon.release_keys_priv_hex.is_empty() {
                    release_key_secrets = beacon
                        .release_keys_priv_hex
                        .iter()
                        .filter_map(|h| handcash_primitives::keys::SecretKeyBytes::from_hex(h).ok())
                        .collect();
                }
            }
        }
    }

    let is_local_issuer = deploy
        .fields
        .iss
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&summary.identity_key));
    let is_multisig = deploy.fields.iss.len() > 1 || deploy.fields.m > 1;
    let can_local_issuer_sign = is_local_issuer && !is_multisig;
    let has_release_auth = release_secret_bytes.is_some() || !release_key_secrets.is_empty();
    let mut holder_keys: Vec<handcash_primitives::keys::SecretKeyBytes> = Vec::with_capacity(chosen.len());
    for row in &chosen {
        let hk = derive_holder_privkey_for_row(
            deriver,
            BntMode::Countersign,
            row,
            &row_senders,
            &summary.identity_key,
        );
        match hk {
            Ok(k) => holder_keys.push(k),
            Err(refusal) => return refusal.to_reply(),
        }
    }

    if !can_local_issuer_sign && !has_release_auth {
        let mut prev_scripts_owned: Vec<Vec<u8>> = Vec::with_capacity(chosen.len());
        for row in &chosen {
            let raw = decode_hex(&row.locking_script_hex).unwrap_or_default();
            prev_scripts_owned.push(raw);
        }
        let prop_inputs: Vec<(&str, u32, &[u8], &handcash_primitives::keys::SecretKeyBytes)> = chosen
            .iter()
            .enumerate()
            .map(|(i, row)| (row.txid.as_str(), row.vout, prev_scripts_owned[i].as_slice(), &holder_keys[i]))
            .collect();
        let prop_outputs: Vec<(u64, Vec<u8>)> = outputs
            .iter()
            .map(|o| (o.satoshis, o.locking_script.clone()))
            .collect();
        let sender_funded = is_multisig
            || body
                .get("funding")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("sender"));
        let prop = if sender_funded {
            match build_ipt_sender_funded_proposal_ef(
                services,
                summary,
                deriver,
                &prop_inputs,
                &prop_outputs,
                amount,
            ) {
                Ok(p) => p,
                Err(refusal) => return refusal.to_reply(),
            }
        } else {
            match build_ipt_proposal_ef(&prop_inputs, &prop_outputs, amount) {
                Ok(p) => p,
                Err(refusal) => return refusal.to_reply(),
            }
        };
        let mut recipients_wire = vec![IptRecipientWire {
            vout: 0,
            identity_key: recipient.clone(),
            derivation_prefix: prefix_p.clone(),
            derivation_suffix: suffix_p.clone(),
        }];
        if let Some((_, _, ref prefix_c, ref suffix_c)) = change_info {
            recipients_wire.push(IptRecipientWire {
                vout: 1,
                identity_key: summary.identity_key.to_ascii_lowercase(),
                derivation_prefix: prefix_c.clone(),
                derivation_suffix: suffix_c.clone(),
            });
        }
        let mut initial_cosigs = std::collections::BTreeMap::new();
        if is_local_issuer && is_multisig {
            if let Ok(local_sigs) = produce_ipt_cosignatures(&prop.ef_bytes, deriver, chosen.len()) {
                initial_cosigs.insert(summary.identity_key.to_ascii_lowercase(), local_sigs);
            }
        }
        let pending = IptPendingProposal {
            request_id: prop.request_id.clone(),
            asset_id: asset_id.clone(),
            script_asset_id: script_asset_id.clone(),
            proposal_ef_b64: BASE64.encode(&prop.ef_bytes),
            inputs: prop.input_outpoints.clone(),
            expected_prev_scripts_hex: prev_scripts_owned.iter().map(|s| encode_hex(s)).collect(),
            amount,
            recipient: recipient.clone(),
            recipients: recipients_wire.clone(),
            issuer_keys: deploy.fields.iss.clone(),
            threshold_m: deploy.fields.m,
            cosignatures: initial_cosigs,
            status: "pending".to_string(),
            txid: None,
            refusal_reason: None,
            created_at_ms: now_ms(),
            updated_at_ms: now_ms(),
            to_self,
            pay_prefix: prefix_p.clone(),
            pay_suffix: suffix_p.clone(),
            pay_script_hex: encode_hex(&pay_script),
            change_amount: change_info.as_ref().map(|(a, _, _, _)| *a),
            change_prefix: change_info.as_ref().map(|(_, _, p, _)| p.clone()),
            change_suffix: change_info.as_ref().map(|(_, _, _, s)| s.clone()),
            change_script_hex: change_info.as_ref().map(|(_, sc, _, _)| encode_hex(sc)),
        };
        upsert_pending_ipt_proposal(services, summary, pending.clone());

        let req_wire = IptWireMessage::Request {
            v: 1,
            asset: asset_id.clone(),
            ef: pending.proposal_ef_b64.clone(),
            recipients: recipients_wire,
            funding: if sender_funded { Some("sender".to_string()) } else { None },
            beef: None,
        };
        let issuer_endpoint = body
            .get("issuerEndpoint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        return submit_remote_ipt_proposal(
            services,
            summary,
            deriver,
            &deploy,
            pending,
            &req_wire,
            issuer_endpoint,
            origin,
        );
    }

    let ipt_issuer_priv = if !has_release_auth {
        match bnt_issuer_private_key(deriver, BntMode::Countersign) {
            Ok(k) => Some(k),
            Err(refusal) => return refusal.to_reply(),
        }
    } else {
        None
    };
    // Validate release keys against deploy.fields.relk + k ordering for OP_CHECKMULTISIG.
    let ordered_release_keys = if !release_key_secrets.is_empty() {
        match order_release_keys_for_deploy(&deploy.fields, &release_key_secrets) {
            Ok(keys) => keys,
            Err(refusal) => return refusal.to_reply(),
        }
    } else {
        Vec::new()
    };
    let custom_inputs: Vec<handcash_engine::CustomTxInput> = chosen
        .iter()
        .zip(holder_keys.into_iter())
        .map(|(row, holder_key)| {
            let auth = if let Some(ref secret) = release_secret_bytes {
                handcash_engine::CustomInputAuth::IptReleaseSecret {
                    holder_key,
                    release_secret: secret.clone(),
                }
            } else if !ordered_release_keys.is_empty() {
                handcash_engine::CustomInputAuth::IptReleaseKeys {
                    holder_key,
                    release_keys: ordered_release_keys.clone(),
                }
            } else {
                handcash_engine::CustomInputAuth::CountersignedIpt {
                    holder_key,
                    issuer_keys: vec![ipt_issuer_priv.clone().expect("issuer privkey")],
                    is_multisig,
                }
            };
            handcash_engine::CustomTxInput {
                txid: row.txid.clone(),
                vout: row.vout,
                satoshis: row.satoshis.max(1),
                auth,
                source_beef: None,
            }
        })
        .collect();

    let is_burn = recipient.eq_ignore_ascii_case(BNT_BURN_HOLDER);
    let sent = match services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs,
                    outputs,
                    new_outputs: extra_new_outputs,
                    description: if is_burn {
                        format!("Burn {label} (IPT)")
                    } else {
                        format!("Send {label} (IPT)")
                    },
                    tx_type: "transfer-ipt".to_string(),
                    app_origin: origin.clone(),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    }) {
        Ok(res) => res,
        Err(e) => {
            return BridgeReply {
                status: 400,
                body: json!({
                    "status": "error",
                    "code": "ACTION_FAILED",
                    "description": e,
                })
                .to_string(),
            }
        }
    };

    for spent_row in &chosen {
        let _ = services
            .engine
            .runtime_handle()
            .block_on(services.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                handcash_storage::UtxoRecord {
                    outpoint: spent_row.outpoint.clone(),
                    txid: spent_row.txid.clone(),
                    vout: spent_row.vout,
                    satoshis: 1,
                    basket: spent_row.basket.clone(),
                    state: handcash_storage::UtxoState::Spent,
                    is_change: false,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: Some(sent.txid.clone()),
                },
                None,
            ));
    }
    if let Err(err) = update_ledger(services, summary, |ledger| {
        upsert_deploy_and_mark_spent(ledger, &deploy, &chosen);
        if to_self {
            ledger.rows.push(StoredBntRow {
                outpoint: format!("{}.0", sent.txid),
                txid: sent.txid.clone(),
                vout: 0,
                satoshis: 1,
                asset_id: asset_id.clone(),
                basket: basket.to_string(),
                form: "held".to_string(),
                amount,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&pay_script),
                derivation_prefix: prefix_p.clone(),
                derivation_suffix: suffix_p.clone(),
                spent: false,
            });
        }
        if let Some((change_amt, change_script, prefix_c, suffix_c)) = change_info {
            ledger.rows.push(StoredBntRow {
                outpoint: format!("{}.1", sent.txid),
                txid: sent.txid.clone(),
                vout: 1,
                satoshis: 1,
                asset_id: asset_id.clone(),
                basket: basket.to_string(),
                form: "held".to_string(),
                amount: change_amt,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&change_script),
                derivation_prefix: prefix_c,
                derivation_suffix: suffix_c,
                spent: false,
            });
        }
        Ok(())
    }) {
        return BridgeReply {
            status: 500,
            body: json!({ "code": "STORAGE_ERROR", "description": err }).to_string(),
        };
    }

    // Deliver IPT transfer remittance + full ancestor EF/BEEF to recipient (`HC-S18-11`).
    let delivered = if to_self {
        true
    } else if recipient.eq_ignore_ascii_case(BNT_BURN_HOLDER) {
        false
    } else {
        deliver_bnt_transfer_to_peer_box(
            services,
            summary,
            deriver,
            &recipient,
            &script_asset_id,
            &deploy,
            &sent.txid,
            &sent.atomic_beef,
            &prefix_p,
            &suffix_p,
        )
    };

    let transfer_method = if deploy.fields.kind == BntKind::Item {
        if is_burn { "burn-collectable" } else { "send-collectable" }
    } else if is_burn {
        "burn-token"
    } else {
        "send-token"
    };
    let receive_method = if deploy.fields.kind == BntKind::Item {
        "receive-collectable"
    } else {
        "receive-token"
    };
    let mut transfer_item_payload = json!({
        "name": deploy.fields.sym.as_deref().or(deploy.fields.name.as_deref()).unwrap_or("Token"),
        "symbol": deploy.fields.sym.as_deref(),
        "origin": asset_id,
        "tokenId": if deploy.fields.kind == BntKind::Token { Value::String(asset_id.clone()) } else { Value::Null },
        "isToken": deploy.fields.kind == BntKind::Token,
        "amt": amount.to_string(),
        "dec": deploy.fields.dec.unwrap_or(0),
    });
    if let Some(icon_url) = bnt_activity_image_url(&deploy.fields) {
        transfer_item_payload["imageUrl"] = Value::String(icon_url.clone());
        transfer_item_payload["icon"] = Value::String(icon_url);
    }
    let activity_at = now_ms();
    let rejected = matches!(
        sent.delivery_state,
        handcash_engine::SendDeliveryState::Rejected { .. }
    );
    services.record_app_activity(
        summary,
        json!({
            "id": format!("ipt-transfer:{}", sent.txid),
            "kind": "spent",
            "method": transfer_method,
            "origin": origin,
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "description": if is_burn {
                format!("Burned {label}")
            } else {
                format!("Sent {label}")
            },
            "counterparty": recipient,
            "at": activity_at,
            "item": transfer_item_payload,
        }),
    );
    if to_self && !rejected {
        services.record_app_activity(
            summary,
            json!({
                "id": format!("bnt-receive:{}", sent.txid),
                "kind": "earned",
                "method": receive_method,
                "origin": "handcash",
                "txid": sent.txid,
                "sats": 0,
                "status": "complete",
                "description": format!("Received {label}"),
                "from": summary.identity_key,
                "counterparty": summary.identity_key,
                "at": activity_at.saturating_add(1),
                "item": transfer_item_payload,
            }),
        );
    }
    services.bump_patch();

    let accepted_by = if deploy.phase.as_deref() == Some("released") {
        "released"
    } else {
        "local"
    };
    let req_hash = handcash_primitives::encoding::sha256(
        format!("ipt-req:{}:{}:{}:{}", asset_id, sent.txid, amount, recipient).as_bytes(),
    );
    let request_id = encode_hex(&req_hash[..16]);
    BridgeReply {
        status: 200,
        body: json!({
            "assetId": asset_id,
            "txid": sent.txid,
            "requestId": request_id,
            "acceptedBy": accepted_by,
            "amount": amount.to_string(),
            "recipient": recipient,
            "delivered": delivered,
        })
        .to_string(),
    }
}

pub fn preflight_retire_countersigned(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<String, BntRefusal> {
    let asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase().replace('.', "_"))
        .unwrap_or_default();
    if !is_countersigned_asset_id(&asset_id) {
        return Err(BntRefusal::new(
            "bad-asset-args",
            "assetId is an IPT asset id (<txid>_<vout>).",
        ));
    }
    let ledger = load_effective_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
        .ok_or_else(|| BntRefusal::new("not-held", "This wallet does not know that IPT asset."))?;
    let is_issuer = deploy
        .fields
        .iss
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&summary.identity_key));
    if !is_issuer {
        return Err(BntRefusal::new(
            "not-issuer",
            "Only the issuer can retire this countersigned asset.",
        ));
    }
    Ok(deploy.asset_id.clone())
}

pub fn retire_countersigned_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let asset_id = match preflight_retire_countersigned(services, summary, body) {
        Ok(id) => id,
        Err(refusal) => return refusal.to_reply(),
    };
    let ledger_snap = load_effective_ledger(services, summary);
    let deploy = match ledger_snap
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
        .cloned()
    {
        Some(d) => d,
        None => return BntRefusal::new("not-held", "This wallet does not know that IPT asset.").to_reply(),
    };
    let genesis_beacon = deploy
        .fields
        .bcn
        .clone()
        .unwrap_or_else(|| format!("{}_{}", deploy.txid, deploy.vout));
    let beacon_script = match bnt_beacon_lock(&deploy.fields) {
        Ok(s) => s,
        Err(refusal) => return refusal.to_reply(),
    };
    let retire_op_return = match ipt_retire_op_return(&genesis_beacon) {
        Ok(s) => s,
        Err(refusal) => return refusal.to_reply(),
    };
    let outputs = vec![
        handcash_engine::SendOutputSpec {
            locking_script: beacon_script.clone(),
            satoshis: 1,
        },
        handcash_engine::SendOutputSpec {
            locking_script: retire_op_return,
            satoshis: 0,
        },
    ];
    // Require a live spendable `iptbeacon` UTXO and spend it with derived `ipt issuer` key (`HC-S18-06`).
    // Never forge a retirement transaction without spending the real singleton beacon UTXO.
    let beacon_utxo: Option<(String, u32, u64)> = {
        let norm_bcn = genesis_beacon.trim().to_ascii_lowercase().replace('_', ".");
        let list = services
            .engine
            .runtime_handle()
            .block_on(services.engine.list_utxos_by_basket(
                &summary.account_id,
                summary.generation,
                IPT_BEACON_BASKET.to_string(),
            ))
            .unwrap_or_default();
        list.iter()
            .find(|(u, script_opt)| {
                matches!(
                    u.state,
                    handcash_storage::UtxoState::Spendable
                        | handcash_storage::UtxoState::UnconfirmedChange
                ) && (normalize_outpoint_key(&u.outpoint) == norm_bcn
                    || script_opt.as_deref() == Some(beacon_script.as_slice()))
            })
            .map(|(u, _)| (u.txid.clone(), u.vout, u.satoshis.max(1)))
    };
    let Some((b_txid, b_vout, b_sats)) = beacon_utxo else {
        return BntRefusal::new(
            "not-held",
            "Live IPT beacon UTXO not found in wallet storage; cannot retire without spending beacon.",
        )
        .to_reply();
    };
    let ipt_issuer_priv = match bnt_issuer_private_key(deriver, BntMode::Countersign) {
        Ok(k) => k,
        Err(refusal) => return refusal.to_reply(),
    };
    let beacon_new_outputs = vec![handcash_storage::NewOutputSpec {
        vout: 0,
        satoshis: 1,
        basket: IPT_BEACON_BASKET.to_string(),
        is_change: false,
        derivation_json: Some(
            json!({
                "type": "ipt-beacon-retired",
                "assetId": asset_id,
                "genesis": genesis_beacon,
            })
            .to_string(),
        ),
        script_bytes: Some(beacon_script.clone()),
    }];
    let sent_res = services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs: vec![handcash_engine::CustomTxInput {
                        txid: b_txid.clone(),
                        vout: b_vout,
                        satoshis: b_sats,
                        auth: handcash_engine::CustomInputAuth::IptBeaconIssuer(ipt_issuer_priv),
                        source_beef: None,
                    }],
                    outputs,
                    new_outputs: beacon_new_outputs,
                    description: format!("Retire IPT asset {asset_id}"),
                    tx_type: "retire-ipt".to_string(),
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
    let sent = match sent_res {
        Ok(res) => res,
        Err(e) => {
            return BridgeReply {
                status: 400,
                body: json!({
                    "status": "error",
                    "code": "ACTION_FAILED",
                    "description": e,
                })
                .to_string(),
            }
        }
    };
    let _ = services
        .engine
        .runtime_handle()
        .block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{b_txid}.{b_vout}"),
                txid: b_txid,
                vout: b_vout,
                satoshis: b_sats,
                basket: IPT_BEACON_BASKET.to_string(),
                state: handcash_storage::UtxoState::Spent,
                is_change: false,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: Some(sent.txid.clone()),
            },
            None,
        ));
    if let Err(err) = update_ledger(services, summary, |ledger| {
        if !ledger
            .deploys
            .iter()
            .any(|d| deploy_matches_asset_id(d, &asset_id))
        {
            ledger.deploys.push(deploy.clone());
        }
        for d in &mut ledger.deploys {
            if deploy_matches_asset_id(d, &asset_id) {
                d.phase = Some("released".to_string());
            }
        }
        Ok(())
    }) {
        return BridgeReply {
            status: 500,
            body: json!({ "code": "STORAGE_ERROR", "description": err }).to_string(),
        };
    }
    let prev_beacon = load_ipt_beacon_for_deploy(services, summary, &deploy);
    upsert_ipt_beacon(
        services,
        summary,
        StoredIptBeacon {
            genesis: genesis_beacon.clone(),
            asset_id: asset_id.clone(),
            sil: deploy.fields.sil.unwrap_or(BNT_MIN_SILENCE_SECONDS),
            tip_outpoint: format!("{}_0", sent.txid),
            tip_time_sec: (now_ms().max(0) as u64) / 1000,
            retired: true,
            released: true,
            release_secret_hex: prev_beacon.as_ref().and_then(|b| b.release_secret_hex.clone()),
            release_keys_priv_hex: prev_beacon.map(|b| b.release_keys_priv_hex).unwrap_or_default(),
            updated_at_ms: now_ms(),
        },
    );
    services.record_app_activity(
        summary,
        json!({
            "id": format!("bnt-retire:{}", sent.txid),
            "kind": "event",
            "method": "retireCountersignedAsset",
            "origin": origin.unwrap_or_else(|| "handcash".to_string()),
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "note": format!("Retired IPT asset {asset_id}"),
            "at": crate::state::now_ms(),
        }),
    );
    BridgeReply {
        status: 200,
        body: json!({
            "assetId": asset_id,
            "txid": sent.txid,
            "phase": "released",
        })
        .to_string(),
    }
}

pub fn list_countersigned_assets(services: &AppServices, summary: &SessionSummary) -> BridgeReply {
    let ledger = load_effective_ledger(services, summary);
    let mut assets = Vec::new();
    for deploy in &ledger.deploys {
        if deploy.fields.mode != BntMode::Countersign && !deploy.countersigned {
            continue;
        }
        let active_rows: Vec<&StoredBntRow> = ledger
            .rows
            .iter()
            .filter(|r| !r.spent && row_matches_deploy(r, deploy))
            .collect();
        let is_issuer = deploy
            .fields
            .iss
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&summary.identity_key));
        if active_rows.is_empty() && !is_issuer {
            continue;
        }
        let balance: u64 = active_rows
            .iter()
            .filter(|r| r.form != "authority")
            .map(|r| r.amount)
            .sum();
        let acceptor = deploy
            .fields
            .iss
            .first()
            .cloned()
            .unwrap_or_else(|| summary.identity_key.clone());
        let (ipt_phase, ipt_status, ipt_pending_count, _, ipt_beacon_tip) =
            compute_ipt_snapshot_status(services, summary, deploy);
        let mut obj = json!({
            "assetId": deploy.asset_id,
            "txid": deploy.txid,
            "kind": deploy.fields.kind.as_str(),
            "mode": "countersign",
            "basket": bnt_basket(deploy.fields.kind, BntMode::Countersign),
            "supply": deploy.supply.to_string(),
            "balance": balance.to_string(),
            "outputs": active_rows.len(),
            "issuer": is_issuer,
            "acceptor": acceptor,
            "releaseCustody": deploy.release_custody.as_deref().unwrap_or("issuer-only"),
            "phase": ipt_phase.as_deref().or(deploy.phase.as_deref()).unwrap_or("active"),
            "iptStatus": ipt_status.as_deref().unwrap_or("issuer-accepted"),
            "iptPendingCount": ipt_pending_count,
            "iptBeaconTip": ipt_beacon_tip,
        });
        if let Some(ref sym) = deploy.fields.sym {
            obj["sym"] = Value::String(sym.clone());
        }
        if let Some(ref name) = deploy.fields.name {
            obj["name"] = Value::String(name.clone());
        }
        if let Some(dec) = deploy.fields.dec {
            obj["dec"] = Value::from(dec);
        }
        assets.push(obj);
    }
    BridgeReply {
        status: 200,
        body: json!({ "assets": assets }).to_string(),
    }
}

// ── M2: BRC-253 IPT Wire Transport, Durable Acceptor, Beacon Renewal & Silence-Release Claim Runtime ──

const IPT_PENDING_PROPOSALS_PREFIX: &str = "handcash.ipt.pendingProposals.v1";
const IPT_ACCEPTOR_STORE_PREFIX: &str = "handcash.ipt.acceptor.v1";
const IPT_BEACON_STORE_PREFIX: &str = "handcash.ipt.beacons.v1";
const IPT_DECISION_PROTOCOL: (u8, &str) = (2, "ipt decision");
const IPT_DECISION_KEY_ID: &str = "1";
const MAX_IPT_WIRE_BYTES: usize = 2 * 1024 * 1024;
const MAX_IPT_BEACON_CHAIN: usize = 5_000;

pub const IPT_REASON_CODES: &[&str] = &[
    "unknown_input",
    "spent",
    "invalid",
    "frozen",
    "recipient",
    "limit",
    "fee",
    "policy",
    "not_acceptor",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IptInboundOutcome {
    Handled,
    Held,
    Ignored,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IptRecipientWire {
    pub vout: u32,
    pub identity_key: String,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IptDeliveryOutputWire {
    pub vout: u32,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IptTermsWire {
    pub v: u8,
    pub t: String,
    pub asset: String,
    pub fee: String,
    pub fee_script: String,
    pub valid_until: u64,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum IptWireMessage {
    Request {
        v: u8,
        asset: String,
        ef: String,
        recipients: Vec<IptRecipientWire>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        funding: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        beef: Option<String>,
    },
    Cancel {
        v: u8,
        asset: String,
        request: String,
    },
    Accepted {
        v: u8,
        asset: String,
        request: String,
        ef: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        beef: Option<String>,
    },
    Cosigned {
        v: u8,
        asset: String,
        request: String,
        signatures: Vec<String>,
    },
    Refused {
        v: u8,
        asset: String,
        request: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terms: Option<IptTermsWire>,
        signature: String,
    },
    Cancelled {
        v: u8,
        asset: String,
        request: String,
        signature: String,
    },
    Terms {
        v: u8,
        asset: String,
        fee: String,
        #[serde(rename = "feeScript")]
        fee_script: String,
        #[serde(rename = "validUntil")]
        valid_until: u64,
        signature: String,
    },
    Join {
        v: u8,
        asset: String,
        deploy: String,
    },
    Transfer {
        v: u8,
        asset: String,
        ef: String,
        #[serde(rename = "senderIdentityKey")]
        sender_identity_key: String,
        outputs: Vec<IptDeliveryOutputWire>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        beef: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deploy: Option<String>,
    },
}

fn is_even_hex(s: &str) -> bool {
    !s.is_empty() && s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_valid_b64_wire(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_IPT_WIRE_BYTES && BASE64.decode(s).is_ok()
}

/// Parse and strictly validate a BRC-253 §§5-10 IPT wire message (`iptTransport.ts:parseIptWire`).
pub fn parse_ipt_wire(plaintext: &str) -> Option<IptWireMessage> {
    if plaintext.is_empty() || plaintext.len() > MAX_IPT_WIRE_BYTES {
        return None;
    }
    let msg: IptWireMessage = serde_json::from_str(plaintext).ok()?;
    match &msg {
        IptWireMessage::Request { v, asset, ef, recipients, funding, beef } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || !is_valid_b64_wire(ef) || recipients.is_empty() || recipients.len() > 64 {
                return None;
            }
            if let Some(f) = funding {
                if f != "sender" { return None; }
            }
            if let Some(b) = beef {
                if !is_valid_b64_wire(b) { return None; }
            }
            for r in recipients {
                if !is_compressed_pubkey_hex(&r.identity_key.to_ascii_lowercase())
                    || r.derivation_prefix.is_empty() || r.derivation_prefix.len() > 64
                    || r.derivation_suffix.is_empty() || r.derivation_suffix.len() > 64 {
                    return None;
                }
            }
        }
        IptWireMessage::Cancel { v, asset, request } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || !is_hex_64(request) { return None; }
        }
        IptWireMessage::Accepted { v, asset, request, ef, beef } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || !is_hex_64(request) || !is_valid_b64_wire(ef) {
                return None;
            }
            if let Some(b) = beef {
                if !is_valid_b64_wire(b) { return None; }
            }
        }
        IptWireMessage::Cosigned { v, asset, request, signatures } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || !is_hex_64(request)
                || signatures.is_empty() || signatures.len() > 64
                || !signatures.iter().all(|s| is_even_hex(s)) {
                return None;
            }
        }
        IptWireMessage::Refused { v, asset, request, reason, signature, .. } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || !is_hex_64(request)
                || !IPT_REASON_CODES.contains(&reason.as_str()) || !is_even_hex(signature) {
                return None;
            }
        }
        IptWireMessage::Cancelled { v, asset, request, signature } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || !is_hex_64(request) || !is_even_hex(signature) {
                return None;
            }
        }
        IptWireMessage::Terms { v, asset, fee, fee_script, signature, .. } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || fee.is_empty() || !fee.bytes().all(|b| b.is_ascii_digit())
                || !is_even_hex(fee_script) || !is_even_hex(signature) {
                return None;
            }
        }
        IptWireMessage::Join { v, asset, deploy } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || !is_even_hex(deploy) { return None; }
        }
        IptWireMessage::Transfer { v, asset, ef, sender_identity_key, outputs, beef, .. } => {
            if *v != 1 || !is_countersigned_asset_id(asset) || !is_valid_b64_wire(ef)
                || !is_compressed_pubkey_hex(&sender_identity_key.to_ascii_lowercase())
                || outputs.is_empty() || outputs.len() > 64 {
                return None;
            }
            if let Some(b) = beef {
                if !is_valid_b64_wire(b) { return None; }
            }
        }
    }
    Some(msg)
}

/// BRC-253 §7 decision signing preimage (`ipt\nv1\n{t}\n{asset}\n{request}\n{reason}`).
pub fn ipt_decision_preimage(t: &str, asset: &str, request: &str, reason: &str) -> Vec<u8> {
    format!("ipt\nv1\n{t}\n{asset}\n{request}\n{reason}").into_bytes()
}

/// BRC-253 §7 terms signing preimage (`ipt\nv1\nterms\n{asset}\n{fee}\n{feeScript}\n{validUntil}`).
pub fn ipt_terms_preimage(asset: &str, fee: &str, fee_script: &str, valid_until: u64) -> Vec<u8> {
    format!("ipt\nv1\nterms\n{asset}\n{fee}\n{fee_script}\n{valid_until}").into_bytes()
}

fn ipt_decision_signer_pub(acceptor_ik: &str) -> Result<[u8; 33], BntRefusal> {
    let key = acceptor_ik.trim().to_ascii_lowercase();
    if !is_compressed_pubkey_hex(&key) {
        return Err(BntRefusal::new("bad-asset-args", "Invalid acceptor identity key."));
    }
    let anyone = KeyDeriver::new(handcash_primitives::keys::anyone_private_key());
    anyone
        .derive_public_key(IPT_DECISION_PROTOCOL, IPT_DECISION_KEY_ID, Counterparty::PublicKeyHex(key), false)
        .map_err(|e| BntRefusal::new("bad-asset-args", format!("Decision signer key derivation failed: {e}")))
}

pub fn sign_ipt_decision(
    deriver: &KeyDeriver,
    t: &str,
    asset: &str,
    request: &str,
    reason: &str,
) -> Result<String, BntRefusal> {
    if !is_countersigned_asset_id(asset) || !is_hex_64(request) {
        return Err(BntRefusal::new("bad-asset-args", "Invalid IPT decision asset or request id."));
    }
    if t == "refused" && !IPT_REASON_CODES.contains(&reason) {
        return Err(BntRefusal::new("bad-asset-args", "Invalid IPT refusal reason."));
    }
    if t != "refused" && t != "cancelled" {
        return Err(BntRefusal::new("bad-asset-args", "Invalid IPT decision type."));
    }
    let privkey = deriver
        .derive_private_key(IPT_DECISION_PROTOCOL, IPT_DECISION_KEY_ID, Counterparty::Anyone)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Decision key derivation failed: {e}")))?;
    let digest = sha256(&ipt_decision_preimage(t, asset, request, if t == "refused" { reason } else { "" }));
    let sig = handcash_primitives::keys::sign_ecdsa_der(&privkey, &digest)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Decision sign failed: {e}")))?;
    Ok(encode_hex(&sig))
}

pub fn verify_ipt_decision(
    t: &str,
    asset: &str,
    request: &str,
    reason: &str,
    sig_hex: &str,
    acceptor_ik: &str,
) -> bool {
    if !is_countersigned_asset_id(asset) || !is_hex_64(request) || !is_even_hex(sig_hex) {
        return false;
    }
    if t == "refused" && !IPT_REASON_CODES.contains(&reason) {
        return false;
    }
    if t != "refused" && t != "cancelled" {
        return false;
    }
    let Ok(pub_key) = ipt_decision_signer_pub(acceptor_ik) else { return false; };
    let Ok(sig_bytes) = decode_hex(sig_hex) else { return false; };
    let digest = sha256(&ipt_decision_preimage(t, asset, request, if t == "refused" { reason } else { "" }));
    handcash_primitives::keys::verify_ecdsa_der(&pub_key, &digest, &sig_bytes).unwrap_or(false)
}

pub fn sign_ipt_terms(
    deriver: &KeyDeriver,
    asset: &str,
    fee: &str,
    fee_script: &str,
    valid_until: u64,
) -> Result<IptTermsWire, BntRefusal> {
    if !is_countersigned_asset_id(asset) || fee.is_empty() || !fee.bytes().all(|b| b.is_ascii_digit()) || !is_even_hex(fee_script) {
        return Err(BntRefusal::new("bad-asset-args", "Invalid IPT terms."));
    }
    let fee_script_low = fee_script.to_ascii_lowercase();
    let privkey = deriver
        .derive_private_key(IPT_DECISION_PROTOCOL, IPT_DECISION_KEY_ID, Counterparty::Anyone)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Terms key derivation failed: {e}")))?;
    let digest = sha256(&ipt_terms_preimage(asset, fee, &fee_script_low, valid_until));
    let sig = handcash_primitives::keys::sign_ecdsa_der(&privkey, &digest)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Terms sign failed: {e}")))?;
    Ok(IptTermsWire {
        v: 1,
        t: "terms".to_string(),
        asset: asset.to_string(),
        fee: fee.to_string(),
        fee_script: fee_script_low,
        valid_until,
        signature: encode_hex(&sig),
    })
}

pub fn verify_ipt_terms(terms: &IptTermsWire, acceptor_ik: &str) -> bool {
    if terms.v != 1 || terms.t != "terms" || !is_countersigned_asset_id(&terms.asset)
        || terms.fee.is_empty() || !terms.fee.bytes().all(|b| b.is_ascii_digit())
        || !is_even_hex(&terms.fee_script) || !is_even_hex(&terms.signature) {
        return false;
    }
    let Ok(pub_key) = ipt_decision_signer_pub(acceptor_ik) else { return false; };
    let Ok(sig_bytes) = decode_hex(&terms.signature) else { return false; };
    let digest = sha256(&ipt_terms_preimage(&terms.asset, &terms.fee, &terms.fee_script.to_ascii_lowercase(), terms.valid_until));
    handcash_primitives::keys::verify_ecdsa_der(&pub_key, &digest, &sig_bytes).unwrap_or(false)
}

// ── Durable Pending Proposals, Acceptor Reservations & Beacons ──

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IptPendingProposal {
    pub request_id: String,
    pub asset_id: String,
    pub script_asset_id: String,
    pub proposal_ef_b64: String,
    pub inputs: Vec<String>,
    pub expected_prev_scripts_hex: Vec<String>,
    pub amount: u64,
    pub recipient: String,
    pub recipients: Vec<IptRecipientWire>,
    pub issuer_keys: Vec<String>,
    pub threshold_m: u32,
    #[serde(default)]
    pub cosignatures: std::collections::BTreeMap<String, Vec<String>>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal_reason: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub to_self: bool,
    pub pay_prefix: String,
    pub pay_suffix: String,
    pub pay_script_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_amount: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_suffix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_script_hex: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IptPendingProposalStore {
    #[serde(default)]
    proposals: Vec<IptPendingProposal>,
}

fn ipt_pending_key(summary: &SessionSummary) -> String {
    format!("{IPT_PENDING_PROPOSALS_PREFIX}:{}:{}", summary.chain, summary.identity_key.to_ascii_lowercase())
}

pub fn load_pending_ipt_proposals(services: &AppServices, summary: &SessionSummary) -> Vec<IptPendingProposal> {
    services
        .durable
        .get(&ipt_pending_key(summary))
        .and_then(|raw| serde_json::from_str::<IptPendingProposalStore>(&raw).ok())
        .map(|s| s.proposals)
        .unwrap_or_default()
}

pub fn upsert_pending_ipt_proposal(services: &AppServices, summary: &SessionSummary, proposal: IptPendingProposal) {
    let key = ipt_pending_key(summary);
    let _ = services.durable.update_json(&key, IptPendingProposalStore::default, |store| {
        if let Some(existing) = store.proposals.iter_mut().find(|p| p.request_id == proposal.request_id) {
            *existing = proposal;
        } else {
            store.proposals.push(proposal);
            if store.proposals.len() > 256 {
                let excess = store.proposals.len() - 256;
                store.proposals.drain(0..excess);
            }
        }
        Ok(())
    });
    services.notify_snapshot_changed();
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IptInputReservation {
    request_id: String,
    asset_id: String,
    sender: String,
    state: String, // "reserved" | "signed"
    reserved_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IptAcceptorDecisionRecord {
    request_id: String,
    asset_id: String,
    sender: String,
    kind: String, // "accepted" | "cosigned" | "refused" | "cancelled"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signed_ef_b64: Option<String>,
    #[serde(default)]
    signatures: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    txid: Option<String>,
    updated_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IptAcceptorStore {
    #[serde(default)]
    reservations: std::collections::BTreeMap<String, IptInputReservation>,
    #[serde(default)]
    decisions: std::collections::BTreeMap<String, IptAcceptorDecisionRecord>,
}

fn ipt_acceptor_key(summary: &SessionSummary) -> String {
    format!("{IPT_ACCEPTOR_STORE_PREFIX}:{}:{}", summary.chain, summary.identity_key.to_ascii_lowercase())
}

fn load_ipt_acceptor_store(services: &AppServices, summary: &SessionSummary) -> IptAcceptorStore {
    services
        .durable
        .get(&ipt_acceptor_key(summary))
        .and_then(|raw| serde_json::from_str::<IptAcceptorStore>(&raw).ok())
        .unwrap_or_default()
}

fn update_ipt_acceptor_store<F, R>(services: &AppServices, summary: &SessionSummary, f: F) -> Result<R, String>
where
    F: FnOnce(&mut IptAcceptorStore) -> Result<R, String>,
{
    services.durable.update_json(&ipt_acceptor_key(summary), IptAcceptorStore::default, f)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredIptBeacon {
    pub genesis: String,
    pub asset_id: String,
    pub sil: u64,
    pub tip_outpoint: String,
    pub tip_time_sec: u64,
    pub retired: bool,
    pub released: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_secret_hex: Option<String>,
    #[serde(default)]
    pub release_keys_priv_hex: Vec<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IptBeaconStore {
    #[serde(default)]
    beacons: std::collections::BTreeMap<String, StoredIptBeacon>,
}

fn ipt_beacon_key(summary: &SessionSummary) -> String {
    format!("{IPT_BEACON_STORE_PREFIX}:{}:{}", summary.chain, summary.identity_key.to_ascii_lowercase())
}

fn load_ipt_beacon_store(services: &AppServices, summary: &SessionSummary) -> IptBeaconStore {
    services
        .durable
        .get(&ipt_beacon_key(summary))
        .and_then(|raw| serde_json::from_str::<IptBeaconStore>(&raw).ok())
        .unwrap_or_default()
}

fn lookup_ipt_beacon_in_store<'a>(
    store: &'a IptBeaconStore,
    deploy: &StoredBntDeploy,
) -> Option<&'a StoredIptBeacon> {
    if let Some(ref bcn) = deploy.fields.bcn {
        let norm = bcn.trim().to_ascii_lowercase().replace('.', "_");
        if let Some(rec) = store.beacons.get(&norm) {
            return Some(rec);
        }
    }
    store
        .beacons
        .values()
        .find(|b| deploy_matches_asset_id(deploy, &b.asset_id))
}

pub(crate) fn load_ipt_beacon_for_deploy(
    services: &AppServices,
    summary: &SessionSummary,
    deploy: &StoredBntDeploy,
) -> Option<StoredIptBeacon> {
    let store = load_ipt_beacon_store(services, summary);
    lookup_ipt_beacon_in_store(&store, deploy).cloned()
}

pub fn upsert_ipt_beacon(services: &AppServices, summary: &SessionSummary, mut record: StoredIptBeacon) {
    record.genesis = record.genesis.trim().to_ascii_lowercase().replace('.', "_");
    record.tip_outpoint = record.tip_outpoint.trim().to_ascii_lowercase().replace('.', "_");
    let k = record.genesis.clone();
    let _ = services.durable.update_json(&ipt_beacon_key(summary), IptBeaconStore::default, |store| {
        store.beacons.insert(k, record);
        Ok(())
    });
    services.notify_snapshot_changed();
}

// ── BRC-253 §9 & §11.6 Phase Projection and Beacon-Release Proof Walk ──

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IptBeaconObservation {
    /// Verified block time in Unix seconds; `None` means unmined.
    pub mined_at: Option<u64>,
    pub retired: bool,
    /// Verified mined release-branch spend with no next beacon.
    pub released: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IptPhase {
    Unknown,
    Live,
    Ended,
    Released,
}

impl IptPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Live => "live",
            Self::Ended => "ended",
            Self::Released => "released",
        }
    }
}

/// Pure BRC-253 §9 phase projection from an ordered verified beacon chain (`src/wallet/bnt/phase.ts`).
pub fn ipt_phase_of(beacons: &[IptBeaconObservation], silence: u64, tip_time: u64) -> IptPhase {
    if silence < BNT_MIN_SILENCE_SECONDS || beacons.is_empty() {
        return IptPhase::Unknown;
    }
    let mut previous: Option<u64> = None;
    let mut ended = false;
    for (idx, b) in beacons.iter().enumerate() {
        let Some(time) = b.mined_at else {
            return IptPhase::Unknown;
        };
        if time > tip_time {
            return IptPhase::Unknown;
        }
        if let Some(prev) = previous {
            if time < prev {
                return IptPhase::Unknown;
            }
            if time.saturating_sub(prev) > silence {
                ended = true;
            }
        }
        if b.retired {
            ended = true;
        }
        if b.released {
            return if idx == beacons.len() - 1 {
                IptPhase::Released
            } else {
                IptPhase::Unknown
            };
        }
        previous = Some(time);
    }
    let last = previous.unwrap_or(0);
    if ended || tip_time.saturating_sub(last) > silence {
        IptPhase::Ended
    } else {
        IptPhase::Live
    }
}

#[derive(Debug, Clone)]
pub enum IptReleaseProof {
    HashSecret(Vec<u8>),
    DisclosedKeys(Vec<handcash_primitives::keys::SecretKeyBytes>),
}

fn outpoint_36_bytes(outpoint: &str) -> Result<Vec<u8>, BntRefusal> {
    let norm = outpoint.trim().to_ascii_lowercase().replace('.', "_");
    let Some((txid_hex, vout_s)) = norm.split_once('_') else {
        return Err(BntRefusal::new("bad-asset-args", "Invalid beacon outpoint."));
    };
    let mut txid_le = decode_hex(txid_hex)
        .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid beacon txid."))?;
    if txid_le.len() != 32 {
        return Err(BntRefusal::new("bad-asset-args", "Invalid beacon txid length."));
    }
    txid_le.reverse();
    let vout: u32 = vout_s
        .parse()
        .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid beacon vout."))?;
    let mut out = Vec::with_capacity(36);
    out.extend_from_slice(&txid_le);
    out.extend_from_slice(&vout.to_le_bytes());
    Ok(out)
}

/// BRC-253 §9 `OP_0 OP_RETURN "ipt release" <spent_beacon_outpoint_36> <privkey_1> ...`.
pub fn ipt_release_op_return(
    spent_beacon_outpoint: &str,
    disclosed_privkeys: &[&[u8; 32]],
) -> Result<Vec<u8>, BntRefusal> {
    let op_bytes = outpoint_36_bytes(spent_beacon_outpoint)?;
    let mut s = Vec::with_capacity(64 + disclosed_privkeys.len() * 34);
    s.push(OP_0);
    s.push(0x6a); // OP_RETURN
    push_data(&mut s, b"ipt release");
    push_data(&mut s, &op_bytes);
    for pk in disclosed_privkeys {
        push_data(&mut s, *pk);
    }
    Ok(s)
}

/// Extract at least `k` valid disclosed private keys matching `relk` from a BRC-253 §9 release tx.
pub fn disclosed_release_keys(
    release_tx: &handcash_bitcoin::tx::Transaction,
    spent_beacon: &str,
    relk: &[String],
    k: u32,
) -> Option<Vec<handcash_primitives::keys::SecretKeyBytes>> {
    let expected_op = outpoint_36_bytes(spent_beacon).ok()?;
    let members: HashSet<String> = relk.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
    let mut by_pub: std::collections::BTreeMap<String, handcash_primitives::keys::SecretKeyBytes> =
        std::collections::BTreeMap::new();
    for output in &release_tx.outputs {
        let script = &output.locking_script;
        if script.len() < 4 || script[0] != OP_0 || script[1] != 0x6a {
            continue;
        }
        let mut pos = 2usize;
        let Some(marker) = read_script_push(script, &mut pos) else { continue; };
        if marker != b"ipt release" { continue; }
        let Some(named) = read_script_push(script, &mut pos) else { continue; };
        if named != expected_op.as_slice() { continue; }
        while pos < script.len() {
            let Some(data) = read_script_push(script, &mut pos) else { break; };
            if data.len() != 32 { continue; }
            let Ok(arr): Result<[u8; 32], _> = data.try_into() else { continue; };
            let Ok(sk) = handcash_primitives::keys::SecretKeyBytes::from_bytes(arr) else { continue; };
            let Ok(pub_hex) = sk.public_key_hex() else { continue; };
            let low = pub_hex.to_ascii_lowercase();
            if members.contains(&low) {
                by_pub.entry(low).or_insert(sk);
            }
        }
    }
    if by_pub.len() < k as usize {
        return None;
    }
    // Order keys to match `relk` order required by OP_CHECKMULTISIG.
    let mut ordered = Vec::with_capacity(k as usize);
    for rk in relk {
        let low = rk.trim().to_ascii_lowercase();
        if let Some(sk) = by_pub.remove(&low) {
            ordered.push(sk);
            if ordered.len() == k as usize {
                break;
            }
        }
    }
    if ordered.len() >= k as usize { Some(ordered) } else { None }
}

pub(crate) fn order_release_keys_for_deploy(
    fields: &BntDeployFields,
    keys: &[handcash_primitives::keys::SecretKeyBytes],
) -> Result<Vec<handcash_primitives::keys::SecretKeyBytes>, BntRefusal> {
    let (Some(ref relk), Some(k)) = (&fields.relk, fields.k) else {
        return Err(BntRefusal::new("bad-asset-args", "This IPT asset does not use key-set release."));
    };
    let mut by_pub: std::collections::BTreeMap<String, handcash_primitives::keys::SecretKeyBytes> =
        std::collections::BTreeMap::new();
    for sk in keys {
        if let Ok(p) = sk.public_key_hex() {
            by_pub.insert(p.to_ascii_lowercase(), sk.clone());
        }
    }
    let mut ordered = Vec::new();
    for rk in relk {
        let low = rk.trim().to_ascii_lowercase();
        if let Some(sk) = by_pub.remove(&low) {
            ordered.push(sk);
            if ordered.len() == k as usize {
                break;
            }
        }
    }
    if ordered.len() < k as usize {
        return Err(BntRefusal::new(
            "bad-asset-args",
            format!("Key-set release requires {k} valid release keys matching relk."),
        ));
    }
    Ok(ordered)
}

/// BRC-253 §9 & §11.6: cryptographically verify a beacon release chain + BUMP Merkle proof
/// against a PoW-anchored `HeaderChainView`. Never trusts an unverified boolean flag.
pub fn verify_ipt_beacon_release_chain_with_proof<H: handcash_bitcoin::HeaderChainView>(
    fields: &BntDeployFields,
    chain: &[handcash_bitcoin::tx::Transaction],
    release_merkle_path_hex: Option<&str>,
    header_chain: &H,
) -> Result<IptReleaseProof, BntRefusal> {
    let tip_txid = chain
        .last()
        .and_then(|t| t.txid_hex().ok())
        .ok_or_else(|| BntRefusal::new("incomplete-proof", "Beacon release chain is incomplete."))?;
    let mined_release = match release_merkle_path_hex.map(str::trim).filter(|s| !s.is_empty()) {
        Some(bump_hex) => {
            let raw = decode_hex(bump_hex).map_err(|_| {
                BntRefusal::new("unmined-release", "Invalid releaseMerklePath hex.")
            })?;
            let bump = handcash_bitcoin::bump::Bump::from_bytes(&raw).map_err(|e| {
                BntRefusal::new("unmined-release", format!("Invalid releaseMerklePath BUMP: {e}"))
            })?;
            if bump.block_height == 0 {
                return Err(BntRefusal::new(
                    "unmined-release",
                    "BRC-253 §11.6: releaseMerklePath block height must be > 0.",
                ));
            }
            let computed_root = bump.compute_merkle_root(&tip_txid).map_err(|e| {
                BntRefusal::new(
                    "unmined-release",
                    format!("BRC-253 §11.6: releaseMerklePath does not prove release tx: {e}"),
                )
            })?;
            let header = header_chain.verified_header(bump.block_height).ok_or_else(|| {
                BntRefusal::new(
                    "unmined-release",
                    format!("BRC-253 §11.6: verified block header at height {} unavailable.", bump.block_height),
                )
            })?;
            if !header.merkle_root.eq_ignore_ascii_case(&computed_root) {
                return Err(BntRefusal::new(
                    "unmined-release",
                    format!("BRC-253 §11.6: releaseMerklePath root mismatch at height {}.", bump.block_height),
                ));
            }
            true
        }
        None => false,
    };
    verify_ipt_beacon_release_chain(fields, chain, mined_release)
}

/// Verify a beacon release chain from a JSON request body (`beaconChain` + `releaseMerklePath`
/// or local mined BUMP in SQLite) against `services.engine` anchored PoW block headers.
pub(crate) fn verify_ipt_beacon_release_from_engine(
    services: &AppServices,
    summary: &SessionSummary,
    fields: &BntDeployFields,
    chain_txs: &[handcash_bitcoin::tx::Transaction],
    body: &Value,
) -> Result<IptReleaseProof, BntRefusal> {
    let tip_txid = chain_txs
        .last()
        .and_then(|t| t.txid_hex().ok())
        .ok_or_else(|| BntRefusal::new("incomplete-proof", "Beacon release chain is incomplete."))?;
    let merkle_hex = body
        .get("releaseMerklePath")
        .or_else(|| body.get("releaseBump"))
        .or_else(|| body.get("merklePath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mined_release = if let Some(bump_hex) = merkle_hex {
        services
            .engine
            .verify_tx_merkle_path_hex(&summary.account_id, summary.generation, &tip_txid, bump_hex)
            .map(|_| true)
            .map_err(|e| BntRefusal::new("unmined-release", format!("BRC-253 §11.6: {e}")))?
    } else {
        services
            .engine
            .verify_tx_mined_in_store(&summary.account_id, summary.generation, &tip_txid)
            .ok()
            .flatten()
            .is_some()
    };
    verify_ipt_beacon_release_chain(fields, chain_txs, mined_release)
}

/// Resolved local BRC-253 IPT authorization for spending a held IPT UTXO or completing
/// a seller's pre-signed 0xC3 IPT unlock during market/direct-offer settlement.
pub(crate) enum ResolvedIptAuth {
    LocalSingletonIssuer(handcash_primitives::keys::SecretKeyBytes),
    ReleaseSecret(Vec<u8>),
    ReleaseKeys(Vec<handcash_primitives::keys::SecretKeyBytes>),
}

/// Resolve local IPT spend authorization for `deploy`:
/// 1. Explicit `beaconChain` + verified MerklePath against PoW headers (BRC-253 §11.6),
/// 2. Durable verified mined release in local IPT beacon store,
/// 3. Local singleton issuer key (`m == 1 && iss.len() == 1 && iss[0] == own_ik`).
/// Returns `Ok(None)` when neither local issuer nor verified mined release is available.
pub(crate) fn resolve_local_ipt_spend_auth(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    deploy: &StoredBntDeploy,
    body: &Value,
) -> Result<Option<ResolvedIptAuth>, BntRefusal> {
    if let Some(chain_arr) = body.get("beaconChain").and_then(Value::as_array) {
        let mut chain_txs = Vec::with_capacity(chain_arr.len());
        for item in chain_arr {
            let Some(hex_s) = item.as_str() else {
                return Err(BntRefusal::new("bad-asset-args", "beaconChain entries must be hex transactions."));
            };
            let raw = decode_hex(hex_s.trim())
                .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid hex in beaconChain."))?;
            let tx = handcash_bitcoin::tx::Transaction::from_ef_bytes(&raw)
                .map_err(|e| BntRefusal::new("bad-asset-args", format!("Invalid tx in beaconChain: {e}")))?;
            chain_txs.push(tx);
        }
        return match verify_ipt_beacon_release_from_engine(services, summary, &deploy.fields, &chain_txs, body)? {
            IptReleaseProof::HashSecret(secret) => Ok(Some(ResolvedIptAuth::ReleaseSecret(secret))),
            IptReleaseProof::DisclosedKeys(keys) => {
                let ordered = order_release_keys_for_deploy(&deploy.fields, &keys)?;
                Ok(Some(ResolvedIptAuth::ReleaseKeys(ordered)))
            }
        };
    }
    if let Some(beacon) = load_ipt_beacon_for_deploy(services, summary, deploy) {
        if beacon.released {
            if let Some(ref s_hex) = beacon.release_secret_hex {
                if let Ok(sec) = decode_hex(s_hex) {
                    if sec.len() == 32 {
                        return Ok(Some(ResolvedIptAuth::ReleaseSecret(sec)));
                    }
                }
            }
            if !beacon.release_keys_priv_hex.is_empty() {
                let raw_keys: Vec<handcash_primitives::keys::SecretKeyBytes> = beacon
                    .release_keys_priv_hex
                    .iter()
                    .filter_map(|h| handcash_primitives::keys::SecretKeyBytes::from_hex(h).ok())
                    .collect();
                if !raw_keys.is_empty() {
                    let ordered = order_release_keys_for_deploy(&deploy.fields, &raw_keys)?;
                    return Ok(Some(ResolvedIptAuth::ReleaseKeys(ordered)));
                }
            }
        }
    }
    let is_local_singleton = deploy.fields.iss.len() == 1
        && deploy.fields.m == 1
        && deploy.fields.iss[0].eq_ignore_ascii_case(&summary.identity_key);
    if is_local_singleton {
        let privkey = bnt_issuer_private_key(deriver, BntMode::Countersign)?;
        return Ok(Some(ResolvedIptAuth::LocalSingletonIssuer(privkey)));
    }
    Ok(None)
}

/// BRC-253 §9 & §11.6: verify an ordered beacon chain from `fields.bcn` through its mined release.
/// Refuses unmined releases, forged parents, disconnected chains, non-ALL|FORKID refreshes, or
/// fewer than `k` valid key-set disclosures (`src/wallet/bnt/release.ts:checkIptRelease`).
pub fn verify_ipt_beacon_release_chain(
    fields: &BntDeployFields,
    chain: &[handcash_bitcoin::tx::Transaction],
    mined_release: bool,
) -> Result<IptReleaseProof, BntRefusal> {
    if fields.mode != BntMode::Countersign {
        return Err(BntRefusal::new("bad-asset-args", "Asset is not a countersigned IPT."));
    }
    if chain.len() < 2 {
        return Err(BntRefusal::new("incomplete-proof", "Beacon release chain is incomplete."));
    }
    if chain.len() > MAX_IPT_BEACON_CHAIN {
        return Err(BntRefusal::new("bad-asset-args", "Beacon chain exceeds walk limit."));
    }
    let bcn = fields
        .bcn
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase().replace('.', "_"))
        .unwrap_or_default();
    let Some((first_txid, first_vout_s)) = bcn.split_once('_') else {
        return Err(BntRefusal::new("bad-asset-args", "Deploy names no valid beacon outpoint."));
    };
    let mut vout: u32 = first_vout_s
        .parse()
        .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid deploy beacon vout."))?;
    let mut parent = &chain[0];
    let parent_id0 = parent
        .txid_hex()
        .map_err(|_| BntRefusal::new("bad-asset-args", "Cannot hash genesis beacon tx."))?;
    if parent_id0 != first_txid {
        return Err(BntRefusal::new("bad-asset-args", "Beacon chain starts at a different transaction than deploy.bcn."));
    }
    let beacon_script = bnt_beacon_lock(fields)?;
    let issuer_keys = derived_issuer_clause_keys(fields)?;

    for idx in 1..chain.len() {
        let prev_out = parent
            .outputs
            .get(vout as usize)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Beacon vout out of range."))?;
        if prev_out.satoshis != 1 || prev_out.locking_script != beacon_script {
            return Err(BntRefusal::new("bad-asset-args", "Beacon output does not match deploy beacon script."));
        }
        let tx = &chain[idx];
        let parent_id = parent
            .txid_hex()
            .map_err(|_| BntRefusal::new("bad-asset-args", "Cannot hash beacon parent tx."))?;
        let matching_vins: Vec<usize> = tx
            .inputs
            .iter()
            .enumerate()
            .filter(|(_, inp)| inp.prev_txid.eq_ignore_ascii_case(&parent_id) && inp.prev_vout == vout)
            .map(|(vin, _)| vin)
            .collect();
        if matching_vins.len() != 1 {
            return Err(BntRefusal::new("bad-asset-args", "Beacon chain step must spend preceding beacon exactly once."));
        }
        let vin = matching_vins[0];
        let chunks = read_unlock_chunks(&tx.inputs[vin].unlocking_script)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Non-canonical beacon unlocking script."))?;
        let Some(branch) = chunks.last() else {
            return Err(BntRefusal::new("bad-asset-args", "Empty beacon unlocking script."));
        };
        let next_beacons: Vec<usize> = tx
            .outputs
            .iter()
            .enumerate()
            .filter(|(_, o)| o.locking_script == beacon_script)
            .map(|(i, _)| i)
            .collect();
        match branch {
            UnlockChunk::Op0 => {
                // Release branch: must be final tx and write NO next beacon.
                if idx != chain.len() - 1 || !next_beacons.is_empty() {
                    return Err(BntRefusal::new("bad-asset-args", "Beacon release cannot continue the beacon chain."));
                }
                if !mined_release {
                    return Err(BntRefusal::new("unmined-release", "BRC-253 §11.6: beacon release must be proven mined before claiming."));
                }
                let prefix = &chunks[..chunks.len() - 1];
                if let Some(ref rel_hex) = fields.rel {
                    if prefix.len() != 1 {
                        return Err(BntRefusal::new("bad-asset-args", "Hash release unlock must push exactly 1 preimage."));
                    }
                    let UnlockChunk::Data(secret) = &prefix[0] else {
                        return Err(BntRefusal::new("bad-asset-args", "Invalid hash release secret push."));
                    };
                    if secret.len() != 32 {
                        return Err(BntRefusal::new("bad-asset-args", "Release secret must be 32 bytes."));
                    }
                    let expected = decode_hex(rel_hex)
                        .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid deploy rel hash."))?;
                    if hash160(secret).as_slice() != expected.as_slice() {
                        return Err(BntRefusal::new("bad-asset-args", "Release secret does not match deploy hash."));
                    }
                    return Ok(IptReleaseProof::HashSecret(secret.clone()));
                } else if let (Some(ref relk), Some(k)) = (&fields.relk, fields.k) {
                    if prefix.is_empty() || !matches!(prefix[0], UnlockChunk::Op0) {
                        return Err(BntRefusal::new("bad-asset-args", "Key-set beacon release missing OP_0 multisig dummy."));
                    }
                    let mut sigs = Vec::with_capacity(prefix.len() - 1);
                    for c in &prefix[1..] {
                        let UnlockChunk::Data(b) = c else {
                            return Err(BntRefusal::new("bad-asset-args", "Invalid key-set release signature push."));
                        };
                        sigs.push(b.as_slice());
                    }
                    let mut rel_pubs = Vec::with_capacity(relk.len());
                    for rk in relk {
                        let raw = decode_hex(rk)
                            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid relk pubkey hex."))?;
                        let arr: [u8; 33] = raw
                            .try_into()
                            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid relk pubkey length."))?;
                        rel_pubs.push(arr);
                    }
                    verify_multisig_sigs(tx, vin, &beacon_script, 1, &rel_pubs, k, &sigs, false)
                        .map_err(|e| BntRefusal::new("bad-asset-args", format!("Key-set beacon release sigs invalid: {e}")))?;
                    let spent_op = format!("{parent_id}_{vout}");
                    let keys = disclosed_release_keys(tx, &spent_op, relk, k).ok_or_else(|| {
                        BntRefusal::new("bad-asset-args", "Fewer than k valid release keys disclosed in OP_RETURN.")
                    })?;
                    return Ok(IptReleaseProof::DisclosedKeys(keys));
                } else {
                    return Err(BntRefusal::new("bad-asset-args", "Deploy has no valid release clause."));
                }
            }
            UnlockChunk::Op1 => {
                // Issuer refresh hop: verify ALL|FORKID issuer signature(s) and single next beacon at vout 0.
                let prefix = &chunks[..chunks.len() - 1];
                if issuer_keys.len() == 1 && fields.m == 1 {
                    if prefix.len() != 1 {
                        return Err(BntRefusal::new("bad-asset-args", "Single-issuer beacon refresh requires 1 signature."));
                    }
                    let UnlockChunk::Data(sig) = &prefix[0] else {
                        return Err(BntRefusal::new("bad-asset-args", "Invalid beacon issuer signature."));
                    };
                    verify_bnt_ecdsa_sig(tx, vin, &beacon_script, 1, &issuer_keys[0], sig, true)
                        .map_err(|e| BntRefusal::new("bad-asset-args", format!("Beacon refresh signature invalid: {e}")))?;
                } else {
                    if prefix.is_empty() || !matches!(prefix[0], UnlockChunk::Op0) {
                        return Err(BntRefusal::new("bad-asset-args", "Shared-issuer beacon refresh missing OP_0 dummy."));
                    }
                    let mut sigs = Vec::with_capacity(prefix.len() - 1);
                    for c in &prefix[1..] {
                        let UnlockChunk::Data(b) = c else {
                            return Err(BntRefusal::new("bad-asset-args", "Invalid beacon multisig signature."));
                        };
                        sigs.push(b.as_slice());
                    }
                    verify_multisig_sigs(tx, vin, &beacon_script, 1, &issuer_keys, fields.m, &sigs, true)
                        .map_err(|e| BntRefusal::new("bad-asset-args", format!("Beacon refresh multisig invalid: {e}")))?;
                }
                if next_beacons != vec![0] || tx.outputs[0].satoshis != 1 {
                    return Err(BntRefusal::new("bad-asset-args", "Beacon refresh must write exactly one 1-sat next beacon at output 0."));
                }
                parent = tx;
                vout = 0;
            }
            _ => return Err(BntRefusal::new("bad-asset-args", "Non-canonical beacon branch selector.")),
        }
    }
    Err(BntRefusal::new("incomplete-proof", "Beacon chain has no release spend."))
}

/// Compute IPT snapshot badge/status metadata using preloaded beacon and proposal stores.
fn compute_ipt_snapshot_status_with_stores(
    summary: &SessionSummary,
    deploy: &StoredBntDeploy,
    beacon_store: &IptBeaconStore,
    proposals: &[IptPendingProposal],
) -> (Option<String>, Option<String>, usize, bool, Option<String>) {
    let is_issuer = deploy
        .fields
        .iss
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&summary.identity_key));
    let beacon = lookup_ipt_beacon_in_store(beacon_store, deploy);
    let beacon_tip = beacon
        .map(|b| b.tip_outpoint.clone())
        .or_else(|| deploy.fields.bcn.clone());
    let now_sec = (now_ms().max(0) as u64) / 1000;
    let sil = deploy.fields.sil.unwrap_or(BNT_MIN_SILENCE_SECONDS);
    let phase = if deploy.phase.as_deref() == Some("released") || beacon.is_some_and(|b| b.released) {
        "released".to_string()
    } else if let Some(b) = beacon {
        let obs = [IptBeaconObservation {
            mined_at: Some(b.tip_time_sec),
            retired: b.retired,
            released: b.released,
        }];
        ipt_phase_of(&obs, sil, now_sec.max(b.tip_time_sec)).as_str().to_string()
    } else if deploy.phase.as_deref() == Some("active") {
        "live".to_string()
    } else {
        "unknown".to_string()
    };

    let matching: Vec<&IptPendingProposal> = proposals
        .iter()
        .filter(|p| deploy_matches_asset_id(deploy, &p.asset_id))
        .collect();
    let pending_count = matching.iter().filter(|p| p.status == "pending").count();
    let latest_refused = matching
        .iter()
        .max_by_key(|p| p.updated_at_ms)
        .is_some_and(|p| p.status == "refused");
    let status = if pending_count > 0 {
        "proposal-pending"
    } else if phase == "released" {
        "released"
    } else if latest_refused {
        "refused"
    } else {
        "issuer-accepted"
    };
    (Some(phase), Some(status.to_string()), pending_count, is_issuer, beacon_tip)
}

/// Compute IPT snapshot badge/status metadata for `SnapshotBntAsset` and `listCountersignedAssets`.
pub(crate) fn compute_ipt_snapshot_status(
    services: &AppServices,
    summary: &SessionSummary,
    deploy: &StoredBntDeploy,
) -> (Option<String>, Option<String>, usize, bool, Option<String>) {
    let beacon_store = load_ipt_beacon_store(services, summary);
    let proposals = load_pending_ipt_proposals(services, summary);
    compute_ipt_snapshot_status_with_stores(summary, deploy, &beacon_store, &proposals)
}

// ── EF Prevout Parsing, Sender-Funded Proposals, Acceptance Validation & Multisig Assembly ──

fn read_varint_slice(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let first = *buf.get(*pos)?;
    *pos += 1;
    match first {
        0..=0xfc => Some(first as u64),
        0xfd => {
            let b: [u8; 2] = buf.get(*pos..*pos + 2)?.try_into().ok()?;
            *pos += 2;
            Some(u16::from_le_bytes(b) as u64)
        }
        0xfe => {
            let b: [u8; 4] = buf.get(*pos..*pos + 4)?.try_into().ok()?;
            *pos += 4;
            Some(u32::from_le_bytes(b) as u64)
        }
        0xff => {
            let b: [u8; 8] = buf.get(*pos..*pos + 8)?.try_into().ok()?;
            *pos += 8;
            Some(u64::from_le_bytes(b))
        }
    }
}

/// Parse BRC-30 Extended Format (`version + 0000000000EF + ...`) returning both the `Transaction`
/// and each input's `(satoshis, locking_script)` prevout.
pub fn parse_ef_with_prevouts(
    ef: &[u8],
) -> Result<(handcash_bitcoin::tx::Transaction, Vec<(u64, Vec<u8>)>), BntRefusal> {
    if ef.len() < 16 || ef.len() > MAX_IPT_WIRE_BYTES || &ef[4..10] != &[0, 0, 0, 0, 0, 0xef] {
        return Err(BntRefusal::new("bad-asset-args", "Not a valid BRC-30 EF transaction."));
    }
    let version = u32::from_le_bytes(std::array::from_fn(|j| ef[j]));
    let mut pos = 10usize;
    let in_count = read_varint_slice(ef, &mut pos)
        .ok_or_else(|| BntRefusal::new("bad-asset-args", "Invalid EF input count."))? as usize;
    if in_count == 0 || in_count > 1024 {
        return Err(BntRefusal::new("bad-asset-args", "EF input count out of bounds."));
    }
    let mut inputs = Vec::with_capacity(in_count);
    let mut prevouts = Vec::with_capacity(in_count);
    for _ in 0..in_count {
        let prev_raw = ef.get(pos..pos + 32)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF input txid."))?;
        pos += 32;
        let mut prev_be = prev_raw.to_vec();
        prev_be.reverse();
        let prev_vout = u32::from_le_bytes(
            ef.get(pos..pos + 4)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF input vout."))?,
        );
        pos += 4;
        let script_len = read_varint_slice(ef, &mut pos)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF unlock len."))? as usize;
        let unlock = ef.get(pos..pos + script_len)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF unlock script."))?
            .to_vec();
        pos += script_len;
        let sequence = u32::from_le_bytes(
            ef.get(pos..pos + 4)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF sequence."))?,
        );
        pos += 4;
        let prev_sats = u64::from_le_bytes(
            ef.get(pos..pos + 8)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF prevout sats."))?,
        );
        pos += 8;
        let prev_script_len = read_varint_slice(ef, &mut pos)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF prevout script len."))? as usize;
        let prev_script = ef.get(pos..pos + prev_script_len)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF prevout script."))?
            .to_vec();
        pos += prev_script_len;
        inputs.push(handcash_bitcoin::tx::TxInput {
            prev_txid: encode_hex(&prev_be),
            prev_vout,
            unlocking_script: unlock,
            sequence,
        });
        prevouts.push((prev_sats, prev_script));
    }
    let out_count = read_varint_slice(ef, &mut pos)
        .ok_or_else(|| BntRefusal::new("bad-asset-args", "Invalid EF output count."))? as usize;
    if out_count == 0 || out_count > 1024 {
        return Err(BntRefusal::new("bad-asset-args", "EF output count out of bounds."));
    }
    let mut outputs = Vec::with_capacity(out_count);
    for _ in 0..out_count {
        let sats = u64::from_le_bytes(
            ef.get(pos..pos + 8)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF output sats."))?,
        );
        pos += 8;
        let slen = read_varint_slice(ef, &mut pos)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF output script len."))? as usize;
        let script = ef.get(pos..pos + slen)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF output script."))?
            .to_vec();
        pos += slen;
        outputs.push(handcash_bitcoin::tx::TxOutput {
            satoshis: sats,
            locking_script: script,
        });
    }
    let lock_time = u32::from_le_bytes(
        ef.get(pos..pos + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Truncated EF locktime."))?,
    );
    pos += 4;
    if pos != ef.len() {
        return Err(BntRefusal::new("bad-asset-args", "Trailing bytes in EF transaction."));
    }
    Ok((handcash_bitcoin::tx::Transaction { version, inputs, outputs, lock_time }, prevouts))
}

fn pick_default_p2pkh_funding_utxo(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    min_sats: u64,
    exclude_outpoints: &HashSet<String>,
) -> Result<(handcash_storage::UtxoRecord, Vec<u8>, handcash_primitives::keys::SecretKeyBytes), BntRefusal> {
    let candidates = services
        .engine
        .block_on(services.engine.list_utxos_by_basket(
            &summary.account_id,
            summary.generation,
            "default".to_string(),
        ))
        .map_err(|e| BntRefusal::new("insufficient-fee", format!("Failed to list funding UTXOs: {e}")))?;
    let mut eligible: Vec<(handcash_storage::UtxoRecord, Option<Vec<u8>>)> = candidates
        .into_iter()
        .filter(|(u, _)| {
            matches!(
                u.state,
                handcash_storage::UtxoState::Spendable | handcash_storage::UtxoState::UnconfirmedChange
            ) && u.basket == "default"
                && u.satoshis > 1
                && u.satoshis >= min_sats
                && !exclude_outpoints.contains(&normalize_outpoint_key(&u.outpoint))
        })
        .collect();
    eligible.sort_by_key(|(u, _)| u.satoshis);
    let bill_root = services
        .engine
        .active_bill_root(&summary.account_id, summary.generation);
    for (u, script_opt) in eligible {
        let Ok(privkey) = handcash_engine::send::derive_utxo_signing_key_with_bill_root(
            deriver,
            bill_root.as_ref(),
            &u,
        ) else {
            continue;
        };
        let Ok(pubkey) = privkey.public_key_compressed() else {
            continue;
        };
        let expected_script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pubkey);
        let prev_script = script_opt.unwrap_or_else(|| expected_script.clone());
        if prev_script != expected_script {
            continue;
        }
        return Ok((u, prev_script, privkey));
    }
    Err(BntRefusal::new("fee", "No eligible P2PKH funding UTXO available to cover IPT fee."))
}

/// Build a BRC-253 §6 sender-funded IPT proposal EF (for shared m-of-n issuers or sender-funded transfers).
/// Asset inputs (signed 0xC1) precede a signed P2PKH funding input (0x41) with optional P2PKH change output,
/// so cosigners can sign with ALL|FORKID (0x41) without mutating inputs or outputs.
pub fn build_ipt_sender_funded_proposal_ef(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    asset_inputs: &[(&str, u32, &[u8], &handcash_primitives::keys::SecretKeyBytes)],
    asset_outputs: &[(u64, Vec<u8>)],
    amount: u64,
) -> Result<IptProposal, BntRefusal> {
    if asset_inputs.is_empty() || asset_outputs.is_empty() {
        return Err(BntRefusal::new("bad-asset-args", "IPT proposal requires inputs and outputs."));
    }
    let exclude: HashSet<String> = asset_inputs
        .iter()
        .map(|(txid, vout, _, _)| normalize_outpoint_key(&format!("{txid}.{vout}")))
        .collect();
    let deficit = asset_outputs.len().saturating_sub(asset_inputs.len()) as u64;
    let est_fee: u64 = 120;
    let (fund_u, fund_script, fund_priv) =
        pick_default_p2pkh_funding_utxo(services, summary, deriver, deficit + est_fee, &exclude)?;

    let mut tx_inputs: Vec<handcash_bitcoin::tx::TxInput> = asset_inputs
        .iter()
        .map(|(txid, vout, _, _)| handcash_bitcoin::tx::TxInput {
            prev_txid: txid.trim().to_ascii_lowercase(),
            prev_vout: *vout,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        })
        .collect();
    tx_inputs.push(handcash_bitcoin::tx::TxInput {
        prev_txid: fund_u.txid.trim().to_ascii_lowercase(),
        prev_vout: fund_u.vout,
        unlocking_script: Vec::new(),
        sequence: 0xffff_ffff,
    });

    let mut tx_outputs: Vec<handcash_bitcoin::tx::TxOutput> = asset_outputs
        .iter()
        .map(|(sats, script)| handcash_bitcoin::tx::TxOutput {
            satoshis: *sats,
            locking_script: script.clone(),
        })
        .collect();
    let change_sats = fund_u.satoshis.saturating_sub(deficit + est_fee);
    if change_sats >= 546 {
        tx_outputs.push(handcash_bitcoin::tx::TxOutput {
            satoshis: change_sats,
            locking_script: fund_script.clone(),
        });
    }

    let mut tx = handcash_bitcoin::tx::Transaction {
        version: 1,
        inputs: tx_inputs,
        outputs: tx_outputs,
        lock_time: 0,
    };
    for (vin, (_, _, prev_script, holder_key)) in asset_inputs.iter().enumerate() {
        let digest = handcash_bitcoin::signer::bip143_sighash(
            &tx,
            vin,
            prev_script,
            1,
            IPT_HOLDER_SIGHASH,
        )
        .map_err(|e| BntRefusal::new("invalid-build", format!("IPT sender-funded sighash failed: {e}")))?;
        let mut sig = handcash_primitives::keys::sign_ecdsa_der(holder_key, &digest)
            .map_err(|e| BntRefusal::new("invalid-build", format!("IPT holder sign failed: {e}")))?;
        sig.push(IPT_HOLDER_SIGHASH as u8);
        let mut unlock = Vec::with_capacity(sig.len() + 2);
        push_data(&mut unlock, &sig);
        tx.inputs[vin].unlocking_script = unlock;
    }
    let fee_vin = tx.inputs.len() - 1;
    handcash_bitcoin::signer::sign_p2pkh_input(
        &mut tx,
        fee_vin,
        &fund_priv,
        &fund_script,
        fund_u.satoshis,
        handcash_bitcoin::signer::SIGHASH_ALL_FORKID,
    )
    .map_err(|e| BntRefusal::new("invalid-build", format!("Funding sign failed: {e}")))?;

    let mut prevouts: Vec<(u64, &[u8])> = asset_inputs.iter().map(|(_, _, s, _)| (1u64, *s)).collect();
    prevouts.push((fund_u.satoshis, fund_script.as_slice()));
    let ef = tx
        .to_ef_bytes(&prevouts)
        .map_err(|e| BntRefusal::new("invalid-build", format!("EF serialization failed: {e}")))?;
    let request_id = encode_hex(&sha256(&ef));
    let input_outpoints = asset_inputs
        .iter()
        .map(|(txid, vout, _, _)| format!("{txid}.{vout}"))
        .collect();
    Ok(IptProposal {
        request_id,
        ef_bytes: ef,
        input_outpoints,
        amount,
    })
}

/// Produce one `SIGHASH_ALL|FORKID` (0x41) derived `ipt issuer` signature hex per asset input.
pub fn produce_ipt_cosignatures(
    proposal_ef: &[u8],
    deriver: &KeyDeriver,
    asset_input_count: usize,
) -> Result<Vec<String>, BntRefusal> {
    let (tx, prevouts) = parse_ef_with_prevouts(proposal_ef)?;
    if asset_input_count == 0 || asset_input_count > tx.inputs.len() {
        return Err(BntRefusal::new("bad-asset-args", "Invalid asset input count for cosigning."));
    }
    let issuer_priv = bnt_issuer_private_key(deriver, BntMode::Countersign)?;
    let mut sigs = Vec::with_capacity(asset_input_count);
    for vin in 0..asset_input_count {
        let (prev_sats, ref prev_script) = prevouts[vin];
        let digest = handcash_bitcoin::signer::bip143_sighash(
            &tx,
            vin,
            prev_script,
            prev_sats,
            handcash_bitcoin::signer::SIGHASH_ALL_FORKID,
        )
        .map_err(|e| BntRefusal::new("invalid-build", format!("Cosign sighash failed: {e}")))?;
        let mut sig = handcash_primitives::keys::sign_ecdsa_der(&issuer_priv, &digest)
            .map_err(|e| BntRefusal::new("invalid-build", format!("Cosign sign failed: {e}")))?;
        sig.push(handcash_bitcoin::signer::SIGHASH_ALL_FORKID as u8);
        sigs.push(encode_hex(&sig));
    }
    Ok(sigs)
}

/// Verify one issuer's `Cosigned` signature vector against the proposal EF and derived `ipt issuer` key.
pub fn verify_ipt_cosignatures(
    proposal_ef: &[u8],
    expected_prev_scripts: &[&[u8]],
    issuer_ik: &str,
    signatures: &[String],
) -> Result<(), BntRefusal> {
    let (tx, prevouts) = parse_ef_with_prevouts(proposal_ef)?;
    if expected_prev_scripts.is_empty() || signatures.len() != expected_prev_scripts.len() || expected_prev_scripts.len() > tx.inputs.len() {
        return Err(BntRefusal::new("bad-asset-args", "Cosignature count mismatch."));
    }
    let issuer_pub = bnt_issuer_key_of(issuer_ik, BntMode::Countersign)?;
    for vin in 0..expected_prev_scripts.len() {
        if prevouts[vin].1.as_slice() != expected_prev_scripts[vin] {
            return Err(BntRefusal::new("bad-asset-args", "Proposal prevout script mismatch."));
        }
        let sig_bytes = decode_hex(&signatures[vin])
            .map_err(|_| BntRefusal::new("bad-asset-args", "Malformed cosignature hex."))?;
        verify_bnt_ecdsa_sig(&tx, vin, expected_prev_scripts[vin], prevouts[vin].0, &issuer_pub, &sig_bytes, true)
            .map_err(|e| BntRefusal::new("bad-asset-args", format!("Invalid issuer cosignature at input {vin}: {e}")))?;
    }
    Ok(())
}

/// Assemble a completed m-of-n shared-issuer IPT transaction once `m` valid issuer cosignatures are collected.
pub(crate) fn assemble_ipt_multisig_tx(
    proposal_ef: &[u8],
    deploy: &StoredBntDeploy,
    expected_prev_scripts: &[&[u8]],
    cosignatures: &std::collections::BTreeMap<String, Vec<String>>,
) -> Result<(handcash_bitcoin::tx::Transaction, Vec<u8>), BntRefusal> {
    let (mut tx, prevouts) = parse_ef_with_prevouts(proposal_ef)?;
    let asset_count = expected_prev_scripts.len();
    if asset_count == 0 || asset_count > tx.inputs.len() {
        return Err(BntRefusal::new("bad-asset-args", "Invalid proposal asset input count."));
    }
    let m = deploy.fields.m as usize;
    let mut ordered_issuers: Vec<(&String, &Vec<String>)> = Vec::new();
    for iss in &deploy.fields.iss {
        let low = iss.trim().to_ascii_lowercase();
        if let Some(sigs) = cosignatures.get(&low) {
            if sigs.len() == asset_count {
                ordered_issuers.push((iss, sigs));
                if ordered_issuers.len() == m {
                    break;
                }
            }
        }
    }
    if ordered_issuers.len() < m {
        return Err(BntRefusal::new("incomplete-proof", format!("Need {m} issuer cosignatures, have {}.", ordered_issuers.len())));
    }
    let is_multisig = deploy.fields.iss.len() > 1 || deploy.fields.m > 1;
    for vin in 0..asset_count {
        let mut pos = 0usize;
        let holder_sig = read_script_push(&tx.inputs[vin].unlocking_script, &mut pos)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Missing holder signature in proposal input."))?
            .to_vec();
        let mut unlock = Vec::new();
        if is_multisig {
            unlock.push(OP_0); // OP_CHECKMULTISIG dummy
        }
        for (_, sigs) in &ordered_issuers {
            let sb = decode_hex(&sigs[vin])
                .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid cosig hex."))?;
            push_data(&mut unlock, &sb);
        }
        unlock.push(OP_1); // issuer OP_IF branch
        push_data(&mut unlock, &holder_sig);
        tx.inputs[vin].unlocking_script = unlock;
    }
    // Cryptographically verify every asset input script before returning.
    for vin in 0..asset_count {
        let parsed = parse_bnt_script_output(expected_prev_scripts[vin])
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Invalid IPT prevout script."))?;
        let (holder, rules) = match parsed {
            ParsedBntScript::Held { holder, rules, .. } | ParsedBntScript::Deploy { holder, rules, .. } => (holder, rules),
            _ => return Err(BntRefusal::new("bad-asset-args", "Non-held IPT input.")),
        };
        verify_bnt_input_sig(&tx, vin, expected_prev_scripts[vin], prevouts[vin].0, &holder, &rules)
            .map_err(|e| BntRefusal::new("bad-asset-args", format!("Assembled multisig IPT input {vin} invalid: {e}")))?;
    }
    let prev_refs: Vec<(u64, &[u8])> = prevouts.iter().map(|(s, sc)| (*s, sc.as_slice())).collect();
    let signed_ef = tx
        .to_ef_bytes(&prev_refs)
        .map_err(|e| BntRefusal::new("invalid-build", format!("Failed to encode signed EF: {e}")))?;
    Ok((tx, signed_ef))
}

/// BRC-253 §7: cryptographically validate an acceptor's completed `signed_ef` against the exact
/// `proposal_ef` and `deploy` rules before crediting, finalizing, or broadcasting.
pub(crate) fn validate_ipt_acceptance_ef(
    proposal_ef: &[u8],
    signed_ef: &[u8],
    deploy: &StoredBntDeploy,
    expected_prev_scripts: &[&[u8]],
) -> Result<(String, handcash_bitcoin::tx::Transaction, Vec<(u64, Vec<u8>)>), BntRefusal> {
    let (orig_tx, orig_prevs) = parse_ef_with_prevouts(proposal_ef)?;
    let (signed_tx, signed_prevs) = parse_ef_with_prevouts(signed_ef)?;
    let asset_count = expected_prev_scripts.len();
    if asset_count == 0 || asset_count > orig_tx.inputs.len() {
        return Err(BntRefusal::new("bad-asset-args", "Invalid proposal asset inputs."));
    }
    let sender_funded = orig_tx.inputs.len() > asset_count;
    if signed_tx.version != orig_tx.version || signed_tx.lock_time != orig_tx.lock_time {
        return Err(BntRefusal::new("bad-asset-args", "IPT acceptance altered version or locktime."));
    }
    if signed_tx.outputs.len() != orig_tx.outputs.len() {
        return Err(BntRefusal::new("bad-asset-args", "IPT acceptance altered output count."));
    }
    for (o, s) in orig_tx.outputs.iter().zip(signed_tx.outputs.iter()) {
        if o.satoshis != s.satoshis || o.locking_script != s.locking_script {
            return Err(BntRefusal::new("bad-asset-args", "IPT acceptance modified a proposal output."));
        }
    }
    if sender_funded {
        if signed_tx.inputs.len() != orig_tx.inputs.len() {
            return Err(BntRefusal::new("bad-asset-args", "Sender-funded IPT acceptance altered input count."));
        }
    } else if signed_tx.inputs.len() != orig_tx.inputs.len() + 1 {
        return Err(BntRefusal::new("bad-asset-args", "Acceptor-funded IPT acceptance must append exactly 1 fee input."));
    }
    let mut asset_outpoints = HashSet::new();
    for vin in 0..asset_count {
        let oi = &orig_tx.inputs[vin];
        let si = &signed_tx.inputs[vin];
        if oi.prev_txid != si.prev_txid || oi.prev_vout != si.prev_vout || si.sequence != 0xffff_ffff {
            return Err(BntRefusal::new("bad-asset-args", "IPT acceptance changed an asset input outpoint or sequence."));
        }
        if orig_prevs[vin].1.as_slice() != expected_prev_scripts[vin]
            || signed_prevs[vin].1.as_slice() != expected_prev_scripts[vin]
            || signed_prevs[vin].0 != 1
        {
            return Err(BntRefusal::new("bad-asset-args", "IPT acceptance prevout script or satoshis mismatch."));
        }
        asset_outpoints.insert(normalize_outpoint_key(&format!("{}.{}", oi.prev_txid, oi.prev_vout)));
        // Verify holder signature preserved verbatim at tail of unlocking script.
        let mut pos = 0usize;
        let orig_holder_sig = read_script_push(&oi.unlocking_script, &mut pos)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Missing holder sig in original proposal."))?;
        let signed_chunks = read_unlock_chunks(&si.unlocking_script)
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Non-canonical accepted unlocking script."))?;
        if signed_chunks.len() < 3 {
            return Err(BntRefusal::new("bad-asset-args", "Accepted unlocking script too short."));
        }
        let Some(UnlockChunk::Data(signed_holder_sig)) = signed_chunks.last() else {
            return Err(BntRefusal::new("bad-asset-args", "Missing holder sig in accepted input."));
        };
        if signed_holder_sig.as_slice() != orig_holder_sig {
            return Err(BntRefusal::new("bad-asset-args", "IPT acceptance altered holder signature."));
        }
        if !matches!(signed_chunks[signed_chunks.len() - 2], UnlockChunk::Op1) {
            return Err(BntRefusal::new("bad-asset-args", "IPT acceptance did not take OP_1 issuer branch."));
        }
        let parsed = parse_bnt_script_output(expected_prev_scripts[vin])
            .ok_or_else(|| BntRefusal::new("bad-asset-args", "Invalid IPT source output script."))?;
        let (holder, rules) = match parsed {
            ParsedBntScript::Held { holder, rules, .. } | ParsedBntScript::Deploy { holder, rules, .. } => (holder, rules),
            _ => return Err(BntRefusal::new("bad-asset-args", "Invalid IPT input form.")),
        };
        // Ensure the rules match the deploy's derived issuer keys.
        let expected_issuers = derived_issuer_clause_keys(&deploy.fields)?;
        match &rules {
            ParsedBntRules::Countersign { issuer_m, issuer_keys, .. } => {
                if *issuer_m != deploy.fields.m || *issuer_keys != expected_issuers {
                    return Err(BntRefusal::new("bad-asset-args", "IPT input rules do not match deploy issuers."));
                }
            }
            ParsedBntRules::Open => return Err(BntRefusal::new("bad-asset-args", "Not a countersigned IPT input.")),
        }
        verify_bnt_input_sig(&signed_tx, vin, expected_prev_scripts[vin], 1, &holder, &rules)
            .map_err(|e| BntRefusal::new("bad-asset-args", format!("Invalid IPT acceptance signature at input {vin}: {e}")))?;
    }
    // Verify fee input(s): non-BNT, distinct from asset inputs, final sequence, covers outputs + >= 1 sat fee.
    let mut total_in_sats: u64 = asset_count as u64;
    for fee_vin in asset_count..signed_tx.inputs.len() {
        let fi = &signed_tx.inputs[fee_vin];
        if fi.sequence != 0xffff_ffff {
            return Err(BntRefusal::new("bad-asset-args", "Fee input must have final sequence."));
        }
        let fop = normalize_outpoint_key(&format!("{}.{}", fi.prev_txid, fi.prev_vout));
        if asset_outpoints.contains(&fop) {
            return Err(BntRefusal::new("bad-asset-args", "Fee input reuses an IPT asset outpoint."));
        }
        let (fsats, ref fscript) = signed_prevs[fee_vin];
        if fsats < 1 || parse_bnt_script_output(fscript).is_some() {
            return Err(BntRefusal::new("bad-asset-args", "Invalid IPT fee input script or satoshis."));
        }
        if !handcash_bitcoin::signer::verify_p2pkh_input(&signed_tx, fee_vin, fscript, fsats).unwrap_or(false) {
            return Err(BntRefusal::new("bad-asset-args", "Invalid IPT fee input signature."));
        }
        total_in_sats = total_in_sats.saturating_add(fsats);
    }
    let total_out_sats: u64 = signed_tx.outputs.iter().map(|o| o.satoshis).sum();
    if total_in_sats <= total_out_sats {
        return Err(BntRefusal::new("bad-asset-args", "Accepted IPT tx pays zero or negative miner fee."));
    }
    let request_id = encode_hex(&sha256(proposal_ef));
    Ok((request_id, signed_tx, signed_prevs))
}

fn finalize_accepted_ipt_proposal(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    deploy: &StoredBntDeploy,
    pending: &mut IptPendingProposal,
    signed_tx: &handcash_bitcoin::tx::Transaction,
    origin: Option<String>,
) -> Result<String, BntRefusal> {
    let txid = signed_tx
        .txid_hex()
        .map_err(|e| BntRefusal::new("invalid-build", format!("Cannot hash accepted IPT tx: {e}")))?;
    let raw_tx = signed_tx
        .to_bytes()
        .map_err(|e| BntRefusal::new("invalid-build", format!("Cannot serialize accepted IPT tx: {e}")))?;
    let mut beef = handcash_bitcoin::beef::Beef::default();
    // Hydrate local parent sources (preserving BUMPs) so AtomicBEEF/delivery carries full ancestry.
    for inp in &signed_tx.inputs {
        if let Ok(Some((kind, bytes))) = services.engine.get_tx_source_bytes(
            &summary.account_id,
            summary.generation,
            &inp.prev_txid,
        ) {
            if kind == "beef" {
                if let Ok(pb) = handcash_bitcoin::beef::Beef::from_bytes(&bytes) {
                    beef.merge_beef(pb);
                }
            } else {
                let _ = beef.merge_raw_tx(&bytes);
            }
        }
    }
    let _ = beef.merge_raw_tx(&raw_tx);
    beef.link_matching_bumps();
    let atomic_beef = beef.to_atomic_bytes(&txid).unwrap_or_else(|_| raw_tx.clone());
    let _ = services.engine.block_on(services.engine.upsert_tx_blob(
        &summary.account_id,
        summary.generation,
        txid.clone(),
        "beef".to_string(),
        atomic_beef.clone(),
    ));

    // Best-effort broadcast when online (never blocks local finalization).
    if !services.is_network_disabled() {
        let _ = services.engine.block_on(services.engine.broadcast_beef_bytes(
            &summary.account_id,
            summary.generation,
            &atomic_beef,
        ));
    }

    let basket = bnt_basket(deploy.fields.kind, BntMode::Countersign);
    let pay_script = decode_hex(&pending.pay_script_hex).unwrap_or_default();
    let change_script = pending
        .change_script_hex
        .as_deref()
        .and_then(|h| decode_hex(h).ok());

    // Mark spent asset inputs in AccountStore.
    for op in &pending.inputs {
        let norm = normalize_outpoint_key(op);
        if let Some((ptxid, pvout_s)) = norm.split_once('.') {
            if let Ok(pvout) = pvout_s.parse::<u32>() {
                let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
                    &summary.account_id,
                    summary.generation,
                    handcash_storage::UtxoRecord {
                        outpoint: norm.clone(),
                        txid: ptxid.to_string(),
                        vout: pvout,
                        satoshis: 1,
                        basket: basket.to_string(),
                        state: handcash_storage::UtxoState::Spent,
                        is_change: false,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: Some(txid.clone()),
                    },
                    None,
                ));
            }
        }
    }
    // Persist self/change outputs into AccountStore.
    if pending.to_self && !pay_script.is_empty() {
        let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{txid}.0"),
                txid: txid.clone(),
                vout: 0,
                satoshis: 1,
                basket: basket.to_string(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    Some(&pending.asset_id),
                    &deploy.fields,
                    "held",
                    pending.amount,
                    &pending.pay_prefix,
                    &pending.pay_suffix,
                    &summary.identity_key,
                    "IPT units",
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(pay_script.clone()),
        ));
    }
    if let (Some(chg_amt), Some(ref chg_p), Some(ref chg_s), Some(ref chg_sc)) = (
        pending.change_amount,
        &pending.change_prefix,
        &pending.change_suffix,
        &change_script,
    ) {
        let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{txid}.1"),
                txid: txid.clone(),
                vout: 1,
                satoshis: 1,
                basket: basket.to_string(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    Some(&pending.asset_id),
                    &deploy.fields,
                    "held",
                    chg_amt,
                    chg_p,
                    chg_s,
                    &summary.identity_key,
                    "IPT change",
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(chg_sc.clone()),
        ));
    }

    let _ = update_ledger(services, summary, |ledger| {
        if !ledger.deploys.iter().any(|d| deploy_matches_asset_id(d, &deploy.asset_id)) {
            ledger.deploys.push(deploy.clone());
        }
        for op in &pending.inputs {
            let norm = normalize_outpoint_key(op);
            for row in &mut ledger.rows {
                if normalize_outpoint_key(&row.outpoint) == norm {
                    row.spent = true;
                    if row.form != "deploy" {
                        row.locking_script_hex.clear();
                    }
                }
            }
        }
        if pending.to_self && !ledger.rows.iter().any(|r| r.txid == txid && r.vout == 0) {
            ledger.rows.push(StoredBntRow {
                outpoint: format!("{txid}.0"),
                txid: txid.clone(),
                vout: 0,
                satoshis: 1,
                asset_id: pending.asset_id.clone(),
                basket: basket.to_string(),
                form: "held".to_string(),
                amount: pending.amount,
                authority: false,
                issued: None,
                locking_script_hex: pending.pay_script_hex.clone(),
                derivation_prefix: pending.pay_prefix.clone(),
                derivation_suffix: pending.pay_suffix.clone(),
                spent: false,
            });
        }
        if let (Some(chg_amt), Some(ref chg_p), Some(ref chg_s), Some(ref chg_hex)) = (
            pending.change_amount,
            &pending.change_prefix,
            &pending.change_suffix,
            &pending.change_script_hex,
        ) {
            if !ledger.rows.iter().any(|r| r.txid == txid && r.vout == 1) {
                ledger.rows.push(StoredBntRow {
                    outpoint: format!("{txid}.1"),
                    txid: txid.clone(),
                    vout: 1,
                    satoshis: 1,
                    asset_id: pending.asset_id.clone(),
                    basket: basket.to_string(),
                    form: "held".to_string(),
                    amount: chg_amt,
                    authority: false,
                    issued: None,
                    locking_script_hex: chg_hex.clone(),
                    derivation_prefix: chg_p.clone(),
                    derivation_suffix: chg_s.clone(),
                    spent: false,
                });
            }
        }
        Ok(())
    });

    pending.status = "accepted".to_string();
    pending.txid = Some(txid.clone());
    pending.updated_at_ms = now_ms();
    upsert_pending_ipt_proposal(services, summary, pending.clone());

    if !pending.to_self && !pending.recipient.eq_ignore_ascii_case(BNT_BURN_HOLDER) {
        let _ = deliver_bnt_transfer_to_peer_box(
            services,
            summary,
            deriver,
            &pending.recipient,
            &pending.script_asset_id,
            deploy,
            &txid,
            &atomic_beef,
            &pending.pay_prefix,
            &pending.pay_suffix,
        );
    }

    let label = deploy
        .fields
        .sym
        .as_deref()
        .or(deploy.fields.name.as_deref())
        .unwrap_or("Token");
    let is_burn = pending.recipient.eq_ignore_ascii_case(BNT_BURN_HOLDER);
    let transfer_method = if deploy.fields.kind == BntKind::Item {
        if is_burn { "burn-collectable" } else { "send-collectable" }
    } else if is_burn {
        "burn-token"
    } else {
        "send-token"
    };
    services.record_app_activity(
        summary,
        json!({
            "id": format!("ipt-transfer:{txid}"),
            "kind": "spent",
            "method": transfer_method,
            "origin": origin.unwrap_or_else(|| "handcash".to_string()),
            "txid": txid,
            "sats": 0,
            "status": "complete",
            "description": if is_burn {
                format!("Burned {} {label}", pending.amount)
            } else {
                format!("Sent {} {label}", pending.amount)
            },
            "counterparty": pending.recipient,
            "at": now_ms(),
        }),
    );
    services.bump_patch();
    Ok(txid)
}

fn is_allowed_ipt_http_endpoint(url: &str) -> bool {
    let low = url.trim().to_ascii_lowercase();
    low.starts_with("https://")
        || low.starts_with("http://127.0.0.1:")
        || low.starts_with("http://localhost:")
}

/// Submit a holder-signed BRC-253 IPT proposal to the remote issuer(s) via optional HTTPS endpoint
/// and/or BRC-78 `ipt` messagebox. If the remote issuer responds synchronously with a verified
/// `Accepted` transaction, immediately finalize & broadcast rather than stopping at `pending-issuer`.
#[allow(clippy::too_many_arguments)]
fn submit_remote_ipt_proposal(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    deploy: &StoredBntDeploy,
    mut pending: IptPendingProposal,
    req_wire: &IptWireMessage,
    issuer_endpoint: Option<&str>,
    origin: Option<String>,
) -> BridgeReply {
    let Ok(wire_json) = serde_json::to_string(req_wire) else {
        return BntRefusal::new("invalid-build", "Failed to serialize IPT request wire.").to_reply();
    };
    let prop_ef = BASE64.decode(&pending.proposal_ef_b64).unwrap_or_default();
    let prev_scripts_owned: Vec<Vec<u8>> = pending
        .expected_prev_scripts_hex
        .iter()
        .map(|h| decode_hex(h).unwrap_or_default())
        .collect();
    let prev_refs: Vec<&[u8]> = prev_scripts_owned.iter().map(|v| v.as_slice()).collect();

    // 1. Optional direct HTTP issuer endpoint (synchronous countersign roundtrip).
    if let Some(ep) = issuer_endpoint {
        if !services.is_network_disabled() && is_allowed_ipt_http_endpoint(ep) {
            let resp_text = services.engine.block_on(async {
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(12))
                    .build()
                    .ok()?;
                let resp = client
                    .post(ep)
                    .header("content-type", "application/json")
                    .header("x-handcash-sender", &summary.identity_key)
                    .body(wire_json.clone())
                    .send()
                    .await
                    .ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                resp.text().await.ok()
            });
            if let Some(text) = resp_text {
                if let Some(reply_msg) = parse_ipt_wire(&text) {
                    match reply_msg {
                        IptWireMessage::Accepted { asset, request, ef, .. }
                            if deploy_matches_asset_id(deploy, &asset) && request == pending.request_id =>
                        {
                            if let Ok(signed_ef) = BASE64.decode(&ef) {
                                if let Ok((_, signed_tx, _)) =
                                    validate_ipt_acceptance_ef(&prop_ef, &signed_ef, deploy, &prev_refs)
                                {
                                    if let Ok(txid) = finalize_accepted_ipt_proposal(
                                        services,
                                        summary,
                                        deriver,
                                        deploy,
                                        &mut pending,
                                        &signed_tx,
                                        origin,
                                    ) {
                                        return BridgeReply {
                                            status: 200,
                                            body: json!({
                                                "status": "complete",
                                                "assetId": pending.asset_id,
                                                "requestId": pending.request_id,
                                                "txid": txid,
                                                "amount": pending.amount.to_string(),
                                                "recipient": pending.recipient,
                                                "acceptedBy": "remote-issuer",
                                            })
                                            .to_string(),
                                        };
                                    }
                                }
                            }
                        }
                        IptWireMessage::Refused { asset, request, reason, signature, .. }
                            if deploy_matches_asset_id(deploy, &asset) && request == pending.request_id =>
                        {
                            let sig_ok = deploy.fields.iss.iter().any(|ik| {
                                verify_ipt_decision("refused", &asset, &request, &reason, &signature, ik)
                            });
                            if sig_ok {
                                pending.status = "refused".to_string();
                                pending.refusal_reason = Some(reason.clone());
                                pending.updated_at_ms = now_ms();
                                upsert_pending_ipt_proposal(services, summary, pending);
                                return BntRefusal::new(
                                    "ipt-refused",
                                    format!("Remote issuer refused IPT transfer ({reason})."),
                                )
                                .to_reply();
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // 2. Deliver authenticated BRC-78 `ipt` messagebox request to every remote issuer in deploy.iss.
    let mut submitted_any = false;
    if !services.is_network_disabled() {
        let root = deriver.root_key();
        for iss_ik in &deploy.fields.iss {
            if iss_ik.eq_ignore_ascii_case(&summary.identity_key) {
                continue;
            }
            let ok = services.engine.block_on(crate::messagebox::send_ipt_wire_message(
                services,
                root,
                iss_ik,
                &wire_json,
                None,
            ));
            if ok {
                submitted_any = true;
            }
        }
    }

    BridgeReply {
        status: 200,
        body: json!({
            "status": "proposal",
            "assetId": pending.asset_id,
            "requestId": pending.request_id,
            "ef": prop_ef,
            "inputs": pending.inputs,
            "amount": pending.amount.to_string(),
            "recipient": pending.recipient,
            "acceptedBy": "pending-issuer",
            "submitted": submitted_any,
        })
        .to_string(),
    }
}

/// Process an inbound BRC-253 IPT wire message on this wallet and return both the inbox outcome
/// and all outbound `(recipient_ik, IptWireMessage)` replies to deliver.
pub fn handle_inbound_ipt_wire_with_replies(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender_ik: &str,
    plaintext: &str,
) -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
    let sender = sender_ik.trim().to_ascii_lowercase();
    if !is_compressed_pubkey_hex(&sender) {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    let Some(msg) = parse_ipt_wire(plaintext) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };

    match msg {
        IptWireMessage::Request { asset, ef, recipients, funding, .. } => {
            handle_inbound_ipt_request(services, summary, deriver, &sender, &asset, &ef, &recipients, funding.as_deref())
        }
        IptWireMessage::Cancel { asset, request, .. } => {
            handle_inbound_ipt_cancel(services, summary, deriver, &sender, &asset, &request)
        }
        IptWireMessage::Accepted { asset, request, ef, .. } => {
            handle_inbound_ipt_accepted(services, summary, deriver, &sender, &asset, &request, &ef)
        }
        IptWireMessage::Cosigned { asset, request, signatures, .. } => {
            handle_inbound_ipt_cosigned(services, summary, deriver, &sender, &asset, &request, &signatures)
        }
        IptWireMessage::Refused { asset, request, reason, signature, .. } => {
            handle_inbound_ipt_refused(services, summary, &sender, &asset, &request, &reason, &signature)
        }
        IptWireMessage::Cancelled { asset, request, signature, .. } => {
            handle_inbound_ipt_cancelled(services, summary, &sender, &asset, &request, &signature)
        }
        IptWireMessage::Transfer { asset, ef, sender_identity_key, outputs, beef, deploy, .. } => {
            handle_inbound_ipt_transfer(services, summary, deriver, &sender, &asset, &ef, &sender_identity_key, &outputs, beef.as_deref(), deploy.as_deref())
        }
        IptWireMessage::Join { .. } | IptWireMessage::Terms { .. } => {
            (IptInboundOutcome::Ignored, Vec::new())
        }
    }
}

/// Inbox entrypoint called by `messagebox::poll_active_account_ipt_inbox`.
pub fn handle_inbound_ipt_wire(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender_ik: &str,
    plaintext: &str,
) -> IptInboundOutcome {
    let (outcome, replies) =
        handle_inbound_ipt_wire_with_replies(services, summary, deriver, sender_ik, plaintext);
    if !replies.is_empty() && !services.is_network_disabled() {
        let root = deriver.root_key();
        for (to_ik, wire) in replies {
            if let Ok(json_str) = serde_json::to_string(&wire) {
                let _ = services.engine.block_on(crate::messagebox::send_ipt_wire_message(
                    services,
                    root,
                    &to_ik,
                    &json_str,
                    None,
                ));
            }
        }
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
fn handle_inbound_ipt_request(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender: &str,
    asset: &str,
    ef_b64: &str,
    recipients: &[IptRecipientWire],
    funding: Option<&str>,
) -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
    let ledger = load_effective_ledger(services, summary);
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| (d.fields.mode == BntMode::Countersign || d.countersigned) && deploy_matches_asset_id(d, asset))
        .cloned()
    else {
        return (IptInboundOutcome::Ignored, Vec::new());
    };
    let is_issuer = deploy
        .fields
        .iss
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&summary.identity_key));
    if !is_issuer {
        return (IptInboundOutcome::Ignored, Vec::new());
    }
    let Ok(ef_bytes) = BASE64.decode(ef_b64) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let request_id = encode_hex(&sha256(&ef_bytes));

    let make_refusal = |reason: &str| -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
        let Ok(sig) = sign_ipt_decision(deriver, "refused", asset, &request_id, reason) else {
            return (IptInboundOutcome::Invalid, Vec::new());
        };
        (
            IptInboundOutcome::Handled,
            vec![(
                sender.to_string(),
                IptWireMessage::Refused {
                    v: 1,
                    asset: asset.to_string(),
                    request: request_id.clone(),
                    reason: reason.to_string(),
                    terms: None,
                    signature: sig,
                },
            )],
        )
    };

    // Check if beacon ended/retired/released -> refuse with `not_acceptor` (BRC-253 §7/§9).
    let (phase_opt, _, _, _, _) = compute_ipt_snapshot_status(services, summary, &deploy);
    if matches!(phase_opt.as_deref(), Some("ended" | "released")) {
        return make_refusal("not_acceptor");
    }

    // Idempotent replay if this exact request_id was already accepted/cosigned.
    let existing_store = load_ipt_acceptor_store(services, summary);
    if let Some(prev) = existing_store.decisions.get(&request_id) {
        if prev.kind == "accepted" {
            if let Some(ref signed_b64) = prev.signed_ef_b64 {
                return (
                    IptInboundOutcome::Handled,
                    vec![(
                        sender.to_string(),
                        IptWireMessage::Accepted {
                            v: 1,
                            asset: asset.to_string(),
                            request: request_id,
                            ef: signed_b64.clone(),
                            beef: None,
                        },
                    )],
                );
            }
        } else if prev.kind == "cosigned" && !prev.signatures.is_empty() {
            return (
                IptInboundOutcome::Handled,
                vec![(
                    sender.to_string(),
                    IptWireMessage::Cosigned {
                        v: 1,
                        asset: asset.to_string(),
                        request: request_id,
                        signatures: prev.signatures.clone(),
                    },
                )],
            );
        }
    }

    let Ok((mut tx, prevouts)) = parse_ef_with_prevouts(&ef_bytes) else {
        return make_refusal("invalid");
    };
    let Ok(expected_script_asset) = bnt_asset_id(&deploy.txid, deploy.vout as u8) else {
        return make_refusal("invalid");
    };
    let Ok(expected_issuers) = derived_issuer_clause_keys(&deploy.fields) else {
        return make_refusal("invalid");
    };

    // Classify asset inputs vs optional plain sender-funding inputs, verify 0xC1 holder sigs & conservation.
    let mut asset_vins: Vec<usize> = Vec::new();
    let mut asset_outpoints: Vec<String> = Vec::new();
    let mut seen_ops: HashSet<String> = HashSet::new();
    let mut saw_plain = false;
    let mut total_in_units: u128 = 0;
    let mut asset_prev_scripts: Vec<Vec<u8>> = Vec::new();

    for (vin, inp) in tx.inputs.iter().enumerate() {
        if inp.sequence != 0xffff_ffff {
            return make_refusal("invalid");
        }
        let op_norm = normalize_outpoint_key(&format!("{}.{}", inp.prev_txid, inp.prev_vout));
        if !seen_ops.insert(op_norm.clone()) {
            return make_refusal("invalid");
        }
        let (psats, ref pscript) = prevouts[vin];
        if let Some(parsed) = parse_bnt_script_output(pscript) {
            if saw_plain {
                return make_refusal("invalid");
            }
            let (mode, script_aid, amt, holder, rules) = match parsed {
                ParsedBntScript::Held { mode, asset_id, amount, holder, rules } => (mode, asset_id, amount, holder, rules),
                ParsedBntScript::Deploy { mode, supply, holder, rules, .. } => {
                    if inp.prev_txid.eq_ignore_ascii_case(&deploy.txid) && inp.prev_vout == deploy.vout {
                        (mode, expected_script_asset.clone(), supply, holder, rules)
                    } else {
                        return make_refusal("unknown_input");
                    }
                }
                ParsedBntScript::Authority { .. } => return make_refusal("invalid"),
            };
            if mode != BntMode::Countersign || script_aid != expected_script_asset || psats != 1 {
                return make_refusal("invalid");
            }
            match &rules {
                ParsedBntRules::Countersign { issuer_m, issuer_keys, .. }
                    if *issuer_m == deploy.fields.m && *issuer_keys == expected_issuers => {}
                _ => return make_refusal("invalid"),
            }
            // Verify holder signed with 0xC1 (ALL|ANYONECANPAY|FORKID).
            let mut pos = 0usize;
            let Some(hsig) = read_script_push(&inp.unlocking_script, &mut pos) else {
                return make_refusal("invalid");
            };
            if pos != inp.unlocking_script.len() || hsig.len() < 9 || hsig.last().copied() != Some(IPT_HOLDER_SIGHASH as u8) {
                return make_refusal("invalid");
            }
            let Ok(digest) = handcash_bitcoin::signer::bip143_sighash(&tx, vin, pscript, 1, IPT_HOLDER_SIGHASH) else {
                return make_refusal("invalid");
            };
            if !handcash_primitives::keys::verify_ecdsa_der(&holder, &digest, &hsig[..hsig.len() - 1]).unwrap_or(false) {
                return make_refusal("invalid");
            }
            asset_vins.push(vin);
            asset_outpoints.push(op_norm);
            asset_prev_scripts.push(pscript.clone());
            total_in_units = total_in_units.saturating_add(amt as u128);
        } else {
            saw_plain = true;
            if funding != Some("sender") {
                return make_refusal("invalid");
            }
            if !handcash_bitcoin::signer::verify_p2pkh_input(&tx, vin, pscript, psats).unwrap_or(false) {
                return make_refusal("invalid");
            }
        }
    }
    if asset_vins.is_empty() {
        return make_refusal("invalid");
    }

    // Validate every IPT output matches deploy rules, conserves units, and is declared in `recipients`.
    let mut total_out_units: u128 = 0;
    let mut ipt_out_vouts: HashSet<u32> = HashSet::new();
    let mut ipt_out_holders: std::collections::HashMap<u32, [u8; 33]> = std::collections::HashMap::new();
    for (vout, out) in tx.outputs.iter().enumerate() {
        if let Some(parsed) = parse_bnt_script_output(&out.locking_script) {
            let ParsedBntScript::Held { mode, asset_id, amount, holder, rules } = parsed else {
                return make_refusal("invalid");
            };
            if mode != BntMode::Countersign || asset_id != expected_script_asset || out.satoshis != 1 || amount == 0 {
                return make_refusal("invalid");
            }
            match &rules {
                ParsedBntRules::Countersign { issuer_m, issuer_keys, .. }
                    if *issuer_m == deploy.fields.m && *issuer_keys == expected_issuers => {}
                _ => return make_refusal("invalid"),
            }
            total_out_units = total_out_units.saturating_add(amount as u128);
            ipt_out_vouts.insert(vout as u32);
            ipt_out_holders.insert(vout as u32, holder);
        } else if funding != Some("sender") {
            return make_refusal("invalid");
        }
    }
    if total_out_units != total_in_units || ipt_out_vouts.is_empty() {
        return make_refusal("invalid");
    }
    // Verify recipient metadata covers every IPT output with no duplicates.
    let mut seen_rec_vouts: HashSet<u32> = HashSet::new();
    for r in recipients {
        if !seen_rec_vouts.insert(r.vout) || !ipt_out_vouts.contains(&r.vout) {
            return make_refusal("recipient");
        }
        // If acceptor itself is the recipient, cryptographically verify BRC-42 holder key linkage.
        if r.identity_key.eq_ignore_ascii_case(&summary.identity_key) {
            let cp = if sender.eq_ignore_ascii_case(&summary.identity_key) {
                Counterparty::SelfParty
            } else {
                Counterparty::parse(Some(sender), true)
            };
            let key_id = format!("{} {}", r.derivation_prefix, r.derivation_suffix);
            let derived = deriver.derive_public_key((2, "ipt holder"), &key_id, cp, true);
            if derived.ok().as_ref() != ipt_out_holders.get(&r.vout) {
                return make_refusal("recipient");
            }
        }
    }
    if seen_rec_vouts.len() != ipt_out_vouts.len() {
        return make_refusal("recipient");
    }

    // Atomically reserve every asset input outpoint in durable `IptAcceptorStore` (accept-once!).
    let reserve_res: Result<Result<(), &'static str>, String> = update_ipt_acceptor_store(services, summary, |store| {
        for op in &asset_outpoints {
            if let Some(existing) = store.reservations.get(op) {
                if existing.request_id != request_id {
                    return Ok(Err("spent"));
                }
                if existing.state == "reserved" {
                    return Ok(Err("held"));
                }
            }
        }
        let now = now_ms();
        for op in &asset_outpoints {
            store.reservations.insert(
                op.clone(),
                IptInputReservation {
                    request_id: request_id.clone(),
                    asset_id: deploy.asset_id.clone(),
                    sender: sender.to_string(),
                    state: "reserved".to_string(),
                    reserved_at_ms: now,
                },
            );
        }
        Ok(Ok(()))
    });
    match reserve_res {
        Ok(Ok(())) => {}
        Ok(Err("held")) => return (IptInboundOutcome::Held, Vec::new()),
        Ok(Err(reason)) => return make_refusal(reason),
        Err(_) => return (IptInboundOutcome::Held, Vec::new()),
    }

    let is_multisig = deploy.fields.iss.len() > 1 || deploy.fields.m > 1;
    if is_multisig {
        if funding != Some("sender") {
            // Shared-issuer cosigning requires sender-funded complete inputs/outputs so 0x41 sigs remain valid.
            let _ = update_ipt_acceptor_store(services, summary, |store| {
                for op in &asset_outpoints {
                    if store.reservations.get(op).is_some_and(|r| r.request_id == request_id) {
                        store.reservations.remove(op);
                    }
                }
                Ok(())
            });
            return make_refusal("fee");
        }
        let Ok(sigs) = produce_ipt_cosignatures(&ef_bytes, deriver, asset_vins.len()) else {
            return (IptInboundOutcome::Held, Vec::new());
        };
        let _ = update_ipt_acceptor_store(services, summary, |store| {
            for op in &asset_outpoints {
                if let Some(r) = store.reservations.get_mut(op) {
                    r.state = "signed".to_string();
                }
            }
            store.decisions.insert(
                request_id.clone(),
                IptAcceptorDecisionRecord {
                    request_id: request_id.clone(),
                    asset_id: deploy.asset_id.clone(),
                    sender: sender.to_string(),
                    kind: "cosigned".to_string(),
                    signed_ef_b64: None,
                    signatures: sigs.clone(),
                    reason: None,
                    txid: None,
                    updated_at_ms: now_ms(),
                },
            );
            Ok(())
        });
        return (
            IptInboundOutcome::Handled,
            vec![(
                sender.to_string(),
                IptWireMessage::Cosigned {
                    v: 1,
                    asset: asset.to_string(),
                    request: request_id,
                    signatures: sigs,
                },
            )],
        );
    }

    // Singleton issuer acceptance: append P2PKH fee input (NO change output so 0xC1 holder sigs remain valid)
    // unless sender-funded, then sign every asset input with derived `ipt issuer` key (0x41).
    let mut signed_prevouts = prevouts.clone();
    let mut spent_fee_utxo: Option<handcash_storage::UtxoRecord> = None;
    if funding != Some("sender") {
        let total_out_sats: u64 = tx.outputs.iter().map(|o| o.satoshis).sum();
        let total_in_sats: u64 = asset_vins.len() as u64;
        let deficit = total_out_sats.saturating_sub(total_in_sats);
        let min_fee = 50u64;
        let Ok((fund_u, fund_script, fund_priv)) =
            pick_default_p2pkh_funding_utxo(services, summary, deriver, deficit + min_fee, &seen_ops)
        else {
            // Keep held per BRC-253 §6 when funding fails after reservation so retry/recovery can succeed.
            return (IptInboundOutcome::Held, Vec::new());
        };
        tx.inputs.push(handcash_bitcoin::tx::TxInput {
            prev_txid: fund_u.txid.trim().to_ascii_lowercase(),
            prev_vout: fund_u.vout,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        });
        signed_prevouts.push((fund_u.satoshis, fund_script.clone()));
        let fee_vin = tx.inputs.len() - 1;
        if handcash_bitcoin::signer::sign_p2pkh_input(
            &mut tx,
            fee_vin,
            &fund_priv,
            &fund_script,
            fund_u.satoshis,
            handcash_bitcoin::signer::SIGHASH_ALL_FORKID,
        )
        .is_err()
        {
            return (IptInboundOutcome::Held, Vec::new());
        }
        spent_fee_utxo = Some(fund_u);
    }

    let Ok(issuer_priv) = bnt_issuer_private_key(deriver, BntMode::Countersign) else {
        return (IptInboundOutcome::Held, Vec::new());
    };
    for &vin in &asset_vins {
        let mut pos = 0usize;
        let Some(holder_sig) = read_script_push(&tx.inputs[vin].unlocking_script, &mut pos).map(|b| b.to_vec()) else {
            return (IptInboundOutcome::Held, Vec::new());
        };
        let Ok(digest) = handcash_bitcoin::signer::bip143_sighash(
            &tx,
            vin,
            &signed_prevouts[vin].1,
            1,
            handcash_bitcoin::signer::SIGHASH_ALL_FORKID,
        ) else {
            return (IptInboundOutcome::Held, Vec::new());
        };
        let Ok(mut isig) = handcash_primitives::keys::sign_ecdsa_der(&issuer_priv, &digest) else {
            return (IptInboundOutcome::Held, Vec::new());
        };
        isig.push(handcash_bitcoin::signer::SIGHASH_ALL_FORKID as u8);
        let mut unlock = Vec::with_capacity(isig.len() + holder_sig.len() + 6);
        push_data(&mut unlock, &isig);
        unlock.push(OP_1);
        push_data(&mut unlock, &holder_sig);
        tx.inputs[vin].unlocking_script = unlock;
    }
    let prev_refs: Vec<(u64, &[u8])> = signed_prevouts.iter().map(|(s, sc)| (*s, sc.as_slice())).collect();
    let Ok(signed_ef_bytes) = tx.to_ef_bytes(&prev_refs) else {
        return (IptInboundOutcome::Held, Vec::new());
    };
    let asset_prev_refs: Vec<&[u8]> = asset_prev_scripts.iter().map(|v| v.as_slice()).collect();
    if validate_ipt_acceptance_ef(&ef_bytes, &signed_ef_bytes, &deploy, &asset_prev_refs).is_err() {
        return (IptInboundOutcome::Held, Vec::new());
    }
    let signed_txid = tx.txid_hex().unwrap_or_default();
    let signed_ef_b64 = BASE64.encode(&signed_ef_bytes);

    // Mark acceptor fee UTXO spent in SQLite and record durable signed decision.
    if let Some(mut fu) = spent_fee_utxo {
        fu.state = handcash_storage::UtxoState::Spent;
        fu.spent_by_txid = Some(signed_txid.clone());
        let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            fu,
            None,
        ));
    }
    let _ = update_ipt_acceptor_store(services, summary, |store| {
        for op in &asset_outpoints {
            if let Some(r) = store.reservations.get_mut(op) {
                r.state = "signed".to_string();
            }
        }
        store.decisions.insert(
            request_id.clone(),
            IptAcceptorDecisionRecord {
                request_id: request_id.clone(),
                asset_id: deploy.asset_id.clone(),
                sender: sender.to_string(),
                kind: "accepted".to_string(),
                signed_ef_b64: Some(signed_ef_b64.clone()),
                signatures: Vec::new(),
                reason: None,
                txid: Some(signed_txid.clone()),
                updated_at_ms: now_ms(),
            },
        );
        Ok(())
    });

    // Best-effort broadcast on acceptor side when online.
    if !services.is_network_disabled() {
        if let Ok(raw_tx) = tx.to_bytes() {
            let mut b = handcash_bitcoin::beef::Beef::default();
            let _ = b.merge_raw_tx(&raw_tx);
            if let Ok(atomic) = b.to_atomic_bytes(&signed_txid) {
                let _ = services.engine.block_on(services.engine.broadcast_beef_bytes(
                    &summary.account_id,
                    summary.generation,
                    &atomic,
                ));
            }
        }
    }

    // Reply with `Accepted` to sender and deliver `Transfer` to each recipient (BRC-253 §10).
    let mut replies = vec![(
        sender.to_string(),
        IptWireMessage::Accepted {
            v: 1,
            asset: asset.to_string(),
            request: request_id,
            ef: signed_ef_b64.clone(),
            beef: None,
        },
    )];
    let mut by_recipient: std::collections::BTreeMap<String, Vec<IptDeliveryOutputWire>> =
        std::collections::BTreeMap::new();
    for r in recipients {
        by_recipient
            .entry(r.identity_key.to_ascii_lowercase())
            .or_default()
            .push(IptDeliveryOutputWire {
                vout: r.vout,
                derivation_prefix: r.derivation_prefix.clone(),
                derivation_suffix: r.derivation_suffix.clone(),
            });
    }
    let deploy_coord = format!("{}_{}", deploy.txid, deploy.vout);
    for (rec_ik, outs) in by_recipient {
        if rec_ik == sender {
            continue;
        }
        replies.push((
            rec_ik,
            IptWireMessage::Transfer {
                v: 1,
                asset: asset.to_string(),
                ef: signed_ef_b64.clone(),
                sender_identity_key: sender.to_string(),
                outputs: outs,
                beef: None,
                deploy: Some(deploy_coord.clone()),
            },
        ));
    }
    (IptInboundOutcome::Handled, replies)
}

fn handle_inbound_ipt_cancel(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender: &str,
    asset: &str,
    request: &str,
) -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
    let ledger = load_effective_ledger(services, summary);
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| (d.fields.mode == BntMode::Countersign || d.countersigned) && deploy_matches_asset_id(d, asset))
    else {
        return (IptInboundOutcome::Ignored, Vec::new());
    };
    if !deploy.fields.iss.iter().any(|k| k.eq_ignore_ascii_case(&summary.identity_key)) {
        return (IptInboundOutcome::Ignored, Vec::new());
    }
    let store = load_ipt_acceptor_store(services, summary);
    if let Some(prev) = store.decisions.get(request) {
        if prev.kind == "accepted" {
            if let Some(ref ef_b64) = prev.signed_ef_b64 {
                return (
                    IptInboundOutcome::Handled,
                    vec![(
                        sender.to_string(),
                        IptWireMessage::Accepted {
                            v: 1,
                            asset: asset.to_string(),
                            request: request.to_string(),
                            ef: ef_b64.clone(),
                            beef: None,
                        },
                    )],
                );
            }
        } else if prev.kind == "cosigned" && !prev.signatures.is_empty() {
            return (
                IptInboundOutcome::Handled,
                vec![(
                    sender.to_string(),
                    IptWireMessage::Cosigned {
                        v: 1,
                        asset: asset.to_string(),
                        request: request.to_string(),
                        signatures: prev.signatures.clone(),
                    },
                )],
            );
        }
    }
    if store.reservations.values().any(|r| r.request_id == request && r.state == "reserved") {
        // BRC-253 §6: never cancel while inputs are reserved/in flight.
        return (IptInboundOutcome::Held, Vec::new());
    }
    let Ok(sig) = sign_ipt_decision(deriver, "cancelled", asset, request, "") else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let _ = update_ipt_acceptor_store(services, summary, |st| {
        st.decisions.insert(
            request.to_string(),
            IptAcceptorDecisionRecord {
                request_id: request.to_string(),
                asset_id: deploy.asset_id.clone(),
                sender: sender.to_string(),
                kind: "cancelled".to_string(),
                signed_ef_b64: None,
                signatures: Vec::new(),
                reason: None,
                txid: None,
                updated_at_ms: now_ms(),
            },
        );
        Ok(())
    });
    (
        IptInboundOutcome::Handled,
        vec![(
            sender.to_string(),
            IptWireMessage::Cancelled {
                v: 1,
                asset: asset.to_string(),
                request: request.to_string(),
                signature: sig,
            },
        )],
    )
}

fn handle_inbound_ipt_accepted(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    _sender: &str,
    asset: &str,
    request: &str,
    signed_ef_b64: &str,
) -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
    let proposals = load_pending_ipt_proposals(services, summary);
    let Some(mut pending) = proposals.into_iter().find(|p| p.request_id == request) else {
        return (IptInboundOutcome::Ignored, Vec::new());
    };
    if pending.status == "accepted" {
        return (IptInboundOutcome::Handled, Vec::new());
    }
    let ledger = load_effective_ledger(services, summary);
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &pending.asset_id) && deploy_matches_asset_id(d, asset))
        .cloned()
    else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let Ok(prop_ef) = BASE64.decode(&pending.proposal_ef_b64) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let Ok(signed_ef) = BASE64.decode(signed_ef_b64) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let prev_owned: Vec<Vec<u8>> = pending
        .expected_prev_scripts_hex
        .iter()
        .map(|h| decode_hex(h).unwrap_or_default())
        .collect();
    let prev_refs: Vec<&[u8]> = prev_owned.iter().map(|v| v.as_slice()).collect();
    let Ok((_, signed_tx, _)) = validate_ipt_acceptance_ef(&prop_ef, &signed_ef, &deploy, &prev_refs) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    match finalize_accepted_ipt_proposal(services, summary, deriver, &deploy, &mut pending, &signed_tx, None) {
        Ok(_) => (IptInboundOutcome::Handled, Vec::new()),
        Err(_) => (IptInboundOutcome::Held, Vec::new()),
    }
}

fn handle_inbound_ipt_cosigned(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender: &str,
    asset: &str,
    request: &str,
    signatures: &[String],
) -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
    let proposals = load_pending_ipt_proposals(services, summary);
    let Some(mut pending) = proposals.into_iter().find(|p| p.request_id == request) else {
        return (IptInboundOutcome::Ignored, Vec::new());
    };
    if pending.status == "accepted" {
        return (IptInboundOutcome::Handled, Vec::new());
    }
    let ledger = load_effective_ledger(services, summary);
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &pending.asset_id) && deploy_matches_asset_id(d, asset))
        .cloned()
    else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    if !deploy.fields.iss.iter().any(|k| k.eq_ignore_ascii_case(sender)) {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    let Ok(prop_ef) = BASE64.decode(&pending.proposal_ef_b64) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let prev_owned: Vec<Vec<u8>> = pending
        .expected_prev_scripts_hex
        .iter()
        .map(|h| decode_hex(h).unwrap_or_default())
        .collect();
    let prev_refs: Vec<&[u8]> = prev_owned.iter().map(|v| v.as_slice()).collect();
    if verify_ipt_cosignatures(&prop_ef, &prev_refs, sender, signatures).is_err() {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    pending.cosignatures.insert(sender.to_string(), signatures.to_vec());
    pending.updated_at_ms = now_ms();
    if pending.cosignatures.len() < deploy.fields.m as usize {
        upsert_pending_ipt_proposal(services, summary, pending);
        return (IptInboundOutcome::Handled, Vec::new());
    }
    let Ok((signed_tx, _signed_ef)) =
        assemble_ipt_multisig_tx(&prop_ef, &deploy, &prev_refs, &pending.cosignatures)
    else {
        upsert_pending_ipt_proposal(services, summary, pending);
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    match finalize_accepted_ipt_proposal(services, summary, deriver, &deploy, &mut pending, &signed_tx, None) {
        Ok(_) => (IptInboundOutcome::Handled, Vec::new()),
        Err(_) => (IptInboundOutcome::Held, Vec::new()),
    }
}

fn handle_inbound_ipt_refused(
    services: &AppServices,
    summary: &SessionSummary,
    sender: &str,
    asset: &str,
    request: &str,
    reason: &str,
    signature: &str,
) -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
    let proposals = load_pending_ipt_proposals(services, summary);
    let Some(mut pending) = proposals.into_iter().find(|p| p.request_id == request) else {
        return (IptInboundOutcome::Ignored, Vec::new());
    };
    if !pending.issuer_keys.iter().any(|k| k.eq_ignore_ascii_case(sender)) {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    if !verify_ipt_decision("refused", asset, request, reason, signature, sender) {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    if pending.status == "pending" {
        pending.status = "refused".to_string();
        pending.refusal_reason = Some(reason.to_string());
        pending.updated_at_ms = now_ms();
        upsert_pending_ipt_proposal(services, summary, pending);
    }
    (IptInboundOutcome::Handled, Vec::new())
}

fn handle_inbound_ipt_cancelled(
    services: &AppServices,
    summary: &SessionSummary,
    sender: &str,
    asset: &str,
    request: &str,
    signature: &str,
) -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
    let proposals = load_pending_ipt_proposals(services, summary);
    let Some(mut pending) = proposals.into_iter().find(|p| p.request_id == request) else {
        return (IptInboundOutcome::Ignored, Vec::new());
    };
    if !pending.issuer_keys.iter().any(|k| k.eq_ignore_ascii_case(sender)) {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    if !verify_ipt_decision("cancelled", asset, request, "", signature, sender) {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    if pending.status == "pending" {
        pending.status = "cancelled".to_string();
        pending.updated_at_ms = now_ms();
        upsert_pending_ipt_proposal(services, summary, pending);
    }
    (IptInboundOutcome::Handled, Vec::new())
}

#[allow(clippy::too_many_arguments)]
fn handle_inbound_ipt_transfer(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender: &str,
    asset: &str,
    ef_b64: &str,
    sender_identity_key: &str,
    outputs: &[IptDeliveryOutputWire],
    beef_b64: Option<&str>,
    deploy_coord: Option<&str>,
) -> (IptInboundOutcome, Vec<(String, IptWireMessage)>) {
    // When BEEF SPV proof is attached, delegate to full SPV + ancestry walk ingest.
    if let (Some(beef), Some(dep)) = (beef_b64, deploy_coord) {
        let wire = json!({
            "v": 1,
            "t": "transfer",
            "asset": asset,
            "deploy": dep,
            "senderIdentityKey": sender_identity_key,
            "outputs": outputs,
            "beef": beef,
        });
        return match ingest_inbound_bnt_transfer_wire(services, summary, deriver, sender_identity_key, &wire.to_string()) {
            Ok(_) => (IptInboundOutcome::Handled, Vec::new()),
            Err(e) if e.starts_with("RETRY:") => (IptInboundOutcome::Held, Vec::new()),
            Err(_) => (IptInboundOutcome::Invalid, Vec::new()),
        };
    }
    // Otherwise, accept issuer-delivered EF transfer only for a known deploy whose issuer signature(s)
    // and conservation verify cryptographically on every input (BRC-253 §10).
    let ledger = load_effective_ledger(services, summary);
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| (d.fields.mode == BntMode::Countersign || d.countersigned) && deploy_matches_asset_id(d, asset))
        .cloned()
    else {
        return (IptInboundOutcome::Ignored, Vec::new());
    };
    let Ok(ef_bytes) = BASE64.decode(ef_b64) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let Ok((tx, prevouts)) = parse_ef_with_prevouts(&ef_bytes) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let Ok(expected_script_asset) = bnt_asset_id(&deploy.txid, deploy.vout as u8) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let Ok(expected_issuers) = derived_issuer_clause_keys(&deploy.fields) else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    // Verify all asset inputs carry valid issuer+holder signatures and conserve units.
    let mut in_units: u128 = 0;
    for (vin, (psats, pscript)) in prevouts.iter().enumerate() {
        if let Some(parsed) = parse_bnt_script_output(pscript) {
            let (amt, holder, rules) = match parsed {
                ParsedBntScript::Held { mode, asset_id, amount, holder, rules }
                    if mode == BntMode::Countersign && asset_id == expected_script_asset => (amount, holder, rules),
                ParsedBntScript::Deploy { mode, supply, holder, rules, .. }
                    if mode == BntMode::Countersign => (supply, holder, rules),
                _ => return (IptInboundOutcome::Invalid, Vec::new()),
            };
            match &rules {
                ParsedBntRules::Countersign { issuer_m, issuer_keys, .. }
                    if *issuer_m == deploy.fields.m && *issuer_keys == expected_issuers => {}
                _ => return (IptInboundOutcome::Invalid, Vec::new()),
            }
            if *psats < 1 || verify_bnt_input_sig(&tx, vin, pscript, *psats, &holder, &rules).is_err() {
                return (IptInboundOutcome::Invalid, Vec::new());
            }
            in_units = in_units.saturating_add(amt as u128);
        }
    }
    let mut out_units: u128 = 0;
    for out in &tx.outputs {
        if let Some(ParsedBntScript::Held { mode, asset_id, amount, rules, .. }) = parse_bnt_script_output(&out.locking_script) {
            if mode != BntMode::Countersign || asset_id != expected_script_asset || out.satoshis < 1 {
                return (IptInboundOutcome::Invalid, Vec::new());
            }
            match &rules {
                ParsedBntRules::Countersign { issuer_m, issuer_keys, .. }
                    if *issuer_m == deploy.fields.m && *issuer_keys == expected_issuers => {}
                _ => return (IptInboundOutcome::Invalid, Vec::new()),
            }
            out_units = out_units.saturating_add(amount as u128);
        }
    }
    if in_units == 0 || in_units != out_units {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    let from = sender_identity_key.trim().to_ascii_lowercase();
    let is_self_sender = from.eq_ignore_ascii_case(&summary.identity_key);
    let cp = if is_self_sender {
        Counterparty::SelfParty
    } else {
        Counterparty::parse(Some(from.as_str()), true)
    };
    let Ok(txid) = tx.txid_hex() else {
        return (IptInboundOutcome::Invalid, Vec::new());
    };
    let basket = bnt_basket(deploy.fields.kind, BntMode::Countersign);
    let mut new_rows: Vec<(String, StoredBntRow, Vec<u8>)> = Vec::new();
    let mut seen_vouts = HashSet::new();
    for spec in outputs {
        if !seen_vouts.insert(spec.vout) {
            return (IptInboundOutcome::Invalid, Vec::new());
        }
        let Some(tx_out) = tx.outputs.get(spec.vout as usize) else {
            return (IptInboundOutcome::Invalid, Vec::new());
        };
        let Some(ParsedBntScript::Held { amount, holder, .. }) = parse_bnt_script_output(&tx_out.locking_script) else {
            return (IptInboundOutcome::Invalid, Vec::new());
        };
        let key_id = format!("{} {}", spec.derivation_prefix, spec.derivation_suffix);
        let Ok(expected_holder) = deriver.derive_public_key((2, "ipt holder"), &key_id, cp.clone(), true) else {
            return (IptInboundOutcome::Invalid, Vec::new());
        };
        if expected_holder != holder {
            return (IptInboundOutcome::Invalid, Vec::new());
        }
        let outpoint = format!("{txid}.{}", spec.vout);
        let norm = normalize_outpoint_key(&outpoint);
        new_rows.push((
            norm,
            StoredBntRow {
                outpoint,
                txid: txid.clone(),
                vout: spec.vout,
                satoshis: tx_out.satoshis,
                asset_id: deploy.asset_id.clone(),
                basket: basket.to_string(),
                form: "held".to_string(),
                amount,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&tx_out.locking_script),
                derivation_prefix: spec.derivation_prefix.clone(),
                derivation_suffix: spec.derivation_suffix.clone(),
                spent: false,
            },
            tx_out.locking_script.clone(),
        ));
    }
    // Verify sender is either an issuer of the asset or the transfer sender.
    let sender_authorized = sender.eq_ignore_ascii_case(&from)
        || deploy.fields.iss.iter().any(|k| k.eq_ignore_ascii_case(sender));
    if !sender_authorized {
        return (IptInboundOutcome::Invalid, Vec::new());
    }
    for (_, row, script_bytes) in &new_rows {
        let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: row.outpoint.clone(),
                txid: row.txid.clone(),
                vout: row.vout,
                satoshis: row.satoshis,
                basket: basket.to_string(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    Some(&deploy.asset_id),
                    &deploy.fields,
                    "held",
                    row.amount,
                    &row.derivation_prefix,
                    &row.derivation_suffix,
                    &from,
                    "IPT units",
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(script_bytes.clone()),
        ));
    }
    let _ = update_ledger(services, summary, |led| {
        if !led.deploys.iter().any(|d| deploy_matches_asset_id(d, &deploy.asset_id)) {
            led.deploys.push(deploy.clone());
        }
        for (norm, row, _) in new_rows {
            if !led.rows.iter().any(|r| normalize_outpoint_key(&r.outpoint) == norm) {
                led.rows.push(row);
                if !is_self_sender {
                    led.row_senders.insert(norm, from.clone());
                }
            }
        }
        Ok(())
    });
    services.bump_patch();
    (IptInboundOutcome::Handled, Vec::new())
}

// ── Beacon Liveness Renewal, Custodian Release Spend, and Released-Asset Claim Handlers ──

pub fn preflight_renew_ipt_beacon(
    services: &AppServices,
    summary: &SessionSummary,
    body: &Value,
) -> Result<String, BntRefusal> {
    preflight_retire_countersigned(services, summary, body)
}

/// BRC-253 §9: renew a live IPT singleton beacon by spending the current `iptbeacon` UTXO via
/// `OP_1` (issuer branch) to a fresh 1-satoshi beacon output at `vout = 0`.
pub fn renew_ipt_beacon(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let asset_id = match preflight_renew_ipt_beacon(services, summary, body) {
        Ok(id) => id,
        Err(refusal) => return refusal.to_reply(),
    };
    let ledger_snap = load_effective_ledger(services, summary);
    let Some(deploy) = ledger_snap
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
        .cloned()
    else {
        return BntRefusal::new("not-held", "This wallet does not know that IPT asset.").to_reply();
    };
    let existing_beacon = load_ipt_beacon_for_deploy(services, summary, &deploy);
    if existing_beacon.as_ref().is_some_and(|b| b.retired || b.released)
        || deploy.phase.as_deref() == Some("released")
    {
        return BntRefusal::new("beacon-ended", "Cannot renew a retired or released IPT beacon.").to_reply();
    }
    let genesis_beacon = deploy
        .fields
        .bcn
        .clone()
        .unwrap_or_else(|| format!("{}_{}", deploy.txid, deploy.vout));
    let tip_beacon = existing_beacon
        .as_ref()
        .map(|b| b.tip_outpoint.clone())
        .unwrap_or_else(|| genesis_beacon.clone());
    let beacon_script = match bnt_beacon_lock(&deploy.fields) {
        Ok(s) => s,
        Err(refusal) => return refusal.to_reply(),
    };
    let norm_tip = tip_beacon.trim().to_ascii_lowercase().replace('_', ".");
    let list = services
        .engine
        .block_on(services.engine.list_utxos_by_basket(
            &summary.account_id,
            summary.generation,
            IPT_BEACON_BASKET.to_string(),
        ))
        .unwrap_or_default();
    let Some((b_txid, b_vout, b_sats)) = list
        .iter()
        .find(|(u, script_opt)| {
            matches!(
                u.state,
                handcash_storage::UtxoState::Spendable | handcash_storage::UtxoState::UnconfirmedChange
            ) && (normalize_outpoint_key(&u.outpoint) == norm_tip
                || script_opt.as_deref() == Some(beacon_script.as_slice()))
        })
        .map(|(u, _)| (u.txid.clone(), u.vout, u.satoshis.max(1)))
    else {
        return BntRefusal::new("not-held", "Live IPT beacon UTXO not found in wallet storage; cannot renew.").to_reply();
    };
    let ipt_issuer_priv = match bnt_issuer_private_key(deriver, BntMode::Countersign) {
        Ok(k) => k,
        Err(refusal) => return refusal.to_reply(),
    };
    let beacon_auth = if deploy.fields.iss.len() > 1 || deploy.fields.m > 1 {
        let mut keys = vec![ipt_issuer_priv];
        if let Some(arr) = body.get("extraIssuerKeys").and_then(Value::as_array) {
            for v in arr {
                if let Some(h) = v.as_str() {
                    if let Ok(sk) = handcash_primitives::keys::SecretKeyBytes::from_hex(h.trim()) {
                        keys.push(sk);
                    }
                }
            }
        }
        if keys.len() < deploy.fields.m as usize {
            return BntRefusal::new("not-issuer", "Shared-issuer beacon renewal requires m issuer signing keys.").to_reply();
        }
        handcash_engine::CustomInputAuth::IptBeaconMultisig(keys)
    } else {
        handcash_engine::CustomInputAuth::IptBeaconIssuer(ipt_issuer_priv)
    };
    let outputs = vec![handcash_engine::SendOutputSpec {
        locking_script: beacon_script.clone(),
        satoshis: 1,
    }];
    let new_outputs = vec![handcash_storage::NewOutputSpec {
        vout: 0,
        satoshis: 1,
        basket: IPT_BEACON_BASKET.to_string(),
        is_change: false,
        derivation_json: Some(json!({ "type": "ipt-beacon-renewed", "assetId": asset_id, "genesis": genesis_beacon }).to_string()),
        script_bytes: Some(beacon_script.clone()),
    }];
    let sent = match services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs: vec![handcash_engine::CustomTxInput {
                        txid: b_txid.clone(),
                        vout: b_vout,
                        satoshis: b_sats,
                        auth: beacon_auth,
                        source_beef: None,
                    }],
                    outputs,
                    new_outputs,
                    description: format!("Renew IPT beacon {asset_id}"),
                    tx_type: "renew-ipt-beacon".to_string(),
                    app_origin: origin.clone(),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    }) {
        Ok(res) => res,
        Err(e) => {
            return BridgeReply {
                status: 400,
                body: json!({ "status": "error", "code": "ACTION_FAILED", "description": e }).to_string(),
            };
        }
    };
    let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
        &summary.account_id,
        summary.generation,
        handcash_storage::UtxoRecord {
            outpoint: format!("{b_txid}.{b_vout}"),
            txid: b_txid,
            vout: b_vout,
            satoshis: b_sats,
            basket: IPT_BEACON_BASKET.to_string(),
            state: handcash_storage::UtxoState::Spent,
            is_change: false,
            derivation_json: None,
            script_blob_hash: None,
            spent_by_txid: Some(sent.txid.clone()),
        },
        None,
    ));
    let new_tip = format!("{}_0", sent.txid);
    upsert_ipt_beacon(
        services,
        summary,
        StoredIptBeacon {
            genesis: genesis_beacon,
            asset_id: asset_id.clone(),
            sil: deploy.fields.sil.unwrap_or(BNT_MIN_SILENCE_SECONDS),
            tip_outpoint: new_tip.clone(),
            tip_time_sec: (now_ms().max(0) as u64) / 1000,
            retired: false,
            released: false,
            release_secret_hex: None,
            release_keys_priv_hex: Vec::new(),
            updated_at_ms: now_ms(),
        },
    );
    services.record_app_activity(
        summary,
        json!({
            "id": format!("ipt-beacon-renew:{}", sent.txid),
            "kind": "event",
            "method": "renewCountersignedBeacon",
            "origin": origin.unwrap_or_else(|| "handcash".to_string()),
            "txid": sent.txid,
            "sats": 0,
            "status": "complete",
            "note": format!("Renewed IPT beacon {asset_id}"),
            "at": now_ms(),
        }),
    );
    services.bump_patch();
    BridgeReply {
        status: 200,
        body: json!({
            "assetId": asset_id,
            "txid": sent.txid,
            "beaconTip": new_tip,
            "phase": "live",
        })
        .to_string(),
    }
}

/// BRC-253 §9: spend a singleton beacon via its `OP_0` release clause (hash preimage or k-of-n
/// custodian release keys + `OP_RETURN "ipt release"` disclosure), writing NO next beacon.
pub fn release_ipt_beacon(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase().replace('.', "_"))
        .unwrap_or_default();
    if !is_countersigned_asset_id(&asset_id) {
        return BntRefusal::new("bad-asset-args", "assetId is an IPT asset id.").to_reply();
    }
    let ledger_snap = load_effective_ledger(services, summary);
    let Some(deploy) = ledger_snap
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
        .cloned()
    else {
        return BntRefusal::new("not-held", "This wallet does not know that IPT asset.").to_reply();
    };
    let genesis_beacon = deploy
        .fields
        .bcn
        .clone()
        .unwrap_or_else(|| format!("{}_{}", deploy.txid, deploy.vout));
    let existing_beacon = load_ipt_beacon_for_deploy(services, summary, &deploy);
    let tip_beacon = existing_beacon
        .as_ref()
        .map(|b| b.tip_outpoint.clone())
        .unwrap_or_else(|| genesis_beacon.clone());
    let beacon_script = match bnt_beacon_lock(&deploy.fields) {
        Ok(s) => s,
        Err(refusal) => return refusal.to_reply(),
    };
    let norm_tip = tip_beacon.trim().to_ascii_lowercase().replace('_', ".");
    let list = services
        .engine
        .block_on(services.engine.list_utxos_by_basket(
            &summary.account_id,
            summary.generation,
            IPT_BEACON_BASKET.to_string(),
        ))
        .unwrap_or_default();
    let Some((b_txid, b_vout, b_sats)) = list
        .iter()
        .find(|(u, script_opt)| {
            matches!(
                u.state,
                handcash_storage::UtxoState::Spendable | handcash_storage::UtxoState::UnconfirmedChange
            ) && (normalize_outpoint_key(&u.outpoint) == norm_tip
                || script_opt.as_deref() == Some(beacon_script.as_slice()))
        })
        .map(|(u, _)| (u.txid.clone(), u.vout, u.satoshis.max(1)))
    else {
        return BntRefusal::new("not-held", "Live IPT beacon UTXO not found; cannot spend release branch.").to_reply();
    };
    let spent_beacon_op = format!("{b_txid}_{b_vout}");
    let (beacon_auth, outputs, stored_secret, stored_keys_hex) = if let Some(ref rel_hex) = deploy.fields.rel {
        let secret_hex = body
            .get("releaseSecret")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let secret = match decode_hex(secret_hex) {
            Ok(s) if s.len() == 32 => s,
            _ => return BntRefusal::new("bad-asset-args", "Hash release requires a 32-byte releaseSecret hex.").to_reply(),
        };
        let expected = decode_hex(rel_hex).unwrap_or_default();
        if hash160(&secret).as_slice() != expected.as_slice() {
            return BntRefusal::new("bad-asset-args", "releaseSecret hash160 does not match deploy.rel.").to_reply();
        }
        let op_ret = match ipt_release_op_return(&spent_beacon_op, &[]) {
            Ok(s) => s,
            Err(r) => return r.to_reply(),
        };
        (
            handcash_engine::CustomInputAuth::IptBeaconReleaseSecret(secret.clone()),
            vec![handcash_engine::SendOutputSpec { locking_script: op_ret, satoshis: 0 }],
            Some(encode_hex(&secret)),
            Vec::new(),
        )
    } else {
        let raw_keys: Vec<handcash_primitives::keys::SecretKeyBytes> = body
            .get("releaseKeys")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|h| handcash_primitives::keys::SecretKeyBytes::from_hex(h.trim()).ok())
                    .collect()
            })
            .unwrap_or_default();
        let ordered = match order_release_keys_for_deploy(&deploy.fields, &raw_keys) {
            Ok(k) => k,
            Err(r) => return r.to_reply(),
        };
        let key_arrays: Vec<[u8; 32]> = ordered.iter().map(|sk| *sk.as_bytes()).collect();
        let key_refs: Vec<&[u8; 32]> = key_arrays.iter().collect();
        let op_ret = match ipt_release_op_return(&spent_beacon_op, &key_refs) {
            Ok(s) => s,
            Err(r) => return r.to_reply(),
        };
        let keys_hex: Vec<String> = key_arrays.iter().map(|a| encode_hex(a)).collect();
        (
            handcash_engine::CustomInputAuth::IptBeaconReleaseKeys(ordered),
            vec![handcash_engine::SendOutputSpec { locking_script: op_ret, satoshis: 0 }],
            None,
            keys_hex,
        )
    };

    let sent = match services.engine.runtime_handle().block_on(async {
        crate::native_services::ensure_holding_fresh(services).await?;
        services
            .engine
            .execute_custom_inputs_tx(
                handcash_engine::ExecuteCustomInputsTxRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    custom_inputs: vec![handcash_engine::CustomTxInput {
                        txid: b_txid.clone(),
                        vout: b_vout,
                        satoshis: b_sats,
                        auth: beacon_auth,
                        source_beef: None,
                    }],
                    outputs,
                    new_outputs: Vec::new(),
                    description: format!("Release IPT beacon {asset_id}"),
                    tx_type: "release-ipt-beacon".to_string(),
                    app_origin: origin.clone(),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    net_satoshis_override: None,
                },
                deriver,
            )
            .await
            .map_err(|e| e.to_string())
    }) {
        Ok(res) => res,
        Err(e) => {
            return BridgeReply {
                status: 400,
                body: json!({ "status": "error", "code": "ACTION_FAILED", "description": e }).to_string(),
            };
        }
    };
    let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
        &summary.account_id,
        summary.generation,
        handcash_storage::UtxoRecord {
            outpoint: format!("{b_txid}.{b_vout}"),
            txid: b_txid,
            vout: b_vout,
            satoshis: b_sats,
            basket: IPT_BEACON_BASKET.to_string(),
            state: handcash_storage::UtxoState::Spent,
            is_change: false,
            derivation_json: None,
            script_blob_hash: None,
            spent_by_txid: Some(sent.txid.clone()),
        },
        None,
    ));
    upsert_ipt_beacon(
        services,
        summary,
        StoredIptBeacon {
            genesis: genesis_beacon,
            asset_id: asset_id.clone(),
            sil: deploy.fields.sil.unwrap_or(BNT_MIN_SILENCE_SECONDS),
            tip_outpoint: format!("{}_0", sent.txid),
            tip_time_sec: (now_ms().max(0) as u64) / 1000,
            retired: true,
            released: true,
            release_secret_hex: stored_secret,
            release_keys_priv_hex: stored_keys_hex,
            updated_at_ms: now_ms(),
        },
    );
    let _ = update_ledger(services, summary, |led| {
        for d in &mut led.deploys {
            if deploy_matches_asset_id(d, &asset_id) {
                d.phase = Some("released".to_string());
            }
        }
        Ok(())
    });
    services.bump_patch();
    BridgeReply {
        status: 200,
        body: json!({
            "assetId": asset_id,
            "txid": sent.txid,
            "phase": "released",
        })
        .to_string(),
    }
}

/// BRC-253 §9 & §11.6: verify a mined beacon release chain and claim/transfer held IPT units
/// via the release branch without issuer countersignature.
pub fn claim_released_ipt_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let asset_id = body
        .get("assetId")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase().replace('.', "_"))
        .unwrap_or_default();
    if !is_countersigned_asset_id(&asset_id) {
        return BntRefusal::new("bad-asset-args", "assetId is an IPT asset id.").to_reply();
    }
    let ledger = load_effective_ledger(services, summary);
    let Some(deploy) = ledger
        .deploys
        .iter()
        .find(|d| deploy_matches_asset_id(d, &asset_id))
        .cloned()
    else {
        return BntRefusal::new("not-held", "This wallet does not know that IPT asset.").to_reply();
    };
    let Some(chain_arr) = body.get("beaconChain").and_then(Value::as_array) else {
        return BntRefusal::new("incomplete-proof", "claimReleasedIptAsset requires a verified beaconChain proof.").to_reply();
    };
    let mut chain_txs = Vec::with_capacity(chain_arr.len());
    for item in chain_arr {
        let Some(hex_s) = item.as_str() else {
            return BntRefusal::new("bad-asset-args", "beaconChain entries must be hex transactions.").to_reply();
        };
        let raw = match decode_hex(hex_s.trim()) {
            Ok(r) => r,
            Err(_) => return BntRefusal::new("bad-asset-args", "Invalid hex in beaconChain.").to_reply(),
        };
        let tx = match handcash_bitcoin::tx::Transaction::from_ef_bytes(&raw) {
            Ok(t) => t,
            Err(e) => return BntRefusal::new("bad-asset-args", format!("Invalid tx in beaconChain: {e}")).to_reply(),
        };
        chain_txs.push(tx);
    }
    let proof = match verify_ipt_beacon_release_from_engine(services, summary, &deploy.fields, &chain_txs, body) {
        Ok(p) => p,
        Err(r) => return r.to_reply(),
    };
    let (secret_hex, keys_hex) = match proof {
        IptReleaseProof::HashSecret(sec) => (Some(encode_hex(&sec)), Vec::new()),
        IptReleaseProof::DisclosedKeys(keys) => (
            None,
            keys.iter().map(|k| encode_hex(k.as_bytes())).collect::<Vec<String>>(),
        ),
    };
    let tip_txid = chain_txs.last().and_then(|t| t.txid_hex().ok()).unwrap_or_default();
    if let Some(ref bcn) = deploy.fields.bcn {
        upsert_ipt_beacon(
            services,
            summary,
            StoredIptBeacon {
                genesis: bcn.clone(),
                asset_id: deploy.asset_id.clone(),
                sil: deploy.fields.sil.unwrap_or(BNT_MIN_SILENCE_SECONDS),
                tip_outpoint: format!("{tip_txid}_0"),
                tip_time_sec: (now_ms().max(0) as u64) / 1000,
                retired: true,
                released: true,
                release_secret_hex: secret_hex.clone(),
                release_keys_priv_hex: keys_hex.clone(),
                updated_at_ms: now_ms(),
            },
        );
    }
    let _ = update_ledger(services, summary, |led| {
        for d in &mut led.deploys {
            if deploy_matches_asset_id(d, &deploy.asset_id) {
                d.phase = Some("released".to_string());
            }
        }
        Ok(())
    });
    // Transfer/claim held units via the verified release branch (defaults to sweeping to self).
    let mut req = body.as_object().cloned().unwrap_or_default();
    req.remove("beaconChain");
    if !req.contains_key("recipient") {
        req.insert("recipient".to_string(), Value::String(summary.identity_key.clone()));
    }
    if let Some(s) = secret_hex {
        req.insert("releaseSecret".to_string(), Value::String(s));
    }
    if !keys_hex.is_empty() {
        req.insert("releaseKeys".to_string(), json!(keys_hex));
    }
    transfer_countersigned_asset(services, summary, deriver, &Value::Object(req), origin)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    const TEST_IK: &str = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";

    #[test]
    fn validate_issue_bnt_args_checks_token_and_item_rules() {
        // Valid open token
        let ok = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "GOLD", "supply": "1000", "dec": 2, "max": "5000" }),
            TEST_IK,
        )
        .expect("valid capped token");
        assert_eq!(ok.supply, 1000);
        assert!(ok.fields.auth);
        assert_eq!(ok.fields.max, Some(5000));
        assert_eq!(ok.fields.dec, Some(2));

        // Missing symbol refused
        let err = validate_issue_bnt_args(&json!({ "kind": "token", "supply": "10" }), TEST_IK)
            .unwrap_err();
        assert_eq!(err.code(), "BNT_BAD_ASSET_ARGS");

        // URL in symbol refused
        let err = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "https://evil.com", "supply": "10" }),
            TEST_IK,
        )
        .unwrap_err();
        assert_eq!(err.code(), "BNT_BAD_ASSET_ARGS");

        // Unsupported mode refused
        let err = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "X", "supply": "10", "mode": "bogus" }),
            TEST_IK,
        )
        .unwrap_err();
        assert_eq!(err.code(), "BNT_UNSUPPORTED_MODE");

        // supply > max refused
        let err = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "CAP", "supply": "200", "max": "100" }),
            TEST_IK,
        )
        .unwrap_err();
        assert_eq!(err.code(), "BNT_BAD_ASSET_ARGS");

        // Item with auth refused
        let err = validate_issue_bnt_args(
            &json!({ "kind": "item", "name": "Sword", "auth": true }),
            TEST_IK,
        )
        .unwrap_err();
        assert_eq!(err.code(), "BNT_BAD_ASSET_ARGS");

        // Valid open item
        let item = validate_issue_bnt_args(
            &json!({ "kind": "item", "name": "Lantern" }),
            TEST_IK,
        )
        .expect("valid item");
        assert_eq!(item.supply, 1);
        assert_eq!(item.fields.kind, BntKind::Item);
    }

    #[test]
    fn bnt_deploy_held_and_authority_scripts_follow_brc255_format() {
        let ok = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "OAK", "supply": "1000", "dec": 2, "auth": true }),
            TEST_IK,
        )
        .unwrap();
        let payload = encode_bnt_payload(&ok.fields).unwrap();
        assert!(!payload.is_empty());
        let holder_raw = decode_hex(TEST_IK).unwrap();
        let mut holder = [0u8; 33];
        holder.copy_from_slice(&holder_raw);

        let deploy = bnt_deploy_lock(ok.supply, &payload, &ok.fields, &holder).unwrap();
        // Starts with push 3 bytes "bnt"
        assert_eq!(&deploy[..4], &[3, b'b', b'n', b't']);
        // Ends with <33-byte pubkey> OP_CHECKSIG
        assert_eq!(deploy[deploy.len() - 1], OP_CHECKSIG);
        assert_eq!(&deploy[deploy.len() - 34..deploy.len() - 1], &holder);

        let asset_id = bnt_asset_id(&"aa".repeat(32), 0).unwrap();
        assert_eq!(asset_id.len(), 40);

        let held = bnt_held_lock(&asset_id, 250, &ok.fields, &holder).unwrap();
        assert_eq!(&held[..4], &[23, b'b', b'n', b't']);
        assert_eq!(held[held.len() - 1], OP_CHECKSIG);

        let auth = bnt_authority_lock(
            &asset_id,
            Some(BntIssued { units: 1250, members: 0 }),
            &ok.fields,
            &holder,
        )
        .unwrap();
        assert_eq!(&auth[..4], &[23, b'b', b'n', b't']);
        assert_eq!(auth[24], OP_0);
        assert_eq!(auth[auth.len() - 1], OP_CHECKSIG);
    }

    #[test]
    fn brc100_bridge_pre_validates_bnt_and_lists_assets_without_unknown_method() {
        let dir = std::env::temp_dir().join(format!(
            "hc-bnt-brc100-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let services = AppServices::open_in(dir, false).unwrap();
        services
            .create_vault("test", "Strong-test-password-42!", "main")
            .unwrap();
        // Pre-connect origin so handle_brc100_request reaches pre_dispatch_refusal & dispatch.
        let _ = services.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://brc-cloud.example".into(),
            name: "brc-cloud.example".into(),
            connected_at: now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        });
        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://brc-cloud.example".into());

        // Invalid issueBntAsset fails at pre-dispatch with BNT_BAD_ASSET_ARGS (never UNKNOWN_METHOD, never prompts).
        let bad_issue = crate::brc100_native::handle_brc100_request(
            &services,
            "POST",
            "/issueBntAsset",
            &headers,
            r#"{"kind":"token","supply":"100"}"#
        );
        assert_eq!(bad_issue.status, 400, "body={}", bad_issue.body);
        assert!(bad_issue.body.contains("BNT_BAD_ASSET_ARGS"), "body={}", bad_issue.body);

        // Unknown asset on mintBntAsset fails at pre-dispatch with BNT_NOT_HELD.
        let bad_mint = crate::brc100_native::handle_brc100_request(
            &services,
            "POST",
            "/mintBntAsset",
            &headers,
            &json!({ "assetId": "11".repeat(20), "amount": "10" }).to_string(),
        );
        assert_eq!(bad_mint.status, 400, "body={}", bad_mint.body);
        assert!(bad_mint.body.contains("BNT_NOT_HELD"), "body={}", bad_mint.body);

        // listBntAssets is a silent connected read returning { "assets": [] }.
        let listed = crate::brc100_native::handle_brc100_request(
            &services,
            "POST",
            "/listBntAssets",
            &headers,
            "{}",
        );
        assert_eq!(listed.status, 200, "body={}", listed.body);
        let v: Value = serde_json::from_str(&listed.body).unwrap();
        assert_eq!(v["assets"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn brc253_ipt_beacon_retire_and_holder_proposal_roundtrip() {
        let holder_root = handcash_primitives::keys::SecretKeyBytes::random();
        let issuer_root = handcash_primitives::keys::SecretKeyBytes::random();
        let issuer_ik = issuer_root.public_key_hex().unwrap();
        let valid = validate_issue_countersigned_args(
            &json!({
                "kind": "token",
                "sym": "CIPT",
                "supply": "500",
                "release": "self"
            }),
            &issuer_ik,
        )
        .expect("valid IPT args");
        let beacon_script = bnt_beacon_lock(&valid.fields).expect("beacon lock");
        assert_eq!(beacon_script[0], OP_IF);
        assert_eq!(*beacon_script.last().unwrap(), OP_ENDIF);

        let genesis = format!("{}_0", "ab".repeat(32));
        let retire_script = ipt_retire_op_return(&genesis).expect("retire op_return");
        assert_eq!(retire_script[0], OP_0);
        assert_eq!(retire_script[1], 0x6a); // OP_RETURN

        let holder_pub = holder_root.public_key_compressed().unwrap();
        let asset_id = "11".repeat(20);
        let prev_script = bnt_held_lock(&asset_id, 500, &valid.fields, &holder_pub).unwrap();
        let dest_pub = issuer_root.public_key_compressed().unwrap();
        let out_script = bnt_held_lock(&asset_id, 500, &valid.fields, &dest_pub).unwrap();
        let prev_txid = "cd".repeat(32);
        let prop = build_ipt_proposal_ef(
            &[(prev_txid.as_str(), 0, prev_script.as_slice(), &holder_root)],
            &[(1, out_script)],
            500,
        )
        .expect("build proposal");
        assert_eq!(prop.request_id.len(), 64);
        let verified_id = validate_ipt_proposal_ef(&prop.ef_bytes, &[prev_script.as_slice()])
            .expect("validate proposal");
        assert_eq!(verified_id, prop.request_id);

        // Tampering with EF bytes must fail validation.
        let mut tampered = prop.ef_bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        assert!(validate_ipt_proposal_ef(&tampered, &[prev_script.as_slice()]).is_err());
    }

    #[test]
    fn hydrated_sqlite_bnt_asset_with_spent_deploy_and_held_row_passes_transfer_preflight_and_derives_key() {
        let dir = std::env::temp_dir().join(format!(
            "hc-bnt-sqlite-hydrate-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let services = AppServices::open_in(dir, false).unwrap();
        services
            .create_vault("test", "Strong-test-password-42!", "main")
            .unwrap();
        let (summary, deriver) = {
            let guard = services.session.lock().unwrap();
            let a = guard.as_ref().unwrap();
            (a.summary.clone(), a.deriver.clone())
        };

        // Build a BNT deploy + held output stored ONLY in AccountStore SQLite (empty durable nativeLedger).
        let valid = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "GOLD", "supply": "1000", "dec": 0 }),
            &summary.identity_key,
        )
        .unwrap();
        let payload = encode_bnt_payload(&valid.fields).unwrap();
        let deploy_txid = "aa".repeat(32);
        let held_txid = "bb".repeat(32);
        let asset_id = bnt_asset_id(&deploy_txid, 0).unwrap();

        let deploy_holder = derive_holder_pub(&deriver, BntMode::Open, "depPref", "depSuff", None).unwrap();
        let deploy_script = bnt_deploy_lock(1000, &payload, &valid.fields, &deploy_holder).unwrap();
        let held_holder = derive_holder_pub(&deriver, BntMode::Open, "heldPref", "heldSuff", None).unwrap();
        let held_script = bnt_held_lock(&asset_id, 750, &valid.fields, &held_holder).unwrap();

        services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{deploy_txid}.0"),
                txid: deploy_txid.clone(),
                vout: 0,
                satoshis: 1,
                basket: "bntft".into(),
                state: handcash_storage::UtxoState::Spent,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    None,
                    &valid.fields,
                    "deploy",
                    1000,
                    "depPref",
                    "depSuff",
                    &summary.identity_key,
                    "BNT deploy",
                )),
                script_blob_hash: None,
                spent_by_txid: Some(held_txid.clone()),
            },
            Some(deploy_script),
        )).unwrap();

        services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{held_txid}.0"),
                txid: held_txid.clone(),
                vout: 0,
                satoshis: 1,
                basket: "bntft".into(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    Some(&asset_id),
                    &valid.fields,
                    "held",
                    750,
                    "heldPref",
                    "heldSuff",
                    &summary.identity_key,
                    "BNT units",
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(held_script),
        )).unwrap();

        // Durable nativeLedger is completely empty, yet preflight/plan must recognize the asset.
        assert!(load_ledger(&services, &summary).deploys.is_empty());
        let body = json!({ "assetId": asset_id, "recipient": TEST_IK, "amount": "250" });
        preflight_transfer_bnt(&services, &summary, &body).expect("preflight must recognize SQLite-hydrated BNT");

        let (_aid, _rec, amount, deploy, chosen, row_senders) =
            plan_transfer_bnt(&services, &summary, &body).unwrap();
        assert_eq!(amount, 250);
        assert_eq!(deploy.fields.sym.as_deref(), Some("GOLD"));
        assert_eq!(deploy.txid, deploy_txid);
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].amount, 750);

        let privkey = derive_holder_privkey_for_row(
            &deriver,
            BntMode::Open,
            &chosen[0],
            &row_senders,
            &summary.identity_key,
        )
        .expect("must derive matching holder privkey");
        assert_eq!(privkey.public_key_compressed().unwrap(), held_holder);
    }

    #[test]
    fn hydrated_sqlite_received_open_bnt_without_local_deploy_uses_sender_counterparty() {
        let dir = std::env::temp_dir().join(format!(
            "hc-bnt-sqlite-peer-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let services = AppServices::open_in(dir, false).unwrap();
        services
            .create_vault("test", "Strong-test-password-42!", "main")
            .unwrap();
        let (summary, deriver) = {
            let guard = services.session.lock().unwrap();
            let a = guard.as_ref().unwrap();
            (a.summary.clone(), a.deriver.clone())
        };

        let sender_root = handcash_primitives::keys::SecretKeyBytes::random();
        let sender_deriver = KeyDeriver::new(sender_root.clone());
        let sender_ik = sender_root.public_key_hex().unwrap();
        let asset_id = "44".repeat(20);
        let txid = "cc".repeat(32);
        let valid = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "PEER", "supply": "500" }),
            &sender_ik,
        )
        .unwrap();
        // Sender locks output to our identity key using counterparty = our identity key.
        let pay_holder = derive_holder_pub(
            &sender_deriver,
            BntMode::Open,
            "peerPref",
            "peerSuff",
            Some(&summary.identity_key),
        )
        .unwrap();
        let held_script = bnt_held_lock(&asset_id, 500, &valid.fields, &pay_holder).unwrap();

        // Only the received held UTXO is in SQLite (no deploy UTXO in our wallet).
        services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{txid}.0"),
                txid: txid.clone(),
                vout: 0,
                satoshis: 1,
                basket: "bntft".into(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    Some(&asset_id),
                    &valid.fields,
                    "held",
                    500,
                    "peerPref",
                    "peerSuff",
                    &sender_ik,
                    "Received BNT",
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(held_script),
        )).unwrap();

        let body = json!({ "assetId": asset_id, "recipient": TEST_IK, "amount": "100" });
        let (_aid, _rec, amount, deploy, chosen, row_senders) =
            plan_transfer_bnt(&services, &summary, &body)
                .expect("must plan transfer for received open BNT without local deploy");
        assert_eq!(amount, 100);
        assert_eq!(deploy.fields.sym.as_deref(), Some("PEER"));
        assert_eq!(chosen.len(), 1);

        let privkey = derive_holder_privkey_for_row(
            &deriver,
            BntMode::Open,
            &chosen[0],
            &row_senders,
            &summary.identity_key,
        )
        .expect("must derive matching peer-sent holder key");
        assert_eq!(privkey.public_key_compressed().unwrap(), pay_holder);
    }

    #[test]
    fn hydrated_sqlite_ipt_deploy_matches_both_hash_and_outpoint_asset_ids() {
        let dir = std::env::temp_dir().join(format!(
            "hc-ipt-sqlite-hydrate-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let services = AppServices::open_in(dir, false).unwrap();
        services
            .create_vault("test", "Strong-test-password-42!", "main")
            .unwrap();
        let (summary, deriver) = {
            let guard = services.session.lock().unwrap();
            let a = guard.as_ref().unwrap();
            (a.summary.clone(), a.deriver.clone())
        };

        let valid = validate_issue_countersigned_args(
            &json!({ "kind": "token", "sym": "IREF", "supply": "500", "release": "self" }),
            &summary.identity_key,
        )
        .unwrap();
        let payload = encode_bnt_payload(&valid.fields).unwrap();
        let deploy_txid = "dd".repeat(32);
        let holder = derive_holder_pub(&deriver, BntMode::Countersign, "iptP", "iptS", None).unwrap();
        let deploy_script = bnt_deploy_lock(500, &payload, &valid.fields, &holder).unwrap();

        services.engine.block_on(services.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{deploy_txid}.0"),
                txid: deploy_txid.clone(),
                vout: 0,
                satoshis: 1,
                basket: "iptft".into(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: false,
                derivation_json: Some(bnt_utxo_derivation_json(
                    None,
                    &valid.fields,
                    "deploy",
                    500,
                    "iptP",
                    "iptS",
                    &summary.identity_key,
                    "IPT deploy",
                )),
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(deploy_script),
        )).unwrap();

        let outpoint_id = format!("{deploy_txid}_0");
        let hash_id = bnt_asset_id(&deploy_txid, 0).unwrap();
        preflight_transfer_countersigned(
            &services,
            &summary,
            &json!({ "assetId": outpoint_id, "recipient": TEST_IK, "amount": "100" }),
        )
        .expect("preflight must accept <txid>_<vout>");
        preflight_transfer_countersigned(
            &services,
            &summary,
            &json!({ "assetId": hash_id, "recipient": TEST_IK, "amount": "100" }),
        )
        .expect("preflight must accept 40-hex hash assetId");
    }

    #[test]
    fn end_to_end_transfer_bnt_spends_sqlite_restored_asset_and_updates_balance() {
        let dir = std::env::temp_dir().join(format!(
            "hc-bnt-e2e-restored-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let services = AppServices::open_in(dir.clone(), false).unwrap();
        services.set_network_disabled(true);
        services
            .create_vault("test", "Strong-test-password-42!", "main")
            .unwrap();
        let (summary, deriver) = {
            let guard = services.session.lock().unwrap();
            let a = guard.as_ref().unwrap();
            (a.summary.clone(), a.deriver.clone())
        };

        // Build a real funding tx + real BNT deploy tx imported via BRC-38 (empty durable nativeLedger).
        let p2pkh = handcash_bitcoin::signer::address_to_locking_script(&summary.address).unwrap();
        let valid = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "GOLD", "supply": "1000", "dec": 0 }),
            &summary.identity_key,
        )
        .unwrap();
        let payload = encode_bnt_payload(&valid.fields).unwrap();
        let deploy_holder = derive_holder_pub(&deriver, BntMode::Open, "e2ePref", "e2eSuff", None).unwrap();
        let deploy_script = bnt_deploy_lock(1000, &payload, &valid.fields, &deploy_holder).unwrap();

        let seed_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                handcash_bitcoin::tx::TxOutput { satoshis: 1, locking_script: deploy_script.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
            ],
            lock_time: 0,
        };
        let raw = seed_tx.to_bytes().unwrap();
        let txid = seed_tx.txid_hex().unwrap();
        let asset_id = bnt_asset_id(&txid, 0).unwrap();
        let mut txid_be = [0u8; 32];
        txid_be.copy_from_slice(&decode_hex(&txid).unwrap());
        let bump = handcash_bitcoin::bump::Bump {
            block_height: 800_000,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(handcash_bitcoin::reverse_32(txid_be)),
                txid: true,
                duplicate: false,
            }]],
        };
        let mut beef = handcash_bitcoin::beef::Beef::default();
        beef.bumps.push(bump.clone());
        beef.merge_raw_tx(&raw).unwrap();
        beef.link_matching_bumps();

        let bnt_ci = bnt_row_custom_instructions(
            None,
            &valid.fields,
            "deploy",
            1000,
            "e2ePref",
            "e2eSuff",
            &summary.identity_key,
        );
        let brc38_doc = json!({
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [
                    { "basketId": 1, "name": "default" },
                    { "basketId": 2, "name": "bntft" }
                ],
                "provenTxs": [{
                    "provenTxId": 1,
                    "txid": txid,
                    "height": 800_000,
                    "merkleRoot": txid,
                    "rawTx": BASE64.encode(&raw),
                    "merklePath": BASE64.encode(bump.to_bytes()),
                }],
                "transactions": [{
                    "transactionId": 1,
                    "provenTxId": 1,
                    "txid": txid,
                    "status": "completed",
                    "satoshis": 100_001,
                    "description": "restored bnt + funding",
                    "rawTx": BASE64.encode(&raw),
                    "inputBEEF": BASE64.encode(beef.to_bytes().unwrap()),
                }],
                "outputs": [
                    {
                        "outputId": 1,
                        "transactionId": 1,
                        "txid": txid,
                        "vout": 0,
                        "satoshis": 1,
                        "basketId": 2,
                        "spendable": true,
                        "change": false,
                        "lockingScript": encode_hex(&deploy_script),
                        "customInstructions": bnt_ci,
                    },
                    {
                        "outputId": 2,
                        "transactionId": 1,
                        "txid": txid,
                        "vout": 1,
                        "satoshis": 50_000,
                        "basketId": 1,
                        "spendable": true,
                        "change": true,
                    },
                    {
                        "outputId": 3,
                        "transactionId": 1,
                        "txid": txid,
                        "vout": 2,
                        "satoshis": 50_000,
                        "basketId": 1,
                        "spendable": true,
                        "change": true,
                    }
                ],
            }
        });
        services
            .engine
            .runtime_handle()
            .block_on(services.engine.import_brc38(
                &summary.account_id,
                summary.generation,
                brc38_doc.to_string(),
            ))
            .expect("import brc38");
        services.engine.record_holding_checked(now_ms() as u64);

        // Durable ledger is empty prior to send.
        assert!(load_ledger(&services, &summary).deploys.is_empty());

        // First send: 250 out of 1000 GOLD to TEST_IK.
        let reply1 = transfer_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "recipient": TEST_IK, "amount": "250" }),
            Some("handcash".to_string()),
        );
        assert_eq!(reply1.status, 200, "first transfer failed: {}", reply1.body);
        let res1: Value = serde_json::from_str(&reply1.body).unwrap();
        let send_txid1 = res1["txid"].as_str().unwrap().to_string();
        assert_eq!(send_txid1.len(), 64);

        // Verify the broadcast tx actually spent the BNT deploy UTXO as input 0.
        let (_kind, stored_bytes) = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &send_txid1)
            .unwrap()
            .expect("stored send tx");
        let send_beef = handcash_bitcoin::beef::Beef::from_bytes(&stored_bytes).unwrap();
        let send_tx = send_beef.find_tx(&send_txid1).expect("send tx in beef");
        assert_eq!(send_tx.inputs[0].prev_txid, txid);
        assert_eq!(send_tx.inputs[0].prev_vout, 0);

        // Snapshot must reflect the exact remaining 750 GOLD balance (not vanished, not 1000).
        let snap1 = read_bnt_assets_for_snapshot(&services, &summary);
        let gold1 = snap1.iter().find(|a| a.asset_id == asset_id).expect("GOLD change in snapshot");
        assert_eq!(gold1.balance, "750");
        assert_eq!(gold1.sym.as_deref(), Some("GOLD"));

        // Second send: transfer remaining 750 GOLD -> balance drops to 0.
        let reply2 = transfer_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "recipient": TEST_IK, "amount": "750" }),
            Some("handcash".to_string()),
        );
        assert_eq!(reply2.status, 200, "second transfer failed: {}", reply2.body);
        let snap2 = read_bnt_assets_for_snapshot(&services, &summary);
        assert!(!snap2.iter().any(|a| a.asset_id == asset_id), "GOLD should be fully spent");

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn canonical_dag_cbor_and_exact_clause_parser_reject_malformed_inputs() {
        let issuer_root = handcash_primitives::keys::SecretKeyBytes::random();
        let issuer_ik = issuer_root.public_key_hex().unwrap();
        let derived_ipt_iss = encode_hex(&bnt_issuer_key_of(&issuer_ik, BntMode::Countersign).unwrap());
        assert_ne!(derived_ipt_iss, issuer_ik);

        // 1. Release-key disjointness (`HC-S18-07`): relk cannot match issuer identity OR derived ipt issuer key.
        let bcn = format!("{}_0", "11".repeat(32));
        for bad_rel in [&issuer_ik, &derived_ipt_iss] {
            let err = validate_issue_bnt_args(
                &json!({
                    "mode": "countersign",
                    "kind": "token",
                    "sym": "BAD",
                    "supply": "100",
                    "iss": [&issuer_ik],
                    "m": 1,
                    "bcn": bcn,
                    "sil": BNT_MIN_SILENCE_SECONDS,
                    "relk": [bad_rel],
                    "k": 1,
                }),
                &issuer_ik,
            )
            .unwrap_err();
            assert_eq!(err.code(), "BNT_BAD_ASSET_ARGS");
        }

        // 2. Canonical DAG-CBOR decoder (`HC-S17-01`, `HC-S18-08`):
        let valid = validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "CANON", "supply": "100" }),
            &issuer_ik,
        )
        .unwrap();
        let good_cbor = encode_bnt_payload(&valid.fields).unwrap();
        assert!(decode_bnt_payload(&good_cbor).is_some());

        // Trailing bytes rejected.
        let mut with_trail = good_cbor.clone();
        with_trail.push(0x00);
        assert!(decode_bnt_payload(&with_trail).is_none());

        // Non-minimal CBOR uint (0x18 0x01 for v=1) rejected.
        let mut non_minimal = Vec::new();
        non_minimal.push(0xa4); // map(4)
        // keys in canonical order: "v", "iss", "sym", "mode"
        non_minimal.extend_from_slice(&[0x61, b'v', 0x18, 0x01]); // non-minimal uint 1
        non_minimal.extend_from_slice(&[0x63, b'i', b's', b's', 0x58, 33]);
        non_minimal.extend_from_slice(&decode_hex(&issuer_ik).unwrap());
        non_minimal.extend_from_slice(&[0x63, b's', b'y', b'm', 0x63, b'B', b'A', b'D']);
        non_minimal.extend_from_slice(&[0x64, b'm', b'o', b'd', b'e', 0x64, b'o', b'p', b'e', b'n']);
        assert!(decode_bnt_payload(&non_minimal).is_none());

        // Duplicate keys / non-canonical map key order rejected.
        let mut dup_keys = Vec::new();
        dup_keys.push(0xa2);
        dup_keys.extend_from_slice(&[0x61, b'v', 0x01]);
        dup_keys.extend_from_slice(&[0x61, b'v', 0x01]);
        assert!(decode_bnt_payload(&dup_keys).is_none());

        // Unknown `crit` extension rejected.
        let mut with_crit = Vec::new();
        encode_cbor_val(
            &mut with_crit,
            &CborVal::Map(vec![
                ("v".into(), CborVal::Uint(1)),
                ("iss".into(), CborVal::Bytes(decode_hex(&issuer_ik).unwrap())),
                ("sym".into(), CborVal::Text("CRIT".into())),
                ("mode".into(), CborVal::Text("open".into())),
                ("crit".into(), CborVal::Array(vec![CborVal::Text("xext".into())])),
                ("xext".into(), CborVal::Uint(42)),
            ]),
        );
        assert!(decode_bnt_payload(&with_crit).is_none());

        // Invalid enum (`mode: "bogus"`) rejected.
        let mut bad_mode = Vec::new();
        encode_cbor_val(
            &mut bad_mode,
            &CborVal::Map(vec![
                ("v".into(), CborVal::Uint(1)),
                ("iss".into(), CborVal::Bytes(decode_hex(&issuer_ik).unwrap())),
                ("sym".into(), CborVal::Text("BM".into())),
                ("mode".into(), CborVal::Text("bogus".into())),
            ]),
        );
        assert!(decode_bnt_payload(&bad_mode).is_none());

        // 3. Exact locking script & clause parser (`HC-S17-02`, `HC-S17-03`, `HC-S18-09`):
        let holder = issuer_root.public_key_compressed().unwrap();
        let open_deploy = bnt_deploy_lock(100, &good_cbor, &valid.fields, &holder).unwrap();
        assert!(parse_bnt_script_output(&open_deploy).is_some());
        // Trailing opcode/bytes after open deploy rejected.
        let mut trail_open = open_deploy.clone();
        trail_open.push(0x61); // OP_NOP
        assert!(parse_bnt_script_output(&trail_open).is_none());

        let asset_id = "22".repeat(20);
        let open_held = bnt_held_lock(&asset_id, 50, &valid.fields, &holder).unwrap();
        assert!(parse_bnt_script_output(&open_held).is_some());
        let mut trail_held = open_held.clone();
        trail_held.push(0x6a); // OP_RETURN
        assert!(parse_bnt_script_output(&trail_held).is_none());

        // Non-minimal script number (`0x01 0x05` instead of `OP_5`) rejected.
        let mut non_min_held = Vec::new();
        let mut tag = Vec::with_capacity(23);
        tag.extend_from_slice(BNT_MARKER);
        tag.extend_from_slice(&decode_hex(&asset_id).unwrap());
        push_data(&mut non_min_held, &tag);
        non_min_held.extend_from_slice(&[0x01, 0x05]); // non-minimal 5
        non_min_held.push(OP_2DROP);
        push_clause(&mut non_min_held, &valid.fields, &holder).unwrap();
        assert!(parse_bnt_script_output(&non_min_held).is_none());

        // Countersigned IPT clause with trailing byte rejected.
        let ipt_valid = validate_issue_countersigned_args(
            &json!({ "kind": "token", "sym": "CIPT", "supply": "100" }),
            &issuer_ik,
        )
        .unwrap();
        let ipt_payload = encode_bnt_payload(&ipt_valid.fields).unwrap();
        let ipt_deploy = bnt_deploy_lock(100, &ipt_payload, &ipt_valid.fields, &holder).unwrap();
        assert!(parse_bnt_script_output(&ipt_deploy).is_some());
        let mut trail_ipt = ipt_deploy.clone();
        trail_ipt.push(0x51);
        assert!(parse_bnt_script_output(&trail_ipt).is_none());
    }

    pub(crate) fn seed_test_funding_wallet(tag: &str) -> (std::path::PathBuf, std::sync::Arc<AppServices>, SessionSummary, KeyDeriver) {
        let dir = std::env::temp_dir().join(format!(
            "hc-bnt-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let services = AppServices::open_in(dir.clone(), false).unwrap();
        services.set_network_disabled(true);
        services
            .create_vault("test", "Strong-test-password-42!", "main")
            .unwrap();
        let (summary, deriver) = {
            let guard = services.session.lock().unwrap();
            let a = guard.as_ref().unwrap();
            (a.summary.clone(), a.deriver.clone())
        };
        let p2pkh = handcash_bitcoin::signer::address_to_locking_script(&summary.address).unwrap();
        let seed_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                handcash_bitcoin::tx::TxOutput { satoshis: 100_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 100_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 100_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 100_000, locking_script: p2pkh },
            ],
            lock_time: 0,
        };
        let raw = seed_tx.to_bytes().unwrap();
        let txid = seed_tx.txid_hex().unwrap();
        let mut txid_be = [0u8; 32];
        txid_be.copy_from_slice(&decode_hex(&txid).unwrap());
        let bump = handcash_bitcoin::bump::Bump {
            block_height: 800_000,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(handcash_bitcoin::reverse_32(txid_be)),
                txid: true,
                duplicate: false,
            }]],
        };
        let mut beef = handcash_bitcoin::beef::Beef::default();
        beef.bumps.push(bump.clone());
        beef.merge_raw_tx(&raw).unwrap();
        beef.link_matching_bumps();
        let seed_outputs: Vec<Value> = [0u32, 1, 2, 3]
            .into_iter()
            .map(|v| {
                json!({
                    "outputId": v + 1,
                    "transactionId": 1,
                    "txid": txid,
                    "vout": v,
                    "satoshis": 100_000,
                    "basketId": 1,
                    "spendable": true,
                    "change": true,
                })
            })
            .collect();
        let brc38_doc = json!({
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "provenTxs": [{
                    "provenTxId": 1,
                    "txid": txid,
                    "height": 800_000,
                    "merkleRoot": txid,
                    "rawTx": BASE64.encode(&raw),
                    "merklePath": BASE64.encode(bump.to_bytes()),
                }],
                "transactions": [{
                    "transactionId": 1,
                    "provenTxId": 1,
                    "txid": txid,
                    "status": "completed",
                    "satoshis": 400_000,
                    "description": "seed funding",
                    "rawTx": BASE64.encode(&raw),
                    "inputBEEF": BASE64.encode(beef.to_bytes().unwrap()),
                }],
                "outputs": seed_outputs,
            }
        });
        services
            .engine
            .runtime_handle()
            .block_on(services.engine.import_brc38(
                &summary.account_id,
                summary.generation,
                brc38_doc.to_string(),
            ))
            .expect("import seed funding");
        services.engine.record_holding_checked(now_ms() as u64);
        (dir, services, summary, deriver)
    }

    #[test]
    fn end_to_end_bnt_issue_mint_transfer_burn_and_ancestry_verification() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("w31-bnt-e2e");

        // 1. Issue capped open BNT token (supply 400, max 1000, auth true).
        let issue_reply = issue_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "OAK", "supply": "400", "max": "1000", "auth": true }),
            Some("handcash".into()),
        );
        assert_eq!(issue_reply.status, 200, "issue failed: {}", issue_reply.body);
        let issue_v: Value = serde_json::from_str(&issue_reply.body).unwrap();
        let asset_id = issue_v["assetId"].as_str().unwrap().to_string();
        let deploy_txid = issue_v["txid"].as_str().unwrap().to_string();

        // Verify deploy tx actually spent an issuer coin signed ALL|FORKID (`HC-S18-03`).
        let (_, deploy_beef_bytes) = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &deploy_txid)
            .unwrap()
            .expect("deploy beef");
        let deploy_beef = handcash_bitcoin::beef::Beef::from_bytes(&deploy_beef_bytes).unwrap();
        let mut txs_map: std::collections::HashMap<String, handcash_bitcoin::tx::Transaction> =
            std::collections::HashMap::new();
        for entry in deploy_beef.txs.values() {
            if let Some(ref tx) = entry.tx {
                txs_map.insert(tx.txid_hex().unwrap(), tx.clone());
            }
        }
        let deploy_tx = txs_map.get(&deploy_txid).cloned().unwrap();
        let verified_deploy = verify_bnt_deploy_tx(&deploy_tx, 0, &txs_map)
            .expect("deploy tx must pass BRC-255 issuer-signed verification");
        assert_eq!(verified_deploy.asset_id, asset_id);

        // Negative: forging an unsigned deploy tx (stripped issuer input) must FAIL `verify_bnt_deploy_tx`.
        let mut unsigned_deploy = deploy_tx.clone();
        unsigned_deploy.inputs[0].unlocking_script = vec![0x00];
        assert!(verify_bnt_deploy_tx(&unsigned_deploy, 0, &txs_map).is_err());

        // 2. Mint 300 more units -> must spend real authority UTXO (`deploy_txid.0`) and mark it Spent (`HC-S18-05`).
        let mint_reply = mint_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "amount": "300" }),
            Some("handcash".into()),
        );
        assert_eq!(mint_reply.status, 200, "mint failed: {}", mint_reply.body);
        let mint_v: Value = serde_json::from_str(&mint_reply.body).unwrap();
        let mint_txid = mint_v["txid"].as_str().unwrap().to_string();
        let (_, mint_beef_bytes) = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &mint_txid)
            .unwrap()
            .expect("mint beef");
        let mint_beef = handcash_bitcoin::beef::Beef::from_bytes(&mint_beef_bytes).unwrap();
        for entry in mint_beef.txs.values() {
            if let Some(ref tx) = entry.tx {
                txs_map.insert(tx.txid_hex().unwrap(), tx.clone());
            }
        }
        let mint_tx = txs_map.get(&mint_txid).cloned().unwrap();
        assert_eq!(mint_tx.inputs[0].prev_txid, deploy_txid);
        assert_eq!(mint_tx.inputs[0].prev_vout, 0);
        walk_bnt_ancestry(&mint_txid, &deploy_txid, 0, &txs_map)
            .expect("deploy -> mint must pass full BRC-255 ancestry & conservation verification");

        // Full ancestry walk across deploy -> mint must succeed (400 deploy + 300 minted, wait: mint spent deploy 400 + authority -> note mint_bnt_asset emits 300 held + authority!).
        // Wait: when deploy is both supply=400 AND auth=true, mint spends deploy (in_amount=400) so outputs need >= 400 or separate authority. Check SQLite spent state!
        let spent_rows = services
            .engine
            .block_on(services.engine.list_all_bnt_basket_utxos(&summary.account_id, summary.generation))
            .unwrap();
        let deploy_utxo = spent_rows
            .iter()
            .find(|(u, _)| u.txid == deploy_txid && u.vout == 0)
            .map(|(u, _)| u.state)
            .unwrap();
        assert_eq!(deploy_utxo, handcash_storage::UtxoState::Spent);

        // Over-cap mint (400 more -> 700 + 400 = 1100 > 1000) refused.
        let overcap = mint_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "amount": "400" }),
            Some("handcash".into()),
        );
        assert_eq!(overcap.status, 400);
        assert!(overcap.body.contains("BNT_OVER_CAP"));

        // 3. Transfer 100 units from the newly minted UTXO (300) -> 100 to peer + 200 change.
        let peer_root = handcash_primitives::keys::SecretKeyBytes::random();
        let peer_ik = peer_root.public_key_hex().unwrap();
        let xfer_reply = transfer_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "recipient": peer_ik, "amount": "100" }),
            Some("handcash".into()),
        );
        assert_eq!(xfer_reply.status, 200, "transfer failed: {}", xfer_reply.body);
        let xfer_v: Value = serde_json::from_str(&xfer_reply.body).unwrap();
        let xfer_txid = xfer_v["txid"].as_str().unwrap().to_string();
        let (_, xfer_beef_bytes) = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &xfer_txid)
            .unwrap()
            .expect("xfer beef");
        let xfer_beef = handcash_bitcoin::beef::Beef::from_bytes(&xfer_beef_bytes).unwrap();
        for entry in xfer_beef.txs.values() {
            if let Some(ref tx) = entry.tx {
                txs_map.insert(tx.txid_hex().unwrap(), tx.clone());
            }
        }
        let xfer_tx = txs_map.get(&xfer_txid).cloned().unwrap();
        verify_bnt_tx_hop(&xfer_tx, &deploy_txid, 0, &verified_deploy, &txs_map)
            .expect("transfer hop must pass conservation & signature verification");

        // 4. Negative conservation & conjuring checks (`HC-S18-02`):
        // (a) Conjuring tokens from a non-asset input must FAIL.
        let mut conjured_tx = xfer_tx.clone();
        conjured_tx.inputs = vec![handcash_bitcoin::tx::TxInput {
            prev_txid: "ff".repeat(32),
            prev_vout: 0,
            unlocking_script: vec![0x51],
            sequence: 0xffff_ffff,
        }];
        let conj_err = verify_bnt_tx_hop(&conjured_tx, &deploy_txid, 0, &verified_deploy, &txs_map).unwrap_err();
        assert!(conj_err.contains("conjured"), "err={conj_err}");

        // (b) Non-conservation (inflating output amount from 100 to 101 without authority) must FAIL.
        let mut inflated_tx = xfer_tx.clone();
        let dummy_holder = peer_root.public_key_compressed().unwrap();
        inflated_tx.outputs[0].locking_script =
            bnt_held_lock(&asset_id, 101, &verified_deploy.fields, &dummy_holder).unwrap();
        let infl_err = verify_bnt_tx_hop(&inflated_tx, &deploy_txid, 0, &verified_deploy, &txs_map).unwrap_err();
        assert!(infl_err.contains("INVALID:"), "err={infl_err}");

        // (c) Inbound wire message without SPV BEEF must be rejected (`HC-S18-02`).
        let forged_wire = json!({
            "v": 1,
            "t": "transfer",
            "asset": asset_id,
            "deploy": format!("{deploy_txid}_0"),
            "senderIdentityKey": summary.identity_key,
            "outputs": [{ "vout": 0, "derivationPrefix": "p", "derivationSuffix": "s" }],
            "proof": { "v": 1, "subject": xfer_txid, "txs": [], "deploys": [] },
        })
        .to_string();
        let ingest_err = ingest_inbound_bnt_transfer_wire(
            &services,
            &summary,
            &deriver,
            &summary.identity_key,
            &forged_wire,
        )
        .unwrap_err();
        assert!(ingest_err.contains("missing BEEF SPV"), "err={ingest_err}");

        // 5. Burn remaining 200 units -> spends real held UTXO.
        let burn_reply = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "amount": "200" }),
            Some("handcash".into()),
        );
        assert_eq!(burn_reply.status, 200, "burn failed: {}", burn_reply.body);

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn end_to_end_ipt_issue_creates_real_beacon_and_retire_spends_beacon_or_fails_closed() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("w31-ipt-e2e");

        // 1. Issue countersigned IPT token -> creates real `iptbeacon` UTXO and issuer-signed deploy (`HC-S18-03`, `HC-S18-06`).
        let issue_reply = issue_countersigned_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "CIPT", "supply": "500" }),
            Some("handcash".into()),
        );
        assert_eq!(issue_reply.status, 200, "ipt issue failed: {}", issue_reply.body);
        let issue_v: Value = serde_json::from_str(&issue_reply.body).unwrap();
        let asset_id = issue_v["assetId"].as_str().unwrap().to_string();
        let deploy_txid = issue_v["txid"].as_str().unwrap().to_string();

        // Verify real `iptbeacon` UTXO exists in SQLite and matches deploy `bcn`.
        let beacons = services
            .engine
            .block_on(services.engine.list_utxos_by_basket(
                &summary.account_id,
                summary.generation,
                IPT_BEACON_BASKET.to_string(),
            ))
            .unwrap();
        assert_eq!(beacons.len(), 1, "expected 1 real iptbeacon UTXO");
        let beacon_txid = beacons[0].0.txid.clone();
        let ledger = load_ledger(&services, &summary);
        let deploy_rec = ledger.deploys.iter().find(|d| d.asset_id == asset_id).unwrap();
        assert_eq!(deploy_rec.fields.bcn.as_deref(), Some(format!("{beacon_txid}_0").as_str()));

        // Verify deploy tx passes BRC-255/253 `verify_bnt_deploy_tx` (signed by derived `ipt issuer` key).
        let (_, deploy_beef_bytes) = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &deploy_txid)
            .unwrap()
            .expect("ipt deploy beef");
        let deploy_beef = handcash_bitcoin::beef::Beef::from_bytes(&deploy_beef_bytes).unwrap();
        let mut txs_map: std::collections::HashMap<String, handcash_bitcoin::tx::Transaction> =
            std::collections::HashMap::new();
        for entry in deploy_beef.txs.values() {
            if let Some(ref tx) = entry.tx {
                txs_map.insert(tx.txid_hex().unwrap(), tx.clone());
            }
        }
        let deploy_tx = txs_map.get(&deploy_txid).cloned().unwrap();
        let verified_deploy = verify_bnt_deploy_tx(&deploy_tx, 0, &txs_map)
            .expect("IPT deploy must pass issuer-signed verification");

        // 2. Transfer 200 IPT units -> signed with derived `ipt issuer` key and passes `walk_bnt_ancestry`.
        let peer_root = handcash_primitives::keys::SecretKeyBytes::random();
        let peer_ik = peer_root.public_key_hex().unwrap();
        let xfer_reply = transfer_countersigned_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "recipient": peer_ik, "amount": "200" }),
            Some("handcash".into()),
        );
        assert_eq!(xfer_reply.status, 200, "ipt transfer failed: {}", xfer_reply.body);
        let xfer_v: Value = serde_json::from_str(&xfer_reply.body).unwrap();
        let xfer_txid = xfer_v["txid"].as_str().unwrap().to_string();
        let (_, xfer_beef_bytes) = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &xfer_txid)
            .unwrap()
            .expect("ipt xfer beef");
        let xfer_beef = handcash_bitcoin::beef::Beef::from_bytes(&xfer_beef_bytes).unwrap();
        for entry in xfer_beef.txs.values() {
            if let Some(ref tx) = entry.tx {
                txs_map.insert(tx.txid_hex().unwrap(), tx.clone());
            }
        }
        let walked = walk_bnt_ancestry(&xfer_txid, &deploy_txid, 0, &txs_map)
            .expect("IPT transfer must pass full BRC-255/253 ancestry walk");
        assert_eq!(walked.asset_id, verified_deploy.asset_id);

        // 3. Retire IPT -> MUST spend the real `iptbeacon` UTXO (`beacon_txid.0`) (`HC-S18-06`).
        let retire_reply = retire_countersigned_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id }),
            Some("handcash".into()),
        );
        assert_eq!(retire_reply.status, 200, "ipt retire failed: {}", retire_reply.body);
        let retire_v: Value = serde_json::from_str(&retire_reply.body).unwrap();
        let retire_txid = retire_v["txid"].as_str().unwrap().to_string();
        let (_, retire_beef_bytes) = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &retire_txid)
            .unwrap()
            .expect("ipt retire beef");
        let retire_beef = handcash_bitcoin::beef::Beef::from_bytes(&retire_beef_bytes).unwrap();
        let retire_tx = retire_beef.find_tx(&retire_txid).unwrap();
        assert_eq!(retire_tx.inputs[0].prev_txid, beacon_txid);
        assert_eq!(retire_tx.inputs[0].prev_vout, 0);

        // 4. Negative: retiring an IPT whose beacon UTXO is absent MUST fail closed (never forge retirement).
        let fake_bcn = format!("{}_0", "de".repeat(32));
        let missing_beacon_issue = issue_countersigned_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "NOBCN", "supply": "10", "bcn": fake_bcn }),
            Some("handcash".into()),
        );
        assert_eq!(missing_beacon_issue.status, 200);
        let nobcn_id = serde_json::from_str::<Value>(&missing_beacon_issue.body).unwrap()["assetId"]
            .as_str()
            .unwrap()
            .to_string();
        // Clear all iptbeacon utxos to simulate missing beacon.
        for (u, _) in services
            .engine
            .block_on(services.engine.list_utxos_by_basket(
                &summary.account_id,
                summary.generation,
                IPT_BEACON_BASKET.to_string(),
            ))
            .unwrap()
        {
            let mut spent_u = u;
            spent_u.state = handcash_storage::UtxoState::Spent;
            let _ = services.engine.block_on(services.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                spent_u,
                None,
            ));
        }
        let fail_retire = retire_countersigned_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": nobcn_id }),
            Some("handcash".into()),
        );
        assert_eq!(fail_retire.status, 400);
        assert!(fail_retire.body.contains("BNT_NOT_HELD"), "body={}", fail_retire.body);

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn self_send_bnt_and_ipt_tokens_record_both_sent_and_received_activity() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("self-send-token-act");
        let mut patch_rx = services.subscribe_patches();

        // 1. Issue open BNT token (1000 units, dec 2) and send 250 units to self.
        let issue = issue_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "SELF", "supply": "1000", "dec": 2 }),
            Some("handcash".into()),
        );
        assert_eq!(issue.status, 200, "issue failed: {}", issue.body);
        let asset_id = serde_json::from_str::<Value>(&issue.body).unwrap()["assetId"]
            .as_str()
            .unwrap()
            .to_string();
        let _ = patch_rx.borrow_and_update();

        let self_xfer = transfer_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "recipient": summary.identity_key, "amount": "250" }),
            Some("handcash".into()),
        );
        assert_eq!(self_xfer.status, 200, "self transfer failed: {}", self_xfer.body);
        let self_txid = serde_json::from_str::<Value>(&self_xfer.body).unwrap()["txid"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(patch_rx.has_changed().unwrap_or(false), "self-send must bump snapshot patch");

        let snap = services.read_snapshot();
        let rows_for_tx: Vec<_> = snap
            .activity
            .iter()
            .filter(|r| r.txid.as_deref() == Some(self_txid.as_str()))
            .collect();
        assert_eq!(
            rows_for_tx.len(),
            2,
            "expected both Sent and Received activity rows for self-sent token, got: {:?}",
            rows_for_tx
                .iter()
                .map(|r| (&r.activity_id, &r.direction, &r.kind, &r.title, snap.activity_meta.get(&r.activity_id).and_then(|m| m.method.as_deref())))
                .collect::<Vec<_>>()
        );
        let out_row = rows_for_tx
            .iter()
            .find(|r| r.direction == "out")
            .expect("missing outgoing send-token row");
        let in_row = rows_for_tx
            .iter()
            .find(|r| r.direction == "in")
            .expect("missing incoming receive-token row");
        assert_eq!(
            snap.activity_meta.get(&out_row.activity_id).and_then(|m| m.method.as_deref()),
            Some("send-token")
        );
        assert_eq!(
            snap.activity_meta.get(&in_row.activity_id).and_then(|m| m.method.as_deref()),
            Some("receive-token")
        );
        assert_eq!(
            crate::activity_display::activity_row_title(out_row, snap.activity_meta.get(&out_row.activity_id)),
            "Sent 2.5 SELF"
        );
        assert_eq!(
            crate::activity_display::activity_row_title(in_row, snap.activity_meta.get(&in_row.activity_id)),
            "Received 2.5 SELF"
        );
        assert!(in_row.sort_ts_ms >= out_row.sort_ts_ms);
        let self_asset = snap
            .bnt_assets
            .iter()
            .find(|a| a.asset_id == asset_id)
            .expect("SELF asset in snapshot");
        assert_eq!(self_asset.balance, "1000");

        // 2. Peer send must only record the outgoing row (no self-receive).
        let peer_ik = handcash_primitives::keys::SecretKeyBytes::random()
            .public_key_hex()
            .unwrap();
        let peer_xfer = transfer_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": asset_id, "recipient": peer_ik, "amount": "100" }),
            Some("handcash".into()),
        );
        assert_eq!(peer_xfer.status, 200, "peer transfer failed: {}", peer_xfer.body);
        let peer_txid = serde_json::from_str::<Value>(&peer_xfer.body).unwrap()["txid"]
            .as_str()
            .unwrap()
            .to_string();
        let snap2 = services.read_snapshot();
        let peer_rows: Vec<_> = snap2
            .activity
            .iter()
            .filter(|r| r.txid.as_deref() == Some(peer_txid.as_str()))
            .collect();
        assert_eq!(peer_rows.len(), 1, "peer send should only have outgoing row");
        assert_eq!(peer_rows[0].direction, "out");

        // 3. Countersigned IPT self-send also records both Sent and Received rows.
        let ipt_issue = issue_countersigned_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "SIPT", "supply": "500" }),
            Some("handcash".into()),
        );
        assert_eq!(ipt_issue.status, 200, "ipt issue failed: {}", ipt_issue.body);
        let ipt_id = serde_json::from_str::<Value>(&ipt_issue.body).unwrap()["assetId"]
            .as_str()
            .unwrap()
            .to_string();
        let ipt_self = transfer_countersigned_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": ipt_id, "recipient": summary.identity_key, "amount": "50" }),
            Some("handcash".into()),
        );
        assert_eq!(ipt_self.status, 200, "ipt self transfer failed: {}", ipt_self.body);
        let ipt_txid = serde_json::from_str::<Value>(&ipt_self.body).unwrap()["txid"]
            .as_str()
            .unwrap()
            .to_string();
        let snap3 = services.read_snapshot();
        let ipt_rows: Vec<_> = snap3
            .activity
            .iter()
            .filter(|r| r.txid.as_deref() == Some(ipt_txid.as_str()))
            .collect();
        assert_eq!(
            ipt_rows.len(),
            2,
            "expected both Sent and Received activity rows for self-sent IPT token, got: {:?}",
            ipt_rows
                .iter()
                .map(|r| (&r.activity_id, &r.direction, &r.kind, &r.title))
                .collect::<Vec<_>>()
        );
        assert!(ipt_rows.iter().any(|r| r.direction == "out"));
        assert!(ipt_rows.iter().any(|r| r.direction == "in"));

        // 4. Open BNT item self-send records both send-collectable and receive-collectable.
        let item_issue = issue_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "kind": "item", "name": "Compass" }),
            Some("handcash".into()),
        );
        assert_eq!(item_issue.status, 200, "item issue failed: {}", item_issue.body);
        let item_id = serde_json::from_str::<Value>(&item_issue.body).unwrap()["assetId"]
            .as_str()
            .unwrap()
            .to_string();
        let item_self = transfer_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": item_id, "recipient": summary.identity_key, "amount": "1" }),
            Some("handcash".into()),
        );
        assert_eq!(item_self.status, 200, "item self transfer failed: {}", item_self.body);
        let item_txid = serde_json::from_str::<Value>(&item_self.body).unwrap()["txid"]
            .as_str()
            .unwrap()
            .to_string();
        let snap4 = services.read_snapshot();
        let item_rows: Vec<_> = snap4
            .activity
            .iter()
            .filter(|r| r.txid.as_deref() == Some(item_txid.as_str()))
            .collect();
        assert_eq!(item_rows.len(), 2, "expected Sent and Received rows for self-sent BNT item");
        assert!(item_rows.iter().any(|r| r.direction == "out" && snap4.activity_meta.get(&r.activity_id).and_then(|m| m.method.as_deref()) == Some("send-collectable")));
        assert!(item_rows.iter().any(|r| r.direction == "in" && snap4.activity_meta.get(&r.activity_id).and_then(|m| m.method.as_deref()) == Some("receive-collectable")));

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ipt_wire_parse_and_signed_decisions_reject_tampering() {
        let acceptor_root = handcash_primitives::keys::SecretKeyBytes::random();
        let acceptor_ik = acceptor_root.public_key_hex().unwrap();
        let acceptor_deriver = KeyDeriver::new(acceptor_root);
        let wrong_ik = handcash_primitives::keys::SecretKeyBytes::random().public_key_hex().unwrap();
        let asset = format!("{}_0", "ab".repeat(32));
        let req_id = "cd".repeat(32);

        // 1. Signed refusal & cancellation decisions verify only against exact fields and acceptor key.
        let ref_sig = sign_ipt_decision(&acceptor_deriver, "refused", &asset, &req_id, "spent").unwrap();
        assert!(verify_ipt_decision("refused", &asset, &req_id, "spent", &ref_sig, &acceptor_ik));
        assert!(!verify_ipt_decision("refused", &asset, &req_id, "policy", &ref_sig, &acceptor_ik));
        assert!(!verify_ipt_decision("refused", &asset, &req_id, "spent", &ref_sig, &wrong_ik));
        assert!(!verify_ipt_decision("cancelled", &asset, &req_id, "", &ref_sig, &acceptor_ik));

        let cancel_sig = sign_ipt_decision(&acceptor_deriver, "cancelled", &asset, &req_id, "").unwrap();
        assert!(verify_ipt_decision("cancelled", &asset, &req_id, "", &cancel_sig, &acceptor_ik));
        assert!(!verify_ipt_decision("cancelled", &asset, &"ef".repeat(32), "", &cancel_sig, &acceptor_ik));

        // 2. Signed fee terms verify only against exact fee/script/validUntil.
        let terms = sign_ipt_terms(&acceptor_deriver, &asset, "250", "76a914", 1_900_000_000).unwrap();
        assert!(verify_ipt_terms(&terms, &acceptor_ik));
        assert!(!verify_ipt_terms(&terms, &wrong_ik));
        let mut tampered_terms = terms.clone();
        tampered_terms.fee = "251".to_string();
        assert!(!verify_ipt_terms(&tampered_terms, &acceptor_ik));

        // 3. Wire parser accepts canonical messages and rejects malformed/adversarial inputs.
        let valid_ref = serde_json::to_string(&IptWireMessage::Refused {
            v: 1,
            asset: asset.clone(),
            request: req_id.clone(),
            reason: "spent".to_string(),
            terms: Some(terms),
            signature: ref_sig,
        }).unwrap();
        assert!(matches!(parse_ipt_wire(&valid_ref), Some(IptWireMessage::Refused { .. })));
        // Wrong version
        assert!(parse_ipt_wire(&valid_ref.replace("\"v\":1", "\"v\":2")).is_none());
        // Unknown refusal reason
        assert!(parse_ipt_wire(&valid_ref.replace("\"spent\"", "\"invented\"")).is_none());
        // Oversized wire rejected
        let giant = "a".repeat(MAX_IPT_WIRE_BYTES + 16);
        assert!(parse_ipt_wire(&giant).is_none());
    }

    #[test]
    fn ipt_remote_singleton_countersign_end_to_end_and_adversarial_defenses() {
        let (dir_iss, svc_iss, sum_iss, drv_iss) = seed_test_funding_wallet("ipt-m2-remote-iss");
        let (dir_hld, svc_hld, sum_hld, drv_hld) = seed_test_funding_wallet("ipt-m2-remote-hld");
        let peer_root = handcash_primitives::keys::SecretKeyBytes::random();
        let peer_ik = peer_root.public_key_hex().unwrap();
        let peer2_ik = handcash_primitives::keys::SecretKeyBytes::random().public_key_hex().unwrap();

        // 1. Issuer issues a countersigned IPT token (1000 M2PT) and sends 400 to Holder.
        let iss_rep = issue_countersigned_asset(
            &svc_iss,
            &sum_iss,
            &drv_iss,
            &json!({ "kind": "token", "sym": "M2PT", "supply": "1000" }),
            Some("handcash".into()),
        );
        assert_eq!(iss_rep.status, 200, "issue failed: {}", iss_rep.body);
        let asset_id = serde_json::from_str::<Value>(&iss_rep.body).unwrap()["assetId"].as_str().unwrap().to_string();
        let xfer_to_hld = transfer_countersigned_asset(
            &svc_iss,
            &sum_iss,
            &drv_iss,
            &json!({ "assetId": asset_id, "recipient": sum_hld.identity_key, "amount": "400" }),
            Some("handcash".into()),
        );
        assert_eq!(xfer_to_hld.status, 200, "seed transfer failed: {}", xfer_to_hld.body);
        let seed_txid = serde_json::from_str::<Value>(&xfer_to_hld.body).unwrap()["txid"].as_str().unwrap().to_string();

        // Deliver the issuer->holder output into Holder's ledger/AccountStore via BRC-253 §10 Transfer wire.
        let iss_ledger = load_ledger(&svc_iss, &sum_iss);
        let deploy = iss_ledger.deploys.iter().find(|d| d.asset_id == asset_id).unwrap().clone();
        let (_, seed_beef_bytes) = svc_iss
            .engine
            .get_tx_source_bytes(&sum_iss.account_id, sum_iss.generation, &seed_txid)
            .unwrap()
            .expect("seed beef");
        let seed_beef = handcash_bitcoin::beef::Beef::from_bytes(&seed_beef_bytes).unwrap();
        let seed_tx = seed_beef.find_tx(&seed_txid).unwrap();
        let out0 = &seed_tx.outputs[0];
        // Seed Holder's ledger with the known deploy and verified output0 (matching real derived holder key).
        // Extract prefix/suffix by deriving fresh for a controlled transfer OR reading from issuer activity:
        // Even cleaner: construct a fresh self-owned held output for Holder directly from seed_tx?
        // Wait: issuer already signed seed_tx to Holder with fresh_derivation("ipt-pay"); let's inspect
        // the exact output script and create a second deterministic transfer or seed directly.
        // Actually, issuer holds 600 remaining; let's verify Holder can hold a deterministically derived UTXO
        // by transferring 400 from Issuer -> Holder with known prefix/suffix via real EF!
        let (pref_h, suff_h) = ("aXB0LWhvbGRlci1wcmVmaXg=".to_string(), "aXB0LWhvbGRlci1zdWZmaXg=".to_string());
        let hld_pub = derive_holder_pub(&drv_hld, BntMode::Countersign, &pref_h, &suff_h, None).unwrap();
        let script_aid = bnt_asset_id(&deploy.txid, deploy.vout as u8).unwrap();
        let hld_script = bnt_held_lock(&script_aid, 400, &deploy.fields, &hld_pub).unwrap();
        let hld_txid = "42".repeat(32);
        let _ = out0;
        let _ = update_ledger(&svc_hld, &sum_hld, |led| {
            led.deploys.push(deploy.clone());
            led.rows.push(StoredBntRow {
                outpoint: format!("{hld_txid}.0"),
                txid: hld_txid.clone(),
                vout: 0,
                satoshis: 1,
                asset_id: asset_id.clone(),
                basket: "iptft".to_string(),
                form: "held".to_string(),
                amount: 400,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&hld_script),
                derivation_prefix: pref_h.clone(),
                derivation_suffix: suff_h.clone(),
                spent: false,
            });
            Ok(())
        });

        // Verify Holder snapshot shows IPT badges (`live`, `issuer-accepted`, `ipt_is_issuer == false`).
        let snap_before = read_bnt_assets_for_snapshot(&svc_hld, &sum_hld);
        let hld_asset_before = snap_before.iter().find(|a| a.asset_id == asset_id).unwrap();
        assert_eq!(hld_asset_before.ipt_phase.as_deref(), Some("live"));
        assert_eq!(hld_asset_before.ipt_status.as_deref(), Some("issuer-accepted"));
        assert_eq!(hld_asset_before.ipt_pending_count, 0);
        assert!(!hld_asset_before.ipt_is_issuer);

        // 2. Holder initiates non-issuer IPT transfer (150 M2PT to peer_ik) -> durable pending proposal.
        let prop_rep = transfer_countersigned_asset(
            &svc_hld,
            &sum_hld,
            &drv_hld,
            &json!({ "assetId": asset_id, "recipient": peer_ik, "amount": "150" }),
            Some("handcash".into()),
        );
        assert_eq!(prop_rep.status, 200, "proposal failed: {}", prop_rep.body);
        let prop_v: Value = serde_json::from_str(&prop_rep.body).unwrap();
        assert_eq!(prop_v["status"].as_str(), Some("proposal"));
        let req_id = prop_v["requestId"].as_str().unwrap().to_string();
        let pending_list = load_pending_ipt_proposals(&svc_hld, &sum_hld);
        let pending = pending_list.iter().find(|p| p.request_id == req_id).unwrap().clone();
        assert_eq!(pending.status, "pending");

        // Snapshot must now show `proposal-pending` with `ipt_pending_count == 1`.
        let snap_pend = read_bnt_assets_for_snapshot(&svc_hld, &sum_hld);
        let hld_asset_pend = snap_pend.iter().find(|a| a.asset_id == asset_id).unwrap();
        assert_eq!(hld_asset_pend.ipt_status.as_deref(), Some("proposal-pending"));
        assert_eq!(hld_asset_pend.ipt_pending_count, 1);

        // 3. Adversarial A: Forged Refused message from non-issuer must be rejected (`Invalid`).
        let attacker_root = handcash_primitives::keys::SecretKeyBytes::random();
        let attacker_ik = attacker_root.public_key_hex().unwrap();
        let attacker_drv = KeyDeriver::new(attacker_root);
        let forged_ref_sig = sign_ipt_decision(&attacker_drv, "refused", &asset_id, &req_id, "frozen").unwrap();
        let forged_ref_json = serde_json::to_string(&IptWireMessage::Refused {
            v: 1,
            asset: asset_id.clone(),
            request: req_id.clone(),
            reason: "frozen".to_string(),
            terms: None,
            signature: forged_ref_sig,
        }).unwrap();
        let (out_bad_ref, _) = handle_inbound_ipt_wire_with_replies(&svc_hld, &sum_hld, &drv_hld, &attacker_ik, &forged_ref_json);
        assert_eq!(out_bad_ref, IptInboundOutcome::Invalid);
        assert_eq!(load_pending_ipt_proposals(&svc_hld, &sum_hld)[0].status, "pending");

        // 4. Adversarial B: Forged Accepted message with wrong issuer signature must be rejected (`Invalid`).
        let forged_acc_json = serde_json::to_string(&IptWireMessage::Accepted {
            v: 1,
            asset: asset_id.clone(),
            request: req_id.clone(),
            ef: pending.proposal_ef_b64.clone(), // unsigned by issuer, missing fee input
            beef: None,
        }).unwrap();
        let (out_bad_acc, _) = handle_inbound_ipt_wire_with_replies(&svc_hld, &sum_hld, &drv_hld, &sum_iss.identity_key, &forged_acc_json);
        assert_eq!(out_bad_acc, IptInboundOutcome::Invalid);
        assert_eq!(load_pending_ipt_proposals(&svc_hld, &sum_hld)[0].status, "pending");

        // 5. Remote Issuer receives Holder's Request wire -> validates, reserves durably, funds & countersigns!
        let req_wire_json = serde_json::to_string(&IptWireMessage::Request {
            v: 1,
            asset: asset_id.clone(),
            ef: pending.proposal_ef_b64.clone(),
            recipients: pending.recipients.clone(),
            funding: None,
            beef: None,
        }).unwrap();
        let (iss_out, iss_replies) = handle_inbound_ipt_wire_with_replies(&svc_iss, &sum_iss, &drv_iss, &sum_hld.identity_key, &req_wire_json);
        assert_eq!(iss_out, IptInboundOutcome::Handled);
        let accepted_reply = iss_replies
            .iter()
            .find(|(to, m)| to == &sum_hld.identity_key.to_ascii_lowercase() && matches!(m, IptWireMessage::Accepted { .. }))
            .expect("issuer must reply with Accepted to holder");
        // Issuer must also produce §10 Transfer delivery to peer_ik.
        assert!(iss_replies.iter().any(|(to, m)| to == &peer_ik && matches!(m, IptWireMessage::Transfer { .. })));

        // 6. Adversarial C (Double-spend / Accept-once): Holder submits a conflicting Request spending the SAME input!
        let conflict_prop = transfer_countersigned_asset(
            &svc_hld,
            &sum_hld,
            &drv_hld,
            &json!({ "assetId": asset_id, "recipient": peer2_ik, "amount": "200" }),
            Some("handcash".into()),
        );
        assert_eq!(conflict_prop.status, 200);
        let conflict_req_id = serde_json::from_str::<Value>(&conflict_prop.body).unwrap()["requestId"].as_str().unwrap().to_string();
        let conflict_pending = load_pending_ipt_proposals(&svc_hld, &sum_hld)
            .into_iter()
            .find(|p| p.request_id == conflict_req_id)
            .unwrap();
        let conflict_req_json = serde_json::to_string(&IptWireMessage::Request {
            v: 1,
            asset: asset_id.clone(),
            ef: conflict_pending.proposal_ef_b64.clone(),
            recipients: conflict_pending.recipients.clone(),
            funding: None,
            beef: None,
        }).unwrap();
        let (ds_out, ds_replies) = handle_inbound_ipt_wire_with_replies(&svc_iss, &sum_iss, &drv_iss, &sum_hld.identity_key, &conflict_req_json);
        assert_eq!(ds_out, IptInboundOutcome::Handled);
        match &ds_replies[0].1 {
            IptWireMessage::Refused { reason, signature, request, .. } => {
                assert_eq!(reason, "spent");
                assert_eq!(request, &conflict_req_id);
                assert!(verify_ipt_decision("refused", &asset_id, request, reason, signature, &sum_iss.identity_key));
            }
            other => panic!("expected signed Refused(spent) for double-spend, got {:?}", other),
        }

        // 7. Adversarial D (Cancel after accept): Issuer must replay Accepted, never Cancelled!
        let cancel_json = serde_json::to_string(&IptWireMessage::Cancel {
            v: 1,
            asset: asset_id.clone(),
            request: req_id.clone(),
        }).unwrap();
        let (can_out, can_replies) = handle_inbound_ipt_wire_with_replies(&svc_iss, &sum_iss, &drv_iss, &sum_hld.identity_key, &cancel_json);
        assert_eq!(can_out, IptInboundOutcome::Handled);
        assert!(matches!(can_replies[0].1, IptWireMessage::Accepted { .. }), "cancel after sign must return Accepted");

        // 8. Holder processes Issuer's Accepted reply -> cryptographically validates & finalizes!
        let accepted_json = serde_json::to_string(&accepted_reply.1).unwrap();
        let (hld_acc_out, _) = handle_inbound_ipt_wire_with_replies(&svc_hld, &sum_hld, &drv_hld, &sum_iss.identity_key, &accepted_json);
        assert_eq!(hld_acc_out, IptInboundOutcome::Handled);
        let final_pending = load_pending_ipt_proposals(&svc_hld, &sum_hld)
            .into_iter()
            .find(|p| p.request_id == req_id)
            .unwrap();
        assert_eq!(final_pending.status, "accepted");
        assert!(final_pending.txid.as_ref().is_some_and(|t| t.len() == 64));
        // Holder's remaining balance must be 250 (400 - 150 change).
        let snap_after = read_bnt_assets_for_snapshot(&svc_hld, &sum_hld);
        let hld_after = snap_after.iter().find(|a| a.asset_id == asset_id).unwrap();
        assert_eq!(hld_after.balance, "250");

        svc_iss.lock();
        svc_hld.lock();
        let _ = std::fs::remove_dir_all(&dir_iss);
        let _ = std::fs::remove_dir_all(&dir_hld);
    }

    #[test]
    fn ipt_shared_m_of_n_multisig_countersign_end_to_end_and_adversarial() {
        let (dir_hld, svc_hld, sum_hld, drv_hld) = seed_test_funding_wallet("ipt-m2-msig-hld");
        let (dir_i1, svc_i1, sum_i1, drv_i1) = seed_test_funding_wallet("ipt-m2-msig-i1");
        let (dir_i2, svc_i2, sum_i2, drv_i2) = seed_test_funding_wallet("ipt-m2-msig-i2");
        let iss3_ik = handcash_primitives::keys::SecretKeyBytes::random().public_key_hex().unwrap();
        let peer_ik = handcash_primitives::keys::SecretKeyBytes::random().public_key_hex().unwrap();

        // Build a 2-of-3 shared-issuer IPT deploy descriptor.
        let rel_hash = encode_hex(&hash160(&[0x77u8; 32]));
        let bcn_op = format!("{}_0", "88".repeat(32));
        let validated = validate_issue_countersigned_args(
            &json!({
                "kind": "token",
                "sym": "MSIG",
                "supply": "500",
                "iss": [sum_i1.identity_key, sum_i2.identity_key, iss3_ik],
                "m": 2,
                "bcn": bcn_op,
                "rel": rel_hash,
            }),
            &sum_i1.identity_key,
        )
        .expect("valid 2-of-3 IPT deploy");
        let deploy_txid = "99".repeat(32);
        let script_aid = bnt_asset_id(&deploy_txid, 0).unwrap();
        let deploy = StoredBntDeploy {
            asset_id: script_aid.clone(),
            txid: deploy_txid,
            vout: 0,
            fields: validated.fields,
            supply: 500,
            created_at_ms: now_ms(),
            countersigned: true,
            phase: Some("active".to_string()),
            release_custody: Some("issuer-only".to_string()),
        };
        // Register deploy in both issuers and seed Holder with 500 units.
        for (svc, sum) in [(&svc_i1, &sum_i1), (&svc_i2, &sum_i2)] {
            let _ = update_ledger(svc, sum, |led| {
                led.deploys.push(deploy.clone());
                Ok(())
            });
        }
        let (pref, suff) = ("bXNpZy1wcmVmaXg=".to_string(), "bXNpZy1zdWZmaXg=".to_string());
        let hld_pub = derive_holder_pub(&drv_hld, BntMode::Countersign, &pref, &suff, None).unwrap();
        let hld_script = bnt_held_lock(&script_aid, 500, &deploy.fields, &hld_pub).unwrap();
        let utxo_txid = "aa".repeat(32);
        let _ = update_ledger(&svc_hld, &sum_hld, |led| {
            led.deploys.push(deploy.clone());
            led.rows.push(StoredBntRow {
                outpoint: format!("{utxo_txid}.0"),
                txid: utxo_txid.clone(),
                vout: 0,
                satoshis: 1,
                asset_id: script_aid.clone(),
                basket: "iptft".to_string(),
                form: "held".to_string(),
                amount: 500,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&hld_script),
                derivation_prefix: pref,
                derivation_suffix: suff,
                spent: false,
            });
            Ok(())
        });

        // Holder builds sender-funded proposal (auto-selected for m=2 shared-issuer).
        let prop_rep = transfer_countersigned_asset(
            &svc_hld,
            &sum_hld,
            &drv_hld,
            &json!({ "assetId": script_aid, "recipient": peer_ik, "amount": "200" }),
            Some("handcash".into()),
        );
        assert_eq!(prop_rep.status, 200, "msig proposal failed: {}", prop_rep.body);
        let req_id = serde_json::from_str::<Value>(&prop_rep.body).unwrap()["requestId"].as_str().unwrap().to_string();
        let pending = load_pending_ipt_proposals(&svc_hld, &sum_hld).into_iter().find(|p| p.request_id == req_id).unwrap();
        let req_wire_json = serde_json::to_string(&IptWireMessage::Request {
            v: 1,
            asset: script_aid.clone(),
            ef: pending.proposal_ef_b64.clone(),
            recipients: pending.recipients.clone(),
            funding: Some("sender".to_string()),
            beef: None,
        }).unwrap();

        // Issuer 1 cosigns.
        let (o1, r1) = handle_inbound_ipt_wire_with_replies(&svc_i1, &sum_i1, &drv_i1, &sum_hld.identity_key, &req_wire_json);
        assert_eq!(o1, IptInboundOutcome::Handled);
        let cosig1_json = serde_json::to_string(&r1[0].1).unwrap();
        assert!(matches!(r1[0].1, IptWireMessage::Cosigned { .. }));

        // Issuer 2 cosigns.
        let (o2, r2) = handle_inbound_ipt_wire_with_replies(&svc_i2, &sum_i2, &drv_i2, &sum_hld.identity_key, &req_wire_json);
        assert_eq!(o2, IptInboundOutcome::Handled);
        let cosig2_json = serde_json::to_string(&r2[0].1).unwrap();

        // Holder ingests cosig 1 -> still pending (1 < m=2).
        let (h1, _) = handle_inbound_ipt_wire_with_replies(&svc_hld, &sum_hld, &drv_hld, &sum_i1.identity_key, &cosig1_json);
        assert_eq!(h1, IptInboundOutcome::Handled);
        assert_eq!(load_pending_ipt_proposals(&svc_hld, &sum_hld)[0].status, "pending");

        // Adversarial: duplicate cosig from Issuer 1 MUST NOT satisfy m=2 quorum!
        let (h1_dup, _) = handle_inbound_ipt_wire_with_replies(&svc_hld, &sum_hld, &drv_hld, &sum_i1.identity_key, &cosig1_json);
        assert_eq!(h1_dup, IptInboundOutcome::Handled);
        assert_eq!(load_pending_ipt_proposals(&svc_hld, &sum_hld)[0].status, "pending");

        // Adversarial: forged cosig from non-issuer MUST be rejected (`Invalid`).
        let attacker_ik = handcash_primitives::keys::SecretKeyBytes::random().public_key_hex().unwrap();
        let (h_bad, _) = handle_inbound_ipt_wire_with_replies(&svc_hld, &sum_hld, &drv_hld, &attacker_ik, &cosig2_json);
        assert_eq!(h_bad, IptInboundOutcome::Invalid);

        // Holder ingests cosig 2 -> reaches quorum m=2, assembles OP_CHECKMULTISIG tx, verifies & finalizes!
        let (h2, _) = handle_inbound_ipt_wire_with_replies(&svc_hld, &sum_hld, &drv_hld, &sum_i2.identity_key, &cosig2_json);
        assert_eq!(h2, IptInboundOutcome::Handled);
        let done = load_pending_ipt_proposals(&svc_hld, &sum_hld).into_iter().find(|p| p.request_id == req_id).unwrap();
        assert_eq!(done.status, "accepted");
        assert!(done.txid.as_ref().is_some_and(|t| t.len() == 64));
        let snap = read_bnt_assets_for_snapshot(&svc_hld, &sum_hld);
        assert_eq!(snap.iter().find(|a| a.asset_id == script_aid).unwrap().balance, "300");

        svc_hld.lock();
        svc_i1.lock();
        svc_i2.lock();
        let _ = std::fs::remove_dir_all(&dir_hld);
        let _ = std::fs::remove_dir_all(&dir_i1);
        let _ = std::fs::remove_dir_all(&dir_i2);
    }

    #[test]
    fn ipt_beacon_renewal_silence_phase_and_custodian_release_claim_walk() {
        // 1. Pure BRC-253 §9 phase projection tests.
        let sil = BNT_MIN_SILENCE_SECONDS;
        assert_eq!(ipt_phase_of(&[], sil, 1_000_000), IptPhase::Unknown);
        assert_eq!(
            ipt_phase_of(&[IptBeaconObservation { mined_at: Some(1_000), retired: false, released: false }], sil - 1, 1_100),
            IptPhase::Unknown
        );
        assert_eq!(
            ipt_phase_of(&[IptBeaconObservation { mined_at: None, retired: false, released: false }], sil, 1_000_000),
            IptPhase::Unknown
        );
        assert_eq!(
            ipt_phase_of(&[IptBeaconObservation { mined_at: Some(1_000_000), retired: false, released: false }], sil, 1_000_000 + sil),
            IptPhase::Live
        );
        // Exceeded silence window -> Ended
        assert_eq!(
            ipt_phase_of(&[IptBeaconObservation { mined_at: Some(1_000_000), retired: false, released: false }], sil, 1_000_000 + sil + 1),
            IptPhase::Ended
        );
        // Released at final hop -> Released; released mid-chain -> Unknown
        assert_eq!(
            ipt_phase_of(
                &[
                    IptBeaconObservation { mined_at: Some(1_000), retired: false, released: false },
                    IptBeaconObservation { mined_at: Some(2_000), retired: false, released: true },
                ],
                sil,
                3_000
            ),
            IptPhase::Released
        );
        assert_eq!(
            ipt_phase_of(
                &[
                    IptBeaconObservation { mined_at: Some(1_000), retired: false, released: true },
                    IptBeaconObservation { mined_at: Some(2_000), retired: false, released: false },
                ],
                sil,
                3_000
            ),
            IptPhase::Unknown
        );

        // 2. Hash-release IPT: issue -> renew beacon -> release beacon -> verify chain -> claim!
        let (dir, svc, sum, drv) = seed_test_funding_wallet("ipt-m2-beacon-hash");
        let secret = [0x5au8; 32];
        let rel_hex = encode_hex(&hash160(&secret));
        let iss_rep = issue_countersigned_asset(
            &svc,
            &sum,
            &drv,
            &json!({ "kind": "token", "sym": "HREL", "supply": "300", "rel": rel_hex }),
            Some("handcash".into()),
        );
        assert_eq!(iss_rep.status, 200, "hash ipt issue failed: {}", iss_rep.body);
        let asset_id = serde_json::from_str::<Value>(&iss_rep.body).unwrap()["assetId"].as_str().unwrap().to_string();
        let deploy = load_ledger(&svc, &sum).deploys.into_iter().find(|d| d.asset_id == asset_id).unwrap();
        let genesis_bcn = deploy.fields.bcn.clone().unwrap();
        let genesis_txid = genesis_bcn.split('_').next().unwrap().to_string();

        // Renew live beacon -> spends genesis beacon via OP_1 and advances tip!
        let renew_rep = renew_ipt_beacon(&svc, &sum, &drv, &json!({ "assetId": asset_id }), Some("handcash".into()));
        assert_eq!(renew_rep.status, 200, "beacon renew failed: {}", renew_rep.body);
        let renew_v: Value = serde_json::from_str(&renew_rep.body).unwrap();
        let renew_txid = renew_v["txid"].as_str().unwrap().to_string();
        assert_eq!(renew_v["phase"].as_str(), Some("live"));
        assert_ne!(renew_txid, genesis_txid);

        // Spend renewed beacon via OP_0 hash-release branch.
        let rel_rep = release_ipt_beacon(
            &svc,
            &sum,
            &drv,
            &json!({ "assetId": asset_id, "releaseSecret": encode_hex(&secret) }),
            Some("handcash".into()),
        );
        assert_eq!(rel_rep.status, 200, "beacon release failed: {}", rel_rep.body);
        let rel_txid = serde_json::from_str::<Value>(&rel_rep.body).unwrap()["txid"].as_str().unwrap().to_string();

        // Collect the real 3-tx beacon chain [genesis, renew, release] from engine storage.
        let mut chain_txs = Vec::new();
        let mut chain_hex = Vec::new();
        for tid in [&genesis_txid, &renew_txid, &rel_txid] {
            let (_, bytes) = svc.engine.get_tx_source_bytes(&sum.account_id, sum.generation, tid).unwrap().unwrap();
            let beef = handcash_bitcoin::beef::Beef::from_bytes(&bytes).unwrap();
            let tx = beef.find_tx(tid).unwrap().clone();
            chain_hex.push(encode_hex(&tx.to_bytes().unwrap()));
            chain_txs.push(tx);
        }
        // Adversarial: unmined release MUST fail closed (BRC-253 §11.6)!
        let unmined_err = verify_ipt_beacon_release_chain(&deploy.fields, &chain_txs, false).unwrap_err();
        assert_eq!(unmined_err.code(), "BNT_UNMINED_RELEASE");
        // Mined release MUST succeed and return exact secret!
        let proof = verify_ipt_beacon_release_chain(&deploy.fields, &chain_txs, true).expect("valid mined hash release chain");
        match proof {
            IptReleaseProof::HashSecret(s) => assert_eq!(s, secret.to_vec()),
            _ => panic!("expected HashSecret proof"),
        }
        // Adversarial (BRC-253 §11.6): caller-supplied `minedRelease: true` boolean MUST NOT bypass Merkle proof verification!
        let forged_bool_claim = claim_released_ipt_asset(
            &svc,
            &sum,
            &drv,
            &json!({ "assetId": asset_id, "amount": "100", "beaconChain": chain_hex, "minedRelease": true }),
            Some("handcash".into()),
        );
        assert_eq!(forged_bool_claim.status, 400);
        assert!(forged_bool_claim.body.contains("BNT_UNMINED_RELEASE"), "unexpected: {}", forged_bool_claim.body);

        // Cryptographic BUMP verification via `verify_ipt_beacon_release_chain_with_proof`:
        let mut rel_txid_le = [0u8; 32];
        rel_txid_le.copy_from_slice(&decode_hex(&rel_txid).unwrap());
        rel_txid_le.reverse();
        let rel_bump = handcash_bitcoin::bump::Bump {
            block_height: 900_001,
            path: vec![vec![
                handcash_bitcoin::bump::BumpLeaf { offset: 0, hash: Some([0xcd; 32]), txid: false, duplicate: false },
                handcash_bitcoin::bump::BumpLeaf { offset: 1, hash: Some(rel_txid_le), txid: true, duplicate: false },
            ]],
        };
        let rel_bump_hex = encode_hex(&rel_bump.to_bytes());
        let rel_root = rel_bump.compute_merkle_root(&rel_txid).unwrap();
        struct MockHeaderChain(std::collections::HashMap<u64, handcash_bitcoin::BlockHeader>);
        impl handcash_bitcoin::HeaderChainView for MockHeaderChain {
            fn verified_header(&self, height: u64) -> Option<handcash_bitcoin::BlockHeader> {
                self.0.get(&height).cloned()
            }
        }
        let mut bad_headers = MockHeaderChain(std::collections::HashMap::new());
        bad_headers.0.insert(900_001, handcash_bitcoin::BlockHeader {
            height: 900_001, hash: "00".repeat(32), version: 1, previous_hash: "00".repeat(32),
            merkle_root: "ff".repeat(32), time: 1_750_000_000, bits: 0x1d00_ffff, nonce: 0,
        });
        assert_eq!(
            verify_ipt_beacon_release_chain_with_proof(&deploy.fields, &chain_txs, Some(&rel_bump_hex), &bad_headers)
                .unwrap_err().code(),
            "BNT_UNMINED_RELEASE"
        );
        assert_eq!(
            verify_ipt_beacon_release_chain_with_proof(&deploy.fields, &chain_txs, None, &bad_headers)
                .unwrap_err().code(),
            "BNT_UNMINED_RELEASE"
        );
        let mut good_headers = MockHeaderChain(std::collections::HashMap::new());
        good_headers.0.insert(900_001, handcash_bitcoin::BlockHeader {
            height: 900_001, hash: "00".repeat(32), version: 1, previous_hash: "00".repeat(32),
            merkle_root: rel_root, time: 1_750_000_000, bits: 0x1d00_ffff, nonce: 0,
        });
        let verified_hash_proof = verify_ipt_beacon_release_chain_with_proof(
            &deploy.fields, &chain_txs, Some(&rel_bump_hex), &good_headers,
        ).expect("valid BUMP + verified header must pass hash release proof");
        let verified_secret_hex = match verified_hash_proof {
            IptReleaseProof::HashSecret(s) => { assert_eq!(s, secret.to_vec()); encode_hex(&s) }
            _ => panic!("expected HashSecret"),
        };
        // Execute hash-release spend via `transfer_countersigned_asset` using the verified secret.
        let ok_claim = transfer_countersigned_asset(
            &svc,
            &sum,
            &drv,
            &json!({ "assetId": asset_id, "amount": "100", "recipient": sum.identity_key, "releaseSecret": verified_secret_hex }),
            Some("handcash".into()),
        );
        assert_eq!(ok_claim.status, 200, "hash release claim failed: {}", ok_claim.body);

        // Adversarial: renewing a released beacon MUST fail closed!
        let fail_renew = renew_ipt_beacon(&svc, &sum, &drv, &json!({ "assetId": asset_id }), Some("handcash".into()));
        assert_eq!(fail_renew.status, 400);

        // 3. Key-set custodian release (2-of-3 relk): issue -> release beacon disclosing 2 keys -> verify & claim!
        let rk1 = handcash_primitives::keys::SecretKeyBytes::random();
        let rk2 = handcash_primitives::keys::SecretKeyBytes::random();
        let rk3 = handcash_primitives::keys::SecretKeyBytes::random();
        let relk = vec![
            rk1.public_key_hex().unwrap(),
            rk2.public_key_hex().unwrap(),
            rk3.public_key_hex().unwrap(),
        ];
        let kiss_rep = issue_countersigned_asset(
            &svc,
            &sum,
            &drv,
            &json!({ "kind": "token", "sym": "KREL", "supply": "200", "relk": relk, "k": 2 }),
            Some("handcash".into()),
        );
        assert_eq!(kiss_rep.status, 200, "keyset ipt issue failed: {}", kiss_rep.body);
        let k_asset_id = serde_json::from_str::<Value>(&kiss_rep.body).unwrap()["assetId"].as_str().unwrap().to_string();
        let k_deploy = load_ledger(&svc, &sum).deploys.into_iter().find(|d| d.asset_id == k_asset_id).unwrap();
        let k_genesis_txid = k_deploy.fields.bcn.as_deref().unwrap().split('_').next().unwrap().to_string();

        // Release beacon using 2 custodian keys (rk1, rk3).
        let k_rel_rep = release_ipt_beacon(
            &svc,
            &sum,
            &drv,
            &json!({
                "assetId": k_asset_id,
                "releaseKeys": [encode_hex(rk1.as_bytes()), encode_hex(rk3.as_bytes())],
            }),
            Some("handcash".into()),
        );
        assert_eq!(k_rel_rep.status, 200, "keyset beacon release failed: {}", k_rel_rep.body);
        let k_rel_txid = serde_json::from_str::<Value>(&k_rel_rep.body).unwrap()["txid"].as_str().unwrap().to_string();

        let mut k_chain_txs = Vec::new();
        let mut k_chain_hex = Vec::new();
        for tid in [&k_genesis_txid, &k_rel_txid] {
            let (_, bytes) = svc.engine.get_tx_source_bytes(&sum.account_id, sum.generation, tid).unwrap().unwrap();
            let beef = handcash_bitcoin::beef::Beef::from_bytes(&bytes).unwrap();
            let tx = beef.find_tx(tid).unwrap().clone();
            k_chain_hex.push(encode_hex(&tx.to_bytes().unwrap()));
            k_chain_txs.push(tx);
        }
        let k_proof = verify_ipt_beacon_release_chain(&k_deploy.fields, &k_chain_txs, true)
            .expect("valid mined key-set release chain");
        match k_proof {
            IptReleaseProof::DisclosedKeys(keys) => assert_eq!(keys.len(), 2),
            _ => panic!("expected DisclosedKeys proof"),
        }

        // Verify 2-of-3 key-set release with cryptographic BUMP + HeaderChainView (rejecting boolean-only claim).
        let k_forged = claim_released_ipt_asset(
            &svc,
            &sum,
            &drv,
            &json!({ "assetId": k_asset_id, "amount": "150", "beaconChain": k_chain_hex, "minedRelease": true }),
            Some("handcash".into()),
        );
        assert_eq!(k_forged.status, 400);
        let mut k_rel_le = [0u8; 32];
        k_rel_le.copy_from_slice(&decode_hex(&k_rel_txid).unwrap());
        k_rel_le.reverse();
        let k_bump = handcash_bitcoin::bump::Bump {
            block_height: 900_002,
            path: vec![vec![
                handcash_bitcoin::bump::BumpLeaf { offset: 0, hash: Some([0xab; 32]), txid: false, duplicate: false },
                handcash_bitcoin::bump::BumpLeaf { offset: 1, hash: Some(k_rel_le), txid: true, duplicate: false },
            ]],
        };
        let k_bump_hex = encode_hex(&k_bump.to_bytes());
        let k_root = k_bump.compute_merkle_root(&k_rel_txid).unwrap();
        good_headers.0.insert(900_002, handcash_bitcoin::BlockHeader {
            height: 900_002, hash: "00".repeat(32), version: 1, previous_hash: "00".repeat(32),
            merkle_root: k_root, time: 1_750_000_060, bits: 0x1d00_ffff, nonce: 0,
        });
        let k_verified = verify_ipt_beacon_release_chain_with_proof(
            &k_deploy.fields, &k_chain_txs, Some(&k_bump_hex), &good_headers,
        ).expect("valid BUMP + verified header must pass 2-of-3 key-set release");
        let verified_k_hex: Vec<String> = match k_verified {
            IptReleaseProof::DisclosedKeys(keys) => {
                assert_eq!(keys.len(), 2);
                keys.iter().map(|k| encode_hex(k.as_bytes())).collect()
            }
            _ => panic!("expected DisclosedKeys"),
        };

        // Claim 150 KREL via `transfer_countersigned_asset` with verified disclosed keys -> signs OP_0 <rsig1> <rsig2> OP_0 <holderSig>
        // and passes full `verify_bnt_input_sig`!
        let k_claim = transfer_countersigned_asset(
            &svc,
            &sum,
            &drv,
            &json!({ "assetId": k_asset_id, "amount": "150", "recipient": sum.identity_key, "releaseKeys": verified_k_hex }),
            Some("handcash".into()),
        );
        assert_eq!(k_claim.status, 200, "keyset release claim failed: {}", k_claim.body);
        let k_claim_txid = serde_json::from_str::<Value>(&k_claim.body).unwrap()["txid"].as_str().unwrap().to_string();
        let (_, k_claim_beef_bytes) = svc.engine.get_tx_source_bytes(&sum.account_id, sum.generation, &k_claim_txid).unwrap().unwrap();
        let k_claim_beef = handcash_bitcoin::beef::Beef::from_bytes(&k_claim_beef_bytes).unwrap();
        let k_claim_tx = k_claim_beef.find_tx(&k_claim_txid).unwrap();
        let k_parent_tx = k_claim_beef.find_tx(&k_claim_tx.inputs[0].prev_txid).unwrap();
        let k_prev_out = &k_parent_tx.outputs[k_claim_tx.inputs[0].prev_vout as usize];
        let Some(ParsedBntScript::Deploy { holder, rules, .. } | ParsedBntScript::Held { holder, rules, .. }) =
            parse_bnt_script_output(&k_prev_out.locking_script)
        else {
            panic!("expected IPT parent output");
        };
        verify_bnt_input_sig(k_claim_tx, 0, &k_prev_out.locking_script, 1, &holder, &rules)
            .expect("key-set release claim tx must pass full script signature verification");

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handle_card_ipt_packer_mints_embedded_glb_and_image_and_reads_them_back_from_token() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("w31-handle-card-ipt");
        let glb = crate::handle_card_3d::build_minimal_card_glb();
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 856 540'><text>$satoshi</text></svg>".to_vec();

        let minted = issue_handle_card_ipt(
            &services,
            &summary,
            &deriver,
            "$Satoshi",
            glb.clone(),
            "image/svg+xml".to_string(),
            svg.clone(),
            Some("https://handcash.io".to_string()),
        )
        .expect("mint handle card IPT");
        assert_eq!(minted.basket, bnt_basket(BntKind::Item, BntMode::Countersign));
        assert_eq!(minted.outpoint, format!("{}_0", minted.txid));

        let from_ledger = read_handle_card_token(&services, &summary, &minted.asset_id)
            .expect("read minted handle card token from ledger");
        assert_eq!(from_ledger.handle, "satoshi");
        assert_eq!(from_ledger.model_media_type, HANDLE_CARD_MODEL_TYPE);
        assert_eq!(from_ledger.glb, glb);
        assert_eq!(from_ledger.image_media_type, "image/svg+xml");
        assert_eq!(from_ledger.image_bytes, svg);

        let (_, beef_bytes) = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &minted.txid)
            .unwrap()
            .expect("deploy tx beef");
        let beef = handcash_bitcoin::beef::Beef::from_bytes(&beef_bytes).unwrap();
        let deploy_tx = beef
            .txs
            .values()
            .find_map(|e| e.tx.as_ref().filter(|t| t.txid_hex().ok().as_deref() == Some(minted.txid.as_str())))
            .expect("deploy tx in beef");
        let from_tx = read_handle_card_from_deploy_script(&deploy_tx.outputs[0].locking_script)
            .expect("decode hybrid GLB ref + image from deploy output 0");
        assert!(from_tx.glb.is_empty(), "hybrid on-chain script omits inline GLB bytes");
        assert_eq!(from_tx.name, from_ledger.name);
        assert_eq!(from_tx.handle, from_ledger.handle);
        assert_eq!(from_tx.model_media_type, from_ledger.model_media_type);
        assert_eq!(from_tx.model_sha256, from_ledger.model_sha256);
        assert_eq!(from_tx.model_byte_len, from_ledger.model_byte_len);
        assert_eq!(from_tx.image_media_type, from_ledger.image_media_type);
        assert_eq!(from_tx.image_bytes, from_ledger.image_bytes);
        let (bnt_mime, bnt_glb) = read_bnt_model_bytes(&services, &summary, &minted.asset_id).expect("read_bnt_model_bytes");
        assert_eq!(bnt_mime, HANDLE_CARD_MODEL_TYPE);
        assert_eq!(bnt_glb, glb);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn internalized_handle_card_ipt_in_account_store_preserves_issuer_image_and_glb() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("internalized-handle-card-ipt");
        let glb = crate::handle_card_3d::build_minimal_card_glb();
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 10 10'><rect width='10' height='10' fill='#19d37c'/></svg>".to_vec();
        let issuer_ik = summary.identity_key.trim().to_ascii_lowercase();
        let default_rel_key = bnt_default_release_key_of(&issuer_ik).unwrap();
        let deploy_txid = "cc".repeat(32);
        let held_txid = "dd".repeat(32);
        let ipt_id = format!("{deploy_txid}_0");
        let hash40 = bnt_asset_id(&deploy_txid, 0).unwrap();
        let fields = handle_card_ipt_fields(HandleCardIptArgs {
            handle: "alice".into(),
            iss: vec![issuer_ik.clone()],
            m: 1,
            bcn: format!("{}_0", "11".repeat(32)),
            sil: BNT_MIN_SILENCE_SECONDS,
            rel: None,
            relk: Some(vec![default_rel_key]),
            k: Some(1),
            image_media_type: "image/svg+xml".into(),
            image_bytes: svg.clone(),
            glb: glb.clone(),
        })
        .unwrap();
        let payload = encode_bnt_payload(&fields).unwrap();
        // Hybrid handle card IPT stores off-chain GLB in the content-addressed media cache.
        crate::media_cache::write_verified_cached_glb(
            &services.media_cache_dir(),
            fields.csha.as_deref().unwrap(),
            &glb,
        )
        .unwrap();
        let dep_holder = derive_holder_pub(&deriver, BntMode::Countersign, "dep", "0", None).unwrap();
        let dep_script = bnt_deploy_lock(1, &payload, &fields, &dep_holder).unwrap();
        let held_holder = derive_holder_pub(&deriver, BntMode::Countersign, "hld", "0", None).unwrap();
        let held_script = bnt_held_lock(&hash40, 1, &fields, &held_holder).unwrap();

        // Persist ONLY into AccountStore SQLite (durable nativeLedger stays empty).
        services
            .engine
            .block_on(services.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                handcash_storage::UtxoRecord {
                    outpoint: format!("{deploy_txid}.0"),
                    txid: deploy_txid.clone(),
                    vout: 0,
                    satoshis: 1,
                    basket: "iptnft".into(),
                    state: handcash_storage::UtxoState::Spent,
                    is_change: false,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: Some(held_txid.clone()),
                },
                Some(dep_script),
            ))
            .unwrap();
        services
            .engine
            .block_on(services.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                handcash_storage::UtxoRecord {
                    outpoint: format!("{held_txid}.0"),
                    txid: held_txid,
                    vout: 0,
                    satoshis: 1,
                    basket: "iptnft".into(),
                    state: handcash_storage::UtxoState::Spendable,
                    is_change: false,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                Some(held_script),
            ))
            .unwrap();
        assert!(load_ledger(&services, &summary).deploys.is_empty());

        let assets = read_bnt_assets_for_snapshot(&services, &summary);
        assert_eq!(assets.len(), 1, "expected merged single IPT card: {assets:?}");
        let card = &assets[0];
        assert_eq!(card.asset_id, ipt_id);
        assert_eq!(card.balance, "1");
        assert_eq!(card.issuers, vec![issuer_ik.clone()]);
        assert!(card
            .image_url
            .as_deref()
            .is_some_and(|u| u.starts_with("data:image/svg+xml;base64,")));

        for id in [ipt_id.as_str(), hash40.as_str()] {
            let (mtype, mbytes) = read_bnt_model_bytes(&services, &summary, id)
                .expect("model bytes from internalized IPT");
            assert_eq!(mtype, HANDLE_CARD_MODEL_TYPE);
            assert_eq!(mbytes, glb);
            let tok = read_handle_card_token(&services, &summary, id)
                .expect("handle card token from internalized IPT");
            assert_eq!(tok.handle, "alice");
            assert_eq!(tok.glb, glb);
            assert_eq!(tok.image_bytes, svg);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn burn_bnt_asset_routes_countersigned_ipt_by_outpoint_and_hash_id() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("burn-ipt-routing");

        let issue_reply = issue_countersigned_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "CLOWN", "name": "The Clown Corporation", "supply": "1000" }),
            Some("handcash".into()),
        );
        assert_eq!(issue_reply.status, 200, "ipt issue failed: {}", issue_reply.body);
        let issue_v: Value = serde_json::from_str(&issue_reply.body).unwrap();
        let outpoint_id = issue_v["assetId"].as_str().unwrap().to_string();
        let deploy_txid = issue_v["txid"].as_str().unwrap().to_string();
        assert!(!is_bnt_asset_id(&outpoint_id), "IPT canonical assetId is <txid>_0");
        assert!(is_countersigned_asset_id(&outpoint_id));
        let hash_id = bnt_asset_id(&deploy_txid, 0).unwrap();

        // Preflight accepts both <txid>_0 and 40-hex hash and routes both as Countersign.
        assert_eq!(
            preflight_burn_bnt(&services, &summary, &json!({ "assetId": outpoint_id, "amount": "250" })).unwrap(),
            BntMode::Countersign
        );
        assert_eq!(
            preflight_burn_bnt(&services, &summary, &json!({ "assetId": hash_id, "amount": "250" })).unwrap(),
            BntMode::Countersign
        );

        // Burning by canonical IPT <txid>_0 succeeds instead of failing 40-hex validation.
        let burn_outpoint = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": outpoint_id, "amount": "250" }),
            Some("handcash".into()),
        );
        assert_eq!(burn_outpoint.status, 200, "ipt burn by outpoint failed: {}", burn_outpoint.body);
        let snap_after_first = read_bnt_assets_for_snapshot(&services, &summary);
        let held_first = snap_after_first
            .iter()
            .find(|a| a.asset_id.eq_ignore_ascii_case(&outpoint_id))
            .expect("remaining IPT asset after first burn");
        assert_eq!(held_first.balance, "750");

        // Burning by 40-hex hash ALSO routes through transfer_countersigned_asset and succeeds.
        let burn_hash = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": hash_id, "amount": "250" }),
            Some("handcash".into()),
        );
        assert_eq!(burn_hash.status, 200, "ipt burn by 40-hex hash failed: {}", burn_hash.body);
        let snap_after_second = read_bnt_assets_for_snapshot(&services, &summary);
        let held_second = snap_after_second
            .iter()
            .find(|a| a.asset_id.eq_ignore_ascii_case(&outpoint_id))
            .expect("remaining IPT asset after second burn");
        assert_eq!(held_second.balance, "500");

        // Direct open-mode transfer_bnt_asset must refuse countersigned IPT even by 40-hex hash.
        let open_refusal = transfer_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": hash_id, "recipient": BNT_BURN_HOLDER, "amount": "10" }),
            Some("handcash".into()),
        );
        assert_eq!(open_refusal.status, 400);
        let open_v: Value = serde_json::from_str(&open_refusal.body).unwrap();
        assert_eq!(open_v["code"].as_str(), Some("BNT_UNSUPPORTED_MODE"));

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn burn_bnt_asset_handles_open_outpoint_invalid_id_and_missing_deploy() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("burn-open-and-errors");

        // 1. Open BNT token can be burned using <txid>_0 or <txid>.0 as well as 40-hex id.
        let issue_reply = issue_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "kind": "token", "sym": "OPEN", "supply": "500" }),
            Some("handcash".into()),
        );
        assert_eq!(issue_reply.status, 200, "open issue failed: {}", issue_reply.body);
        let issue_v: Value = serde_json::from_str(&issue_reply.body).unwrap();
        let asset_id = issue_v["assetId"].as_str().unwrap().to_string();
        let deploy_txid = issue_v["txid"].as_str().unwrap().to_string();

        let burn_by_underscore = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": format!("{deploy_txid}_0"), "amount": "100" }),
            Some("handcash".into()),
        );
        assert_eq!(burn_by_underscore.status, 200, "open burn by <txid>_0 failed: {}", burn_by_underscore.body);

        let burn_by_dot = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": format!("{deploy_txid}.0"), "amount": "100" }),
            Some("handcash".into()),
        );
        assert_eq!(burn_by_dot.status, 200, "open burn by <txid>.0 failed: {}", burn_by_dot.body);
        let snap = read_bnt_assets_for_snapshot(&services, &summary);
        let open_asset = snap.iter().find(|a| a.asset_id == asset_id).expect("open asset");
        assert_eq!(open_asset.balance, "300");

        // 2. Invalid/non-BNT/non-IPT id returns clear bad-asset-args refusal.
        let bad_reply = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": "https://example.com/clown-corp", "amount": "1" }),
            Some("handcash".into()),
        );
        assert_eq!(bad_reply.status, 400);
        let bad_v: Value = serde_json::from_str(&bad_reply.body).unwrap();
        assert_eq!(bad_v["code"].as_str(), Some("BNT_BAD_ASSET_ARGS"));
        assert!(
            bad_v["description"].as_str().unwrap_or_default().contains("cannot be burned"),
            "expected clear user-facing error, got {}",
            bad_reply.body
        );

        // 3. Valid format but unknown asset returns not-held.
        let unknown_id = format!("{}_0", "11".repeat(32));
        let unknown_reply = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": unknown_id, "amount": "1" }),
            Some("handcash".into()),
        );
        assert_eq!(unknown_reply.status, 400);
        assert_eq!(serde_json::from_str::<Value>(&unknown_reply.body).unwrap()["code"].as_str(), Some("BNT_NOT_HELD"));

        // 4. Held row with missing deploy metadata returns missing-deploy refusal.
        let orphan_id = format!("{}_0", "22".repeat(32));
        update_ledger(&services, &summary, |led| {
            led.rows.push(StoredBntRow {
                outpoint: format!("{}.0", "33".repeat(32)),
                txid: "33".repeat(32),
                vout: 0,
                satoshis: 1,
                asset_id: orphan_id.clone(),
                basket: "iptft".to_string(),
                form: "held".to_string(),
                amount: 50,
                authority: false,
                issued: None,
                locking_script_hex: String::new(),
                derivation_prefix: "p".to_string(),
                derivation_suffix: "s".to_string(),
                spent: false,
            });
            Ok(())
        })
        .unwrap();
        let orphan_reply = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": orphan_id, "amount": "10" }),
            Some("handcash".into()),
        );
        assert_eq!(orphan_reply.status, 400);
        assert_eq!(serde_json::from_str::<Value>(&orphan_reply.body).unwrap()["code"].as_str(), Some("BNT_MISSING_DEPLOY"));

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn burn_bnt_asset_submits_proposal_for_non_issuer_ipt_holder() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("burn-ipt-holder-prop");
        let deploy_txid = "aa".repeat(32);
        let outpoint_id = format!("{deploy_txid}_0");
        let script_asset_id = bnt_asset_id(&deploy_txid, 0).unwrap();
        let fields = BntDeployFields {
            mode: BntMode::Countersign,
            kind: BntKind::Token,
            iss: vec![TEST_IK.to_string()],
            m: 1,
            bcn: Some(format!("{}_0", "bb".repeat(32))),
            rel: Some("cc".repeat(20)),
            relk: None,
            k: None,
            sil: Some(BNT_MIN_SILENCE_SECONDS),
            auth: false,
            max: None,
            size: None,
            sym: Some("CLOWN".to_string()),
            name: Some("The Clown Corporation".to_string()),
            dec: Some(0),
            icon: None,
            ctype: None,
            c: None,
            csha: None,
            clen: None,
            col: None,
            hdl: None,
        };
        let (prefix, suffix) = fresh_derivation("holder-seed");
        let holder_pub = derive_holder_pub(&deriver, BntMode::Countersign, &prefix, &suffix, None).unwrap();
        let held_script = bnt_held_lock(&script_asset_id, 100, &fields, &holder_pub).unwrap();
        update_ledger(&services, &summary, |led| {
            led.deploys.push(StoredBntDeploy {
                asset_id: outpoint_id.clone(),
                txid: deploy_txid.clone(),
                vout: 0,
                fields: fields.clone(),
                supply: 100,
                created_at_ms: now_ms(),
                countersigned: true,
                phase: Some("active".to_string()),
                release_custody: Some("issuer-only".to_string()),
            });
            led.rows.push(StoredBntRow {
                outpoint: format!("{}.0", "dd".repeat(32)),
                txid: "dd".repeat(32),
                vout: 0,
                satoshis: 1,
                asset_id: outpoint_id.clone(),
                basket: "iptft".to_string(),
                form: "held".to_string(),
                amount: 100,
                authority: false,
                issued: None,
                locking_script_hex: encode_hex(&held_script),
                derivation_prefix: prefix,
                derivation_suffix: suffix,
                spent: false,
            });
            Ok(())
        })
        .unwrap();

        let reply = burn_bnt_asset(
            &services,
            &summary,
            &deriver,
            &json!({ "assetId": outpoint_id, "amount": "40" }),
            Some("handcash".into()),
        );
        assert_eq!(reply.status, 200, "non-issuer IPT burn proposal failed: {}", reply.body);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(body["status"].as_str(), Some("proposal"));
        assert_eq!(body["recipient"].as_str(), Some(BNT_BURN_HOLDER));
        assert_eq!(body["acceptedBy"].as_str(), Some("pending-issuer"));
        assert_eq!(body["amount"].as_str(), Some("40"));

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_bnt_asset_hides_rows_and_aliases_from_snapshot() {
        let (dir, services, summary, _deriver) = seed_test_funding_wallet("drop-bnt-local");
        let orphan_id = "ee".repeat(20);
        update_ledger(&services, &summary, |led| {
            led.rows.push(StoredBntRow {
                outpoint: format!("{}.0", "ff".repeat(32)),
                txid: "ff".repeat(32),
                vout: 0,
                satoshis: 1,
                asset_id: orphan_id.clone(),
                basket: "bntft".to_string(),
                form: "held".to_string(),
                amount: 25,
                authority: false,
                issued: None,
                locking_script_hex: String::new(),
                derivation_prefix: String::new(),
                derivation_suffix: String::new(),
                spent: false,
            });
            Ok(())
        })
        .unwrap();

        let dropped = drop_bnt_asset(&services, &summary, &orphan_id).unwrap();
        assert_eq!(dropped, 1);
        let ledger = load_ledger(&services, &summary);
        assert!(ledger.rows.iter().all(|r| r.spent));
        assert!(ledger.dropped_assets.iter().any(|id| id == &orphan_id));
        assert!(read_bnt_assets_for_snapshot(&services, &summary).is_empty());

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn internalize_bntnft_decodes_bundled_deploy_ancestor_metadata() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("internalize-bntnft-deploy");
        let icon_bytes = vec![0x52, 0x49, 0x46, 0x46, 0x01, 0x02, 0x03, 0x04];
        let glb_bytes = b"glTF\x02\x00\x00\x00dummy-glb-body".to_vec();
        let deploy_fields = BntDeployFields {
            mode: BntMode::Open,
            kind: BntKind::Item,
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
            name: Some("Golden Ladybug #1".to_string()),
            dec: None,
            icon: Some(BntMedia {
                media_type: "image/webp".to_string(),
                bytes: icon_bytes.clone(),
            }),
            ctype: Some("model/gltf-binary".to_string()),
            c: Some(glb_bytes.clone()),
            csha: None,
            clen: None,
            col: Some("bb".repeat(20)),
            hdl: None,
        };
        let (prefix, suffix) = fresh_derivation("ladybug-holder");
        let holder_pub = derive_holder_pub(&deriver, BntMode::Open, &prefix, &suffix, None).unwrap();
        let deploy_payload = encode_bnt_payload(&deploy_fields).unwrap();
        let deploy_script = bnt_deploy_lock(1, &deploy_payload, &deploy_fields, &holder_pub).unwrap();
        let deploy_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: 0xffffffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1,
                locking_script: deploy_script,
            }],
            lock_time: 0,
        };
        let deploy_txid = deploy_tx.txid_hex().unwrap();
        let asset_id = bnt_asset_id(&deploy_txid, 0).unwrap();

        let held_script = bnt_held_lock(&asset_id, 1, &deploy_fields, &holder_pub).unwrap();
        let subject_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: deploy_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: 0xffffffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1,
                locking_script: held_script,
            }],
            lock_time: 0,
        };
        let subject_txid = subject_tx.txid_hex().unwrap();

        let mut beef = handcash_bitcoin::beef::Beef {
            atomic_txid: Some(subject_txid.clone()),
            bumps: vec![],
            txs: std::collections::HashMap::new(),
        };
        beef.txs.insert(
            deploy_txid.clone(),
            handcash_bitcoin::beef::BeefTx {
                txid: deploy_txid.clone(),
                tx: Some(deploy_tx),
                bump_index: None,
                is_txid_only: false,
            },
        );
        beef.txs.insert(
            subject_txid.clone(),
            handcash_bitcoin::beef::BeefTx {
                txid: subject_txid.clone(),
                tx: Some(subject_tx.clone()),
                bump_index: None,
                is_txid_only: false,
            },
        );

        let ci = json!({
            "deploy": format!("{deploy_txid}_0"),
            "col": "golden-ladybug",
            "iss": [summary.identity_key],
            "derivationPrefix": prefix,
            "derivationSuffix": suffix,
        })
        .to_string();
        let tags = vec!["bntnft".to_string(), format!("bntnft:{asset_id}")];
        let persisted = persist_internalized_bnt_output(
            &services,
            &summary,
            &beef,
            &subject_txid,
            0,
            &subject_tx.outputs[0],
            "bntnft",
            Some(&ci),
            &tags,
            "Claim Golden Ladybug #1",
            Some("https://brc-cloud.example"),
        );
        assert!(persisted, "expected bntnft output with deploy ancestor to persist");

        let ledger = load_ledger(&services, &summary);
        let stored_deploy = ledger
            .deploys
            .iter()
            .find(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
            .expect("deploy record should be persisted");
        assert_eq!(stored_deploy.fields.name.as_deref(), Some("Golden Ladybug #1"));
        let expected_col = "bb".repeat(20);
        assert_eq!(stored_deploy.fields.col.as_deref(), Some(expected_col.as_str()));
        assert_eq!(stored_deploy.fields.iss, vec![summary.identity_key.clone()]);
        assert_eq!(stored_deploy.fields.icon.as_ref().map(|i| i.media_type.as_str()), Some("image/webp"));
        assert_eq!(stored_deploy.fields.icon.as_ref().map(|i| i.bytes.as_slice()), Some(icon_bytes.as_slice()));
        assert_eq!(stored_deploy.fields.ctype.as_deref(), Some("model/gltf-binary"));
        assert_eq!(stored_deploy.fields.c.as_deref(), Some(glb_bytes.as_slice()));

        let (model_type, model_bytes) = read_bnt_model_bytes(&services, &summary, &asset_id)
            .expect("3D GLB model bytes should be readable from persisted deploy");
        assert_eq!(model_type, "model/gltf-binary");
        assert_eq!(model_bytes, glb_bytes);

        let snap_assets = read_bnt_assets_for_snapshot(&services, &summary);
        assert_eq!(snap_assets.len(), 1);
        assert_eq!(snap_assets[0].name.as_deref(), Some("Golden Ladybug #1"));

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn internalize_bntnft_from_third_party_sender_preserves_sender_and_derives_holder_key() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("internalize-bntnft-3p-sender");
        let issuer_sk = handcash_primitives::keys::SecretKeyBytes::random();
        let issuer_deriver = KeyDeriver::new(issuer_sk);
        let issuer_ik = issuer_deriver.identity_key_hex().unwrap();

        let deploy_fields = BntDeployFields {
            mode: BntMode::Open,
            kind: BntKind::Item,
            iss: vec![issuer_ik.clone()],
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
            name: Some("Candy Cane".to_string()),
            dec: None,
            icon: None,
            ctype: None,
            c: None,
            csha: None,
            clen: None,
            col: None,
            hdl: None,
        };
        let (dep_prefix, dep_suffix) = fresh_derivation("candy-deploy");
        let deploy_holder_pub =
            derive_holder_pub(&issuer_deriver, BntMode::Open, &dep_prefix, &dep_suffix, None).unwrap();
        let deploy_payload = encode_bnt_payload(&deploy_fields).unwrap();
        let deploy_script = bnt_deploy_lock(1, &deploy_payload, &deploy_fields, &deploy_holder_pub).unwrap();
        let deploy_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: 0xffffffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1,
                locking_script: deploy_script,
            }],
            lock_time: 0,
        };
        let deploy_txid = deploy_tx.txid_hex().unwrap();
        let asset_id = bnt_asset_id(&deploy_txid, 0).unwrap();

        let (prefix, suffix) = fresh_derivation("candy-holder");
        let holder_pub = derive_holder_pub(
            &issuer_deriver,
            BntMode::Open,
            &prefix,
            &suffix,
            Some(&summary.identity_key),
        )
        .unwrap();
        let held_script = bnt_held_lock(&asset_id, 1, &deploy_fields, &holder_pub).unwrap();
        let subject_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: deploy_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: 0xffffffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1,
                locking_script: held_script.clone(),
            }],
            lock_time: 0,
        };
        let subject_txid = subject_tx.txid_hex().unwrap();
        let outpoint = format!("{subject_txid}.0");

        let mut beef = handcash_bitcoin::beef::Beef {
            atomic_txid: Some(subject_txid.clone()),
            bumps: vec![],
            txs: std::collections::HashMap::new(),
        };
        beef.txs.insert(
            deploy_txid.clone(),
            handcash_bitcoin::beef::BeefTx {
                txid: deploy_txid.clone(),
                tx: Some(deploy_tx),
                bump_index: None,
                is_txid_only: false,
            },
        );
        beef.txs.insert(
            subject_txid.clone(),
            handcash_bitcoin::beef::BeefTx {
                txid: subject_txid.clone(),
                tx: Some(subject_tx.clone()),
                bump_index: None,
                is_txid_only: false,
            },
        );

        let ci = json!({
            "deploy": format!("{deploy_txid}_0"),
            "iss": [issuer_ik],
            "derivationPrefix": prefix,
            "derivationSuffix": suffix,
            "senderIdentityKey": issuer_ik,
        })
        .to_string();
        let tags = vec!["bnt".to_string(), format!("bntnft:{asset_id}")];
        assert!(persist_internalized_bnt_output(
            &services,
            &summary,
            &beef,
            &subject_txid,
            0,
            &subject_tx.outputs[0],
            "bntnft",
            Some(&ci),
            &tags,
            "Candy Cane BNT collectible",
            Some("https://market.handcash.io"),
        ));

        // 1. Direct durable persistence preserves senderIdentityKey in row_senders.
        let ledger = load_ledger(&services, &summary);
        assert_eq!(ledger.row_senders.get(&outpoint).map(String::as_str), Some(issuer_ik.as_str()));
        let row = ledger.rows.iter().find(|r| r.outpoint == outpoint).expect("held row");
        let derived = derive_holder_privkey_for_row(
            &deriver,
            BntMode::Open,
            row,
            &ledger.row_senders,
            &summary.identity_key,
        )
        .expect("holder privkey should match third-party-derived script");
        assert_eq!(derived.public_key_compressed().unwrap(), holder_pub);

        // 2. Backfill path: if an existing durable ledger row lacked row_senders, load_effective_ledger
        // recovers senderIdentityKey from the SQLite UTXO's derivation_json so burn/transfer works.
        services
            .engine
            .block_on(services.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                handcash_storage::UtxoRecord {
                    outpoint: outpoint.clone(),
                    txid: subject_txid.clone(),
                    vout: 0,
                    satoshis: 1,
                    basket: "bntnft".into(),
                    state: handcash_storage::UtxoState::Spendable,
                    is_change: false,
                    derivation_json: Some(json!({
                        "customInstructions": ci,
                        "senderIdentityKey": issuer_ik,
                    }).to_string()),
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                Some(held_script),
            ))
            .unwrap();
        update_ledger(&services, &summary, |led| {
            led.row_senders.clear();
            Ok(())
        })
        .unwrap();
        let effective = load_effective_ledger(&services, &summary);
        assert_eq!(effective.row_senders.get(&outpoint).map(String::as_str), Some(issuer_ik.as_str()));
        let eff_row = effective.rows.iter().find(|r| r.outpoint == outpoint).expect("effective row");
        let backfilled = derive_holder_privkey_for_row(
            &deriver,
            BntMode::Open,
            eff_row,
            &effective.row_senders,
            &summary.identity_key,
        )
        .expect("backfilled holder privkey should match locking script");
        assert_eq!(backfilled.public_key_compressed().unwrap(), holder_pub);

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crawl_bnt_ancestry_into_hydrates_bnt_and_ipt_hops_and_stops_at_funding() {
        let (dir, services, summary, deriver) = seed_test_funding_wallet("bnt-ipt-crawl-hops");
        let holder_pub = deriver.root_key().public_key_compressed().unwrap();

        for mode in [BntMode::Open, BntMode::Countersign] {
            let fields = BntDeployFields {
                mode,
                kind: BntKind::Token,
                iss: vec![summary.identity_key.to_ascii_lowercase()],
                m: 1,
                bcn: if mode == BntMode::Countersign {
                    Some(format!("{}_0", if mode == BntMode::Countersign { "11" } else { "22" }.repeat(32)))
                } else {
                    None
                },
                rel: None,
                relk: None,
                k: None,
                sil: if mode == BntMode::Countersign { Some(144) } else { None },
                auth: false,
                max: None,
                size: None,
                sym: Some(if mode == BntMode::Countersign { "CIPT" } else { "OBNT" }.into()),
                name: None,
                dec: Some(0),
                icon: None,
                ctype: None,
                c: None,
                csha: None,
                clen: None,
                col: None,
                hdl: None,
            };

            // Unrelated funding grandparent -> funding parent chain (must NOT be crawled past parent).
            let tag_byte = if mode == BntMode::Countersign { 0xa1u8 } else { 0xb1u8 };
            let fund_grandparent = handcash_bitcoin::tx::Transaction {
                version: 1,
                inputs: vec![handcash_bitcoin::tx::TxInput {
                    prev_txid: format!("{:02x}", tag_byte).repeat(32),
                    prev_vout: 0,
                    unlocking_script: vec![0x51],
                    sequence: 0xffff_ffff,
                }],
                outputs: vec![handcash_bitcoin::tx::TxOutput {
                    satoshis: 1000,
                    locking_script: vec![0x51],
                }],
                lock_time: 0,
            };
            let fund_gp_raw = fund_grandparent.to_bytes().unwrap();
            let fund_gp_txid = fund_grandparent.txid_hex().unwrap();
            let fund_parent = handcash_bitcoin::tx::Transaction {
                version: 1,
                inputs: vec![handcash_bitcoin::tx::TxInput {
                    prev_txid: fund_gp_txid.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x51],
                    sequence: 0xffff_ffff,
                }],
                outputs: vec![handcash_bitcoin::tx::TxOutput {
                    satoshis: 900,
                    locking_script: vec![0x51],
                }],
                lock_time: 0,
            };
            let fund_p_raw = fund_parent.to_bytes().unwrap();
            let fund_p_txid = fund_parent.txid_hex().unwrap();

            // Deploy tx spending an issuer input parent.
            let deploy_script = bnt_deploy_lock(100, b"{}", &fields, &holder_pub).unwrap();
            let deploy_tx = handcash_bitcoin::tx::Transaction {
                version: 1,
                inputs: vec![handcash_bitcoin::tx::TxInput {
                    prev_txid: fund_p_txid.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x51],
                    sequence: 0xffff_ffff,
                }],
                outputs: vec![handcash_bitcoin::tx::TxOutput {
                    satoshis: 1,
                    locking_script: deploy_script,
                }],
                lock_time: 0,
            };
            let deploy_raw = deploy_tx.to_bytes().unwrap();
            let deploy_txid = deploy_tx.txid_hex().unwrap();
            let asset_id = bnt_asset_id(&deploy_txid, 0).unwrap();
            let held_script = bnt_held_lock(&asset_id, 100, &fields, &holder_pub).unwrap();

            // hop1 spends deploy + unrelated funding parent.
            let hop1_tx = handcash_bitcoin::tx::Transaction {
                version: 1,
                inputs: vec![
                    handcash_bitcoin::tx::TxInput {
                        prev_txid: deploy_txid.clone(),
                        prev_vout: 0,
                        unlocking_script: vec![0x51],
                        sequence: 0xffff_ffff,
                    },
                    handcash_bitcoin::tx::TxInput {
                        prev_txid: fund_p_txid.clone(),
                        prev_vout: 0,
                        unlocking_script: vec![0x51],
                        sequence: 0xffff_ffff,
                    },
                ],
                outputs: vec![handcash_bitcoin::tx::TxOutput {
                    satoshis: 1,
                    locking_script: held_script.clone(),
                }],
                lock_time: 0,
            };
            let hop1_raw = hop1_tx.to_bytes().unwrap();
            let hop1_txid = hop1_tx.txid_hex().unwrap();

            // subject spends hop1.
            let subject_tx = handcash_bitcoin::tx::Transaction {
                version: 1,
                inputs: vec![handcash_bitcoin::tx::TxInput {
                    prev_txid: hop1_txid.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x51],
                    sequence: 0xffff_ffff,
                }],
                outputs: vec![handcash_bitcoin::tx::TxOutput {
                    satoshis: 1,
                    locking_script: held_script,
                }],
                lock_time: 0,
            };
            let subject_raw = subject_tx.to_bytes().unwrap();
            let subject_txid = subject_tx.txid_hex().unwrap();

            // Seed ancestors in SQLite (simulating local store without subject BEEF containing them).
            for (tid, raw) in [
                (&fund_gp_txid, &fund_gp_raw),
                (&fund_p_txid, &fund_p_raw),
                (&deploy_txid, &deploy_raw),
                (&hop1_txid, &hop1_raw),
            ] {
                services
                    .engine
                    .block_on(services.engine.upsert_tx_blob(
                        &summary.account_id,
                        summary.generation,
                        tid.clone(),
                        "raw_tx".into(),
                        raw.clone(),
                    ))
                    .unwrap();
            }

            let mut beef = handcash_bitcoin::beef::Beef::default();
            let _ = beef.merge_raw_tx(&subject_raw);
            let mut txs_by_id = std::collections::HashMap::new();
            txs_by_id.insert(subject_txid.clone(), subject_tx);

            crawl_bnt_ancestry_into(
                &services,
                &summary,
                &subject_txid,
                &deploy_txid,
                &asset_id,
                &mut txs_by_id,
                &mut beef,
            );

            assert!(txs_by_id.contains_key(&hop1_txid), "mode={mode:?} must crawl intermediate hop1");
            assert!(txs_by_id.contains_key(&deploy_txid), "mode={mode:?} must crawl deploy tx");
            assert!(beef.find_tx(&hop1_txid).is_some(), "mode={mode:?} beef must include hop1");
            assert!(beef.find_tx(&deploy_txid).is_some(), "mode={mode:?} beef must include deploy");
            assert!(!txs_by_id.contains_key(&fund_gp_txid), "mode={mode:?} must stop at non-asset funding parent");
        }

        services.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_source_into_bnt_history_preserves_bumps_and_populates_map() {
        let tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "cc".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let raw = tx.to_bytes().unwrap();
        let txid = tx.txid_hex().unwrap();
        let mut src_beef = handcash_bitcoin::beef::Beef::default();
        src_beef.merge_raw_tx(&raw).unwrap();
        let txid_le = handcash_bitcoin::reverse_32(decode_hex(&txid).unwrap().try_into().unwrap());
        src_beef.bumps.push(handcash_bitcoin::bump::Bump {
            block_height: 900_000,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(txid_le),
                txid: true,
                duplicate: false,
            }]],
        });
        src_beef.link_matching_bumps();
        let src_bytes = src_beef.to_bytes().unwrap();

        let mut dst_beef = handcash_bitcoin::beef::Beef::default();
        let mut txs_by_id = std::collections::HashMap::new();
        assert!(merge_source_into_bnt_history(true, &src_bytes, &mut txs_by_id, &mut dst_beef));
        assert!(txs_by_id.contains_key(&txid));
        assert!(dst_beef.find_tx(&txid).is_some());
        assert_eq!(dst_beef.bumps.len(), 1);
        assert_eq!(dst_beef.bumps[0].block_height, 900_000);
    }

    #[test]
    fn build_bounded_bnt_transfer_wire_sheds_oversized_deploy_and_keeps_beef() {
        let asset = "ab".repeat(20);
        let deploy = "11".repeat(32);
        let subject = "22".repeat(32);
        let sender = format!("02{}", "33".repeat(32));
        let small_beef = vec![0x01u8; 1_891];
        let big_deploy_hex = "aa".repeat(242_562);
        let small_tx_hex = "bb".repeat(374);

        let wire_str = build_bounded_bnt_transfer_wire(
            &asset,
            &deploy,
            0,
            &sender,
            "pfx",
            "sfx",
            &subject,
            vec![small_tx_hex.clone()],
            vec![big_deploy_hex],
            Some(&vec![0x02u8; 245_000]),
            &small_beef,
            220_000,
        );
        assert!(wire_str.len() <= 220_000, "wire_str exceeded cap: {}", wire_str.len());
        let parsed: Value = serde_json::from_str(&wire_str).unwrap();
        assert_eq!(parsed["proof"]["deploys"].as_array().unwrap().len(), 0);
        assert_eq!(parsed["proof"]["txs"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["proof"]["txs"][0].as_str().unwrap(), small_tx_hex);
        assert_eq!(parsed["beef"].as_str().unwrap(), BASE64.encode(&small_beef));
    }

    #[test]
    fn build_bounded_bnt_transfer_wire_preserves_small_deploy_and_ancestors() {
        let asset = "ab".repeat(20);
        let deploy = "11".repeat(32);
        let subject = "22".repeat(32);
        let sender = format!("02{}", "33".repeat(32));
        let full_beef = vec![0x05u8; 1_200];
        let small_beef = vec![0x01u8; 500];
        let tx1 = "bb".repeat(120);
        let tx2 = "cc".repeat(120);
        let dep_hex = "dd".repeat(200);

        let wire_str = build_bounded_bnt_transfer_wire(
            &asset,
            &deploy,
            0,
            &sender,
            "pfx",
            "sfx",
            &subject,
            vec![tx1.clone(), tx2.clone()],
            vec![dep_hex.clone()],
            Some(&full_beef),
            &small_beef,
            220_000,
        );
        let parsed: Value = serde_json::from_str(&wire_str).unwrap();
        assert_eq!(parsed["proof"]["deploys"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["proof"]["deploys"][0].as_str().unwrap(), dep_hex);
        assert_eq!(parsed["proof"]["txs"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["beef"].as_str().unwrap(), BASE64.encode(&full_beef));
    }

    #[test]
    fn build_bounded_bnt_transfer_wire_trims_non_subject_ancestors_when_needed() {
        let asset = "ab".repeat(20);
        let deploy = "11".repeat(32);
        let subject = "22".repeat(32);
        let sender = format!("02{}", "33".repeat(32));
        let small_beef = vec![0x01u8; 1_000];
        let subject_hex = "bb".repeat(200);
        let huge_ancestor_hex = "cc".repeat(150_000);

        let wire_str = build_bounded_bnt_transfer_wire(
            &asset,
            &deploy,
            0,
            &sender,
            "pfx",
            "sfx",
            &subject,
            vec![subject_hex.clone(), huge_ancestor_hex],
            vec![],
            Some(&small_beef),
            &small_beef,
            220_000,
        );
        assert!(wire_str.len() <= 220_000);
        let parsed: Value = serde_json::from_str(&wire_str).unwrap();
        assert_eq!(parsed["proof"]["txs"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["proof"]["txs"][0].as_str().unwrap(), subject_hex);
        assert_eq!(parsed["beef"].as_str().unwrap(), BASE64.encode(&small_beef));
    }
}
