// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Account metadata (`account-meta.json`) and vault metadata (`vault-meta.json`)
//! replication buckets — wire-compatible with TS `src/wallet/accountMetadata.ts`
//! and `src/wallet/vaultMetadata.ts`.
//!
//! Wire format: AES-256-GCM sealed under HKDF-SHA256(root_key, salt = identity_key,
//! info = "handcash account metadata v1" | "handcash vault metadata v1"), CAS via
//! `If-Match`, plus BRC-249 handover parts (`kind = "metadata"`).

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use handcash_primitives::encoding::{encode_hex, sha256};
use handcash_primitives::keys::SecretKeyBytes;
use handcash_shell::durable::DurableStore;
use hkdf::Hkdf;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::native_services::{
    signed_identity_request_headers, signed_identity_request_headers_with_if_match,
};

pub const ACCOUNT_META_OBJECT: &str = "account-meta.json";
pub const ACCOUNT_META_HKDF_INFO: &str = "handcash account metadata v1";
pub const VAULT_META_OBJECT: &str = "vault-meta.json";
pub const VAULT_META_HKDF_INFO: &str = "handcash vault metadata v1";
/// Optional CAS-guarded head pointer manifest beside `wallet.brc39`.
pub const HEAD_POINTER_OBJECT: &str = "wallet-head.json";
/// Current provenance verifier version bound to replicated `proven_items` / `validated_tokens`.
pub const VERIFIER_VERSION: u32 = 1;
const META_MEDIA: &str = "application/json";
const CAS_ATTEMPTS: usize = 3;
const MAX_CALL_RECORDS: usize = 200;
/// Safe raw JSON byte budget for `account-meta.json` so the AES-GCM + base64
/// `SealedMetadataEnvelope` stays under BRC-CLOUD's 2 MiB HTTP body limit.
const MAX_ACCOUNT_META_RAW_JSON_BYTES: usize = 1_450_000;

// Durable key constants (shared with `storage_registry.rs`).
pub const KEY_DEV_KEYS: &str = "handcash.serverWallet.ledger.v1";
pub const KEY_LEGACY_DEV_KEYS: &str = "handcash.devKeys.v1";
pub const KEY_ACCOUNT_TOMBSTONES: &str = "handcash.accountMeta.tombstones.v1";
pub const KEY_VAULT_TOMBSTONES: &str = "handcash.vaultMeta.tombstones.v1";
pub const KEY_PRIVATE_NOTES: &str = "handcash.notes.v1";
pub const KEY_FRIENDS: &str = "handcash.brc100.friends";
pub const KEY_BLOCKED_SENDERS: &str = "handcash.blockedSenders.v1";
pub const KEY_ACTIVITY: &str = "handcash.brc100.appActivity";
pub const KEY_CONNECTED_APPS: &str = "handcash.brc100.connectedApps";
pub const KEY_AUTO_PAY: &str = "handcash.brc100.autoPay";
pub const KEY_SPENDING_AUTH_PREFIX: &str = "handcash.spendingAuthorization.v1:wallet:";
pub const KEY_PUBLIC_IDENTITIES: &str = "handcash.publicIdentities.v1";
pub const KEY_PUBLIC_IDENTITIES_PREFIX: &str = "handcash.publicIdentities.v1:wallet:";
pub const KEY_CLAIMED_HANDLES: &str = "handcash.brc169.claimedHandles.v1";
pub const KEY_CLAIMED_HANDLE: &str = "handcash.brc169.claimedHandle.v1";
pub const KEY_LEGACY_CLAIMED_HANDLE: &str = "handcash.brc100.claimedHandle";
pub const KEY_HANDLE_PURCHASES: &str = "handcash.handleMarket.purchases.v1";
pub const KEY_MESSAGES: &str = "handcash.messages.v1";
pub const KEY_MESSAGES_PREFIX: &str = "handcash.messages.v1:wallet:";
pub const KEY_CALL_HISTORY: &str = "handcash.calls.history.v1";
pub const KEY_BSV_RECEIVE_ADDRESSES: &str = "handcash.bsvReceiveAddresses.v1";
pub const KEY_IMPORT_SOURCES: &str = "handcash.import.sources.v1";
pub const KEY_LEGACY_IMPORTS: &str = "handcash.brc100.vault.legacy_imports";
pub const KEY_MARKET_LISTING_AUTHS: &str = "handcash.market.listingAuths.v1";
pub const KEY_MARKET_RECEIPTS: &str = "handcash.market.settlementReceipts.v1";
pub const KEY_DIRECT_OFFERS: &str = "handcash.directOffers.v1";
pub const KEY_SWAP_CUSTODY: &str = "handcash.swap.custody.v1";
pub const KEY_SWAP_EXOLIX: &str = "handcash.swap.exolix.v1";
pub const KEY_SWAP_SETTLE: &str = "handcash.swap.settle.v1";
pub const KEY_ARC_USDC_WRAP: &str = "handcash.arcUsdcWrap.v1";
pub const KEY_WALLET_CONFIG: &str = "handcash.brc100.walletConfig.v1";
pub const KEY_WALLET_CONFIG_SHORT: &str = "handcash.walletConfig.v1";
pub const KEY_HISTORY_BACKUP: &str = "handcash.brc100.historyBackup.v1";
pub const KEY_CERTIFICATES_PREFIX: &str = "handcash.brc100.certificates.v1.";
pub const KEY_RELINQUISHED_PREFIX: &str = "handcash.brc100.relinquished.";
pub const KEY_CLOUD_HANDLE: &str = "handcash.cloudHandle.v1";

pub const KEY_VAULT_ACCOUNTS_PREFIX: &str = "handcash.vault-accounts.v1:";
pub const KEY_ACCOUNT_SEND_GIFTED: &str = "handcash.account-send.gifted.v1";
pub const KEY_BACKUP_CONFIRMED: &str = "handcash.brc100.backupConfirmed";
pub const KEY_HISTORY_BACKUP_CONFIRMED: &str = "handcash.brc100.historyBackupConfirmed";
pub const KEY_BACKUP_FORMATS_SAVED: &str = "handcash.backup.formatsSaved.v1";
pub const KEY_BACKUP_DEFERRED: &str = "handcash.brc100.backupDeferred";
pub const KEY_EMAIL_RECOVERY: &str = "handcash.brc250.emailRecovery.v1";
pub const KEY_EMAIL_ENROLLMENT: &str = "handcash.brc250.enrollment.v1";
pub const KEY_ACCEPTED_COINS: &str = "handcash.acceptedCoins.v1";

/// Exact set of Rust durable keys owned by the `account-meta` replication bucket.
/// Enforced by `storage_registry.rs` ratchet tests.
pub const RUST_ACCOUNT_META_KEYS: &[&str] = &[
    KEY_DEV_KEYS,
    KEY_LEGACY_DEV_KEYS,
    KEY_ACCOUNT_TOMBSTONES,
    KEY_PRIVATE_NOTES,
    KEY_FRIENDS,
    KEY_BLOCKED_SENDERS,
    KEY_ACTIVITY,
    KEY_CONNECTED_APPS,
    KEY_AUTO_PAY,
    KEY_SPENDING_AUTH_PREFIX,
    KEY_PUBLIC_IDENTITIES,
    KEY_CLAIMED_HANDLES,
    KEY_CLAIMED_HANDLE,
    KEY_LEGACY_CLAIMED_HANDLE,
    KEY_HANDLE_PURCHASES,
    KEY_MESSAGES,
    KEY_CALL_HISTORY,
    KEY_BSV_RECEIVE_ADDRESSES,
    KEY_IMPORT_SOURCES,
    KEY_LEGACY_IMPORTS,
    KEY_MARKET_LISTING_AUTHS,
    KEY_MARKET_RECEIPTS,
    KEY_DIRECT_OFFERS,
    KEY_SWAP_CUSTODY,
    KEY_SWAP_EXOLIX,
    KEY_SWAP_SETTLE,
    KEY_ARC_USDC_WRAP,
    KEY_WALLET_CONFIG,
    KEY_WALLET_CONFIG_SHORT,
    KEY_CERTIFICATES_PREFIX,
    KEY_RELINQUISHED_PREFIX,
    KEY_CLOUD_HANDLE,
];

/// Exact set of Rust durable keys owned by the `vault-meta` replication bucket.
/// Enforced by `storage_registry.rs` ratchet tests.
pub const RUST_VAULT_META_KEYS: &[&str] = &[
    KEY_VAULT_ACCOUNTS_PREFIX,
    KEY_ACCOUNT_SEND_GIFTED,
    KEY_BACKUP_CONFIRMED,
    KEY_HISTORY_BACKUP_CONFIRMED,
    KEY_BACKUP_FORMATS_SAVED,
    KEY_BACKUP_DEFERRED,
    KEY_EMAIL_RECOVERY,
    KEY_EMAIL_ENROLLMENT,
    KEY_ACCEPTED_COINS,
    KEY_VAULT_TOMBSTONES,
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountMetaTombstones {
    #[serde(default = "default_v1")]
    pub v: u8,
    #[serde(default)]
    pub dev_keys: BTreeMap<String, i64>,
    #[serde(default)]
    pub notes: BTreeMap<String, i64>,
    #[serde(default)]
    pub friends: BTreeMap<String, i64>,
    #[serde(default)]
    pub blocked_senders: BTreeMap<String, i64>,
    #[serde(default)]
    pub connected_apps: BTreeMap<String, i64>,
    #[serde(default)]
    pub spending_authorization: BTreeMap<String, i64>,
    #[serde(default)]
    pub messages: BTreeMap<String, i64>,
    #[serde(default)]
    pub imported_sources: BTreeMap<String, i64>,
    #[serde(default)]
    pub handle_purchases: BTreeMap<String, i64>,
    #[serde(default)]
    pub listing_authorizations: BTreeMap<String, i64>,
    #[serde(default)]
    pub market_pending: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_handle_cleared_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultMetaTombstones {
    #[serde(default = "default_v1")]
    pub v: u8,
    #[serde(default)]
    pub added_devices: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_recovery_revoked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_coins_updated_at: Option<i64>,
}

fn default_v1() -> u8 {
    1
}

fn deserialize_opt_vec_value<'de, D>(deserializer: D) -> Result<Option<Vec<Value>>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<Value>::deserialize(deserializer)?;
    let Some(val) = opt else {
        return Ok(None);
    };
    match val {
        Value::Null => Ok(None),
        Value::Array(arr) => Ok(Some(arr)),
        Value::Object(mut obj) => {
            for key in ["data", "items", "entries", "records"] {
                if let Some(Value::Array(arr)) = obj.remove(key) {
                    return Ok(Some(arr));
                }
            }
            if obj.is_empty() {
                return Ok(None);
            }
            let values: Vec<Value> = obj
                .into_iter()
                .map(|(k, mut v)| {
                    if let Some(m) = v.as_object_mut() {
                        if !m.contains_key("id")
                            && !m.contains_key("origin")
                            && !m.contains_key("identityKey")
                            && !m.contains_key("handle")
                            && !m.contains_key("serialNumber")
                            && !m.contains_key("orderId")
                            && !m.contains_key("outpoint")
                        {
                            m.insert("id".into(), Value::String(k));
                        }
                    }
                    v
                })
                .collect();
            Ok(Some(values))
        }
        _ => Ok(None),
    }
}

fn deserialize_opt_vec_string<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<Value>::deserialize(deserializer)?;
    let Some(val) = opt else {
        return Ok(None);
    };
    match val {
        Value::Null => Ok(None),
        Value::Array(arr) => Ok(Some(
            arr.into_iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect(),
        )),
        Value::Object(mut obj) => {
            for key in ["data", "items", "entries"] {
                if let Some(Value::Array(arr)) = obj.remove(key) {
                    return Ok(Some(
                        arr.into_iter()
                            .filter_map(|v| v.as_str().map(ToString::to_string))
                            .collect(),
                    ));
                }
            }
            if obj.is_empty() {
                Ok(None)
            } else {
                Ok(Some(obj.into_iter().map(|(k, _)| k).collect()))
            }
        }
        _ => Ok(None),
    }
}

fn deserialize_opt_map_value<'de, D>(
    deserializer: D,
) -> Result<Option<Map<String, Value>>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<Value>::deserialize(deserializer)?;
    let Some(val) = opt else {
        return Ok(None);
    };
    match val {
        Value::Null => Ok(None),
        Value::Object(map) => Ok(Some(map)),
        _ => Ok(None),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountMetadataDocument {
    pub v: u8,
    pub identity_key: String,
    pub chain: String,
    pub updated_at: i64,
    #[serde(default)]
    pub tombstones: AccountMetaTombstones,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_keys: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub legacy_dev_keys: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_notes: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub friends: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub blocked_senders: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub activity: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub connected_apps: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_map_value")]
    pub auto_pay: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_map_value")]
    pub spending_authorization: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_identities: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_identity_profile: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub claimed_handles: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_handle: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_handle: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub handle_purchases: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub messages: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub call_history: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bsv_receive_addresses: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub imported_sources: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_imported_sources: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_imports: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub market_listing_auths: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub market_receipts: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub direct_offers: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap_custody: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap_exolix: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap_settle: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arc_usdc_wrap: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallet_config: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub certificates: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_string")]
    pub relinquished: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub proven_items: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_string")]
    pub origin_commitments: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_opt_vec_value")]
    pub validated_tokens: Option<Vec<Value>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultAccountDirectoryEntry {
    pub index: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_updated_at: Option<i64>,
    pub identity_key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultMetadataDocument {
    pub v: u8,
    pub master_identity_key: String,
    pub updated_at: i64,
    #[serde(default)]
    pub tombstones: VaultMetaTombstones,
    #[serde(default)]
    pub accounts: Vec<VaultAccountDirectoryEntry>,
    #[serde(default)]
    pub gifted_accounts: Vec<String>,
    #[serde(default)]
    pub backup_confirmed: bool,
    #[serde(default)]
    pub history_backup_confirmed: bool,
    #[serde(default)]
    pub backup_deferred: bool,
    #[serde(default)]
    pub backup_formats_saved: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_recovery: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_enrollment: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_coins: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedMetadataEnvelope {
    pub v: u8,
    pub identity_key: String,
    pub root: String,
    pub iv: String,
    pub ciphertext: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataSyncOutcome {
    Synced { pulled: bool, pushed: bool, root: String },
    Unsupported(String),
}

use crate::state::now_ms;

pub fn account_scoped_key(base: &str, chain: &str, account_index: u32, identity_key: &str) -> String {
    let ik = identity_key.trim().to_ascii_lowercase();
    let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
    format!("{base}:wallet:{ch}:{account_index}:{ik}")
}

fn vault_scoped_key(base: &str, chain: &str, master_ik: &str) -> String {
    account_scoped_key(base, chain, 0, master_ik)
}

/// Canonical deterministic JSON serialization (sorted object keys).
pub fn canonical_json(val: &Value) -> String {
    match val {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                out.push_str(&canonical_json(&map[*k]));
            }
            out.push('}');
            out
        }
        Value::Array(items) => {
            let mut out = String::from("[");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(item));
            }
            out.push(']');
            out
        }
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".into()),
    }
}

pub fn account_metadata_root(doc: &AccountMetadataDocument) -> String {
    let mut val = serde_json::to_value(doc).unwrap_or(Value::Null);
    if let Some(obj) = val.as_object_mut() {
        obj.remove("updatedAt");
    }
    encode_hex(&sha256(canonical_json(&val).as_bytes()))
}

pub fn vault_metadata_root(doc: &VaultMetadataDocument) -> String {
    let mut val = serde_json::to_value(doc).unwrap_or(Value::Null);
    if let Some(obj) = val.as_object_mut() {
        obj.remove("updatedAt");
    }
    encode_hex(&sha256(canonical_json(&val).as_bytes()))
}

fn merge_ts_map(a: &BTreeMap<String, i64>, b: &BTreeMap<String, i64>) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for (k, &v) in a.iter().chain(b.iter()) {
        if v > 0 {
            out.entry(k.clone()).and_modify(|e: &mut i64| *e = (*e).max(v)).or_insert(v);
        }
    }
    out
}

pub fn merge_account_tombstones(
    a: &AccountMetaTombstones,
    b: &AccountMetaTombstones,
) -> AccountMetaTombstones {
    AccountMetaTombstones {
        v: 1,
        dev_keys: merge_ts_map(&a.dev_keys, &b.dev_keys),
        notes: merge_ts_map(&a.notes, &b.notes),
        friends: merge_ts_map(&a.friends, &b.friends),
        blocked_senders: merge_ts_map(&a.blocked_senders, &b.blocked_senders),
        connected_apps: merge_ts_map(&a.connected_apps, &b.connected_apps),
        spending_authorization: merge_ts_map(&a.spending_authorization, &b.spending_authorization),
        messages: merge_ts_map(&a.messages, &b.messages),
        imported_sources: merge_ts_map(&a.imported_sources, &b.imported_sources),
        handle_purchases: merge_ts_map(&a.handle_purchases, &b.handle_purchases),
        listing_authorizations: merge_ts_map(&a.listing_authorizations, &b.listing_authorizations),
        market_pending: merge_ts_map(&a.market_pending, &b.market_pending),
        claimed_handle_cleared_at: match (a.claimed_handle_cleared_at, b.claimed_handle_cleared_at) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (x, y) => x.or(y),
        },
    }
}

