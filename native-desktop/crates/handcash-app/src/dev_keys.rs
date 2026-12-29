// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Developer keys — isolated server wallet keys (deterministic BRC-42 derivation under
//! `[2, "handcash server wallet"]`) plus revocable BRC-52 server authorization certificates,
//! remote Toolbox storage RPC (BRC-103/104 AuthFetch), funding, and recovery.
//!
//! 1:1 parity with `src/wallet/devKeys.ts` and `src/wallet/devServerCertificate.ts`, while
//! also preserving and reading any existing `handcash.devKeys.v1` records so existing
//! account dev keys remain visible and recoverable.

use crate::messagebox::iso_utc_from_ms;
use crate::state::{now_ms, AppServices};
use base64::Engine as _;
use handcash_bitcoin::beef::{Beef, BeefTx};
use handcash_bitcoin::issuer::verify_issuer_identity_package;
use handcash_bitcoin::signer::{
    p2pkh_locking_script_from_pubkey, sign_p2pkh_input, SIGHASH_ALL_FORKID,
};
use handcash_bitcoin::tx::Transaction;
use handcash_engine::send::{BRC29_PROTOCOL, DEFAULT_SAT_PER_KB};
use handcash_machines::server_wallet_recover::{
    DevWalletRecoverPlan as MachineRecoverPlan, PendingDevRecover as MachinePendingRecover,
    ServerWalletRecoverEvent, ServerWalletRecoverMachine,
};
use handcash_machines::EffectActor;
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    anyone_private_key, bap_id_for_address, decrypt_brc2, encrypt_brc2, parse_public_key_hex,
    Counterparty, KeyDeriver, SecretKeyBytes,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

/// BRC-42 protocol for derived server wallet keys (`DEV_KEY_PROTOCOL` in `src/wallet/devKeys.ts`).
pub const DEV_KEY_PROTOCOL: (u8, &str) = (2, "handcash server wallet");
/// Canonical TS durable storage key (`storageRegistry.devKeys.key`).
pub const DEV_KEYS_LEDGER_KEY: &str = "handcash.serverWallet.ledger.v1";
/// Legacy Rust stub storage key (preserved & read so existing records remain visible).
pub const LEGACY_RUST_DEV_KEYS_KEY: &str = "handcash.devKeys.v1";
/// Unfunded BRC-52 revocation outpoint (`DEV_SERVER_NULL_OUTPOINT`).
pub const DEV_SERVER_NULL_OUTPOINT: &str =
    "0000000000000000000000000000000000000000000000000000000000000000.0";

const PAGE_SIZE: u64 = 1000;
const ITEM_STORAGE_BASKET: &str = "1sat";
const TOKEN_BASKET: &str = "bntft";
pub(crate) const BRC104_AUTH_VERSION: &str = "0.1";
const AUTH_VERSION: &str = BRC104_AUTH_VERSION;

/// SHA-256("HandCash developer server") as base64 BRC-52 certificate type id.
pub fn dev_server_cert_type() -> String {
    base64::engine::general_purpose::STANDARD.encode(sha256(b"HandCash developer server"))
}

/// Pinned HandCash Toolbox storage identity public key for new keys.
pub fn default_dev_wallet_storage_identity_key(chain: &str) -> &'static str {
    crate::service_directory::default_handcash_wallet_storage_identity_key(chain)
}

/// Bootstrap HTTPS endpoint for HandCash's own Toolbox storage identity.
pub fn default_dev_wallet_storage_url(chain: &str) -> String {
    crate::service_directory::bootstrap_wallet_storage_endpoints_by_identity_for_chain(
        default_dev_wallet_storage_identity_key(chain),
        Some(chain),
    )
    .first()
    .copied()
    .unwrap_or_default()
    .to_string()
}

