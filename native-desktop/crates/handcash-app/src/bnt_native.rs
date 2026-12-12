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
use std::collections::HashSet;

pub const BNT_MIN_SILENCE_SECONDS: u64 = 604_800;
pub const BNT_MAX_ICON_BYTES: usize = 96 * 1024;
pub const BNT_MAX_CONTENT_BYTES: usize = 1024 * 1024;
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
        let ci = bnt_row_custom_instructions(
            Some(&row.asset_id),
            &deploy.fields,
            &row.form,
            row.amount,
            &row.derivation_prefix,
            &row.derivation_suffix,
            &summary.identity_key,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<String>,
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

    let (ctype, c) = match content {
        Some(media) => (Some(media.media_type), Some(media.bytes)),
        None => (None, None),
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
            col: collection,
        },
        supply,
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
    if let Some(ref col) = fields.col {
        let raw = decode_hex(col)
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid col hex."))?;
        map.push(("col".into(), CborVal::Bytes(raw)));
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
    if let Some(ref relk) = fields.relk {
        let iss_hex: HashSet<String> = issuer_keys.iter().map(|k| encode_hex(k)).collect();
        if relk.iter().any(|rk| {
            let low = rk.trim().to_ascii_lowercase();
            iss_hex.contains(&low) || fields.iss.iter().any(|ik| ik.eq_ignore_ascii_case(&low))
        }) {
            return Err(BntRefusal::new("bad-asset-args", "A release key may not also be an issuer key."));
        }
    }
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
    if let Some(ref relk) = fields.relk {
        let iss_hex: HashSet<String> = issuer_keys.iter().map(|k| encode_hex(k)).collect();
        if relk.iter().any(|rk| {
            let low = rk.trim().to_ascii_lowercase();
            iss_hex.contains(&low) || fields.iss.iter().any(|ik| ik.eq_ignore_ascii_case(&low))
        }) {
            return Err(BntRefusal::new("bad-asset-args", "A release key may not also be an issuer key."));
        }
    }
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
    let mut col: Option<String> = None;
    let mut crit: Option<Vec<String>> = None;
    let mut present_keys: HashSet<String> = HashSet::with_capacity(entries.len());

    for (key, val) in entries {
        present_keys.insert(key.clone());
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
                    bcn = Some(format!("{}.{vout}", encode_hex(&tx_raw)));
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
            "col" => match val {
                CborVal::Bytes(b) if b.len() == 20 => col = Some(encode_hex(&b)),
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
        for ck in crit_keys {
            // Native verifier supports only core v1 fields (no unknown crit extensions).
            if !present_keys.contains(ck) {
                return None;
            }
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
            if sym.is_none() || c.is_some() || ctype.is_some() || col.is_some() {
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
        col,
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

pub(crate) fn load_ledger(services: &AppServices, summary: &SessionSummary) -> BntLedger {
    services
        .durable
        .get(&ledger_key(summary))
        .and_then(|raw| serde_json::from_str::<BntLedger>(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn deploy_matches_asset_id(deploy: &StoredBntDeploy, asset_id: &str) -> bool {
    let needle = asset_id.trim();
    if needle.is_empty() {
        return false;
    }
    if deploy.asset_id.eq_ignore_ascii_case(needle) {
        return true;
    }
    if deploy.txid.len() == 64 {
        if format!("{}_{}", deploy.txid, deploy.vout).eq_ignore_ascii_case(needle) {
            return true;
        }
        if deploy.vout <= u8::MAX as u32 {
            if let Ok(hash_id) = bnt_asset_id(&deploy.txid, deploy.vout as u8) {
                if hash_id.eq_ignore_ascii_case(needle) {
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
        } else {
            let mut recorded = spent_row.clone();
            recorded.spent = true;
            ledger.rows.push(recorded);
        }
    }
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
                col,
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
            .block_on(services.engine.list_all_bnt_basket_utxos(
                &summary.account_id,
                summary.generation,
            ))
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
    let out = services.durable.update_json(&key, BntLedger::default, f)?;
    services.notify_snapshot_changed();
    Ok(out)
}

pub(crate) fn save_ledger(services: &AppServices, summary: &SessionSummary, ledger: &BntLedger) {
    if let Ok(raw) = serde_json::to_string(ledger) {
        if services.durable.try_set(&ledger_key(summary), &raw, false).is_ok() {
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
                found_auth = true;
            }
        }
        if !found_auth {
            let mut spent_auth = authority.clone();
            spent_auth.authority = false;
            spent_auth.spent = true;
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
                    description: format!("Send {label} (BNT)"),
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
        "send-collectable"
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
            "description": format!("Sent {label}"),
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
    let mut txs_ef: Vec<String> = Vec::new();
    let mut deploys_ef: Vec<String> = Vec::new();
    if let Ok(beef) = handcash_bitcoin::beef::Beef::from_bytes(atomic_beef) {
        let mut seen_ef: HashSet<String> = HashSet::new();
        if let Ok(ef) = beef.ef_bytes_for(subject_txid) {
            txs_ef.push(encode_hex(&ef));
            seen_ef.insert(subject_txid.to_ascii_lowercase());
        }
        if let Ok(def) = beef.ef_bytes_for(&deploy.txid) {
            deploys_ef.push(encode_hex(&def));
            seen_ef.insert(deploy.txid.to_ascii_lowercase());
        }
        // Include all intermediate ancestor EF transactions so recipients can verify full BRC-255 ancestry (`HC-S18-11`).
        for tid in beef.txs.keys() {
            let low = tid.to_ascii_lowercase();
            if seen_ef.contains(&low) {
                continue;
            }
            if let Ok(ef) = beef.ef_bytes_for(&low) {
                txs_ef.push(encode_hex(&ef));
                seen_ef.insert(low);
            }
        }
    }
    if deploys_ef.is_empty() {
        if let Ok(Some((kind, bytes))) = services.engine.get_tx_source_bytes(
            &summary.account_id,
            summary.generation,
            &deploy.txid,
        ) {
            if kind == "beef" {
                if let Ok(dbeef) = handcash_bitcoin::beef::Beef::from_bytes(&bytes) {
                    if let Ok(def) = dbeef.ef_bytes_for(&deploy.txid) {
                        deploys_ef.push(encode_hex(&def));
                    }
                }
            }
        }
    }
    let mut wire = json!({
        "v": 1,
        "t": "transfer",
        "asset": asset_id,
        "deploy": format!("{}_{}", deploy.txid, deploy.vout),
        "senderIdentityKey": summary.identity_key.to_ascii_lowercase(),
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
    if !atomic_beef.is_empty() && atomic_beef.len() <= 220_000 {
        wire["beef"] = Value::String(BASE64.encode(atomic_beef));
    }
    let fallback = crate::messagebox::default_messagebox_base(services);
    let Ok(sealed) = crate::messagebox::seal_peer_message(
        deriver.root_key(),
        recipient_ik,
        &wire.to_string(),
        &crate::messagebox::iso_utc_from_ms(now_ms()),
    ) else {
        return false;
    };
    services.engine.runtime_handle().block_on(async {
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
    })
}

/// Burn open BNT units or an item by sending to `BNT_BURN_HOLDER` (matching TS `burnBntAsset`).
pub fn burn_bnt_asset(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    origin: Option<String>,
) -> BridgeReply {
    let mut req = match body.as_object() {
        Some(map) => map.clone(),
        None => serde_json::Map::new(),
    };
    req.insert(
        "recipient".to_string(),
        Value::String(BNT_BURN_HOLDER.to_string()),
    );
    transfer_bnt_asset(services, summary, deriver, &Value::Object(req), origin)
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
        }
    }
}

fn normalize_outpoint_key(op: &str) -> String {
    op.trim().to_ascii_lowercase().replace('_', ".")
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
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| is_bnt_asset_id(s));
    }
    if asset_id.is_none() {
        for tag in &tags {
            for prefix in ["bntft:", "bntnft:", "iptft:", "iptnft:", "bnt:"] {
                if let Some(rest) = tag.strip_prefix(prefix) {
                    let cand = rest.trim().to_ascii_lowercase();
                    if is_bnt_asset_id(&cand) {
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

    let entry = agg.entry(asset_id.clone()).or_insert_with(|| AggBntAsset {
        asset_id,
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
    let ledger = load_ledger(services, summary);
    let mut agg: std::collections::BTreeMap<String, AggBntAsset> = std::collections::BTreeMap::new();
    let mut seen_outpoints: HashSet<String> = HashSet::new();

    // Track every outpoint already represented (including spent rows) in the native ledger
    // so spent ledger rows are never resurrected from a lagging cache.
    for row in &ledger.rows {
        seen_outpoints.insert(normalize_outpoint_key(&row.outpoint));
    }

    let ledger_deploys: std::collections::HashMap<String, &StoredBntDeploy> = ledger
        .deploys
        .iter()
        .map(|d| (d.asset_id.to_ascii_lowercase(), d))
        .collect();

    // 1. Native durable BNT/IPT ledger rows.
    for deploy in &ledger.deploys {
        let active_rows: Vec<&StoredBntRow> = ledger
            .rows
            .iter()
            .filter(|r| {
                !r.spent
                    && r.asset_id.eq_ignore_ascii_case(&deploy.asset_id)
                    && r.basket != "direct-offers"
            })
            .collect();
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
        let id_low = deploy.asset_id.to_ascii_lowercase();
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
            },
        );
    }

    let mut recovered_deploys: Vec<StoredBntDeploy> = Vec::new();
    let engine_has_state = services
        .engine
        .has_wallet_state(&summary.account_id, summary.generation)
        .unwrap_or(false);
    let engine_bnt_rows = if engine_has_state {
        services
            .engine
            .block_on(services.engine.list_all_bnt_basket_utxos(
                &summary.account_id,
                summary.generation,
            ))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    // Recover deploy metadata from any BNT/IPT UTXO (including spent deploy outputs)
    // so BRC-39 / TS-created BNT NFTs and tokens keep their name, issuer, and art.
    for (utxo, script_bytes) in &engine_bnt_rows {
        if let Some(ParsedBntScript::Deploy { supply, fields, .. }) =
            script_bytes.as_deref().and_then(parse_bnt_script_output)
        {
            if utxo.txid.len() == 64 && utxo.vout <= u8::MAX as u32 {
                if let Ok(aid) = bnt_asset_id(&utxo.txid, utxo.vout as u8) {
                    let aid_low = aid.to_ascii_lowercase();
                    if !ledger_deploys.contains_key(&aid_low)
                        && !recovered_deploys
                            .iter()
                            .any(|d| d.asset_id.eq_ignore_ascii_case(&aid_low))
                    {
                        recovered_deploys.push(StoredBntDeploy {
                            asset_id: aid_low,
                            txid: utxo.txid.clone(),
                            vout: utxo.vout,
                            countersigned: fields.mode == BntMode::Countersign,
                            phase: None,
                            release_custody: None,
                            fields,
                            supply,
                            created_at_ms: 0,
                        });
                    }
                }
            }
        }
    }
    let mut combined_deploys = ledger_deploys;
    for d in &recovered_deploys {
        combined_deploys
            .entry(d.asset_id.to_ascii_lowercase())
            .or_insert(d);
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
    if let Ok(Some(tb)) = services.toolbox.open_if_exists(&summary.toolbox_db_name) {
        for row in tb.read_bnt_outputs() {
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
    }

    let mut out: Vec<SnapshotBntAsset> = agg
        .into_values()
        .filter(|a| a.outputs > 0 && (a.balance > 0 || a.authority))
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
    let hash_type = *sig_with_hash_type.last().unwrap() as u32;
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
fn verify_bnt_input_sig(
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
            let UnlockChunk::Data(holder_sig) = chunks.last().unwrap() else {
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
            beef_bytes,
            &subject_txid,
            false,
        ))
        .map_err(|e| format!("INVALID: BNT BEEF SPV verification failed: {e}"))?;
    for entry in beef.txs.into_values() {
        if let Some(tx) = entry.tx {
            if let Ok(tid) = tx.txid_hex() {
                txs_by_id.insert(tid, tx);
            }
        }
    }
    // Also hydrate optional deploy/ancestor EF txs from `proof` and local storage for
    // already-mined deploy ancestors whose inputs were pruned above a verified BUMP.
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
                    if let Ok(tx) = handcash_bitcoin::tx::Transaction::from_ef_bytes(&raw) {
                        if let Ok(tid) = tx.txid_hex() {
                            txs_by_id.entry(tid).or_insert(tx);
                        }
                    }
                }
            }
        }
    }
    if !txs_by_id.contains_key(deploy_txid) {
        if let Ok(Some((kind, bytes))) = services.engine.get_tx_source_bytes(
            &summary.account_id,
            summary.generation,
            deploy_txid,
        ) {
            if kind == "beef" {
                if let Ok(dbeef) = handcash_bitcoin::beef::Beef::from_bytes(&bytes) {
                    for entry in dbeef.txs.into_values() {
                        if let Some(tx) = entry.tx {
                            if let Ok(tid) = tx.txid_hex() {
                                txs_by_id.entry(tid).or_insert(tx);
                            }
                        }
                    }
                }
            } else if let Ok(tx) = handcash_bitcoin::tx::Transaction::from_bytes(&bytes) {
                if let Ok(tid) = tx.txid_hex() {
                    txs_by_id.entry(tid).or_insert(tx);
                }
            }
        }
    }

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
    let script_asset_id = match bnt_asset_id(&deploy.txid, deploy.vout as u8) {
        Ok(id) => id,
        Err(refusal) => return refusal.to_reply(),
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
    // (holds issuer key or release secret) or must return a BRC-253 holder-signed 0xC1 proposal.
    let release_secret_bytes: Option<Vec<u8>> = body
        .get("releaseSecret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|h| decode_hex(h).ok());
    let is_local_issuer = deploy
        .fields
        .iss
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&summary.identity_key));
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

    if !is_local_issuer && release_secret_bytes.is_none() {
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
        return match build_ipt_proposal_ef(&prop_inputs, &prop_outputs, amount) {
            Ok(prop) => BridgeReply {
                status: 200,
                body: json!({
                    "status": "proposal",
                    "assetId": asset_id,
                    "requestId": prop.request_id,
                    "ef": prop.ef_bytes,
                    "inputs": prop.input_outpoints,
                    "amount": amount.to_string(),
                    "recipient": recipient,
                    "acceptedBy": "pending-issuer",
                })
                .to_string(),
            },
            Err(refusal) => refusal.to_reply(),
        };
    }

    let is_multisig = deploy.fields.iss.len() > 1 || deploy.fields.m > 1;
    let ipt_issuer_priv = if release_secret_bytes.is_none() {
        match bnt_issuer_private_key(deriver, BntMode::Countersign) {
            Ok(k) => Some(k),
            Err(refusal) => return refusal.to_reply(),
        }
    } else {
        None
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
                    description: format!("Send {label} (IPT)"),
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
        "send-collectable"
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
            "description": format!("Sent {label}"),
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
            "phase": deploy.phase.as_deref().unwrap_or("active"),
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

#[cfg(test)]
mod tests {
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

    fn seed_test_funding_wallet(tag: &str) -> (std::path::PathBuf, std::sync::Arc<AppServices>, SessionSummary, KeyDeriver) {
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
            crate::ui::activity::activity_row_title(out_row, snap.activity_meta.get(&out_row.activity_id)),
            "Sent 2.5 SELF"
        );
        assert_eq!(
            crate::ui::activity::activity_row_title(in_row, snap.activity_meta.get(&in_row.activity_id)),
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
}