/// Merge two DevKeyLedger v3 JSON values:
/// - `next` is a create-only monotonic counter (`max(a.next, b.next, max_n + 1)`).
/// - `revokedAt` is irreversible (earliest non-null wins).
/// - `removed` tombstones are irreversible (removed keys never resurrect).
/// - `settledFunds` and `settledRecovers` tombstones prevent settled pending ops resurrecting.
pub fn merge_dev_key_ledger_values(
    a: Option<&Value>,
    b: Option<&Value>,
    external_removed: &BTreeMap<String, i64>,
) -> Option<Value> {
    if a.is_none() && b.is_none() && external_removed.is_empty() {
        return None;
    }
    let mut removed: BTreeMap<String, i64> = external_removed.clone();
    let mut settled_funds: BTreeMap<String, i64> = BTreeMap::new();
    let mut settled_recovers: BTreeMap<String, i64> = BTreeMap::new();
    for src in [a, b].into_iter().flatten() {
        if let Some(m) = src.get("removed").and_then(Value::as_object) {
            for (k, v) in m {
                if let Some(ts) = v.as_i64().filter(|&x| x > 0) {
                    removed.entry(k.clone()).and_modify(|e| *e = (*e).max(ts)).or_insert(ts);
                }
            }
        }
        if let Some(m) = src.get("settledFunds").and_then(Value::as_object) {
            for (k, v) in m {
                if let Some(ts) = v.as_i64().filter(|&x| x > 0) {
                    let norm = k.trim().to_ascii_lowercase();
                    settled_funds.entry(norm).and_modify(|e| *e = (*e).max(ts)).or_insert(ts);
                }
            }
        }
        if let Some(m) = src.get("settledRecovers").and_then(Value::as_object) {
            for (k, v) in m {
                if let Some(ts) = v.as_i64().filter(|&x| x > 0) {
                    let norm = k.trim().to_ascii_lowercase();
                    settled_recovers.entry(norm).and_modify(|e| *e = (*e).max(ts)).or_insert(ts);
                }
            }
        }
    }

    let scrub_wallet = |w: &Value| -> Value {
        let Some(obj) = w.as_object() else {
            return Value::Null;
        };
        let mut out = obj.clone();
        let raw_key = obj
            .get("storageIdentityKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| crate::service_directory::is_compressed_secp256k1_hex(s))
            .map(str::to_ascii_lowercase);
        let raw_url = obj
            .get("storageUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let known_key = raw_url
            .as_deref()
            .and_then(crate::service_directory::known_wallet_storage_identity_key_for_url);
        let effective_key = raw_key.or_else(|| known_key.map(str::to_string));
        if let Some(ref ik) = effective_key {
            out.insert("storageIdentityKey".into(), Value::String(ik.clone()));
        } else {
            out.remove("storageIdentityKey");
        }
        if effective_key.is_some() && known_key.is_some() {
            out.remove("storageUrl");
        } else if let Some(u) = raw_url {
            out.insert("storageUrl".into(), Value::String(u));
        } else {
            out.remove("storageUrl");
        }
        if let Some(funds) = obj.get("pendingFunds").and_then(Value::as_array) {
            let kept: Vec<Value> = funds
                .iter()
                .filter(|f| {
                    let txid = f.get("txid").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                    let vout = f.get("outputIndex").and_then(Value::as_u64).unwrap_or(0);
                    !settled_funds.contains_key(&format!("{txid}:{vout}"))
                })
                .cloned()
                .collect();
            out.insert("pendingFunds".into(), Value::Array(kept));
        }
        if let Some(pr) = obj.get("pendingRecover").filter(|v| !v.is_null()) {
            let txid = pr.get("txid").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            if settled_recovers.contains_key(&txid) {
                out.insert("pendingRecover".into(), Value::Null);
            }
        }
        Value::Object(out)
    };

    let mut by_n: BTreeMap<u64, Value> = BTreeMap::new();
    for src in [a, b].into_iter().flatten() {
        let Some(keys) = src.get("keys").and_then(Value::as_array) else {
            continue;
        };
        for rec in keys {
            let Some(n) = rec.get("n").and_then(Value::as_u64).filter(|&n| n >= 1) else {
                continue;
            };
            if removed.contains_key(&n.to_string()) {
                continue;
            }
            let mut clean = rec.clone();
            if let Some(w) = rec.get("wallet") {
                if !w.is_null() {
                    if let Some(obj) = clean.as_object_mut() {
                        obj.insert("wallet".into(), scrub_wallet(w));
                    }
                }
            }
            if let Some(existing) = by_n.get_mut(&n) {
                let rev_a = existing.get("revokedAt").and_then(Value::as_i64).filter(|&v| v > 0);
                let rev_b = clean.get("revokedAt").and_then(Value::as_i64).filter(|&v| v > 0);
                let revoked_at = match (rev_a, rev_b) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (x, y) => x.or(y),
                };
                let lbl_at_a = existing.get("labelUpdatedAt").and_then(Value::as_i64).filter(|&v| v > 0);
                let lbl_at_b = clean.get("labelUpdatedAt").and_then(Value::as_i64).filter(|&v| v > 0);
                let lbl_a = existing.get("label").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                let lbl_b = clean.get("label").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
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
                let created_a = existing.get("createdAt").and_then(Value::as_i64).unwrap_or(0);
                let created_b = clean.get("createdAt").and_then(Value::as_i64).unwrap_or(0);
                let created_at = if created_a > 0 && created_b > 0 {
                    created_a.min(created_b)
                } else {
                    created_a.max(created_b)
                };
                let cert = match (
                    existing.get("certificate").filter(|v| !v.is_null()),
                    clean.get("certificate").filter(|v| !v.is_null()),
                ) {
                    (Some(ca), Some(cb)) => {
                        let sa = ca.get("serialNumber").and_then(Value::as_str).unwrap_or("");
                        let sb = cb.get("serialNumber").and_then(Value::as_str).unwrap_or("");
                        Some(if sb < sa { cb.clone() } else { ca.clone() })
                    }
                    (Some(c), None) | (None, Some(c)) => Some(c.clone()),
                    (None, None) => None,
                };
                // Merge wallets
                let merged_wallet = match (
                    existing.get("wallet").filter(|v| !v.is_null()),
                    clean.get("wallet").filter(|v| !v.is_null()),
                ) {
                    (Some(wa), Some(wb)) => {
                        let mut funds_by_key: BTreeMap<String, Value> = BTreeMap::new();
                        for w in [wa, wb] {
                            if let Some(arr) = w.get("pendingFunds").and_then(Value::as_array) {
                                for f in arr {
                                    let txid = f.get("txid").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                                    let vout = f.get("outputIndex").and_then(Value::as_u64).unwrap_or(0);
                                    let fk = format!("{txid}:{vout}");
                                    if !settled_funds.contains_key(&fk) {
                                        funds_by_key.entry(fk).or_insert_with(|| f.clone());
                                    }
                                }
                            }
                        }
                        let pr = match (
                            wa.get("pendingRecover").filter(|v| !v.is_null()),
                            wb.get("pendingRecover").filter(|v| !v.is_null()),
                        ) {
                            (Some(pa), Some(pb)) => {
                                let ta = pa.get("txid").and_then(Value::as_str).unwrap_or("");
                                let tb = pb.get("txid").and_then(Value::as_str).unwrap_or("");
                                Some(if tb < ta { pb } else { pa })
                            }
                            (Some(p), None) | (None, Some(p)) => Some(p),
                            (None, None) => None,
                        }
                        .filter(|v| {
                            let txid = v.get("txid").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                            !settled_recovers.contains_key(&txid)
                        })
                        .cloned()
                        .unwrap_or(Value::Null);
                        let key_a = wa
                            .get("storageIdentityKey")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_ascii_lowercase);
                        let key_b = wb
                            .get("storageIdentityKey")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_ascii_lowercase);
                        let storage_identity_key = match (key_a, key_b) {
                            (Some(ka), Some(kb)) => Some(if ka <= kb { ka } else { kb }),
                            (a, b) => a.or(b),
                        };
                        let url_a = wa
                            .get("storageUrl")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let url_b = wb
                            .get("storageUrl")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let raw_url = match (url_a, url_b) {
                            (Some(ua), Some(ub)) => Some(if ua <= ub { ua } else { ub }),
                            (a, b) => a.or(b),
                        };
                        let storage_url = match (&storage_identity_key, raw_url) {
                            (Some(_), Some(u))
                                if crate::service_directory::known_wallet_storage_identity_key_for_url(u)
                                    .is_some() =>
                            {
                                None
                            }
                            (_, u) => u,
                        };
                        let mut w_out = Map::new();
                        if let Some(ik) = storage_identity_key {
                            w_out.insert("storageIdentityKey".into(), Value::String(ik));
                        }
                        if let Some(u) = storage_url {
                            w_out.insert("storageUrl".into(), Value::String(u.to_string()));
                        }
                        w_out.insert(
                            "pendingFunds".into(),
                            Value::Array(funds_by_key.into_values().collect()),
                        );
                        w_out.insert("pendingRecover".into(), pr);
                        Value::Object(w_out)
                    }
                    (Some(w), None) | (None, Some(w)) => scrub_wallet(w),
                    (None, None) => Value::Null,
                };
                if let Some(obj) = existing.as_object_mut() {
                    obj.insert("createdAt".into(), json!(created_at));
                    obj.insert("revokedAt".into(), match revoked_at { Some(t) => json!(t), None => Value::Null });
                    match merged_label {
                        Some(ref lbl) => { obj.insert("label".into(), Value::String(lbl.clone())); }
                        None => { obj.remove("label"); }
                    }
                    match merged_label_at {
                        Some(t) => { obj.insert("labelUpdatedAt".into(), json!(t)); }
                        None => { obj.remove("labelUpdatedAt"); }
                    }
                    if let Some(c) = cert {
                        obj.insert("certificate".into(), c);
                    }
                    obj.insert("wallet".into(), merged_wallet);
                }
            } else {
                by_n.insert(n, clean);
            }
        }
    }

    let max_live = by_n.keys().copied().max().unwrap_or(0);
    let max_removed = removed.keys().filter_map(|k| k.parse::<u64>().ok()).max().unwrap_or(0);
    let next_a = a.and_then(|v| v.get("next")).and_then(Value::as_u64).unwrap_or(1);
    let next_b = b.and_then(|v| v.get("next")).and_then(Value::as_u64).unwrap_or(1);
    let next = next_a.max(next_b).max(max_live.max(max_removed) + 1);

    let mut out = Map::new();
    out.insert("v".into(), json!(3));
    out.insert("next".into(), json!(next));
    out.insert("keys".into(), Value::Array(by_n.into_values().collect()));
    if !removed.is_empty() {
        out.insert("removed".into(), json!(removed));
    }
    if !settled_funds.is_empty() {
        out.insert("settledFunds".into(), json!(settled_funds));
    }
    if !settled_recovers.is_empty() {
        out.insert("settledRecovers".into(), json!(settled_recovers));
    }
    Some(Value::Object(out))
}

fn merge_private_notes(a: Option<&Value>, b: Option<&Value>, deleted: &BTreeMap<String, i64>) -> Option<Value> {
    if a.is_none() && b.is_none() {
        return None;
    }
    let mut by_id: BTreeMap<String, Value> = BTreeMap::new();
    for src in [a, b].into_iter().flatten() {
        let arr = if let Some(arr) = src.as_array() {
            arr
        } else if let Some(arr) = src.get("notes").and_then(Value::as_array) {
            arr
        } else {
            continue;
        };
        for note in arr {
            let Some(id) = note.get("id").and_then(Value::as_str) else { continue };
            let saved_at = note
                .get("savedAt")
                .or_else(|| note.get("saved_at"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if deleted.get(id).copied().unwrap_or(0) >= saved_at && deleted.contains_key(id) {
                continue;
            }
            fn note_tiebreak(v: &Value) -> &str {
                v.get("sealed")
                    .or_else(|| v.get("body"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            }
            let replace = match by_id.get(id) {
                None => true,
                Some(prev) => {
                    let prev_at = prev
                        .get("savedAt")
                        .or_else(|| prev.get("saved_at"))
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    saved_at > prev_at
                        || (saved_at == prev_at && note_tiebreak(note) > note_tiebreak(prev))
                }
            };
            if replace {
                by_id.insert(id.to_string(), note.clone());
            }
        }
    }
    let mut notes: Vec<Value> = by_id.into_values().collect();
    notes.sort_by(|x, y| {
        let tx = x.get("savedAt").or_else(|| x.get("saved_at")).and_then(Value::as_i64).unwrap_or(0);
        let ty = y.get("savedAt").or_else(|| y.get("saved_at")).and_then(Value::as_i64).unwrap_or(0);
        ty.cmp(&tx).then_with(|| {
            x.get("id").and_then(Value::as_str).unwrap_or("")
                .cmp(y.get("id").and_then(Value::as_str).unwrap_or(""))
        })
    });
    Some(json!({ "v": 1, "notes": notes }))
}

fn merge_sealed_imported_sources(
    a: Option<&Value>,
    b: Option<&Value>,
    deleted: &BTreeMap<String, i64>,
) -> Option<Value> {
    if a.is_none() && b.is_none() {
        return None;
    }
    let is_v2 = |v: Option<&Value>| -> bool {
        v.is_some_and(|x| x.get("v").and_then(Value::as_u64) == Some(2) && x.get("sources").and_then(Value::as_array).is_some())
    };
    let is_v1 = |v: Option<&Value>| -> bool {
        v.is_some_and(|x| x.get("v").and_then(Value::as_u64) == Some(1) && x.get("iv").and_then(Value::as_str).is_some() && x.get("ct").and_then(Value::as_str).is_some())
    };
    if is_v2(a) || is_v2(b) {
        let mut by_id: BTreeMap<String, Value> = BTreeMap::new();
        for src in [a, b].into_iter().flatten() {
            let Some(arr) = src.get("sources").and_then(Value::as_array) else { continue };
            for item in arr {
                let Some(id) = item.get("id").and_then(Value::as_str) else { continue };
                let Some(iv) = item.get("iv").and_then(Value::as_str) else { continue };
                let Some(ct) = item.get("ct").and_then(Value::as_str) else { continue };
                let updated_at = item.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
                if deleted.get(id).copied().unwrap_or(0) >= updated_at && deleted.contains_key(id) {
                    continue;
                }
                let replace = match by_id.get(id) {
                    None => true,
                    Some(prev) => {
                        let prev_at = prev.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
                        updated_at > prev_at
                            || (updated_at == prev_at && ct > prev.get("ct").and_then(Value::as_str).unwrap_or(""))
                    }
                };
                if replace {
                    by_id.insert(id.to_string(), json!({ "id": id, "updatedAt": updated_at, "iv": iv, "ct": ct }));
                }
            }
        }
        if by_id.is_empty() && deleted.is_empty() {
            if is_v1(a) { return a.cloned(); }
            if is_v1(b) { return b.cloned(); }
        }
        let mut sources: Vec<Value> = by_id.into_values().collect();
        sources.sort_by(|x, y| {
            let tx = x.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
            let ty = y.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
            ty.cmp(&tx).then_with(|| {
                x.get("id").and_then(Value::as_str).unwrap_or("")
                    .cmp(y.get("id").and_then(Value::as_str).unwrap_or(""))
            })
        });
        return Some(json!({ "v": 2, "sources": sources }));
    }
    if let (Some(va), Some(vb)) = (a.filter(|v| is_v1(Some(v))), b.filter(|v| is_v1(Some(v)))) {
        let ta = va.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
        let tb = vb.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
        if tb > ta { return Some(vb.clone()); }
        if ta > tb { return Some(va.clone()); }
        let ca = va.get("ct").and_then(Value::as_str).unwrap_or("");
        let cb = vb.get("ct").and_then(Value::as_str).unwrap_or("");
        return Some(if cb > ca { vb.clone() } else { va.clone() });
    }
    if is_v1(a) { a.cloned() } else if is_v1(b) { b.cloned() } else { None }
}

fn merge_wallet_config(local: Option<&Value>, remote: Option<&Value>) -> Option<Value> {
    match (local, remote) {
        (None, None) => None,
        (Some(a), None) => Some(a.clone()),
        (None, Some(b)) => Some(b.clone()),
        (Some(a), Some(b)) => {
            let ts = |v: &Value| -> i64 {
                v.get("updatedAt")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .max(v.get("configuredAt").and_then(Value::as_i64).unwrap_or(0))
            };
            if ts(b) > ts(a) {
                Some(b.clone())
            } else {
                Some(a.clone())
            }
        }
    }
}

fn synthesize_wallet_config_from_history_backup(raw: &Value) -> Option<Value> {
    let base_url = raw
        .get("baseUrl")
        .or_else(|| raw.get("customBaseUrl"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('/').to_string());
    let service_key = raw
        .get("serviceIdentityKey")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if base_url.is_none() && service_key.is_none() {
        return None;
    }
    let url = base_url.unwrap_or_default();
    let mode = if url.is_empty() && service_key.is_none() {
        "none"
    } else {
        "history"
    };
    let ts = raw
        .get("updatedAt")
        .and_then(Value::as_i64)
        .or_else(|| raw.get("lastUploadedAt").and_then(Value::as_i64))
        .unwrap_or(1);
    let mut obj = Map::new();
    obj.insert("mode".into(), Value::String(mode.into()));
    obj.insert("historyBaseUrl".into(), Value::String(url));
    if let Some(sk) = service_key {
        obj.insert("serviceIdentityKey".into(), Value::String(sk));
    }
    obj.insert("configuredAt".into(), Value::from(ts));
    obj.insert("updatedAt".into(), Value::from(ts));
    Some(Value::Object(obj))
}

fn hydrate_history_backup_from_wallet_config(
    durable: &DurableStore,
    ch: &str,
    account_index: u32,
    ik: &str,
    master_ik: Option<&str>,
    cfg: &Value,
) {
    let mode = cfg.get("mode").and_then(Value::as_str).unwrap_or("");
    if mode != "history" && mode != "recommended" && mode != "none" {
        return;
    }
    let base_url = if mode == "none" {
        String::new()
    } else {
        cfg.get("historyBaseUrl")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .unwrap_or_default()
    };
    let service_key = if mode == "none" {
        None
    } else {
        cfg.get("serviceIdentityKey")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    };
    let mut target_keys = vec![account_scoped_key(KEY_HISTORY_BACKUP, ch, account_index, ik)];
    if let Some(m) = master_ik.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
        let vk = vault_scoped_key(KEY_HISTORY_BACKUP, ch, &m);
        if !target_keys.contains(&vk) {
            target_keys.push(vk);
        }
    } else if account_index == 0 {
        let vk = vault_scoped_key(KEY_HISTORY_BACKUP, ch, ik);
        if !target_keys.contains(&vk) {
            target_keys.push(vk);
        }
    }
    for key in target_keys {
        let mut obj = read_json_value(durable, &key)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        obj.insert("baseUrl".into(), Value::String(base_url.clone()));
        match &service_key {
            Some(sk) => {
                obj.insert("serviceIdentityKey".into(), Value::String(sk.clone()));
            }
            None => {
                obj.remove("serviceIdentityKey");
            }
        }
        if let Ok(encoded) = serde_json::to_string(&Value::Object(obj)) {
            let _ = durable.try_set(&key, &encoded, false);
        }
    }
}

fn friend_handle_key(v: &Value) -> Option<String> {
    if let Some(h) = v.get("handle").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        return Some(h.to_ascii_lowercase());
    }
    let label = v.get("label").and_then(Value::as_str).map(str::trim)?;
    if label.starts_with('$') || label.starts_with('@') {
        Some(label.to_ascii_lowercase())
    } else {
        None
    }
}

fn merge_friends(
    local: Option<&[Value]>,
    remote: Option<&[Value]>,
    removed: &BTreeMap<String, i64>,
) -> Option<Vec<Value>> {
    if local.is_none() && remote.is_none() {
        return None;
    }
    let mut by_ik: BTreeMap<String, Value> = BTreeMap::new();
    let mut pins: BTreeMap<String, String> = BTreeMap::new();
    let mut accept = |friend: &Value, is_local: bool| {
        let Some(ik_raw) = friend.get("identityKey").and_then(Value::as_str) else { return };
        let ik = ik_raw.trim().to_ascii_lowercase();
        if ik.is_empty() { return; }
        let ts = friend.get("updatedAt").and_then(Value::as_i64).unwrap_or(0)
            .max(friend.get("createdAt").and_then(Value::as_i64).unwrap_or(0));
        if let Some(&rem_at) = removed.get(&ik) {
            if rem_at >= ts && rem_at > 0 { return; }
        }
        if let Some(h) = friend_handle_key(friend) {
            if let Some(pinned) = pins.get(&h) {
                if pinned != &ik && !is_local {
                    return;
                }
            } else {
                pins.insert(h, ik.clone());
            }
        }
        let mut norm = friend.clone();
        if let Some(obj) = norm.as_object_mut() {
            obj.insert("identityKey".into(), Value::String(ik.clone()));
        }
        match by_ik.get(&ik) {
            None => { by_ik.insert(ik, norm); }
            Some(prev) => {
                let prev_ts = prev.get("updatedAt").and_then(Value::as_i64).unwrap_or(0)
                    .max(prev.get("createdAt").and_then(Value::as_i64).unwrap_or(0));
                if ts > prev_ts {
                    by_ik.insert(ik, norm);
                }
            }
        }
    };
    for f in local.unwrap_or(&[]) { accept(f, true); }
    for f in remote.unwrap_or(&[]) { accept(f, false); }
    Some(by_ik.into_values().collect())
}

fn merge_blocked_senders(
    a: Option<&[Value]>,
    b: Option<&[Value]>,
    unblocked: &BTreeMap<String, i64>,
) -> Option<Vec<Value>> {
    if a.is_none() && b.is_none() { return None; }
    let mut by_ik: BTreeMap<String, Value> = BTreeMap::new();
    for row in a.unwrap_or(&[]).iter().chain(b.unwrap_or(&[]).iter()) {
        let Some(ik) = row.get("identityKey").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()) else { continue };
        let at = row.get("at").and_then(Value::as_i64).unwrap_or(0);
        if unblocked.get(&ik).copied().unwrap_or(0) >= at && unblocked.contains_key(&ik) {
            continue;
        }
        let replace = by_ik.get(&ik).is_none_or(|p| at > p.get("at").and_then(Value::as_i64).unwrap_or(0));
        if replace {
            by_ik.insert(ik, row.clone());
        }
    }
    Some(by_ik.into_values().collect())
}

fn status_rank(s: &str) -> u8 {
    match s.to_ascii_lowercase().as_str() {
        "pending" | "open" | "active" => 1,
        "sending" | "locked" => 2,
        "sent" | "claiming" => 3,
        "complete" | "completed" | "failed" | "claimed" | "settled" | "refunded" | "cancelled" | "canceled" | "declined" | "accepted" | "expired" => 4,
        _ => 0,
    }
}

fn merge_activity(a: Option<&[Value]>, b: Option<&[Value]>) -> Option<Vec<Value>> {
    if a.is_none() && b.is_none() { return None; }
    let mut by_id: BTreeMap<String, Value> = BTreeMap::new();
    for row in a.unwrap_or(&[]).iter().chain(b.unwrap_or(&[]).iter()) {
        let Some(id) = row.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
        match by_id.get(id) {
            None => { by_id.insert(id.to_string(), row.clone()); }
            Some(prev) => {
                let rp = status_rank(prev.get("status").and_then(Value::as_str).unwrap_or("complete"));
                let rn = status_rank(row.get("status").and_then(Value::as_str).unwrap_or("complete"));
                let (primary, secondary) = if rn > rp { (row, prev) } else { (prev, row) };
                let mut merged = primary.clone();
                if rn == rp {
                    if let (Some(dst), Some(src)) = (merged.as_object_mut(), secondary.as_object()) {
                        for (k, v) in src {
                            let dst_missing = match dst.get(k) {
                                None | Some(Value::Null) => true,
                                Some(Value::String(s)) => s.trim().is_empty(),
                                _ => false,
                            };
                            let src_present = match v {
                                Value::Null => false,
                                Value::String(s) => !s.trim().is_empty(),
                                _ => true,
                            };
                            if dst_missing && src_present {
                                dst.insert(k.clone(), v.clone());
                            }
                        }
                    }
                }
                let arch_a = prev.get("archivedAt").and_then(Value::as_i64).filter(|&x| x > 0);
                let arch_b = row.get("archivedAt").and_then(Value::as_i64).filter(|&x| x > 0);
                if let Some(arch) = match (arch_a, arch_b) { (Some(x), Some(y)) => Some(x.min(y)), (x, y) => x.or(y) } {
                    if let Some(obj) = merged.as_object_mut() {
                        obj.insert("archivedAt".into(), json!(arch));
                    }
                }
                by_id.insert(id.to_string(), merged);
            }
        }
    }
    let mut out: Vec<Value> = by_id.into_values().collect();
    out.sort_by(|x, y| {
        let ax = x.get("at").and_then(Value::as_i64).unwrap_or(0);
        let ay = y.get("at").and_then(Value::as_i64).unwrap_or(0);
        ay.cmp(&ax).then_with(|| {
            x.get("id").and_then(Value::as_str).unwrap_or("")
                .cmp(y.get("id").and_then(Value::as_str).unwrap_or(""))
        })
    });
    Some(out)
}

fn merge_connected_apps(
    a: Option<&[Value]>,
    b: Option<&[Value]>,
    revoked: &BTreeMap<String, i64>,
) -> Option<Vec<Value>> {
    if a.is_none() && b.is_none() { return None; }
    let mut by_origin: BTreeMap<String, Value> = BTreeMap::new();
    for app in a.unwrap_or(&[]).iter().chain(b.unwrap_or(&[]).iter()) {
        let Some(origin) = app.get("origin").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) else { continue };
        let granted_at = app.get("connectedAt").or_else(|| app.get("approvedAt")).or_else(|| app.get("updatedAt")).and_then(Value::as_i64).unwrap_or(0);
        if let Some(&rev_at) = revoked.get(&origin) {
            if rev_at > 0 && rev_at >= granted_at { continue; }
        }
        let replace = by_origin.get(&origin).is_none_or(|p| {
            let pa = p.get("connectedAt").or_else(|| p.get("approvedAt")).or_else(|| p.get("updatedAt")).and_then(Value::as_i64).unwrap_or(0);
            granted_at > pa
        });
        if replace {
            let mut norm = app.clone();
            if let Some(obj) = norm.as_object_mut() {
                obj.insert("origin".into(), Value::String(origin.clone()));
            }
            by_origin.insert(origin, norm);
        }
    }
    Some(by_origin.into_values().collect())
}

fn merge_auto_pay(
    a: Option<&Map<String, Value>>,
    b: Option<&Map<String, Value>>,
) -> Option<Map<String, Value>> {
    if a.is_none() && b.is_none() { return None; }
    let mut keys: BTreeSet<String> = BTreeSet::new();
    if let Some(m) = a { keys.extend(m.keys().cloned()); }
    if let Some(m) = b { keys.extend(m.keys().cloned()); }
    let mut out = Map::new();
    for k in keys {
        match (a.and_then(|m| m.get(&k)), b.and_then(|m| m.get(&k))) {
            (Some(va), None) => { out.insert(k, va.clone()); }
            (None, Some(vb)) => { out.insert(k, vb.clone()); }
            (Some(va), Some(vb)) => {
                let ta = va.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
                let tb = vb.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
                let pick = if ta > tb { va } else if tb > ta { vb } else if va.get("enabled") == Some(&Value::Bool(false)) { va } else if vb.get("enabled") == Some(&Value::Bool(false)) { vb } else { va };
                out.insert(k, pick.clone());
            }
            (None, None) => {}
        }
    }
    Some(out)
}

fn merge_spending_auth(
    a: Option<&Map<String, Value>>,
    b: Option<&Map<String, Value>>,
    revoked: &BTreeMap<String, i64>,
) -> Option<Map<String, Value>> {
    if a.is_none() && b.is_none() { return None; }
    let mut keys: BTreeSet<String> = BTreeSet::new();
    if let Some(m) = a { keys.extend(m.keys().cloned()); }
    if let Some(m) = b { keys.extend(m.keys().cloned()); }
    let mut out = Map::new();
    for k in keys {
        let chosen = match (a.and_then(|m| m.get(&k)), b.and_then(|m| m.get(&k))) {
            (Some(va), None) => va,
            (None, Some(vb)) => vb,
            (Some(va), Some(vb)) => {
                let ta = va.get("grantedAt").and_then(Value::as_i64).unwrap_or(0);
                let tb = vb.get("grantedAt").and_then(Value::as_i64).unwrap_or(0);
                if tb > ta { vb } else { va }
            }
            (None, None) => continue,
        };
        let gt = chosen.get("grantedAt").and_then(Value::as_i64).unwrap_or(0);
        if let Some(&rev_at) = revoked.get(&k) {
            if rev_at > 0 && rev_at >= gt { continue; }
        }
        out.insert(k, chosen.clone());
    }
    Some(out)
}

fn merge_bsv_receive_addresses(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    if a.is_none() && b.is_none() { return None; }
    let na = a.and_then(|v| v.get("nextIndex")).and_then(Value::as_u64).unwrap_or(0);
    let nb = b.and_then(|v| v.get("nextIndex")).and_then(Value::as_u64).unwrap_or(0);
    let ia = a.and_then(|v| v.get("issuedCount")).and_then(Value::as_u64).unwrap_or(1);
    let ib = b.and_then(|v| v.get("issuedCount")).and_then(Value::as_u64).unwrap_or(1);
    let next_index = na.max(nb);
    let issued_count = ia.max(ib).max(next_index + 1);
    Some(json!({ "nextIndex": next_index, "issuedCount": issued_count }))
}

fn merge_records_by_id(
    a: Option<&[Value]>,
    b: Option<&[Value]>,
    id_fields: &[&str],
    tombstones: Option<&BTreeMap<String, i64>>,
) -> Option<Vec<Value>> {
    if a.is_none() && b.is_none() { return None; }
    let id_of = |v: &Value| -> Option<String> {
        for f in id_fields {
            if let Some(s) = v.get(*f).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
        }
        None
    };
    let mut by_id: BTreeMap<String, Value> = BTreeMap::new();
    for rec in a.unwrap_or(&[]).iter().chain(b.unwrap_or(&[]).iter()) {
        let Some(id) = id_of(rec) else { continue };
        if tombstones.is_some_and(|t| t.contains_key(&id)) { continue; }
        match by_id.get(&id) {
            None => { by_id.insert(id, rec.clone()); }
            Some(prev) => {
                let rp = status_rank(prev.get("status").or_else(|| prev.get("state")).and_then(Value::as_str).unwrap_or(""));
                let rn = status_rank(rec.get("status").or_else(|| rec.get("state")).and_then(Value::as_str).unwrap_or(""));
                let tp = prev.get("updatedAt").or_else(|| prev.get("at")).or_else(|| prev.get("createdAt")).and_then(Value::as_i64).unwrap_or(0);
                let tn = rec.get("updatedAt").or_else(|| rec.get("at")).or_else(|| rec.get("createdAt")).and_then(Value::as_i64).unwrap_or(0);
                if rn > rp || (rn == rp && tn > tp) {
                    by_id.insert(id, rec.clone());
                }
            }
        }
    }
    Some(by_id.into_values().collect())
}

fn merge_public_identities(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    match (a, b) {
        (None, None) => None,
        (Some(x), None) | (None, Some(x)) => Some(x.clone()),
        (Some(va), Some(vb)) => {
            let mut by_ik: BTreeMap<String, Value> = BTreeMap::new();
            for src in [va, vb] {
                if let Some(arr) = src.get("identities").and_then(Value::as_array) {
                    for item in arr {
                        let Some(ik) = item.get("identityKey").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) else { continue };
                        by_ik.entry(ik).and_modify(|prev| {
                            if let (Some(po), Some(no)) = (prev.as_object_mut(), item.as_object()) {
                                for (k, v) in no {
                                    if (k == "sealedKey" || k == "published") && po.contains_key(k) && !po[k].is_null() {
                                        continue;
                                    }
                                    po.insert(k.clone(), v.clone());
                                }
                            }
                        }).or_insert_with(|| item.clone());
                    }
                }
            }
            let pa = va.get("presentedAt").and_then(Value::as_str).unwrap_or("");
            let pb = vb.get("presentedAt").and_then(Value::as_str).unwrap_or("");
            let mut out = if pb > pa { vb.clone() } else { va.clone() };
            if let Some(obj) = out.as_object_mut() {
                obj.insert("identities".into(), Value::Array(by_ik.into_values().collect()));
            }
            Some(out)
        }
    }
}