/// Where a v1 or v2 server wallet that saved no storage URL was opened.
pub fn babbage_dev_wallet_storage_url(chain: &str) -> String {
    let prefix = if chain == "main" { "" } else { "staging-" };
    format!("https://{prefix}storage.babbage.systems")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDevFund {
    pub txid: String,
    pub output_index: u32,
    pub satoshis: u64,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDevRecover {
    pub txid: String,
    pub atomic_beef_b64: String,
    pub satoshis: u64,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DevKeyMaterial {
    Derived,
    Bap {
        #[serde(rename = "bapId")]
        bap_id: String,
        seq: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevKeyWallet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_identity_key: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub storage_url: String,
    #[serde(default)]
    pub pending_funds: Vec<PendingDevFund>,
    #[serde(default)]
    pub pending_recover: Option<PendingDevRecover>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevServerCertificate {
    #[serde(rename = "type")]
    pub cert_type: String,
    pub serial_number: String,
    pub subject: String,
    pub certifier: String,
    pub revocation_outpoint: String,
    pub fields: BTreeMap<String, String>,
    pub keyring: BTreeMap<String, String>,
    pub signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevKeyRecord {
    pub n: u32,
    pub material: DevKeyMaterial,
    pub wallet: Option<DevKeyWallet>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_updated_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<DevServerCertificate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevKeyLedger {
    pub v: u32,
    pub next: u32,
    pub keys: Vec<DevKeyRecord>,
    /// Irreversible removal tombstones (`n` string -> removal epoch ms).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub removed: BTreeMap<String, i64>,
    /// Settled fund outpoints (`txid:outputIndex` lowercase -> epoch ms).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settled_funds: BTreeMap<String, i64>,
    /// Settled recovery txids (`txid` lowercase -> epoch ms).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settled_recovers: BTreeMap<String, i64>,
}

impl Default for DevKeyLedger {
    fn default() -> Self {
        Self {
            v: 3,
            next: 1,
            keys: Vec::new(),
            removed: BTreeMap::new(),
            settled_funds: BTreeMap::new(),
            settled_recovers: BTreeMap::new(),
        }
    }
}

/// Preserved legacy Rust stub record stored under `handcash.devKeys.v1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyRustDevKeyRecord {
    pub id: String,
    pub public_key: String,
    pub created_at: i64,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DevWalletSummary {
    pub money: u64,
    pub money_outputs: usize,
    pub items: usize,
    pub tokens: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DevWalletCacheEntry {
    pub summary: Option<DevWalletSummary>,
    pub error: Option<String>,
    pub refreshing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevWalletStatus {
    Loading,
    Ready {
        summary: DevWalletSummary,
    },
    Settling {
        summary: Option<DevWalletSummary>,
        funding: u64,
        recovering: u64,
    },
    Unreachable {
        summary: Option<DevWalletSummary>,
        error: String,
    },
}

impl DevWalletStatus {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready { .. } => "ready",
            Self::Settling { .. } => "settling",
            Self::Unreachable { .. } => "unreachable",
        }
    }

    pub fn holdings(&self) -> Option<&DevWalletSummary> {
        match self {
            Self::Loading => None,
            Self::Ready { summary } => Some(summary),
            Self::Settling { summary, .. } | Self::Unreachable { summary, .. } => summary.as_ref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevKeySignView {
    pub bap_id: String,
    pub seq: u32,
    pub name: Option<String>,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevKeyCertView {
    pub serial_number: String,
    pub certifier: String,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevKeyWalletView {
    pub status: DevWalletStatus,
    pub storage_host: String,
    pub refreshing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevKeyView {
    pub n: u32,
    pub public_key: Option<String>,
    pub created_at: i64,
    pub label: Option<String>,
    pub sign: Option<DevKeySignView>,
    pub certificate: Option<DevKeyCertView>,
    pub wallet: Option<DevKeyWalletView>,
    /// Present only for preserved legacy Rust stub records from `handcash.devKeys.v1`.
    pub legacy_stub: Option<LegacyRustDevKeyRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevWalletRecoverPlan {
    Recover { satoshis: u64 },
    Finish { pending: PendingDevRecover },
    Refuse { reason: &'static str },
}

pub fn dev_wallet_status(
    wallet: &DevKeyWallet,
    read: Option<&DevWalletCacheEntry>,
) -> DevWalletStatus {
    let refreshing = read.map(|r| r.refreshing).unwrap_or(false);
    let summary = read.and_then(|r| r.summary.clone());
    if let Some(err) = read.and_then(|r| r.error.as_ref()) {
        if !refreshing {
            return DevWalletStatus::Unreachable {
                summary,
                error: err.clone(),
            };
        }
    }
    let funding: u64 = wallet.pending_funds.iter().map(|f| f.satoshis).sum();
    let recovering = wallet.pending_recover.as_ref().map(|r| r.satoshis).unwrap_or(0);
    if !wallet.pending_funds.is_empty() || wallet.pending_recover.is_some() {
        return DevWalletStatus::Settling {
            summary,
            funding,
            recovering,
        };
    }
    match summary {
        Some(s) => DevWalletStatus::Ready { summary: s },
        None => DevWalletStatus::Loading,
    }
}

pub fn host_of(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(trimmed)
        .to_string()
}

pub const DEV_KEY_FUND_PRESETS: [u64; 3] = [1_000, 10_000, 100_000];

pub fn dev_wallet_holdings(status: &DevWalletStatus) -> Option<&DevWalletSummary> {
    match status {
        DevWalletStatus::Loading => None,
        DevWalletStatus::Ready { summary } => Some(summary),
        DevWalletStatus::Settling { summary, .. } | DevWalletStatus::Unreachable { summary, .. } => {
            summary.as_ref()
        }
    }
}

pub fn dev_key_short_pubkey(public_key: &str) -> String {
    if public_key.len() <= 16 {
        return public_key.to_string();
    }
    format!("{}…{}", &public_key[..8], &public_key[public_key.len() - 6..])
}

pub fn dev_key_sign_label(key: &DevKeyView) -> Option<String> {
    let sign = key.sign.as_ref()?;
    if key.public_key.is_none() {
        return Some("Another identity".to_string());
    }
    if sign.active {
        if let Some(ref name) = sign.name {
            return Some(format!("Signs as {name}"));
        }
    }
    Some("Signing retired".to_string())
}

fn sign_risk_copy(name: &str) -> String {
    format!(
        "Whoever holds this key can rotate {name}’s identity key and take the identity from you. Rotate the identity key on Identity to retire it."
    )
}

pub fn dev_key_sign_note(key: &DevKeyView) -> String {
    if key.public_key.is_none() {
        return "Present the identity it signs as to use it.".to_string();
    }
    if let Some(ref sign) = key.sign {
        if sign.active {
            return sign_risk_copy(sign.name.as_deref().unwrap_or("this"));
        }
    }
    "An identity key rotation retired it. It no longer signs.".to_string()
}

pub fn dev_key_copy_body(key: &DevKeyView) -> String {
    if let Some(ref sign) = key.sign {
        if sign.active {
            if let Some(ref name) = sign.name {
                return sign_risk_copy(name);
            }
        }
    }
    if key.certificate.as_ref().is_some_and(|c| c.active) {
        return "Copies the isolated server wallet key and its revocable BRC-52 certificate. Revoke the certificate any time from this card.".to_string();
    }
    "It can spend what you fund it with, and nothing else.".to_string()
}

pub fn dev_key_removable(key: &DevKeyView) -> bool {
    if key.legacy_stub.is_some() {
        return true;
    }
    if key.sign.as_ref().is_some_and(|s| s.active) {
        return false;
    }
    let Some(ref wallet) = key.wallet else {
        return true;
    };
    matches!(
        wallet.status,
        DevWalletStatus::Ready {
            summary: DevWalletSummary {
                money: 0,
                items: 0,
                tokens: 0,
                ..
            }
        }
    )
}

pub fn dev_key_recoverable(key: &DevKeyView) -> bool {
    let Some(ref wallet) = key.wallet else {
        return false;
    };
    if matches!(wallet.status, DevWalletStatus::Settling { recovering, .. } if recovering > 0) {
        return true;
    }
    dev_wallet_holdings(&wallet.status).is_some_and(|s| s.money > 0)
}

pub fn dev_key_wallet_note(status: &DevWalletStatus, host: &str) -> String {
    match status {
        DevWalletStatus::Loading => format!("Reading {host}…"),
        DevWalletStatus::Ready { .. } => {
            format!("Stored on {host}. Only your server spends it.")
        }
        DevWalletStatus::Unreachable { error, .. } => {
            let lower = error.to_ascii_lowercase();
            if lower.contains("http 401")
                || lower.contains("err_auth_failed")
                || lower.contains("authentication failed")
            {
                format!("Authentication failed on {host}: {error}")
            } else if lower.contains("internal error") {
                format!("{host} error: {error}")
            } else {
                format!("Can’t reach {host}: {error}")
            }
        }
        DevWalletStatus::Settling {
            funding,
            recovering,
            ..
        } => {
            let mut parts = Vec::new();
            if *funding > 0 {
                parts.push(format!("{funding} sats on its way to the server"));
            }
            if *recovering > 0 {
                parts.push(format!(
                    "{recovering} sats on its way back — Recover finishes it"
                ));
            }
            parts.join(" · ")
        }
    }
}

// ── Ledger parsing, v1/v2 migration & legacy handcash.devKeys.v1 preservation ──

fn parse_v1_funds(raw: &Value, identity_key: &str) -> Vec<PendingDevFund> {
    let sender = identity_key.trim().to_ascii_lowercase();
    let gen = raw.get("generation").and_then(Value::as_u64);
    let mut funds = Vec::new();
    let Some(outputs) = raw.get("outputs").and_then(Value::as_array) else {
        return funds;
    };
    for out in outputs {
        if out.get("generation").and_then(Value::as_u64) != gen {
            continue;
        }
        let Some(lock) = out.get("lock") else {
            continue;
        };
        if lock.get("kind").and_then(Value::as_str) != Some("brc29") {
            continue;
        }
        let lock_sender = lock
            .get("sender")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());
        if lock_sender.as_deref() != Some(sender.as_str()) {
            continue;
        }
        let Some(prefix) = lock.get("derivationPrefix").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(suffix) = lock.get("derivationSuffix").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let outpoint = out.get("outpoint").and_then(Value::as_str).unwrap_or_default();
        let Some((txid, vout_str)) = outpoint.split_once('.') else {
            continue;
        };
        if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(vout) = vout_str.parse::<u32>() else {
            continue;
        };
        let satoshis = out.get("satoshis").and_then(Value::as_u64).unwrap_or(0);
        funds.push(PendingDevFund {
            txid: txid.to_ascii_lowercase(),
            output_index: vout,
            satoshis,
            derivation_prefix: prefix.to_string(),
            derivation_suffix: suffix.to_string(),
        });
    }
    funds
}

/// Normalize a persisted `DevKeyWallet`: heal known HandCash storage URLs
/// (including legacy `wallet-storage.handcash.io` and `workers.dev`) to their
/// pinned `storage_identity_key`, while preserving third-party/Babbage URLs verbatim.
fn normalize_dev_key_wallet(mut wallet: DevKeyWallet) -> DevKeyWallet {
    let explicit_key = wallet
        .storage_identity_key
        .as_deref()
        .map(str::trim)
        .filter(|s| crate::service_directory::is_compressed_secp256k1_hex(s))
        .map(str::to_ascii_lowercase);
    let raw_url = wallet.storage_url.trim().to_string();
    let known_from_url = (!raw_url.is_empty())
        .then(|| crate::service_directory::known_wallet_storage_identity_key_for_url(&raw_url))
        .flatten();
    let effective_key = explicit_key.or_else(|| known_from_url.map(str::to_string));
    wallet.storage_identity_key = effective_key;
    if wallet.storage_identity_key.is_some() && known_from_url.is_some() {
        wallet.storage_url.clear();
    } else {
        wallet.storage_url = raw_url;
    }
    wallet
}

pub fn resolved_dev_wallet_storage_endpoint(
    services: &AppServices,
    wallet: &DevKeyWallet,
    chain: &str,
) -> crate::service_directory::ResolvedServiceEndpoint {
    crate::service_directory::resolve_wallet_storage_endpoint(
        services,
        wallet.storage_identity_key.as_deref(),
        (!wallet.storage_url.is_empty()).then_some(wallet.storage_url.as_str()),
        chain,
    )
}

/// Parse a JSON string as a v1, v2, or v3 `DevKeyLedger` (migrating v1/v2 identically to TS).
pub fn parse_dev_key_ledger_json(raw: &str, chain: &str, identity_key: &str) -> Option<DevKeyLedger> {
    let val: Value = serde_json::from_str(raw).ok()?;
    if !val.is_object() {
        return None;
    }
    let v = val.get("v").and_then(Value::as_u64)?;
    if v == 3 {
        let mut ledger: DevKeyLedger = serde_json::from_value(val).ok()?;
        for rec in &mut ledger.keys {
            if let Some(w) = rec.wallet.take() {
                rec.wallet = Some(normalize_dev_key_wallet(w));
            }
        }
        return Some(ledger);
    }
    if v == 1 || v == 2 {
        let generation = val.get("generation").and_then(Value::as_u64)? as u32;
        let storage_url = if v == 2 {
            val.get("storageUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| babbage_dev_wallet_storage_url(chain))
        } else {
            babbage_dev_wallet_storage_url(chain)
        };
        let pending_funds = if v == 1 {
            parse_v1_funds(&val, identity_key)
        } else {
            val.get("pendingFunds")
                .and_then(|pf| serde_json::from_value::<Vec<PendingDevFund>>(pf.clone()).ok())
                .unwrap_or_default()
        };
        let pending_recover = val
            .get("pendingRecover")
            .and_then(|pr| serde_json::from_value::<Option<PendingDevRecover>>(pr.clone()).ok())
            .flatten();
        let wallet = normalize_dev_key_wallet(DevKeyWallet {
            storage_identity_key: None,
            storage_url,
            pending_funds,
            pending_recover,
        });
        return Some(DevKeyLedger {
            v: 3,
            next: generation.saturating_add(1),
            keys: vec![DevKeyRecord {
                n: generation,
                material: DevKeyMaterial::Derived,
                wallet: Some(wallet),
                created_at: 0,
                label: None,
                label_updated_at: None,
                certificate: None,
                revoked_at: None,
            }],
            removed: BTreeMap::new(),
            settled_funds: BTreeMap::new(),
            settled_recovers: BTreeMap::new(),
        });
    }
    None
}

fn normalize_fund_key(txid: &str, output_index: u32) -> String {
    format!("{}:{}", txid.trim().to_ascii_lowercase(), output_index)
}

fn scrub_wallet(
    wallet: Option<DevKeyWallet>,
    settled_funds: &BTreeMap<String, i64>,
    settled_recovers: &BTreeMap<String, i64>,
) -> Option<DevKeyWallet> {
    let mut w = normalize_dev_key_wallet(wallet?);
    w.pending_funds
        .retain(|f| !settled_funds.contains_key(&normalize_fund_key(&f.txid, f.output_index)));
    if let Some(ref pr) = w.pending_recover {
        if settled_recovers.contains_key(&pr.txid.trim().to_ascii_lowercase()) {
            w.pending_recover = None;
        }
    }
    Some(w)
}

/// Deterministic, commutative CRDT merge of two DevKeyLedger v3 snapshots
/// (1:1 with TS `mergeDevKeyLedgers` in `src/wallet/accountMetadata.ts`):
/// - `next` is create-only monotonic (`max(a.next, b.next, max_n + 1, 1)`).
/// - `removed` tombstones are irreversible: a removed key `n` is never resurrected.
/// - `revoked_at` is irreversible: earliest positive timestamp wins.
/// - `settled_funds` and `settled_recovers` prevent stale replicas resurrecting settled ops.
pub fn merge_dev_key_ledgers(
    a: Option<&DevKeyLedger>,
    b: Option<&DevKeyLedger>,
    external_removed: &BTreeMap<String, i64>,
) -> DevKeyLedger {
    let mut removed: BTreeMap<String, i64> = BTreeMap::new();
    for (k, v) in external_removed {
        if *v > 0 {
            let entry = removed.entry(k.trim().to_string()).or_insert(0);
            *entry = (*entry).max(*v);
        }
    }
    for src in [a, b].into_iter().flatten() {
        for (k, v) in &src.removed {
            if *v > 0 {
                let entry = removed.entry(k.trim().to_string()).or_insert(0);
                *entry = (*entry).max(*v);
            }
        }
    }

    let mut settled_funds: BTreeMap<String, i64> = BTreeMap::new();
    let mut settled_recovers: BTreeMap<String, i64> = BTreeMap::new();
    for src in [a, b].into_iter().flatten() {
        for (k, v) in &src.settled_funds {
            if *v > 0 {
                let norm = k.trim().to_ascii_lowercase();
                let entry = settled_funds.entry(norm).or_insert(0);
                *entry = (*entry).max(*v);
            }
        }
        for (k, v) in &src.settled_recovers {
            if *v > 0 {
                let norm = k.trim().to_ascii_lowercase();
                let entry = settled_recovers.entry(norm).or_insert(0);
                *entry = (*entry).max(*v);
            }
        }
    }

    let mut by_n: BTreeMap<u32, DevKeyRecord> = BTreeMap::new();
    let mut insert = |rec: &DevKeyRecord| {
        if rec.n == 0 || removed.contains_key(&rec.n.to_string()) {
            return;
        }
        let mut clean = rec.clone();
        clean.wallet = scrub_wallet(clean.wallet, &settled_funds, &settled_recovers);
        let Some(existing) = by_n.get_mut(&clean.n) else {
            by_n.insert(clean.n, clean);
            return;
        };
        let rev_a = existing.revoked_at.filter(|&t| t > 0);
        let rev_b = clean.revoked_at.filter(|&t| t > 0);
        existing.revoked_at = match (rev_a, rev_b) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        };
        let lbl_at_a = existing.label_updated_at.filter(|&t| t > 0);
        let lbl_at_b = clean.label_updated_at.filter(|&t| t > 0);
        let lbl_a = existing.label.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let lbl_b = clean.label.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let (merged_label, merged_label_at) = match (lbl_at_a, lbl_at_b) {
            (Some(ta), Some(tb)) if ta > tb => (lbl_a, Some(ta)),
            (Some(ta), Some(tb)) if tb > ta => (lbl_b, Some(tb)),
            (Some(t), Some(_)) => (match (lbl_a, lbl_b) {
                (Some(a), Some(b)) => Some(if a <= b { a } else { b }),
                (a, b) => a.or(b),
            }, Some(t)),
            (Some(ta), None) => (lbl_a, Some(ta)),
            (None, Some(tb)) => (lbl_b, Some(tb)),
            (None, None) => (match (lbl_a, lbl_b) {
                (Some(a), Some(b)) => Some(if a <= b { a } else { b }),
                (a, b) => a.or(b),
            }, None),
        };
        existing.label = merged_label;
        existing.label_updated_at = merged_label_at;
        // Deterministic tie-break for certificate if both sides hold different certs
        if existing.certificate.is_none() {
            existing.certificate = clean.certificate;
        } else if let (Some(ca), Some(cb)) = (&existing.certificate, &clean.certificate) {
            if cb.serial_number < ca.serial_number {
                existing.certificate = Some(cb.clone());
            }
        }
        existing.created_at = if existing.created_at > 0 && clean.created_at > 0 {
            existing.created_at.min(clean.created_at)
        } else {
            existing.created_at.max(clean.created_at)
        };
        match (&mut existing.wallet, clean.wallet) {
            (Some(wa), Some(wb)) => {
                wa.storage_identity_key = match (wa.storage_identity_key.take(), wb.storage_identity_key) {
                    (Some(ka), Some(kb)) => Some(if ka <= kb { ka } else { kb }),
                    (a, b) => a.or(b),
                };
                let merged_url = match (wa.storage_url.is_empty(), wb.storage_url.is_empty()) {
                    (false, false) => {
                        if wa.storage_url <= wb.storage_url {
                            wa.storage_url.clone()
                        } else {
                            wb.storage_url
                        }
                    }
                    (false, true) => wa.storage_url.clone(),
                    (true, false) => wb.storage_url,
                    (true, true) => String::new(),
                };
                if wa.storage_identity_key.is_some()
                    && crate::service_directory::known_wallet_storage_identity_key_for_url(&merged_url)
                        .is_some()
                {
                    wa.storage_url.clear();
                } else {
                    wa.storage_url = merged_url;
                }
                let mut funds: BTreeMap<String, PendingDevFund> = BTreeMap::new();
                for f in wa.pending_funds.drain(..).chain(wb.pending_funds.into_iter()) {
                    let fk = normalize_fund_key(&f.txid, f.output_index);
                    if !settled_funds.contains_key(&fk) {
                        funds.entry(fk).or_insert(f);
                    }
                }
                wa.pending_funds = funds.into_values().collect();
                wa.pending_funds
                    .sort_by(|x, y| x.txid.cmp(&y.txid).then_with(|| x.output_index.cmp(&y.output_index)));
                let merged_pr = match (wa.pending_recover.take(), wb.pending_recover) {
                    (Some(pa), Some(pb)) => Some(if pb.txid < pa.txid { pb } else { pa }),
                    (Some(p), None) | (None, Some(p)) => Some(p),
                    (None, None) => None,
                };
                wa.pending_recover = merged_pr
                    .filter(|pr| !settled_recovers.contains_key(&pr.txid.trim().to_ascii_lowercase()));
            }
            (None, Some(wb)) => existing.wallet = Some(wb),
            _ => {}
        }
    };

    for src in [a, b].into_iter().flatten() {
        for rec in &src.keys {
            insert(rec);
        }
    }

    let keys: Vec<DevKeyRecord> = by_n.into_values().collect();
    let mut max_n = 0u32;
    for k in &keys {
        max_n = max_n.max(k.n);
    }
    for k in removed.keys() {
        if let Ok(n) = k.parse::<u32>() {
            max_n = max_n.max(n);
        }
    }
    let next = a
        .map(|l| l.next)
        .unwrap_or(1)
        .max(b.map(|l| l.next).unwrap_or(1))
        .max(max_n.saturating_add(1))
        .max(1);

    DevKeyLedger {
        v: 3,
        next,
        keys,
        removed,
        settled_funds,
        settled_recovers,
    }
}

fn canonical_ledger_storage_key(services: &AppServices) -> Result<String, String> {
    services
        .account_local_key(DEV_KEYS_LEDGER_KEY)
        .ok_or_else(|| "Unlock your wallet first.".to_string())
}

fn legacy_stub_storage_keys(services: &AppServices) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(scoped) = services.account_local_key(LEGACY_RUST_DEV_KEYS_KEY) {
        keys.push(scoped);
    }
    if services
        .current_session_summary()
        .is_some_and(|s| s.account_index == 0)
    {
        keys.push(LEGACY_RUST_DEV_KEYS_KEY.to_string());
    }
    keys
}

/// Read the canonical v3 dev key ledger for the active account, migrating v1/v2
/// and merging any ledger object stored under `handcash.devKeys.v1`.
pub fn read_dev_key_ledger(services: &AppServices) -> DevKeyLedger {
    let Some(summary) = services.current_session_summary() else {
        return DevKeyLedger::default();
    };
    let mut ledger = services
        .account_local_key(DEV_KEYS_LEDGER_KEY)
        .and_then(|k| services.durable.get(&k))
        .or_else(|| {
            (summary.account_index == 0)
                .then(|| services.durable.get(DEV_KEYS_LEDGER_KEY))
                .flatten()
        })
        .and_then(|raw| parse_dev_key_ledger_json(&raw, &summary.chain, &summary.identity_key))
        .unwrap_or_default();

    // Also inspect `handcash.devKeys.v1` in case an existing ledger was stored there.
    let empty_ext = BTreeMap::new();
    for legacy_key in legacy_stub_storage_keys(services) {
        if let Some(raw) = services.durable.get(&legacy_key) {
            if let Some(legacy_ledger) =
                parse_dev_key_ledger_json(&raw, &summary.chain, &summary.identity_key)
            {
                ledger = merge_dev_key_ledgers(Some(&ledger), Some(&legacy_ledger), &empty_ext);
            }
        }
    }
    ledger.keys.sort_by_key(|k| k.n);
    ledger
}

/// Read any preserved old Rust stub records (`Vec<LegacyRustDevKeyRecord>`) from `handcash.devKeys.v1`.
pub fn read_legacy_stub_dev_keys(services: &AppServices) -> Vec<LegacyRustDevKeyRecord> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for legacy_key in legacy_stub_storage_keys(services) {
        let Some(raw) = services.durable.get(&legacy_key) else {
            continue;
        };
        if let Ok(list) = serde_json::from_str::<Vec<LegacyRustDevKeyRecord>>(&raw) {
            for rec in list {
                if seen.insert(rec.id.clone()) {
                    out.push(rec);
                }
            }
        }
    }
    out.sort_by_key(|r| std::cmp::Reverse(r.created_at));
    out
}

fn write_dev_key_ledger(services: &AppServices, ledger: &DevKeyLedger) -> Result<(), String> {
    let key = canonical_ledger_storage_key(services)?;
    let json = serde_json::to_string(ledger).map_err(|e| e.to_string())?;
    if !services.durable.set(&key, &json, false) {
        return Err("Could not save developer keys".into());
    }
    Ok(())
}

fn require_record(services: &AppServices, n: u32) -> Result<DevKeyRecord, String> {
    read_dev_key_ledger(services)
        .keys
        .into_iter()
        .find(|k| k.n == n)
        .ok_or_else(|| format!("Key {n} no longer exists"))
}

fn update_wallet(
    services: &AppServices,
    n: u32,
    change: impl FnOnce(&mut DevKeyWallet),
) -> Result<(), String> {
    let mut ledger = read_dev_key_ledger(services);
    if let Some(k) = ledger.keys.iter_mut().find(|k| k.n == n) {
        if let Some(ref mut w) = k.wallet {
            change(w);
        }
    }
    write_dev_key_ledger(services, &ledger)
}

// ── Deterministic BRC-42 derivation ─────────────────────────────────────────

/// Derive the server wallet private key for `n` under `DEV_KEY_PROTOCOL = [2, 'handcash server wallet']`,
/// counterparty `'self'` (1:1 with `derivedDevKey` in `src/wallet/devKeys.ts`).
pub fn derived_dev_key(root_key_hex: &str, n: u32) -> Result<SecretKeyBytes, String> {
    let root = SecretKeyBytes::from_hex(root_key_hex.trim()).map_err(|e| e.to_string())?;
    let deriver = KeyDeriver::new(root);
    deriver
        .derive_private_key(DEV_KEY_PROTOCOL, &n.to_string(), Counterparty::SelfParty)
        .map_err(|e| format!("Could not derive developer key {n}: {e}"))
}

fn bap_key_for_master(master: &SecretKeyBytes, seq: u32) -> Result<SecretKeyBytes, String> {
    KeyDeriver::new(master.clone())
        .derive_private_key((1, "sigma"), &format!("identity-{seq}"), Counterparty::SelfParty)
        .map_err(|e| format!("Could not derive BAP key seq {seq}: {e}"))
}

struct BapSignStatus {
    name: Option<String>,
    active: bool,
    verified_retired: bool,
}

/// Evaluate whether a legacy BAP signing key (`bap_id`, `seq`) is still active or provably retired.
/// Fails closed (`verified_retired = false`) if the BAP package is missing or cannot prove retirement.
fn evaluate_bap_sign_status(
    services: &AppServices,
    chain: &str,
    bap_id: &str,
    seq: u32,
) -> BapSignStatus {
    let entry_key = format!("handcash.issuerIdentities.v1:{chain}:{bap_id}");
    let verified = services
        .durable
        .get(&entry_key)
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|val| verify_issuer_identity_package(&val));
    let Some(v) = verified else {
        return BapSignStatus {
            name: None,
            active: true,
            verified_retired: false,
        };
    };
    let name = (!v.name.trim().is_empty()).then(|| v.name.clone());
    if v.revoked {
        return BapSignStatus {
            name,
            active: false,
            verified_retired: true,
        };
    }
    if let Some(root_hex) = services.active_account_root_key_hex() {
        if let Ok(root) = SecretKeyBytes::from_hex(root_hex.trim()) {
            if let Ok(k0) = bap_key_for_master(&root, 0) {
                if let Ok(addr0) = k0.p2pkh_address(false) {
                    if bap_id_for_address(&addr0) == bap_id {
                        if let Ok(kseq) = bap_key_for_master(&root, seq) {
                            if let Ok(addr_seq) = kseq.p2pkh_address(false) {
                                let is_active = addr_seq == v.active_address;
                                return BapSignStatus {
                                    name,
                                    active: is_active,
                                    verified_retired: !is_active,
                                };
                            }
                        }
                    }
                }
            }
        }
    }
    BapSignStatus {
        name,
        active: true,
        verified_retired: false,
    }
}

fn private_key_for_record(
    services: &AppServices,
    record: &DevKeyRecord,
) -> Result<Option<SecretKeyBytes>, String> {
    match &record.material {
        DevKeyMaterial::Derived => {
            let root_hex = services
                .active_account_root_key_hex()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            Ok(Some(derived_dev_key(&root_hex, record.n)?))
        }
        DevKeyMaterial::Bap { bap_id, seq } => {
            let Some(root_hex) = services.active_account_root_key_hex() else {
                return Ok(None);
            };
            let Ok(root) = SecretKeyBytes::from_hex(root_hex.trim()) else {
                return Ok(None);
            };
            if let Ok(k0) = bap_key_for_master(&root, 0) {
                if let Ok(addr0) = k0.p2pkh_address(false) {
                    if bap_id_for_address(&addr0) == *bap_id {
                        return Ok(bap_key_for_master(&root, *seq).ok());
                    }
                }
            }
            Ok(None)
        }
    }
}

// ── BRC-52 Server Certificate (`src/wallet/devServerCertificate.ts`) ────────

fn write_cert_varint(out: &mut Vec<u8>, value: usize) {
    if value < 0xfd {
        out.push(value as u8);
    } else if value <= 0xffff {
        out.push(0xfd);
        out.extend_from_slice(&(value as u16).to_le_bytes());
    } else if value <= 0xffff_ffff {
        out.push(0xfe);
        out.extend_from_slice(&(value as u32).to_le_bytes());
    } else {
        out.push(0xff);
        out.extend_from_slice(&(value as u64).to_le_bytes());
    }
}

fn build_cert_preimage(
    type_bytes: &[u8],
    serial_bytes: &[u8],
    subject_bytes: &[u8],
    certifier_bytes: &[u8],
    rev_txid: &[u8],
    rev_vout: usize,
    fields: &BTreeMap<String, String>,
) -> Vec<u8> {
    let mut preimage = Vec::with_capacity(256);
    preimage.extend_from_slice(type_bytes);
    preimage.extend_from_slice(serial_bytes);
    preimage.extend_from_slice(subject_bytes);
    preimage.extend_from_slice(certifier_bytes);
    preimage.extend_from_slice(rev_txid);
    write_cert_varint(&mut preimage, rev_vout);
    write_cert_varint(&mut preimage, fields.len());
    for (fname, fval) in fields {
        write_cert_varint(&mut preimage, fname.len());
        preimage.extend_from_slice(fname.as_bytes());
        write_cert_varint(&mut preimage, fval.len());
        preimage.extend_from_slice(fval.as_bytes());
    }
    preimage
}

/// Issue a BRC-52 certificate authorizing `subject_public_key` for `key_n`, signed by
/// `certifier_key` with an `anyone` keyring (1:1 with `issueDevServerCertificate`).
pub fn issue_dev_server_certificate(
    certifier_key: &SecretKeyBytes,
    subject_public_key: &str,
    key_n: u32,
) -> Result<DevServerCertificate, String> {
    let subject = subject_public_key.trim().to_ascii_lowercase();
    let subject_bytes = decode_hex(&subject).map_err(|e| e.to_string())?;
    if subject_bytes.len() != 33 {
        return Err("Subject public key must be 33-byte compressed hex".into());
    }
    let certifier = certifier_key
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let certifier_bytes = decode_hex(&certifier).map_err(|e| e.to_string())?;
    let type_bytes = sha256(b"HandCash developer server");
    let cert_type = base64::engine::general_purpose::STANDARD.encode(type_bytes);
    let mut serial_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut serial_bytes);
    let serial_number = base64::engine::general_purpose::STANDARD.encode(serial_bytes);
    let rev_txid = [0u8; 32];

    let issued_at = iso_utc_from_ms(now_ms());
    let plain_fields: [(&str, String); 3] = [
        ("role", "server-wallet".to_string()),
        ("keyN", key_n.to_string()),
        ("issuedAt", issued_at),
    ];

    let kd = KeyDeriver::new(certifier_key.clone());
    let mut fields = BTreeMap::new();
    let mut keyring = BTreeMap::new();
    for (fname, fval) in &plain_fields {
        let mut sym = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut sym);
        let enc_field = encrypt_brc2(&sym, fval.as_bytes()).map_err(|e| e.to_string())?;
        let enc_key = kd
            .encrypt(
                (2, "certificate field encryption"),
                &format!("{serial_number} {fname}"),
                Counterparty::Anyone,
                &sym,
            )
            .map_err(|e| e.to_string())?;
        fields.insert(
            (*fname).to_string(),
            base64::engine::general_purpose::STANDARD.encode(enc_field),
        );
        keyring.insert(
            (*fname).to_string(),
            base64::engine::general_purpose::STANDARD.encode(enc_key),
        );
    }

    let preimage = build_cert_preimage(
        &type_bytes,
        &serial_bytes,
        &subject_bytes,
        &certifier_bytes,
        &rev_txid,
        0,
        &fields,
    );
    let sig_der = kd
        .create_signature(
            (2, "certificate signature"),
            &format!("{cert_type} {serial_number}"),
            Counterparty::Anyone,
            Some(&preimage),
            None,
        )
        .map_err(|e| e.to_string())?;

    Ok(DevServerCertificate {
        cert_type,
        serial_number,
        subject,
        certifier,
        revocation_outpoint: DEV_SERVER_NULL_OUTPOINT.to_string(),
        fields,
        keyring,
        signature: encode_hex(&sig_der),
    })
}

/// Verify a BRC-52 developer server certificate signature and decrypt its `anyone` keyring fields.
pub fn verify_dev_server_certificate(cert: &DevServerCertificate) -> Option<BTreeMap<String, String>> {
    let type_bytes = base64::engine::general_purpose::STANDARD.decode(&cert.cert_type).ok()?;
    let serial_bytes = base64::engine::general_purpose::STANDARD.decode(&cert.serial_number).ok()?;
    let subject_bytes = decode_hex(&cert.subject).ok()?;
    let certifier_bytes = decode_hex(&cert.certifier).ok()?;
    if type_bytes.len() != 32
        || serial_bytes.len() != 32
        || subject_bytes.len() != 33
        || certifier_bytes.len() != 33
    {
        return None;
    }
    let (rev_txid_hex, rev_vout_str) = cert.revocation_outpoint.split_once('.')?;
    let rev_txid = decode_hex(rev_txid_hex).ok()?;
    let rev_vout: usize = rev_vout_str.parse().ok()?;
    if rev_txid.len() != 32 {
        return None;
    }
    let sig_der = decode_hex(&cert.signature).ok()?;
    let preimage = build_cert_preimage(
        &type_bytes,
        &serial_bytes,
        &subject_bytes,
        &certifier_bytes,
        &rev_txid,
        rev_vout,
        &cert.fields,
    );
    let anyone = KeyDeriver::new(anyone_private_key());
    let ok = anyone
        .verify_signature(
            (2, "certificate signature"),
            &format!("{} {}", cert.cert_type, cert.serial_number),
            Counterparty::PublicKeyHex(cert.certifier.clone()),
            false,
            Some(&preimage),
            None,
            &sig_der,
        )
        .ok()?;
    if !ok {
        return None;
    }
    let mut plain = BTreeMap::new();
    for (fname, enc_key_b64) in &cert.keyring {
        let enc_field_b64 = cert.fields.get(fname)?;
        let enc_key = base64::engine::general_purpose::STANDARD.decode(enc_key_b64).ok()?;
        let enc_field = base64::engine::general_purpose::STANDARD.decode(enc_field_b64).ok()?;
        let rev_key = anyone
            .decrypt(
                (2, "certificate field encryption"),
                &format!("{} {fname}", cert.serial_number),
                Counterparty::PublicKeyHex(cert.certifier.clone()),
                &enc_key,
            )
            .ok()?;
        if rev_key.len() != 32 {
            return None;
        }
        let mut sym = [0u8; 32];
        sym.copy_from_slice(&rev_key);
        let decrypted = decrypt_brc2(&sym, &enc_field).ok()?;
        plain.insert(fname.clone(), String::from_utf8(decrypted).ok()?);
    }
    Some(plain)
}

pub fn serialize_dev_server_certificate(cert: &DevServerCertificate) -> String {
    serde_json::to_string(cert).unwrap_or_default()
}

/// Validate a BRC-52 certificate against the exact wire contract expected by
/// `BRC-CLOUD`'s `serverCertificateFromEnv` before emitting `SERVER_CERTIFICATE=`.
fn validate_dev_server_certificate_for_export(
    cert: &DevServerCertificate,
    expected_subject_pubkey: &str,
) -> Result<String, String> {
    if cert.cert_type.trim().is_empty()
        || cert.serial_number.trim().is_empty()
        || cert.revocation_outpoint.trim().is_empty()
        || cert.signature.trim().is_empty()
    {
        return Err("Active BRC-52 certificate is missing required fields.".into());
    }
    if !crate::service_directory::is_compressed_secp256k1_hex(&cert.subject) {
        return Err("Active BRC-52 certificate subject is not a valid compressed public key.".into());
    }
    if !crate::service_directory::is_compressed_secp256k1_hex(&cert.certifier) {
        return Err("Active BRC-52 certificate certifier is not a valid compressed public key.".into());
    }
    if !cert.subject.trim().eq_ignore_ascii_case(expected_subject_pubkey.trim()) {
        return Err("Active BRC-52 certificate subject does not match this developer key.".into());
    }
    let mut normalized = cert.clone();
    normalized.cert_type = normalized.cert_type.trim().to_string();
    normalized.serial_number = normalized.serial_number.trim().to_string();
    normalized.subject = normalized.subject.trim().to_ascii_lowercase();
    normalized.certifier = normalized.certifier.trim().to_ascii_lowercase();
    normalized.revocation_outpoint = normalized.revocation_outpoint.trim().to_string();
    normalized.signature = normalized.signature.trim().to_string();
    let serialized = serde_json::to_string(&normalized)
        .map_err(|e| format!("Could not serialize BRC-52 certificate: {e}"))?;
    sanitize_env_value("SERVER_CERTIFICATE", &serialized)?;
    Ok(serialized)
}

fn sanitize_env_value(name: &str, value: &str) -> Result<String, String> {
    if value.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
        return Err(format!("{name} contains invalid control characters."));
    }
    Ok(value.to_string())
}

/// Format a `SecretKeyBytes` as exact 64-char lowercase hex matching
/// `BRC-CLOUD/src/serverDevKey.js` (`HEX_KEY_RE = /^[0-9a-f]{64}$/i`).
fn format_server_private_key_hex(key: &SecretKeyBytes) -> Result<zeroize::Zeroizing<String>, String> {
    let hex = key.to_hex();
    let lower = zeroize::Zeroizing::new(hex.trim().to_ascii_lowercase());
    if lower.len() != 64 || !lower.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("Derived developer private key is not valid 64-character hex.".into());
    }
    let _ = SecretKeyBytes::from_hex(&lower)
        .map_err(|_| "Derived developer private key is not a valid secp256k1 scalar.".to_string())?;
    Ok(lower)
}

fn next_available_dev_key_n(ledger: &DevKeyLedger) -> Result<u32, String> {
    let mut next = ledger.next.max(1);
    for rec in &ledger.keys {
        let after = rec
            .n
            .checked_add(1)
            .ok_or_else(|| "Developer key index space exhausted.".to_string())?;
        next = next.max(after);
    }
    for key in ledger.removed.keys() {
        if let Ok(removed_n) = key.trim().parse::<u32>() {
            let after = removed_n
                .checked_add(1)
                .ok_or_else(|| "Developer key index space exhausted.".to_string())?;
            next = next.max(after);
        }
    }
    Ok(next)
}

// ── Core key management operations ──────────────────────────────────────────

fn cache_slot(
    chain: &str,
    identity_key: &str,
    n: u32,
    storage_identity_key: Option<&str>,
    storage_url: &str,
) -> String {
    format!("{chain}:{identity_key}:{n}:{}:{storage_url}", storage_identity_key.unwrap_or(""))
}

pub fn list_dev_keys(services: &AppServices) -> Vec<DevKeyView> {
    let Some(summary) = services.current_session_summary() else {
        return Vec::new();
    };
    let ledger = read_dev_key_ledger(services);
    let cache_guard = services
        .dev_wallet_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    let mut views: Vec<DevKeyView> = ledger
        .keys
        .into_iter()
        .map(|record| {
            let public_key = private_key_for_record(services, &record)
                .ok()
                .flatten()
                .and_then(|sk| sk.public_key_hex().ok());
            let sign = match &record.material {
                DevKeyMaterial::Derived => None,
                DevKeyMaterial::Bap { bap_id, seq } => {
                    let st = evaluate_bap_sign_status(services, &summary.chain, bap_id, *seq);
                    Some(DevKeySignView {
                        bap_id: bap_id.clone(),
                        seq: *seq,
                        name: st.name,
                        active: st.active,
                    })
                }
            };
            let certificate = record.certificate.as_ref().map(|c| DevKeyCertView {
                serial_number: c.serial_number.clone(),
                certifier: c.certifier.clone(),
                active: record.revoked_at.is_none(),
            });
            let wallet = record.wallet.as_ref().map(|w| {
                let resolved = resolved_dev_wallet_storage_endpoint(services, w, &summary.chain);
                let slot = cache_slot(
                    &summary.chain,
                    &summary.identity_key,
                    record.n,
                    resolved.identity_key.as_deref(),
                    &resolved.url,
                );
                let entry = cache_guard.get(&slot);
                DevKeyWalletView {
                    status: dev_wallet_status(w, entry),
                    storage_host: host_of(&resolved.url),
                    refreshing: entry.map(|e| e.refreshing).unwrap_or(false),
                }
            });
            DevKeyView {
                n: record.n,
                public_key,
                created_at: record.created_at,
                label: record
                    .label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                sign,
                certificate,
                wallet,
                legacy_stub: None,
            }
        })
        .collect();

    // Append any preserved old Rust stub records from `handcash.devKeys.v1`
    // so existing keys remain visible and removable.
    for stub in read_legacy_stub_dev_keys(services) {
        views.push(DevKeyView {
            n: 0,
            public_key: Some(stub.public_key.clone()),
            created_at: stub.created_at,
            label: None,
            sign: None,
            certificate: None,
            wallet: None,
            legacy_stub: Some(stub),
        });
    }
    sort_dev_keys_by_balance(&mut views);
    views
}

/// Spendable / settling satoshis used to order developer keys (highest balance first).
pub fn dev_key_sort_balance(key: &DevKeyView) -> u64 {
    key.wallet.as_ref().map_or(0, |w| {
        dev_wallet_holdings(&w.status)
            .map(|s| s.money)
            .unwrap_or_else(|| match w.status {
                DevWalletStatus::Settling { funding, .. } => funding,
                _ => 0,
            })
    })
}

/// Sort developer keys by balance descending (most money at the top), then
/// non-legacy before legacy, then ascending key index / stub id.
pub fn sort_dev_keys_by_balance(keys: &mut [DevKeyView]) {
    keys.sort_by(|a, b| {
        dev_key_sort_balance(b)
            .cmp(&dev_key_sort_balance(a))
            .then_with(|| a.legacy_stub.is_some().cmp(&b.legacy_stub.is_some()))
            .then_with(|| a.n.cmp(&b.n))
            .then_with(|| {
                let ia = a.legacy_stub.as_ref().map(|s| s.id.as_str()).unwrap_or("");
                let ib = b.legacy_stub.as_ref().map(|s| s.id.as_str()).unwrap_or("");
                ia.cmp(ib)
            })
    });
}

/// Display title for a developer key card (custom label, legacy stub label, or `Key N`).
pub fn dev_key_title(key: &DevKeyView) -> String {
    if let Some(ref stub) = key.legacy_stub {
        let label = stub.label.trim();
        if !label.is_empty() {
            return label.to_string();
        }
    }
    if let Some(label) = key
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return label.to_string();
    }
    if key.n > 0 {
        format!("Key {}", key.n)
    } else {
        "Legacy key".to_string()
    }
}

/// Recognized own developer wallet / key for Send Money, confirm, and Activity views.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnDevWalletMatch {
    /// 1-based developer key index (`0` for preserved legacy stubs).
    pub n: u32,
    /// Human-readable label (e.g. `"Dev Wallet 1"` or the key's custom / BAP name).
    pub label: String,
    /// Lowercase 66-hex compressed public key / identity key.
    pub public_key: String,
    /// True when this key has an isolated server wallet backed by Toolbox storage.
    pub has_wallet: bool,
    /// Storage host (e.g. `"handcash.io"`), when `has_wallet` is true.
    pub storage_host: Option<String>,
}

/// Human-readable label for a developer wallet / key when shown as a payment recipient.
pub fn dev_wallet_display_label(key: &DevKeyView) -> String {
    if let Some(label) = key
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return label.to_string();
    }
    if let Some(ref stub) = key.legacy_stub {
        let label = stub.label.trim();
        if !label.is_empty() {
            return label.to_string();
        }
    }
    if let Some(name) = key
        .sign
        .as_ref()
        .and_then(|s| s.name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    if key.n > 0 {
        format!("Dev Wallet {}", key.n)
    } else {
        "Dev Wallet".to_string()
    }
}

pub fn own_dev_wallet_from_view(view: &DevKeyView) -> Option<OwnDevWalletMatch> {
    let pk = view
        .public_key
        .as_deref()
        .and_then(handcash_bitcoin::issuer::normalize_issuer_identity_key)?;
    Some(OwnDevWalletMatch {
        n: view.n,
        label: dev_wallet_display_label(view),
        public_key: pk,
        has_wallet: view.wallet.is_some() && view.legacy_stub.is_none(),
        storage_host: view.wallet.as_ref().map(|w| w.storage_host.clone()),
    })
}

/// All own developer wallets / keys for the active account that have a derived public key.
pub fn list_own_dev_wallets(services: &AppServices) -> Vec<OwnDevWalletMatch> {
    list_dev_keys(services)
        .iter()
        .filter_map(own_dev_wallet_from_view)
        .collect()
}

/// Find an own numbered developer key/wallet by its 1-based index `n`.
pub fn find_own_dev_wallet_by_n(services: &AppServices, n: u32) -> Option<OwnDevWalletMatch> {
    if n == 0 {
        return None;
    }
    list_dev_keys(services)
        .iter()
        .find(|v| v.n == n && v.legacy_stub.is_none())
        .and_then(own_dev_wallet_from_view)
}

/// Match a Send Money recipient string (66-hex identity key or `peerpay:<key>`) against
/// the active account's own developer wallets.
pub fn find_own_dev_wallet_by_recipient(
    services: &AppServices,
    raw: &str,
) -> Option<OwnDevWalletMatch> {
    let target = match crate::machines::classify_recipient(raw) {
        Some(crate::machines::RecipientKind::IdentityKey(pk))
        | Some(crate::machines::RecipientKind::PeerPay { identity_key: pk }) => {
            handcash_bitcoin::issuer::normalize_issuer_identity_key(&pk)?
        }
        _ => return None,
    };
    list_own_dev_wallets(services)
        .into_iter()
        .find(|w| w.public_key == target)
}

fn parse_dev_wallet_number_label(raw: &str) -> Option<u32> {
    let low = raw.trim().to_ascii_lowercase();
    for prefix in ["dev wallet #", "dev wallet ", "dev key #", "dev key ", "key #", "key "] {
        if let Some(rest) = low.strip_prefix(prefix) {
            let n = rest.trim().parse::<u32>().ok()?;
            if n > 0 {
                return Some(n);
            }
        }
    }
    None
}

/// Match a counterparty string (raw identity key, `peerpay:` URI, legacy `"Dev key N"`,
/// `"Dev Wallet N"`, or custom key label) against a pre-fetched list of own dev wallets.
pub fn match_own_dev_wallet_counterparty<'a>(
    wallets: &'a [OwnDevWalletMatch],
    counterparty: &str,
) -> Option<&'a OwnDevWalletMatch> {
    let trimmed = counterparty.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pk) = match crate::machines::classify_recipient(trimmed) {
        Some(crate::machines::RecipientKind::IdentityKey(pk))
        | Some(crate::machines::RecipientKind::PeerPay { identity_key: pk }) => {
            handcash_bitcoin::issuer::normalize_issuer_identity_key(&pk)
        }
        _ => None,
    } {
        if let Some(found) = wallets.iter().find(|w| w.public_key == pk) {
            return Some(found);
        }
    }
    if let Some(n) = parse_dev_wallet_number_label(trimmed) {
        if let Some(found) = wallets.iter().find(|w| w.n == n) {
            return Some(found);
        }
    }
    wallets
        .iter()
        .find(|w| w.label.eq_ignore_ascii_case(trimmed))
}

/// Convenience lookup resolving an Activity counterparty against the active account's dev wallets.
pub fn find_own_dev_wallet_by_counterparty(
    services: &AppServices,
    counterparty: &str,
) -> Option<OwnDevWalletMatch> {
    let wallets = list_own_dev_wallets(services);
    match_own_dev_wallet_counterparty(&wallets, counterparty).cloned()
}

/// If `issuer_key` matches one of this wallet's derived, BAP, or legacy HandCash dev keys,
/// return `(bap_id, friendly_label, owner_identity_key)`.
pub fn match_own_dev_key_issuer(
    services: &AppServices,
    chain: &str,
    issuer_key: &str,
) -> Option<(Option<String>, Option<String>, String)> {
    let target = handcash_bitcoin::issuer::normalize_issuer_identity_key(issuer_key)?;
    let summary = services.current_session_summary()?;
    if summary.chain != chain {
        return None;
    }
    for view in list_dev_keys(services) {
        let matches = view
            .public_key
            .as_deref()
            .and_then(handcash_bitcoin::issuer::normalize_issuer_identity_key)
            .as_deref()
            == Some(target.as_str());
        if !matches {
            continue;
        }
        if let Some(sign) = view.sign {
            return Some((Some(sign.bap_id), sign.name, summary.identity_key));
        }
        if let Some(stub) = view.legacy_stub {
            let label = (!stub.label.trim().is_empty()).then_some(stub.label);
            return Some((None, label, summary.identity_key));
        }
        let label = (view.n > 0).then(|| format!("Dev key #{}", view.n));
        return Some((None, label, summary.identity_key));
    }
    None
}

/// Generate a new deterministic BRC-42 server wallet key + revocable BRC-52 certificate.
pub fn generate_dev_key(services: &AppServices) -> Result<u32, String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let root_hex = services
        .active_account_root_key_hex()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let certifier_key = SecretKeyBytes::from_hex(&root_hex).map_err(|e| e.to_string())?;

    let mut ledger = read_dev_key_ledger(services);
    let n = next_available_dev_key_n(&ledger)?;
    let next_after = n
        .checked_add(1)
        .ok_or_else(|| "Developer key index space exhausted.".to_string())?;
    let server_key = derived_dev_key(&root_hex, n)?;
    let subject_pubkey = server_key.public_key_hex().map_err(|e| e.to_string())?;
    let certificate = issue_dev_server_certificate(&certifier_key, &subject_pubkey, n)?;

    let wallet = DevKeyWallet {
        storage_identity_key: Some(default_dev_wallet_storage_identity_key(&summary.chain).to_string()),
        storage_url: String::new(),
        pending_funds: Vec::new(),
        pending_recover: None,
    };
    ledger.v = 3;
    ledger.next = next_after;
    ledger.keys.push(DevKeyRecord {
        n,
        material: DevKeyMaterial::Derived,
        wallet: Some(wallet),
        created_at: now_ms(),
        label: None,
        label_updated_at: None,
        certificate: Some(certificate),
        revoked_at: None,
    });
    write_dev_key_ledger(services, &ledger)?;
    Ok(n)
}

const MAX_DEV_KEY_LABEL_LEN: usize = 64;

fn normalize_dev_key_label(raw: &str) -> Result<Option<String>, String> {
    if raw.chars().any(|c| c.is_control()) {
        return Err("Label cannot contain control characters.".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_DEV_KEY_LABEL_LEN {
        return Err(format!("Label must be at most {MAX_DEV_KEY_LABEL_LEN} characters."));
    }
    Ok(Some(trimmed.to_string()))
}

/// Set or clear the persisted human-readable label for developer key `n`.
/// Empty or whitespace-only input clears the label back to default `Key N`.
pub fn rename_dev_key(services: &AppServices, n: u32, raw_label: &str) -> Result<Option<String>, String> {
    let _summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let normalized = normalize_dev_key_label(raw_label)?;
    let mut ledger = read_dev_key_ledger(services);
    let Some(record) = ledger.keys.iter_mut().find(|k| k.n == n) else {
        return Err(format!("Developer key {n} was not found."));
    };
    record.label = normalized.clone();
    record.label_updated_at = Some(now_ms());
    write_dev_key_ledger(services, &ledger)?;
    Ok(normalized)
}

/// Update the persisted label on a preserved legacy Rust stub record in `handcash.devKeys.v1`.
pub fn rename_legacy_stub_dev_key(
    services: &AppServices,
    id: &str,
    raw_label: &str,
) -> Result<String, String> {
    let label = normalize_dev_key_label(raw_label)?.unwrap_or_else(|| "Legacy key".to_string());
    for legacy_key in legacy_stub_storage_keys(services) {
        let Some(raw) = services.durable.get(&legacy_key) else {
            continue;
        };
        let Ok(mut stubs) = serde_json::from_str::<Vec<LegacyRustDevKeyRecord>>(&raw) else {
            continue;
        };
        if let Some(stub) = stubs.iter_mut().find(|s| s.id == id) {
            stub.label = label.clone();
            let serialized = serde_json::to_string(&stubs).map_err(|e| e.to_string())?;
            services
                .durable
                .try_set(&legacy_key, &serialized, false)
                .map_err(|e| e.to_string())?;
            return Ok(label);
        }
    }
    Err("Legacy developer key not found.".to_string())
}

/// Export ONLY the raw 64-char lowercase hex `SERVER_PRIVATE_KEY`
/// (no quotes, labels, or whitespace). Only explicit user reveal/copy calls this.
pub fn export_dev_key_private_key(services: &AppServices, n: u32) -> Result<String, String> {
    let _summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let record = require_record(services, n)?;
    let key = private_key_for_record(services, &record)?
        .ok_or_else(|| format!("Present the identity Key {n} signs as to use it."))?;
    Ok(format_server_private_key_hex(&key)?.to_string())
}

/// Export `.env` server config (`SERVER_PRIVATE_KEY`, `WALLET_STORAGE_URL`, `BSV_NETWORK`,
/// optional `BAP_ID`, and active `SERVER_CERTIFICATE`).
pub fn export_dev_key_config(services: &AppServices, n: u32) -> Result<String, String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let record = require_record(services, n)?;
    let key = private_key_for_record(services, &record)?
        .ok_or_else(|| format!("Present the identity Key {n} signs as to use it."))?;
    let sk_hex = format_server_private_key_hex(&key)?;
    let subject_pubkey = key
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let mut lines = Vec::new();
    lines.push(format!("SERVER_PRIVATE_KEY={}", sk_hex.as_str()));
    if let Some(ref w) = record.wallet {
        if let Some(ref ik) = w.storage_identity_key {
            sanitize_env_value("WALLET_STORAGE_IDENTITY_KEY", ik)?;
        }
        if !w.storage_url.is_empty() {
            sanitize_env_value("WALLET_STORAGE_URL", &w.storage_url)?;
        }
        let resolved = resolved_dev_wallet_storage_endpoint(services, w, &summary.chain);
        if let Some(ref ik) = resolved.identity_key {
            lines.push(format!(
                "WALLET_STORAGE_IDENTITY_KEY={}",
                sanitize_env_value("WALLET_STORAGE_IDENTITY_KEY", ik)?
            ));
        }
        if !resolved.url.is_empty() {
            lines.push(format!(
                "WALLET_STORAGE_URL={}",
                sanitize_env_value("WALLET_STORAGE_URL", &resolved.url)?
            ));
        }
    }
    lines.push(format!("BSV_NETWORK={}", if summary.chain == "main" { "main" } else { "test" }));
    if let DevKeyMaterial::Bap { ref bap_id, .. } = record.material {
        lines.push(format!(
            "BAP_ID={}",
            sanitize_env_value("BAP_ID", bap_id)?
        ));
    }
    if let Some(ref cert) = record.certificate {
        if record.revoked_at.is_none() {
            let serialized = validate_dev_server_certificate_for_export(cert, &subject_pubkey)?;
            lines.push(format!("SERVER_CERTIFICATE={serialized}"));
        }
    }
    lines.push(String::new());
    Ok(lines.join("\n"))
}

/// Retire the BRC-52 certificate; the isolated wallet balance is unchanged.
pub fn revoke_dev_key_certificate(services: &AppServices, n: u32) -> Result<(), String> {
    let record = require_record(services, n)?;
    if record.certificate.is_none() {
        return Err(format!("Key {n} has no certificate to revoke."));
    }
    if record.revoked_at.is_some() {
        return Err(format!("Key {n}'s certificate is already revoked."));
    }
    let mut ledger = read_dev_key_ledger(services);
    let now = now_ms();
    for k in &mut ledger.keys {
        if k.n == n {
            k.revoked_at = Some(now);
        }
    }
    write_dev_key_ledger(services, &ledger)
}

/// Remove a legacy Rust stub record from `handcash.devKeys.v1`.
pub fn remove_legacy_stub_dev_key(services: &AppServices, id: &str) -> Result<(), String> {
    for legacy_key in legacy_stub_storage_keys(services) {
        let Some(raw) = services.durable.get(&legacy_key) else {
            continue;
        };
        if let Ok(mut list) = serde_json::from_str::<Vec<LegacyRustDevKeyRecord>>(&raw) {
            let before = list.len();
            list.retain(|k| k.id != id);
            if list.len() != before {
                let json = serde_json::to_string(&list).map_err(|e| e.to_string())?;
                let _ = services.durable.set(&legacy_key, &json, false);
            }
        }
    }
    Ok(())
}

/// Remove a key after verifying it no longer signs, has no pending payments, and its wallet is empty.
pub async fn remove_dev_key_async(services: &AppServices, n: u32) -> Result<(), String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let record = require_record(services, n)?;
    if let DevKeyMaterial::Bap { ref bap_id, seq } = record.material {
        let st = evaluate_bap_sign_status(services, &summary.chain, bap_id, seq);
        if st.active || !st.verified_retired {
            return Err(format!(
                "Key {n} still signs. Rotate the identity key to retire it first."
            ));
        }
    }
    if let Some(ref w) = record.wallet {
        if !w.pending_funds.is_empty() || w.pending_recover.is_some() {
            return Err(format!("Finish Key {n}'s pending payment first."));
        }
        if crate::native_services::resolved_history_base_url(services).is_none() {
            return Err(format!("Turn on wallet backup to verify Key {n}'s balance before removing it."));
        }
        let wallet_summary = refresh_dev_wallet_async(services, n).await?;
        if wallet_summary.money > 0 || wallet_summary.items > 0 || wallet_summary.tokens > 0 {
            return Err(format!("Empty Key {n}'s wallet first."));
        }
    }
    let mut ledger = read_dev_key_ledger(services);
    if let Some(current) = ledger.keys.iter().find(|k| k.n == n) {
        if let DevKeyMaterial::Bap { ref bap_id, seq } = current.material {
            let st = evaluate_bap_sign_status(services, &summary.chain, bap_id, seq);
            if st.active || !st.verified_retired {
                return Err(format!(
                    "Key {n} still signs. Rotate the identity key to retire it first."
                ));
            }
        }
        if let Some(ref w) = current.wallet {
            if !w.pending_funds.is_empty() || w.pending_recover.is_some() {
                return Err(format!("Finish Key {n}'s pending payment first."));
            }
        }
    }
    ledger.keys.retain(|k| k.n != n);
    ledger.next = ledger.next.max(n.saturating_add(1));
    ledger.removed.insert(n.to_string(), now_ms());
    write_dev_key_ledger(services, &ledger)
}

// ── Recover planning (`src/wallet/devKeys.ts`) ──────────────────────────────

pub fn recover_fee(money_outputs: usize) -> u64 {
    let bytes = 10u64
        .saturating_add(148u64.saturating_mul(money_outputs as u64))
        .saturating_add(34u64 * 2);
    bytes.saturating_mul(DEFAULT_SAT_PER_KB).div_ceil(1000)
}

pub fn plan_dev_wallet_recover(
    wallet: &DevKeyWallet,
    summary: &DevWalletSummary,
) -> DevWalletRecoverPlan {
    if let Some(ref pending) = wallet.pending_recover {
        return DevWalletRecoverPlan::Finish {
            pending: pending.clone(),
        };
    }
    if summary.money == 0 {
        return DevWalletRecoverPlan::Refuse {
            reason: "nothing-to-recover",
        };
    }
    let fee = recover_fee(summary.money_outputs);
    if summary.money <= fee {
        return DevWalletRecoverPlan::Refuse {
            reason: "uneconomical",
        };
    }
    DevWalletRecoverPlan::Recover {
        satoshis: summary.money - fee,
    }
}

pub fn fee_shortfall(error: &str) -> Option<u64> {
    let idx = error.find(" more satoshis are needed")?;
    let prefix = &error[..idx];
    let digits: String = prefix
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let n: u64 = digits.parse().ok()?;
    (n > 0).then_some(n)
}

// ── Pure-Rust BRC-103/104 AuthFetch client for Toolbox WalletStorage ────────

fn write_brc104_varint(out: &mut Vec<u8>, value: i64) {
    if value < 0 {
        out.push(0xff);
        out.extend_from_slice(&(value as u64).to_le_bytes());
    } else if value < 253 {
        out.push(value as u8);
    } else if value < 0x1_0000 {
        out.push(0xfd);
        out.extend_from_slice(&(value as u16).to_le_bytes());
    } else if value < 0x1_0000_0000 {
        out.push(0xfe);
        out.extend_from_slice(&(value as u32).to_le_bytes());
    } else {
        out.push(0xff);
        out.extend_from_slice(&(value as u64).to_le_bytes());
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

/// Build exact BRC-104 `AuthFetch.serializeRequest` payload for signing.
pub fn serialize_brc104_request(
    request_id: &[u8; 32],
    method: &str,
    pathname: &str,
    search: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(128 + body.len());
    out.extend_from_slice(request_id);
    write_brc104_varint(&mut out, method.len() as i64);
    out.extend_from_slice(method.as_bytes());
    write_brc104_optional_text(&mut out, pathname);
    write_brc104_optional_text(&mut out, search);
    let mut sorted: Vec<(&str, &str)> = headers.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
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

fn split_url_parts(url: &str) -> Result<(String, String, String), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("Invalid storage URL: {trimmed}"));
    }
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| format!("Invalid storage URL: {trimmed}"))?;
    let scheme_lower = scheme.to_ascii_lowercase();
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("Invalid storage URL: {trimmed}"));
    }
    let host_only = authority
        .strip_prefix('[')
        .and_then(|s| s.split_once(']').map(|(h, _)| h))
        .unwrap_or_else(|| authority.split(':').next().unwrap_or(authority));
    let is_loopback = matches!(host_only, "127.0.0.1" | "localhost" | "::1");
    if scheme_lower != "https" && !(scheme_lower == "http" && is_loopback) {
        return Err(format!("Refusing insecure non-HTTPS storage URL: {trimmed}"));
    }
    let (pathname, search) = match path_and_query.find('?') {
        Some(idx) => (&path_and_query[..idx], &path_and_query[idx..]),
        None => (path_and_query, ""),
    };
    Ok((
        format!("{scheme_lower}://{authority}"),
        pathname.to_string(),
        search.to_string(),
    ))
}

