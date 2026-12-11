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
    let ledger = load_ledger(services, summary);
    let mut out = Vec::new();
    for row in &ledger.rows {
        if row.spent || row.basket != basket {
            continue;
        }
        let Some(deploy) = ledger.deploys.iter().find(|d| d.asset_id == row.asset_id) else {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredBntRow {
    pub outpoint: String,
    pub txid: String,
    pub vout: u32,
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

fn push_clause(script: &mut Vec<u8>, fields: &BntDeployFields, holder_pub: &[u8; 33]) -> Result<(), BntRefusal> {
    push_data(script, holder_pub);
    if fields.mode == BntMode::Open {
        script.push(OP_CHECKSIG);
        return Ok(());
    }
    script.push(OP_CHECKSIGVERIFY);
    script.push(OP_IF);
    if fields.iss.len() == 1 && fields.m == 1 {
        let raw = decode_hex(&fields.iss[0])
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid issuer key."))?;
        push_data(script, &raw);
        script.push(OP_CHECKSIG);
    } else {
        script.push(OP_1 + (fields.m as u8) - 1);
        for k in &fields.iss {
            let raw = decode_hex(k)
                .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid issuer key."))?;
            push_data(script, &raw);
        }
        script.push(OP_1 + (fields.iss.len() as u8) - 1);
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
    let mut s = Vec::with_capacity(96);
    s.push(OP_IF);
    if fields.iss.len() == 1 && fields.m == 1 {
        let raw = decode_hex(&fields.iss[0])
            .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid issuer key."))?;
        push_data(&mut s, &raw);
        s.push(OP_CHECKSIG);
    } else {
        s.push(OP_1 + (fields.m as u8) - 1);
        for k in &fields.iss {
            let raw = decode_hex(k)
                .map_err(|_| BntRefusal::new("bad-asset-args", "Invalid issuer key."))?;
            push_data(&mut s, &raw);
        }
        s.push(OP_1 + (fields.iss.len() as u8) - 1);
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
        v
    } else if ai == 25 {
        let s = bytes.get(*pos..*pos + 2)?;
        *pos += 2;
        u16::from_be_bytes([s[0], s[1]]) as u64
    } else if ai == 26 {
        let s = bytes.get(*pos..*pos + 4)?;
        *pos += 4;
        u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as u64
    } else if ai == 27 {
        let s = bytes.get(*pos..*pos + 8)?;
        *pos += 8;
        u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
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
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                let k = match decode_cbor_val(bytes, pos, depth + 1)? {
                    CborVal::Text(s) => s,
                    _ => return None,
                };
                let v = decode_cbor_val(bytes, pos, depth + 1)?;
                out.push((k, v));
            }
            Some(CborVal::Map(out))
        }
        7 => match val {
            20 => Some(CborVal::Bool(false)),
            21 => Some(CborVal::Bool(true)),
            _ => Some(CborVal::Bool(false)),
        },
        _ => None,
    }
}

pub fn decode_bnt_payload(bytes: &[u8]) -> Option<BntDeployFields> {
    let mut pos = 0usize;
    let CborVal::Map(entries) = decode_cbor_val(bytes, &mut pos, 0)? else {
        return None;
    };
    let mut mode = BntMode::Open;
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

    for (key, val) in entries {
        match (key.as_str(), val) {
            ("mode", CborVal::Text(s)) => {
                mode = if s.eq_ignore_ascii_case("countersign") {
                    BntMode::Countersign
                } else {
                    BntMode::Open
                };
            }
            ("kind", CborVal::Text(s)) => {
                kind = if s.eq_ignore_ascii_case("item") {
                    BntKind::Item
                } else {
                    BntKind::Token
                };
            }
            ("iss", CborVal::Bytes(b)) if b.len() == 33 => {
                iss = vec![encode_hex(&b)];
            }
            ("iss", CborVal::Array(arr)) => {
                iss = arr
                    .into_iter()
                    .filter_map(|v| match v {
                        CborVal::Bytes(b) if b.len() == 33 => Some(encode_hex(&b)),
                        _ => None,
                    })
                    .collect();
            }
            ("m", CborVal::Uint(n)) => m = n as u32,
            ("bcn", CborVal::Bytes(b)) if b.len() == 36 => {
                let mut tx_raw = b[..32].to_vec();
                tx_raw.reverse();
                let vout = u32::from_le_bytes([b[32], b[33], b[34], b[35]]);
                bcn = Some(format!("{}.{vout}", encode_hex(&tx_raw)));
            }
            ("rel", CborVal::Bytes(b)) if b.len() == 20 => rel = Some(encode_hex(&b)),
            ("relk", CborVal::Array(arr)) => {
                let list: Vec<String> = arr
                    .into_iter()
                    .filter_map(|v| match v {
                        CborVal::Bytes(b) if b.len() == 33 => Some(encode_hex(&b)),
                        _ => None,
                    })
                    .collect();
                if !list.is_empty() {
                    relk = Some(list);
                }
            }
            ("k", CborVal::Uint(n)) => k = Some(n as u32),
            ("sil", CborVal::Uint(n)) => sil = Some(n),
            ("auth", CborVal::Bool(b)) => auth = b,
            ("max", CborVal::Uint(n)) => max = Some(n),
            ("size", CborVal::Uint(n)) => size = Some(n),
            ("sym", CborVal::Text(s)) => sym = Some(s),
            ("name", CborVal::Text(s)) => name = Some(s),
            ("dec", CborVal::Uint(n)) if n <= 18 => dec = Some(n as u8),
            ("icon", CborVal::Array(mut arr)) if arr.len() == 2 => {
                let bytes = match arr.pop() {
                    Some(CborVal::Bytes(b)) => b,
                    _ => Vec::new(),
                };
                let media_type = match arr.pop() {
                    Some(CborVal::Text(t)) => t,
                    _ => String::new(),
                };
                if !media_type.is_empty() && !bytes.is_empty() && bytes.len() <= BNT_MAX_ICON_BYTES {
                    icon = Some(BntMedia { media_type, bytes });
                }
            }
            ("ctype", CborVal::Text(s)) => ctype = Some(s),
            ("c", CborVal::Bytes(b)) if b.len() <= BNT_MAX_CONTENT_BYTES => c = Some(b),
            ("col", CborVal::Bytes(b)) if b.len() == 20 => col = Some(encode_hex(&b)),
            _ => {}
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
        *pos += 1;
        let slice = script.get(*pos..*pos + len)?;
        *pos += len;
        return Some(slice);
    }
    if op == OP_PUSHDATA2 {
        let len = u16::from_le_bytes([*script.get(*pos)?, *script.get(*pos + 1)?]) as usize;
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
        *pos += 4;
        let slice = script.get(*pos..*pos + len)?;
        *pos += len;
        return Some(slice);
    }
    None
}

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
        let mut val = 0u64;
        for (i, &b) in bytes.iter().enumerate() {
            if i < 8 {
                val |= (b as u64) << (i * 8);
            } else if b != 0 {
                return None;
            }
        }
        return Some(val);
    }
    None
}

fn parse_bnt_clause_holder(clause: &[u8]) -> Option<[u8; 33]> {
    if clause.len() < 35 || clause[0] != 0x21 {
        return None;
    }
    let prefix = clause[1];
    if prefix != 0x02 && prefix != 0x03 {
        return None;
    }
    if clause[34] != OP_CHECKSIG && clause[34] != OP_CHECKSIGVERIFY {
        return None;
    }
    let mut out = [0u8; 33];
    out.copy_from_slice(&clause[1..34]);
    Some(out)
}

#[derive(Debug, Clone)]
pub(crate) enum ParsedBntScript {
    Deploy {
        mode: BntMode,
        supply: u64,
        fields: BntDeployFields,
        holder: [u8; 33],
    },
    Held {
        mode: BntMode,
        asset_id: String,
        amount: u64,
        holder: [u8; 33],
    },
    Authority {
        mode: BntMode,
        asset_id: String,
        issued: Option<BntIssued>,
        holder: [u8; 33],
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
        let payload = read_script_push(script, &mut pos)?;
        if *script.get(pos)? != OP_2DROP || *script.get(pos + 1)? != OP_DROP {
            return None;
        }
        pos += 2;
        let holder = parse_bnt_clause_holder(&script[pos..])?;
        let mut fields = decode_bnt_payload(payload)?;
        fields.mode = mode;
        return Some(ParsedBntScript::Deploy {
            mode,
            supply,
            fields,
            holder,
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
            let holder = parse_bnt_clause_holder(&script[pos..])?;
            return Some(ParsedBntScript::Held {
                mode,
                asset_id,
                amount,
                holder,
            });
        }
        // Authority output: `<marker||assetId> OP_0 [<units> <members> OP_2DROP] OP_2DROP <clause>`
        let mut issued = None;
        if script.get(pos) != Some(&OP_2DROP) {
            let units = read_script_u64(script, &mut pos)?;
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
        let holder = parse_bnt_clause_holder(&script[pos..])?;
        return Some(ParsedBntScript::Authority {
            mode,
            asset_id,
            issued,
            holder,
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

pub(crate) fn save_ledger(services: &AppServices, summary: &SessionSummary, ledger: &BntLedger) {
    if let Ok(raw) = serde_json::to_string(ledger) {
        let _ = services.durable.set(&ledger_key(summary), &raw, false);
        services.notify_snapshot_changed();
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
    let ledger = load_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| d.asset_id == asset_id)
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
        .find(|r| !r.spent && r.asset_id == asset_id && r.authority)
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
) -> Result<(String, String, u64, StoredBntDeploy, Vec<StoredBntRow>), BntRefusal> {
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
    let ledger = load_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| d.asset_id == asset_id)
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
                && r.asset_id == asset_id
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
    Ok((asset_id, recipient, amount, deploy, chosen))
}

// ── Dispatch handlers ──────────────────────────────────────────────────────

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

    let outputs = vec![handcash_engine::SendOutputSpec {
        locking_script: deploy_script.clone(),
        satoshis: 1,
    }];
    let deploy_desc = format!(
        "{} {} deploy",
        if validated.fields.mode == BntMode::Countersign { "IPT" } else { "BNT" },
        validated.fields.kind.as_str()
    );
    let extra_new_outputs = vec![handcash_storage::NewOutputSpec {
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
    }];
    let sent = match services
        .engine
        .runtime_handle()
        .block_on(services.create_brc100_action_with_outputs_async(
            outputs,
            extra_new_outputs,
            format!("Issue {label} ({})", if validated.fields.mode == BntMode::Countersign { "IPT" } else { "BNT" }),
            origin.clone(),
            true,
            true,
            false,
        )) {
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

    let mut ledger = load_ledger(services, summary);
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
    save_ledger(services, summary, &ledger);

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
    let outputs = vec![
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
    let extra_new_outputs = vec![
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
    let sent = match services
        .engine
        .runtime_handle()
        .block_on(services.create_brc100_action_with_outputs_async(
            outputs,
            extra_new_outputs,
            format!("Mint {label} (BNT)"),
            origin.clone(),
            true,
            true,
            false,
        )) {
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

    let mut ledger = load_ledger(services, summary);
    for row in &mut ledger.rows {
        if row.outpoint == authority.outpoint {
            row.authority = false;
            if row.form == "authority" {
                row.spent = true;
            }
        }
    }
    ledger.rows.push(StoredBntRow {
        outpoint: format!("{}.0", sent.txid),
        txid: sent.txid.clone(),
        vout: 0,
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
    save_ledger(services, summary, &ledger);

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
    let (asset_id, recipient, amount, deploy, chosen) =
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
    let sent = match services
        .engine
        .runtime_handle()
        .block_on(services.create_brc100_action_with_outputs_async(
            outputs,
            extra_new_outputs,
            format!("Send {label} (BNT)"),
            origin.clone(),
            true,
            true,
            false,
        )) {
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

    let chosen_ops: HashSet<String> = chosen.iter().map(|r| r.outpoint.clone()).collect();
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
    let mut ledger = load_ledger(services, summary);
    for row in &mut ledger.rows {
        if chosen_ops.contains(&row.outpoint) {
            row.spent = true;
        }
    }
    if to_self {
        ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.0", sent.txid),
            txid: sent.txid.clone(),
            vout: 0,
            asset_id: asset_id.clone(),
            basket: basket.to_string(),
            form: "held".to_string(),
            amount,
            authority: false,
            issued: None,
            locking_script_hex: encode_hex(&pay_script),
            derivation_prefix: prefix_p,
            derivation_suffix: suffix_p,
            spent: false,
        });
    }
    if let Some((change_amt, change_script, prefix_c, suffix_c)) = change_info {
        ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.1", sent.txid),
            txid: sent.txid.clone(),
            vout: 1,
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
    save_ledger(services, summary, &ledger);

    let transfer_method = if deploy.fields.kind == BntKind::Item {
        "send-collectable"
    } else {
        "send-token"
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
            "at": now_ms(),
            "item": transfer_item_payload,
        }),
    );

    BridgeReply {
        status: 200,
        body: json!({
            "assetId": asset_id,
            "txid": sent.txid,
            "amount": amount.to_string(),
            "recipient": recipient,
            "delivered": to_self,
        })
        .to_string(),
    }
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

/// Ingest an inbound BRC-255/BRC-253 transfer wire message (`{"v":1,"t":"transfer",...}`)
/// delivered via BRC-33 messagebox (`BNT_BOX = "bnt"`), wire-compatible with
/// `src/wallet/bnt/wallet.ts:ingestTransfer`.
/// Returns `Ok(true)` if newly filed, `Ok(false)` if already present (idempotent),
/// `Err("INVALID:...")` for permanently invalid messages (safe to ACK), or
/// `Err("RETRY:...")` for transient/missing-deploy errors (keep un-ACKed).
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

    // Decode subject tx and optional deploy tx from `proof` (EF hex) or `beef` (base64).
    let mut txs_by_id: std::collections::HashMap<String, handcash_bitcoin::tx::Transaction> =
        std::collections::HashMap::new();
    let proof = wire.get("proof");
    let proof_subject_id = proof
        .and_then(|p| p.get("subject"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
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
                            txs_by_id.insert(tid, tx);
                        }
                    }
                }
            }
        }
    }
    if let Some(beef_b64) = wire.get("beef").and_then(Value::as_str) {
        if let Ok(beef_bytes) = BASE64.decode(beef_b64.trim()) {
            if let Ok(beef) = handcash_bitcoin::beef::Beef::from_bytes(&beef_bytes) {
                for entry in beef.txs.into_values() {
                    if let Some(tx) = entry.tx {
                        if let Ok(tid) = tx.txid_hex() {
                            txs_by_id.entry(tid).or_insert(tx);
                        }
                    }
                }
            }
        }
    }

    let subject_tx = proof_subject_id
        .as_deref()
        .and_then(|id| txs_by_id.get(id))
        .cloned()
        .or_else(|| {
            txs_by_id
                .iter()
                .find(|(id, _)| id.as_str() != deploy_txid)
                .map(|(_, tx)| tx.clone())
        })
        .ok_or_else(|| "INVALID: subject transaction missing from BNT delivery".to_string())?;
    let subject_txid = subject_tx
        .txid_hex()
        .map_err(|_| "INVALID: cannot hash subject tx".to_string())?;
    if subject_txid == deploy_txid {
        return Err("INVALID: deploy tx cannot be credited as a transfer".to_string());
    }

    // Resolve deploy metadata: existing ledger deploy first, otherwise parse from delivered deploy tx.
    let mut ledger = load_ledger(services, summary);
    let deploy_record = if let Some(existing) = ledger
        .deploys
        .iter()
        .find(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
        .cloned()
    {
        existing
    } else if let Some(dtx) = txs_by_id.get(deploy_txid) {
        let d_out = dtx
            .outputs
            .get(deploy_vout as usize)
            .ok_or_else(|| "INVALID: deploy vout out of range".to_string())?;
        let Some(ParsedBntScript::Deploy { supply, fields, .. }) =
            parse_bnt_script_output(&d_out.locking_script)
        else {
            return Err("INVALID: deploy output is not a valid BNT deploy script".to_string());
        };
        StoredBntDeploy {
            asset_id: asset_id.clone(),
            txid: deploy_txid.to_string(),
            vout: deploy_vout,
            countersigned: fields.mode == BntMode::Countersign,
            phase: if fields.mode == BntMode::Countersign {
                Some("active".to_string())
            } else {
                None
            },
            release_custody: if fields.mode == BntMode::Countersign {
                Some("issuer-only".to_string())
            } else {
                None
            },
            fields,
            supply,
            created_at_ms: now_ms(),
        }
    } else {
        return Err("RETRY: deploy transaction not present yet".to_string());
    };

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
    let mut verified_rows: Vec<(u32, String, u64, bool, Option<BntIssued>, Vec<u8>, String, String)> =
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
        let parsed = parse_bnt_script_output(&tx_out.locking_script)
            .ok_or_else(|| "INVALID: output is not a valid BNT script".to_string())?;
        let (form, amount, authority, issued, script_mode, script_asset, script_holder) = match parsed {
            ParsedBntScript::Held {
                mode,
                asset_id: aid,
                amount,
                holder,
            } => ("held".to_string(), amount, false, None, mode, aid, holder),
            ParsedBntScript::Authority {
                mode,
                asset_id: aid,
                issued,
                holder,
            } => ("authority".to_string(), 0, true, issued, mode, aid, holder),
            ParsedBntScript::Deploy { .. } => {
                return Err("INVALID: deploy output in transfer delivery".to_string());
            }
        };
        if script_asset != asset_id || script_mode != deploy_record.fields.mode {
            return Err("INVALID: output asset or mode mismatch".to_string());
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

    if !ledger
        .deploys
        .iter()
        .any(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
    {
        ledger.deploys.push(deploy_record.clone());
    }

    for (vout, form, amount, authority, issued, script_bytes, prefix, suffix) in verified_rows {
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
                satoshis: 1,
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
        ledger.rows.push(StoredBntRow {
            outpoint: outpoint.clone(),
            txid: subject_txid.clone(),
            vout,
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
        });
        if !is_self_sender {
            ledger.row_senders.insert(norm_op, from.clone());
        }
        if form != "authority" {
            total_received = total_received.saturating_add(amount);
        }
        added_count += 1;
    }

    if added_count == 0 {
        return Ok(false);
    }

    save_ledger(services, summary, &ledger);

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
        normalized.insert("relk".to_string(), json!([own_ik]));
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
    let validated = match validate_issue_countersigned_args(body, &summary.identity_key) {
        Ok(v) => v,
        Err(refusal) => return refusal.to_reply(),
    };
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
    let outputs = vec![handcash_engine::SendOutputSpec {
        locking_script: deploy_script.clone(),
        satoshis: 1,
    }];
    let extra_new_outputs = vec![handcash_storage::NewOutputSpec {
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
    }];
    let sent = match services
        .engine
        .runtime_handle()
        .block_on(services.create_brc100_action_with_outputs_async(
            outputs,
            extra_new_outputs,
            format!("Issue {label} (IPT)"),
            origin.clone(),
            true,
            true,
            false,
        )) {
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

    let mut ledger = load_ledger(services, summary);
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
    save_ledger(services, summary, &ledger);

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
) -> Result<(String, String, u64, StoredBntDeploy, Vec<StoredBntRow>), BntRefusal> {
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
    let ledger = load_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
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
        .filter(|r| !r.spent && r.asset_id.eq_ignore_ascii_case(&asset_id) && r.form != "authority" && r.amount > 0)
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
    Ok((deploy.asset_id.clone(), recipient, amount, deploy, chosen))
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
    let (asset_id, recipient, amount, deploy, chosen) =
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
        let hk = derive_holder_privkey(
            deriver,
            BntMode::Countersign,
            &row.derivation_prefix,
            &row.derivation_suffix,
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
                    issuer_keys: vec![deriver.root_key().clone()],
                    is_multisig,
                }
            };
            handcash_engine::CustomTxInput {
                txid: row.txid.clone(),
                vout: row.vout,
                satoshis: 1,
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

    let chosen_ops: HashSet<String> = chosen.iter().map(|r| r.outpoint.clone()).collect();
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
    let mut ledger = load_ledger(services, summary);
    for row in &mut ledger.rows {
        if chosen_ops.contains(&row.outpoint) {
            row.spent = true;
        }
    }
    if to_self {
        ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.0", sent.txid),
            txid: sent.txid.clone(),
            vout: 0,
            asset_id: asset_id.clone(),
            basket: basket.to_string(),
            form: "held".to_string(),
            amount,
            authority: false,
            issued: None,
            locking_script_hex: encode_hex(&pay_script),
            derivation_prefix: prefix_p,
            derivation_suffix: suffix_p,
            spent: false,
        });
    }
    if let Some((change_amt, change_script, prefix_c, suffix_c)) = change_info {
        ledger.rows.push(StoredBntRow {
            outpoint: format!("{}.1", sent.txid),
            txid: sent.txid.clone(),
            vout: 1,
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
    save_ledger(services, summary, &ledger);

    let transfer_method = if deploy.fields.kind == BntKind::Item {
        "send-collectable"
    } else {
        "send-token"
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
            "at": now_ms(),
            "item": transfer_item_payload,
        }),
    );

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
            "delivered": to_self,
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
    let ledger = load_ledger(services, summary);
    let deploy = ledger
        .deploys
        .iter()
        .find(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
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
    let ledger_snap = load_ledger(services, summary);
    let deploy = match ledger_snap
        .deploys
        .iter()
        .find(|d| d.asset_id.eq_ignore_ascii_case(&asset_id))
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
    // If the live beacon UTXO is known in storage, spend it directly with CustomInputAuth::IptBeaconIssuer.
    let beacon_utxo: Option<(String, u32)> = {
        let norm_bcn = genesis_beacon.trim().to_ascii_lowercase().replace('_', ".");
        if let Some((b_txid, b_vout_s)) = norm_bcn.split_once('.') {
            if let Ok(b_vout) = b_vout_s.parse::<u32>() {
                let has_parent = services
                    .engine
                    .runtime_handle()
                    .block_on(services.engine.list_utxos_by_basket(
                        &summary.account_id,
                        summary.generation,
                        "iptbeacon".to_string(),
                    ))
                    .unwrap_or_default()
                    .iter()
                    .any(|(u, _)| u.txid.eq_ignore_ascii_case(b_txid) && u.vout == b_vout);
                if has_parent {
                    Some((b_txid.to_string(), b_vout))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };
    let sent_res = if let Some((b_txid, b_vout)) = beacon_utxo {
        services.engine.runtime_handle().block_on(async {
            crate::native_services::ensure_holding_fresh(services).await?;
            services
                .engine
                .execute_custom_inputs_tx(
                    handcash_engine::ExecuteCustomInputsTxRequest {
                        account_id: summary.account_id.clone(),
                        generation: summary.generation,
                        custom_inputs: vec![handcash_engine::CustomTxInput {
                            txid: b_txid,
                            vout: b_vout,
                            satoshis: 1,
                            auth: handcash_engine::CustomInputAuth::IptBeaconIssuer(deriver.root_key().clone()),
                            source_beef: None,
                        }],
                        outputs,
                        new_outputs: Vec::new(),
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
        })
    } else {
        services
            .engine
            .runtime_handle()
            .block_on(services.create_brc100_action_with_outputs_async(
                outputs,
                Vec::new(),
                format!("Retire IPT asset {asset_id}"),
                origin.clone(),
                true,
                true,
                false,
            ))
    };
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
    let mut ledger = load_ledger(services, summary);
    for d in &mut ledger.deploys {
        if d.asset_id.eq_ignore_ascii_case(&asset_id) {
            d.phase = Some("released".to_string());
        }
    }
    save_ledger(services, summary, &ledger);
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
    let ledger = load_ledger(services, summary);
    let mut assets = Vec::new();
    for deploy in &ledger.deploys {
        if deploy.fields.mode != BntMode::Countersign && !deploy.countersigned {
            continue;
        }
        let active_rows: Vec<&StoredBntRow> = ledger
            .rows
            .iter()
            .filter(|r| !r.spent && r.asset_id.eq_ignore_ascii_case(&deploy.asset_id))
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
}