fn merge_lww_value(a: Option<&Value>, b: Option<&Value>, ts_field: &str) -> Option<Value> {
    match (a, b) {
        (None, None) => None,
        (Some(x), None) | (None, Some(x)) => Some(x.clone()),
        (Some(va), Some(vb)) => {
            let ta = va.get(ts_field).and_then(Value::as_i64).unwrap_or(0);
            let tb = vb.get(ts_field).and_then(Value::as_i64).unwrap_or(0);
            Some(if tb > ta { vb.clone() } else { va.clone() })
        }
    }
}

fn merge_swap_exolix(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    match (a, b) {
        (None, None) => None,
        (Some(Value::Array(la)), Some(Value::Array(lb))) => {
            merge_records_by_id(Some(la.as_slice()), Some(lb.as_slice()), &["id"], None).map(|mut rows| {
                rows.sort_by(|x, y| {
                    let cx = x.get("createdAt").and_then(Value::as_i64).unwrap_or(0);
                    let cy = y.get("createdAt").and_then(Value::as_i64).unwrap_or(0);
                    cy.cmp(&cx)
                });
                rows.truncate(50);
                Value::Array(rows)
            })
        }
        (Some(Value::Array(la)), None) | (None, Some(Value::Array(la))) => Some(Value::Array(la.clone())),
        _ => merge_lww_value(a, b, "updatedAt"),
    }
}