fn auth_url_for_endpoint(origin: &str, pathname: &str) -> String {
    let base = origin.trim_end_matches('/');
    let prefix = pathname.trim_end_matches('/');
    format!("{base}{prefix}/.well-known/auth")
}

/// Compute the pathname signed in BRC-104 `serialize_brc104_request`.
/// Proxied `/v1/wallet-storage` endpoints (such as `https://handcash.io/services/v1/wallet-storage`)
/// strip the mount prefix before forwarding to `handcash-wallet-storage`, which verifies BRC-104
/// signatures against its upstream root pathname (`/`).
fn signed_pathname_for_endpoint(pathname: &str) -> String {
    let prefix = pathname.trim_end_matches('/');
    let lower = prefix.to_ascii_lowercase();
    if lower == "/v1/wallet-storage" || lower.ends_with("/v1/wallet-storage") {
        "/".to_string()
    } else {
        pathname.to_string()
    }
}

/// Build exact BRC-104 `SimplifiedFetchTransport` general response payload for verification.
pub fn serialize_brc104_response(
    request_id: &[u8; 32],
    status: u16,
    signed_headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + body.len());
    out.extend_from_slice(request_id);
    write_brc104_varint(&mut out, status as i64);
    let mut sorted: Vec<(&str, &str)> = signed_headers.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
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

fn extract_brc103_signature_der(
    init_resp: &Value,
    header_sig_hex: Option<&str>,
) -> Result<Vec<u8>, String> {
    let body_sig = match init_resp.get("signature") {
        Some(Value::Array(arr)) if !arr.is_empty() && arr.len() <= 1024 => {
            let mut bytes = Vec::with_capacity(arr.len());
            for v in arr {
                let b = v
                    .as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| "Storage auth response signature contains invalid byte".to_string())?;
                bytes.push(b);
            }
            Some(bytes)
        }
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let decoded = decode_hex(s.trim())
                .map_err(|_| "Storage auth response signature is not valid hex".to_string())?;
            if decoded.is_empty() || decoded.len() > 1024 {
                return Err("Storage auth response signature has invalid length".into());
            }
            Some(decoded)
        }
        Some(_) => return Err("Storage auth response signature is malformed".into()),
        None => None,
    };
    let hdr_sig = match header_sig_hex.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            let decoded = decode_hex(s)
                .map_err(|_| "Storage auth header signature is not valid hex".to_string())?;
            if decoded.is_empty() || decoded.len() > 1024 {
                return Err("Storage auth header signature has invalid length".into());
            }
            Some(decoded)
        }
        None => None,
    };
    match (body_sig, hdr_sig) {
        (Some(b), Some(h)) => {
            if b != h {
                return Err("Storage auth body and header signatures disagree".into());
            }
            Ok(b)
        }
        (Some(b), None) => Ok(b),
        (None, Some(h)) => Ok(h),
        (None, None) => Err("Storage auth response missing signature".into()),
    }
}

/// Verify that `peer_identity_key` satisfies `expected_peer_identity_key`:
/// 1. Direct identity key match.
/// 2. BRC-52 `serverCertificate` in `init_resp` (top-level `serverCertificate` or
///    `certificates[]`) signed by `expected` — or by `HANDCASH_SERVICE_ROOT_KEY`
///    when `expected` is a legacy standalone HandCash wallet-storage key — whose
///    `subject` matches `peer_identity_key` and passes full BRC-52 signature &
///    `anyone` keyring verification.
/// 3. Pre-rotation transition fallback: when `expected` is `HANDCASH_SERVICE_ROOT_KEY`,
///    accept HandCash's known legacy standalone worker identity keys so new wallets
///    work seamlessly before the worker rotates to a delegated dev key.
fn verify_brc103_peer_identity_delegation(
    peer_identity_key: &str,
    expected: &str,
    init_resp: &Value,
) -> Result<(), String> {
    if peer_identity_key.eq_ignore_ascii_case(expected) {
        return Ok(());
    }

    let mut candidate_certs: Vec<&Value> = Vec::new();
    if let Some(c) = init_resp.get("serverCertificate") {
        candidate_certs.push(c);
    }
    if let Some(arr) = init_resp.get("certificates").and_then(Value::as_array) {
        for c in arr {
            candidate_certs.push(c);
        }
    }

    let allow_handcash_root =
        crate::service_directory::is_legacy_handcash_wallet_storage_identity_key(expected);
    for raw_cert in candidate_certs {
        let Ok(cert) = serde_json::from_value::<DevServerCertificate>(raw_cert.clone()) else {
            continue;
        };
        if !cert.subject.eq_ignore_ascii_case(peer_identity_key) {
            continue;
        }
        let certifier_matches = cert.certifier.eq_ignore_ascii_case(expected)
            || (allow_handcash_root
                && cert
                    .certifier
                    .eq_ignore_ascii_case(crate::service_directory::HANDCASH_SERVICE_ROOT_KEY));
        if !certifier_matches {
            continue;
        }
        if verify_dev_server_certificate(&cert).is_some() {
            return Ok(());
        }
    }

    if expected.eq_ignore_ascii_case(crate::service_directory::HANDCASH_SERVICE_ROOT_KEY)
        && crate::service_directory::is_legacy_handcash_wallet_storage_identity_key(peer_identity_key)
    {
        return Ok(());
    }

    Err(format!(
        "Storage auth server identityKey mismatch: expected {}, got {}",
        expected.to_ascii_lowercase(),
        peer_identity_key
    ))
}

/// Verify a BRC-103 `initialResponse` server handshake (`HC-S27-01`).
/// When `expected_peer_identity_key` is provided, fails closed if the server's
/// `identityKey` does not match (or lack valid BRC-52 delegation) before any
/// authenticated RPC data is sent.
pub fn verify_brc103_initial_response(
    deriver: &KeyDeriver,
    client_session_nonce: &str,
    init_resp: &Value,
    header_sig_hex: Option<&str>,
    expected_peer_identity_key: Option<&str>,
) -> Result<(String, String), String> {
    let msg_type = init_resp
        .get("messageType")
        .and_then(Value::as_str)
        .unwrap_or("");
    if msg_type != "initialResponse" {
        return Err(format!("Storage auth response unexpected messageType: {msg_type}"));
    }
    if let Some(version) = init_resp.get("version").and_then(Value::as_str) {
        if version != AUTH_VERSION {
            return Err(format!("Unsupported storage auth version: {version}"));
        }
    }
    let peer_identity_key = init_resp
        .get("identityKey")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 66 && (s.starts_with("02") || s.starts_with("03")))
        .ok_or_else(|| "Storage auth response missing valid identityKey".to_string())?;
    if let Some(expected) = expected_peer_identity_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        verify_brc103_peer_identity_delegation(&peer_identity_key, expected, init_resp)?;
    }
    parse_public_key_hex(&peer_identity_key)
        .map_err(|_| "Storage auth response identityKey is not a valid secp256k1 point".to_string())?;

    let your_nonce = init_resp
        .get("yourNonce")
        .and_then(Value::as_str)
        .ok_or_else(|| "Storage auth response missing yourNonce".to_string())?;
    if your_nonce != client_session_nonce {
        return Err("Storage auth response yourNonce does not match session nonce".into());
    }

    let peer_nonce = init_resp
        .get("initialNonce")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Storage auth response missing initialNonce".to_string())?;

    let client_nonce_bytes = base64::engine::general_purpose::STANDARD
        .decode(client_session_nonce)
        .map_err(|_| "Invalid client session nonce encoding".to_string())?;
    let peer_nonce_bytes = base64::engine::general_purpose::STANDARD
        .decode(peer_nonce)
        .map_err(|_| "Storage auth response initialNonce is not valid base64".to_string())?;
    if peer_nonce_bytes.len() < 16 || peer_nonce_bytes.len() > 64 {
        return Err("Storage auth response initialNonce length out of bounds".into());
    }

    let sig_der = extract_brc103_signature_der(init_resp, header_sig_hex)?;
    let mut data_to_verify = Vec::with_capacity(client_nonce_bytes.len() + peer_nonce_bytes.len());
    data_to_verify.extend_from_slice(&client_nonce_bytes);
    data_to_verify.extend_from_slice(&peer_nonce_bytes);

    let key_id = format!("{client_session_nonce} {peer_nonce}");
    let valid = deriver
        .verify_signature(
            (2, "auth message signature"),
            &key_id,
            Counterparty::PublicKeyHex(peer_identity_key.clone()),
            false,
            Some(&data_to_verify),
            None,
            &sig_der,
        )
        .map_err(|e| format!("Storage auth handshake signature verification error: {e}"))?;
    if !valid {
        return Err("Storage auth handshake signature invalid".into());
    }

    Ok((peer_identity_key, peer_nonce.to_string()))
}

/// Verify a BRC-103/104 authenticated server HTTP response signature (`HC-S27-01`).
#[allow(clippy::too_many_arguments)]
pub fn verify_brc104_response(
    deriver: &KeyDeriver,
    expected_peer_identity_key: &str,
    client_session_nonce: &str,
    expected_request_id: &[u8; 32],
    expected_request_id_b64: &str,
    status: u16,
    response_headers: &[(String, String)],
    body: &[u8],
) -> Result<(), String> {
    let header = |name: &str| -> Option<&str> {
        response_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    };
    let resp_identity = header("x-bsv-auth-identity-key")
        .ok_or_else(|| "Storage RPC response missing x-bsv-auth-identity-key".to_string())?;
    if !resp_identity.eq_ignore_ascii_case(expected_peer_identity_key) {
        return Err("Storage RPC response identity key does not match authenticated server".into());
    }
    let resp_nonce = header("x-bsv-auth-nonce")
        .ok_or_else(|| "Storage RPC response missing x-bsv-auth-nonce".to_string())?;
    let resp_your_nonce = header("x-bsv-auth-your-nonce")
        .ok_or_else(|| "Storage RPC response missing x-bsv-auth-your-nonce".to_string())?;
    if resp_your_nonce != client_session_nonce {
        return Err("Storage RPC response yourNonce does not match session nonce".into());
    }
    let resp_req_id = header("x-bsv-auth-request-id")
        .ok_or_else(|| "Storage RPC response missing x-bsv-auth-request-id".to_string())?;
    if resp_req_id != expected_request_id_b64 {
        return Err("Storage RPC response request ID mismatch".into());
    }
    let sig_hex = header("x-bsv-auth-signature")
        .ok_or_else(|| "Storage RPC response missing x-bsv-auth-signature".to_string())?;
    let sig_der = decode_hex(sig_hex)
        .map_err(|_| "Storage RPC response signature is not valid hex".to_string())?;
    if sig_der.is_empty() || sig_der.len() > 1024 {
        return Err("Storage RPC response signature has invalid length".into());
    }

    let mut signed_hdrs: Vec<(String, String)> = response_headers
        .iter()
        .filter_map(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            let include = (lower.starts_with("x-bsv-") && !lower.starts_with("x-bsv-auth"))
                || lower == "authorization";
            include.then(|| (lower, v.clone()))
        })
        .collect();
    signed_hdrs.sort_by(|a, b| a.0.cmp(&b.0));
    let signed_refs: Vec<(&str, &str)> = signed_hdrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let payload = serialize_brc104_response(expected_request_id, status, &signed_refs, body);
    let key_id = format!("{resp_nonce} {client_session_nonce}");
    let valid = deriver
        .verify_signature(
            (2, "auth message signature"),
            &key_id,
            Counterparty::PublicKeyHex(expected_peer_identity_key.to_string()),
            false,
            Some(&payload),
            None,
            &sig_der,
        )
        .map_err(|e| format!("Storage RPC response signature verification error: {e}"))?;
    if !valid {
        return Err("Storage RPC response signature invalid".into());
    }
    Ok(())
}

/// Build a BRC-100 `ValidListOutputsArgs` RPC payload for Toolbox `StorageServer`.
/// `StorageKnex.listOutputs` skips client-side validation and crashes inside
/// `resolveKnexListTags` if `tags` is omitted on an existing basket (e.g. `default`).
fn list_outputs_rpc_params(
    auth_id: Value,
    basket: &str,
    limit: u64,
    offset: u64,
    include_tags: bool,
) -> Value {
    json!([
        auth_id,
        {
            "basket": basket,
            "tags": [],
            "tagQueryMode": "any",
            "limit": limit,
            "offset": offset,
            "includeTags": include_tags,
            "includeLabels": false,
            "includeCustomInstructions": false,
            "includeLockingScripts": false,
            "includeTransactions": false,
            "seekPermission": true,
            "knownTxids": [],
        }
    ])
}

/// Build a BRC-100 `ValidInternalizeActionArgs` RPC payload for Toolbox `StorageServer`.
fn internalize_action_rpc_params(
    auth_id: Value,
    tx_arr: Vec<u64>,
    output_index: u32,
    derivation_prefix: &str,
    derivation_suffix: &str,
    sender_identity_key: &str,
) -> Value {
    json!([
        auth_id,
        {
            "tx": tx_arr,
            "description": "Funded from HandCash",
            "labels": [],
            "seekPermission": true,
            "outputs": [{
                "outputIndex": output_index,
                "protocol": "wallet payment",
                "paymentRemittance": {
                    "derivationPrefix": derivation_prefix,
                    "derivationSuffix": derivation_suffix,
                    "senderIdentityKey": sender_identity_key,
                }
            }]
        }
    ])
}

/// Verify Toolbox `internalizeAction` affirmatively accepted and persisted the output.
/// Mirrors `Wallet.ts` `throwIfUnsuccessfulInternalizeAction`: when broadcast of an unmined tx
/// fails, `StorageKnex.internalizeAction` aborts before inserting the output and returns
/// HTTP 200 with `notDelayedResults` instead of a JSON-RPC error.
fn check_internalize_action_result(result: &Value) -> Result<(), String> {
    if result.get("accepted").and_then(Value::as_bool) != Some(true) {
        return Err("Wallet storage did not accept the internalized action".into());
    }
    if let Some(is_merge) = result.get("isMerge") {
        if !is_merge.is_boolean() {
            return Err("Wallet storage returned an invalid internalization merge verdict".into());
        }
    }
    let ndrs = result.get("notDelayedResults").and_then(Value::as_array);
    let swrs = result.get("sendWithResults").and_then(Value::as_array);
    if let Some(ndrs) = ndrs {
        let all_swrs_unproven = swrs.is_some_and(|arr| {
            !arr.is_empty()
                && arr
                    .iter()
                    .all(|r| r.get("status").and_then(Value::as_str) == Some("unproven"))
        });
        if !all_swrs_unproven {
            if let Some(bad) = ndrs
                .iter()
                .find(|r| r.get("status").and_then(Value::as_str) != Some("success"))
            {
                let status = bad
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let txid = bad.get("txid").and_then(Value::as_str).unwrap_or("");
                let short = &txid[..txid.len().min(12)];
                return Err(format!(
                    "Wallet storage did not complete internalization for {short} (status: {status})"
                ));
            }
        }
    }
    Ok(())
}

/// Verify Toolbox `processAction` did not reject broadcast of the recovery transaction.
fn check_process_action_result(result: &Value) -> Result<(), String> {
    if let Some(ndrs) = result.get("notDelayedResults").and_then(Value::as_array) {
        if let Some(bad) = ndrs.iter().find(|r| {
            matches!(
                r.get("status").and_then(Value::as_str),
                Some("doubleSpend" | "invalidTx" | "serviceError" | "failed")
            )
        }) {
            let status = bad
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("failed");
            return Err(format!(
                "Wallet storage rejected recovery broadcast (status: {status})"
            ));
        }
    }
    Ok(())
}

/// Build a BRC-100 `ValidCreateActionArgs` RPC payload for Toolbox `StorageServer`.
/// `StorageServer` skips client-side `validateCreateActionArgs`, so `createActionCore`
/// throws `WERR_INTERNAL` (`"An internal error has occurred."`) if `isNewTx` is omitted.
fn create_action_rpc_params(
    auth_id: Value,
    locking_script_hex: &str,
    amount: u64,
    custom_instructions: &str,
) -> Value {
    json!([
        auth_id,
        {
            "description": "Recover to HandCash",
            "inputs": [],
            "outputs": [{
                "lockingScript": locking_script_hex,
                "satoshis": amount,
                "outputDescription": "Recover to HandCash",
                "customInstructions": custom_instructions,
                "tags": [],
            }],
            "lockTime": 0,
            "version": 1,
            "labels": [],
            "options": {
                "signAndProcess": true,
                "acceptDelayedBroadcast": false,
                "knownTxids": [],
                "returnTXIDOnly": false,
                "noSend": false,
                "noSendChange": [],
                "sendWith": [],
                "randomizeOutputs": false,
            },
            "isSendWith": false,
            "isDelayed": false,
            "isNoSend": false,
            "isNewTx": true,
            "isRemixChange": false,
            "isSignAction": false,
            "includeAllSourceTransactions": false,
            "isTestWerrReviewActions": false,
        }
    ])
}

struct ToolboxStorageClient {
    http: reqwest::Client,
    endpoint_url: String,
    signed_pathname: String,
    search: String,
    deriver: KeyDeriver,
    identity_key: String,
    session_nonce: String,
    peer_identity_key: String,
    peer_nonce: String,
    next_id: u64,
}

impl ToolboxStorageClient {
    async fn connect_resolved(
        server_key: SecretKeyBytes,
        resolved: &crate::service_directory::ResolvedServiceEndpoint,
    ) -> Result<Self, String> {
        let candidates: Vec<&str> = if !resolved.candidates.is_empty() {
            resolved.candidates.iter().map(String::as_str).collect()
        } else if !resolved.url.is_empty() {
            vec![resolved.url.as_str()]
        } else {
            Vec::new()
        };
        if candidates.is_empty() {
            return Err("No wallet storage endpoint resolved".into());
        }
        let mut last_err = String::from("Could not connect to wallet storage");
        for url in candidates {
            match Self::connect(server_key.clone(), url, resolved.identity_key.as_deref()).await {
                Ok(client) => return Ok(client),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    async fn connect(
        server_key: SecretKeyBytes,
        endpoint_url: &str,
        expected_identity_key: Option<&str>,
    ) -> Result<Self, String> {
        let (origin, pathname, search) = split_url_parts(endpoint_url)?;
        let identity_key = server_key
            .public_key_hex()
            .map_err(|e| e.to_string())?
            .to_ascii_lowercase();
        let deriver = KeyDeriver::new(server_key);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("HTTP client init failed: {e}"))?;

        // BRC-103/104 servers expect a 48-byte initialNonce (matching @bsv/sdk createNonce).
        let mut session_nonce_bytes = [0u8; 48];
        rand::rngs::OsRng.fill_bytes(&mut session_nonce_bytes);
        let session_nonce = base64::engine::general_purpose::STANDARD.encode(session_nonce_bytes);
        let auth_url = auth_url_for_endpoint(&origin, &pathname);
        let init_req = json!({
            "version": AUTH_VERSION,
            "messageType": "initialRequest",
            "identityKey": identity_key,
            "initialNonce": session_nonce,
            "requestedCertificates": { "certifiers": [], "types": {} },
        });
        let resp = http
            .post(&auth_url)
            .header("content-type", "application/json")
            .json(&init_req)
            .send()
            .await
            .map_err(|e| format!("Storage auth handshake failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "Storage auth handshake returned HTTP {}",
                resp.status().as_u16()
            ));
        }
        let header_sig_hex = resp
            .headers()
            .get("x-bsv-auth-signature")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let init_resp: Value = resp
            .json()
            .await
            .map_err(|e| format!("Invalid storage auth response: {e}"))?;
        let (peer_identity_key, peer_nonce) = verify_brc103_initial_response(
            &deriver,
            &session_nonce,
            &init_resp,
            header_sig_hex.as_deref(),
            expected_identity_key,
        )?;

        let signed_pathname = signed_pathname_for_endpoint(&pathname);
        let mut client = Self {
            http,
            endpoint_url: endpoint_url.trim().to_string(),
            signed_pathname,
            search,
            deriver,
            identity_key,
            session_nonce,
            peer_identity_key,
            peer_nonce,
            next_id: 1,
        };
        let avail = client.rpc_call("makeAvailable", json!([])).await?;
        if expected_identity_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some()
        {
            let reported = avail
                .get("storageIdentityKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "Storage makeAvailable response missing storageIdentityKey".to_string()
                })?;
            if !reported.eq_ignore_ascii_case(&client.peer_identity_key) {
                return Err(format!(
                    "Storage makeAvailable storageIdentityKey mismatch: expected {}, got {}",
                    client.peer_identity_key,
                    reported.to_ascii_lowercase()
                ));
            }
        }
        let _ = client
            .rpc_call("findOrInsertUser", json!([client.identity_key]))
            .await;
        Ok(client)
    }

    async fn rpc_call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let body_val = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
            "id": id,
        });
        let body_bytes = serde_json::to_vec(&body_val).map_err(|e| e.to_string())?;

        let mut request_id = [0u8; 32];
        let mut request_nonce_bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut request_id);
        rand::rngs::OsRng.fill_bytes(&mut request_nonce_bytes);
        let request_id_b64 = base64::engine::general_purpose::STANDARD.encode(request_id);
        let request_nonce = base64::engine::general_purpose::STANDARD.encode(request_nonce_bytes);

        let payload = serialize_brc104_request(
            &request_id,
            "POST",
            &self.signed_pathname,
            &self.search,
            &[("content-type", "application/json")],
            &body_bytes,
        );
        let sig_der = self
            .deriver
            .create_signature(
                (2, "auth message signature"),
                &format!("{request_nonce} {}", self.peer_nonce),
                Counterparty::PublicKeyHex(self.peer_identity_key.clone()),
                Some(&payload),
                None,
            )
            .map_err(|e| format!("Could not sign storage request: {e}"))?;

        let resp = self
            .http
            .post(&self.endpoint_url)
            .header("content-type", "application/json")
            .header("x-bsv-auth-version", AUTH_VERSION)
            .header("x-bsv-auth-identity-key", &self.identity_key)
            .header("x-bsv-auth-nonce", &request_nonce)
            .header("x-bsv-auth-your-nonce", &self.peer_nonce)
            .header("x-bsv-auth-signature", encode_hex(&sig_der))
            .header("x-bsv-auth-request-id", &request_id_b64)
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| format!("Storage RPC {method} failed: {e}"))?;
        let status = resp.status();
        let response_headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str().to_string(), s.to_string())))
            .collect();
        let resp_bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("Storage RPC {method} body error: {e}"))?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&resp_bytes);
            return Err(format!("Storage RPC {method} HTTP {}: {text}", status.as_u16()));
        }
        verify_brc104_response(
            &self.deriver,
            &self.peer_identity_key,
            &self.session_nonce,
            &request_id,
            &request_id_b64,
            status.as_u16(),
            &response_headers,
            &resp_bytes,
        )?;
        let parsed: Value = serde_json::from_slice(&resp_bytes)
            .map_err(|e| format!("Storage RPC {method} invalid JSON: {e}"))?;
        if let Some(err) = parsed.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| err.get("description").and_then(Value::as_str))
                .map(ToString::to_string)
                .unwrap_or_else(|| err.to_string());
            return Err(format!("Storage RPC {method}: {msg}"));
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }

    fn auth_id(&self) -> Value {
        json!({ "identityKey": self.identity_key })
    }

    fn list_outputs_params(
        &self,
        basket: &str,
        limit: u64,
        offset: u64,
        include_tags: bool,
    ) -> Value {
        list_outputs_rpc_params(self.auth_id(), basket, limit, offset, include_tags)
    }

    async fn list_all_outputs(&mut self, basket: &str, include_tags: bool) -> Result<Vec<Value>, String> {
        let mut all = Vec::new();
        let mut offset = 0u64;
        loop {
            let res = self
                .rpc_call(
                    "listOutputs",
                    self.list_outputs_params(basket, PAGE_SIZE, offset, include_tags),
                )
                .await?;
            let total = res.get("totalOutputs").and_then(Value::as_u64).unwrap_or(0);
            let outputs = res
                .get("outputs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let page_len = outputs.len() as u64;
            all.extend(outputs);
            if page_len < PAGE_SIZE || (all.len() as u64) >= total {
                return Ok(all);
            }
            offset += PAGE_SIZE;
        }
    }

    async fn summarize(&mut self) -> Result<DevWalletSummary, String> {
        let money_rows = self.list_all_outputs("default", false).await?;
        let items_res = self
            .rpc_call(
                "listOutputs",
                self.list_outputs_params(ITEM_STORAGE_BASKET, 1, 0, false),
            )
            .await?;
        let token_rows = self.list_all_outputs(TOKEN_BASKET, true).await?;

        let money: u64 = money_rows
            .iter()
            .filter_map(|o| o.get("satoshis").and_then(Value::as_u64))
            .sum();
        let items = items_res
            .get("totalOutputs")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let mut token_ids = HashSet::new();
        let prefix = format!("{TOKEN_BASKET}:");
        for row in &token_rows {
            if let Some(tags) = row.get("tags").and_then(Value::as_array) {
                for tag in tags.iter().filter_map(Value::as_str) {
                    let trimmed = tag.trim();
                    if trimmed.to_ascii_lowercase().starts_with(&prefix) {
                        let id = trimmed[prefix.len()..].trim().to_ascii_lowercase();
                        if !id.is_empty() {
                            token_ids.insert(id);
                        }
                    }
                }
            }
        }
        Ok(DevWalletSummary {
            money,
            money_outputs: money_rows.len(),
            items,
            tokens: token_ids.len(),
        })
    }

    async fn internalize_brc29(
        &mut self,
        atomic_beef: &[u8],
        output_index: u32,
        derivation_prefix: &str,
        derivation_suffix: &str,
        sender_identity_key: &str,
    ) -> Result<(), String> {
        let tx_arr: Vec<u64> = atomic_beef.iter().map(|b| *b as u64).collect();
        let res = self
            .rpc_call(
                "internalizeAction",
                internalize_action_rpc_params(
                    self.auth_id(),
                    tx_arr,
                    output_index,
                    derivation_prefix,
                    derivation_suffix,
                    sender_identity_key,
                ),
            )
            .await?;
        check_internalize_action_result(&res)
    }

    async fn spend_recover_to(
        &mut self,
        recipient_identity_key: &str,
        initial_satoshis: u64,
    ) -> Result<PendingDevRecover, String> {
        let mut p_bytes = [0u8; 16];
        let mut s_bytes = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut p_bytes);
        rand::rngs::OsRng.fill_bytes(&mut s_bytes);
        let derivation_prefix = base64::engine::general_purpose::STANDARD.encode(p_bytes);
        let derivation_suffix = base64::engine::general_purpose::STANDARD.encode(s_bytes);
        let key_id = format!("{derivation_prefix} {derivation_suffix}");
        let derived_pub = self
            .deriver
            .derive_public_key(
                BRC29_PROTOCOL,
                &key_id,
                Counterparty::PublicKeyHex(recipient_identity_key.to_string()),
                false,
            )
            .map_err(|e| format!("Could not derive recovery key: {e}"))?;
        let locking_script_hex = encode_hex(&p2pkh_locking_script_from_pubkey(&derived_pub));
        let custom_instructions = json!({
            "derivationPrefix": derivation_prefix,
            "derivationSuffix": derivation_suffix,
            "payee": recipient_identity_key,
        })
        .to_string();

        let mut amount = initial_satoshis;
        for attempt in 1..=3 {
            let create_res = self
                .rpc_call(
                    "createAction",
                    create_action_rpc_params(
                        self.auth_id(),
                        &locking_script_hex,
                        amount,
                        &custom_instructions,
                    ),
                )
                .await;
            match create_res {
                Ok(res) => {
                    return self
                        .sign_and_process_recover(
                            res,
                            amount,
                            &derivation_prefix,
                            &derivation_suffix,
                        )
                        .await;
                }
                Err(err) => {
                    if let Some(short) = fee_shortfall(&err) {
                        if attempt < 3 && amount > short {
                            amount -= short;
                            continue;
                        }
                    }
                    return Err(err);
                }
            }
        }
        Err("Could not create recovery transaction".into())
    }

    async fn sign_and_process_recover(
        &mut self,
        create_res: Value,
        satoshis: u64,
        derivation_prefix: &str,
        derivation_suffix: &str,
    ) -> Result<PendingDevRecover, String> {
        let reference = create_res
            .get("reference")
            .and_then(Value::as_str)
            .ok_or_else(|| "Server storage createAction missing reference".to_string())?
            .to_string();
        let version = create_res
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;
        let lock_time = create_res
            .get("lockTime")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let inputs_arr = create_res
            .get("inputs")
            .and_then(Value::as_array)
            .ok_or_else(|| "Server storage createAction missing inputs".to_string())?;
        let outputs_arr = create_res
            .get("outputs")
            .and_then(Value::as_array)
            .ok_or_else(|| "Server storage createAction missing outputs".to_string())?;

        let mut tx = Transaction {
            version,
            inputs: Vec::with_capacity(inputs_arr.len()),
            outputs: Vec::with_capacity(outputs_arr.len()),
            lock_time,
        };
        let mut input_meta: Vec<(u64, Vec<u8>, SecretKeyBytes)> = Vec::new();
        for inp in inputs_arr {
            let source_txid = inp
                .get("sourceTxid")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing sourceTxid in recovery input".to_string())?;
            let source_vout = inp
                .get("sourceVout")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let source_sats = inp
                .get("sourceSatoshis")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let lock_hex = inp
                .get("sourceLockingScript")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing sourceLockingScript in recovery input".to_string())?;
            let lock_script = decode_hex(lock_hex).map_err(|e| e.to_string())?;
            let prefix = inp
                .get("derivationPrefix")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let suffix = inp
                .get("derivationSuffix")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let sender = inp
                .get("senderIdentityKey")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let cp = if sender.is_empty() || sender.eq_ignore_ascii_case(&self.identity_key) {
                Counterparty::SelfParty
            } else {
                Counterparty::PublicKeyHex(sender.to_string())
            };
            let sk = self
                .deriver
                .derive_private_key(BRC29_PROTOCOL, &format!("{prefix} {suffix}"), cp)
                .map_err(|e| format!("Could not derive recovery input key: {e}"))?;
            let prev_txid_bytes = decode_hex(source_txid).map_err(|e| e.to_string())?;
            if prev_txid_bytes.len() != 32 {
                return Err("Invalid sourceTxid length".into());
            }
            tx.inputs.push(handcash_bitcoin::tx::TxInput {
                prev_txid: source_txid.trim().to_ascii_lowercase(),
                prev_vout: source_vout,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            });
            input_meta.push((source_sats, lock_script, sk));
        }
        let create_derivation_prefix = create_res
            .get("derivationPrefix")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        for out in outputs_arr {
            let sats = out.get("satoshis").and_then(Value::as_u64).unwrap_or(0);
            let explicit_script_hex = out
                .get("lockingScript")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let script = if let Some(script_hex) = explicit_script_hex {
                decode_hex(script_hex).map_err(|e| e.to_string())?
            } else if out.get("providedBy").and_then(Value::as_str) == Some("storage")
                && out.get("purpose").and_then(Value::as_str) == Some("change")
            {
                let prefix = create_derivation_prefix.ok_or_else(|| {
                    "Server storage createAction missing derivationPrefix for change output"
                        .to_string()
                })?;
                let suffix = out
                    .get("derivationSuffix")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "Server storage createAction change output missing derivationSuffix"
                            .to_string()
                    })?;
                let pk = self
                    .deriver
                    .derive_public_key(
                        BRC29_PROTOCOL,
                        &format!("{prefix} {suffix}"),
                        Counterparty::SelfParty,
                        true,
                    )
                    .map_err(|e| format!("Could not derive recovery change key: {e}"))?;
                p2pkh_locking_script_from_pubkey(&pk)
            } else {
                return Err("Missing lockingScript in recovery output".to_string());
            };
            tx.outputs.push(handcash_bitcoin::tx::TxOutput {
                satoshis: sats,
                locking_script: script,
            });
        }
        for (idx, (source_sats, lock_script, sk)) in input_meta.iter().enumerate() {
            sign_p2pkh_input(
                &mut tx,
                idx,
                sk,
                lock_script,
                *source_sats,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| format!("Could not sign recovery input {idx}: {e}"))?;
        }
        let raw_tx = tx.to_bytes().map_err(|e| e.to_string())?;
        let txid = tx.txid_hex().map_err(|e| e.to_string())?;
        let raw_tx_arr: Vec<u64> = raw_tx.iter().map(|b| *b as u64).collect();
        let proc_res = self
            .rpc_call(
                "processAction",
                json!([
                    self.auth_id(),
                    {
                        "isNewTx": true,
                        "isSendWith": false,
                        "isNoSend": false,
                        "isDelayed": false,
                        "reference": reference,
                        "txid": txid,
                        "rawTx": raw_tx_arr,
                        "sendWith": [],
                    }
                ]),
            )
            .await?;
        check_process_action_result(&proc_res)?;

        // Build AtomicBEEF from inputBeef (if provided) + signed recovery tx
        let mut beef = create_res
            .get("inputBeef")
            .and_then(Value::as_array)
            .and_then(|arr| {
                let bytes: Vec<u8> = arr
                    .iter()
                    .filter_map(|v| v.as_u64().map(|b| b as u8))
                    .collect();
                Beef::from_bytes(&bytes).ok()
            })
            .unwrap_or_default();
        beef.txs.insert(
            txid.clone(),
            BeefTx {
                txid: txid.clone(),
                tx: Some(tx),
                bump_index: None,
                is_txid_only: false,
            },
        );
        beef.atomic_txid = Some(txid.clone());
        let atomic_beef = beef
            .to_atomic_bytes(&txid)
            .unwrap_or_else(|_| raw_tx.clone());

        Ok(PendingDevRecover {
            txid,
            atomic_beef_b64: base64::engine::general_purpose::STANDARD.encode(atomic_beef),
            satoshis,
            derivation_prefix: derivation_prefix.to_string(),
            derivation_suffix: derivation_suffix.to_string(),
        })
    }
}

// ── Async Refresh, Fund, and Recover ────────────────────────────────────────

fn find_output_index_by_script(
    atomic_beef: &[u8],
    txid: &str,
    locking_script: &[u8],
) -> Option<u32> {
    let beef = Beef::from_bytes(atomic_beef).ok()?;
    let tx = beef.find_tx(txid)?;
    tx.outputs
        .iter()
        .position(|out| out.locking_script == locking_script)
        .and_then(|idx| u32::try_from(idx).ok())
}