fn profile_has_nonempty_str(v: &Value, key: &str) -> bool {
    v.get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn profile_has_record_image(v: &Value) -> bool {
    v.get("record")
        .and_then(|r| r.get("image"))
        .and_then(Value::as_object)
        .is_some_and(|img| {
            img.get("bytesB64")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
}

/// Copy cached avatar fields (`imageDataUrl` and `record.image`) from `fallback` into `winner`
/// whenever `winner` lacks them (for example when an upload/export copy stripped oversized images).
fn preserve_profile_image_fields(winner: &mut Value, fallback: &Value) {
    let Some(w_obj) = winner.as_object_mut() else {
        return;
    };
    if !w_obj
        .get("imageDataUrl")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        && profile_has_nonempty_str(fallback, "imageDataUrl")
    {
        if let Some(img_url) = fallback.get("imageDataUrl").cloned() {
            w_obj.insert("imageDataUrl".to_string(), img_url);
        }
    }
    if !w_obj
        .get("record")
        .and_then(|r| r.get("image"))
        .and_then(Value::as_object)
        .is_some_and(|img| {
            img.get("bytesB64")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
        && profile_has_record_image(fallback)
    {
        if let Some(fb_img) = fallback.get("record").and_then(|r| r.get("image")).cloned() {
            let rec = w_obj
                .entry("record".to_string())
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if let Some(rec_obj) = rec.as_object_mut() {
                rec_obj.insert("image".to_string(), fb_img);
            }
        }
    }
}

fn merge_own_identity_profile(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    match (a, b) {
        (None, None) => None,
        (Some(x), None) | (None, Some(x)) => Some(x.clone()),
        (Some(va), Some(vb)) => {
            let pick_b = {
                let sa = va.get("issuedAt").and_then(Value::as_str).unwrap_or("");
                let sb = vb.get("issuedAt").and_then(Value::as_str).unwrap_or("");
                if !sa.is_empty() || !sb.is_empty() {
                    sb > sa
                } else {
                    let ta = va.get("issuedAt").and_then(Value::as_i64).unwrap_or(0);
                    let tb = vb.get("issuedAt").and_then(Value::as_i64).unwrap_or(0);
                    tb > ta
                }
            };
            let (mut winner, loser) = if pick_b {
                (vb.clone(), va)
            } else {
                (va.clone(), vb)
            };
            preserve_profile_image_fields(&mut winner, loser);
            Some(winner)
        }
    }
}

fn merge_string_vecs(a: Option<&[String]>, b: Option<&[String]>) -> Option<Vec<String>> {
    if a.is_none() && b.is_none() { return None; }
    let mut set: BTreeSet<String> = BTreeSet::new();
    for s in a.unwrap_or(&[]).iter().chain(b.unwrap_or(&[]).iter()) {
        let t = s.trim();
        if !t.is_empty() { set.insert(t.to_string()); }
    }
    Some(set.into_iter().collect())
}

/// Deterministic CRDT merge of two `AccountMetadataDocument` snapshots.
pub fn merge_account_metadata_documents(
    local: &AccountMetadataDocument,
    remote: &AccountMetadataDocument,
) -> AccountMetadataDocument {
    let mut tombstones = merge_account_tombstones(&local.tombstones, &remote.tombstones);
    let dev_keys = merge_dev_key_ledger_values(
        local.dev_keys.as_ref(),
        remote.dev_keys.as_ref(),
        &tombstones.dev_keys,
    );
    if let Some(rem) = dev_keys.as_ref().and_then(|v| v.get("removed")).and_then(Value::as_object) {
        for (k, v) in rem {
            if let Some(ts) = v.as_i64().filter(|&x| x > 0) {
                tombstones.dev_keys.entry(k.clone()).and_modify(|e| *e = (*e).max(ts)).or_insert(ts);
            }
        }
    }
    let claimed_handle = merge_lww_value(local.claimed_handle.as_ref(), remote.claimed_handle.as_ref(), "claimedAt")
        .and_then(|v| {
            let ts = v.get("claimedAt").and_then(Value::as_i64).unwrap_or(0);
            if tombstones.claimed_handle_cleared_at.is_some_and(|c| c >= ts) {
                Some(Value::Null)
            } else {
                Some(v)
            }
        });
    let claimed_handles = merge_claimed_handles_lists(
        local.claimed_handles.as_deref(),
        remote.claimed_handles.as_deref(),
        local.claimed_handle.as_ref(),
        remote.claimed_handle.as_ref(),
        tombstones.claimed_handle_cleared_at,
    );
    let mut call_history = merge_records_by_id(local.call_history.as_deref(), remote.call_history.as_deref(), &["id"], None);
    if let Some(ref mut calls) = call_history {
        calls.sort_by(|x, y| {
            let sx = x.get("startedAt").and_then(Value::as_i64).unwrap_or(0);
            let sy = y.get("startedAt").and_then(Value::as_i64).unwrap_or(0);
            sy.cmp(&sx)
        });
        calls.truncate(MAX_CALL_RECORDS);
    }
    AccountMetadataDocument {
        v: 1,
        identity_key: local.identity_key.trim().to_ascii_lowercase(),
        chain: local.chain.clone(),
        updated_at: local.updated_at.max(remote.updated_at),
        dev_keys,
        legacy_dev_keys: merge_records_by_id(local.legacy_dev_keys.as_deref(), remote.legacy_dev_keys.as_deref(), &["id"], None),
        private_notes: merge_private_notes(local.private_notes.as_ref(), remote.private_notes.as_ref(), &tombstones.notes),
        friends: merge_friends(local.friends.as_deref(), remote.friends.as_deref(), &tombstones.friends),
        blocked_senders: merge_blocked_senders(local.blocked_senders.as_deref(), remote.blocked_senders.as_deref(), &tombstones.blocked_senders),
        activity: merge_activity(local.activity.as_deref(), remote.activity.as_deref()),
        connected_apps: merge_connected_apps(local.connected_apps.as_deref(), remote.connected_apps.as_deref(), &tombstones.connected_apps),
        auto_pay: merge_auto_pay(local.auto_pay.as_ref(), remote.auto_pay.as_ref()),
        spending_authorization: merge_spending_auth(local.spending_authorization.as_ref(), remote.spending_authorization.as_ref(), &tombstones.spending_authorization),
        public_identities: merge_public_identities(local.public_identities.as_ref(), remote.public_identities.as_ref()),
        own_identity_profile: merge_own_identity_profile(local.own_identity_profile.as_ref(), remote.own_identity_profile.as_ref()),
        claimed_handles,
        claimed_handle,
        cloud_handle: merge_lww_value(local.cloud_handle.as_ref(), remote.cloud_handle.as_ref(), "claimedAt"),
        handle_purchases: merge_records_by_id(local.handle_purchases.as_deref(), remote.handle_purchases.as_deref(), &["orderId", "id"], Some(&tombstones.handle_purchases)),
        messages: merge_records_by_id(local.messages.as_deref(), remote.messages.as_deref(), &["id"], Some(&tombstones.messages)),
        call_history,
        bsv_receive_addresses: merge_bsv_receive_addresses(local.bsv_receive_addresses.as_ref(), remote.bsv_receive_addresses.as_ref()),
        imported_sources: merge_records_by_id(local.imported_sources.as_deref(), remote.imported_sources.as_deref(), &["id"], Some(&tombstones.imported_sources)),
        sealed_imported_sources: merge_sealed_imported_sources(local.sealed_imported_sources.as_ref(), remote.sealed_imported_sources.as_ref(), &tombstones.imported_sources),
        legacy_imports: merge_lww_value(local.legacy_imports.as_ref(), remote.legacy_imports.as_ref(), "updatedAt"),
        market_listing_auths: merge_records_by_id(local.market_listing_auths.as_deref(), remote.market_listing_auths.as_deref(), &["offerOutpoint", "outpoint", "nonce", "id"], Some(&tombstones.listing_authorizations)),
        market_receipts: merge_records_by_id(local.market_receipts.as_deref(), remote.market_receipts.as_deref(), &["id", "txid", "outpoint"], None),
        direct_offers: merge_records_by_id(local.direct_offers.as_deref(), remote.direct_offers.as_deref(), &["id", "offerId", "outpoint"], None),
        swap_custody: merge_lww_value(local.swap_custody.as_ref(), remote.swap_custody.as_ref(), "updatedAt"),
        swap_exolix: merge_swap_exolix(local.swap_exolix.as_ref(), remote.swap_exolix.as_ref()),
        swap_settle: merge_lww_value(local.swap_settle.as_ref(), remote.swap_settle.as_ref(), "updatedAt"),
        arc_usdc_wrap: merge_lww_value(local.arc_usdc_wrap.as_ref(), remote.arc_usdc_wrap.as_ref(), "updatedAt"),
        wallet_config: merge_wallet_config(local.wallet_config.as_ref(), remote.wallet_config.as_ref()),
        certificates: merge_records_by_id(local.certificates.as_deref(), remote.certificates.as_deref(), &["serialNumber", "id"], None),
        relinquished: merge_string_vecs(local.relinquished.as_deref(), remote.relinquished.as_deref()),
        verifier_version: match (local.verifier_version, remote.verifier_version) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        },
        proven_items: merge_proven_items_monotonic(local.proven_items.as_deref(), remote.proven_items.as_deref()),
        origin_commitments: merge_string_vecs(local.origin_commitments.as_deref(), remote.origin_commitments.as_deref()),
        validated_tokens: merge_validated_tokens_monotonic(local.validated_tokens.as_deref(), remote.validated_tokens.as_deref()),
        tombstones,
    }
}

/// Monotonic grow-only merge of compact BRC-150 `proven_brc150` verdict outcomes.
/// Requires non-empty `outpoint` and `originOutpoint`; never downgrades an existing verdict.
fn merge_proven_items_monotonic(a: Option<&[Value]>, b: Option<&[Value]>) -> Option<Vec<Value>> {
    if a.is_none() && b.is_none() {
        return None;
    }
    let mut by_outpoint: BTreeMap<String, Value> = BTreeMap::new();
    for row in a.into_iter().flatten().chain(b.into_iter().flatten()) {
        let Some(obj) = row.as_object() else { continue; };
        let outpoint = obj.get("outpoint").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase().replace('_', ".");
        let origin = obj.get("originOutpoint").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
        if outpoint.is_empty() || origin.is_empty() {
            continue;
        }
        let incoming_ts = obj.get("verifiedAtMs").and_then(Value::as_i64).unwrap_or(0);
        match by_outpoint.get(&outpoint) {
            Some(existing) => {
                let cur_ts = existing.get("verifiedAtMs").and_then(Value::as_i64).unwrap_or(0);
                if incoming_ts < cur_ts && cur_ts > 0 {
                    continue;
                }
                if incoming_ts == cur_ts {
                    continue;
                }
                by_outpoint.insert(outpoint, row.clone());
            }
            None => {
                by_outpoint.insert(outpoint, row.clone());
            }
        }
    }
    Some(by_outpoint.into_values().collect())
}

/// Monotonic grow-only merge of validated BNT/IPT token verdicts keyed by `(assetId, txid)`.
fn merge_validated_tokens_monotonic(a: Option<&[Value]>, b: Option<&[Value]>) -> Option<Vec<Value>> {
    if a.is_none() && b.is_none() {
        return None;
    }
    let mut by_key: BTreeMap<(String, String), Value> = BTreeMap::new();
    for row in a.into_iter().flatten().chain(b.into_iter().flatten()) {
        let Some(obj) = row.as_object() else { continue; };
        let asset = obj.get("assetId").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
        let txid = obj.get("txid").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
        if asset.is_empty() || txid.len() != 64 || !txid.bytes().all(|ch| ch.is_ascii_hexdigit()) {
            continue;
        }
        let incoming_ts = obj.get("verifiedAtMs").and_then(Value::as_i64).unwrap_or(0);
        let key = (asset, txid);
        match by_key.get(&key) {
            Some(existing) => {
                let cur_ts = existing.get("verifiedAtMs").and_then(Value::as_i64).unwrap_or(0);
                if incoming_ts > cur_ts {
                    by_key.insert(key, row.clone());
                }
            }
            None => {
                by_key.insert(key, row.clone());
            }
        }
    }
    Some(by_key.into_values().collect())
}

/// Export compact proven BRC-150 items and validated BNT/IPT tokens from `AccountStore`
/// into `doc` for same-vault cross-device replication (never carries raw BEEF).
pub fn export_proven_verdicts_from_store(
    store: &handcash_storage::AccountStore,
    doc: &mut AccountMetadataDocument,
) -> Result<(), String> {
    let items = store.export_proven_items().map_err(|e| e.to_string())?;
    let tokens = store.export_validated_tokens().map_err(|e| e.to_string())?;
    if !items.is_empty() || !tokens.is_empty() {
        doc.verifier_version = Some(VERIFIER_VERSION);
    }
    if !items.is_empty() {
        let mut commitments: BTreeSet<String> = doc
            .origin_commitments
            .iter()
            .flatten()
            .cloned()
            .collect();
        let mut vals = Vec::with_capacity(items.len());
        for it in items {
            if !it.origin_outpoint.trim().is_empty() {
                commitments.insert(it.origin_outpoint.trim().to_ascii_lowercase());
            }
            if let Ok(v) = serde_json::to_value(it) {
                vals.push(v);
            }
        }
        doc.proven_items = Some(vals);
        doc.origin_commitments = Some(commitments.into_iter().collect());
    }
    if !tokens.is_empty() {
        let vals = tokens
            .into_iter()
            .filter_map(|t| serde_json::to_value(t).ok())
            .collect();
        doc.validated_tokens = Some(vals);
    }
    Ok(())
}

/// Apply replicated proven item/token verdicts from a same-vault sibling device.
/// Skips rows when `verifier_version` is older than `VERIFIER_VERSION` (fail-closed).
pub fn apply_replicated_verdicts_to_store(
    store: &handcash_storage::AccountStore,
    doc: &AccountMetadataDocument,
    now_ms_val: i64,
) -> Result<(usize, usize), String> {
    if doc.verifier_version.unwrap_or(0) < VERIFIER_VERSION {
        return Ok((0, 0));
    }
    let items: Vec<handcash_storage::store::ReplicatedProvenItem> = doc
        .proven_items
        .iter()
        .flatten()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();
    let tokens: Vec<handcash_storage::store::ReplicatedValidatedToken> = doc
        .validated_tokens
        .iter()
        .flatten()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();
    let applied_items = store
        .apply_replicated_proven_items(&items, now_ms_val)
        .map_err(|e| e.to_string())?;
    let applied_tokens = store
        .apply_replicated_validated_tokens(&tokens, now_ms_val)
        .map_err(|e| e.to_string())?;
    Ok((applied_items, applied_tokens))
}

/// Optional vault-signed CAS head pointer manifest stored beside `wallet.brc39`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadPointerManifest {
    pub v: u8,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_hash: Option<String>,
    pub snapshot_sha256: String,
    pub meta_root: String,
    pub exported_at: i64,
    pub identity_key: String,
    pub sig: String,
}

pub fn head_pointer_object_url(history_base: &str, identity_key: &str) -> String {
    let ik = identity_key.trim().to_ascii_lowercase();
    format!("{}/v1/wallets/{ik}/{HEAD_POINTER_OBJECT}", history_base.trim_end_matches('/'))
}

pub fn head_pointer_signing_payload(manifest: &HeadPointerManifest) -> Vec<u8> {
    format!(
        "hc-wallet-head-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        manifest.v,
        manifest.seq,
        manifest.prev_hash.as_deref().unwrap_or(""),
        manifest.snapshot_sha256,
        manifest.meta_root,
        manifest.exported_at,
        manifest.identity_key.trim().to_ascii_lowercase(),
    )
    .into_bytes()
}

/// Cheap signed GET probe for the optional CAS head pointer manifest.
/// Returns `Ok(None)` on `404`/`405`/`501` so older hosts fall back cleanly to `ETag` + `If-Match`.
pub async fn fetch_head_pointer_with_base(
    history_base: &str,
    key: &SecretKeyBytes,
    identity_key: &str,
) -> Result<Option<(HeadPointerManifest, Option<String>)>, String> {
    let ik = identity_key.trim().to_ascii_lowercase();
    let url = head_pointer_object_url(history_base, &ik);
    let client = crate::native_services::shared_http_client()?;
    let headers = signed_identity_request_headers(key, "history", "GET", &url, "", &[], now_ms(), "", "", "")?;
    let mut req = client.get(&url).timeout(Duration::from_secs(6));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.map_err(|e| format!("wallet-head GET failed: {e}"))?;
    let status = resp.status().as_u16();
    if matches!(status, 404 | 405 | 501) {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("wallet-head GET returned HTTP {status}"));
    }
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let manifest: HeadPointerManifest = resp
        .json()
        .await
        .map_err(|e| format!("wallet-head parse failed: {e}"))?;
    crate::native_services::check_version_compat(1, 1, manifest.v as u64, None)
        .map_err(|e| e.message("wallet head pointer"))?;
    if !manifest.identity_key.eq_ignore_ascii_case(&ik) {
        return Ok(None);
    }
    Ok(Some((manifest, etag)))
}

fn merge_claimed_handles_lists(
    local_list: Option<&[Value]>,
    remote_list: Option<&[Value]>,
    local_single: Option<&Value>,
    remote_single: Option<&Value>,
    cleared_at: Option<i64>,
) -> Option<Vec<Value>> {
    let mut by_handle: BTreeMap<String, Value> = BTreeMap::new();
    let mut consider = |v: &Value| {
        let Some(obj) = v.as_object() else { return; };
        let Some(raw_h) = obj.get("handle").and_then(Value::as_str) else { return; };
        let norm = raw_h.trim().trim_start_matches(['$', '@']).to_ascii_lowercase();
        if norm.is_empty() { return; }
        let ts = obj.get("claimedAt").and_then(Value::as_i64).unwrap_or(0);
        if cleared_at.is_some_and(|c| c >= ts) { return; }
        match by_handle.get(&norm) {
            None => {
                by_handle.insert(norm, v.clone());
            }
            Some(prev) => {
                let prev_ts = prev.get("claimedAt").and_then(Value::as_i64).unwrap_or(0);
                let (mut winner, loser) = if ts > prev_ts || (ts == prev_ts && canonical_json(v) > canonical_json(prev)) {
                    (v.clone(), prev)
                } else {
                    (prev.clone(), v)
                };
                if let Some(w_obj) = winner.as_object_mut() {
                    if w_obj.get("ipt").is_none_or(Value::is_null) {
                        if let Some(ipt) = loser.get("ipt").filter(|x| x.is_object()) {
                            w_obj.insert("ipt".into(), ipt.clone());
                        }
                    }
                    if w_obj.get("certificate").is_none_or(Value::is_null) {
                        if let Some(cert) = loser.get("certificate").filter(|x| x.is_object()) {
                            w_obj.insert("certificate".into(), cert.clone());
                        }
                    }
                }
                by_handle.insert(norm, winner);
            }
        }
    };
    if let Some(list) = local_list { for item in list { consider(item); } }
    if let Some(list) = remote_list { for item in list { consider(item); } }
    if let Some(single) = local_single { consider(single); }
    if let Some(single) = remote_single { consider(single); }
    if by_handle.is_empty() {
        if local_list.is_some() || remote_list.is_some() { Some(Vec::new()) } else { None }
    } else {
        let mut out: Vec<Value> = by_handle.into_values().collect();
        out.sort_by(|a, b| {
            let ha = a.get("handle").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            let hb = b.get("handle").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            ha.cmp(&hb)
        });
        Some(out)
    }
}

/// Deterministic CRDT merge of two `VaultMetadataDocument` snapshots.
pub fn merge_vault_metadata_documents(
    local: &VaultMetadataDocument,
    remote: &VaultMetadataDocument,
) -> VaultMetadataDocument {
    let tombstones = VaultMetaTombstones {
        v: 1,
        added_devices: merge_ts_map(&local.tombstones.added_devices, &remote.tombstones.added_devices),
        email_recovery_revoked_at: match (local.tombstones.email_recovery_revoked_at, remote.tombstones.email_recovery_revoked_at) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (x, y) => x.or(y),
        },
        accepted_coins_updated_at: match (local.tombstones.accepted_coins_updated_at, remote.tombstones.accepted_coins_updated_at) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (x, y) => x.or(y),
        },
    };

    let mut by_idx: BTreeMap<u32, VaultAccountDirectoryEntry> = BTreeMap::new();
    for acc in local.accounts.iter().chain(remote.accounts.iter()) {
        let ik = acc.identity_key.trim().to_ascii_lowercase();
        if ik.is_empty() { continue; }
        by_idx
            .entry(acc.index)
            .and_modify(|prev| {
                let pt = prev.name_updated_at.unwrap_or(0);
                let nt = acc.name_updated_at.unwrap_or(0);
                if nt > pt || (nt == pt && acc.name > prev.name) {
                    prev.name = acc.name.clone();
                    prev.name_updated_at = Some(nt.max(pt)).filter(|&v| v > 0);
                }
            })
            .or_insert_with(|| VaultAccountDirectoryEntry {
                index: acc.index,
                name: acc.name.clone(),
                name_updated_at: acc.name_updated_at,
                identity_key: ik,
            });
    }

    let gifted_accounts: Vec<String> = local
        .gifted_accounts
        .iter()
        .chain(remote.gifted_accounts.iter())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let backup_confirmed = local.backup_confirmed || remote.backup_confirmed;
    let history_backup_confirmed = local.history_backup_confirmed || remote.history_backup_confirmed;
    let backup_deferred = !backup_confirmed && (local.backup_deferred || remote.backup_deferred);
    let backup_formats_saved: Vec<String> = local
        .backup_formats_saved
        .iter()
        .chain(remote.backup_formats_saved.iter())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let email_recovery = merge_lww_value(local.email_recovery.as_ref(), remote.email_recovery.as_ref(), "enrolledAt")
        .map(|v| {
            let ts = v.get("enrolledAt").and_then(Value::as_i64).unwrap_or(0);
            if tombstones.email_recovery_revoked_at.is_some_and(|r| r >= ts) { Value::Null } else { v }
        });
    let email_enrollment = merge_lww_value(local.email_enrollment.as_ref(), remote.email_enrollment.as_ref(), "enrolledAt");

    let accepted_coins = match (&local.accepted_coins, &remote.accepted_coins) {
        (None, None) => None,
        (Some(a), None) => Some(a.clone()),
        (None, Some(b)) => Some(b.clone()),
        (Some(a), Some(b)) => {
            let ta = local.tombstones.accepted_coins_updated_at.unwrap_or(0);
            let tb = remote.tombstones.accepted_coins_updated_at.unwrap_or(0);
            if tb > ta { Some(b.clone()) }
            else if ta > tb { Some(a.clone()) }
            else if a == "all" || b == "all" { Some("all".into()) }
            else { Some(a.clone()) }
        }
    };

    VaultMetadataDocument {
        v: 1,
        master_identity_key: local.master_identity_key.trim().to_ascii_lowercase(),
        updated_at: local.updated_at.max(remote.updated_at),
        tombstones,
        accounts: by_idx.into_values().collect(),
        gifted_accounts,
        backup_confirmed,
        history_backup_confirmed,
        backup_deferred,
        backup_formats_saved,
        email_recovery,
        email_enrollment,
        accepted_coins,
    }
}

// ── Export / Import against Rust DurableStore ───────────────────────────────

fn read_json_value(durable: &DurableStore, key: &str) -> Option<Value> {
    durable.get(key).and_then(|s| serde_json::from_str(&s).ok())
}

fn read_json_vec(durable: &DurableStore, key: &str) -> Option<Vec<Value>> {
    read_json_value(durable, key).and_then(|v| match v {
        Value::Array(arr) => Some(arr),
        Value::Object(mut obj) => obj.remove("data").and_then(|d| d.as_array().cloned()),
        _ => None,
    })
}

fn read_json_map(durable: &DurableStore, key: &str) -> Option<Map<String, Value>> {
    read_json_value(durable, key).and_then(|v| v.as_object().cloned())
}

pub fn export_account_metadata(
    durable: &DurableStore,
    chain: &str,
    account_index: u32,
    identity_key: &str,
) -> AccountMetadataDocument {
    let ik = identity_key.trim().to_ascii_lowercase();
    let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
    let k = |base: &str| account_scoped_key(base, ch, account_index, &ik);
    let mut tombstones: AccountMetaTombstones = read_json_value(durable, &k(KEY_ACCOUNT_TOMBSTONES))
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    tombstones.v = 1;
    let dev_keys = read_json_value(durable, &k(KEY_DEV_KEYS));
    if let Some(rem) = dev_keys.as_ref().and_then(|v| v.get("removed")).and_then(Value::as_object) {
        for (n, ts) in rem {
            if let Some(t) = ts.as_i64().filter(|&x| x > 0) {
                tombstones.dev_keys.entry(n.clone()).and_modify(|e| *e = (*e).max(t)).or_insert(t);
            }
        }
    }
    let bsv_recv_key = format!("{KEY_BSV_RECEIVE_ADDRESSES}:{ch}:{ik}");
    let spending_key = format!("{KEY_SPENDING_AUTH_PREFIX}{ch}:{account_index}:{ik}");
    let pub_id_key = format!("{KEY_PUBLIC_IDENTITIES_PREFIX}{ch}:{account_index}:{ik}");
    let msg_key = format!("{KEY_MESSAGES_PREFIX}{ch}:{account_index}:{ik}");
    let cert_key = format!("{KEY_CERTIFICATES_PREFIX}{ik}");
    let relinq_key = format!("{KEY_RELINQUISHED_PREFIX}{ik}");
    let relinquished = read_json_value(durable, &relinq_key)
        .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(ToString::to_string)).collect()));
    let claimed_handles = read_json_vec(durable, &k(KEY_CLAIMED_HANDLES));
    let claimed = read_json_value(durable, &k(KEY_CLAIMED_HANDLE))
        .or_else(|| read_json_value(durable, &k(KEY_LEGACY_CLAIMED_HANDLE)));
    let wallet_config = read_json_value(durable, &k(KEY_WALLET_CONFIG))
        .or_else(|| read_json_value(durable, &k(KEY_WALLET_CONFIG_SHORT)))
        .or_else(|| read_json_value(durable, KEY_WALLET_CONFIG))
        .or_else(|| {
            read_json_value(durable, &vault_scoped_key(KEY_HISTORY_BACKUP, ch, &ik))
                .or_else(|| read_json_value(durable, &k(KEY_HISTORY_BACKUP)))
                .or_else(|| read_json_value(durable, KEY_HISTORY_BACKUP))
                .and_then(|v| synthesize_wallet_config_from_history_backup(&v))
        });
    let raw_import_sources = read_json_value(durable, &k(KEY_IMPORT_SOURCES))
        .or_else(|| read_json_value(durable, &format!("{KEY_IMPORT_SOURCES}:{ik}")))
        .or_else(|| {
            if account_index == 0 {
                read_json_value(durable, KEY_IMPORT_SOURCES)
            } else {
                None
            }
        });
    let (imported_sources, sealed_imported_sources) = match raw_import_sources {
        Some(Value::Array(arr)) => (Some(arr), None),
        Some(val @ Value::Object(_))
            if (val.get("v").and_then(Value::as_u64) == Some(2) && val.get("sources").and_then(Value::as_array).is_some())
                || (val.get("v").and_then(Value::as_u64) == Some(1) && val.get("iv").and_then(Value::as_str).is_some() && val.get("ct").and_then(Value::as_str).is_some()) =>
        {
            (None, Some(val))
        }
        _ => (None, None),
    };
    let legacy_imports = read_json_value(durable, &format!("{KEY_LEGACY_IMPORTS}::{ik}::{ch}"))
        .or_else(|| read_json_value(durable, &k(KEY_LEGACY_IMPORTS)));
    let private_notes = merge_private_notes(
        read_json_value(durable, &k(KEY_PRIVATE_NOTES)).as_ref(),
        None,
        &tombstones.notes,
    );
    let public_identities = read_json_value(durable, &pub_id_key);
    let presented_ik = public_identities
        .as_ref()
        .and_then(|v| v.get("presented").and_then(Value::as_str))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ik.clone());
    let own_identity_profile = read_json_value(durable, &format!("handcash.identityProfiles.v1:{ch}:{presented_ik}"))
        .or_else(|| read_json_value(durable, &format!("handcash.identityProfiles.v1:{ch}:{ik}")))
        .map(|mut prof| {
            if let Some(obj) = prof.as_object_mut() {
                obj.entry("targetIdentityKey".to_string()).or_insert_with(|| Value::String(presented_ik.clone()));
            }
            if serde_json::to_string(&prof).map(|s| s.len()).unwrap_or(0) > 256 * 1024 {
                if let Some(obj) = prof.as_object_mut() {
                    obj.remove("imageDataUrl");
                    if let Some(rec) = obj.get_mut("record").and_then(Value::as_object_mut) {
                        rec.remove("image");
                    }
                }
            }
            prof
        });

    AccountMetadataDocument {
        v: 1,
        identity_key: ik.clone(),
        chain: ch.to_string(),
        updated_at: now_ms(),
        tombstones,
        dev_keys,
        legacy_dev_keys: read_json_vec(durable, &k(KEY_LEGACY_DEV_KEYS)),
        private_notes,
        friends: read_json_vec(durable, &k(KEY_FRIENDS))
            .or_else(|| read_json_vec(durable, &format!("{KEY_FRIENDS}:{ch}:{ik}"))),
        blocked_senders: read_json_vec(durable, &k(KEY_BLOCKED_SENDERS)),
        activity: read_json_vec(durable, &k(KEY_ACTIVITY))
            .or_else(|| read_json_vec(durable, &format!("{KEY_ACTIVITY}:{ch}:{ik}"))),
        connected_apps: read_json_vec(durable, &k(KEY_CONNECTED_APPS))
            .or_else(|| read_json_vec(durable, &format!("{KEY_CONNECTED_APPS}:{ch}:{ik}"))),
        auto_pay: read_json_map(durable, &k(KEY_AUTO_PAY))
            .or_else(|| read_json_map(durable, &format!("{KEY_AUTO_PAY}:{ch}:{ik}"))),
        spending_authorization: read_json_map(durable, &spending_key),
        public_identities,
        own_identity_profile,
        claimed_handles,
        claimed_handle: claimed,
        cloud_handle: read_json_value(durable, &k(KEY_CLOUD_HANDLE)),
        handle_purchases: read_json_vec(durable, &k(KEY_HANDLE_PURCHASES)),
        messages: read_json_vec(durable, &msg_key),
        call_history: read_json_vec(durable, &k(KEY_CALL_HISTORY)),
        bsv_receive_addresses: read_json_value(durable, &bsv_recv_key),
        imported_sources,
        sealed_imported_sources,
        legacy_imports,
        market_listing_auths: read_json_vec(durable, &k(KEY_MARKET_LISTING_AUTHS)),
        market_receipts: read_json_vec(durable, &k(KEY_MARKET_RECEIPTS)),
        direct_offers: read_json_vec(durable, &k(KEY_DIRECT_OFFERS)),
        swap_custody: read_json_value(durable, &k(KEY_SWAP_CUSTODY)),
        swap_exolix: read_json_value(durable, &k(KEY_SWAP_EXOLIX))
            .or_else(|| read_json_value(durable, &format!("{KEY_SWAP_EXOLIX}:{ch}:{account_index}:{ik}"))),
        swap_settle: read_json_value(durable, &k(KEY_SWAP_SETTLE)),
        arc_usdc_wrap: read_json_value(durable, &k(KEY_ARC_USDC_WRAP)),
        wallet_config,
        certificates: read_json_vec(durable, &cert_key),
        relinquished,
        verifier_version: None,
        proven_items: None,
        origin_commitments: None,
        validated_tokens: None,
    }
}