async fn settle_pending_funds(
    services: &AppServices,
    n: u32,
    client: &mut ToolboxStorageClient,
) -> Result<(), String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let record = require_record(services, n)?;
    let Some(wallet) = record.wallet else {
        return Ok(());
    };
    for fund in wallet.pending_funds {
        let beef_bytes = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &fund.txid)
            .ok()
            .flatten()
            .map(|(_kind, bytes)| bytes);
        let Some(beef) = beef_bytes else {
            return Err(format!(
                "Could not load funding transaction {}",
                &fund.txid[..fund.txid.len().min(12)]
            ));
        };
        // Self-heal legacy pending funds that recorded `output_index: 0` before
        // `fund_dev_wallet_async` resolved the shuffled BRC-265 output position.
        let key_id = format!("{} {}", fund.derivation_prefix, fund.derivation_suffix);
        let resolved_vout = client
            .deriver
            .derive_public_key(
                BRC29_PROTOCOL,
                &key_id,
                Counterparty::PublicKeyHex(summary.identity_key.clone()),
                true,
            )
            .ok()
            .map(|pk| p2pkh_locking_script_from_pubkey(&pk))
            .and_then(|script| find_output_index_by_script(&beef, &fund.txid, &script))
            .unwrap_or(fund.output_index);
        if resolved_vout != fund.output_index {
            services.host_log.append(
                "info",
                "dev-wallet",
                &format!(
                    "corrected pending fund {} outputIndex {} -> {} for dev key {n}",
                    &fund.txid[..fund.txid.len().min(12)],
                    fund.output_index,
                    resolved_vout
                ),
            );
        }
        client
            .internalize_brc29(
                &beef,
                resolved_vout,
                &fund.derivation_prefix,
                &fund.derivation_suffix,
                &summary.identity_key,
            )
            .await?;
        let txid_done = fund.txid.clone();
        let orig_vout_done = fund.output_index;
        let now = now_ms();
        let mut ledger = read_dev_key_ledger(services);
        if let Some(k) = ledger.keys.iter_mut().find(|k| k.n == n) {
            if let Some(ref mut w) = k.wallet {
                w.pending_funds.retain(|p| {
                    !(p.txid == txid_done
                        && (p.output_index == orig_vout_done || p.output_index == resolved_vout))
                });
            }
        }
        ledger
            .settled_funds
            .insert(normalize_fund_key(&txid_done, resolved_vout), now);
        if orig_vout_done != resolved_vout {
            ledger
                .settled_funds
                .insert(normalize_fund_key(&txid_done, orig_vout_done), now);
        }
        write_dev_key_ledger(services, &ledger)?;
    }
    Ok(())
}

/// Refresh a key's remote Toolbox storage wallet (settling any pending funds first).
pub async fn refresh_dev_wallet_async(
    services: &AppServices,
    n: u32,
) -> Result<DevWalletSummary, String> {
    let session = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let record = require_record(services, n)?;
    let wallet = record
        .wallet
        .clone()
        .ok_or_else(|| format!("Key {n} has no wallet"))?;
    let server_key = private_key_for_record(services, &record)?
        .ok_or_else(|| format!("Present the identity Key {n} signs as to use it."))?;
    let resolved = resolved_dev_wallet_storage_endpoint(services, &wallet, &session.chain);
    let slot = cache_slot(
        &session.chain,
        &session.identity_key,
        n,
        resolved.identity_key.as_deref(),
        &resolved.url,
    );

    {
        let mut cache = services
            .dev_wallet_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = cache.entry(slot.clone()).or_default();
        entry.refreshing = true;
    }

    // Respect the main wallet's backup/storage toggle: when remote storage is off
    // (or network access is disabled), fall back to cached local state instead of
    // hitting the remote worker and surfacing an Unreachable error.
    if crate::native_services::resolved_history_base_url(services).is_none() {
        let mut cache = services
            .dev_wallet_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = cache.entry(slot).or_default();
        entry.refreshing = false;
        entry.error = None;
        return Ok(entry.summary.clone().unwrap_or_default());
    }

    let result = async {
        let mut client = ToolboxStorageClient::connect_resolved(server_key, &resolved).await?;
        settle_pending_funds(services, n, &mut client).await?;
        client.summarize().await
    }
    .await;

    let mut cache = services
        .dev_wallet_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entry = cache.entry(slot).or_default();
    entry.refreshing = false;
    match &result {
        Ok(summary) => {
            entry.summary = Some(summary.clone());
            entry.error = None;
        }
        Err(err) => {
            entry.error = Some(err.clone());
        }
    }
    result
}

/// Persist a BRC-29 funding output in `DevKeyWallet.pending_funds`, immediately attempt
/// Toolbox storage internalization (`internalize_brc29`), and refresh the dev wallet cache.
///
/// Used by the normal Send Money flow (`AppServices::send_bsv_async`) whenever the recipient
/// is one of the user's own managed developer wallets, preserving the exact durable retry
/// and internalization mechanics so the server wallet reliably detects and receives funds.
pub async fn record_and_internalize_dev_wallet_fund_async(
    services: &AppServices,
    n: u32,
    txid: &str,
    atomic_beef: &[u8],
    output_index: u32,
    satoshis: u64,
    derivation_prefix: &str,
    derivation_suffix: &str,
    sender_identity_key: &str,
) -> Result<(), String> {
    let record = require_record(services, n)?;
    let wallet = record
        .wallet
        .clone()
        .ok_or_else(|| format!("Key {n} has no wallet"))?;
    let server_key = private_key_for_record(services, &record)?
        .ok_or_else(|| format!("Present the identity Key {n} signs as to use it."))?;
    let chain = services
        .current_session_summary()
        .map(|s| s.chain)
        .unwrap_or_else(|| "main".to_string());

    let txid_low = txid.trim().to_ascii_lowercase();
    let fund = PendingDevFund {
        txid: txid_low.clone(),
        output_index,
        satoshis,
        derivation_prefix: derivation_prefix.to_string(),
        derivation_suffix: derivation_suffix.to_string(),
    };
    update_wallet(services, n, |w| {
        if !w
            .pending_funds
            .iter()
            .any(|p| p.txid == fund.txid && p.output_index == fund.output_index)
        {
            w.pending_funds.push(fund.clone());
        }
    })?;

    // Try immediate internalization into the server's Toolbox storage; if unreachable,
    // it stays in `pending_funds` and settles on the next refresh.
    let resolved = resolved_dev_wallet_storage_endpoint(services, &wallet, &chain);
    match ToolboxStorageClient::connect_resolved(server_key, &resolved).await {
        Ok(mut client) => match client
            .internalize_brc29(
                atomic_beef,
                output_index,
                derivation_prefix,
                derivation_suffix,
                sender_identity_key,
            )
            .await
        {
            Ok(()) => {
                let mut ledger = read_dev_key_ledger(services);
                if let Some(k) = ledger.keys.iter_mut().find(|k| k.n == n) {
                    if let Some(ref mut w) = k.wallet {
                        w.pending_funds
                            .retain(|p| !(p.txid == txid_low && p.output_index == output_index));
                    }
                }
                ledger
                    .settled_funds
                    .insert(normalize_fund_key(&txid_low, output_index), now_ms());
                let _ = write_dev_key_ledger(services, &ledger);
            }
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "dev-wallet",
                    &format!(
                        "immediate internalize for dev key {n} tx {} vout {output_index} failed: {err}",
                        &txid_low[..txid_low.len().min(12)]
                    ),
                );
            }
        },
        Err(err) => {
            services.host_log.append(
                "warn",
                "dev-wallet",
                &format!(
                    "storage connect for dev key {n} fund {} failed: {err}",
                    &txid_low[..txid_low.len().min(12)]
                ),
            );
        }
    }
    let _ = refresh_dev_wallet_async(services, n).await;
    Ok(())
}

/// Fund a server wallet with a BRC-29 payment from this wallet, then internalize into its storage.
/// Delegates to the unified `AppServices::send_bsv_async` flow so Send Money and direct programmatic
/// funding share the exact same broadcast, pending-fund tracking, internalization, and activity path.
pub async fn fund_dev_wallet_async(
    services: &AppServices,
    n: u32,
    satoshis: u64,
) -> Result<String, String> {
    if satoshis == 0 {
        return Err("Amount must be greater than 0 satoshis.".into());
    }
    let record = require_record(services, n)?;
    if record.wallet.is_none() {
        return Err(format!("Key {n} has no wallet"));
    }
    let server_key = private_key_for_record(services, &record)?
        .ok_or_else(|| format!("Present the identity Key {n} signs as to use it."))?;
    let server_pubkey = server_key.public_key_hex().map_err(|e| e.to_string())?;
    services.send_bsv_async(&server_pubkey, satoshis, "").await
}

/// Move a server wallet's BSV back into this wallet (money only; items/tokens stay).
pub async fn recover_dev_wallet_async(
    services: &AppServices,
    n: u32,
) -> Result<(String, u64), String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let record = require_record(services, n)?;
    let wallet = record
        .wallet
        .clone()
        .ok_or_else(|| format!("Key {n} has no wallet"))?;
    let server_key = private_key_for_record(services, &record)?
        .ok_or_else(|| format!("Present the identity Key {n} signs as to use it."))?;
    let sender_pubkey = server_key.public_key_hex().map_err(|e| e.to_string())?;

    let resolved = resolved_dev_wallet_storage_endpoint(services, &wallet, &summary.chain);
    let mut actor = EffectActor::<ServerWalletRecoverMachine>::default();
    let pending = if let Some(existing_pending) = wallet.pending_recover.clone() {
        actor.send(ServerWalletRecoverEvent::Start {
            plan: MachineRecoverPlan::Finish {
                pending: MachinePendingRecover {
                    txid: existing_pending.txid.clone(),
                    atomic_beef_b64: existing_pending.atomic_beef_b64.clone(),
                    satoshis: existing_pending.satoshis,
                    derivation_prefix: existing_pending.derivation_prefix.clone(),
                    derivation_suffix: existing_pending.derivation_suffix.clone(),
                },
            },
        });
        existing_pending
    } else {
        let mut client = ToolboxStorageClient::connect_resolved(server_key, &resolved).await?;
        let wallet_summary = client.summarize().await?;
        let plan = plan_dev_wallet_recover(&wallet, &wallet_summary);
        let machine_plan = match &plan {
            DevWalletRecoverPlan::Recover { satoshis } => MachineRecoverPlan::Recover {
                satoshis: *satoshis,
            },
            DevWalletRecoverPlan::Finish { pending } => MachineRecoverPlan::Finish {
                pending: MachinePendingRecover {
                    txid: pending.txid.clone(),
                    atomic_beef_b64: pending.atomic_beef_b64.clone(),
                    satoshis: pending.satoshis,
                    derivation_prefix: pending.derivation_prefix.clone(),
                    derivation_suffix: pending.derivation_suffix.clone(),
                },
            },
            DevWalletRecoverPlan::Refuse { reason } => MachineRecoverPlan::Refuse {
                reason: (*reason).to_string(),
            },
        };
        actor.send(ServerWalletRecoverEvent::Start { plan: machine_plan });
        match plan {
            DevWalletRecoverPlan::Refuse { reason } => {
                let msg = if reason == "uneconomical" {
                    "Its money does not cover the network fee"
                } else {
                    "Its wallet holds no money"
                };
                return Err(msg.into());
            }
            DevWalletRecoverPlan::Recover { satoshis } => {
                let spent = match client.spend_recover_to(&summary.identity_key, satoshis).await {
                    Ok(p) => p,
                    Err(e) => {
                        actor.send(ServerWalletRecoverEvent::Fail { error: e.clone() });
                        return Err(e);
                    }
                };
                update_wallet(services, n, |w| {
                    w.pending_recover = Some(spent.clone());
                })?;
                actor.send(ServerWalletRecoverEvent::Spent {
                    txid: spent.txid.clone(),
                });
                spent
            }
            DevWalletRecoverPlan::Finish { pending } => pending,
        }
    };

    // Internalize the recovery AtomicBEEF back into this wallet's engine
    let beef_bytes = base64::engine::general_purpose::STANDARD
        .decode(&pending.atomic_beef_b64)
        .map_err(|e| format!("Invalid recovery AtomicBEEF base64: {e}"))?;
    let beef = Beef::from_bytes(&beef_bytes)
        .map_err(|e| format!("Invalid recovery AtomicBEEF: {e}"))?;
    let tx = beef
        .find_tx(&pending.txid)
        .ok_or_else(|| "Recovery AtomicBEEF missing transaction".to_string())?;
    let recovery_vout = {
        let expected_script = {
            let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().and_then(|active| {
                let key_id = format!("{} {}", pending.derivation_prefix, pending.derivation_suffix);
                active
                    .deriver
                    .derive_public_key(
                        BRC29_PROTOCOL,
                        &key_id,
                        Counterparty::PublicKeyHex(sender_pubkey.clone()),
                        true,
                    )
                    .ok()
                    .map(|pk| p2pkh_locking_script_from_pubkey(&pk))
            })
        };
        match expected_script {
            Some(ref script) => find_output_index_by_script(&beef_bytes, &pending.txid, script)
                .ok_or_else(|| {
                    "Recovery transaction does not contain an output locked to this wallet".to_string()
                })?,
            None if tx.outputs.len() == 1 => 0,
            None => return Err("Could not locate recovery output in transaction".into()),
        }
    };
    let tx_out = tx
        .outputs
        .get(recovery_vout as usize)
        .ok_or_else(|| "Recovery transaction has no matching output".to_string())?;

    let _ = services
        .engine
        .upsert_tx_blob(
            &summary.account_id,
            summary.generation,
            pending.txid.clone(),
            "beef".into(),
            beef_bytes,
        )
        .await;
    if let Ok(raw) = tx.to_bytes() {
        let _ = services
            .engine
            .upsert_tx_blob(
                &summary.account_id,
                summary.generation,
                pending.txid.clone(),
                "raw_tx".into(),
                raw,
            )
            .await;
    }
    let deriv_json = json!({
        "protocol": "wallet payment",
        "derivationPrefix": pending.derivation_prefix,
        "derivationSuffix": pending.derivation_suffix,
        "senderIdentityKey": sender_pubkey,
    })
    .to_string();
    let utxo = handcash_storage::UtxoRecord {
        outpoint: format!("{}.{recovery_vout}", pending.txid),
        txid: pending.txid.clone(),
        vout: recovery_vout,
        satoshis: tx_out.satoshis,
        basket: "default".into(),
        state: handcash_storage::UtxoState::Spendable,
        is_change: true,
        derivation_json: Some(deriv_json),
        script_blob_hash: None,
        spent_by_txid: None,
    };
    services
        .engine
        .upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            utxo,
            Some(tx_out.locking_script.clone()),
        )
        .await
        .map_err(|e| format!("Could not internalize recovered funds: {e}"))?;

    let mut ledger = read_dev_key_ledger(services);
    if let Some(k) = ledger.keys.iter_mut().find(|k| k.n == n) {
        if let Some(ref mut w) = k.wallet {
            w.pending_recover = None;
        }
    }
    ledger
        .settled_recovers
        .insert(pending.txid.trim().to_ascii_lowercase(), now_ms());
    write_dev_key_ledger(services, &ledger)?;
    actor.send(ServerWalletRecoverEvent::Internalized);

    if let Ok(bal) = services
        .engine
        .read_balance(&summary.account_id, summary.generation)
        .await
    {
        services.persist_last_trusted_balance(&summary, bal.displayed_sats);
    }
    services.notify_snapshot_changed();
    if crate::native_services::resolved_history_base_url(services).is_some() {
        if let Ok(bytes) = services.create_brc39_backup_bytes() {
            let _ = crate::native_services::upload_brc39_cloud(services, &bytes, true, false).await;
        }
    }
    let _ = refresh_dev_wallet_async(services, n).await;
    Ok((pending.txid, pending.satoshis))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-dev-keys-{tag}-{nanos}"))
    }

    #[test]
    fn derived_dev_key_is_deterministic_brc42_under_server_wallet_protocol() {
        let root_hex = "11".repeat(32);
        let k1a = derived_dev_key(&root_hex, 1).unwrap();
        let k1b = derived_dev_key(&root_hex, 1).unwrap();
        let k2 = derived_dev_key(&root_hex, 2).unwrap();
        assert_eq!(k1a.to_hex().as_str(), k1b.to_hex().as_str());
        assert_ne!(k1a.to_hex().as_str(), k2.to_hex().as_str());
        assert_ne!(k1a.to_hex().as_str(), root_hex.as_str());

        // Direct check against KeyDeriver::derive_private_key([2, "handcash server wallet"], "1", SelfParty)
        let direct = KeyDeriver::new(SecretKeyBytes::from_hex(&root_hex).unwrap())
            .derive_private_key((2, "handcash server wallet"), "1", Counterparty::SelfParty)
            .unwrap();
        assert_eq!(k1a.to_hex().as_str(), direct.to_hex().as_str());
    }

    #[test]
    fn brc52_server_certificate_issues_verifies_and_decrypts_for_anyone() {
        let certifier = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let subject = derived_dev_key(&"22".repeat(32), 7).unwrap();
        let subject_pub = subject.public_key_hex().unwrap();

        let cert = issue_dev_server_certificate(&certifier, &subject_pub, 7).unwrap();
        assert_eq!(cert.cert_type, dev_server_cert_type());
        assert_eq!(cert.subject, subject_pub.to_ascii_lowercase());
        assert_eq!(cert.certifier, certifier.public_key_hex().unwrap().to_ascii_lowercase());
        assert_eq!(cert.revocation_outpoint, DEV_SERVER_NULL_OUTPOINT);

        let decrypted = verify_dev_server_certificate(&cert).expect("certificate verifies");
        assert_eq!(decrypted.get("role").map(String::as_str), Some("server-wallet"));
        assert_eq!(decrypted.get("keyN").map(String::as_str), Some("7"));
        assert!(decrypted.contains_key("issuedAt"));
    }

    #[test]
    fn migrates_v1_and_v2_ledgers_and_preserves_legacy_dev_keys_v1() {
        let dir = temp_dir("migrate");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("alice", "supersecret123", "main").unwrap();

        // Seed a v2 ledger under canonical key
        let canonical_key = svc.account_local_key(DEV_KEYS_LEDGER_KEY).unwrap();
        let v2_json = json!({
            "v": 2,
            "generation": 3,
            "pendingFunds": []
        })
        .to_string();
        svc.durable.set(&canonical_key, &v2_json, false);

        // Seed an old Rust stub array under `handcash.devKeys.v1`
        let stub_key = svc.account_local_key(LEGACY_RUST_DEV_KEYS_KEY).unwrap();
        let stub_json = json!([{
            "id": "dk-1000",
            "publicKey": "02".to_string() + &"aa".repeat(32),
            "createdAt": 1_700_000_000_000i64,
            "label": "Old Staging Key"
        }])
        .to_string();
        svc.durable.set(&stub_key, &stub_json, false);

        let ledger = read_dev_key_ledger(&svc);
        assert_eq!(ledger.v, 3);
        assert_eq!(ledger.next, 4);
        assert_eq!(ledger.keys.len(), 1);
        assert_eq!(ledger.keys[0].n, 3);
        assert_eq!(
            ledger.keys[0].wallet.as_ref().unwrap().storage_url,
            "https://storage.babbage.systems"
        );

        // list_dev_keys includes both migrated Key 3 AND preserved legacy stub
        let views = list_dev_keys(&svc);
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].n, 3);
        assert!(views[0].public_key.is_some());
        assert_eq!(
            views[1].legacy_stub.as_ref().map(|s| s.label.as_str()),
            Some("Old Staging Key")
        );

        // Generate a new key: allocates n=4, persists storageIdentityKey, resolves worker URL, issues BRC-52 cert
        let n = generate_dev_key(&svc).unwrap();
        assert_eq!(n, 4);
        let env = export_dev_key_config(&svc, 4).unwrap();
        let raw_sk = export_dev_key_private_key(&svc, 4).unwrap();
        assert_eq!(raw_sk.len(), 64);
        assert!(raw_sk.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert!(env.contains(&format!("SERVER_PRIVATE_KEY={raw_sk}")));
        assert!(env.contains(&format!(
            "WALLET_STORAGE_IDENTITY_KEY={}",
            crate::service_directory::HANDCASH_SERVICE_ROOT_KEY
        )));
        assert!(env.contains("WALLET_STORAGE_URL=https://handcash.io/services/v1/wallet-storage"));
        assert!(env.contains("BSV_NETWORK=main"));
        assert!(env.contains("SERVER_CERTIFICATE="));

        // Revoking removes SERVER_CERTIFICATE from export
        revoke_dev_key_certificate(&svc, 4).unwrap();
        let env_after = export_dev_key_config(&svc, 4).unwrap();
        assert!(!env_after.contains("SERVER_CERTIFICATE="));
        assert!(revoke_dev_key_certificate(&svc, 4).is_err());

        // Legacy stub can be removed without affecting canonical keys
        remove_legacy_stub_dev_key(&svc, "dk-1000").unwrap();
        let views_after = list_dev_keys(&svc);
        assert_eq!(views_after.len(), 2); // Key 3 and Key 4
        let _ = summary;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn recover_plan_and_fee_shortfall_match_ts() {
        let wallet = DevKeyWallet {
            storage_identity_key: Some(default_dev_wallet_storage_identity_key("main").to_string()),
            storage_url: String::new(),
            pending_funds: Vec::new(),
            pending_recover: None,
        };
        assert_eq!(
            plan_dev_wallet_recover(&wallet, &DevWalletSummary::default()),
            DevWalletRecoverPlan::Refuse {
                reason: "nothing-to-recover"
            }
        );
        assert_eq!(
            plan_dev_wallet_recover(
                &wallet,
                &DevWalletSummary {
                    money: 10,
                    money_outputs: 1,
                    items: 0,
                    tokens: 0,
                }
            ),
            DevWalletRecoverPlan::Refuse {
                reason: "uneconomical"
            }
        );
        let plan = plan_dev_wallet_recover(
            &wallet,
            &DevWalletSummary {
                money: 10_000,
                money_outputs: 2,
                items: 0,
                tokens: 0,
            },
        );
        assert_eq!(
            plan,
            DevWalletRecoverPlan::Recover {
                satoshis: 10_000 - recover_fee(2)
            }
        );
        assert_eq!(
            fee_shortfall("Insufficient funds (42 more satoshis are needed, for a total of 500)"),
            Some(42)
        );
    }

    #[test]
    fn default_dev_wallet_storage_uses_identity_keys_and_heals_legacy_handcash_urls() {
        assert_eq!(
            default_dev_wallet_storage_identity_key("main"),
            crate::service_directory::HANDCASH_SERVICE_ROOT_KEY
        );
        assert_eq!(
            default_dev_wallet_storage_identity_key("test"),
            crate::service_directory::HANDCASH_SERVICE_ROOT_KEY
        );
        assert_eq!(
            default_dev_wallet_storage_url("main"),
            "https://handcash.io/services/v1/wallet-storage"
        );
        assert_eq!(
            default_dev_wallet_storage_url("test"),
            "https://handcash-wallet-storage-test.bcryderman.workers.dev"
        );

        // Legacy v3 ledger row that persisted nonexistent wallet-storage.handcash.io heals to identity-routed
        let legacy_json = r#"{"v":3,"next":2,"keys":[{"n":1,"material":{"kind":"derived"},"wallet":{"storageUrl":"https://wallet-storage.handcash.io","pendingFunds":[],"pendingRecover":null},"createdAt":1000}]}"#;
        let healed = parse_dev_key_ledger_json(legacy_json, "main", "02aa").unwrap();
        let w = healed.keys[0].wallet.as_ref().unwrap();
        assert_eq!(
            w.storage_identity_key.as_deref(),
            Some(default_dev_wallet_storage_identity_key("main"))
        );
        assert!(w.storage_url.is_empty());
    }

    #[test]
    fn brc103_initial_response_verifies_valid_and_rejects_forged_handshakes() {
        let client_sk = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let server_sk = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let rogue_sk = SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap();
        let client_ik = client_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server_ik = server_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let client_deriver = KeyDeriver::new(client_sk);
        let server_deriver = KeyDeriver::new(server_sk);
        let rogue_deriver = KeyDeriver::new(rogue_sk);

        let client_nonce = base64::engine::general_purpose::STANDARD.encode([0x1au8; 32]);
        let server_nonce = base64::engine::general_purpose::STANDARD.encode([0x2bu8; 32]);
        let mut preimage = Vec::new();
        preimage.extend_from_slice(&[0x1au8; 32]);
        preimage.extend_from_slice(&[0x2bu8; 32]);
        let key_id = format!("{client_nonce} {server_nonce}");
        let valid_sig = server_deriver
            .create_signature(
                (2, "auth message signature"),
                &key_id,
                Counterparty::PublicKeyHex(client_ik.clone()),
                Some(&preimage),
                None,
            )
            .unwrap();

        // 1. Valid BRC-103 initialResponse (JSON byte-array signature) succeeds (unpinned and pinned).
        let valid_resp = json!({
            "version": AUTH_VERSION,
            "messageType": "initialResponse",
            "identityKey": server_ik,
            "initialNonce": server_nonce,
            "yourNonce": client_nonce,
            "signature": valid_sig.iter().map(|&b| b as u64).collect::<Vec<_>>(),
        });
        let (ik, pn) = verify_brc103_initial_response(&client_deriver, &client_nonce, &valid_resp, None, None).unwrap();
        assert_eq!(ik, server_ik);
        assert_eq!(pn, server_nonce);
        assert!(verify_brc103_initial_response(&client_deriver, &client_nonce, &valid_resp, None, Some(&server_ik)).is_ok());

        // 1b. Pinned identity key mismatch fails closed even on valid signature.
        let other_ik = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap().public_key_hex().unwrap().to_ascii_lowercase();
        let pin_err = verify_brc103_initial_response(&client_deriver, &client_nonce, &valid_resp, None, Some(&other_ik)).unwrap_err();
        assert!(pin_err.contains("mismatch"), "{pin_err}");

        // 2. Missing signature rejected.
        let missing_sig = json!({
            "version": AUTH_VERSION,
            "messageType": "initialResponse",
            "identityKey": server_ik,
            "initialNonce": server_nonce,
            "yourNonce": client_nonce,
        });
        assert!(verify_brc103_initial_response(&client_deriver, &client_nonce, &missing_sig, None, None).is_err());

        // 3. Forged signature (signed by rogue key claiming server_ik) rejected.
        let rogue_sig = rogue_deriver
            .create_signature(
                (2, "auth message signature"),
                &key_id,
                Counterparty::PublicKeyHex(client_ik),
                Some(&preimage),
                None,
            )
            .unwrap();
        let forged_resp = json!({
            "version": AUTH_VERSION,
            "messageType": "initialResponse",
            "identityKey": server_ik,
            "initialNonce": server_nonce,
            "yourNonce": client_nonce,
            "signature": encode_hex(&rogue_sig),
        });
        assert!(verify_brc103_initial_response(&client_deriver, &client_nonce, &forged_resp, None, None).is_err());

        // 4. Flipped byte in valid signature rejected.
        let mut flipped = valid_sig.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0x01;
        let tampered_resp = json!({
            "version": AUTH_VERSION,
            "messageType": "initialResponse",
            "identityKey": server_ik,
            "initialNonce": server_nonce,
            "yourNonce": client_nonce,
            "signature": encode_hex(&flipped),
        });
        assert!(verify_brc103_initial_response(&client_deriver, &client_nonce, &tampered_resp, None, None).is_err());

        // 5. Echoed yourNonce mismatch rejected.
        let wrong_nonce = base64::engine::general_purpose::STANDARD.encode([0x99u8; 32]);
        assert!(verify_brc103_initial_response(&client_deriver, &wrong_nonce, &valid_resp, None, None).is_err());

        // 6. BRC-52 serverCertificate delegation: server_ik delegated by root_sk accepted when pinned to root_ik.
        let root_sk = SecretKeyBytes::from_hex(&"77".repeat(32)).unwrap();
        let root_ik = root_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let valid_cert = issue_dev_server_certificate(&root_sk, &server_ik, 1).unwrap();
        let delegated_resp = json!({
            "version": AUTH_VERSION,
            "messageType": "initialResponse",
            "identityKey": server_ik,
            "initialNonce": server_nonce,
            "yourNonce": client_nonce,
            "signature": valid_sig.iter().map(|&b| b as u64).collect::<Vec<_>>(),
            "serverCertificate": valid_cert,
        });
        let (del_ik, _) = verify_brc103_initial_response(
            &client_deriver,
            &client_nonce,
            &delegated_resp,
            None,
            Some(&root_ik),
        )
        .unwrap();
        assert_eq!(del_ik, server_ik);

        // 6b. Wrong certifier rejected even with valid BRC-52 certificate.
        assert!(verify_brc103_initial_response(
            &client_deriver,
            &client_nonce,
            &delegated_resp,
            None,
            Some(&other_ik),
        )
        .is_err());

        // 6c. Subject mismatch (valid cert issued to other_ik replayed by server_ik) rejected.
        let other_cert = issue_dev_server_certificate(&root_sk, &other_ik, 2).unwrap();
        let replay_resp = json!({
            "version": AUTH_VERSION,
            "messageType": "initialResponse",
            "identityKey": server_ik,
            "initialNonce": server_nonce,
            "yourNonce": client_nonce,
            "signature": valid_sig.iter().map(|&b| b as u64).collect::<Vec<_>>(),
            "serverCertificate": other_cert,
        });
        assert!(verify_brc103_initial_response(
            &client_deriver,
            &client_nonce,
            &replay_resp,
            None,
            Some(&root_ik),
        )
        .is_err());

        // 6d. Tampered BRC-52 certificate signature rejected.
        let mut bad_cert = valid_cert.clone();
        bad_cert.signature = "00".repeat(64);
        let bad_cert_resp = json!({
            "version": AUTH_VERSION,
            "messageType": "initialResponse",
            "identityKey": server_ik,
            "initialNonce": server_nonce,
            "yourNonce": client_nonce,
            "signature": valid_sig.iter().map(|&b| b as u64).collect::<Vec<_>>(),
            "serverCertificate": bad_cert,
        });
        assert!(verify_brc103_initial_response(
            &client_deriver,
            &client_nonce,
            &bad_cert_resp,
            None,
            Some(&root_ik),
        )
        .is_err());

        // 6e. Pre-rotation transition fallback: legacy HandCash standalone key passes when pinned to HANDCASH_SERVICE_ROOT_KEY.
        assert!(verify_brc103_peer_identity_delegation(
            crate::service_directory::HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN,
            crate::service_directory::HANDCASH_SERVICE_ROOT_KEY,
            &json!({}),
        )
        .is_ok());
        // Arbitrary non-HandCash key without cert still fails closed when pinned to HANDCASH_SERVICE_ROOT_KEY.
        assert!(verify_brc103_peer_identity_delegation(
            &other_ik,
            crate::service_directory::HANDCASH_SERVICE_ROOT_KEY,
            &json!({}),
        )
        .is_err());
    }

    #[test]
    fn brc104_response_verifies_valid_and_rejects_forged_or_tampered_responses() {
        let client_sk = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
        let server_sk = SecretKeyBytes::from_hex(&"66".repeat(32)).unwrap();
        let client_ik = client_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server_ik = server_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let client_deriver = KeyDeriver::new(client_sk);
        let server_deriver = KeyDeriver::new(server_sk);

        let client_session_nonce = base64::engine::general_purpose::STANDARD.encode([0x11u8; 32]);
        let server_msg_nonce = base64::engine::general_purpose::STANDARD.encode([0x22u8; 32]);
        let request_id = [0x33u8; 32];
        let request_id_b64 = base64::engine::general_purpose::STANDARD.encode(request_id);
        let body = br#"{"jsonrpc":"2.0","result":{"ok":true},"id":1}"#;

        let payload = serialize_brc104_response(&request_id, 200, &[], body);
        let sig = server_deriver
            .create_signature(
                (2, "auth message signature"),
                &format!("{server_msg_nonce} {client_session_nonce}"),
                Counterparty::PublicKeyHex(client_ik),
                Some(&payload),
                None,
            )
            .unwrap();
        let headers = vec![
            ("x-bsv-auth-version".into(), AUTH_VERSION.into()),
            ("x-bsv-auth-identity-key".into(), server_ik.clone()),
            ("x-bsv-auth-nonce".into(), server_msg_nonce),
            ("x-bsv-auth-your-nonce".into(), client_session_nonce.clone()),
            ("x-bsv-auth-request-id".into(), request_id_b64.clone()),
            ("x-bsv-auth-signature".into(), encode_hex(&sig)),
        ];
        assert!(verify_brc104_response(
            &client_deriver,
            &server_ik,
            &client_session_nonce,
            &request_id,
            &request_id_b64,
            200,
            &headers,
            body,
        )
        .is_ok());

        // Tampered response body rejected.
        assert!(verify_brc104_response(
            &client_deriver,
            &server_ik,
            &client_session_nonce,
            &request_id,
            &request_id_b64,
            200,
            &headers,
            br#"{"jsonrpc":"2.0","result":{"ok":false},"id":1}"#
        )
        .is_err());

        // Missing auth headers rejected.
        assert!(verify_brc104_response(
            &client_deriver,
            &server_ik,
            &client_session_nonce,
            &request_id,
            &request_id_b64,
            200,
            &[],
            body,
        )
        .is_err());
    }

    #[tokio::test]
    async fn toolbox_storage_client_rejects_forged_server_handshake_over_http() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let fake_server_sk = SecretKeyBytes::from_hex(&"77".repeat(32)).unwrap();
        let fake_server_ik = fake_server_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server_handle = std::thread::spawn(move || {
            if let Ok(mut req) = server.recv() {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let parsed: Value = serde_json::from_str(&body).unwrap();
                let client_nonce = parsed["initialNonce"].as_str().unwrap_or("");
                let server_nonce = base64::engine::general_purpose::STANDARD.encode([0xabu8; 32]);
                let forged = json!({
                    "version": AUTH_VERSION,
                    "messageType": "initialResponse",
                    "identityKey": fake_server_ik,
                    "initialNonce": server_nonce,
                    "yourNonce": client_nonce,
                    "signature": "3045022100aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0220bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                })
                .to_string();
                let resp = tiny_http::Response::from_string(forged).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
                );
                let _ = req.respond(resp);
            }
        });

        let client_sk = SecretKeyBytes::from_hex(&"88".repeat(32)).unwrap();
        let url = format!("http://{addr}/");
        let err = ToolboxStorageClient::connect(client_sk, &url, None)
            .await
            .err()
            .expect("forged BRC-103 server handshake must be rejected");
        assert!(err.contains("signature"), "{err}");
        let _ = server_handle.join();
    }

    #[tokio::test]
    async fn toolbox_storage_client_accepts_valid_brc103_and_enforces_identity_pinning() {
        let run_case = |tamper_rpc_sig: bool, pin_mode: &'static str| async move {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let addr = server.server_addr().to_ip().unwrap();
            let server_sk = SecretKeyBytes::from_hex(&"91".repeat(32)).unwrap();
            let server_ik = server_sk.public_key_hex().unwrap().to_ascii_lowercase();
            let wrong_ik = SecretKeyBytes::from_hex(&"93".repeat(32))
                .unwrap()
                .public_key_hex()
                .unwrap()
                .to_ascii_lowercase();
            let server_deriver = KeyDeriver::new(server_sk);
            let server_ik_for_thread = server_ik.clone();
            let wrong_ik_for_thread = wrong_ik.clone();
            let handle = std::thread::spawn(move || {
                let server_nonce_bytes = [0x42u8; 32];
                let server_nonce =
                    base64::engine::general_purpose::STANDARD.encode(server_nonce_bytes);
                let mut client_nonce = String::new();
                let mut client_ik = String::new();
                let expected_reqs = if pin_mode == "wrong-handshake-pin" {
                    1
                } else if tamper_rpc_sig || pin_mode == "wrong-make-available" {
                    2
                } else {
                    3
                };
                for _ in 0..expected_reqs {
                    let Ok(mut req) = server.recv() else { break };
                    let path = req.url().to_string();
                    let mut body = String::new();
                    let _ = req.as_reader().read_to_string(&mut body);
                    if path == "/.well-known/auth" {
                        let parsed: Value = serde_json::from_str(&body).unwrap();
                        client_nonce = parsed["initialNonce"].as_str().unwrap().to_string();
                        client_ik = parsed["identityKey"].as_str().unwrap().to_string();
                        let c_bytes = base64::engine::general_purpose::STANDARD
                            .decode(&client_nonce)
                            .unwrap();
                        let mut preimage = Vec::new();
                        preimage.extend_from_slice(&c_bytes);
                        preimage.extend_from_slice(&server_nonce_bytes);
                        let sig = server_deriver
                            .create_signature(
                                (2, "auth message signature"),
                                &format!("{client_nonce} {server_nonce}"),
                                Counterparty::PublicKeyHex(client_ik.clone()),
                                Some(&preimage),
                                None,
                            )
                            .unwrap();
                        let reply = json!({
                            "version": AUTH_VERSION,
                            "messageType": "initialResponse",
                            "identityKey": server_ik_for_thread,
                            "initialNonce": server_nonce,
                            "yourNonce": client_nonce,
                            "signature": sig.iter().map(|&b| b as u64).collect::<Vec<_>>(),
                        })
                        .to_string();
                        let resp = tiny_http::Response::from_string(reply).with_header(
                            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                                .unwrap(),
                        );
                        let _ = req.respond(resp);
                    } else {
                        let req_id_b64 = req
                            .headers()
                            .iter()
                            .find(|h| h.field.equiv("x-bsv-auth-request-id"))
                            .unwrap()
                            .value
                            .as_str()
                            .to_string();
                        let req_id_vec = base64::engine::general_purpose::STANDARD
                            .decode(&req_id_b64)
                            .unwrap();
                        let req_id: [u8; 32] = req_id_vec.try_into().unwrap();
                        let reported_ik = if pin_mode == "wrong-make-available" {
                            &wrong_ik_for_thread
                        } else {
                            &server_ik_for_thread
                        };
                        let rpc_body = json!({
                            "jsonrpc": "2.0",
                            "result": { "ok": true, "storageIdentityKey": reported_ik },
                            "id": 1,
                        })
                        .to_string();
                        let msg_nonce = base64::engine::general_purpose::STANDARD.encode([0x55u8; 32]);
                        let payload = serialize_brc104_response(&req_id, 200, &[], rpc_body.as_bytes());
                        let mut sig = server_deriver
                            .create_signature(
                                (2, "auth message signature"),
                                &format!("{msg_nonce} {client_nonce}"),
                                Counterparty::PublicKeyHex(client_ik.clone()),
                                Some(&payload),
                                None,
                            )
                            .unwrap();
                        if tamper_rpc_sig {
                            let last = sig.len() - 1;
                            sig[last] ^= 0xff;
                        }
                        let resp = tiny_http::Response::from_string(rpc_body)
                            .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
                            .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-version"[..], AUTH_VERSION.as_bytes()).unwrap())
                            .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-identity-key"[..], server_ik_for_thread.as_bytes()).unwrap())
                            .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-nonce"[..], msg_nonce.as_bytes()).unwrap())
                            .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-your-nonce"[..], client_nonce.as_bytes()).unwrap())
                            .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-request-id"[..], req_id_b64.as_bytes()).unwrap())
                            .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-signature"[..], encode_hex(&sig).as_bytes()).unwrap());
                        let _ = req.respond(resp);
                    }
                }
            });
            let client_sk = SecretKeyBytes::from_hex(&"92".repeat(32)).unwrap();
            let expected_pin = match pin_mode {
                "none" => None,
                "match" | "wrong-make-available" => Some(server_ik.as_str()),
                "wrong-handshake-pin" => Some(wrong_ik.as_str()),
                _ => None,
            };
            let res = ToolboxStorageClient::connect(client_sk, &format!("http://{addr}/"), expected_pin).await;
            let _ = handle.join();
            res
        };

        assert!(run_case(false, "none").await.is_ok(), "valid unpinned BRC-103/104 server must succeed");
        assert!(run_case(false, "match").await.is_ok(), "valid pinned BRC-103/104 server must succeed");
        let err = run_case(true, "none").await.err().expect("tampered BRC-104 RPC response must fail");
        assert!(err.contains("signature"), "{err}");
        let hs_err = run_case(false, "wrong-handshake-pin").await.err().expect("wrong BRC-103 server identityKey must fail");
        assert!(hs_err.contains("identityKey mismatch"), "{hs_err}");
        let ma_err = run_case(false, "wrong-make-available").await.err().expect("wrong makeAvailable.storageIdentityKey must fail");
        assert!(ma_err.contains("storageIdentityKey mismatch"), "{ma_err}");
    }

    #[test]
    fn dev_key_view_helpers_match_ts_panel_rules() {
        let empty_wallet = DevKeyView {
            n: 1,
            public_key: Some("02112233445566778899aabbccddeeff00112233445566778899aabbccddeeff00".into()),
            created_at: 1_700_000_000_000,
            label: None,
            sign: None,
            certificate: Some(DevKeyCertView {
                serial_number: "abc".into(),
                certifier: "02ff".into(),
                active: true,
            }),
            wallet: Some(DevKeyWalletView {
                status: DevWalletStatus::Ready {
                    summary: DevWalletSummary::default(),
                },
                storage_host: "storage.example".into(),
                refreshing: false,
            }),
            legacy_stub: None,
        };
        assert!(dev_key_removable(&empty_wallet));
        assert!(!dev_key_recoverable(&empty_wallet));
        assert!(dev_key_copy_body(&empty_wallet).contains("BRC-52"));
        assert_eq!(
            dev_key_short_pubkey(empty_wallet.public_key.as_deref().unwrap()),
            "02112233…eeff00"
        );

        let mut funded_wallet = empty_wallet.clone();
        funded_wallet.wallet.as_mut().unwrap().status = DevWalletStatus::Ready {
            summary: DevWalletSummary {
                money: 5_000,
                money_outputs: 1,
                items: 0,
                tokens: 0,
            },
        };
        assert!(!dev_key_removable(&funded_wallet));
        assert!(dev_key_recoverable(&funded_wallet));

        let mut settling_recover = empty_wallet.clone();
        settling_recover.wallet.as_mut().unwrap().status = DevWalletStatus::Settling {
            summary: None,
            funding: 1_000,
            recovering: 2_500,
        };
        assert!(!dev_key_removable(&settling_recover));
        assert!(dev_key_recoverable(&settling_recover));
        let note = dev_key_wallet_note(&settling_recover.wallet.as_ref().unwrap().status, "storage.example");
        assert!(note.contains("1000 sats") && note.contains("2500 sats"), "{note}");
    }

    #[test]
    fn ts_and_rust_brc42_and_brc52_vectors_match_byte_for_byte() {
        // Exact vector generated by @bsv/sdk KeyDeriver([2, "handcash server wallet"], "1", "self")
        let root_hex = "11".repeat(32);
        let k1 = derived_dev_key(&root_hex, 1).unwrap();
        assert_eq!(
            k1.to_hex().as_str(),
            "1be18efcc24c11e8964db028d8c7f3ac8dc406a3614e38b042ef87eef5ff6d0e"
        );
        assert_eq!(
            k1.public_key_hex().unwrap().to_ascii_lowercase(),
            "0282e7bf316cc4f0028527faf7165d657e8c3e95a76c6bb0808567a2ed4a559c39"
        );

        // Exact BRC-52 certificate issued by @bsv/sdk MasterCertificate.issueCertificateForSubject
        // + createKeyringForVerifier("anyone") for certifier 0x22..22, keyN=7
        let ts_cert_json = r#"{
            "type":"iQbsnU09FWnL8893z15e8LRgbrZwVX1JFXyEFXsdkCI=",
            "serialNumber":"I4AA6aFgQwLDzh7lkiywDAjpmAHohSwC+xb0297xnXA=",
            "subject":"025323f845cf2776060a2805e3cbced69ad89653a5b68a997ca5d645231eb082cd",
            "certifier":"02466d7fcae563e5cb09a0d1870bb580344804617879a14949cf22285f1bae3f27",
            "revocationOutpoint":"0000000000000000000000000000000000000000000000000000000000000000.0",
            "fields":{
                "role":"6vMA5ylEXfFu7z12aaZfX3m/StmGEYFyPrf8oMD2ZJPlQkXh+YoLM95JG2DPVn/1yXBILpagfZg1tRe4NA==",
                "keyN":"Nc1rzlRR+LzfqQRxloIjmpJir3aOMj8oSE9n//gmOaurWZcQoegOZYIiLIszsCKBdw==",
                "issuedAt":"Qs7cNuuyKVNGR3XUTtKVrYNBI5C95/zmonq4EB9vqjYn8Ojhf9zS85MX4Di6MbT0aVWDUpOSHNAKOhlCy3qmvbU3jDqIAvVz"
            },
            "keyring":{
                "role":"R4CQwvw9Uel+MiBBN1l55sBXHMiefI8+Pi1xW8w0LyPm8VU7+/J3wiWPxShow2sZHHMRx1PyH1a3k71Wjk8+I6TkFk7/h2b9ic5lBUtwnzI=",
                "keyN":"EuIs/Qr8FRJ/5WFCcJYdXedCIu8Oc7IlCYsDHA0q8f6LXnxmnBt1OGdiBm1Iokil+gacBapsexc7xLrKvKYK+ktIo2YO+tzrg7TddCNB2tE=",
                "issuedAt":"w/vYKZ4Z6/e+pqn+QlAwYWhdTaraJsHkg6lO/oLnIqYu1KT6+RggRHTFi4owVAvj1MVCZZ2m0TeBIYrIAkZQ9AC1U1OgMXlIJT4X7XdtoeI="
            },
            "signature":"3045022100f166fd82e2c8c0aa2b86a1365ab7d62bee99e519e462a78df116572f04d58c29022012c84eb80dfbbebaf518d274accb3e1690c6805a1e6f64822815e848dfc07246"
        }"#;
        let cert: DevServerCertificate = serde_json::from_str(ts_cert_json).unwrap();
        let plain = verify_dev_server_certificate(&cert).expect("Rust verifies TS BRC-52 certificate");
        assert_eq!(plain.get("role").map(String::as_str), Some("server-wallet"));
        assert_eq!(plain.get("keyN").map(String::as_str), Some("7"));
        assert_eq!(plain.get("issuedAt").map(String::as_str), Some("2026-01-01T00:00:00.000Z"));
    }

    #[test]
    fn dev_key_ledger_backup_restore_round_trip_preserves_keys_certs_revocations_and_pending() {
        let dir_a = temp_dir("roundtrip-a");
        let dir_b = temp_dir("roundtrip-b");
        let svc_a = AppServices::open_in(dir_a.clone(), false).unwrap();
        let (_, mnemonic) = svc_a.create_vault("alice", "supersecret123", "main").unwrap();

        let n1 = generate_dev_key(&svc_a).unwrap();
        let n2 = generate_dev_key(&svc_a).unwrap();
        assert_eq!((n1, n2), (1, 2));
        revoke_dev_key_certificate(&svc_a, n2).unwrap();

        // Record a pending fund on Key 1 and a pending recover on Key 2 + a removal tombstone for Key 3
        let mut ledger_a = read_dev_key_ledger(&svc_a);
        ledger_a.keys[0].wallet.as_mut().unwrap().pending_funds.push(PendingDevFund {
            txid: "aa".repeat(32),
            output_index: 0,
            satoshis: 5_000,
            derivation_prefix: "p1".into(),
            derivation_suffix: "s1".into(),
        });
        ledger_a.keys[1].wallet.as_mut().unwrap().pending_recover = Some(PendingDevRecover {
            txid: "bb".repeat(32),
            atomic_beef_b64: "AQID".into(),
            satoshis: 4_500,
            derivation_prefix: "p2".into(),
            derivation_suffix: "s2".into(),
        });
        ledger_a.next = 4;
        ledger_a.removed.insert("3".into(), 1_700_000_003_000);
        write_dev_key_ledger(&svc_a, &ledger_a).unwrap();

        let env_a1 = export_dev_key_config(&svc_a, n1).unwrap();
        let env_a2 = export_dev_key_config(&svc_a, n2).unwrap();
        let exported_json = serde_json::to_string(&read_dev_key_ledger(&svc_a)).unwrap();

        // Restore the exact same seed on a completely clean Device B and import the replicated ledger
        let svc_b = AppServices::open_in(dir_b.clone(), false).unwrap();
        svc_b
            .restore_vault(
                "alice",
                mnemonic.as_deref().unwrap(),
                "",
                "supersecret123",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let imported: DevKeyLedger = serde_json::from_str(&exported_json).unwrap();
        let merged = merge_dev_key_ledgers(None, Some(&imported), &BTreeMap::new());
        write_dev_key_ledger(&svc_b, &merged).unwrap();

        // Re-derived private keys and env configs match byte-for-byte; Key 2 stays revoked
        assert_eq!(export_dev_key_config(&svc_b, n1).unwrap(), env_a1);
        assert_eq!(export_dev_key_config(&svc_b, n2).unwrap(), env_a2);
        assert!(env_a1.contains("SERVER_CERTIFICATE="));
        assert!(!env_a2.contains("SERVER_CERTIFICATE="));

        // Pending recover & pending fund survive restore so funds remain recoverable
        let restored = read_dev_key_ledger(&svc_b);
        assert_eq!(restored.keys[0].wallet.as_ref().unwrap().pending_funds.len(), 1);
        assert_eq!(
            plan_dev_wallet_recover(restored.keys[1].wallet.as_ref().unwrap(), &DevWalletSummary::default()),
            DevWalletRecoverPlan::Finish {
                pending: ledger_a.keys[1].wallet.as_ref().unwrap().pending_recover.clone().unwrap()
            }
        );
        // Next generated key never reuses removed n=3
        assert_eq!(generate_dev_key(&svc_b).unwrap(), 4);

        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[test]
    fn two_device_dev_key_merge_preserves_monotonic_next_revocations_tombstones_and_settled_ops() {
        let cert1 = issue_dev_server_certificate(
            &SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap(),
            &derived_dev_key(&"11".repeat(32), 1).unwrap().public_key_hex().unwrap(),
            1,
        )
        .unwrap();
        let fund_txid = "cc".repeat(32);
        let rec_txid = "dd".repeat(32);
        let fund_key = format!("{fund_txid}:0");

        // Device A: revoked Key 1 at t=2000, settled fund_txid:0 and rec_txid, removed Key 3
        let dev_a = DevKeyLedger {
            v: 3,
            next: 4,
            keys: vec![DevKeyRecord {
                n: 1,
                material: DevKeyMaterial::Derived,
                wallet: Some(DevKeyWallet {
                    storage_identity_key: Some(default_dev_wallet_storage_identity_key("main").to_string()),
                    storage_url: String::new(),
                    pending_funds: Vec::new(),
                    pending_recover: None,
                }),
                created_at: 1000,
                label: None,
                label_updated_at: None,
                certificate: Some(cert1.clone()),
                revoked_at: Some(2000),
            }],
            removed: BTreeMap::from([("3".into(), 3000)]),
            settled_funds: BTreeMap::from([(fund_key.clone(), 2100)]),
            settled_recovers: BTreeMap::from([(rec_txid.clone(), 2200)]),
        };

        // Device B: stale unrevoked Key 1 still carrying settled pendingFund + pendingRecover,
        // still has removed Key 3, plus newly created Key 2
        let dev_b = DevKeyLedger {
            v: 3,
            next: 4,
            keys: vec![
                DevKeyRecord {
                    n: 1,
                    material: DevKeyMaterial::Derived,
                    wallet: Some(DevKeyWallet {
                        storage_identity_key: None,
                        storage_url: "https://wallet-storage.handcash.io".into(),
                        pending_funds: vec![PendingDevFund {
                            txid: fund_txid.clone(),
                            output_index: 0,
                            satoshis: 1_000,
                            derivation_prefix: "p".into(),
                            derivation_suffix: "s".into(),
                        }],
                        pending_recover: Some(PendingDevRecover {
                            txid: rec_txid.clone(),
                            atomic_beef_b64: "AQID".into(),
                            satoshis: 900,
                            derivation_prefix: "p".into(),
                            derivation_suffix: "s".into(),
                        }),
                    }),
                    created_at: 1000,
                    label: None,
                    label_updated_at: None,
                    certificate: Some(cert1),
                    revoked_at: None,
                },
                DevKeyRecord {
                    n: 2,
                    material: DevKeyMaterial::Derived,
                    wallet: Some(DevKeyWallet {
                        storage_identity_key: None,
                        storage_url: "https://storage.babbage.systems".into(),
                        pending_funds: Vec::new(),
                        pending_recover: None,
                    }),
                    created_at: 1500,
                    label: None,
                    label_updated_at: None,
                    certificate: None,
                    revoked_at: None,
                },
                DevKeyRecord {
                    n: 3,
                    material: DevKeyMaterial::Derived,
                    wallet: None,
                    created_at: 1800,
                    label: None,
                    label_updated_at: None,
                    certificate: None,
                    revoked_at: None,
                },
            ],
            removed: BTreeMap::new(),
            settled_funds: BTreeMap::new(),
            settled_recovers: BTreeMap::new(),
        };

        let ext = BTreeMap::new();
        let ab = merge_dev_key_ledgers(Some(&dev_a), Some(&dev_b), &ext);
        let ba = merge_dev_key_ledgers(Some(&dev_b), Some(&dev_a), &ext);
        assert_eq!(ab, ba, "merge must be strictly commutative");
        assert_eq!(ab.next, 4);
        assert_eq!(ab.keys.iter().map(|k| k.n).collect::<Vec<_>>(), vec![1, 2]);
        // Key 1 revocation is irreversible, settled ops stay cleared, and legacy HandCash URL heals to identity
        assert_eq!(ab.keys[0].revoked_at, Some(2000));
        assert_eq!(
            ab.keys[0].wallet.as_ref().unwrap().storage_identity_key.as_deref(),
            Some(default_dev_wallet_storage_identity_key("main"))
        );
        assert!(ab.keys[0].wallet.as_ref().unwrap().storage_url.is_empty());
        assert!(ab.keys[0].wallet.as_ref().unwrap().pending_funds.is_empty());
        assert!(ab.keys[0].wallet.as_ref().unwrap().pending_recover.is_none());
        // Key 2 preserves its explicit storageUrl
        assert_eq!(ab.keys[1].wallet.as_ref().unwrap().storage_identity_key, None);
        assert_eq!(ab.keys[1].wallet.as_ref().unwrap().storage_url, "https://storage.babbage.systems");
        // Key 3 tombstone is preserved
        assert_eq!(ab.removed.get("3"), Some(&3000));
    }

    #[test]
    fn remove_dev_key_refuses_active_bap_signing_and_pending_payments() {
        let dir = temp_dir("remove-guards");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc.create_vault("alice", "supersecret123", "main").unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();

        // 1. Key with pending fund cannot be removed
        let n1 = generate_dev_key(&svc).unwrap();
        update_wallet(&svc, n1, |w| {
            w.pending_funds.push(PendingDevFund {
                txid: "ee".repeat(32),
                output_index: 0,
                satoshis: 500,
                derivation_prefix: "p".into(),
                derivation_suffix: "s".into(),
            });
        })
        .unwrap();
        let err_pending = rt.block_on(remove_dev_key_async(&svc, n1)).unwrap_err();
        assert!(err_pending.contains("pending payment"), "{err_pending}");

        // 2. Legacy BAP sign key without verified retirement/revocation is refused (fail closed)
        let mut ledger = read_dev_key_ledger(&svc);
        ledger.keys.push(DevKeyRecord {
            n: 2,
            material: DevKeyMaterial::Bap {
                bap_id: "1BapExampleId111111111111111111111".into(),
                seq: 1,
            },
            wallet: None,
            created_at: 1000,
            label: None,
            label_updated_at: None,
            certificate: None,
            revoked_at: None,
        });
        ledger.next = 3;
        write_dev_key_ledger(&svc, &ledger).unwrap();
        let err_bap = rt.block_on(remove_dev_key_async(&svc, 2)).unwrap_err();
        assert!(err_bap.contains("still signs"), "{err_bap}");

        // 3. Derived key without wallet can be removed and writes a removal tombstone
        let mut ledger2 = read_dev_key_ledger(&svc);
        ledger2.keys.push(DevKeyRecord {
            n: 3,
            material: DevKeyMaterial::Derived,
            wallet: None,
            created_at: 1200,
            label: None,
            label_updated_at: None,
            certificate: None,
            revoked_at: None,
        });
        ledger2.next = 4;
        write_dev_key_ledger(&svc, &ledger2).unwrap();
        rt.block_on(remove_dev_key_async(&svc, 3)).unwrap();
        let after = read_dev_key_ledger(&svc);
        assert!(!after.keys.iter().any(|k| k.n == 3));
        assert!(after.removed.contains_key("3"));
        assert_eq!(after.next, 4);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rename_dev_key_persists_trims_and_clears_and_merges_lww() {
        let dir = temp_dir("rename-persist");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc.create_vault("alice", "supersecret123", "main").unwrap();
        let n = generate_dev_key(&svc).unwrap();

        assert_eq!(rename_dev_key(&svc, n, "  Checkout API  ").unwrap().as_deref(), Some("Checkout API"));
        let listed = list_dev_keys(&svc);
        assert_eq!(listed[0].label.as_deref(), Some("Checkout API"));
        assert_eq!(dev_key_title(&listed[0]), "Checkout API");
        assert_eq!(dev_wallet_display_label(&listed[0]), "Checkout API");

        // Clearing via whitespace resets back to Key N
        assert_eq!(rename_dev_key(&svc, n, "   ").unwrap(), None);
        let cleared = list_dev_keys(&svc);
        assert_eq!(cleared[0].label, None);
        assert_eq!(dev_key_title(&cleared[0]), format!("Key {n}"));

        // LWW merge: newer cleared label beats older non-empty label symmetrically
        let older = DevKeyLedger {
            v: 3,
            next: 2,
            keys: vec![DevKeyRecord {
                n: 1,
                material: DevKeyMaterial::Derived,
                wallet: None,
                created_at: 100,
                label: Some("Old".into()),
                label_updated_at: Some(1000),
                certificate: None,
                revoked_at: None,
            }],
            removed: BTreeMap::new(),
            settled_funds: BTreeMap::new(),
            settled_recovers: BTreeMap::new(),
        };
        let newer_clear = DevKeyLedger {
            v: 3,
            next: 2,
            keys: vec![DevKeyRecord {
                n: 1,
                material: DevKeyMaterial::Derived,
                wallet: None,
                created_at: 100,
                label: None,
                label_updated_at: Some(2000),
                certificate: None,
                revoked_at: None,
            }],
            removed: BTreeMap::new(),
            settled_funds: BTreeMap::new(),
            settled_recovers: BTreeMap::new(),
        };
        let ext = BTreeMap::new();
        let ab = merge_dev_key_ledgers(Some(&older), Some(&newer_clear), &ext);
        let ba = merge_dev_key_ledgers(Some(&newer_clear), Some(&older), &ext);
        assert_eq!(ab, ba);
        assert_eq!(ab.keys[0].label, None);
        assert_eq!(ab.keys[0].label_updated_at, Some(2000));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sort_dev_keys_orders_by_balance_descending() {
        let make_view = |n: u32, status: Option<DevWalletStatus>, legacy: bool| DevKeyView {
            n,
            public_key: None,
            created_at: 0,
            label: None,
            sign: None,
            certificate: None,
            wallet: status.map(|s| DevKeyWalletView {
                status: s,
                storage_host: "h".into(),
                refreshing: false,
            }),
            legacy_stub: legacy.then(|| LegacyRustDevKeyRecord {
                id: format!("s{n}"),
                public_key: String::new(),
                created_at: 0,
                label: "Legacy".into(),
            }),
        };
        let mut keys = vec![
            make_view(1, Some(DevWalletStatus::Ready { summary: DevWalletSummary { money: 250, ..Default::default() } }), false),
            make_view(0, None, true),
            make_view(2, Some(DevWalletStatus::Ready { summary: DevWalletSummary { money: 5000, ..Default::default() } }), false),
            make_view(3, Some(DevWalletStatus::Settling { summary: None, funding: 1200, recovering: 0 }), false),
            make_view(4, Some(DevWalletStatus::Ready { summary: DevWalletSummary::default() }), false),
        ];
        sort_dev_keys_by_balance(&mut keys);
        let order: Vec<(u32, bool)> = keys.iter().map(|k| (k.n, k.legacy_stub.is_some())).collect();
        assert_eq!(order, vec![(2, false), (3, false), (1, false), (4, false), (0, true)]);
    }

    #[test]
    fn find_output_index_by_script_locates_shuffled_output() {
        use handcash_bitcoin::tx::TxOutput;
        let target_script = vec![0x76, 0xa9, 0x14, 0xaa, 0xbb, 0x88, 0xac];
        let other_script = vec![0x76, 0xa9, 0x14, 0x11, 0x22, 0x88, 0xac];
        let tx = Transaction {
            version: 1,
            inputs: Vec::new(),
            outputs: vec![
                TxOutput {
                    satoshis: 2_000_000,
                    locking_script: other_script.clone(),
                },
                TxOutput {
                    satoshis: 100_000,
                    locking_script: other_script.clone(),
                },
                TxOutput {
                    satoshis: 500_000,
                    locking_script: other_script.clone(),
                },
                TxOutput {
                    satoshis: 10_000_000,
                    locking_script: target_script.clone(),
                },
            ],
            lock_time: 0,
        };
        let txid = tx.txid_hex().unwrap();
        let mut beef = Beef::default();
        beef.merge_raw_tx(&tx.to_bytes().unwrap()).unwrap();
        let atomic = beef.to_atomic_bytes(&txid).unwrap();
        assert_eq!(
            find_output_index_by_script(&atomic, &txid, &target_script),
            Some(3)
        );
        assert_eq!(
            find_output_index_by_script(&atomic, &txid, &[0x6a, 0x01, 0xff]),
            None
        );
    }

    #[test]
    fn export_matches_brc_cloud_contract_and_rejects_corrupt_cert_or_injection() {
        let dir = temp_dir("export-contract");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc.create_vault("alice", "supersecret123", "main").unwrap();
        let n = generate_dev_key(&svc).unwrap();

        let raw_sk = export_dev_key_private_key(&svc, n).unwrap();
        assert_eq!(raw_sk.len(), 64);
        assert!(raw_sk.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        let parsed_sk = SecretKeyBytes::from_hex(&raw_sk).unwrap();
        let expected_pub = parsed_sk.public_key_hex().unwrap().to_ascii_lowercase();

        let env = export_dev_key_config(&svc, n).unwrap();
        assert!(env.ends_with('\n'));
        let mut map = BTreeMap::new();
        for line in env.lines() {
            let (k, v) = line.split_once('=').expect("valid KEY=value line");
            assert!(!k.is_empty());
            map.insert(k.to_string(), v.to_string());
        }
        assert_eq!(map.get("SERVER_PRIVATE_KEY").map(String::as_str), Some(raw_sk.as_str()));
        assert_eq!(map.get("BSV_NETWORK").map(String::as_str), Some("main"));
        let cert_json: Value =
            serde_json::from_str(map.get("SERVER_CERTIFICATE").expect("cert emitted")).unwrap();
        for field in [
            "type",
            "serialNumber",
            "subject",
            "certifier",
            "revocationOutpoint",
            "fields",
            "keyring",
            "signature",
        ] {
            assert!(cert_json.get(field).is_some(), "missing cert field {field}");
        }
        assert_eq!(cert_json["subject"].as_str(), Some(expected_pub.as_str()));

        // Subject mismatch must fail closed instead of exporting a broken SERVER_CERTIFICATE.
        let mut ledger = read_dev_key_ledger(&svc);
        let orig_cert = ledger.keys[0].certificate.clone().unwrap();
        ledger.keys[0].certificate.as_mut().unwrap().subject =
            SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap().public_key_hex().unwrap();
        write_dev_key_ledger(&svc, &ledger).unwrap();
        let err = export_dev_key_config(&svc, n).unwrap_err();
        assert!(err.contains("subject"), "{err}");

        // Missing signature must fail closed.
        ledger.keys[0].certificate = Some(orig_cert.clone());
        ledger.keys[0].certificate.as_mut().unwrap().signature = "   ".into();
        write_dev_key_ledger(&svc, &ledger).unwrap();
        let err_sig = export_dev_key_config(&svc, n).unwrap_err();
        assert!(err_sig.contains("missing required"), "{err_sig}");

        // Newline injection in custom storageUrl must fail closed.
        ledger.keys[0].certificate = Some(orig_cert);
        ledger.keys[0].wallet.as_mut().unwrap().storage_identity_key = None;
        ledger.keys[0].wallet.as_mut().unwrap().storage_url =
            "https://storage.example\nSERVER_PRIVATE_KEY=deadbeef".into();
        write_dev_key_ledger(&svc, &ledger).unwrap();
        let err_inj = export_dev_key_config(&svc, n).unwrap_err();
        assert!(err_inj.contains("control characters"), "{err_inj}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn next_available_dev_key_n_skips_stale_next_and_tombstones() {
        let dir = temp_dir("monotonic-n");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc.create_vault("alice", "supersecret123", "main").unwrap();

        let mut ledger = DevKeyLedger {
            v: 3,
            next: 1, // deliberately stale
            keys: vec![DevKeyRecord {
                n: 3,
                material: DevKeyMaterial::Derived,
                wallet: None,
                created_at: 1000,
                label: None,
                label_updated_at: None,
                certificate: None,
                revoked_at: None,
            }],
            removed: BTreeMap::from([("5".into(), 2000)]),
            settled_funds: BTreeMap::new(),
            settled_recovers: BTreeMap::new(),
        };
        write_dev_key_ledger(&svc, &ledger).unwrap();
        assert_eq!(generate_dev_key(&svc).unwrap(), 6);
        ledger = read_dev_key_ledger(&svc);
        assert_eq!(ledger.next, 7);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn split_url_parts_allows_https_and_loopback_only() {
        assert!(split_url_parts("https://handcash-wallet-storage.bcryderman.workers.dev").is_ok());
        assert!(split_url_parts("http://127.0.0.1:8080/rpc").is_ok());
        assert!(split_url_parts("http://localhost:3000/").is_ok());
        assert!(split_url_parts("http://[::1]:9000/").is_ok());
        assert!(split_url_parts("http://storage.example.com/").is_err());
        assert!(split_url_parts("ftp://storage.example.com/").is_err());
        assert!(split_url_parts("https://storage.example.com\nX=1").is_err());
        assert!(split_url_parts("https:///missing-host").is_err());
        let (origin, path, _) = split_url_parts("https://handcash.io/services/v1/wallet-storage").unwrap();
        assert_eq!(auth_url_for_endpoint(&origin, &path), "https://handcash.io/services/v1/wallet-storage/.well-known/auth");
        assert_eq!(signed_pathname_for_endpoint(&path), "/");
        let (_, proxied_slash_path, _) = split_url_parts("https://handcash.io/services/v1/wallet-storage/").unwrap();
        assert_eq!(signed_pathname_for_endpoint(&proxied_slash_path), "/");
        let (_, direct_v1_path, _) = split_url_parts("https://example.com/v1/wallet-storage").unwrap();
        assert_eq!(signed_pathname_for_endpoint(&direct_v1_path), "/");
        let (origin_slash, path_slash, _) = split_url_parts("https://handcash.io/services/wallet-storage/").unwrap();
        assert_eq!(auth_url_for_endpoint(&origin_slash, &path_slash), "https://handcash.io/services/wallet-storage/.well-known/auth");
        let (_, custom_rpc_path, _) = split_url_parts("http://127.0.0.1:8080/rpc").unwrap();
        assert_eq!(signed_pathname_for_endpoint(&custom_rpc_path), "/rpc");
        let (root_origin, root_path, _) = split_url_parts("https://handcash-wallet-storage.bcryderman.workers.dev").unwrap();
        assert_eq!(auth_url_for_endpoint(&root_origin, &root_path), "https://handcash-wallet-storage.bcryderman.workers.dev/.well-known/auth");
        assert_eq!(signed_pathname_for_endpoint(&root_path), "/");
    }

    #[tokio::test]
    async fn proxied_wallet_storage_signs_upstream_root_pathname_for_brc104() {
        let server_sk = SecretKeyBytes::from_hex(&"95".repeat(32)).unwrap();
        let server_ik = server_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let server_ik_thread = server_ik.clone();
        let handle = std::thread::spawn(move || {
            let server_deriver = KeyDeriver::new(server_sk);
            let mut client_nonce = String::new();
            let mut client_ik = String::new();
            let server_nonce_bytes = [0x44u8; 32];
            let server_nonce = base64::engine::general_purpose::STANDARD.encode(server_nonce_bytes);
            // 1: handshake, 2: makeAvailable, 3: findOrInsertUser
            for _ in 0..3 {
                let Ok(Some(mut req)) = server.recv_timeout(std::time::Duration::from_secs(5)) else { break; };
                let url_path = req.url().to_string();
                let mut body = Vec::new();
                let _ = req.as_reader().read_to_end(&mut body);
                if url_path == "/services/v1/wallet-storage/.well-known/auth" {
                    let val: Value = serde_json::from_slice(&body).unwrap();
                    client_nonce = val["initialNonce"].as_str().unwrap().to_string();
                    client_ik = val["identityKey"].as_str().unwrap().to_string();
                    let c_bytes = base64::engine::general_purpose::STANDARD
                        .decode(&client_nonce)
                        .unwrap();
                    let mut preimage = Vec::new();
                    preimage.extend_from_slice(&c_bytes);
                    preimage.extend_from_slice(&server_nonce_bytes);
                    let sig = server_deriver
                        .create_signature(
                            (2, "auth message signature"),
                            &format!("{client_nonce} {server_nonce}"),
                            Counterparty::PublicKeyHex(client_ik.clone()),
                            Some(&preimage),
                            None,
                        )
                        .unwrap();
                    let reply = json!({
                        "version": AUTH_VERSION,
                        "messageType": "initialResponse",
                        "identityKey": server_ik_thread,
                        "initialNonce": server_nonce,
                        "yourNonce": client_nonce,
                        "signature": sig.iter().map(|&b| b as u64).collect::<Vec<_>>(),
                    })
                    .to_string();
                    let resp = tiny_http::Response::from_string(reply).with_header(
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                            .unwrap(),
                    );
                    let _ = req.respond(resp);
                } else {
                    assert_eq!(url_path, "/services/v1/wallet-storage");
                    let hdr = |name: &'static str| -> String {
                        req.headers()
                            .iter()
                            .find(|h| h.field.equiv(name))
                            .unwrap()
                            .value
                            .as_str()
                            .to_string()
                    };
                    let req_nonce = hdr("x-bsv-auth-nonce");
                    let your_nonce = hdr("x-bsv-auth-your-nonce");
                    let req_id_b64 = hdr("x-bsv-auth-request-id");
                    let sig_hex = hdr("x-bsv-auth-signature");
                    assert_eq!(your_nonce, server_nonce);
                    let req_id: [u8; 32] = base64::engine::general_purpose::STANDARD
                        .decode(&req_id_b64)
                        .unwrap()
                        .try_into()
                        .unwrap();
                    let sig_der = decode_hex(&sig_hex).unwrap();
                    // Upstream handcash-wallet-storage verifies against stripped root pathname "/".
                    let expected_payload = serialize_brc104_request(
                        &req_id,
                        "POST",
                        "/",
                        "",
                        &[("content-type", "application/json")],
                        &body,
                    );
                    let verified = server_deriver
                        .verify_signature(
                            (2, "auth message signature"),
                            &format!("{req_nonce} {server_nonce}"),
                            Counterparty::PublicKeyHex(client_ik.clone()),
                            false,
                            Some(&expected_payload),
                            None,
                            &sig_der,
                        )
                        .unwrap();
                    if !verified {
                        let err_resp = tiny_http::Response::from_string(
                            r#"{"status":"error","code":"ERR_AUTH_FAILED","description":"Authentication failed."}"#
                        )
                        .with_status_code(401);
                        let _ = req.respond(err_resp);
                        continue;
                    }
                    let rpc_body = json!({
                        "jsonrpc": "2.0",
                        "result": { "ok": true, "storageIdentityKey": server_ik_thread },
                        "id": 1,
                    })
                    .to_string();
                    let msg_nonce = base64::engine::general_purpose::STANDARD.encode([0x55u8; 32]);
                    let payload = serialize_brc104_response(&req_id, 200, &[], rpc_body.as_bytes());
                    let sig = server_deriver
                        .create_signature(
                            (2, "auth message signature"),
                            &format!("{msg_nonce} {client_nonce}"),
                            Counterparty::PublicKeyHex(client_ik.clone()),
                            Some(&payload),
                            None,
                        )
                        .unwrap();
                    let resp = tiny_http::Response::from_string(rpc_body)
                        .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
                        .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-version"[..], AUTH_VERSION.as_bytes()).unwrap())
                        .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-identity-key"[..], server_ik_thread.as_bytes()).unwrap())
                        .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-nonce"[..], msg_nonce.as_bytes()).unwrap())
                        .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-your-nonce"[..], client_nonce.as_bytes()).unwrap())
                        .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-request-id"[..], req_id_b64.as_bytes()).unwrap())
                        .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-signature"[..], encode_hex(&sig).as_bytes()).unwrap());
                    let _ = req.respond(resp);
                }
            }
        });
        let client_sk = SecretKeyBytes::from_hex(&"96".repeat(32)).unwrap();
        let res = ToolboxStorageClient::connect(
            client_sk,
            &format!("http://{addr}/services/v1/wallet-storage"),
            Some(&server_ik),
        )
        .await;
        let _ = handle.join();
        if let Err(err) = res {
            panic!("proxied /services/v1/wallet-storage must authenticate against upstream root pathname: {err}");
        }
    }

    #[test]
    fn list_outputs_rpc_params_includes_required_valid_args_defaults() {
        let params = list_outputs_rpc_params(
            json!({ "identityKey": "02" }),
            "default",
            PAGE_SIZE,
            0,
            false,
        );
        let args = params.get(1).and_then(Value::as_object).unwrap();
        assert_eq!(args.get("basket"), Some(&json!("default")));
        assert_eq!(args.get("tags"), Some(&json!([])));
        assert_eq!(args.get("tagQueryMode"), Some(&json!("any")));
        assert_eq!(args.get("seekPermission"), Some(&json!(true)));
        assert_eq!(args.get("includeTags"), Some(&json!(false)));
        assert_eq!(args.get("limit"), Some(&json!(PAGE_SIZE)));
        assert_eq!(args.get("offset"), Some(&json!(0)));
    }

    #[test]
    fn multi_account_does_not_leak_unscoped_legacy_ledger_or_stubs() {
        let dir = temp_dir("acct-isolation");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc.create_vault("alice", "supersecret123", "main").unwrap();

        // Seed unscoped legacy keys (belonging to account 0 migration only).
        let unscoped_ledger = json!({
            "v": 3,
            "next": 2,
            "keys": [{
                "n": 1,
                "material": {"kind": "derived"},
                "wallet": null,
                "createdAt": 1000
            }]
        })
        .to_string();
        svc.durable.set(DEV_KEYS_LEDGER_KEY, &unscoped_ledger, false);
        let unscoped_stub = json!([{
            "id": "dk-legacy",
            "publicKey": "02".to_string() + &"aa".repeat(32),
            "createdAt": 1000,
            "label": "Legacy A0"
        }])
        .to_string();
        svc.durable.set(LEGACY_RUST_DEV_KEYS_KEY, &unscoped_stub, false);

        // Account 0 sees both legacy records.
        assert_eq!(read_dev_key_ledger(&svc).keys.len(), 1);
        assert_eq!(read_legacy_stub_dev_keys(&svc).len(), 1);

        // Switch active session summary to account_index = 1.
        {
            let mut guard = svc.session.lock().unwrap();
            let active = guard.as_mut().unwrap();
            active.summary.account_index = 1;
            active.summary.identity_key = SecretKeyBytes::from_hex(&"77".repeat(32))
                .unwrap()
                .public_key_hex()
                .unwrap();
        }
        assert!(read_dev_key_ledger(&svc).keys.is_empty());
        assert!(read_legacy_stub_dev_keys(&svc).is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn recover_dev_wallet_finishes_pending_recover_offline_with_shuffled_output() {
        use handcash_bitcoin::tx::TxOutput;
        let dir = temp_dir("recover-offline-shuffled");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("alice", "supersecret123", "main").unwrap();
        let n = generate_dev_key(&svc).unwrap();
        let rec = require_record(&svc, n).unwrap();
        let server_sk = private_key_for_record(&svc, &rec).unwrap().unwrap();
        let server_pub = server_sk.public_key_hex().unwrap();

        let prefix = base64::engine::general_purpose::STANDARD.encode([0x11u8; 16]);
        let suffix = base64::engine::general_purpose::STANDARD.encode([0x22u8; 16]);
        let key_id = format!("{prefix} {suffix}");
        let rec_pub = KeyDeriver::new(server_sk)
            .derive_public_key(
                BRC29_PROTOCOL,
                &key_id,
                Counterparty::PublicKeyHex(summary.identity_key.clone()),
                false,
            )
            .unwrap();
        let rec_script = p2pkh_locking_script_from_pubkey(&rec_pub);
        let decoy_script = vec![0x76, 0xa9, 0x14, 0x00, 0x11, 0x22, 0x88, 0xac];
        let tx = Transaction {
            version: 1,
            inputs: Vec::new(),
            outputs: vec![
                TxOutput { satoshis: 1_000, locking_script: decoy_script },
                TxOutput { satoshis: 4_500, locking_script: rec_script },
            ],
            lock_time: 0,
        };
        let txid = tx.txid_hex().unwrap();
        let mut beef = Beef::default();
        beef.merge_raw_tx(&tx.to_bytes().unwrap()).unwrap();
        let atomic = beef.to_atomic_bytes(&txid).unwrap();

        // Point storage at an unreachable closed local port to prove offline finish works.
        let mut ledger = read_dev_key_ledger(&svc);
        let w = ledger.keys[0].wallet.as_mut().unwrap();
        w.storage_identity_key = None;
        w.storage_url = "http://127.0.0.1:1".into();
        w.pending_recover = Some(PendingDevRecover {
            txid: txid.clone(),
            atomic_beef_b64: base64::engine::general_purpose::STANDARD.encode(&atomic),
            satoshis: 4_500,
            derivation_prefix: prefix,
            derivation_suffix: suffix,
        });
        write_dev_key_ledger(&svc, &ledger).unwrap();

        let (done_txid, done_sats) = recover_dev_wallet_async(&svc, n).await.unwrap();
        assert_eq!(done_txid, txid);
        assert_eq!(done_sats, 4_500);
        let after = read_dev_key_ledger(&svc);
        assert!(after.keys[0].wallet.as_ref().unwrap().pending_recover.is_none());
        assert!(after.settled_recovers.contains_key(&txid));
        let _ = server_pub;

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn create_action_rpc_params_includes_required_valid_args_fields() {
        let params = create_action_rpc_params(
            json!({ "identityKey": "02" }),
            "76a914000000000000000000000000000000000000000088ac",
            4_500,
            "{}",
        );
        let args = params.get(1).and_then(Value::as_object).unwrap();
        assert_eq!(args.get("isNewTx"), Some(&json!(true)));
        assert_eq!(args.get("isSignAction"), Some(&json!(false)));
        assert_eq!(args.get("isSendWith"), Some(&json!(false)));
        assert_eq!(args.get("isDelayed"), Some(&json!(false)));
        assert_eq!(args.get("isNoSend"), Some(&json!(false)));
        assert_eq!(args.get("isRemixChange"), Some(&json!(false)));
        assert_eq!(args.get("includeAllSourceTransactions"), Some(&json!(false)));
        assert_eq!(args.get("isTestWerrReviewActions"), Some(&json!(false)));
        assert_eq!(args.get("lockTime"), Some(&json!(0)));
        assert_eq!(args.get("version"), Some(&json!(1)));
        let opts = args.get("options").and_then(Value::as_object).unwrap();
        assert_eq!(opts.get("signAndProcess"), Some(&json!(true)));
        assert_eq!(opts.get("acceptDelayedBroadcast"), Some(&json!(false)));
        assert_eq!(opts.get("returnTXIDOnly"), Some(&json!(false)));
        assert_eq!(opts.get("noSend"), Some(&json!(false)));
        assert_eq!(opts.get("randomizeOutputs"), Some(&json!(false)));
        assert_eq!(opts.get("knownTxids"), Some(&json!([])));
        assert_eq!(opts.get("noSendChange"), Some(&json!([])));
        assert_eq!(opts.get("sendWith"), Some(&json!([])));
        // Prefixed RPC errors still feed fee_shortfall and dev_key_wallet_note
        assert_eq!(
            fee_shortfall("Storage RPC createAction: 42 more satoshis are needed"),
            Some(42)
        );
        let note = dev_key_wallet_note(
            &DevWalletStatus::Unreachable {
                summary: None,
                error: "Storage RPC createAction: An internal error has occurred.".into(),
            },
            "storage.example",
        );
        assert!(note.starts_with("storage.example error:"), "{note}");

        let auth_note = dev_key_wallet_note(
            &DevWalletStatus::Unreachable {
                summary: None,
                error: r#"Storage RPC makeAvailable HTTP 401: {"status":"error","code":"ERR_AUTH_FAILED","description":"Authentication failed."}"#
                    .into(),
            },
            "handcash.io",
        );
        assert!(
            auth_note.starts_with("Authentication failed on handcash.io:"),
            "{auth_note}"
        );
        assert!(!auth_note.contains("Can’t reach"), "{auth_note}");

        let handshake_401 = dev_key_wallet_note(
            &DevWalletStatus::Unreachable {
                summary: None,
                error: "Storage auth handshake returned HTTP 401".into(),
            },
            "handcash.io",
        );
        assert!(
            handshake_401.starts_with("Authentication failed on handcash.io:"),
            "{handshake_401}"
        );

        let net_note = dev_key_wallet_note(
            &DevWalletStatus::Unreachable {
                summary: None,
                error: "Storage auth handshake failed: connection timed out".into(),
            },
            "handcash.io",
        );
        assert!(net_note.starts_with("Can’t reach handcash.io:"), "{net_note}");
    }

    #[test]
    fn internalize_action_rpc_params_and_result_validation() {
        let params = internalize_action_rpc_params(
            json!({ "identityKey": "02" }),
            vec![1, 2, 3],
            1,
            "prefix",
            "suffix",
            "03",
        );
        let args = params.get(1).and_then(Value::as_object).unwrap();
        assert_eq!(args.get("labels"), Some(&json!([])));
        assert_eq!(args.get("seekPermission"), Some(&json!(true)));
        assert_eq!(args["outputs"][0]["outputIndex"], json!(1));
        assert_eq!(args["outputs"][0]["protocol"], json!("wallet payment"));

        assert!(check_internalize_action_result(&json!({
            "accepted": true,
            "isMerge": false,
            "txid": "aa".repeat(32),
            "satoshis": 1000
        }))
        .is_ok());
        assert!(check_internalize_action_result(&json!({
            "accepted": true,
            "isMerge": false,
            "notDelayedResults": [{ "txid": "aa".repeat(32), "status": "success" }],
            "sendWithResults": [{ "txid": "aa".repeat(32), "status": "unproven" }]
        }))
        .is_ok());
        assert!(check_internalize_action_result(&json!({
            "accepted": false
        }))
        .is_err());
        let err = check_internalize_action_result(&json!({
            "accepted": true,
            "isMerge": false,
            "notDelayedResults": [{ "txid": "aa".repeat(32), "status": "doubleSpend" }],
            "sendWithResults": [{ "txid": "aa".repeat(32), "status": "failed" }]
        }))
        .unwrap_err();
        assert!(err.contains("doubleSpend"), "{err}");
        assert!(check_internalize_action_result(&json!({
            "accepted": true,
            "isMerge": false,
            "notDelayedResults": [{ "txid": "bb".repeat(32), "status": "serviceError" }]
        }))
        .is_err());
        assert!(check_process_action_result(&json!({
            "notDelayedResults": [{ "txid": "aa".repeat(32), "status": "success" }]
        }))
        .is_ok());
        assert!(check_process_action_result(&json!({
            "notDelayedResults": [{ "txid": "aa".repeat(32), "status": "doubleSpend" }]
        }))
        .is_err());
    }

    #[tokio::test]
    async fn recover_rpc_sends_is_new_tx_and_handles_storage_change_output() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let server_sk = SecretKeyBytes::from_hex(&"a1".repeat(32)).unwrap();
        let server_ik = server_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server_deriver = KeyDeriver::new(server_sk);
        let client_sk = SecretKeyBytes::from_hex(&"a2".repeat(32)).unwrap();
        let client_deriver = KeyDeriver::new(client_sk.clone());
        let client_ik = client_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let recipient_ik = SecretKeyBytes::from_hex(&"a3".repeat(32))
            .unwrap()
            .public_key_hex()
            .unwrap()
            .to_ascii_lowercase();

        let in_prefix = base64::engine::general_purpose::STANDARD.encode([0x11u8; 16]);
        let in_suffix = base64::engine::general_purpose::STANDARD.encode([0x22u8; 16]);
        let in_pub = client_deriver
            .derive_public_key(
                BRC29_PROTOCOL,
                &format!("{in_prefix} {in_suffix}"),
                Counterparty::PublicKeyHex(recipient_ik.clone()),
                true,
            )
            .unwrap();
        let in_script_hex = encode_hex(&p2pkh_locking_script_from_pubkey(&in_pub));
        let chg_prefix = base64::engine::general_purpose::STANDARD.encode([0x33u8; 16]);
        let chg_suffix = base64::engine::general_purpose::STANDARD.encode([0x44u8; 16]);
        let expected_chg_script = p2pkh_locking_script_from_pubkey(
            &client_deriver
                .derive_public_key(
                    BRC29_PROTOCOL,
                    &format!("{chg_prefix} {chg_suffix}"),
                    Counterparty::SelfParty,
                    true,
                )
                .unwrap(),
        );

        let server_ik_thread = server_ik.clone();
        let recipient_ik_thread = recipient_ik.clone();
        let expected_chg_hex = encode_hex(&expected_chg_script);
        let handle = std::thread::spawn(move || {
            let server_nonce_bytes = [0x61u8; 32];
            let server_nonce =
                base64::engine::general_purpose::STANDARD.encode(server_nonce_bytes);
            let mut client_nonce = String::new();
            let mut saw_create_is_new_tx = false;
            let mut saw_change_script = false;
            for _ in 0..5 {
                let Ok(mut req) = server.recv() else { break };
                let path = req.url().to_string();
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                if path == "/.well-known/auth" {
                    let parsed: Value = serde_json::from_str(&body).unwrap();
                    client_nonce = parsed["initialNonce"].as_str().unwrap().to_string();
                    let c_bytes = base64::engine::general_purpose::STANDARD
                        .decode(&client_nonce)
                        .unwrap();
                    let mut preimage = Vec::new();
                    preimage.extend_from_slice(&c_bytes);
                    preimage.extend_from_slice(&server_nonce_bytes);
                    let sig = server_deriver
                        .create_signature(
                            (2, "auth message signature"),
                            &format!("{client_nonce} {server_nonce}"),
                            Counterparty::PublicKeyHex(client_ik.clone()),
                            Some(&preimage),
                            None,
                        )
                        .unwrap();
                    let reply = json!({
                        "version": AUTH_VERSION,
                        "messageType": "initialResponse",
                        "identityKey": server_ik_thread,
                        "initialNonce": server_nonce,
                        "yourNonce": client_nonce,
                        "signature": sig.iter().map(|&b| b as u64).collect::<Vec<_>>(),
                    })
                    .to_string();
                    let _ = req.respond(
                        tiny_http::Response::from_string(reply).with_header(
                            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                                .unwrap(),
                        ),
                    );
                    continue;
                }
                let parsed: Value = serde_json::from_str(&body).unwrap();
                let method = parsed["method"].as_str().unwrap();
                let req_id_b64 = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("x-bsv-auth-request-id"))
                    .unwrap()
                    .value
                    .as_str()
                    .to_string();
                let req_id: [u8; 32] = base64::engine::general_purpose::STANDARD
                    .decode(&req_id_b64)
                    .unwrap()
                    .try_into()
                    .unwrap();
                let result = match method {
                    "makeAvailable" => json!({ "storageIdentityKey": server_ik_thread }),
                    "findOrInsertUser" => json!({ "user": {}, "isNew": false }),
                    "createAction" => {
                        let vargs = &parsed["params"][1];
                        assert_eq!(vargs["isNewTx"], json!(true));
                        assert_eq!(vargs["isSignAction"], json!(false));
                        assert_eq!(vargs["isDelayed"], json!(false));
                        assert_eq!(vargs["isNoSend"], json!(false));
                        assert_eq!(vargs["isSendWith"], json!(false));
                        saw_create_is_new_tx = true;
                        let out_script = vargs["outputs"][0]["lockingScript"].as_str().unwrap();
                        let out_sats = vargs["outputs"][0]["satoshis"].as_u64().unwrap();
                        json!({
                            "reference": "ref-123",
                            "version": 1,
                            "lockTime": 0,
                            "derivationPrefix": chg_prefix,
                            "inputs": [{
                                "sourceTxid": "11".repeat(32),
                                "sourceVout": 0,
                                "sourceSatoshis": 10_000,
                                "sourceLockingScript": in_script_hex,
                                "derivationPrefix": in_prefix,
                                "derivationSuffix": in_suffix,
                                "senderIdentityKey": recipient_ik_thread,
                            }],
                            "outputs": [
                                {
                                    "satoshis": out_sats,
                                    "lockingScript": out_script,
                                },
                                {
                                    "satoshis": 1_000,
                                    "lockingScript": "",
                                    "providedBy": "storage",
                                    "purpose": "change",
                                    "derivationSuffix": chg_suffix,
                                }
                            ]
                        })
                    }
                    "processAction" => {
                        let raw_bytes: Vec<u8> = parsed["params"][1]["rawTx"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_u64().unwrap() as u8)
                            .collect();
                        let tx = Transaction::from_bytes(&raw_bytes).unwrap();
                        assert_eq!(tx.outputs.len(), 2);
                        assert_eq!(encode_hex(&tx.outputs[1].locking_script), expected_chg_hex);
                        saw_change_script = true;
                        json!({
                            "notDelayedResults": [{ "txid": tx.txid_hex().unwrap(), "status": "success" }]
                        })
                    }
                    other => panic!("unexpected RPC method {other}"),
                };
                let rpc_body = json!({
                    "jsonrpc": "2.0",
                    "result": result,
                    "id": parsed["id"],
                })
                .to_string();
                let msg_nonce = base64::engine::general_purpose::STANDARD.encode([0x71u8; 32]);
                let payload = serialize_brc104_response(&req_id, 200, &[], rpc_body.as_bytes());
                let sig = server_deriver
                    .create_signature(
                        (2, "auth message signature"),
                        &format!("{msg_nonce} {client_nonce}"),
                        Counterparty::PublicKeyHex(client_ik.clone()),
                        Some(&payload),
                        None,
                    )
                    .unwrap();
                let resp = tiny_http::Response::from_string(rpc_body)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-version"[..], AUTH_VERSION.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-identity-key"[..], server_ik_thread.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-nonce"[..], msg_nonce.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-your-nonce"[..], client_nonce.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-request-id"[..], req_id_b64.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-signature"[..], encode_hex(&sig).as_bytes()).unwrap());
                let _ = req.respond(resp);
            }
            assert!(saw_create_is_new_tx);
            assert!(saw_change_script);
        });

        let mut client = ToolboxStorageClient::connect(client_sk, &format!("http://{addr}/"), Some(&server_ik))
            .await
            .unwrap();
        let pending = client.spend_recover_to(&recipient_ik, 8_500).await.unwrap();
        assert_eq!(pending.satoshis, 8_500);
        handle.join().unwrap();
    }

    #[test]
    fn own_dev_wallet_recognition_matches_pubkey_peerpay_legacy_counterparty_and_activity() {
        let dir = temp_dir("own_dev_wallet_match");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("devmatch", "StrongPass123!", "main").unwrap();
        let n = generate_dev_key(&svc).unwrap();
        assert_eq!(n, 1);
        let dev1 = find_own_dev_wallet_by_n(&svc, 1).expect("dev wallet 1");
        assert_eq!(dev1.n, 1);
        assert_eq!(dev1.label, "Dev Wallet 1");
        assert!(dev1.has_wallet);

        // Raw pubkey, uppercase pubkey, and peerpay: URI all match.
        assert_eq!(find_own_dev_wallet_by_recipient(&svc, &dev1.public_key), Some(dev1.clone()));
        assert_eq!(
            find_own_dev_wallet_by_recipient(&svc, &dev1.public_key.to_ascii_uppercase()),
            Some(dev1.clone())
        );
        assert_eq!(
            find_own_dev_wallet_by_recipient(&svc, &format!("peerpay:{}", dev1.public_key)),
            Some(dev1.clone())
        );

        // Unrelated pubkey does not match.
        let other_pk = SecretKeyBytes::random().public_key_hex().unwrap();
        assert_eq!(find_own_dev_wallet_by_recipient(&svc, &other_pk), None);

        // Preserved legacy stub matches with its custom name.
        let stub_pk = SecretKeyBytes::random().public_key_hex().unwrap();
        let stub_key = svc.account_local_key(LEGACY_RUST_DEV_KEYS_KEY).unwrap();
        let stub_json = serde_json::to_string(&vec![LegacyRustDevKeyRecord {
            id: "stub-bot".into(),
            public_key: stub_pk.clone(),
            created_at: 1_700_000_000_000,
            label: "Bot Wallet".into(),
        }])
        .unwrap();
        svc.durable.set(&stub_key, &stub_json, false);
        let matched_stub = find_own_dev_wallet_by_recipient(&svc, &stub_pk).expect("legacy stub");
        assert_eq!(matched_stub.label, "Bot Wallet");
        assert!(!matched_stub.has_wallet);

        // Counterparty lookup matches raw pubkey, legacy "Dev key 1", and "Dev Wallet 1".
        assert_eq!(find_own_dev_wallet_by_counterparty(&svc, &dev1.public_key), Some(dev1.clone()));
        assert_eq!(find_own_dev_wallet_by_counterparty(&svc, "Dev key 1"), Some(dev1.clone()));
        assert_eq!(find_own_dev_wallet_by_counterparty(&svc, "Dev Wallet 1"), Some(dev1.clone()));

        // Snapshot activity enrichment populates dev_wallet_* metadata for both raw pubkey
        // and legacy "Dev key 1" counterparties.
        let tx_new = "aa".repeat(32);
        let tx_legacy = "bb".repeat(32);
        svc.record_app_activity(
            &summary,
            json!({
                "id": format!("send:{tx_new}"),
                "kind": "spent",
                "method": "send",
                "txid": tx_new,
                "sats": 10_000,
                "status": "complete",
                "description": "Send 10000 sats to Dev Wallet 1",
                "counterparty": dev1.public_key,
                "at": 1_700_000_001_000i64,
            }),
        );
        svc.record_app_activity(
            &summary,
            json!({
                "id": format!("send:{tx_legacy}"),
                "kind": "spent",
                "method": "send",
                "txid": tx_legacy,
                "sats": 5_000,
                "status": "complete",
                "description": "Fund dev wallet",
                "counterparty": "Dev key 1",
                "at": 1_700_000_002_000i64,
            }),
        );
        let snap = svc.read_snapshot();
        for id in [format!("send:{tx_new}"), format!("send:{tx_legacy}")] {
            let row = snap.activity.iter().find(|r| r.activity_id == id).expect("activity row");
            let meta = snap.activity_meta.get(&id).expect("activity meta");
            assert_eq!(meta.dev_wallet_n, Some(1));
            assert_eq!(meta.dev_wallet_label.as_deref(), Some("Dev Wallet 1"));
            assert_eq!(meta.dev_wallet_pubkey.as_deref(), Some(dev1.public_key.as_str()));
            assert_eq!(crate::activity_display::activity_row_title(row, Some(meta)), "Sent to Dev Wallet 1");
        }

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn record_and_internalize_dev_wallet_fund_delivers_brc29_and_keeps_pending_when_unreachable() {
        let dir = temp_dir("dev_wallet_fund_internalize");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("devfund", "StrongPass123!", "main").unwrap();
        let n = generate_dev_key(&svc).unwrap();
        let dev1 = find_own_dev_wallet_by_n(&svc, n).unwrap();
        let dev1_pk = dev1.public_key.clone();

        let server_sk = SecretKeyBytes::random();
        let server_deriver = KeyDeriver::new(server_sk.clone());
        let server_ik = server_sk.public_key_hex().unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();

        // Point Dev Wallet 1 to the local mock Toolbox storage server.
        update_wallet(&svc, n, |w| {
            w.storage_identity_key = Some(server_ik.clone());
            w.storage_url = format!("http://{addr}/");
        })
        .unwrap();

        let txid_ok = "cc".repeat(32);
        let atomic_beef = vec![0x01, 0x00, 0xbe, 0xef];
        let prefix = "cHJlZml4";
        let suffix = "c3VmZml4";
        let expected_sender = summary.identity_key.clone();
        let server_ik_thread = server_ik.clone();
        let expected_beef = atomic_beef.clone();

        let handle = std::thread::spawn(move || {
            let server_nonce_bytes = [0x81u8; 32];
            let server_nonce =
                base64::engine::general_purpose::STANDARD.encode(server_nonce_bytes);
            let mut client_nonce = String::new();
            let mut saw_internalize = false;
            // 1 auth + makeAvailable + findOrInsertUser + internalizeAction (plus optional refresh calls)
            for _ in 0..8 {
                let Ok(Some(mut req)) = server.recv_timeout(std::time::Duration::from_secs(2)) else {
                    break;
                };
                let path = req.url().to_string();
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                if path == "/.well-known/auth" {
                    let parsed: Value = serde_json::from_str(&body).unwrap();
                    client_nonce = parsed["initialNonce"].as_str().unwrap().to_string();
                    let c_bytes = base64::engine::general_purpose::STANDARD
                        .decode(&client_nonce)
                        .unwrap();
                    let mut preimage = Vec::new();
                    preimage.extend_from_slice(&c_bytes);
                    preimage.extend_from_slice(&server_nonce_bytes);
                    let sig = server_deriver
                        .create_signature(
                            (2, "auth message signature"),
                            &format!("{client_nonce} {server_nonce}"),
                            Counterparty::PublicKeyHex(dev1_pk.clone()),
                            Some(&preimage),
                            None,
                        )
                        .unwrap();
                    let reply = json!({
                        "version": AUTH_VERSION,
                        "messageType": "initialResponse",
                        "identityKey": server_ik_thread,
                        "initialNonce": server_nonce,
                        "yourNonce": client_nonce,
                        "signature": sig.iter().map(|&b| b as u64).collect::<Vec<_>>(),
                    })
                    .to_string();
                    let _ = req.respond(
                        tiny_http::Response::from_string(reply).with_header(
                            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                                .unwrap(),
                        ),
                    );
                    continue;
                }
                let parsed: Value = serde_json::from_str(&body).unwrap();
                let method = parsed["method"].as_str().unwrap();
                let req_id_b64 = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("x-bsv-auth-request-id"))
                    .unwrap()
                    .value
                    .as_str()
                    .to_string();
                let req_id: [u8; 32] = base64::engine::general_purpose::STANDARD
                    .decode(&req_id_b64)
                    .unwrap()
                    .try_into()
                    .unwrap();
                let result = match method {
                    "makeAvailable" => json!({ "storageIdentityKey": server_ik_thread }),
                    "findOrInsertUser" => json!({ "user": {}, "isNew": false }),
                    "internalizeAction" => {
                        let dargs = &parsed["params"][1];
                        let got_tx: Vec<u8> = dargs["tx"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_u64().unwrap() as u8)
                            .collect();
                        assert_eq!(got_tx, expected_beef);
                        let out0 = &dargs["outputs"][0];
                        assert_eq!(out0["outputIndex"], json!(1));
                        assert_eq!(out0["protocol"], json!("wallet payment"));
                        assert_eq!(out0["paymentRemittance"]["derivationPrefix"], json!(prefix));
                        assert_eq!(out0["paymentRemittance"]["derivationSuffix"], json!(suffix));
                        assert_eq!(out0["paymentRemittance"]["senderIdentityKey"], json!(expected_sender));
                        saw_internalize = true;
                        json!({ "accepted": true, "isMerge": false, "txid": "cc".repeat(32), "satoshis": 10_000 })
                    }
                    "listOutputs" => json!({ "totalOutputs": 0, "outputs": [] }),
                    other => panic!("unexpected RPC method {other}"),
                };
                let rpc_body = json!({
                    "jsonrpc": "2.0",
                    "result": result,
                    "id": parsed["id"],
                })
                .to_string();
                let msg_nonce = base64::engine::general_purpose::STANDARD.encode([0x82u8; 32]);
                let payload = serialize_brc104_response(&req_id, 200, &[], rpc_body.as_bytes());
                let sig = server_deriver
                    .create_signature(
                        (2, "auth message signature"),
                        &format!("{msg_nonce} {client_nonce}"),
                        Counterparty::PublicKeyHex(dev1_pk.clone()),
                        Some(&payload),
                        None,
                    )
                    .unwrap();
                let resp = tiny_http::Response::from_string(rpc_body)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-version"[..], AUTH_VERSION.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-identity-key"[..], server_ik_thread.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-nonce"[..], msg_nonce.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-your-nonce"[..], client_nonce.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-request-id"[..], req_id_b64.as_bytes()).unwrap())
                    .with_header(tiny_http::Header::from_bytes(&b"x-bsv-auth-signature"[..], encode_hex(&sig).as_bytes()).unwrap());
                let _ = req.respond(resp);
            }
            assert!(saw_internalize, "expected internalizeAction RPC call");
        });

        record_and_internalize_dev_wallet_fund_async(
            &svc,
            n,
            &txid_ok,
            &atomic_beef,
            1,
            10_000,
            prefix,
            suffix,
            &summary.identity_key,
        )
        .await
        .unwrap();
        handle.join().unwrap();

        let ledger_after = read_dev_key_ledger(&svc);
        let wallet_after = ledger_after.keys.iter().find(|k| k.n == n).unwrap().wallet.as_ref().unwrap();
        assert!(wallet_after.pending_funds.is_empty(), "settled fund must clear pending_funds");
        assert!(ledger_after.settled_funds.contains_key(&format!("{txid_ok}:1")));

        // When storage is unreachable, PendingDevFund stays queued for refresh retry.
        update_wallet(&svc, n, |w| {
            w.storage_url = "http://127.0.0.1:1/".into();
        })
        .unwrap();
        let txid_pending = "dd".repeat(32);
        record_and_internalize_dev_wallet_fund_async(
            &svc,
            n,
            &txid_pending,
            &atomic_beef,
            0,
            25_000,
            prefix,
            suffix,
            &summary.identity_key,
        )
        .await
        .unwrap();
        let ledger_pending = read_dev_key_ledger(&svc);
        let wallet_pending = ledger_pending.keys.iter().find(|k| k.n == n).unwrap().wallet.as_ref().unwrap();
        assert_eq!(wallet_pending.pending_funds.len(), 1);
        assert_eq!(wallet_pending.pending_funds[0].txid, txid_pending);
        assert_eq!(wallet_pending.pending_funds[0].satoshis, 25_000);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