pub fn import_account_metadata(
    durable: &DurableStore,
    chain: &str,
    account_index: u32,
    identity_key: &str,
    incoming: &AccountMetadataDocument,
) -> Result<(AccountMetadataDocument, bool), String> {
    let ik = identity_key.trim().to_ascii_lowercase();
    let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
    crate::native_services::check_version_compat(1, 1, incoming.v as u64, None)
        .map_err(|e| e.message("account metadata"))?;
    if !incoming.identity_key.trim().eq_ignore_ascii_case(&ik) {
        return Err("account metadata belongs to another identity".into());
    }
    if !incoming.chain.trim().eq_ignore_ascii_case(ch) {
        return Err("account metadata belongs to another chain".into());
    }
    let local = export_account_metadata(durable, ch, account_index, &ik);
    let before = account_metadata_root(&local);
    let merged = merge_account_metadata_documents(&local, incoming);
    let after = account_metadata_root(&merged);
    if before == after {
        return Ok((merged, false));
    }

    let k = |base: &str| account_scoped_key(base, ch, account_index, &ik);
    let write_val = |key: &str, v: &Value| {
        if let Ok(s) = serde_json::to_string(v) {
            let _ = durable.try_set(key, &s, false);
        }
    };
    if let Ok(ts_json) = serde_json::to_string(&merged.tombstones) {
        let _ = durable.try_set(&k(KEY_ACCOUNT_TOMBSTONES), &ts_json, false);
    }
    if let Some(ref v) = merged.dev_keys { write_val(&k(KEY_DEV_KEYS), v); }
    if let Some(ref v) = merged.legacy_dev_keys { write_val(&k(KEY_LEGACY_DEV_KEYS), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.private_notes { write_val(&k(KEY_PRIVATE_NOTES), v); }
    if let Some(ref v) = merged.friends { write_val(&k(KEY_FRIENDS), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.blocked_senders { write_val(&k(KEY_BLOCKED_SENDERS), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.activity { write_val(&k(KEY_ACTIVITY), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.connected_apps { write_val(&k(KEY_CONNECTED_APPS), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.auto_pay { write_val(&k(KEY_AUTO_PAY), &Value::Object(v.clone())); }
    if let Some(ref v) = merged.spending_authorization {
        write_val(&format!("{KEY_SPENDING_AUTH_PREFIX}{ch}:{account_index}:{ik}"), &Value::Object(v.clone()));
    }
    if let Some(ref v) = merged.public_identities {
        write_val(&format!("{KEY_PUBLIC_IDENTITIES_PREFIX}{ch}:{account_index}:{ik}"), v);
    }
    if let Some(ref prof) = merged.own_identity_profile {
        let target_ik = prof
            .get("targetIdentityKey")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                merged
                    .public_identities
                    .as_ref()
                    .and_then(|pi| pi.get("presented").and_then(Value::as_str))
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| ik.clone());
        let profile_key = format!("handcash.identityProfiles.v1:{ch}:{target_ik}");
        // Never let an image-stripped export/remote copy wipe a locally cached avatar.
        let existing_local = read_json_value(durable, &profile_key);
        let mut to_write = prof.clone();
        if let Some(ref existing) = existing_local {
            preserve_profile_image_fields(&mut to_write, existing);
        }
        if existing_local.as_ref() != Some(&to_write) {
            write_val(&profile_key, &to_write);
        }
        let idx_key = format!("handcash.identityProfiles.v1:{ch}");
        let mut idx_val = read_json_value(durable, &idx_key)
            .unwrap_or_else(|| json!({ "version": 1, "entries": [] }));
        if let Some(entries) = idx_val.get_mut("entries").and_then(Value::as_array_mut) {
            entries.retain(|e| e.get("identityKey").and_then(Value::as_str) != Some(target_ik.as_str()));
            entries.push(json!({
                "identityKey": target_ik,
                "storedAt": now_ms(),
                "pinned": true,
            }));
        }
        write_val(&idx_key, &idx_val);
    }
    if let Some(ref v) = merged.claimed_handles { write_val(&k(KEY_CLAIMED_HANDLES), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.claimed_handle { write_val(&k(KEY_CLAIMED_HANDLE), v); }
    if let Some(ref v) = merged.cloud_handle { write_val(&k(KEY_CLOUD_HANDLE), v); }
    if let Some(ref v) = merged.handle_purchases { write_val(&k(KEY_HANDLE_PURCHASES), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.messages {
        write_val(&format!("{KEY_MESSAGES_PREFIX}{ch}:{account_index}:{ik}"), &json!({ "v": 1, "data": v }));
    }
    if let Some(ref v) = merged.call_history { write_val(&k(KEY_CALL_HISTORY), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.bsv_receive_addresses {
        write_val(&format!("{KEY_BSV_RECEIVE_ADDRESSES}:{ch}:{ik}"), v);
    }
    if let Some(ref v) = merged.sealed_imported_sources {
        write_val(&k(KEY_IMPORT_SOURCES), v);
    } else if let Some(ref v) = merged.imported_sources {
        write_val(&k(KEY_IMPORT_SOURCES), &Value::Array(v.clone()));
    }
    if let Some(ref v) = merged.legacy_imports {
        write_val(&k(KEY_LEGACY_IMPORTS), v);
        write_val(&format!("{KEY_LEGACY_IMPORTS}::{ik}::{ch}"), v);
    }
    if let Some(ref v) = merged.market_listing_auths { write_val(&k(KEY_MARKET_LISTING_AUTHS), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.market_receipts { write_val(&k(KEY_MARKET_RECEIPTS), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.direct_offers { write_val(&k(KEY_DIRECT_OFFERS), &Value::Array(v.clone())); }
    if let Some(ref v) = merged.swap_custody { write_val(&k(KEY_SWAP_CUSTODY), v); }
    if let Some(ref v) = merged.swap_exolix { write_val(&k(KEY_SWAP_EXOLIX), v); }
    if let Some(ref v) = merged.swap_settle { write_val(&k(KEY_SWAP_SETTLE), v); }
    if let Some(ref v) = merged.arc_usdc_wrap { write_val(&k(KEY_ARC_USDC_WRAP), v); }
    if let Some(ref v) = merged.wallet_config {
        write_val(&k(KEY_WALLET_CONFIG), v);
        write_val(KEY_WALLET_CONFIG, v);
        hydrate_history_backup_from_wallet_config(durable, ch, account_index, &ik, None, v);
    }
    if let Some(ref v) = merged.certificates {
        write_val(&format!("{KEY_CERTIFICATES_PREFIX}{ik}"), &Value::Array(v.clone()));
    }
    if let Some(ref v) = merged.relinquished {
        write_val(&format!("{KEY_RELINQUISHED_PREFIX}{ik}"), &json!(v));
    }
    Ok((merged, true))
}

pub fn export_vault_metadata(
    durable: &DurableStore,
    master_identity_key: &str,
    chain: &str,
) -> VaultMetadataDocument {
    let master = master_identity_key.trim().to_ascii_lowercase();
    let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
    let vk = |base: &str| vault_scoped_key(base, ch, &master);
    let mut tombstones: VaultMetaTombstones = read_json_value(durable, &vk(KEY_VAULT_TOMBSTONES))
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    tombstones.v = 1;

    let va_key = format!("{KEY_VAULT_ACCOUNTS_PREFIX}{master}");
    let accounts: Vec<VaultAccountDirectoryEntry> = read_json_value(durable, &va_key)
        .and_then(|v| v.get("accounts").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| {
            let index = a.get("index").and_then(Value::as_u64)? as u32;
            let name = a.get("name").and_then(Value::as_str)?.to_string();
            let identity_key = a.get("identityKey").and_then(Value::as_str)?.trim().to_ascii_lowercase();
            let name_updated_at = a.get("nameUpdatedAt").and_then(Value::as_i64);
            Some(VaultAccountDirectoryEntry { index, name, name_updated_at, identity_key })
        })
        .collect();

    let gifted_accounts: Vec<String> = read_json_value(durable, KEY_ACCOUNT_SEND_GIFTED)
        .and_then(|v| v.get("byVault").and_then(|b| b.get(&master)).and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(|s| s.trim().to_ascii_lowercase()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let backup_confirmed = durable.get(&vk(KEY_BACKUP_CONFIRMED)).as_deref() == Some("1");
    let history_backup_confirmed = durable.get(&vk(KEY_HISTORY_BACKUP_CONFIRMED)).as_deref() == Some("1");
    let backup_deferred = !backup_confirmed && durable.get(&vk(KEY_BACKUP_DEFERRED)).as_deref() == Some("1");
    let backup_formats_saved: Vec<String> = read_json_value(durable, &vk(KEY_BACKUP_FORMATS_SAVED))
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(ToString::to_string))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let email_recovery = read_json_value(durable, &vk(KEY_EMAIL_RECOVERY));
    let email_enrollment = read_json_value(durable, &vk(KEY_EMAIL_ENROLLMENT));
    let accepted_coins = durable.get(KEY_ACCEPTED_COINS).filter(|s| s == "bitcoin" || s == "all");

    VaultMetadataDocument {
        v: 1,
        master_identity_key: master,
        updated_at: now_ms(),
        tombstones,
        accounts,
        gifted_accounts,
        backup_confirmed,
        history_backup_confirmed,
        backup_deferred,
        backup_formats_saved,
        email_recovery,
        email_enrollment,
        accepted_coins,
    }
}

pub fn import_vault_metadata(
    durable: &DurableStore,
    master_identity_key: &str,
    chain: &str,
    incoming: &VaultMetadataDocument,
) -> Result<(VaultMetadataDocument, bool), String> {
    let master = master_identity_key.trim().to_ascii_lowercase();
    let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
    crate::native_services::check_version_compat(1, 1, incoming.v as u64, None)
        .map_err(|e| e.message("vault metadata"))?;
    if !incoming.master_identity_key.trim().eq_ignore_ascii_case(&master) {
        return Err("vault metadata belongs to another vault".into());
    }
    let local = export_vault_metadata(durable, &master, ch);
    let before = vault_metadata_root(&local);
    let merged = merge_vault_metadata_documents(&local, incoming);
    let after = vault_metadata_root(&merged);
    if before == after {
        return Ok((merged, false));
    }
    let vk = |base: &str| vault_scoped_key(base, ch, &master);
    if let Ok(ts_json) = serde_json::to_string(&merged.tombstones) {
        let _ = durable.try_set(&vk(KEY_VAULT_TOMBSTONES), &ts_json, false);
    }

    // Directory merge into vault-accounts WITHOUT ever overwriting local holding state.
    if !merged.accounts.is_empty() {
        let va_key = format!("{KEY_VAULT_ACCOUNTS_PREFIX}{master}");
        let existing = read_json_value(durable, &va_key);
        let existing_accounts = existing
            .as_ref()
            .and_then(|v| v.get("accounts").and_then(Value::as_array).cloned())
            .unwrap_or_default();
        let mut by_idx: BTreeMap<u32, Value> = BTreeMap::new();
        for row in existing_accounts {
            if let Some(idx) = row.get("index").and_then(Value::as_u64) {
                by_idx.insert(idx as u32, row);
            }
        }
        let next_accounts: Vec<Value> = merged
            .accounts
            .iter()
            .map(|dir| {
                if let Some(prev) = by_idx.get(&dir.index) {
                    let mut updated = prev.clone();
                    if let Some(obj) = updated.as_object_mut() {
                        obj.insert("name".into(), Value::String(dir.name.clone()));
                        if let Some(t) = dir.name_updated_at {
                            obj.insert("nameUpdatedAt".into(), json!(t));
                        }
                    }
                    updated
                } else {
                    // Newly discovered account index: NEVER claim local holding 'here'.
                    let mut obj = Map::new();
                    obj.insert("index".into(), json!(dir.index));
                    obj.insert("name".into(), Value::String(dir.name.clone()));
                    if let Some(t) = dir.name_updated_at {
                        obj.insert("nameUpdatedAt".into(), json!(t));
                    }
                    obj.insert("identityKey".into(), Value::String(dir.identity_key.clone()));
                    obj.insert("holding".into(), json!({ "kind": "elsewhere", "deviceId": null, "seq": 0 }));
                    Value::Object(obj)
                }
            })
            .collect();
        let active_index = existing
            .as_ref()
            .and_then(|v| v.get("activeIndex").and_then(Value::as_u64))
            .unwrap_or(0);
        let mut store_obj = existing.and_then(|v| v.as_object().cloned()).unwrap_or_default();
        store_obj.insert("version".into(), json!(1));
        store_obj.insert("masterIdentityKey".into(), Value::String(master.clone()));
        store_obj.insert("activeIndex".into(), json!(active_index));
        store_obj.insert("accounts".into(), Value::Array(next_accounts));
        if let Ok(s) = serde_json::to_string(&Value::Object(store_obj)) {
            let _ = durable.try_set(&va_key, &s, false);
        }
    }

    if !merged.gifted_accounts.is_empty() {
        let mut g = read_json_value(durable, KEY_ACCOUNT_SEND_GIFTED)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        g.insert("v".into(), json!(1));
        let mut by_vault = g
            .remove("byVault")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        by_vault.insert(master.clone(), json!(merged.gifted_accounts));
        g.insert("byVault".into(), Value::Object(by_vault));
        if let Ok(s) = serde_json::to_string(&Value::Object(g)) {
            let _ = durable.try_set(KEY_ACCOUNT_SEND_GIFTED, &s, false);
        }
    }

    if merged.backup_confirmed {
        let _ = durable.try_set(&vk(KEY_BACKUP_CONFIRMED), "1", false);
        let _ = durable.remove(&vk(KEY_BACKUP_DEFERRED));
    } else if merged.backup_deferred {
        let _ = durable.try_set(&vk(KEY_BACKUP_DEFERRED), "1", false);
    }
    if merged.history_backup_confirmed {
        let _ = durable.try_set(&vk(KEY_HISTORY_BACKUP_CONFIRMED), "1", false);
    }
    if !merged.backup_formats_saved.is_empty() {
        if let Ok(s) = serde_json::to_string(&merged.backup_formats_saved) {
            let _ = durable.try_set(&vk(KEY_BACKUP_FORMATS_SAVED), &s, false);
        }
    }
    if let Some(ref er) = merged.email_recovery {
        if let Ok(s) = serde_json::to_string(er) {
            let _ = durable.try_set(&vk(KEY_EMAIL_RECOVERY), &s, false);
        }
    }
    if let Some(ref ee) = merged.email_enrollment {
        if let Ok(s) = serde_json::to_string(ee) {
            let _ = durable.try_set(&vk(KEY_EMAIL_ENROLLMENT), &s, false);
        }
    }
    if let Some(ref ac) = merged.accepted_coins {
        let _ = durable.try_set(KEY_ACCEPTED_COINS, ac, false);
    }
    Ok((merged, true))
}

// ── HKDF-SHA256 + AES-256-GCM sealing (wire-compatible with TypeScript) ─────

fn derive_meta_aes_key(info: &str, root: &SecretKeyBytes, identity_key: &str) -> Result<[u8; 32], String> {
    let salt = identity_key.trim().to_ascii_lowercase();
    let hk = Hkdf::<Sha256>::new(Some(salt.as_bytes()), root.as_bytes());
    let mut out = [0u8; 32];
    hk.expand(info.as_bytes(), &mut out).map_err(|_| "HKDF expand failed".to_string())?;
    Ok(out)
}

fn metadata_envelope_aad(info: &str, identity_key: &str, root_hash: &str) -> Vec<u8> {
    format!("hc-meta-v2\n{info}\n{}\n{}", identity_key.trim().to_ascii_lowercase(), root_hash.trim().to_ascii_lowercase()).into_bytes()
}

fn seal_payload<T: Serialize>(
    info: &str,
    root_key: &SecretKeyBytes,
    identity_key: &str,
    root_hash: &str,
    payload: &T,
) -> Result<SealedMetadataEnvelope, String> {
    let ik = identity_key.trim().to_ascii_lowercase();
    let key_bytes = derive_meta_aes_key(info, root_key, &ik)?;
    let cipher = Aes256Gcm::new_from_slice(&key_bytes).map_err(|e| e.to_string())?;
    let mut iv = [0u8; 12];
    SystemRandom::new().fill(&mut iv).map_err(|_| "RNG failure".to_string())?;
    let plain = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let ct = cipher.encrypt(Nonce::from_slice(&iv), plain.as_slice()).map_err(|_| "AES-GCM encrypt failed".to_string())?;
    Ok(SealedMetadataEnvelope {
        v: 1,
        identity_key: ik,
        root: root_hash.to_string(),
        iv: BASE64.encode(iv),
        ciphertext: BASE64.encode(ct),
    })
}

fn seal_payload_v2<T: Serialize>(
    info: &str,
    root_key: &SecretKeyBytes,
    identity_key: &str,
    root_hash: &str,
    payload: &T,
) -> Result<SealedMetadataEnvelope, String> {
    let ik = identity_key.trim().to_ascii_lowercase();
    let root = root_hash.trim().to_ascii_lowercase();
    let key_bytes = derive_meta_aes_key(info, root_key, &ik)?;
    let cipher = Aes256Gcm::new_from_slice(&key_bytes).map_err(|e| e.to_string())?;
    let mut iv = [0u8; 12];
    SystemRandom::new().fill(&mut iv).map_err(|_| "RNG failure".to_string())?;
    let plain = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let aad = metadata_envelope_aad(info, &ik, &root);
    let ct = cipher
        .encrypt(Nonce::from_slice(&iv), Payload { msg: plain.as_slice(), aad: &aad })
        .map_err(|_| "AES-GCM encrypt failed".to_string())?;
    Ok(SealedMetadataEnvelope {
        v: 2,
        identity_key: ik,
        root,
        iv: BASE64.encode(iv),
        ciphertext: BASE64.encode(ct),
    })
}

fn open_payload<T: for<'de> Deserialize<'de>>(
    info: &str,
    root_key: &SecretKeyBytes,
    identity_key: &str,
    sealed: &SealedMetadataEnvelope,
) -> Result<T, String> {
    let ik = identity_key.trim().to_ascii_lowercase();
    crate::native_services::check_version_compat(1, 2, sealed.v as u64, None)
        .map_err(|e| e.message("metadata envelope"))?;
    if !sealed.identity_key.trim().eq_ignore_ascii_case(&ik) {
        return Err("metadata envelope belongs to another identity".into());
    }
    let key_bytes = derive_meta_aes_key(info, root_key, &ik)?;
    let cipher = Aes256Gcm::new_from_slice(&key_bytes).map_err(|e| e.to_string())?;
    let iv = BASE64.decode(&sealed.iv).map_err(|e| format!("invalid iv: {e}"))?;
    if iv.len() != 12 {
        return Err("invalid iv length".into());
    }
    let ct = BASE64.decode(&sealed.ciphertext).map_err(|e| format!("invalid ciphertext: {e}"))?;
    let plain = if sealed.v == 2 {
        let aad = metadata_envelope_aad(info, &ik, &sealed.root);
        cipher
            .decrypt(Nonce::from_slice(&iv), Payload { msg: ct.as_slice(), aad: &aad })
            .map_err(|_| "metadata decrypt failed".to_string())?
    } else {
        cipher
            .decrypt(Nonce::from_slice(&iv), ct.as_slice())
            .map_err(|_| "metadata decrypt failed".to_string())?
    };
    serde_json::from_slice(&plain).map_err(|e| format!("invalid metadata json: {e}"))
}

pub fn seal_account_metadata(
    root_key: &SecretKeyBytes,
    doc: &AccountMetadataDocument,
) -> Result<SealedMetadataEnvelope, String> {
    let root = account_metadata_root(doc);
    seal_payload(ACCOUNT_META_HKDF_INFO, root_key, &doc.identity_key, &root, doc)
}

pub fn seal_account_metadata_v2(
    root_key: &SecretKeyBytes,
    doc: &AccountMetadataDocument,
) -> Result<SealedMetadataEnvelope, String> {
    let root = account_metadata_root(doc);
    seal_payload_v2(ACCOUNT_META_HKDF_INFO, root_key, &doc.identity_key, &root, doc)
}

pub fn open_account_metadata(
    root_key: &SecretKeyBytes,
    identity_key: &str,
    sealed: &SealedMetadataEnvelope,
) -> Result<AccountMetadataDocument, String> {
    let doc: AccountMetadataDocument = open_payload(ACCOUNT_META_HKDF_INFO, root_key, identity_key, sealed)?;
    let computed = account_metadata_root(&doc);
    if !sealed.root.trim().eq_ignore_ascii_case(&computed) {
        return Err("account metadata envelope root mismatch".into());
    }
    Ok(doc)
}

pub fn seal_vault_metadata(
    master_root_key: &SecretKeyBytes,
    doc: &VaultMetadataDocument,
) -> Result<SealedMetadataEnvelope, String> {
    let root = vault_metadata_root(doc);
    seal_payload(VAULT_META_HKDF_INFO, master_root_key, &doc.master_identity_key, &root, doc)
}

pub fn seal_vault_metadata_v2(
    master_root_key: &SecretKeyBytes,
    doc: &VaultMetadataDocument,
) -> Result<SealedMetadataEnvelope, String> {
    let root = vault_metadata_root(doc);
    seal_payload_v2(VAULT_META_HKDF_INFO, master_root_key, &doc.master_identity_key, &root, doc)
}

pub fn open_vault_metadata(
    master_root_key: &SecretKeyBytes,
    master_identity_key: &str,
    sealed: &SealedMetadataEnvelope,
) -> Result<VaultMetadataDocument, String> {
    let doc: VaultMetadataDocument = open_payload(VAULT_META_HKDF_INFO, master_root_key, master_identity_key, sealed)?;
    let computed = vault_metadata_root(&doc);
    if !sealed.root.trim().eq_ignore_ascii_case(&computed) {
        return Err("vault metadata envelope root mismatch".into());
    }
    Ok(doc)
}

impl AccountMetaTombstones {
    pub fn is_empty(&self) -> bool {
        self.dev_keys.is_empty()
            && self.notes.is_empty()
            && self.friends.is_empty()
            && self.blocked_senders.is_empty()
            && self.connected_apps.is_empty()
            && self.spending_authorization.is_empty()
            && self.messages.is_empty()
            && self.imported_sources.is_empty()
            && self.handle_purchases.is_empty()
            && self.listing_authorizations.is_empty()
            && self.market_pending.is_empty()
            && self.claimed_handle_cleared_at.is_none()
    }
}

impl AccountMetadataDocument {
    pub fn is_empty(&self) -> bool {
        self.tombstones.is_empty()
            && self.dev_keys.is_none()
            && self.legacy_dev_keys.is_none()
            && self.private_notes.is_none()
            && self.friends.is_none()
            && self.blocked_senders.is_none()
            && self.activity.is_none()
            && self.connected_apps.is_none()
            && self.auto_pay.is_none()
            && self.spending_authorization.is_none()
            && self.public_identities.is_none()
            && self.claimed_handles.is_none()
            && self.claimed_handle.is_none()
            && self.cloud_handle.is_none()
            && self.handle_purchases.is_none()
            && self.messages.is_none()
            && self.call_history.is_none()
            && self.bsv_receive_addresses.is_none()
            && self.imported_sources.is_none()
            && self.sealed_imported_sources.is_none()
            && self.legacy_imports.is_none()
            && self.market_listing_auths.is_none()
            && self.market_receipts.is_none()
            && self.direct_offers.is_none()
            && self.swap_custody.is_none()
            && self.swap_exolix.is_none()
            && self.swap_settle.is_none()
            && self.arc_usdc_wrap.is_none()
            && self.wallet_config.is_none()
            && self.certificates.is_none()
            && self.relinquished.is_none()
            && self.verifier_version.is_none()
            && self.proven_items.is_none()
            && self.origin_commitments.is_none()
            && self.validated_tokens.is_none()
    }
}

// ── Tombstone mutation helpers ──────────────────────────────────────────────

pub fn record_account_tombstone(
    durable: &DurableStore,
    chain: &str,
    account_index: u32,
    identity_key: &str,
    section: &str,
    id: &str,
) {
    let clean = id.trim();
    if clean.is_empty() { return; }
    let ik = identity_key.trim().to_ascii_lowercase();
    let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
    let key = account_scoped_key(KEY_ACCOUNT_TOMBSTONES, ch, account_index, &ik);
    let now = now_ms();
    let mut ts: AccountMetaTombstones = read_json_value(durable, &key)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    ts.v = 1;
    let map = match section {
        "devKeys" => &mut ts.dev_keys,
        "notes" => &mut ts.notes,
        "friends" => &mut ts.friends,
        "blockedSenders" => &mut ts.blocked_senders,
        "connectedApps" => &mut ts.connected_apps,
        "spendingAuthorization" => &mut ts.spending_authorization,
        "messages" => &mut ts.messages,
        "importedSources" => &mut ts.imported_sources,
        "handlePurchases" => &mut ts.handle_purchases,
        "listingAuthorizations" => &mut ts.listing_authorizations,
        "marketPending" => &mut ts.market_pending,
        _ => return,
    };
    let entry_key = if section == "friends" || section == "blockedSenders" {
        clean.to_ascii_lowercase()
    } else {
        clean.to_string()
    };
    map.entry(entry_key).and_modify(|e| *e = (*e).max(now)).or_insert(now);
    if let Ok(encoded) = serde_json::to_string(&ts) {
        let _ = durable.try_set(&key, &encoded, false);
    }
}

pub fn record_vault_accepted_coins_updated(
    durable: &DurableStore,
    master_identity_key: &str,
    chain: &str,
) {
    let master = master_identity_key.trim().to_ascii_lowercase();
    if master.is_empty() { return; }
    let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
    let key = vault_scoped_key(KEY_VAULT_TOMBSTONES, ch, &master);
    let now = now_ms();
    let mut ts: VaultMetaTombstones = read_json_value(durable, &key)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    ts.v = 1;
    ts.accepted_coins_updated_at = Some(ts.accepted_coins_updated_at.unwrap_or(0).max(now));
    if let Ok(encoded) = serde_json::to_string(&ts) {
        let _ = durable.try_set(&key, &encoded, false);
    }
}

// ── BRC-39 / BRC-38 embedded metadata helpers (null-free for TS validateBRC38) ─

fn strip_json_nulls(val: &mut Value) {
    match val {
        Value::Object(map) => {
            map.retain(|_, v| !v.is_null());
            for v in map.values_mut() {
                strip_json_nulls(v);
            }
        }
        Value::Array(arr) => {
            arr.retain(|v| !v.is_null());
            for v in arr.iter_mut() {
                strip_json_nulls(v);
            }
        }
        _ => {}
    }
}

/// Attach a null-free `handcashMetadata` section (carrying `accountMetadata` + `vaultMetadata`)
/// to an exported BRC-38 JSON document before encrypting it into `.brc39`.
/// All secrets inside `accountMetadata` (`sealedImportedSources`, `privateNotes`) remain
/// AES-GCM ciphertext sealed to the account root key.
pub fn attach_brc38_handcash_metadata(
    mut brc38_json: String,
    durable: &DurableStore,
    chain: &str,
    account_index: u32,
    identity_key: &str,
    master_identity_key: Option<&str>,
) -> String {
    let trimmed = brc38_json.trim();
    if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
        return brc38_json;
    }
    let mut acct_doc = export_account_metadata(durable, chain, account_index, identity_key);
    if acct_doc.wallet_config.is_none() {
        if let Some(m) = master_identity_key.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
            let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
            if let Some(raw) = read_json_value(durable, &vault_scoped_key(KEY_HISTORY_BACKUP, ch, &m)) {
                acct_doc.wallet_config = synthesize_wallet_config_from_history_backup(&raw);
            }
        }
    }
    let mut meta_obj = Map::new();
    meta_obj.insert("v".into(), Value::from(1u64));
    if !acct_doc.is_empty() {
        if let Ok(mut v) = serde_json::to_value(&acct_doc) {
            strip_json_nulls(&mut v);
            meta_obj.insert("accountMetadata".into(), v);
        }
    }
    if let Some(master_ik) = master_identity_key.map(str::trim).filter(|s| !s.is_empty()) {
        let vault_doc = export_vault_metadata(durable, master_ik, chain);
        if let Ok(mut v) = serde_json::to_value(&vault_doc) {
            strip_json_nulls(&mut v);
            meta_obj.insert("vaultMetadata".into(), v);
        }
    }
    if meta_obj.len() <= 1 {
        return brc38_json;
    }
    let Ok(meta_json) = serde_json::to_string(&Value::Object(meta_obj)) else {
        return brc38_json;
    };
    // Only fall back to DOM replacement if a small pre-tagged document already carries the key.
    // Normal BRC-38 exports never include `handcashMetadata` and use O(1)-extra-memory splicing.
    if brc38_json.len() <= 8 * 1024 * 1024 && brc38_json.contains("\"handcashMetadata\"") {
        if let Ok(mut root) = serde_json::from_str::<Value>(&brc38_json) {
            if let Some(obj) = root.as_object_mut() {
                if let Ok(meta_val) = serde_json::from_str::<Value>(&meta_json) {
                    obj.insert("handcashMetadata".into(), meta_val);
                    return serde_json::to_string(&root).unwrap_or(brc38_json);
                }
            }
        }
        return brc38_json;
    }
    let Some(close_idx) = brc38_json.rfind('}') else {
        return brc38_json;
    };
    let is_empty_obj = brc38_json[..close_idx]
        .trim_end()
        .as_bytes()
        .last()
        .copied()
        == Some(b'{');
    let extra_len =
        (if is_empty_obj { 0 } else { 1 }) + "\"handcashMetadata\":".len() + meta_json.len() + 1;
    brc38_json.truncate(close_idx);
    brc38_json.reserve(extra_len);
    if !is_empty_obj {
        brc38_json.push(',');
    }
    brc38_json.push_str("\"handcashMetadata\":");
    brc38_json.push_str(&meta_json);
    brc38_json.push('}');
    brc38_json
}

/// Extract and CRDT-merge an optional `handcashMetadata` section from a decrypted BRC-38 JSON
/// document into `durable` (restoring backup URL/provider config, imported sources, accepted coins,
/// vault accounts, notes, friends, etc.). Returns `true` if any local state changed.
pub fn apply_brc38_handcash_metadata(
    brc38_json: &str,
    durable: &DurableStore,
    chain: &str,
    account_index: u32,
    identity_key: &str,
    master_identity_key: Option<&str>,
) -> bool {
    let Ok(root) = serde_json::from_str::<Value>(brc38_json) else {
        return false;
    };
    let Some(meta) = root.get("handcashMetadata").and_then(Value::as_object) else {
        return false;
    };
    let mut changed = false;
    if let Some(acct_val) = meta.get("accountMetadata") {
        if let Ok(acct_doc) = serde_json::from_value::<AccountMetadataDocument>(acct_val.clone()) {
            if let Ok((merged, did_change)) =
                import_account_metadata(durable, chain, account_index, identity_key, &acct_doc)
            {
                if did_change {
                    changed = true;
                }
                if let Some(ref cfg) = merged.wallet_config {
                    let ch = if chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
                    let ik = identity_key.trim().to_ascii_lowercase();
                    hydrate_history_backup_from_wallet_config(
                        durable,
                        ch,
                        account_index,
                        &ik,
                        master_identity_key,
                        cfg,
                    );
                }
            }
        }
    }
    if let Some(master_ik) = master_identity_key.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(vault_val) = meta.get("vaultMetadata") {
            if let Ok(vault_doc) = serde_json::from_value::<VaultMetadataDocument>(vault_val.clone()) {
                if let Ok((_, did_change)) =
                    import_vault_metadata(durable, master_ik, chain, &vault_doc)
                {
                    if did_change {
                        changed = true;
                    }
                }
            }
        }
    }
    changed
}

// ── Handover helpers (`kind = "metadata"`) ──────────────────────────────────

pub fn export_handover_metadata_json(
    durable: &DurableStore,
    chain: &str,
    account_index: u32,
    identity_key: &str,
) -> Result<Option<String>, String> {
    let doc = export_account_metadata(durable, chain, account_index, identity_key);
    if doc.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(&doc).map(Some).map_err(|e| e.to_string())
}

pub fn merge_handover_metadata_json(
    durable: &DurableStore,
    chain: &str,
    account_index: u32,
    identity_key: &str,
    json_str: &str,
) -> Result<bool, String> {
    let doc: AccountMetadataDocument =
        serde_json::from_str(json_str).map_err(|e| format!("invalid metadata handover json: {e}"))?;
    let (_, changed) = import_account_metadata(durable, chain, account_index, identity_key, &doc)?;
    Ok(changed)
}

fn raw_json_len(doc: &AccountMetadataDocument) -> usize {
    serde_json::to_vec(doc).map(|v| v.len()).unwrap_or(usize::MAX)
}

/// Deterministically trim non-custody/large fields on an outbound upload copy
/// so the sealed `account-meta.json` payload stays under the server's 2 MiB
/// body cap (preventing HTTP 413). Never mutates local `DurableStore`.
pub fn fit_account_metadata_for_upload(
    doc: AccountMetadataDocument,
    max_raw_bytes: usize,
) -> AccountMetadataDocument {
    let (fitted, _trimmed) = fit_account_metadata_for_upload_with_report(doc, max_raw_bytes);
    fitted
}

/// Same as [`fit_account_metadata_for_upload`], also returning a human-readable
/// summary when trimming occurred so upload paths can surface it.
pub fn fit_account_metadata_for_upload_with_report(
    mut doc: AccountMetadataDocument,
    max_raw_bytes: usize,
) -> (AccountMetadataDocument, Option<String>) {
    let orig_bytes = raw_json_len(&doc);
    if orig_bytes <= max_raw_bytes {
        return (doc, None);
    }
    let mut notes: Vec<String> = Vec::new();
    if let Some(Value::Object(ref mut obj)) = doc.own_identity_profile {
        let removed_url = obj.remove("imageDataUrl").is_some();
        let removed_rec = obj
            .get_mut("record")
            .and_then(Value::as_object_mut)
            .is_some_and(|rec| rec.remove("image").is_some());
        if removed_url || removed_rec {
            notes.push("stripped cached avatar".into());
        }
    }
    if raw_json_len(&doc) <= max_raw_bytes {
        return (doc, Some(notes.join(", ")));
    }
    let orig_act = doc.activity.as_ref().map(Vec::len).unwrap_or(0);
    let orig_msg = doc.messages.as_ref().map(Vec::len).unwrap_or(0);
    for (act_cap, msg_cap, aux_cap) in [(500usize, 500usize, 200usize), (100, 100, 50), (25, 25, 25)] {
        if let Some(ref mut act) = doc.activity {
            if act.len() > act_cap {
                act.truncate(act_cap);
            }
        }
        if let Some(ref mut msgs) = doc.messages {
            if msgs.len() > msg_cap {
                let drop_n = msgs.len() - msg_cap;
                msgs.drain(..drop_n);
            }
        }
        if let Some(ref mut calls) = doc.call_history {
            if calls.len() > aux_cap {
                calls.truncate(aux_cap);
            }
        }
        if let Some(ref mut receipts) = doc.market_receipts {
            if receipts.len() > aux_cap {
                let drop_n = receipts.len() - aux_cap;
                receipts.drain(..drop_n);
            }
        }
        if let Some(ref mut offers) = doc.direct_offers {
            if offers.len() > aux_cap {
                let drop_n = offers.len() - aux_cap;
                offers.drain(..drop_n);
            }
        }
        if let Some(ref mut certs) = doc.certificates {
            if certs.len() > aux_cap {
                let drop_n = certs.len() - aux_cap;
                certs.drain(..drop_n);
            }
        }
        if raw_json_len(&doc) <= max_raw_bytes {
            let new_act = doc.activity.as_ref().map(Vec::len).unwrap_or(0);
            let new_msg = doc.messages.as_ref().map(Vec::len).unwrap_or(0);
            if new_act < orig_act {
                notes.push(format!("activity {orig_act}->{new_act}"));
            }
            if new_msg < orig_msg {
                notes.push(format!("messages {orig_msg}->{new_msg}"));
            }
            notes.push(format!("aux_cap={aux_cap}"));
            return (doc, Some(notes.join(", ")));
        }
    }
    doc.messages = None;
    doc.call_history = None;
    doc.market_receipts = None;
    doc.direct_offers = None;
    doc.legacy_imports = None;
    notes.push("dropped aux caches".into());
    // Keep recent activity entries if possible; only shrink further when still oversized.
    if raw_json_len(&doc) > max_raw_bytes {
        while doc.activity.as_ref().is_some_and(|a| !a.is_empty())
            && raw_json_len(&doc) > max_raw_bytes
        {
            if let Some(ref mut act) = doc.activity {
                let next_len = act.len() / 2;
                act.truncate(next_len);
            }
        }
        if doc.activity.as_ref().is_some_and(Vec::is_empty) {
            doc.activity = None;
        }
    }
    let new_act = doc.activity.as_ref().map(Vec::len).unwrap_or(0);
    if new_act < orig_act {
        notes.push(format!("activity {orig_act}->{new_act}"));
    }
    if orig_msg > 0 {
        notes.push(format!("messages {orig_msg}->0"));
    }
    (doc, Some(notes.join(", ")))
}

// ── Cloud CAS sync (`/v1/wallets/<id>/account-meta.json` & `vault-meta.json`) ─

pub async fn sync_account_metadata_with_base(
    durable: &DurableStore,
    history_base: &str,
    chain: &str,
    account_index: u32,
    key: &SecretKeyBytes,
    identity_key: &str,
) -> Result<MetadataSyncOutcome, String> {
    let ik = identity_key.trim().to_ascii_lowercase();
    let url = format!("{}/v1/wallets/{ik}/{ACCOUNT_META_OBJECT}", history_base.trim_end_matches('/'));
    let client = crate::native_services::shared_http_client()?;
    let mut pulled = false;
    for _ in 0..CAS_ATTEMPTS {
        let get_headers = signed_identity_request_headers(key, "history", "GET", &url, "", &[], now_ms(), "", "", "")?;
        let mut req = client.get(&url).timeout(Duration::from_secs(10));
        for (k, v) in get_headers { req = req.header(k, v); }
        let resp = req.send().await.map_err(|e| format!("account-meta GET failed: {e}"))?;
        let status = resp.status().as_u16();
        let (remote_etag, remote_root) = if status == 404 {
            (None, None)
        } else if status == 405 || status == 501 {
            return Ok(MetadataSyncOutcome::Unsupported(format!("GET {status}")));
        } else if resp.status().is_success() {
            let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let sealed: SealedMetadataEnvelope = resp.json().await.map_err(|e| format!("account-meta parse failed: {e}"))?;
            let opened = open_account_metadata(key, &ik, &sealed)?;
            let computed_root = account_metadata_root(&opened);
            let (_, changed) = import_account_metadata(durable, chain, account_index, &ik, &opened)?;
            if changed { pulled = true; }
            (etag, Some(computed_root))
        } else {
            return Err(format!("account-meta GET returned HTTP {status}"));
        };

        let (local_doc, trimmed) = fit_account_metadata_for_upload_with_report(
            export_account_metadata(durable, chain, account_index, &ik),
            MAX_ACCOUNT_META_RAW_JSON_BYTES,
        );
        if let Some(summary) = trimmed {
            eprintln!("[account-meta] outbound upload trimmed to fit {MAX_ACCOUNT_META_RAW_JSON_BYTES}B: {summary}");
        }
        let local_root = account_metadata_root(&local_doc);
        if remote_root.as_deref() == Some(local_root.as_str()) {
            return Ok(MetadataSyncOutcome::Synced { pulled, pushed: false, root: local_root });
        }
        let sealed = seal_account_metadata(key, &local_doc)?;
        let body = serde_json::to_vec(&sealed).map_err(|e| e.to_string())?;
        let if_match = remote_etag.as_deref().unwrap_or("");
        let put_headers = signed_identity_request_headers_with_if_match(
            key, "history", "PUT", &url, META_MEDIA, &body, now_ms(), "", "", "", if_match,
        )?;
        let mut put_req = client.put(&url).header("Content-Type", META_MEDIA).body(body);
        if !if_match.is_empty() {
            put_req = put_req.header("If-Match", if_match);
        } else {
            put_req = put_req.header("If-None-Match", "*");
        }
        for (k, v) in put_headers { put_req = put_req.header(k, v); }
        let put_resp = put_req.send().await.map_err(|e| format!("account-meta PUT failed: {e}"))?;
        let ps = put_resp.status().as_u16();
        if put_resp.status().is_success() {
            return Ok(MetadataSyncOutcome::Synced { pulled, pushed: true, root: local_root });
        }
        if ps == 404 || ps == 405 || ps == 501 {
            return Ok(MetadataSyncOutcome::Unsupported(format!("PUT {ps}")));
        }
        if ps == 412 || ps == 409 {
            continue;
        }
        return Err(format!("account-meta PUT returned HTTP {ps}"));
    }
    Err("account-meta CAS retries exhausted".into())
}

pub async fn sync_vault_metadata_with_base(
    durable: &DurableStore,
    history_base: &str,
    chain: &str,
    master_key: &SecretKeyBytes,
    master_identity_key: &str,
) -> Result<MetadataSyncOutcome, String> {
    let master = master_identity_key.trim().to_ascii_lowercase();
    let url = format!("{}/v1/wallets/{master}/{VAULT_META_OBJECT}", history_base.trim_end_matches('/'));
    let client = crate::native_services::shared_http_client()?;
    let mut pulled = false;
    for _ in 0..CAS_ATTEMPTS {
        let get_headers = signed_identity_request_headers(master_key, "history", "GET", &url, "", &[], now_ms(), "", "", "")?;
        let mut req = client.get(&url).timeout(Duration::from_secs(10));
        for (k, v) in get_headers { req = req.header(k, v); }
        let resp = req.send().await.map_err(|e| format!("vault-meta GET failed: {e}"))?;
        let status = resp.status().as_u16();
        let (remote_etag, remote_root) = if status == 404 {
            (None, None)
        } else if status == 405 || status == 501 {
            return Ok(MetadataSyncOutcome::Unsupported(format!("GET {status}")));
        } else if resp.status().is_success() {
            let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let sealed: SealedMetadataEnvelope = resp.json().await.map_err(|e| format!("vault-meta parse failed: {e}"))?;
            let opened = open_vault_metadata(master_key, &master, &sealed)?;
            let computed_root = vault_metadata_root(&opened);
            let (_, changed) = import_vault_metadata(durable, &master, chain, &opened)?;
            if changed { pulled = true; }
            (etag, Some(computed_root))
        } else {
            return Err(format!("vault-meta GET returned HTTP {status}"));
        };

        let local_doc = export_vault_metadata(durable, &master, chain);
        let local_root = vault_metadata_root(&local_doc);
        if remote_root.as_deref() == Some(local_root.as_str()) {
            return Ok(MetadataSyncOutcome::Synced { pulled, pushed: false, root: local_root });
        }
        let sealed = seal_vault_metadata(master_key, &local_doc)?;
        let body = serde_json::to_vec(&sealed).map_err(|e| e.to_string())?;
        let if_match = remote_etag.as_deref().unwrap_or("");
        let put_headers = signed_identity_request_headers_with_if_match(
            master_key, "history", "PUT", &url, META_MEDIA, &body, now_ms(), "", "", "", if_match,
        )?;
        let mut put_req = client.put(&url).header("Content-Type", META_MEDIA).body(body);
        if !if_match.is_empty() {
            put_req = put_req.header("If-Match", if_match);
        } else {
            put_req = put_req.header("If-None-Match", "*");
        }
        for (k, v) in put_headers { put_req = put_req.header(k, v); }
        let put_resp = put_req.send().await.map_err(|e| format!("vault-meta PUT failed: {e}"))?;
        let ps = put_resp.status().as_u16();
        if put_resp.status().is_success() {
            return Ok(MetadataSyncOutcome::Synced { pulled, pushed: true, root: local_root });
        }
        if ps == 404 || ps == 405 || ps == 501 {
            return Ok(MetadataSyncOutcome::Unsupported(format!("PUT {ps}")));
        }
        if ps == 412 || ps == 409 {
            continue;
        }
        return Err(format!("vault-meta PUT returned HTTP {ps}"));
    }
    Err("vault-meta CAS retries exhausted".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn temp_durable(tag: &str) -> Arc<DurableStore> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-meta-{tag}-{nanos}"));
        DurableStore::open(dir).unwrap()
    }

    #[test]
    fn e2e_backup_and_restore_into_empty_install() {
        let key = SecretKeyBytes::from_bytes([0x11; 32]).unwrap();
        let ik = key.public_key_hex().unwrap().to_ascii_lowercase();
        let acc1_ik = SecretKeyBytes::from_bytes([0x22; 32]).unwrap().public_key_hex().unwrap().to_ascii_lowercase();
        let friend_ik = SecretKeyBytes::from_bytes([0x33; 32]).unwrap().public_key_hex().unwrap().to_ascii_lowercase();

        let dev_a = temp_durable("restore-a");
        let k = |base: &str| account_scoped_key(base, "main", 0, &ik);
        dev_a.try_set(&k(KEY_DEV_KEYS), &json!({
            "v": 3,
            "next": 4,
            "keys": [
                { "n": 1, "material": { "kind": "derived" }, "wallet": null, "createdAt": 1000, "revokedAt": null },
                { "n": 2, "material": { "kind": "derived" }, "wallet": null, "createdAt": 1100, "revokedAt": 2000 }
            ],
            "removed": { "3": 3000 }
        }).to_string(), false).unwrap();
        dev_a.try_set(&k(KEY_PRIVATE_NOTES), &json!({ "v": 1, "notes": [{ "id": "aa", "savedAt": 5000, "sealed": "c2VhbGVk" }] }).to_string(), false).unwrap();
        dev_a.try_set(&k(KEY_FRIENDS), &json!([{ "id": "f1", "label": "$alice", "handle": "$alice", "identityKey": friend_ik, "createdAt": 1200 }]).to_string(), false).unwrap();
        dev_a.try_set(&format!("{KEY_BSV_RECEIVE_ADDRESSES}:main:{ik}"), &json!({ "nextIndex": 7, "issuedCount": 8 }).to_string(), false).unwrap();
        dev_a.try_set(&format!("{KEY_VAULT_ACCOUNTS_PREFIX}{ik}"), &json!({
            "version": 1, "masterIdentityKey": ik, "activeIndex": 0,
            "accounts": [
                { "index": 0, "name": "Primary", "nameUpdatedAt": 1000, "identityKey": ik, "holding": { "kind": "here", "seq": 1 } },
                { "index": 1, "name": "Savings", "nameUpdatedAt": 2000, "identityKey": acc1_ik, "holding": { "kind": "here", "seq": 1 } }
            ]
        }).to_string(), false).unwrap();
        dev_a.try_set(KEY_ACCOUNT_SEND_GIFTED, &json!({ "v": 1, "byVault": { &ik: [&acc1_ik] } }).to_string(), false).unwrap();
        dev_a.try_set(&vault_scoped_key(KEY_BACKUP_CONFIRMED, "main", &ik), "1", false).unwrap();

        let acc_doc = export_account_metadata(&dev_a, "main", 0, &ik);
        let acc_sealed = seal_account_metadata(&key, &acc_doc).unwrap();
        let vault_doc = export_vault_metadata(&dev_a, &ik, "main");
        let vault_sealed = seal_vault_metadata(&key, &vault_doc).unwrap();

        let empty = temp_durable("restore-empty");
        let opened_acc = open_account_metadata(&key, &ik, &acc_sealed).unwrap();
        let (_, acc_changed) = import_account_metadata(&empty, "main", 0, &ik, &opened_acc).unwrap();
        assert!(acc_changed);

        let opened_vault = open_vault_metadata(&key, &ik, &vault_sealed).unwrap();
        let (_, vault_changed) = import_vault_metadata(&empty, &ik, "main", &opened_vault).unwrap();
        assert!(vault_changed);

        assert_eq!(account_metadata_root(&export_account_metadata(&empty, "main", 0, &ik)), account_metadata_root(&acc_doc));
        assert_eq!(vault_metadata_root(&export_vault_metadata(&empty, &ik, "main")), vault_metadata_root(&vault_doc));

        // Newly restored vault accounts must NEVER claim local holding 'here'.
        let restored_va: Value = serde_json::from_str(&empty.get(&format!("{KEY_VAULT_ACCOUNTS_PREFIX}{ik}")).unwrap()).unwrap();
        for row in restored_va["accounts"].as_array().unwrap() {
            assert_eq!(row["holding"]["kind"], "elsewhere");
        }
    }

    #[test]
    fn e2e_two_device_merge_counters_revocations_tombstones() {
        let ik = SecretKeyBytes::from_bytes([0x44; 32]).unwrap().public_key_hex().unwrap().to_ascii_lowercase();
        let tx_fund = "aa".repeat(32);
        let tx_rec = "bb".repeat(32);
        let a = AccountMetadataDocument {
            v: 1, identity_key: ik.clone(), chain: "main".into(), updated_at: 5000,
            tombstones: AccountMetaTombstones {
                v: 1,
                connected_apps: BTreeMap::from([("revoked.app".into(), 3500)]),
                ..Default::default()
            },
            dev_keys: Some(json!({
                "v": 3, "next": 4,
                "keys": [
                    { "n": 1, "material": { "kind": "derived" }, "wallet": { "storageUrl": "https://s.example", "pendingFunds": [{ "txid": tx_fund, "outputIndex": 0, "satoshis": 5000, "derivationPrefix": "p", "derivationSuffix": "s" }], "pendingRecover": { "txid": tx_rec, "atomicBeefB64": "AQ==", "satoshis": 4000, "derivationPrefix": "p", "derivationSuffix": "s" } }, "createdAt": 1000, "revokedAt": 4000 },
                    { "n": 2, "material": { "kind": "derived" }, "wallet": null, "createdAt": 1100, "revokedAt": null },
                    { "n": 3, "material": { "kind": "derived" }, "wallet": null, "createdAt": 2000, "revokedAt": null }
                ]
            })),
            legacy_dev_keys: None,
            private_notes: Some(json!({ "v": 1, "notes": [{ "id": "n1", "savedAt": 3000, "sealed": "bmV3" }, { "id": "n2", "savedAt": 1500, "sealed": "ZGVs" }] })),
            friends: None, blocked_senders: None, activity: None,
            connected_apps: Some(vec![json!({ "origin": "revoked.app", "connectedAt": 1000 }), json!({ "origin": "kept.app", "connectedAt": 1000 })]),
            auto_pay: None, spending_authorization: None, public_identities: None, own_identity_profile: None, claimed_handles: None, claimed_handle: None,
            cloud_handle: None, handle_purchases: None, messages: None, call_history: None,
            bsv_receive_addresses: Some(json!({ "nextIndex": 4, "issuedCount": 5 })),
            imported_sources: None, sealed_imported_sources: None, legacy_imports: None, market_listing_auths: None, market_receipts: None,
            direct_offers: None, swap_custody: None, swap_exolix: None, swap_settle: None, arc_usdc_wrap: None,
            wallet_config: None, certificates: None, relinquished: None,
            verifier_version: None, proven_items: None, origin_commitments: None, validated_tokens: None,
        };
        let b = AccountMetadataDocument {
            v: 1, identity_key: ik.clone(), chain: "main".into(), updated_at: 5100,
            tombstones: AccountMetaTombstones {
                v: 1,
                dev_keys: BTreeMap::from([("2".into(), 4200)]),
                notes: BTreeMap::from([("n2".into(), 4100)]),
                ..Default::default()
            },
            dev_keys: Some(json!({
                "v": 3, "next": 5,
                "keys": [
                    { "n": 1, "material": { "kind": "derived" }, "wallet": { "storageUrl": "https://s.example", "pendingFunds": [], "pendingRecover": null }, "createdAt": 1000, "revokedAt": null },
                    { "n": 4, "material": { "kind": "derived" }, "wallet": null, "createdAt": 2500, "revokedAt": null }
                ],
                "removed": { "2": 4200 },
                "settledFunds": { format!("{tx_fund}:0"): 5000 },
                "settledRecovers": { &tx_rec: 5100 }
            })),
            legacy_dev_keys: None,
            private_notes: Some(json!({ "v": 1, "notes": [{ "id": "n1", "savedAt": 2000, "sealed": "b2xk" }] })),
            friends: None, blocked_senders: None, activity: None,
            connected_apps: Some(vec![json!({ "origin": "revoked.app", "connectedAt": 1000 })]),
            auto_pay: None, spending_authorization: None, public_identities: None, own_identity_profile: None, claimed_handles: None, claimed_handle: None,
            cloud_handle: None, handle_purchases: None, messages: None, call_history: None,
            bsv_receive_addresses: Some(json!({ "nextIndex": 9, "issuedCount": 10 })),
            imported_sources: None, sealed_imported_sources: None, legacy_imports: None, market_listing_auths: None, market_receipts: None,
            direct_offers: None, swap_custody: None, swap_exolix: None, swap_settle: None, arc_usdc_wrap: None,
            wallet_config: None, certificates: None, relinquished: None,
            verifier_version: None, proven_items: None, origin_commitments: None, validated_tokens: None,
        };

        let ab = merge_account_metadata_documents(&a, &b);
        let ba = merge_account_metadata_documents(&b, &a);
        assert_eq!(account_metadata_root(&ab), account_metadata_root(&ba));
        assert_eq!(account_metadata_root(&merge_account_metadata_documents(&ab, &ab)), account_metadata_root(&ab));

        let dk = ab.dev_keys.as_ref().unwrap();
        assert_eq!(dk["next"], 5);
        let ns: Vec<u64> = dk["keys"].as_array().unwrap().iter().map(|k| k["n"].as_u64().unwrap()).collect();
        assert_eq!(ns, vec![1, 3, 4]);
        let k1 = dk["keys"].as_array().unwrap().iter().find(|k| k["n"] == 1).unwrap();
        assert_eq!(k1["revokedAt"], 4000);
        assert_eq!(k1["wallet"]["pendingFunds"].as_array().unwrap().len(), 0);
        assert!(k1["wallet"]["pendingRecover"].is_null());
        assert_eq!(ab.bsv_receive_addresses.as_ref().unwrap()["nextIndex"], 9);
        assert_eq!(ab.connected_apps.as_ref().unwrap().len(), 1);
        assert_eq!(ab.connected_apps.as_ref().unwrap()[0]["origin"], "kept.app");
    }

    #[test]
    fn e2e_handover_metadata_roundtrip_and_cloud_cas() {
        let key = SecretKeyBytes::from_bytes([0x55; 32]).unwrap();
        let ik = key.public_key_hex().unwrap().to_ascii_lowercase();
        let dev_a = temp_durable("ho-a");
        let dev_b = temp_durable("ho-b");
        dev_a.try_set(&account_scoped_key(KEY_DEV_KEYS, "main", 0, &ik), &json!({
            "v": 3, "next": 2,
            "keys": [{ "n": 1, "material": { "kind": "derived" }, "wallet": null, "createdAt": 1000, "revokedAt": null }]
        }).to_string(), false).unwrap();

        // Empty install emits no metadata handover payload.
        assert!(export_handover_metadata_json(&dev_b, "main", 0, &ik).unwrap().is_none());
        // Handover JSON export -> merge into fresh holder.
        let ho_json = export_handover_metadata_json(&dev_a, "main", 0, &ik).unwrap().unwrap();
        assert!(merge_handover_metadata_json(&dev_b, "main", 0, &ik, &ho_json).unwrap());
        assert!(!merge_handover_metadata_json(&dev_b, "main", 0, &ik, &ho_json).unwrap());
        assert_eq!(
            account_metadata_root(&export_account_metadata(&dev_a, "main", 0, &ik)),
            account_metadata_root(&export_account_metadata(&dev_b, "main", 0, &ik)),
        );

        // Loopback HTTP CAS test (PUT -> GET -> 412 retry -> converge).
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let base_url = format!("http://{addr}");
        let store: Arc<Mutex<BTreeMap<String, (String, String)>>> = Arc::new(Mutex::new(BTreeMap::new()));
        let store_bg = Arc::clone(&store);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let injected_412 = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let injected_412_bg = Arc::clone(&injected_412);
        let handle = std::thread::spawn(move || {
            let mut seq = 0u64;
            while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(25)) else {
                    continue;
                };
                let url = req.url().to_string();
                let method = req.method().as_str().to_string();
                if method == "GET" {
                    let guard = store_bg.lock().unwrap();
                    if let Some((body, etag)) = guard.get(&url) {
                        let resp = tiny_http::Response::from_string(body.clone())
                            .with_header(tiny_http::Header::from_bytes(&b"ETag"[..], etag.as_bytes()).unwrap())
                            .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap());
                        let _ = req.respond(resp);
                    } else {
                        let _ = req.respond(tiny_http::Response::from_string("{\"error\":\"not-found\"}").with_status_code(404));
                    }
                } else if method == "PUT" {
                    let mut body = String::new();
                    let _ = req.as_reader().read_to_string(&mut body);
                    // Inject one 412 conflict on the second PUT to exercise CAS retry.
                    if seq == 1 && !injected_412_bg.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        let _ = req.respond(tiny_http::Response::from_string("{\"error\":\"precondition-failed\"}").with_status_code(412));
                        continue;
                    }
                    seq += 1;
                    let etag = format!("v{seq}");
                    let etag_hdr = format!("\"{etag}\"");
                    store_bg.lock().unwrap().insert(url, (body, etag_hdr.clone()));
                    let reply_body = json!({ "ok": true, "etag": etag_hdr }).to_string();
                    let resp = tiny_http::Response::from_string(reply_body)
                        .with_header(tiny_http::Header::from_bytes(&b"ETag"[..], etag_hdr.as_bytes()).unwrap());
                    let _ = req.respond(resp);
                }
            }
        });

        let rt = tokio::runtime::Runtime::new().unwrap();
        let dev_c = temp_durable("cas-c");
        rt.block_on(async {
            let r1 = sync_account_metadata_with_base(&dev_a, &base_url, "main", 0, &key, &ik).await.unwrap();
            assert!(matches!(r1, MetadataSyncOutcome::Synced { pushed: true, .. }));
            let r2 = sync_account_metadata_with_base(&dev_c, &base_url, "main", 0, &key, &ik).await.unwrap();
            assert!(matches!(r2, MetadataSyncOutcome::Synced { pulled: true, pushed: false, .. }));
            // Mutate dev_c and push: triggers injected 412 -> re-GET -> retry PUT -> converge.
            dev_c.try_set(&account_scoped_key(KEY_FRIENDS, "main", 0, &ik), &json!([{"id":"f2","label":"$bob","createdAt":2000}]).to_string(), false).unwrap();
            let r3 = sync_account_metadata_with_base(&dev_c, &base_url, "main", 0, &key, &ik).await.unwrap();
            assert!(matches!(r3, MetadataSyncOutcome::Synced { pushed: true, .. }));
            assert!(injected_412.load(std::sync::atomic::Ordering::Relaxed));
            let r4 = sync_account_metadata_with_base(&dev_a, &base_url, "main", 0, &key, &ik).await.unwrap();
            assert!(matches!(r4, MetadataSyncOutcome::Synced { pulled: true, pushed: false, .. }));
        });
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = handle.join();
        assert_eq!(
            account_metadata_root(&export_account_metadata(&dev_a, "main", 0, &ik)),
            account_metadata_root(&export_account_metadata(&dev_c, "main", 0, &ik)),
        );
    }

    #[test]
    fn merge_dev_key_ledger_values_is_commutative_and_validates_storage_key() {
        let a = json!({
            "v": 3,
            "next": 2,
            "keys": [{
                "n": 1,
                "createdAt": 1000,
                "label": "Old label",
                "labelUpdatedAt": 1500,
                "certificate": { "serialNumber": "bbb" },
                "wallet": {
                    "storageIdentityKey": "not-a-pubkey",
                    "storageUrl": "https://storage.example",
                    "pendingFunds": [],
                    "pendingRecover": { "txid": "ff".repeat(32) }
                }
            }]
        });
        let b = json!({
            "v": 3,
            "next": 2,
            "keys": [{
                "n": 1,
                "createdAt": 1000,
                "label": "Payments API",
                "labelUpdatedAt": 2500,
                "certificate": { "serialNumber": "aaa" },
                "wallet": {
                    "storageIdentityKey": "02".to_string() + &"11".repeat(32),
                    "pendingFunds": [],
                    "pendingRecover": { "txid": "00".repeat(32) }
                }
            }]
        });
        let ext = BTreeMap::new();
        let ab = merge_dev_key_ledger_values(Some(&a), Some(&b), &ext).unwrap();
        let ba = merge_dev_key_ledger_values(Some(&b), Some(&a), &ext).unwrap();
        assert_eq!(ab, ba);
        assert_eq!(ab["keys"][0]["label"].as_str(), Some("Payments API"));
        assert_eq!(ab["keys"][0]["labelUpdatedAt"].as_i64(), Some(2500));
        assert_eq!(ab["keys"][0]["certificate"]["serialNumber"].as_str(), Some("aaa"));
        assert_eq!(
            ab["keys"][0]["wallet"]["pendingRecover"]["txid"].as_str(),
            Some("00".repeat(32).as_str())
        );
        assert_eq!(
            ab["keys"][0]["wallet"]["storageIdentityKey"].as_str(),
            Some(format!("02{}", "11".repeat(32)).as_str())
        );
    }

    #[test]
    fn attach_brc38_handcash_metadata_splices_valid_json_without_dom_parse() {
        let key = SecretKeyBytes::from_bytes([0x44; 32]).unwrap();
        let ik = key.public_key_hex().unwrap().to_ascii_lowercase();
        let durable = temp_durable("splice");
        durable
            .try_set(&vault_scoped_key(KEY_BACKUP_CONFIRMED, "main", &ik), "1", false)
            .unwrap();

        // Non-empty object with trailing whitespace
        let out = attach_brc38_handcash_metadata(
            "{\"brc\":38,\"tables\":{\"outputs\":[]}}  \n".to_string(),
            &durable,
            "main",
            0,
            &ik,
            Some(&ik),
        );
        let parsed: Value = serde_json::from_str(&out).expect("valid spliced JSON");
        assert_eq!(parsed["brc"].as_i64(), Some(38));
        assert_eq!(parsed["handcashMetadata"]["v"].as_u64(), Some(1));
        assert!(parsed["handcashMetadata"]["vaultMetadata"].is_object());

        // Empty object
        let empty_out = attach_brc38_handcash_metadata(
            "{ }".to_string(),
            &durable,
            "main",
            0,
            &ik,
            Some(&ik),
        );
        let parsed_empty: Value = serde_json::from_str(&empty_out).expect("valid empty spliced JSON");
        assert_eq!(parsed_empty["handcashMetadata"]["v"].as_u64(), Some(1));

        // Non-object passthrough
        let arr = "[1,2,3]".to_string();
        assert_eq!(
            attach_brc38_handcash_metadata(arr.clone(), &durable, "main", 0, &ik, Some(&ik)),
            arr
        );
    }

    #[test]
    fn handover_metadata_deserializes_map_shaped_sequence_fields() {
        let key = SecretKeyBytes::from_bytes([0x66; 32]).unwrap();
        let ik = key.public_key_hex().unwrap().to_ascii_lowercase();
        let friend_ik = SecretKeyBytes::from_bytes([0x77; 32]).unwrap().public_key_hex().unwrap().to_ascii_lowercase();
        let durable = temp_durable("handover-map");

        let payload = json!({
            "v": 1,
            "identityKey": ik,
            "chain": "main",
            "updatedAt": 1000,
            "tombstones": { "v": 1 },
            "messages": { "v": 1, "data": [{ "id": "m1", "at": 1000, "body": "hello" }] },
            "friends": { "f1": { "label": "$alice", "identityKey": friend_ik, "createdAt": 1000 } },
            "connectedApps": {},
            "relinquished": { "tx-old": true },
            "autoPay": []
        })
        .to_string();

        let changed = merge_handover_metadata_json(&durable, "main", 0, &ik, &payload).unwrap();
        assert!(changed);
        let exported = export_account_metadata(&durable, "main", 0, &ik);
        assert_eq!(exported.messages.as_ref().map(Vec::len), Some(1));
        assert_eq!(exported.friends.as_ref().map(Vec::len), Some(1));
        assert_eq!(exported.relinquished, Some(vec!["tx-old".to_string()]));
    }

    #[test]
    fn fit_account_metadata_for_upload_caps_oversized_document() {
        let key = SecretKeyBytes::from_bytes([0x88; 32]).unwrap();
        let ik = key.public_key_hex().unwrap().to_ascii_lowercase();
        let big_pad = "x".repeat(1024);
        let activity: Vec<Value> = (0..1600)
            .map(|i| json!({ "id": format!("act-{i}"), "at": 2_000_000 - i, "pad": big_pad }))
            .collect();
        let doc = AccountMetadataDocument {
            v: 1,
            identity_key: ik.clone(),
            chain: "main".into(),
            updated_at: 5000,
            tombstones: AccountMetaTombstones::default(),
            dev_keys: Some(json!({ "v": 3, "next": 2, "keys": [] })),
            legacy_dev_keys: None,
            private_notes: None,
            friends: Some(vec![json!({ "id": "f1", "label": "$bob", "createdAt": 1000 })]),
            blocked_senders: None,
            activity: Some(activity),
            connected_apps: None,
            auto_pay: None,
            spending_authorization: None,
            public_identities: None,
            own_identity_profile: Some(json!({ "name": "Alice", "imageDataUrl": format!("data:image/png;base64,{}", "A".repeat(200_000)) })),
            claimed_handles: None,
            claimed_handle: None,
            cloud_handle: None,
            handle_purchases: None,
            messages: None,
            call_history: None,
            bsv_receive_addresses: None,
            imported_sources: None,
            sealed_imported_sources: None,
            legacy_imports: None,
            market_listing_auths: None,
            market_receipts: None,
            direct_offers: None,
            swap_custody: None,
            swap_exolix: None,
            swap_settle: None,
            arc_usdc_wrap: None,
            wallet_config: None,
            certificates: None,
            relinquished: None,
            verifier_version: None,
            proven_items: None,
            origin_commitments: None,
            validated_tokens: None,
        };

        let (fitted, trimmed) = fit_account_metadata_for_upload_with_report(doc, MAX_ACCOUNT_META_RAW_JSON_BYTES);
        assert!(raw_json_len(&fitted) <= MAX_ACCOUNT_META_RAW_JSON_BYTES);
        assert!(trimmed.is_some());
        assert!(fitted.activity.as_ref().is_some_and(|a| !a.is_empty()));
        assert!(fitted.dev_keys.is_some());
        assert_eq!(fitted.friends.as_ref().map(Vec::len), Some(1));
        let (fitted_again, trimmed_again) = fit_account_metadata_for_upload_with_report(fitted.clone(), MAX_ACCOUNT_META_RAW_JSON_BYTES);
        assert!(trimmed_again.is_none());
        assert_eq!(account_metadata_root(&fitted), account_metadata_root(&fitted_again));
    }

    #[test]
    fn merge_activity_field_merges_missing_keys_on_equal_status_rank() {
        let local = vec![json!({
            "id": "act-1",
            "status": "completed",
            "at": 1000,
            "title": "",
            "counterparty": "$alice"
        })];
        let remote = vec![json!({
            "id": "act-1",
            "status": "complete",
            "at": 1000,
            "title": "Payment received",
            "appOrigin": "https://app.example",
            "counterparty": "$bob"
        })];
        let merged = merge_activity(Some(&local), Some(&remote)).unwrap();
        assert_eq!(merged.len(), 1);
        let row = &merged[0];
        assert_eq!(row.get("title").and_then(Value::as_str), Some("Payment received"));
        assert_eq!(row.get("appOrigin").and_then(Value::as_str), Some("https://app.example"));
        assert_eq!(row.get("counterparty").and_then(Value::as_str), Some("$alice"));
    }

    #[test]
    fn own_identity_profile_merge_and_import_preserve_cached_avatar() {
        let key = SecretKeyBytes::from_bytes([0x89; 32]).unwrap();
        let ik = key.public_key_hex().unwrap().to_ascii_lowercase();
        let avatar_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let avatar_url = format!("data:image/png;base64,{avatar_b64}");

        // 1. Newer stripped remote profile must keep older local cached avatar fields.
        let local_prof = json!({
            "name": "Alice",
            "description": "Old bio",
            "issuedAt": "2026-12-28T00:00:00Z",
            "imageDataUrl": avatar_url,
            "record": { "image": { "contentType": "image/png", "bytesB64": avatar_b64 } }
        });
        let remote_stripped = json!({
            "name": "Alice",
            "description": "New bio",
            "issuedAt": "2026-12-28T01:00:00Z"
        });
        let merged_prof = merge_own_identity_profile(Some(&local_prof), Some(&remote_stripped)).unwrap();
        assert_eq!(merged_prof["description"], "New bio");
        assert_eq!(merged_prof["imageDataUrl"], avatar_url);
        assert_eq!(merged_prof["record"]["image"]["bytesB64"], avatar_b64);

        // 2. Importing a stripped remote doc alongside another changed field must never wipe
        //    an existing locally cached >256KB profile avatar from DurableStore.
        let durable = temp_durable("preserve-avatar");
        let huge_b64 = "A".repeat(300_000);
        let huge_url = format!("data:image/png;base64,{huge_b64}");
        let prof_key = format!("handcash.identityProfiles.v1:main:{ik}");
        let stored_local = json!({
            "name": "Alice",
            "description": "Cached locally",
            "issuedAt": "2026-12-28T00:00:00Z",
            "imageDataUrl": huge_url,
            "record": { "image": { "contentType": "image/png", "bytesB64": huge_b64 } }
        });
        durable.try_set(&prof_key, &serde_json::to_string(&stored_local).unwrap(), false).unwrap();
        let mut incoming = export_account_metadata(&durable, "main", 0, &ik);
        // Confirm export stripped the oversized avatar on the wire copy.
        assert!(incoming.own_identity_profile.as_ref().unwrap().get("imageDataUrl").is_none());
        incoming.friends = Some(vec![json!({ "id": "f1", "label": "$bob", "createdAt": 1000 })]);
        incoming.own_identity_profile = Some(json!({
            "name": "Alice",
            "description": "Updated bio",
            "issuedAt": "2026-12-28T02:00:00Z",
            "targetIdentityKey": ik
        }));
        let (_merged, changed) = import_account_metadata(&durable, "main", 0, &ik, &incoming).unwrap();
        assert!(changed);
        let after: Value = serde_json::from_str(&durable.get(&prof_key).unwrap()).unwrap();
        assert_eq!(after["description"], "Updated bio");
        assert_eq!(after["imageDataUrl"], huge_url);
        assert_eq!(after["record"]["image"]["bytesB64"], huge_b64);
    }

    #[test]
    fn proven_verdicts_merge_monotonically_and_head_pointer_round_trips() {
        let tx1 = "a".repeat(64);
        let op1 = format!("{tx1}.0");
        let origin1 = format!("{}.0", "b".repeat(64));
        let a = AccountMetadataDocument {
            v: 1,
            identity_key: "02".to_string() + &"c".repeat(64),
            chain: "main".into(),
            updated_at: 1000,
            tombstones: AccountMetaTombstones::default(),
            dev_keys: None, legacy_dev_keys: None, private_notes: None, friends: None,
            blocked_senders: None, activity: None, connected_apps: None, auto_pay: None,
            spending_authorization: None, public_identities: None, own_identity_profile: None,
            claimed_handles: None, claimed_handle: None, cloud_handle: None, handle_purchases: None,
            messages: None, call_history: None, bsv_receive_addresses: None, imported_sources: None,
            sealed_imported_sources: None, legacy_imports: None, market_listing_auths: None,
            market_receipts: None, direct_offers: None, swap_custody: None, swap_exolix: None,
            swap_settle: None, arc_usdc_wrap: None, wallet_config: None, certificates: None,
            relinquished: None,
            verifier_version: Some(VERIFIER_VERSION),
            proven_items: Some(vec![
                json!({ "outpoint": op1, "originOutpoint": origin1, "verifiedAtMs": 2000 }),
                json!({ "outpoint": "bad.0", "originOutpoint": "", "verifiedAtMs": 3000 }),
            ]),
            origin_commitments: Some(vec![origin1.clone()]),
            validated_tokens: Some(vec![json!({ "assetId": "tok1", "txid": tx1, "verifiedAtMs": 2000 })]),
        };
        let b = AccountMetadataDocument {
            updated_at: 900,
            proven_items: Some(vec![json!({ "outpoint": op1, "originOutpoint": origin1, "verifiedAtMs": 1000 })]),
            validated_tokens: Some(vec![json!({ "assetId": "tok1", "txid": "bad", "verifiedAtMs": 5000 })]),
            ..a.clone()
        };
        let merged = merge_account_metadata_documents(&a, &b);
        assert_eq!(merged.verifier_version, Some(VERIFIER_VERSION));
        let items = merged.proven_items.as_ref().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["verifiedAtMs"], 2000);
        let toks = merged.validated_tokens.as_ref().unwrap();
        assert_eq!(toks.len(), 1);
        assert_eq!(toks[0]["txid"], tx1);

        let manifest = HeadPointerManifest {
            v: 1,
            seq: 3,
            prev_hash: Some("d".repeat(64)),
            snapshot_sha256: "e".repeat(64),
            meta_root: account_metadata_root(&merged),
            exported_at: 2000,
            identity_key: a.identity_key.clone(),
            sig: "f".repeat(128),
        };
        let raw = serde_json::to_string(&manifest).unwrap();
        let decoded: HeadPointerManifest = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded, manifest);
        assert!(head_pointer_signing_payload(&manifest).starts_with(b"hc-wallet-head-v1\n"));
    }

    #[test]
    fn open_metadata_rejects_tampered_outer_root_and_v2_binds_aad() {
        let key = SecretKeyBytes::from_bytes([0x55; 32]).unwrap();
        let ik = key.public_key_hex().unwrap().to_ascii_lowercase();
        let durable = temp_durable("meta-aad-root");
        let acc_doc = export_account_metadata(&durable, "main", 0, &ik);
        let vault_doc = export_vault_metadata(&durable, &ik, "main");

        let mut acc_v1 = seal_account_metadata(&key, &acc_doc).unwrap();
        assert_eq!(acc_v1.v, 1);
        acc_v1.root = "0".repeat(64);
        assert!(open_account_metadata(&key, &ik, &acc_v1).is_err());

        let mut vault_v1 = seal_vault_metadata(&key, &vault_doc).unwrap();
        assert_eq!(vault_v1.v, 1);
        vault_v1.root = "0".repeat(64);
        assert!(open_vault_metadata(&key, &ik, &vault_v1).is_err());

        let acc_v2 = seal_account_metadata_v2(&key, &acc_doc).unwrap();
        assert_eq!(acc_v2.v, 2);
        assert_eq!(open_account_metadata(&key, &ik, &acc_v2).unwrap(), acc_doc);
        let mut acc_v2_bad_root = acc_v2.clone();
        acc_v2_bad_root.root = "1".repeat(64);
        assert!(open_account_metadata(&key, &ik, &acc_v2_bad_root).is_err());
        let mut acc_v2_downgrade = acc_v2;
        acc_v2_downgrade.v = 1;
        assert!(open_account_metadata(&key, &ik, &acc_v2_downgrade).is_err());

        let vault_v2 = seal_vault_metadata_v2(&key, &vault_doc).unwrap();
        assert_eq!(vault_v2.v, 2);
        assert_eq!(open_vault_metadata(&key, &ik, &vault_v2).unwrap(), vault_doc);
        let mut vault_v2_bad_root = vault_v2;
        vault_v2_bad_root.root = "2".repeat(64);
        assert!(open_vault_metadata(&key, &ik, &vault_v2_bad_root).is_err());
    }

    #[test]
    fn metadata_version_guards_are_bidirectional() {
        let key = SecretKeyBytes::from_bytes([0x66; 32]).unwrap();
        let ik = key.public_key_hex().unwrap().to_ascii_lowercase();
        let durable = temp_durable("meta-ver-bidir");

        let mut acc_old = export_account_metadata(&durable, "main", 0, &ik);
        acc_old.v = 0;
        let err_old = import_account_metadata(&durable, "main", 0, &ik, &acc_old).unwrap_err();
        assert!(err_old.contains("Update the other device"), "{err_old}");

        let mut acc_new = export_account_metadata(&durable, "main", 0, &ik);
        acc_new.v = 2;
        let err_new = import_account_metadata(&durable, "main", 0, &ik, &acc_new).unwrap_err();
        assert!(err_new.contains("Update HandCash on this device"), "{err_new}");

        let mut vault_old = export_vault_metadata(&durable, &ik, "main");
        vault_old.v = 0;
        let err_v_old = import_vault_metadata(&durable, &ik, "main", &vault_old).unwrap_err();
        assert!(err_v_old.contains("Update the other device"), "{err_v_old}");

        let mut vault_new = export_vault_metadata(&durable, &ik, "main");
        vault_new.v = 2;
        let err_v_new = import_vault_metadata(&durable, &ik, "main", &vault_new).unwrap_err();
        assert!(err_v_new.contains("Update HandCash on this device"), "{err_v_new}");

        let acc_doc = export_account_metadata(&durable, "main", 0, &ik);
        let mut env_old = seal_account_metadata(&key, &acc_doc).unwrap();
        env_old.v = 0;
        let err_e_old = open_account_metadata(&key, &ik, &env_old).unwrap_err();
        assert!(err_e_old.contains("Update the other device"), "{err_e_old}");

        let mut env_new = seal_account_metadata(&key, &acc_doc).unwrap();
        env_new.v = 3;
        let err_e_new = open_account_metadata(&key, &ik, &env_new).unwrap_err();
        assert!(err_e_new.contains("Update HandCash on this device"), "{err_e_new}");
    }
}
