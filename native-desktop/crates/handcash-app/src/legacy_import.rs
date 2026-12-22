// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust legacy wallet import backend:
//! - Secret parsing & key derivation for WIF, BIP39 phrase, Twetch, HandCash legacy xprvs, and Yours JSON
//! - UTXO scanning via BRC-CLOUD worker primary, Bitails secondary, and throttled WhatsOnChain fallback (separating spendable BSV coins from 1-sat items)
//! - Real P2PKH coin sweeping signed with `handcash_bitcoin::signer::build_and_sign_p2pkh_tx`

use crate::state::{AppServices, SessionSummary};
use crate::ui_helpers::{ImportBrowserItem, ImportSourceKind, ImportedSourceView, SecretFields};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use hkdf::Hkdf;
use rand::RngCore;
use handcash_bitcoin::signer::{
    address_to_locking_script, build_and_sign_p2pkh_tx, estimate_p2pkh_fee,
    p2pkh_locking_script_from_pubkey, SigningInputSpec,
};
use handcash_bitcoin::tx::TxOutput;
use handcash_engine::send::DEFAULT_SAT_PER_KB;
use handcash_primitives::encoding::encode_hex;
use handcash_primitives::keys::{
    decode_p2pkh_address, decrypt_brc2, derive_mnemonic_hd_path, hash160,
    parse_mnemonic, sign_ecdsa_der, Bip32Node, SecretKeyBytes,
};
use flate2::read::GzDecoder;
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LEGACY_IMPORT_STORE_PREFIX: &str = "handcash.brc100.vault.legacy_imports";
const JS_IMPORT_STORE_KEY: &str = "handcash.import.sources.v1";
const LEGACY_IMPORT_ENVELOPE_VERSION: u32 = 1;
const LEGACY_IMPORT_ENVELOPE_V2: u32 = 2;
const SCAN_CONCURRENCY: usize = 2;
const WOC_MIN_SPACING: Duration = Duration::from_millis(400);
const WOC_MAX_RETRIES: u32 = 3;
const WOC_RETRY_BASE_BACKOFF: Duration = Duration::from_secs(1);
const WOC_RETRY_MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const HANDCASH_UTXO_SET_PROTOCOL: &str = "HandCash-utxos-v1";
const HANDCASH_UTXO_SET_PAGE: u32 = 5_000;
const HANDCASH_UTXO_SET_MAX_PAGES: usize = 40;
const HANDCASH_UTXO_SET_TIMEOUT: Duration = Duration::from_secs(45);

/// Account boundary captured before any async scan/sweep or persistence write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountScope {
    pub identity_key: String,
    pub account_index: u32,
    pub chain: String,
}

impl AccountScope {
    pub fn from_summary(summary: &SessionSummary) -> Self {
        Self {
            identity_key: summary.identity_key.clone(),
            account_index: summary.account_index,
            chain: summary.chain.clone(),
        }
    }

    pub fn storage_key(&self) -> String {
        format!("{LEGACY_IMPORT_STORE_PREFIX}::{}::{}", self.identity_key, self.chain)
    }

    /// Candidate Rust durable keys (canonical legacy key + lowercase + account-meta scoped key).
    pub fn storage_key_candidates(&self) -> Vec<String> {
        let ik_lower = self.identity_key.trim().to_ascii_lowercase();
        let ch = if self.chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
        let mut keys = vec![self.storage_key()];
        let lower_key = format!("{LEGACY_IMPORT_STORE_PREFIX}::{ik_lower}::{ch}");
        if !keys.contains(&lower_key) {
            keys.push(lower_key);
        }
        let scoped_key = format!("{LEGACY_IMPORT_STORE_PREFIX}:wallet:{ch}:{}:{ik_lower}", self.account_index);
        if !keys.contains(&scoped_key) {
            keys.push(scoped_key);
        }
        keys
    }

    /// Exact durable key written by JS `src/wallet/import/store.ts` (`accountLocalKeyFor`).
    pub fn js_storage_key(&self) -> String {
        format!("{JS_IMPORT_STORE_KEY}:wallet:{}:{}:{}", self.chain, self.account_index, self.identity_key.trim().to_ascii_lowercase())
    }

    /// Candidate JS durable keys in priority order (current scoped key, exact-case key, plus historical formats).
    pub fn js_storage_candidate_keys(&self) -> Vec<String> {
        let ik_lower = self.identity_key.trim().to_ascii_lowercase();
        let mut keys = vec![self.js_storage_key()];
        let raw_scoped = format!("{JS_IMPORT_STORE_KEY}:wallet:{}:{}:{}", self.chain, self.account_index, self.identity_key);
        if !keys.contains(&raw_scoped) {
            keys.push(raw_scoped);
        }
        let legacy_lower = format!("{JS_IMPORT_STORE_KEY}:{ik_lower}");
        if !keys.contains(&legacy_lower) {
            keys.push(legacy_lower);
        }
        let legacy_raw = format!("{JS_IMPORT_STORE_KEY}:{}", self.identity_key);
        if !keys.contains(&legacy_raw) {
            keys.push(legacy_raw);
        }
        if self.account_index == 0 {
            keys.push(JS_IMPORT_STORE_KEY.to_string());
        }
        keys
    }
}

#[derive(Clone, Debug)]
pub struct DerivedLegacyKey {
    pub address: String,
    pub privkey: SecretKeyBytes,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyUtxo {
    pub txid: String,
    pub vout: u32,
    pub satoshis: u64,
    pub address: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedSweepRecord {
    pub txid: String,
    pub raw_tx_hex: String,
    pub destination: String,
    pub input_outpoints: Vec<String>,
    pub satoshis: u64,
    pub broadcast_confirmed: bool,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanCheckpoint {
    pub next_root: u32,
    pub next_index: u32,
    pub verified_paths: BTreeMap<String, String>,
    pub swept_outpoints: BTreeSet<String>,
    pub signed_sweeps: Vec<SignedSweepRecord>,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug)]
pub struct StoredLegacySource {
    pub id: String,
    pub kind: ImportSourceKind,
    pub label: String,
    pub handle: Option<String>,
    pub testnet: bool,
    pub created_at: i64,
    pub updated_at: i64,
    /// Canonical TS-compatible `ImportSecret` JSON so saved sources transfer seamlessly to TS/Mobile.
    pub js_secret: Option<serde_json::Value>,
    pub keys: Vec<DerivedLegacyKey>,
    pub handcash_shares: Option<(String, String)>,
    pub cash_utxos: Vec<LegacyUtxo>,
    pub item_utxos: Vec<LegacyUtxo>,
    pub cached_cash_sats: u64,
    pub cached_item_count: usize,
    pub has_scan: bool,
    pub scan_complete: bool,
    pub scan_error: Option<String>,
    pub last_sweep_txid: Option<String>,
    pub last_sweep_summary: Option<String>,
    pub checkpoint: ScanCheckpoint,
}

impl StoredLegacySource {
    pub fn cash_sats(&self) -> u64 {
        if !self.cash_utxos.is_empty() {
            self.cash_utxos.iter().map(|u| u.satoshis).sum()
        } else {
            self.cached_cash_sats
        }
    }

    pub fn item_count(&self) -> usize {
        if !self.item_utxos.is_empty() {
            self.item_utxos.len()
        } else {
            self.cached_item_count
        }
    }

    pub fn to_view(&self) -> ImportedSourceView {
        ImportedSourceView {
            id: self.id.clone(),
            kind: self.kind,
            label: self.label.clone(),
            handle: self.handle.clone(),
            cash_sats: self.cash_sats(),
            item_count: self.item_count(),
            has_scan: self.has_scan || self.scan_complete,
            scan_complete: self.scan_complete,
            last_sweep_summary: self.last_sweep_summary.clone(),
        }
    }

    pub fn handcash_keyring(&self) -> Result<Option<HandCashKeyring>, String> {
        let Some((ref first, ref second)) = self.handcash_shares else { return Ok(None); };
        HandCashKeyring::from_extended_keys(first, second).map(Some)
    }

    pub fn browser_items(&self) -> Vec<ImportBrowserItem> {
        self.item_utxos
            .iter()
            .map(|u| {
                let outpoint = format!("{}_{}", u.txid, u.vout);
                let short = if u.txid.len() > 12 {
                    format!("{}...{}", &u.txid[..6], &u.txid[u.txid.len() - 6..])
                } else {
                    u.txid.clone()
                };
                ImportBrowserItem {
                    outpoint,
                    name: format!("1-sat item {short}:{}", u.vout),
                    shelf_label: u.address.clone(),
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoveryHints {
    pub txids: Vec<String>,
    pub satoshis: Option<u64>,
    pub items_count: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingImportIntent {
    pub kind: Option<ImportSourceKind>,
    pub source_id: Option<String>,
}

static RECOVERY_HINTS: OnceLock<Mutex<Option<RecoveryHints>>> = OnceLock::new();
static PENDING_IMPORT_INTENT: OnceLock<Mutex<Option<PendingImportIntent>>> = OnceLock::new();
static PENDING_IMPORT_NAV: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static STORE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn write_lock() -> &'static Mutex<()> {
    STORE_WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Serialize, Deserialize)]
struct PersistedKey {
    address: String,
    privkey_hex: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct PersistedSource {
    id: String,
    kind: String,
    label: String,
    #[serde(default)]
    handle: Option<String>,
    testnet: bool,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    js_secret: Option<serde_json::Value>,
    keys: Vec<PersistedKey>,
    handcash_shares: Option<(String, String)>,
    cash_utxos: Vec<LegacyUtxo>,
    item_utxos: Vec<LegacyUtxo>,
    #[serde(default)]
    cached_cash_sats: u64,
    #[serde(default)]
    cached_item_count: usize,
    #[serde(default)]
    has_scan: bool,
    scan_complete: bool,
    scan_error: Option<String>,
    last_sweep_txid: Option<String>,
    #[serde(default)]
    last_sweep_summary: Option<String>,
    #[serde(default)]
    checkpoint: ScanCheckpoint,
}

#[derive(Serialize, Deserialize)]
struct SealedSourcesEnvelope {
    v: u32,
    identity_key: String,
    chain: String,
    #[serde(default)]
    iv_b64: String,
    sealed_b64: String,
}

fn kind_from_str(raw: &str) -> ImportSourceKind {
    match raw {
        "handcash" => ImportSourceKind::HandCash,
        "twetch" => ImportSourceKind::Twetch,
        "yours" => ImportSourceKind::Yours,
        "wif" => ImportSourceKind::Wif,
        _ => ImportSourceKind::Phrase,
    }
}

fn to_persisted(src: &StoredLegacySource) -> PersistedSource {
    PersistedSource {
        id: src.id.clone(),
        kind: src.kind.as_str().to_string(),
        label: src.label.clone(),
        handle: src.handle.clone(),
        testnet: src.testnet,
        created_at: src.created_at,
        updated_at: src.updated_at,
        js_secret: src.js_secret.clone(),
        keys: src.keys.iter().map(|k| PersistedKey {
            address: k.address.clone(),
            privkey_hex: k.privkey.to_hex().to_string(),
            path: k.path.clone(),
        }).collect(),
        handcash_shares: src.handcash_shares.clone(),
        cash_utxos: src.cash_utxos.clone(),
        item_utxos: src.item_utxos.clone(),
        cached_cash_sats: src.cached_cash_sats,
        cached_item_count: src.cached_item_count,
        has_scan: src.has_scan,
        scan_complete: src.scan_complete,
        scan_error: src.scan_error.clone(),
        last_sweep_txid: src.last_sweep_txid.clone(),
        last_sweep_summary: src.last_sweep_summary.clone(),
        checkpoint: src.checkpoint.clone(),
    }
}

fn from_persisted(p: PersistedSource) -> Result<StoredLegacySource, String> {
    let mut keys = Vec::with_capacity(p.keys.len());
    for k in p.keys {
        let privkey = SecretKeyBytes::from_hex(&k.privkey_hex)
            .map_err(|e| format!("Corrupted persisted legacy key: {e}"))?;
        keys.push(DerivedLegacyKey { address: k.address, privkey, path: k.path });
    }
    Ok(StoredLegacySource {
        id: p.id,
        kind: kind_from_str(&p.kind),
        label: p.label,
        handle: p.handle,
        testnet: p.testnet,
        created_at: p.created_at,
        updated_at: p.updated_at,
        js_secret: p.js_secret,
        keys,
        handcash_shares: p.handcash_shares,
        cash_utxos: p.cash_utxos,
        item_utxos: p.item_utxos,
        cached_cash_sats: p.cached_cash_sats,
        cached_item_count: p.cached_item_count,
        has_scan: p.has_scan || p.scan_complete,
        scan_complete: p.scan_complete,
        scan_error: p.scan_error,
        last_sweep_txid: p.last_sweep_txid,
        last_sweep_summary: p.last_sweep_summary,
        checkpoint: p.checkpoint,
    })
}

fn active_root_key_bytes(services: &AppServices, scope: &AccountScope) -> Result<[u8; 32], String> {
    let guard = services.session.lock().map_err(|_| "Session lock poisoned.".to_string())?;
    let active = guard.as_ref().ok_or_else(|| "Unlock your wallet to access imported sources.".to_string())?;
    if !active.summary.identity_key.eq_ignore_ascii_case(&scope.identity_key)
        || !active.summary.chain.eq_ignore_ascii_case(&scope.chain)
    {
        return Err("Active account does not match legacy import scope.".into());
    }
    Ok(*active.deriver.root_key().as_bytes())
}

fn account_sealing_key(services: &AppServices, scope: &AccountScope) -> Result<[u8; 32], String> {
    let root_bytes = active_root_key_bytes(services, scope)?;
    let mut hasher = Sha256::new();
    hasher.update(b"handcash-legacy-import-seal-v1:");
    hasher.update(root_bytes);
    hasher.update(scope.identity_key.as_bytes());
    hasher.update(b":");
    hasher.update(scope.chain.as_bytes());
    let digest = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    Ok(key)
}

/// Exact HKDF-SHA256 key derivation from JS `src/wallet/import/store.ts` (`sealKey`).
fn js_import_sealing_key_for_id(services: &AppServices, scope: &AccountScope, identity_key: &str) -> Result<[u8; 32], String> {
    let root_bytes = active_root_key_bytes(services, scope)?;
    let hk = Hkdf::<Sha256>::new(Some(JS_IMPORT_STORE_KEY.as_bytes()), &root_bytes);
    let info = format!("{}:{}", scope.chain, identity_key.trim());
    let mut okm = [0u8; 32];
    hk.expand(info.as_bytes(), &mut okm)
        .map_err(|_| "HKDF key derivation failed for JS import store.".to_string())?;
    Ok(okm)
}

fn js_import_sealing_key(services: &AppServices, scope: &AccountScope) -> Result<[u8; 32], String> {
    js_import_sealing_key_for_id(services, scope, &scope.identity_key.trim().to_ascii_lowercase())
}

#[derive(Serialize, Deserialize)]
struct JsSealedRecordV1 {
    v: u32,
    iv: String,
    ct: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct JsSealedSourceEntryV2 {
    id: String,
    #[serde(rename = "updatedAt")]
    updated_at: i64,
    iv: String,
    ct: String,
}

#[derive(Serialize, Deserialize)]
struct JsSealedRecordV2 {
    v: u32,
    sources: Vec<JsSealedSourceEntryV2>,
}

fn js_import_v2_aad(id: &str, updated_at: i64) -> Vec<u8> {
    format!("hc-import/2 {id} {updated_at}").into_bytes()
}

fn decode_js_sources_raw(services: &AppServices, scope: &AccountScope, raw: &str) -> Result<Vec<serde_json::Value>, String> {
    let val: serde_json::Value = serde_json::from_str(raw)
        .map_err(|_| "JS imported sources record is malformed.".to_string())?;
    let version = val.get("v").and_then(|v| v.as_u64()).unwrap_or(0);
    let key = js_import_sealing_key(services, scope)?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "Invalid AES-GCM key.".to_string())?;
    if version == 1 {
        let record: JsSealedRecordV1 = serde_json::from_value(val)
            .map_err(|_| "JS imported sources v1 record is malformed.".to_string())?;
        let iv = BASE64.decode(record.iv.trim()).map_err(|_| "Invalid JS import IV.".to_string())?;
        if iv.len() != 12 {
            return Err("Invalid JS import nonce length.".into());
        }
        let ct = BASE64.decode(record.ct.trim()).map_err(|_| "Invalid JS import ciphertext.".to_string())?;
        let plain = cipher
            .decrypt(Nonce::from_slice(&iv), ct.as_slice())
            .map_err(|_| "Could not decrypt JS imported sources for this account.".to_string())?;
        let parsed: serde_json::Value = serde_json::from_slice(&plain)
            .map_err(|_| "Could not parse decrypted JS imported sources.".to_string())?;
        return Ok(parsed.as_array().cloned().unwrap_or_default());
    }
    if version == 2 {
        let record: JsSealedRecordV2 = serde_json::from_value(val)
            .map_err(|_| "JS imported sources v2 record is malformed.".to_string())?;
        let mut out = Vec::new();
        for entry in record.sources {
            let iv = BASE64.decode(entry.iv.trim()).map_err(|_| "Invalid JS import IV.".to_string())?;
            if iv.len() != 12 { continue; }
            let ct = BASE64.decode(entry.ct.trim()).map_err(|_| "Invalid JS import ciphertext.".to_string())?;
            let aad = js_import_v2_aad(&entry.id, entry.updated_at);
            let plain = cipher
                .decrypt(Nonce::from_slice(&iv), Payload { msg: ct.as_slice(), aad: &aad })
                .map_err(|_| "Could not decrypt JS imported source for this account.".to_string())?;
            if let Ok(item) = serde_json::from_slice::<serde_json::Value>(&plain) {
                out.push(item);
            }
        }
        return Ok(out);
    }
    Err("Saved imports were written by a newer version.".into())
}

fn encode_js_sources_raw(services: &AppServices, scope: &AccountScope, items: &[serde_json::Value]) -> Result<String, String> {
    let key = js_import_sealing_key(services, scope)?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "Invalid AES-GCM key.".to_string())?;
    let mut sources = Vec::with_capacity(items.len());
    for item in items {
        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        if id.is_empty() { continue; }
        let updated_at = item
            .get("updatedAt")
            .or_else(|| item.get("createdAt"))
            .and_then(|v| v.as_i64())
            .unwrap_or_else(now_ms);
        let mut iv = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut iv);
        let mut plain = serde_json::to_vec(item).map_err(|e| format!("Could not serialize JS import source: {e}"))?;
        let aad = js_import_v2_aad(&id, updated_at);
        let ct = cipher
            .encrypt(Nonce::from_slice(&iv), Payload { msg: plain.as_slice(), aad: &aad })
            .map_err(|_| "Could not encrypt JS import source.".to_string())?;
        for b in &mut plain { *b = 0; }
        sources.push(JsSealedSourceEntryV2 {
            id,
            updated_at,
            iv: BASE64.encode(iv),
            ct: BASE64.encode(ct),
        });
    }
    let record = JsSealedRecordV2 { v: 2, sources };
    serde_json::to_string(&record).map_err(|e| format!("Could not encode JS import record: {e}"))
}

fn to_js_source_value(src: &StoredLegacySource) -> Option<serde_json::Value> {
    let secret = src.js_secret.clone().or_else(|| {
        if let Some((ref first, ref second)) = src.handcash_shares {
            Some(serde_json::json!({ "kind": "handcash", "first": first, "second": second }))
        } else {
            None
        }
    })?;
    let fingerprint = src.keys.first().map(|k| k.address.clone()).unwrap_or_default();
    let created_at = if src.created_at > 0 { src.created_at } else { now_ms() };
    let updated_at = if src.updated_at > 0 { src.updated_at } else { created_at };
    let handle = src.handle.as_ref().map(|h| serde_json::json!({
        "handle": h,
        "pubkey": null,
        "match": null,
        "checkedAt": updated_at,
        "error": null,
    }));
    let scan = if src.has_scan || src.scan_complete || src.cash_sats() > 0 || src.item_count() > 0 {
        let addresses: Vec<serde_json::Value> = src.keys.iter().map(|k| {
            serde_json::json!({ "address": k.address, "path": k.path })
        }).collect();
        let holdings = if src.cash_sats() > 0 || src.item_count() > 0 {
            vec![serde_json::json!({
                "address": fingerprint,
                "cashSats": src.cash_sats(),
                "itemCount": src.item_count(),
            })]
        } else {
            Vec::new()
        };
        Some(serde_json::json!({
            "at": updated_at,
            "complete": src.scan_complete,
            "checked": src.keys.len(),
            "addresses": addresses,
            "holdings": holdings,
        }))
    } else {
        None
    };
    Some(serde_json::json!({
        "id": src.id,
        "kind": src.kind.as_str(),
        "label": src.label,
        "createdAt": created_at,
        "updatedAt": updated_at,
        "fingerprint": fingerprint,
        "secret": secret,
        "handle": handle,
        "scan": scan,
        "lastSweep": null,
    }))
}

fn decode_js_sources_at_key(services: &AppServices, scope: &AccountScope, storage_key: &str) -> Result<Vec<serde_json::Value>, String> {
    let Some(raw) = services.durable.try_get(storage_key)? else {
        return Ok(Vec::new());
    };
    decode_js_sources_raw(services, scope, &raw)
}

fn decode_js_sources_json(services: &AppServices, scope: &AccountScope) -> Result<Vec<serde_json::Value>, String> {
    let mut combined = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for storage_key in scope.js_storage_candidate_keys() {
        if let Ok(items) = decode_js_sources_at_key(services, scope, &storage_key) {
            for item in items {
                let id = item.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                if id.is_empty() || seen_ids.insert(id) {
                    combined.push(item);
                }
            }
        }
    }
    Ok(combined)
}

#[cfg(test)]
fn write_js_sources_at_key(services: &AppServices, scope: &AccountScope, storage_key: &str, items: &[serde_json::Value]) -> Result<(), String> {
    if items.is_empty() {
        return services.durable.try_remove(storage_key);
    }
    let encoded = encode_js_sources_raw(services, scope, items)?;
    services.durable.try_set(storage_key, &encoded, false)
}

#[cfg(test)]
fn write_js_sources_json(services: &AppServices, scope: &AccountScope, items: &[serde_json::Value]) -> Result<(), String> {
    write_js_sources_at_key(services, scope, &scope.js_storage_key(), items)
}

fn convert_js_source(val: &serde_json::Value, testnet: bool) -> Option<StoredLegacySource> {
    let id = val.get("id")?.as_str()?.trim().to_string();
    if id.is_empty() { return None; }
    let kind = kind_from_str(val.get("kind").and_then(|v| v.as_str()).unwrap_or("phrase"));
    let label = val
        .get("label")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(kind.label())
        .to_string();
    let handle = val
        .get("handle")
        .and_then(|h| h.get("handle"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let secret = val.get("secret")?;
    let fields = match kind {
        ImportSourceKind::HandCash => SecretFields {
            primary: secret.get("first").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
            secondary: secret.get("second").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
            passphrase: String::new(),
            label: label.clone(),
        },
        ImportSourceKind::Phrase | ImportSourceKind::Twetch => SecretFields {
            primary: secret.get("mnemonic").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
            secondary: String::new(),
            passphrase: secret.get("passphrase").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
            label: label.clone(),
        },
        ImportSourceKind::Wif => {
            let joined = secret
                .get("wifs")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            SecretFields { primary: joined, label: label.clone(), ..Default::default() }
        }
        ImportSourceKind::Yours => {
            let mut obj = serde_json::Map::new();
            if let Some(m) = secret.get("mnemonic").and_then(|v| v.as_str()) {
                obj.insert("mnemonic".into(), serde_json::Value::String(m.to_string()));
            }
            if let Some(keys) = secret.get("keys").and_then(|v| v.as_array()) {
                for k in keys {
                    let role = k.get("role").and_then(|v| v.as_str()).unwrap_or_default();
                    let wif = k.get("wif").and_then(|v| v.as_str()).unwrap_or_default();
                    let field = match role {
                        "pay" => "payPk",
                        "ord" => "ordPk",
                        "identity" => "identityPk",
                        _ => continue,
                    };
                    obj.insert(field.into(), serde_json::Value::String(wif.to_string()));
                }
            }
            SecretFields {
                primary: serde_json::Value::Object(obj).to_string(),
                label: label.clone(),
                ..Default::default()
            }
        }
    };

    let mut src = parse_import_secret(kind, &fields, testnet).ok()?;
    src.id = id;
    src.label = label;
    src.handle = handle;
    src.js_secret = Some(secret.clone());
    if let Some(ca) = val.get("createdAt").and_then(|v| v.as_i64()) {
        src.created_at = ca;
    }
    if let Some(ua) = val.get("updatedAt").and_then(|v| v.as_i64()) {
        src.updated_at = ua;
    } else if src.created_at > 0 {
        src.updated_at = src.created_at;
    }

    // Preserve any extra HandCash paths discovered during the JS scan so rescans/sweeps cover them.
    if let Some(scan) = val.get("scan").filter(|s| !s.is_null()) {
        src.has_scan = true;
        src.scan_complete = scan.get("complete").and_then(|v| v.as_bool()).unwrap_or(false);
        if let Some(holdings) = scan.get("holdings").and_then(|v| v.as_array()) {
            let mut cash_sats = 0u64;
            let mut item_count = 0usize;
            for h in holdings {
                cash_sats = cash_sats.saturating_add(h.get("cashSats").and_then(|v| v.as_u64()).unwrap_or(0));
                item_count = item_count.saturating_add(h.get("itemCount").and_then(|v| v.as_u64()).unwrap_or(0) as usize);
            }
            src.cached_cash_sats = cash_sats;
            src.cached_item_count = item_count;
        }
        if kind == ImportSourceKind::HandCash {
            if let Ok(Some(mut keyring)) = src.handcash_keyring() {
                let mut seen: BTreeSet<String> = src.keys.iter().map(|k| k.address.clone()).collect();
                if let Some(addrs) = scan.get("addresses").and_then(|v| v.as_array()) {
                    for a in addrs {
                        let Some(path) = a.get("path").and_then(|v| v.as_str()) else { continue };
                        if let Ok(sk) = keyring.private_key_at(path) {
                            if let Ok(addr) = sk.p2pkh_address(testnet) {
                                if seen.insert(addr.clone()) {
                                    src.checkpoint.verified_paths.insert(path.to_string(), addr.clone());
                                    src.keys.push(DerivedLegacyKey { address: addr, privkey: sk, path: path.to_string() });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(last) = val.get("lastSweep").filter(|v| !v.is_null()) {
        let cash = last.get("cashSats").and_then(|v| v.as_u64()).unwrap_or(0);
        let items = last.get("items").and_then(|v| v.as_u64()).unwrap_or(0);
        let failed = last.get("failed").and_then(|v| v.as_u64()).unwrap_or(0);
        let status = last.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let mut parts = vec![format!("{} sats", cash), format!("{} items", items)];
        if failed > 0 { parts.push(format!("{failed} failed")); }
        let suffix = match status {
            "paused" => " (paused)",
            "partial" => " (needs attention)",
            _ => "",
        };
        src.last_sweep_summary = Some(format!("Last import{suffix}: {}", parts.join(" · ")));
    }

    Some(src)
}

fn decode_rust_account_map_raw(services: &AppServices, scope: &AccountScope, raw: &str) -> Result<BTreeMap<String, StoredLegacySource>, String> {
    let env: SealedSourcesEnvelope = serde_json::from_str(raw)
        .map_err(|_| "Persisted legacy import store is malformed.".to_string())?;
    if (env.v != LEGACY_IMPORT_ENVELOPE_VERSION && env.v != LEGACY_IMPORT_ENVELOPE_V2)
        || !env.identity_key.eq_ignore_ascii_case(&scope.identity_key)
        || !env.chain.eq_ignore_ascii_case(&scope.chain)
    {
        return Err("Legacy import store account scope mismatch.".into());
    }
    let sealing_key = account_sealing_key(services, scope)?;
    let cipher_bytes = BASE64.decode(env.sealed_b64.trim()).map_err(|_| "Corrupted sealed legacy import payload.".to_string())?;
    let plaintext = if env.v == LEGACY_IMPORT_ENVELOPE_V2 {
        let iv = BASE64.decode(env.iv_b64.trim()).map_err(|_| "Corrupted legacy import IV.".to_string())?;
        if iv.len() != 12 {
            return Err("Invalid legacy import nonce length.".into());
        }
        let cipher = Aes256Gcm::new_from_slice(&sealing_key).map_err(|_| "Invalid AES-GCM key.".to_string())?;
        let aad = format!("hc-legacy-imports/2:{}:{}", scope.chain, scope.identity_key);
        cipher
            .decrypt(Nonce::from_slice(&iv), Payload { msg: cipher_bytes.as_slice(), aad: aad.as_bytes() })
            .map_err(|_| "Could not unseal legacy import store for this account.".to_string())?
    } else {
        decrypt_brc2(&sealing_key, &cipher_bytes).map_err(|_| "Could not unseal legacy import store for this account.".to_string())?
    };
    let persisted: Vec<PersistedSource> = serde_json::from_slice(&plaintext).map_err(|_| "Could not parse unsealed legacy import store.".to_string())?;
    let mut map = BTreeMap::new();
    for item in persisted {
        let src = from_persisted(item)?;
        map.insert(src.id.clone(), src);
    }
    Ok(map)
}

fn encode_rust_account_map_raw(services: &AppServices, scope: &AccountScope, map: &BTreeMap<String, StoredLegacySource>) -> Result<String, String> {
    let sealing_key = account_sealing_key(services, scope)?;
    let persisted: Vec<PersistedSource> = map.values().map(to_persisted).collect();
    let mut plaintext = serde_json::to_vec(&persisted).map_err(|e| format!("Could not serialize legacy import sources: {e}"))?;
    let cipher = Aes256Gcm::new_from_slice(&sealing_key).map_err(|_| "Invalid AES-GCM key.".to_string())?;
    let mut iv = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut iv);
    let aad = format!("hc-legacy-imports/2:{}:{}", scope.chain, scope.identity_key);
    let sealed = cipher
        .encrypt(Nonce::from_slice(&iv), Payload { msg: plaintext.as_slice(), aad: aad.as_bytes() })
        .map_err(|_| "Could not seal legacy import sources.".to_string())?;
    for b in &mut plaintext { *b = 0; }
    let env = SealedSourcesEnvelope {
        v: LEGACY_IMPORT_ENVELOPE_V2,
        identity_key: scope.identity_key.clone(),
        chain: scope.chain.clone(),
        iv_b64: BASE64.encode(iv),
        sealed_b64: BASE64.encode(sealed),
    };
    serde_json::to_string(&env).map_err(|e| format!("Could not encode legacy import envelope: {e}"))
}

fn load_rust_account_map_locked(services: &AppServices, scope: &AccountScope) -> Result<BTreeMap<String, StoredLegacySource>, String> {
    let mut combined = BTreeMap::new();
    for storage_key in scope.storage_key_candidates() {
        let Some(raw) = services.durable.try_get(&storage_key)? else {
            continue;
        };
        if let Ok(part) = decode_rust_account_map_raw(services, scope, &raw) {
            for (id, src) in part {
                let replace = combined
                    .get(&id)
                    .map(|prev: &StoredLegacySource| src.updated_at >= prev.updated_at)
                    .unwrap_or(true);
                if replace {
                    combined.insert(id, src);
                }
            }
        }
    }
    Ok(combined)
}

fn imported_source_tombstones(services: &AppServices, scope: &AccountScope) -> BTreeMap<String, i64> {
    let ik = scope.identity_key.trim().to_ascii_lowercase();
    let ch = if scope.chain.trim().eq_ignore_ascii_case("test") { "test" } else { "main" };
    let key = format!("{}:wallet:{ch}:{}:{ik}", crate::account_metadata::KEY_ACCOUNT_TOMBSTONES, scope.account_index);
    services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<crate::account_metadata::AccountMetaTombstones>(&raw).ok())
        .map(|ts| ts.imported_sources)
        .unwrap_or_default()
}

fn load_account_map_locked(services: &AppServices, scope: &AccountScope) -> Result<BTreeMap<String, StoredLegacySource>, String> {
    let mut map = load_rust_account_map_locked(services, scope)?;
    let testnet = scope.chain.eq_ignore_ascii_case("test");
    if let Ok(js_items) = decode_js_sources_json(services, scope) {
        for val in &js_items {
            if let Some(src) = convert_js_source(val, testnet) {
                let replace = map
                    .get(&src.id)
                    .map(|prev| src.updated_at > prev.updated_at)
                    .unwrap_or(true);
                if replace {
                    map.insert(src.id.clone(), src);
                }
            }
        }
    }
    let tombstones = imported_source_tombstones(services, scope);
    if !tombstones.is_empty() {
        map.retain(|id, src| {
            let del_at = tombstones.get(id).copied().unwrap_or(0);
            !(del_at > 0 && del_at >= src.updated_at)
        });
    }
    Ok(map)
}

pub fn save_source_for_account(services: &AppServices, scope: &AccountScope, mut src: StoredLegacySource) -> Result<bool, String> {
    let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    if src.created_at <= 0 { src.created_at = now; }
    src.updated_at = now;
    let js_val = to_js_source_value(&src);
    let key = scope.storage_key();
    let existing = services.durable.update_with(&key, |current| {
        let mut map = match current {
            Some(raw) => decode_rust_account_map_raw(services, scope, &raw)?,
            None => BTreeMap::new(),
        };
        let existing = map.contains_key(&src.id);
        map.insert(src.id.clone(), src);
        let encoded = encode_rust_account_map_raw(services, scope, &map)?;
        Ok((Some(encoded), existing))
    })?;
    // Also mirror into wire-compatible v2 per-source sealed `handcash.import.sources.v1` so
    // saved imports replicate seamlessly across Rust Desktop, TS Desktop, and Mobile.
    if let Some(js_item) = js_val {
        let js_key = scope.js_storage_key();
        let item_id = js_item.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let _ = services.durable.update_with(&js_key, |current| {
            let mut items = match current {
                Some(raw) => decode_js_sources_raw(services, scope, &raw).unwrap_or_default(),
                None => Vec::new(),
            };
            items.retain(|v| v.get("id").and_then(|s| s.as_str()) != Some(item_id.as_str()));
            items.push(js_item.clone());
            let encoded = encode_js_sources_raw(services, scope, &items)?;
            Ok((Some(encoded), ()))
        });
    }
    services.schedule_account_metadata_sync();
    Ok(existing)
}

/// Delete a saved legacy import source from both Rust and JS durable stores for this account.
pub fn remove_source_for_account(services: &AppServices, scope: &AccountScope, id: &str) -> Result<bool, String> {
    let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut removed = false;
    for key in scope.storage_key_candidates() {
        let key_removed = services.durable.update_with(&key, |current| {
            let Some(raw) = current else {
                return Ok((None, false));
            };
            let Ok(mut rust_map) = decode_rust_account_map_raw(services, scope, &raw) else {
                return Ok((Some(raw), false));
            };
            if rust_map.remove(id).is_none() {
                return Ok((Some(raw), false));
            }
            if rust_map.is_empty() {
                Ok((None, true))
            } else {
                let encoded = encode_rust_account_map_raw(services, scope, &rust_map)?;
                Ok((Some(encoded), true))
            }
        })?;
        if key_removed {
            removed = true;
        }
    }
    for storage_key in scope.js_storage_candidate_keys() {
        let js_removed = services.durable.update_with(&storage_key, |current| {
            let Some(raw) = current else {
                return Ok((None, false));
            };
            let Ok(mut js_items) = decode_js_sources_raw(services, scope, &raw) else {
                return Ok((Some(raw), false));
            };
            let before = js_items.len();
            js_items.retain(|v| v.get("id").and_then(|s| s.as_str()) != Some(id));
            if js_items.len() == before {
                return Ok((Some(raw), false));
            }
            if js_items.is_empty() {
                Ok((None, true))
            } else {
                let encoded = encode_js_sources_raw(services, scope, &js_items)?;
                Ok((Some(encoded), true))
            }
        })?;
        if js_removed {
            removed = true;
        }
    }
    if removed {
        crate::account_metadata::record_account_tombstone(
            &services.durable,
            &scope.chain,
            scope.account_index,
            &scope.identity_key,
            "importedSources",
            id,
        );
        services.schedule_account_metadata_sync();
    }
    Ok(removed)
}

pub fn get_source_for_account(services: &AppServices, scope: &AccountScope, id: &str) -> Option<StoredLegacySource> {
    let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
    load_account_map_locked(services, scope).ok().and_then(|mut map| map.remove(id))
}

pub fn list_sources_for_account(services: &AppServices, scope: &AccountScope) -> Vec<StoredLegacySource> {
    let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
    load_account_map_locked(services, scope).map(|m| m.into_values().collect()).unwrap_or_default()
}

pub fn list_sources_for_active(services: &AppServices) -> Vec<StoredLegacySource> {
    let Some(summary) = services.current_session_summary() else { return Vec::new(); };
    list_sources_for_account(services, &AccountScope::from_summary(&summary))
}

pub fn get_source_for_active(services: &AppServices, id: &str) -> Option<StoredLegacySource> {
    let summary = services.current_session_summary()?;
    get_source_for_account(services, &AccountScope::from_summary(&summary), id)
}

pub fn remember_recovery_hints(hints: RecoveryHints) {
    let mut g = RECOVERY_HINTS
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *g = Some(hints);
}

pub fn current_recovery_hints() -> Option<RecoveryHints> {
    RECOVERY_HINTS
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn clear_recovery_hints() {
    let mut g = RECOVERY_HINTS
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *g = None;
}

pub fn request_import_kind(kind: ImportSourceKind) {
    let mut g = PENDING_IMPORT_INTENT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *g = Some(PendingImportIntent {
        kind: Some(kind),
        source_id: None,
    });
    PENDING_IMPORT_NAV.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn request_imported_source(source_id: String) {
    let mut g = PENDING_IMPORT_INTENT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *g = Some(PendingImportIntent {
        kind: Some(ImportSourceKind::HandCash),
        source_id: Some(source_id),
    });
    PENDING_IMPORT_NAV.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn consume_pending_import_navigation() -> bool {
    PENDING_IMPORT_NAV.swap(false, std::sync::atomic::Ordering::SeqCst)
}

pub fn take_pending_import_intent() -> Option<PendingImportIntent> {
    PENDING_IMPORT_INTENT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

pub fn clear_pending_import_intent() {
    let mut g = PENDING_IMPORT_INTENT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *g = None;
    PENDING_IMPORT_NAV.store(false, std::sync::atomic::Ordering::SeqCst);
    clear_recovery_hints();
}

/// Parse a Base58Check Bitcoin WIF private key (compressed or uncompressed, main or test).
pub fn parse_wif(raw: &str) -> Result<(SecretKeyBytes, bool), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("WIF private key is empty.".into());
    }
    let decoded = bs58::decode(trimmed)
        .with_check(None)
        .into_vec()
        .map_err(|_| "Invalid WIF private key (Base58Check failed).".to_string())?;
    if decoded.len() != 33 && decoded.len() != 34 {
        return Err("Invalid WIF private key length.".into());
    }
    let testnet = match decoded[0] {
        0x80 => false,
        0xef => true,
        _ => return Err("Unsupported WIF network prefix.".into()),
    };
    if decoded.len() == 34 && decoded[33] != 0x01 {
        return Err("Invalid WIF compression flag.".into());
    }
    let mut key_bytes = [0u8; 32];
    key_bytes.copy_from_slice(&decoded[1..33]);
    let sk = SecretKeyBytes::from_bytes(key_bytes)
        .map_err(|e| format!("Invalid WIF key scalar: {e}"))?;
    Ok((sk, testnet))
}

/// Standard HandCash probe paths registered for every legacy account.
pub const HANDCASH_UTXO_SET_PROBE_PATHS: &[&str] = &[
    "m/2/0", "m/1/0", "m/0/0", "m/3/0", "m/4/0", "m/5/0", "m/9/0",
];

/// HandCash paymail PKI endpoint for legacy handle ownership probing.
pub const HANDCASH_PKI_BASE_URL: &str = "https://cloud.handcash.io/api/bsvalias/id";
const HANDLE_PROBE_ROOTS: u32 = 10;
const HANDLE_PROBE_INDICES: u32 = 5;

/// Result of probing whether a legacy HandCash export owns `$handle` via paymail PKI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandleProbe {
    pub handle: String,
    /// Identity key HandCash PKI returned, or None when it did not answer.
    pub pubkey: Option<String>,
    /// Share path whose composed key matches `pubkey`.
    #[serde(rename = "match")]
    pub matched_path: Option<String>,
    #[serde(rename = "checkedAt")]
    pub checked_at: i64,
    pub error: Option<String>,
}

/// Normalize a legacy HandCash handle (`$alice`, `alice@handcash.io`, `alice`).
pub fn normalize_handcash_handle(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_dollar = trimmed.strip_prefix('$').unwrap_or(trimmed);
    let lower = without_dollar.to_ascii_lowercase();
    let handle = lower.strip_suffix("@handcash.io").unwrap_or(&lower);
    if handle.is_empty() || handle.len() > 50 {
        return None;
    }
    let bytes = handle.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return None;
    }
    if !bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'.' | b'_' | b'-')) {
        return None;
    }
    Some(handle.to_string())
}

/// Paths whose composed key is compared against the handle's PKI identity key.
pub fn handle_probe_paths() -> Vec<String> {
    let mut paths = Vec::with_capacity(1 + (HANDLE_PROBE_ROOTS * HANDLE_PROBE_INDICES) as usize);
    paths.push("m".to_string());
    for root in 0..HANDLE_PROBE_ROOTS {
        for i in 0..HANDLE_PROBE_INDICES {
            paths.push(format!("m/{root}/{i}"));
        }
    }
    paths
}

/// Compare a HandCash keyring's composed keys against a PKI compressed public key hex.
pub fn match_handle_key(keyring: &mut HandCashKeyring, pubkey: &str) -> Option<String> {
    let wanted = pubkey.trim().to_ascii_lowercase();
    if wanted.len() != 66 || (!wanted.starts_with("02") && !wanted.starts_with("03")) {
        return None;
    }
    for path in handle_probe_paths() {
        if let Ok(sk) = keyring.private_key_at(&path) {
            if let Ok(pk) = sk.public_key_hex() {
                if pk.to_ascii_lowercase() == wanted {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Probe whether `keyring` owns `raw_handle` by querying HandCash paymail PKI.
pub fn probe_handcash_handle(
    raw_handle: &str,
    keyring: &mut HandCashKeyring,
) -> Result<HandleProbe, String> {
    probe_handcash_handle_with_base(raw_handle, keyring, HANDCASH_PKI_BASE_URL)
}

/// Probe handle ownership against a configurable PKI base URL (used by tests).
pub fn probe_handcash_handle_with_base(
    raw_handle: &str,
    keyring: &mut HandCashKeyring,
    pki_base: &str,
) -> Result<HandleProbe, String> {
    let handle = normalize_handcash_handle(raw_handle)
        .ok_or_else(|| "Enter a HandCash handle, e.g. $alice".to_string())?;
    let base = HandleProbe {
        handle: handle.clone(),
        pubkey: None,
        matched_path: None,
        checked_at: now_ms(),
        error: None,
    };
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => return Ok(HandleProbe { error: Some(e.to_string()), ..base }),
    };
    let url = format!("{}/{}@handcash.io", pki_base.trim_end_matches('/'), handle);
    let resp = match client.get(&url).header("accept", "application/json").send() {
        Ok(r) => r,
        Err(e) => return Ok(HandleProbe { error: Some(e.to_string()), ..base }),
    };
    if resp.status().as_u16() == 404 {
        return Ok(HandleProbe {
            error: Some("HandCash does not know that handle".into()),
            ..base
        });
    }
    if !resp.status().is_success() {
        return Ok(HandleProbe {
            error: Some(format!("HandCash PKI {}", resp.status().as_u16())),
            ..base
        });
    }
    let body: serde_json::Value = match resp.json() {
        Ok(v) => v,
        Err(e) => return Ok(HandleProbe { error: Some(e.to_string()), ..base }),
    };
    let pubkey = body
        .get("pubkey")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| {
            s.len() == 66
                && (s.starts_with("02") || s.starts_with("03"))
                && s.bytes().all(|b| b.is_ascii_hexdigit())
        });
    let Some(pubkey) = pubkey else {
        return Ok(HandleProbe {
            error: Some("HandCash PKI returned no identity key".into()),
            ..base
        });
    };
    let matched_path = match_handle_key(keyring, &pubkey);
    Ok(HandleProbe {
        pubkey: Some(pubkey),
        matched_path,
        ..base
    })
}

/// Probe a stored HandCash legacy source against paymail PKI and persist the verified handle.
pub fn probe_source_handcash_handle(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    raw_handle: &str,
) -> Result<HandleProbe, String> {
    probe_source_handcash_handle_with_base(services, scope, source_id, raw_handle, HANDCASH_PKI_BASE_URL)
}

pub fn probe_source_handcash_handle_with_base(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    raw_handle: &str,
    pki_base: &str,
) -> Result<HandleProbe, String> {
    let mut src = get_source_for_account(services, scope, source_id)
        .ok_or_else(|| "Legacy source not found for this account.".to_string())?;
    let mut keyring = src
        .handcash_keyring()?
        .ok_or_else(|| "Handle ownership probing requires a HandCash legacy export.".to_string())?;
    let probe = probe_handcash_handle_with_base(raw_handle, &mut keyring, pki_base)?;
    if probe.matched_path.is_some() {
        src.handle = Some(probe.handle.clone());
        save_source_for_account(services, scope, src)?;
    }
    Ok(probe)
}

/// Extract every Base58 extended key (`xprv`/`tprv`/`xpub`/`tpub`) from pasted text.
pub fn extract_extended_keys(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| {
            tok.len() >= 104
                && (tok.starts_with("xprv") || tok.starts_with("tprv") || tok.starts_with("xpub") || tok.starts_with("tpub"))
        })
        .map(ToString::to_string)
        .collect()
}

/// Why one HandCash share key was rejected, or `None` when valid mainnet `xprv`.
pub fn describe_key_problem(input: &str) -> Option<String> {
    let key = input.trim();
    if key.is_empty() { return Some("Paste the key here.".into()); }
    if key.starts_with("xpub") {
        return Some("This is a public key (xpub). Recovery needs the private key, which starts with xprv.".into());
    }
    if key.starts_with("tprv") || key.starts_with("tpub") {
        return Some("This is a testnet key. HandCash wallets use mainnet keys, which start with xprv.".into());
    }
    if !key.starts_with("xprv") {
        return Some("An extended private key starts with xprv.".into());
    }
    match Bip32Node::from_xprv(key) {
        Ok((_, false)) => None,
        _ => Some("This key is not valid. Make sure it was copied in full, with no characters missing or changed.".into()),
    }
}

/// Why a pair of HandCash share keys was rejected, naming the field at fault, or `None`.
pub fn describe_key_pair_problem(first: &str, second: &str) -> Option<String> {
    if let Some(p) = describe_key_problem(first) { return Some(format!("First key: {p}")); }
    if let Some(p) = describe_key_problem(second) { return Some(format!("Second key: {p}")); }
    if first.trim() == second.trim() {
        return Some("Both fields hold the same key. Enter the two different keys from your export.".into());
    }
    None
}

/// Full HandCash two-party multiplicative HD keyring (`d = (d1 * d2) mod n`).
#[derive(Clone)]
pub struct HandCashKeyring {
    share_one: Bip32Node,
    share_two: Bip32Node,
    root_cache: BTreeMap<String, (Bip32Node, Bip32Node)>,
}

impl HandCashKeyring {
    pub fn from_extended_keys(first: &str, second: &str) -> Result<Self, String> {
        if let Some(problem) = describe_key_pair_problem(first, second) {
            return Err(problem);
        }
        let (share_one, _) = Bip32Node::from_xprv(first.trim()).map_err(|e| e.to_string())?;
        let (share_two, _) = Bip32Node::from_xprv(second.trim()).map_err(|e| e.to_string())?;
        Ok(Self { share_one, share_two, root_cache: BTreeMap::new() })
    }

    fn derive_root_pair(&mut self, root_path: &str) -> Result<(Bip32Node, Bip32Node), String> {
        if let Some(cached) = self.root_cache.get(root_path) {
            return Ok(cached.clone());
        }
        let pair = if root_path.is_empty() || root_path == "m" {
            (self.share_one.clone(), self.share_two.clone())
        } else {
            let a = self.share_one.derive_path(root_path).map_err(|e| format!("Invalid HandCash root path {root_path}: {e}"))?;
            let b = self.share_two.derive_path(root_path).map_err(|e| format!("Invalid HandCash root path {root_path}: {e}"))?;
            (a, b)
        };
        self.root_cache.insert(root_path.to_string(), pair.clone());
        Ok(pair)
    }

    pub fn private_key_at(&mut self, path: &str) -> Result<SecretKeyBytes, String> {
        let trimmed = path.trim();
        let (k1, k2) = if trimmed == "m" {
            (
                self.share_one.private_key().map_err(|e| e.to_string())?,
                self.share_two.private_key().map_err(|e| e.to_string())?,
            )
        } else {
            let sep = trimmed.rfind('/').ok_or_else(|| format!("Not a HandCash path: {trimmed}"))?;
            let root_path = &trimmed[..sep];
            let child_index: u32 = trimmed[sep + 1..].parse().map_err(|_| format!("Not a HandCash path: {trimmed}"))?;
            if child_index >= 0x8000_0000 {
                return Err(format!("Hardened child not supported in HandCash path: {trimmed}"));
            }
            let (r1, r2) = self.derive_root_pair(root_path)?;
            let c1 = r1.derive_child(child_index).map_err(|e| format!("Failed deriving share 1 at {trimmed}: {e}"))?.private_key().map_err(|e| e.to_string())?;
            let c2 = r2.derive_child(child_index).map_err(|e| format!("Failed deriving share 2 at {trimmed}: {e}"))?.private_key().map_err(|e| e.to_string())?;
            (c1, c2)
        };
        k1.mul_mod_n(&k2).map_err(|_| format!("Recovered an invalid key at {trimmed}."))
    }

    pub fn derive_initial_keys(&mut self, testnet: bool) -> Result<Vec<DerivedLegacyKey>, String> {
        let mut keys = Vec::new();
        let mut seen = BTreeSet::new();
        for &probe in HANDCASH_UTXO_SET_PROBE_PATHS {
            let sk = self.private_key_at(probe)?;
            let addr = sk.p2pkh_address(testnet).map_err(|e| e.to_string())?;
            if seen.insert(addr.clone()) {
                keys.push(DerivedLegacyKey { address: addr, privkey: sk, path: probe.to_string() });
            }
        }
        for root in 0..10u32 {
            for idx in 0..3u32 {
                let path = format!("m/{root}/{idx}");
                let sk = self.private_key_at(&path)?;
                let addr = sk.p2pkh_address(testnet).map_err(|e| e.to_string())?;
                if seen.insert(addr.clone()) {
                    keys.push(DerivedLegacyKey { address: addr, privkey: sk, path });
                }
            }
        }
        Ok(keys)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandCashUtxoRow {
    pub txid: String,
    pub vout: u32,
    pub satoshis: u64,
    pub script: String,
    pub address: String,
    pub path: String,
    pub utxo_type: String,
    pub status: String,
    pub height: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScriptShape {
    Empty, NonHex, OwnLockCase, OwnHashOtherForm, Other,
    P2pkhOther, P2pkhSibling, WrappedP2pkhOther, WrappedP2pkhSibling, CosignOther, CosignSibling,
}

impl ScriptShape {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty", Self::NonHex => "non-hex", Self::OwnLockCase => "own-lock-case",
            Self::OwnHashOtherForm => "own-hash-other-form", Self::Other => "other",
            Self::P2pkhOther => "p2pkh-other", Self::P2pkhSibling => "p2pkh-sibling",
            Self::WrappedP2pkhOther => "wrapped-p2pkh-other", Self::WrappedP2pkhSibling => "wrapped-p2pkh-sibling",
            Self::CosignOther => "cosign-other", Self::CosignSibling => "cosign-sibling",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct VerifiedUtxoSet {
    pub addresses: Vec<DerivedLegacyKey>,
    pub cash_utxos: Vec<LegacyUtxo>,
    pub item_utxos: Vec<LegacyUtxo>,
    pub rejected: usize,
    pub rejected_by_path: usize,
    pub rejected_by_address: usize,
    pub rejected_by_script: usize,
    pub unsupported: usize,
    pub script_shape_counts: BTreeMap<String, usize>,
    pub verified_paths: BTreeMap<String, String>,
}

fn is_valid_handcash_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("m/") else { return false; };
    let mut parts = rest.split('/');
    let (Some(root), Some(idx), None) = (parts.next(), parts.next(), parts.next()) else { return false; };
    root.len() == 1 && root.bytes().all(|b| b.is_ascii_digit()) && !idx.is_empty() && idx.len() <= 9 && idx.bytes().all(|b| b.is_ascii_digit())
}

fn p2pkh_lock_for_address(address: &str) -> Option<(String, String)> {
    let (_, h160) = decode_p2pkh_address(address).ok()?;
    let hash_hex = encode_hex(&h160);
    Some((format!("76a914{hash_hex}88ac"), hash_hex))
}

fn find_p2pkh_like(lower: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 50 <= bytes.len() {
        if &bytes[i..i + 6] == b"76a914" && &bytes[i + 46..i + 49] == b"88a" {
            let tail = bytes[i + 49];
            if tail == b'c' || tail == b'd' {
                let hash_slice = &lower[i + 6..i + 46];
                if hash_slice.bytes().all(|b| b.is_ascii_hexdigit()) {
                    out.push((hash_slice.to_string(), tail == b'd'));
                    i += 50;
                    continue;
                }
            }
        }
        i += 2;
    }
    out
}

fn classify_script_shape(script: &str, expected_lock: &str, expected_hash: &str) -> (ScriptShape, Vec<String>) {
    if script.is_empty() { return (ScriptShape::Empty, Vec::new()); }
    if script.len() % 2 != 0 || !script.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (ScriptShape::NonHex, Vec::new());
    }
    let lower = script.to_ascii_lowercase();
    if lower.contains(expected_lock) { return (ScriptShape::OwnLockCase, Vec::new()); }
    if lower.contains(expected_hash) { return (ScriptShape::OwnHashOtherForm, Vec::new()); }
    let found = find_p2pkh_like(&lower);
    if found.is_empty() { return (ScriptShape::Other, Vec::new()); }
    let all_cosign = found.iter().all(|(_, cosign)| *cosign);
    let hashes: Vec<String> = found.into_iter().map(|(h, _)| h).collect();
    let shape = if all_cosign { ScriptShape::CosignOther } else if lower.len() == 50 { ScriptShape::P2pkhOther } else { ScriptShape::WrappedP2pkhOther };
    (shape, hashes)
}

/// Fail-closed ownership & script verification for HandCash UTXO rows (35288965).
pub fn verify_handcash_utxo_set(
    keyring: &mut HandCashKeyring,
    utxos: &[HandCashUtxoRow],
    known_paths: &BTreeMap<String, String>,
    testnet: bool,
) -> VerifiedUtxoSet {
    let mut result = VerifiedUtxoSet::default();
    let mut derived_cache: BTreeMap<String, Option<(DerivedLegacyKey, String, String)>> = BTreeMap::new();
    let mut seen_outpoints: BTreeSet<String> = BTreeSet::new();
    let mut address_map: BTreeMap<String, DerivedLegacyKey> = BTreeMap::new();
    let mut deferred_script_shapes: Vec<(ScriptShape, Vec<String>)> = Vec::new();

    for row in utxos {
        if row.txid.len() != 64 || !row.txid.bytes().all(|b| b.is_ascii_hexdigit()) {
            result.rejected += 1; result.rejected_by_path += 1; continue;
        }
        let outpoint = format!("{}_{}", row.txid.to_ascii_lowercase(), row.vout);
        if !seen_outpoints.insert(outpoint) { continue; }
        if !is_valid_handcash_path(&row.path) {
            result.rejected += 1; result.rejected_by_path += 1; continue;
        }
        if !derived_cache.contains_key(&row.path) {
            let entry = (|| {
                let sk = keyring.private_key_at(&row.path).ok()?;
                let addr = sk.p2pkh_address(testnet).ok()?;
                let _ = known_paths.get(&row.path);
                let (lock, hash_hex) = p2pkh_lock_for_address(&addr)?;
                let dk = DerivedLegacyKey { address: addr.clone(), privkey: sk, path: row.path.clone() };
                result.verified_paths.insert(row.path.clone(), addr);
                Some((dk, lock, hash_hex))
            })();
            derived_cache.insert(row.path.clone(), entry);
        }
        let Some(Some((dk, expected_lock, expected_hash))) = derived_cache.get(&row.path) else {
            result.rejected += 1; result.rejected_by_path += 1; continue;
        };
        if dk.address != row.address {
            result.rejected += 1; result.rejected_by_address += 1; continue;
        }
        let script_trimmed = row.script.trim();
        let cosign_lock = format!("76a914{expected_hash}88ad");
        let script_lower = script_trimmed.to_ascii_lowercase();
        if script_trimmed.is_empty() {
            result.rejected += 1; result.rejected_by_script += 1;
            deferred_script_shapes.push((ScriptShape::Empty, Vec::new()));
            continue;
        }
        let exact_p2pkh = script_lower == *expected_lock;
        let is_wrapped_own_item = row.satoshis == 1 && script_lower.contains(expected_lock.as_str());
        if !exact_p2pkh && !is_wrapped_own_item {
            if script_lower.contains(cosign_lock.as_str()) {
                result.unsupported += 1; continue;
            }
            result.rejected += 1; result.rejected_by_script += 1;
            deferred_script_shapes.push(classify_script_shape(script_trimmed, expected_lock, expected_hash));
            continue;
        }
        address_map.entry(dk.address.clone()).or_insert_with(|| dk.clone());
        let utxo = LegacyUtxo { txid: row.txid.to_ascii_lowercase(), vout: row.vout, satoshis: row.satoshis, address: dk.address.clone() };
        if row.satoshis == 1 { result.item_utxos.push(utxo); } else if row.satoshis > 1 { result.cash_utxos.push(utxo); }
    }
    let all_derived_hashes: BTreeSet<String> = derived_cache.values().flatten().map(|(_, _, h)| h.clone()).collect();
    for (shape, hashes) in deferred_script_shapes {
        let is_sibling = hashes.iter().any(|h| all_derived_hashes.contains(h));
        let final_shape = match (shape, is_sibling) {
            (ScriptShape::P2pkhOther, true) => ScriptShape::P2pkhSibling,
            (ScriptShape::WrappedP2pkhOther, true) => ScriptShape::WrappedP2pkhSibling,
            (ScriptShape::CosignOther, true) => ScriptShape::CosignSibling,
            (s, _) => s,
        };
        *result.script_shape_counts.entry(final_shape.as_str().to_string()).or_insert(0) += 1;
    }
    result.addresses = address_map.into_values().collect();
    result
}

/// Parse a BIP32 `xprv` / `tprv` extended private key and extract its 32-byte key.
pub fn parse_xprv_key(raw: &str) -> Result<SecretKeyBytes, String> {
    let (node, _) = Bip32Node::from_xprv(raw).map_err(|e| e.to_string())?;
    node.private_key().map_err(|e| e.to_string())
}

fn derive_phrase_keys(phrase: &str, passphrase: &str, testnet: bool) -> Result<Vec<DerivedLegacyKey>, String> {
    let (canonical, _) = parse_mnemonic(phrase)
        .map_err(|e| format!("Invalid recovery phrase: {e}"))?;
    let mut keys = Vec::new();
    let mut seen = BTreeSet::new();
    let prefixes = ["m/44'/236'/0'/0", "m/44'/0'/0'/0"];
    for prefix in prefixes {
        for i in 0..5u32 {
            let path = format!("{prefix}/{i}");
            if let Ok(sk) = derive_mnemonic_hd_path(&canonical, passphrase, &path) {
                if let Ok(addr) = sk.p2pkh_address(testnet) {
                    if seen.insert(addr.clone()) {
                        keys.push(DerivedLegacyKey {
                            address: addr,
                            privkey: sk,
                            path,
                        });
                    }
                }
            }
        }
    }
    if keys.is_empty() {
        return Err("Could not derive any addresses from recovery phrase.".into());
    }
    Ok(keys)
}

/// Parse and validate submitted legacy import secrets into derived keys & addresses.
pub fn parse_import_secret(
    kind: ImportSourceKind,
    fields: &SecretFields,
    testnet: bool,
) -> Result<StoredLegacySource, String> {
    let mut keys: Vec<DerivedLegacyKey> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut handcash_shares: Option<(String, String)> = None;
    let js_secret: Option<serde_json::Value>;
    let mut push_key = |sk: SecretKeyBytes, path: String, net: bool| -> Result<(), String> {
        let addr = sk.p2pkh_address(net).map_err(|e| e.to_string())?;
        if seen.insert(addr.clone()) {
            keys.push(DerivedLegacyKey {
                address: addr,
                privkey: sk,
                path,
            });
        }
        Ok(())
    };

    match kind {
        ImportSourceKind::Wif => {
            let tokens: Vec<&str> = fields
                .primary
                .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if tokens.is_empty() {
                return Err("Enter at least one WIF private key.".into());
            }
            for (idx, tok) in tokens.iter().enumerate() {
                let (sk, wif_testnet) = parse_wif(tok)?;
                if wif_testnet != testnet {
                    return Err(if wif_testnet {
                        "This WIF is for testnet, but the unlocked wallet is on mainnet.".into()
                    } else {
                        "This WIF is for mainnet, but the unlocked wallet is on testnet.".into()
                    });
                }
                push_key(sk, format!("wif[{idx}]"), wif_testnet)?;
            }
            js_secret = Some(serde_json::json!({ "kind": "wif", "wifs": tokens }));
        }
        ImportSourceKind::Phrase | ImportSourceKind::Twetch => {
            keys = derive_phrase_keys(&fields.primary, &fields.passphrase, testnet)?;
            let norm_phrase = fields.primary.trim().to_ascii_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
            js_secret = Some(serde_json::json!({
                "kind": kind.as_str(),
                "mnemonic": norm_phrase,
                "passphrase": fields.passphrase,
            }));
        }
        ImportSourceKind::HandCash => {
            let mut xprvs = extract_extended_keys(&fields.primary);
            if !fields.secondary.trim().is_empty() {
                xprvs.extend(extract_extended_keys(&fields.secondary));
            }
            if xprvs.len() < 2 {
                return Err("HandCash legacy import requires two xprv keys.".into());
            }
            let first = xprvs[0].clone();
            let second = xprvs[1].clone();
            let mut keyring = HandCashKeyring::from_extended_keys(&first, &second)?;
            keys = keyring.derive_initial_keys(testnet)?;
            js_secret = Some(serde_json::json!({ "kind": "handcash", "first": first, "second": second }));
            handcash_shares = Some((first, second));
        }
        ImportSourceKind::Yours => {
            let val: serde_json::Value = serde_json::from_str(fields.primary.trim())
                .map_err(|_| "Yours backup must be valid JSON.".to_string())?;
            let mut yours_keys = Vec::new();
            for (field_name, role) in [("payPk", "pay"), ("ordPk", "ord"), ("identityPk", "identity")] {
                if let Some(wif) = val.get(field_name).and_then(|v| v.as_str()) {
                    if !wif.trim().is_empty() {
                        let (sk, wif_testnet) = parse_wif(wif)?;
                        if wif_testnet != testnet {
                            return Err(if wif_testnet {
                                format!("Yours {field_name} WIF is for testnet, but the unlocked wallet is on mainnet.")
                            } else {
                                format!("Yours {field_name} WIF is for mainnet, but the unlocked wallet is on testnet.")
                            });
                        }
                        push_key(sk, format!("yours:{field_name}"), wif_testnet)?;
                        yours_keys.push(serde_json::json!({ "role": role, "wif": wif.trim(), "path": null }));
                    }
                }
            }
            let mut yours_mnemonic: Option<String> = None;
            if let Some(phrase) = val.get("mnemonic").and_then(|v| v.as_str()) {
                if !phrase.trim().is_empty() {
                    yours_mnemonic = Some(phrase.trim().to_ascii_lowercase().split_whitespace().collect::<Vec<_>>().join(" "));
                    for dk in derive_phrase_keys(phrase, &fields.passphrase, testnet)? {
                        if seen.insert(dk.address.clone()) {
                            keys.push(dk);
                        }
                    }
                }
            }
            if keys.is_empty() {
                return Err("No payPk, ordPk, or mnemonic found in Yours backup JSON.".into());
            }
            js_secret = Some(serde_json::json!({
                "kind": "yours",
                "mnemonic": yours_mnemonic,
                "keys": yours_keys,
            }));
        }
    }

    let first_addr = keys.first().map(|k| k.address.as_str()).unwrap_or("legacy");
    let label = if !fields.label.trim().is_empty() {
        fields.label.trim().to_string()
    } else {
        let short = if first_addr.len() > 12 {
            format!("{}...{}", &first_addr[..6], &first_addr[first_addr.len() - 4..])
        } else {
            first_addr.to_string()
        };
        format!("{} ({short})", kind.label())
    };
    let id = format!("legacy-{}-{}", kind.as_str(), &first_addr[..first_addr.len().min(10)]);
    let now = now_ms();
    let mut checkpoint = ScanCheckpoint { updated_at_ms: now, ..Default::default() };
    for k in &keys {
        checkpoint.verified_paths.insert(k.path.clone(), k.address.clone());
    }
    Ok(StoredLegacySource {
        id,
        kind,
        label,
        handle: None,
        testnet,
        created_at: now,
        updated_at: now,
        js_secret,
        keys,
        handcash_shares,
        cash_utxos: Vec::new(),
        item_utxos: Vec::new(),
        cached_cash_sats: 0,
        cached_item_count: 0,
        has_scan: false,
        scan_complete: false,
        scan_error: None,
        last_sweep_txid: None,
        last_sweep_summary: None,
        checkpoint,
    })
}

struct ScanEndpoints {
    brc_cloud_base: String,
    bitails_base: String,
    woc_base: String,
}

impl ScanEndpoints {
    fn for_net(net: &str) -> Self {
        let bitails_host = if net == "test" { "test-api.bitails.io" } else { "api.bitails.io" };
        Self {
            brc_cloud_base: crate::health::PUBLIC_BRC_CLOUD_ORIGIN.trim_end_matches('/').to_string(),
            bitails_base: format!("https://{bitails_host}"),
            woc_base: format!("https://api.whatsonchain.com/v1/bsv/{net}"),
        }
    }
}

fn parse_retry_after_secs(header_value: Option<&str>) -> Option<Duration> {
    let secs: u64 = header_value?.trim().parse().ok()?;
    Some(Duration::from_secs(secs).min(WOC_RETRY_MAX_BACKOFF))
}

fn woc_backoff_delay(attempt: u32, base: Duration, retry_after: Option<Duration>) -> Duration {
    if let Some(ra) = retry_after {
        return ra.min(WOC_RETRY_MAX_BACKOFF);
    }
    let mult = 1u32.checked_shl(attempt.min(5)).unwrap_or(32);
    base.saturating_mul(mult).min(WOC_RETRY_MAX_BACKOFF)
}

fn pace_woc_request(gate: &Mutex<Option<Instant>>, min_spacing: Duration) {
    let sleep_for = {
        let mut next_allowed = gate.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let target = next_allowed.map_or(now, |t| t.max(now));
        *next_allowed = Some(target + min_spacing);
        target.saturating_duration_since(now)
    };
    if !sleep_for.is_zero() {
        std::thread::sleep(sleep_for);
    }
}

fn split_unspent_rows(addr: &str, rows: Vec<handcash_net::AddressUnspentRow>) -> (Vec<LegacyUtxo>, Vec<LegacyUtxo>) {
    let mut cash = Vec::new();
    let mut items = Vec::new();
    for row in rows {
        if row.satoshis == 0 {
            continue;
        }
        let utxo = LegacyUtxo {
            txid: row.txid,
            vout: row.vout,
            satoshis: row.satoshis,
            address: addr.to_string(),
        };
        if row.satoshis == 1 {
            items.push(utxo);
        } else {
            cash.push(utxo);
        }
    }
    (cash, items)
}

fn fetch_unspent_brc_cloud(
    client: &reqwest::blocking::Client,
    base: &str,
    net: &str,
    addr: &str,
) -> Result<Vec<handcash_net::AddressUnspentRow>, String> {
    let url = format!("{}/v1/chain/address/{addr}/unspent?chain={net}", base.trim_end_matches('/'));
    let resp = client.get(&url).send().map_err(|e| format!("BRC-CLOUD scan failed for {addr}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("BRC-CLOUD returned HTTP {} for {addr}", resp.status().as_u16()));
    }
    let val: serde_json::Value = resp.json().map_err(|e| format!("Invalid BRC-CLOUD UTXO response: {e}"))?;
    handcash_net::fetcher::parse_brc_cloud_unspent_json(&val)
        .ok_or_else(|| format!("Invalid BRC-CLOUD UTXO payload for {addr}"))
}

fn fetch_unspent_bitails(
    client: &reqwest::blocking::Client,
    base: &str,
    addr: &str,
) -> Result<Vec<handcash_net::AddressUnspentRow>, String> {
    let url = format!("{}/address/{addr}/unspent", base.trim_end_matches('/'));
    let resp = client.get(&url).send().map_err(|e| format!("Bitails scan failed for {addr}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Bitails returned HTTP {} for {addr}", resp.status().as_u16()));
    }
    let val: serde_json::Value = resp.json().map_err(|e| format!("Invalid Bitails UTXO response: {e}"))?;
    let valid_shape = val.get("unspent").and_then(|v| v.as_array()).is_some() || val.as_array().is_some();
    if !valid_shape {
        return Err(format!("Invalid Bitails UTXO payload for {addr}"));
    }
    Ok(handcash_net::fetcher::parse_bitails_unspent_json(&val))
}

fn fetch_unspent_woc_with_retry(
    client: &reqwest::blocking::Client,
    base: &str,
    addr: &str,
    woc_gate: &Mutex<Option<Instant>>,
    min_spacing: Duration,
    max_retries: u32,
    base_backoff: Duration,
) -> Result<Vec<handcash_net::AddressUnspentRow>, String> {
    let url = format!("{}/address/{addr}/unspent", base.trim_end_matches('/'));
    let mut last_err = String::new();
    for attempt in 0..=max_retries {
        pace_woc_request(woc_gate, min_spacing);
        match client.get(&url).send() {
            Ok(resp) if resp.status().is_success() => {
                let val: serde_json::Value = resp.json().map_err(|e| format!("Invalid WhatsOnChain UTXO response: {e}"))?;
                if !val.is_array() {
                    return Err(format!("Invalid WhatsOnChain UTXO payload for {addr}"));
                }
                return Ok(handcash_net::fetcher::parse_woc_unspent_json(&val));
            }
            Ok(resp) if resp.status().as_u16() == 429 => {
                let retry_after = parse_retry_after_secs(
                    resp.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()),
                );
                last_err = format!("WhatsOnChain rate-limited (HTTP 429) for {addr}. Please wait a moment and retry the scan.");
                if attempt < max_retries {
                    std::thread::sleep(woc_backoff_delay(attempt, base_backoff, retry_after));
                    continue;
                }
                return Err(last_err);
            }
            Ok(resp) => {
                return Err(format!("WhatsOnChain returned HTTP {} for {addr}", resp.status().as_u16()));
            }
            Err(e) => {
                last_err = format!("WhatsOnChain scan failed for {addr}: {e}");
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

fn scan_address_utxos_with_endpoints(
    client: &reqwest::blocking::Client,
    net: &str,
    addr: &str,
    endpoints: &ScanEndpoints,
    woc_gate: &Mutex<Option<Instant>>,
    woc_min_spacing: Duration,
    woc_max_retries: u32,
    woc_base_backoff: Duration,
) -> Result<(Vec<LegacyUtxo>, Vec<LegacyUtxo>), String> {
    // 1. Primary: HandCash BRC-CLOUD worker endpoint (rotates providers server-side).
    let cloud_err = match fetch_unspent_brc_cloud(client, &endpoints.brc_cloud_base, net, addr) {
        Ok(rows) => return Ok(split_unspent_rows(addr, rows)),
        Err(e) => e,
    };
    // 2. Secondary: Bitails explorer.
    let bitails_err = match fetch_unspent_bitails(client, &endpoints.bitails_base, addr) {
        Ok(rows) => return Ok(split_unspent_rows(addr, rows)),
        Err(e) => e,
    };
    // 3. Fallback: throttled WhatsOnChain with HTTP 429 exponential backoff.
    match fetch_unspent_woc_with_retry(
        client,
        &endpoints.woc_base,
        addr,
        woc_gate,
        woc_min_spacing,
        woc_max_retries,
        woc_base_backoff,
    ) {
        Ok(rows) => Ok(split_unspent_rows(addr, rows)),
        Err(woc_err) => Err(format!(
            "{woc_err} (fallbacks tried: {cloud_err}; {bitails_err})"
        )),
    }
}

fn scan_address_chunk(
    client: &reqwest::blocking::Client,
    net: &str,
    addresses: &[String],
    endpoints: &ScanEndpoints,
    woc_gate: &Mutex<Option<Instant>>,
) -> Result<(Vec<LegacyUtxo>, Vec<LegacyUtxo>), String> {
    let mut cash = Vec::new();
    let mut items = Vec::new();
    for addr in addresses {
        let (c, i) = scan_address_utxos_with_endpoints(
            client,
            net,
            addr,
            endpoints,
            woc_gate,
            WOC_MIN_SPACING,
            WOC_MAX_RETRIES,
            WOC_RETRY_BASE_BACKOFF,
        )?;
        cash.extend(c);
        items.extend(i);
    }
    Ok((cash, items))
}

fn broadcast_raw_tx_woc(net: &str, raw_hex: &str) -> Result<(), String> {
    let url = format!("https://api.whatsonchain.com/v1/bsv/{net}/tx/raw");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client init failed: {e}"))?;
    let resp = client.post(&url).json(&serde_json::json!({ "txhex": raw_hex })).send()
        .map_err(|e| format!("Sweep broadcast failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().unwrap_or_default();
        return Err(format!("Broadcast rejected (HTTP {status}): {body}"));
    }
    Ok(())
}

/// Retry any signed sweeps persisted before an unexpected crash/restart (never-abort-signed).
pub fn retry_pending_signed_sweeps(services: &AppServices, scope: &AccountScope, src: &mut StoredLegacySource) -> usize {
    let net = if src.testnet { "test" } else { "main" };
    let mut recovered = 0usize;
    let mut changed = false;
    for rec in &mut src.checkpoint.signed_sweeps {
        if rec.broadcast_confirmed { continue; }
        if broadcast_raw_tx_woc(net, &rec.raw_tx_hex).is_ok() {
            rec.broadcast_confirmed = true;
            src.last_sweep_txid = Some(rec.txid.clone());
            recovered += 1;
            changed = true;
        }
    }
    if changed {
        src.checkpoint.updated_at_ms = now_ms();
        let _ = save_source_for_account(services, scope, src.clone());
    }
    recovered
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UtxoSetFetchError {
    UnknownKeys(String),
    Unavailable(String),
    BadResponse(String),
}

impl std::fmt::Display for UtxoSetFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownKeys(d) => write!(f, "HandCash UTXO worker: unknown keys ({d})"),
            Self::Unavailable(d) => write!(f, "HandCash UTXO worker unavailable ({d})"),
            Self::BadResponse(d) => write!(f, "HandCash UTXO worker bad response ({d})"),
        }
    }
}

/// Must match `BRC-CLOUD/workers/handcash-utxos/src/proof.js` byte for byte.
pub fn utxo_set_preimage(
    timestamp: i64,
    nonce: &str,
    response_key: &str,
    after: Option<&str>,
    limit: u32,
) -> String {
    serde_json::to_string(&serde_json::json!([
        HANDCASH_UTXO_SET_PROTOCOL,
        timestamp,
        nonce,
        response_key,
        after.unwrap_or(""),
        limit,
    ]))
    .unwrap_or_default()
}

fn is_hex_len(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_handcash_utxo_row(val: &serde_json::Value) -> Option<HandCashUtxoRow> {
    let obj = val.as_object()?;
    let txid = obj.get("txid")?.as_str()?;
    if !is_hex_len(txid, 64) {
        return None;
    }
    let vout_u64 = obj.get("vout")?.as_u64()?;
    let vout = u32::try_from(vout_u64).ok()?;
    let satoshis = obj.get("satoshis")?.as_u64()?;
    let address = obj.get("address")?.as_str()?.to_string();
    let path = obj.get("path")?.as_str()?.to_string();
    let script = obj.get("script").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
    let utxo_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("standard").to_string();
    let status = obj.get("status").and_then(|v| v.as_str()).unwrap_or("available").to_string();
    let height = obj.get("height").and_then(|v| v.as_u64());
    Some(HandCashUtxoRow {
        txid: txid.to_ascii_lowercase(),
        vout,
        satoshis,
        script,
        address,
        path,
        utxo_type,
        status,
        height,
    })
}

fn open_sealed_utxo_response(
    sealed: &serde_json::Value,
    ephemeral_priv: EphemeralPrivateKey,
    nonce: &str,
) -> Result<serde_json::Value, String> {
    let obj = sealed.as_object().ok_or_else(|| "not a sealed answer".to_string())?;
    if obj.get("v").and_then(|v| v.as_u64()) != Some(1) {
        return Err("unsupported sealed version".into());
    }
    let key_b64 = obj.get("key").and_then(|v| v.as_str()).ok_or_else(|| "missing sealed key".to_string())?;
    let iv_b64 = obj.get("iv").and_then(|v| v.as_str()).ok_or_else(|| "missing sealed iv".to_string())?;
    let data_b64 = obj.get("data").and_then(|v| v.as_str()).ok_or_else(|| "missing sealed data".to_string())?;
    let peer_key = BASE64.decode(key_b64).map_err(|e| format!("invalid sealed key: {e}"))?;
    let iv_bytes = BASE64.decode(iv_b64).map_err(|e| format!("invalid sealed iv: {e}"))?;
    if iv_bytes.len() != 12 {
        return Err("invalid sealed iv length".into());
    }
    let ciphertext = BASE64.decode(data_b64).map_err(|e| format!("invalid sealed data: {e}"))?;
    let info = format!("{HANDCASH_UTXO_SET_PROTOCOL} response");
    let aes_key = agreement::agree_ephemeral(
        ephemeral_priv,
        &UnparsedPublicKey::new(&ECDH_P256, &peer_key),
        |shared| {
            let mut okm = [0u8; 32];
            let hk = Hkdf::<Sha256>::new(Some(nonce.as_bytes()), shared);
            hk.expand(info.as_bytes(), &mut okm).map(|()| okm)
        },
    )
    .map_err(|_| "ECDH agreement failed".to_string())?
    .map_err(|_| "HKDF expand failed".to_string())?;
    let cipher = Aes256Gcm::new_from_slice(&aes_key).map_err(|_| "AES key init failed".to_string())?;
    let plain_gz = cipher
        .decrypt(
            Nonce::from_slice(&iv_bytes),
            Payload { msg: &ciphertext, aad: nonce.as_bytes() },
        )
        .map_err(|_| "AES-GCM decrypt failed".to_string())?;
    let mut decoder = GzDecoder::new(plain_gz.as_slice());
    let mut json_bytes = Vec::new();
    decoder.read_to_end(&mut json_bytes).map_err(|e| format!("gzip decode failed: {e}"))?;
    serde_json::from_slice(&json_bytes).map_err(|e| format!("invalid decrypted JSON: {e}"))
}

/// Fetch every page of a HandCash account's indexed UTXO set from the
/// `handcash-utxos` worker/DB using key-proof signatures and sealed responses.
pub fn fetch_handcash_utxo_set_with_base(
    client: &reqwest::blocking::Client,
    keyring: &mut HandCashKeyring,
    base_url: &str,
    now_ms_val: i64,
) -> Result<Vec<HandCashUtxoRow>, UtxoSetFetchError> {
    let mut probe_keys = Vec::with_capacity(HANDCASH_UTXO_SET_PROBE_PATHS.len());
    for &path in HANDCASH_UTXO_SET_PROBE_PATHS {
        let sk = keyring
            .private_key_at(path)
            .map_err(|e| UtxoSetFetchError::Unavailable(format!("probe key derivation failed: {e}")))?;
        let pk = sk
            .public_key_compressed()
            .map_err(|e| UtxoSetFetchError::Unavailable(format!("probe pubkey failed: {e}")))?;
        probe_keys.push((sk, encode_hex(&pk)));
    }
    let endpoint = format!("{}/v1/utxos", base_url.trim_end_matches('/'));
    let ring_rng = ring::rand::SystemRandom::new();
    let mut all_utxos = Vec::new();
    let mut after: Option<String> = None;

    for _page in 0..HANDCASH_UTXO_SET_MAX_PAGES {
        let ephem_priv = EphemeralPrivateKey::generate(&ECDH_P256, &ring_rng)
            .map_err(|_| UtxoSetFetchError::Unavailable("ephemeral P-256 keygen failed".into()))?;
        let ephem_pub = ephem_priv
            .compute_public_key()
            .map_err(|_| UtxoSetFetchError::Unavailable("ephemeral P-256 pubkey failed".into()))?;
        let response_key = BASE64.encode(ephem_pub.as_ref());
        let mut nonce_bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = encode_hex(&nonce_bytes);
        let preimage = utxo_set_preimage(
            now_ms_val,
            &nonce,
            &response_key,
            after.as_deref(),
            HANDCASH_UTXO_SET_PAGE,
        );
        let digest: [u8; 32] = Sha256::digest(preimage.as_bytes()).into();
        let mut proofs = Vec::with_capacity(probe_keys.len());
        for (sk, pk_hex) in &probe_keys {
            let sig = sign_ecdsa_der(sk, &digest)
                .map_err(|e| UtxoSetFetchError::Unavailable(format!("proof signing failed: {e}")))?;
            proofs.push(serde_json::json!({
                "publicKey": pk_hex,
                "signature": encode_hex(&sig),
            }));
        }
        let body = serde_json::json!({
            "v": 1,
            "timestamp": now_ms_val,
            "nonce": nonce,
            "responseKey": response_key,
            "after": after,
            "limit": HANDCASH_UTXO_SET_PAGE,
            "proofs": proofs,
        });
        let resp = client
            .post(&endpoint)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&body)
            .send()
            .map_err(|e| UtxoSetFetchError::Unavailable(e.to_string()))?;
        let status = resp.status();
        let answer: serde_json::Value = resp.json().map_err(|_| {
            if status.is_success() {
                UtxoSetFetchError::BadResponse(format!("HTTP {}", status.as_u16()))
            } else {
                UtxoSetFetchError::Unavailable(format!("HTTP {}", status.as_u16()))
            }
        })?;
        if !status.is_success() {
            let code = answer
                .get("error")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return if code == "unknown-keys" {
                Err(UtxoSetFetchError::UnknownKeys(code))
            } else {
                Err(UtxoSetFetchError::Unavailable(code))
            };
        }
        let opened = open_sealed_utxo_response(&answer, ephem_priv, &nonce)
            .map_err(UtxoSetFetchError::BadResponse)?;
        let rows = opened
            .get("utxos")
            .and_then(|v| v.as_array())
            .ok_or_else(|| UtxoSetFetchError::BadResponse("no utxos".into()))?;
        for row in rows {
            let parsed = parse_handcash_utxo_row(row)
                .ok_or_else(|| UtxoSetFetchError::BadResponse("invalid utxo row".into()))?;
            all_utxos.push(parsed);
        }
        match opened.get("next") {
            None | Some(serde_json::Value::Null) => return Ok(all_utxos),
            Some(serde_json::Value::String(s)) if is_hex_len(s, 24) => {
                after = Some(s.to_ascii_lowercase());
            }
            Some(_) => return Err(UtxoSetFetchError::BadResponse("invalid next cursor".into())),
        }
    }
    Err(UtxoSetFetchError::BadResponse(format!(
        "more than {HANDCASH_UTXO_SET_MAX_PAGES} pages"
    )))
}

/// Scan all derived addresses of a legacy source using:
/// 1. Primary (HandCash mainnet): `handcash-utxos` worker/DB (`HANDCASH_UTXO_SET_URL`)
/// 2. Secondary: `BRC-CLOUD` `/v1/chain/address/{addr}/unspent` worker
/// 3. Tertiary: Bitails explorer
/// 4. Fallback: throttled WhatsOnChain with HTTP 429 exponential backoff
/// persisting checkpoints to the captured `AccountScope`.
pub fn scan_source_on_chain(services: &AppServices, scope: &AccountScope, source_id: &str) -> Result<StoredLegacySource, String> {
    let mut src = get_source_for_account(services, scope, source_id)
        .ok_or_else(|| "Legacy source not found for this account.".to_string())?;
    let net = if src.testnet { "test" } else { "main" };
    let _ = retry_pending_signed_sweeps(services, scope, &mut src);
    if !src.testnet && src.handcash_shares.is_some() {
        if let Ok(Some(mut keyring)) = src.handcash_keyring() {
            if let Ok(utxo_client) = reqwest::blocking::Client::builder()
                .timeout(HANDCASH_UTXO_SET_TIMEOUT)
                .build()
            {
                match fetch_handcash_utxo_set_with_base(
                    &utxo_client,
                    &mut keyring,
                    handcash_primitives::HANDCASH_UTXO_SET_URL,
                    now_ms(),
                ) {
                    Ok(rows) => {
                        let verified = verify_handcash_utxo_set(&mut keyring, &rows, &BTreeMap::new(), false);
                        let mut known_addrs: BTreeSet<String> =
                            src.keys.iter().map(|k| k.address.clone()).collect();
                        for dk in verified.addresses {
                            if known_addrs.insert(dk.address.clone()) {
                                src.keys.push(dk);
                            }
                        }
                        let mut cash = verified.cash_utxos;
                        cash.retain(|u| !src.checkpoint.swept_outpoints.contains(&format!("{}_{}", u.txid, u.vout)));
                        src.cash_utxos = cash;
                        src.item_utxos = verified.item_utxos;
                        src.cached_cash_sats = 0;
                        src.cached_item_count = 0;
                        src.has_scan = true;
                        src.scan_complete = true;
                        src.scan_error = None;
                        src.checkpoint.updated_at_ms = now_ms();
                        save_source_for_account(services, scope, src.clone())?;
                        return Ok(src);
                    }
                    Err(err) => {
                        // Fall through to BRC-CLOUD / Bitails / throttled WhatsOnChain fallback.
                        eprintln!("[legacy_import] {err}; falling back to per-address scan");
                    }
                }
            }
        }
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("HTTP client init failed: {e}"))?;
    let endpoints = ScanEndpoints::for_net(net);
    let woc_gate: Mutex<Option<Instant>> = Mutex::new(None);
    let all_addrs: Vec<String> = src.keys.iter().map(|k| k.address.clone()).collect();
    let chunk_size = ((all_addrs.len() + SCAN_CONCURRENCY - 1) / SCAN_CONCURRENCY).max(1);
    let chunks: Vec<&[String]> = all_addrs.chunks(chunk_size).collect();
    let results: Vec<Result<(Vec<LegacyUtxo>, Vec<LegacyUtxo>), String>> = std::thread::scope(|s| {
        let client = &client;
        let endpoints = &endpoints;
        let woc_gate = &woc_gate;
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| s.spawn(move || scan_address_chunk(client, net, chunk, endpoints, woc_gate)))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("Scan worker panicked.".into()))).collect()
    });
    let mut cash = Vec::new();
    let mut items = Vec::new();
    let mut first_err: Option<String> = None;
    for res in results {
        match res {
            Ok((c, i)) => { cash.extend(c); items.extend(i); }
            Err(e) => { if first_err.is_none() { first_err = Some(e); } }
        }
    }
    if let Some(err) = first_err {
        src.scan_error = Some(err.clone());
        src.checkpoint.updated_at_ms = now_ms();
        let _ = save_source_for_account(services, scope, src);
        return Err(err);
    }
    cash.retain(|u| !src.checkpoint.swept_outpoints.contains(&format!("{}_{}", u.txid, u.vout)));
    src.cash_utxos = cash;
    src.item_utxos = items;
    src.cached_cash_sats = 0;
    src.cached_item_count = 0;
    src.has_scan = true;
    src.scan_complete = true;
    src.scan_error = None;
    src.checkpoint.updated_at_ms = now_ms();
    save_source_for_account(services, scope, src.clone())?;
    Ok(src)
}

/// Build, sign, checkpoint (before broadcast), and broadcast a real BSV sweep transaction.
/// Enforces BRC-249 holding on the target account and fails closed on ownership checks.
pub fn sweep_source_coins(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    destination_address: &str,
) -> Result<String, String> {
    let held_here = services.list_vault_accounts().into_iter().find(|a| a.index == scope.account_index).map(|a| a.held_here).unwrap_or(true);
    if !held_here {
        return Err("Active account is held on another device. Switch to a held account before sweeping.".into());
    }
    let mut src = get_source_for_account(services, scope, source_id)
        .ok_or_else(|| "Legacy source not found for this account.".to_string())?;
    if src.cash_utxos.is_empty() {
        return Err("No spendable coins found to sweep.".into());
    }
    let dest_script = address_to_locking_script(destination_address)
        .map_err(|e| format!("Invalid destination address: {e}"))?;
    let mut inputs = Vec::with_capacity(src.cash_utxos.len());
    let mut input_outpoints = Vec::with_capacity(src.cash_utxos.len());
    let mut total_in = 0u64;
    for utxo in &src.cash_utxos {
        let dk = src.keys.iter().find(|k| k.address == utxo.address)
            .ok_or_else(|| format!("Missing signing key for {}", utxo.address))?;
        let pk = dk.privkey.public_key_compressed().map_err(|e| e.to_string())?;
        let locking_script = p2pkh_locking_script_from_pubkey(&pk);
        let h160 = hash160(&pk);
        let (_, expected_h160) = decode_p2pkh_address(&utxo.address)
            .map_err(|e| format!("Invalid UTXO address {}: {e}", utxo.address))?;
        if h160 != expected_h160 {
            return Err(format!("Ownership check refused: signing key does not match {}.", utxo.address));
        }
        total_in = total_in.saturating_add(utxo.satoshis);
        input_outpoints.push(format!("{}_{}", utxo.txid, utxo.vout));
        inputs.push(SigningInputSpec {
            prev_txid: utxo.txid.clone(),
            prev_vout: utxo.vout,
            satoshis: utxo.satoshis,
            locking_script,
            privkey: dk.privkey.clone(),
        });
    }
    let probe_outputs = vec![TxOutput { satoshis: total_in, locking_script: dest_script.clone() }];
    let fee = estimate_p2pkh_fee(inputs.len(), &probe_outputs, DEFAULT_SAT_PER_KB);
    if total_in <= fee {
        return Err(format!("Balance ({total_in} sats) does not cover transaction fee ({fee} sats)."));
    }
    let send_sats = total_in - fee;
    let (tx, _, _) = build_and_sign_p2pkh_tx(&inputs, vec![TxOutput { satoshis: send_sats, locking_script: dest_script }], None, DEFAULT_SAT_PER_KB)
        .map_err(|e| format!("Could not sign sweep transaction: {e}"))?;
    let raw_bytes = tx.to_bytes().map_err(|e| format!("Could not serialize sweep tx: {e}"))?;
    let raw_hex = encode_hex(&raw_bytes);
    let txid = tx.txid_hex().map_err(|e| format!("Could not compute sweep txid: {e}"))?;

    for op in &input_outpoints { src.checkpoint.swept_outpoints.insert(op.clone()); }
    src.checkpoint.signed_sweeps.push(SignedSweepRecord {
        txid: txid.clone(), raw_tx_hex: raw_hex.clone(), destination: destination_address.to_string(),
        input_outpoints, satoshis: send_sats, broadcast_confirmed: false, created_at_ms: now_ms(),
    });
    src.checkpoint.updated_at_ms = now_ms();
    save_source_for_account(services, scope, src.clone())?;

    let net = if src.testnet { "test" } else { "main" };
    broadcast_raw_tx_woc(net, &raw_hex)?;

    if let Some(last) = src.checkpoint.signed_sweeps.iter_mut().rev().find(|r| r.txid == txid) {
        last.broadcast_confirmed = true;
    }
    src.cash_utxos.clear();
    src.last_sweep_txid = Some(txid.clone());
    src.checkpoint.updated_at_ms = now_ms();
    save_source_for_account(services, scope, src)?;
    Ok(txid)
}

/// Sweep 1-sat legacy item UTXOs from `src.item_utxos` into the active wallet's `1sat`
/// destination address, funded by `src.cash_utxos` (when present) or wallet change,
/// checkpointed before broadcast (`phraseSweep.ts` / `itemMigrate` parity).
pub fn sweep_source_items(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    selected_outpoints: Option<&[String]>,
    destination_address: &str,
) -> Result<String, String> {
    let held_here = services
        .list_vault_accounts()
        .into_iter()
        .find(|a| a.index == scope.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !held_here {
        return Err("Active account is held on another device. Switch to a held account before sweeping items.".into());
    }
    let mut src = get_source_for_account(services, scope, source_id)
        .ok_or_else(|| "Legacy source not found for this account.".to_string())?;
    let items: Vec<LegacyUtxo> = src
        .item_utxos
        .iter()
        .filter(|u| {
            selected_outpoints.map_or(true, |sel| {
                let op = format!("{}_{}", u.txid, u.vout);
                sel.iter().any(|s| s.eq_ignore_ascii_case(&op))
            })
        })
        .cloned()
        .collect();
    if items.is_empty() {
        return Err("No 1-sat items selected or found to sweep.".into());
    }
    let dest_script = address_to_locking_script(destination_address)
        .map_err(|e| format!("Invalid destination address: {e}"))?;
    let mut inputs = Vec::new();
    let mut input_outpoints = Vec::new();
    let mut outputs = Vec::new();
    let mut total_in = 0u64;
    for item in &items {
        let dk = src
            .keys
            .iter()
            .find(|k| k.address == item.address)
            .ok_or_else(|| format!("Missing signing key for item {}", item.address))?;
        let pk = dk.privkey.public_key_compressed().map_err(|e| e.to_string())?;
        let locking_script = p2pkh_locking_script_from_pubkey(&pk);
        total_in = total_in.saturating_add(item.satoshis);
        input_outpoints.push(format!("{}_{}", item.txid, item.vout));
        inputs.push(SigningInputSpec {
            prev_txid: item.txid.clone(),
            prev_vout: item.vout,
            satoshis: item.satoshis,
            locking_script,
            privkey: dk.privkey.clone(),
        });
        // Preserve 1-sat output continuity in index order for BRC-150 lineage.
        outputs.push(TxOutput {
            satoshis: 1,
            locking_script: dest_script.clone(),
        });
    }
    // Append cash UTXOs from the legacy source to cover the network fee.
    for utxo in &src.cash_utxos {
        let Some(dk) = src.keys.iter().find(|k| k.address == utxo.address) else {
            continue;
        };
        let pk = dk.privkey.public_key_compressed().map_err(|e| e.to_string())?;
        let locking_script = p2pkh_locking_script_from_pubkey(&pk);
        total_in = total_in.saturating_add(utxo.satoshis);
        input_outpoints.push(format!("{}_{}", utxo.txid, utxo.vout));
        inputs.push(SigningInputSpec {
            prev_txid: utxo.txid.clone(),
            prev_vout: utxo.vout,
            satoshis: utxo.satoshis,
            locking_script,
            privkey: dk.privkey.clone(),
        });
    }
    let fee = estimate_p2pkh_fee(inputs.len(), &outputs, DEFAULT_SAT_PER_KB);
    let item_sats = items.len() as u64;
    if total_in < item_sats.saturating_add(fee) {
        return Err(format!(
            "Legacy source needs at least {} sats to cover fee ({fee} sats) for {} item(s).",
            item_sats.saturating_add(fee),
            items.len()
        ));
    }
    let change = total_in - item_sats - fee;
    if change >= 1 {
        outputs.push(TxOutput {
            satoshis: change,
            locking_script: dest_script.clone(),
        });
    }
    let (tx, _, _) = build_and_sign_p2pkh_tx(&inputs, outputs, None, DEFAULT_SAT_PER_KB)
        .map_err(|e| format!("Could not sign 1-sat item sweep tx: {e}"))?;
    let raw_bytes = tx.to_bytes().map_err(|e| format!("Could not serialize item sweep tx: {e}"))?;
    let raw_hex = encode_hex(&raw_bytes);
    let txid = tx.txid_hex().map_err(|e| format!("Could not compute item sweep txid: {e}"))?;

    for op in &input_outpoints {
        src.checkpoint.swept_outpoints.insert(op.clone());
    }
    src.checkpoint.signed_sweeps.push(SignedSweepRecord {
        txid: txid.clone(),
        raw_tx_hex: raw_hex.clone(),
        destination: destination_address.to_string(),
        input_outpoints: input_outpoints.clone(),
        satoshis: item_sats.saturating_add(change),
        broadcast_confirmed: false,
        created_at_ms: now_ms(),
    });
    src.checkpoint.updated_at_ms = now_ms();
    save_source_for_account(services, scope, src.clone())?;

    let net = if src.testnet { "test" } else { "main" };
    broadcast_raw_tx_woc(net, &raw_hex)?;

    if let Some(last) = src.checkpoint.signed_sweeps.iter_mut().rev().find(|r| r.txid == txid) {
        last.broadcast_confirmed = true;
    }
    let swept_set: BTreeSet<String> = input_outpoints.into_iter().collect();
    src.item_utxos.retain(|u| !swept_set.contains(&format!("{}_{}", u.txid, u.vout)));
    src.cash_utxos.retain(|u| !swept_set.contains(&format!("{}_{}", u.txid, u.vout)));
    src.last_sweep_txid = Some(txid.clone());
    src.last_sweep_summary = Some(format!("Swept {} 1-sat item(s) in {txid}", items.len()));
    src.checkpoint.updated_at_ms = now_ms();
    save_source_for_account(services, scope, src)?;
    Ok(txid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHARE_ONE: &str = "xprv9s21ZrQH143K3QTDL4LXw2F7HEK3wJUD2nW2nRk4stbPy6cq3jPPqjiChkVvvNKmPGJxWUtg6LnF5kejMRNNU3TGtRBeJgk33yuGBxrMPHi";
    const SHARE_TWO: &str = "xprv9s21ZrQH143K31xYSDQpPDxsXRTUcvj2iNHm5NUtrGiGG5e2DtALGdso3pGz6ssrdK4PFmM8NSpSBHNqPqm55Qn3LqFtT2emdEXVYsCzC2U";

    #[test]
    fn handcash_keyring_matches_independent_python_reference_vectors() {
        let mut keyring = HandCashKeyring::from_extended_keys(SHARE_ONE, SHARE_TWO).unwrap();
        let vectors = [
            ("m/0/0", "1LkcACs528gaqBWgvcEUVnYGwQQUKpuePQ", "L3ujiNTFqrvxAEHpHDTbsVy9JDj95rNpFhje4DvocWDYyT7t4i8n"),
            ("m/3/0", "1P624wXhkRRLXUmNQXsoRPXx4WkNCJ42yt", "L3h8BZ7p3ZLte8QfznvntorpbhHEzAVTiYjmZMCqUd1qsKRysQn6"),
            ("m/4/12", "125KHQTjxSHApu4D5YHTFt6FcBKcNkyedr", "L1QfhfWRDbQLQbQrGD1hHdYNntJJtc4NyXfyHJBAciyHWtZBiXd2"),
            ("m/9/7", "198HTBsBXAhc9WHUTaXE8sT5PDJy1MnbuY", "L239TSZ4wkm51KqB613j3bwTUMnVcWBXZXcqcD4a3XEz3c1VoMPB"),
            ("m/0/2147483647", "1QEFMnKRpaxjfjvtzJonM2YoVYEY4noHpQ", "L28Cg4DkhgyPY8ALFn1byZnZ2aMwQBoU13Pa3w1DjZS15bA3Ujhi"),
        ];
        for (path, expected_addr, expected_wif) in vectors {
            let key = keyring.private_key_at(path).unwrap();
            assert_eq!(key.p2pkh_address(false).unwrap(), expected_addr, "addr at {path}");
            assert_eq!(key.to_wif(false).as_str(), expected_wif, "wif at {path}");
        }
        let mut swapped = HandCashKeyring::from_extended_keys(SHARE_TWO, SHARE_ONE).unwrap();
        assert_eq!(
            swapped.private_key_at("m/3/0").unwrap().to_wif(false).as_str(),
            keyring.private_key_at("m/3/0").unwrap().to_wif(false).as_str()
        );
        assert!(describe_key_pair_problem(SHARE_ONE, SHARE_ONE).unwrap().contains("same key"));
    }

    #[test]
    fn verify_utxo_set_is_fail_closed_and_reports_secret_free_script_shapes() {
        let mut keyring = HandCashKeyring::from_extended_keys(SHARE_ONE, SHARE_TWO).unwrap();
        let k0 = keyring.private_key_at("m/0/0").unwrap();
        let addr0 = k0.p2pkh_address(false).unwrap();
        let (lock0, hash0) = p2pkh_lock_for_address(&addr0).unwrap();
        let k1 = keyring.private_key_at("m/3/0").unwrap();
        let addr1 = k1.p2pkh_address(false).unwrap();
        let (lock1, _) = p2pkh_lock_for_address(&addr1).unwrap();
        let cosign0 = format!("76a914{hash0}88ad");
        let tx = "a".repeat(64);
        let rows = vec![
            HandCashUtxoRow { txid: tx.clone(), vout: 0, satoshis: 5_000, script: lock0.clone(), address: addr0.clone(), path: "m/0/0".into(), utxo_type: "standard".into(), status: "available".into(), height: Some(800_000) },
            HandCashUtxoRow { txid: tx.clone(), vout: 1, satoshis: 1, script: format!("{lock0}0063036f726468"), address: addr0.clone(), path: "m/0/0".into(), utxo_type: "ordinal".into(), status: "available".into(), height: Some(800_000) },
            HandCashUtxoRow { txid: tx.clone(), vout: 2, satoshis: 1, script: cosign0, address: addr0.clone(), path: "m/0/0".into(), utxo_type: "token".into(), status: "available".into(), height: Some(800_000) },
            HandCashUtxoRow { txid: tx.clone(), vout: 3, satoshis: 100, script: lock0.clone(), address: addr0.clone(), path: "m/44'/236'/0'/0/0".into(), utxo_type: "standard".into(), status: "available".into(), height: None },
            HandCashUtxoRow { txid: tx.clone(), vout: 4, satoshis: 100, script: lock1.clone(), address: addr0.clone(), path: "m/3/0".into(), utxo_type: "standard".into(), status: "available".into(), height: None },
            HandCashUtxoRow { txid: tx.clone(), vout: 5, satoshis: 200, script: lock1, address: addr0.clone(), path: "m/0/0".into(), utxo_type: "standard".into(), status: "available".into(), height: None },
            HandCashUtxoRow { txid: tx, vout: 6, satoshis: 300, script: String::new(), address: addr0, path: "m/0/0".into(), utxo_type: "standard".into(), status: "available".into(), height: None },
        ];
        let verified = verify_handcash_utxo_set(&mut keyring, &rows, &BTreeMap::new(), false);
        assert_eq!(verified.cash_utxos.len(), 1);
        assert_eq!(verified.item_utxos.len(), 1);
        assert_eq!(verified.unsupported, 1);
        assert_eq!(verified.rejected, 4);
        assert_eq!(verified.rejected_by_path, 1);
        assert_eq!(verified.rejected_by_address, 1);
        assert_eq!(verified.rejected_by_script, 2);
        assert_eq!(verified.script_shape_counts.get("p2pkh-sibling"), Some(&1));
        assert_eq!(verified.script_shape_counts.get("empty"), Some(&1));
    }

    #[test]
    fn durable_sealed_persistence_survives_restart_and_isolates_accounts() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-legacy-durable-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("legacyuser", "password1234", "main").unwrap();
        let s0 = svc.current_session_summary().unwrap();
        let scope0 = AccountScope::from_summary(&s0);
        let parsed = parse_import_secret(
            ImportSourceKind::HandCash,
            &SecretFields { primary: SHARE_ONE.into(), secondary: SHARE_TWO.into(), ..Default::default() },
            false,
        ).unwrap();
        let sid = parsed.id.clone();
        assert!(!save_source_for_account(&svc, &scope0, parsed).unwrap());
        let raw = svc.durable.get(&scope0.storage_key()).unwrap();
        assert!(!raw.contains(SHARE_ONE));
        assert!(!raw.contains(SHARE_TWO));
        svc.lock();
        let svc2 = AppServices::open_in(dir.clone(), false).unwrap();
        svc2.unlock_with_password("password1234").unwrap();
        let loaded = get_source_for_account(&svc2, &scope0, &sid).expect("survives restart");
        assert_eq!(loaded.id, sid);
        assert!(loaded.handcash_keyring().unwrap().is_some());
        let fake_other = AccountScope { identity_key: "02".to_string() + &"ff".repeat(32), account_index: 1, chain: "main".into() };
        assert!(get_source_for_account(&svc2, &fake_other, &sid).is_none());
        assert!(list_sources_for_account(&svc2, &fake_other).is_empty());
        svc2.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_test_wif(byte: u8, testnet: bool) -> String {
        let mut payload = Vec::with_capacity(34);
        payload.push(if testnet { 0xef } else { 0x80 });
        payload.extend_from_slice(&[byte; 32]);
        payload.push(0x01);
        bs58::encode(payload).with_check().into_string()
    }

    #[test]
    fn parses_wif_phrase_and_yours_json_and_rejects_invalid_secrets() {
        let wif = make_test_wif(0x11, false);
        let parsed = parse_import_secret(
            ImportSourceKind::Wif,
            &SecretFields { primary: wif.clone(), ..Default::default() },
            false,
        )
        .unwrap();
        assert_eq!(parsed.keys.len(), 1);
        assert!(parsed.keys[0].address.starts_with('1'));

        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let from_phrase = parse_import_secret(
            ImportSourceKind::Phrase,
            &SecretFields { primary: phrase.into(), ..Default::default() },
            false,
        )
        .unwrap();
        assert!(from_phrase.keys.len() >= 10);

        let yours_json = serde_json::json!({ "payPk": wif }).to_string();
        let from_yours = parse_import_secret(
            ImportSourceKind::Yours,
            &SecretFields { primary: yours_json, ..Default::default() },
            false,
        )
        .unwrap();
        assert_eq!(from_yours.keys.len(), 1);

        assert!(parse_import_secret(
            ImportSourceKind::Wif,
            &SecretFields { primary: "not-a-valid-wif".into(), ..Default::default() },
            false,
        ).is_err());
        assert!(parse_import_secret(
            ImportSourceKind::Phrase,
            &SecretFields { primary: "invalid words only".into(), ..Default::default() },
            false,
        ).is_err());
        assert!(parse_import_secret(
            ImportSourceKind::HandCash,
            &SecretFields { primary: "xprv-bad".into(), ..Default::default() },
            false,
        ).is_err());
    }

    #[test]
    fn reads_and_removes_js_sealed_handcash_cloud_import_record() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-legacy-js-interop-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("jsimportuser", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();
        let scope = AccountScope::from_summary(&summary);

        // Write a real JS-format AES-256-GCM + HKDF-SHA256 sealed `handcash.import.sources.v1` record.
        let js_source = serde_json::json!({
            "id": "js-hc-cloud-1",
            "kind": "handcash",
            "label": "HandCash wallet",
            "createdAt": 1760000000000i64,
            "fingerprint": "1LkcACs528gaqBWgvcEUVnYGwQQUKpuePQ",
            "secret": {
                "kind": "handcash",
                "first": SHARE_ONE,
                "second": SHARE_TWO
            },
            "handle": {
                "handle": "alice",
                "pubkey": null,
                "match": "m/0/0",
                "checkedAt": 1760000000100i64,
                "error": null
            },
            "scan": {
                "at": 1760000000200i64,
                "complete": true,
                "checked": 12,
                "addresses": [{ "address": "125KHQTjxSHApu4D5YHTFt6FcBKcNkyedr", "path": "m/4/12" }],
                "holdings": [{ "address": "125KHQTjxSHApu4D5YHTFt6FcBKcNkyedr", "cashSats": 42_500, "itemCount": 3 }]
            },
            "lastSweep": {
                "at": 1760000000300i64,
                "cashSats": 10_000,
                "items": 1,
                "failed": 0,
                "status": "completed"
            }
        });
        write_js_sources_json(&svc, &scope, &[js_source]).unwrap();

        let listed = list_sources_for_active(&svc);
        assert_eq!(listed.len(), 1);
        let loaded = &listed[0];
        assert_eq!(loaded.id, "js-hc-cloud-1");
        assert_eq!(loaded.kind, ImportSourceKind::HandCash);
        assert_eq!(loaded.label, "HandCash wallet");
        assert_eq!(loaded.handle.as_deref(), Some("alice"));
        assert_eq!(loaded.cash_sats(), 42_500);
        assert_eq!(loaded.item_count(), 3);
        assert!(loaded.scan_complete);
        assert!(loaded.keys.iter().any(|k| k.path == "m/4/12"));
        assert!(loaded.last_sweep_summary.as_deref().unwrap_or("").contains("10000 sats"));

        // Removing deletes from the JS store so it never reappears.
        assert!(remove_source_for_account(&svc, &scope, "js-hc-cloud-1").unwrap());
        assert!(list_sources_for_active(&svc).is_empty());
        assert!(svc.durable.get(&scope.js_storage_key()).is_none());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handcash_pki_handle_probe_matches_composed_key_and_handles_errors() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        assert_eq!(normalize_handcash_handle("$Alice").as_deref(), Some("alice"));
        assert_eq!(normalize_handcash_handle("alice@handcash.io").as_deref(), Some("alice"));
        assert_eq!(normalize_handcash_handle("  $bob_1.2-3@HandCash.IO ").as_deref(), Some("bob_1.2-3"));
        assert_eq!(normalize_handcash_handle(""), None);
        assert_eq!(normalize_handcash_handle("-bad"), None);
        assert_eq!(handle_probe_paths().len(), 51);
        assert_eq!(handle_probe_paths()[0], "m");

        let mut keyring = HandCashKeyring::from_extended_keys(SHARE_ONE, SHARE_TWO).unwrap();
        let target_pub = keyring.private_key_at("m/3/2").unwrap().public_key_hex().unwrap().to_ascii_lowercase();
        assert_eq!(match_handle_key(&mut keyring, &target_pub).as_deref(), Some("m/3/2"));
        assert_eq!(match_handle_key(&mut keyring, &format!("02{}", "11".repeat(32))), None);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let target_pub_srv = target_pub.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("");
                let (status, body) = if path.contains("alice@handcash.io") {
                    ("200 OK", serde_json::json!({ "pubkey": target_pub_srv }).to_string())
                } else if path.contains("other@handcash.io") {
                    ("200 OK", serde_json::json!({ "pubkey": format!("02{}", "11".repeat(32)) }).to_string())
                } else if path.contains("ghost@handcash.io") {
                    ("404 Not Found", "{}".to_string())
                } else {
                    ("200 OK", serde_json::json!({ "pubkey": "not-a-key" }).to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}/api/bsvalias/id");
        // 1. Proven match
        let matched = probe_handcash_handle_with_base("$alice", &mut keyring, &base).unwrap();
        assert_eq!(matched.handle, "alice");
        assert_eq!(matched.pubkey.as_deref(), Some(target_pub.as_str()));
        assert_eq!(matched.matched_path.as_deref(), Some("m/3/2"));
        assert!(matched.error.is_none());

        // 2. Different key (no match, no error)
        let nomatch = probe_handcash_handle_with_base("other", &mut keyring, &base).unwrap();
        assert_eq!(nomatch.matched_path, None);
        assert!(nomatch.pubkey.is_some());
        assert!(nomatch.error.is_none());

        // 3. 404 unknown handle
        let ghost = probe_handcash_handle_with_base("ghost", &mut keyring, &base).unwrap();
        assert!(ghost.error.as_deref().unwrap_or("").contains("does not know"));

        // 4. Malformed pubkey
        let bad = probe_handcash_handle_with_base("broken", &mut keyring, &base).unwrap();
        assert!(bad.error.as_deref().unwrap_or("").contains("no identity key"));

        // 5. Invalid handle input returns Err
        assert!(probe_handcash_handle_with_base("", &mut keyring, &base).is_err());

        server.join().unwrap();
    }

    #[test]
    fn scan_prefers_brc_cloud_then_bitails_then_retries_woc_429() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        assert_eq!(parse_retry_after_secs(Some("3")), Some(Duration::from_secs(3)));
        assert_eq!(parse_retry_after_secs(Some("999")), Some(WOC_RETRY_MAX_BACKOFF));
        assert_eq!(parse_retry_after_secs(Some("invalid")), None);
        assert_eq!(woc_backoff_delay(0, Duration::from_millis(100), None), Duration::from_millis(100));
        assert_eq!(woc_backoff_delay(2, Duration::from_millis(100), None), Duration::from_millis(400));
        assert_eq!(woc_backoff_delay(2, Duration::from_millis(100), Some(Duration::from_secs(2))), Duration::from_secs(2));

        let txid = "b".repeat(64);
        let addr = "1LegacyAddr";
        let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        let gate = Mutex::new(None);

        let start_server = |mode: &'static str, txid: String| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let listen_addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let hits_srv = Arc::clone(&hits);
            let handle = std::thread::spawn(move || {
                for _ in 0..4 {
                    let Ok((mut stream, _)) = listener.accept() else { break; };
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("");
                    let hit = hits_srv.fetch_add(1, Ordering::SeqCst);
                    let (status, extra, body) = match (mode, path) {
                        ("cloud_ok", p) if p.contains("/v1/chain/address/") => (
                            "200 OK",
                            "",
                            serde_json::json!({
                                "utxos": [
                                    { "txid": txid, "vout": 0, "satoshis": 5000, "height": 900001 },
                                    { "txid": txid, "vout": 1, "satoshis": 1, "height": 900001 }
                                ]
                            }).to_string(),
                        ),
                        ("cloud_503_bitails_ok", p) if p.contains("/v1/chain/address/") => (
                            "503 Service Unavailable",
                            "",
                            "{\"error\":\"unspent-unavailable\"}".to_string(),
                        ),
                        ("cloud_503_bitails_ok", p) if p.contains("/address/") && !p.contains("/v1/") => (
                            "200 OK",
                            "",
                            serde_json::json!({
                                "unspent": [{ "txid": txid, "vout": 2, "satoshis": 3333, "blockheight": 900002 }]
                            }).to_string(),
                        ),
                        ("woc_retry_ok", p) if p.contains("/v1/chain/address/") => (
                            "503 Service Unavailable", "", "{}".to_string()
                        ),
                        ("woc_retry_ok", p) if p.contains("/woc/") => {
                            if hit == 2 {
                                ("429 Too Many Requests", "Retry-After: 0\r\n", "{}".to_string())
                            } else {
                                (
                                    "200 OK",
                                    "",
                                    serde_json::json!([{ "tx_hash": txid, "tx_pos": 3, "value": 7777, "height": 900003 }]).to_string(),
                                )
                            }
                        }
                        ("woc_429_exhausted", _) => (
                            "429 Too Many Requests", "Retry-After: 0\r\n", "{}".to_string()
                        ),
                        _ => ("503 Service Unavailable", "", "{}".to_string()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    if mode == "cloud_ok" || (mode == "cloud_503_bitails_ok" && hit >= 1) || (mode == "woc_retry_ok" && hit >= 3) {
                        break;
                    }
                }
            });
            (listen_addr, hits, handle)
        };

        // 1. BRC-CLOUD primary succeeds without touching Bitails or WhatsOnChain.
        let (a1, h1, t1) = start_server("cloud_ok", txid.clone());
        let ep1 = ScanEndpoints {
            brc_cloud_base: format!("http://{a1}"),
            bitails_base: format!("http://{a1}/bitails"),
            woc_base: format!("http://{a1}/woc"),
        };
        let (cash, items) = scan_address_utxos_with_endpoints(&client, "main", addr, &ep1, &gate, Duration::ZERO, 2, Duration::ZERO).unwrap();
        assert_eq!(cash.len(), 1);
        assert_eq!(cash[0].satoshis, 5000);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].satoshis, 1);
        assert_eq!(h1.load(Ordering::SeqCst), 1);
        t1.join().unwrap();

        // 2. BRC-CLOUD 503 falls through to Bitails.
        let (a2, h2, t2) = start_server("cloud_503_bitails_ok", txid.clone());
        let ep2 = ScanEndpoints {
            brc_cloud_base: format!("http://{a2}"),
            bitails_base: format!("http://{a2}"),
            woc_base: format!("http://{a2}/woc"),
        };
        let (cash, items) = scan_address_utxos_with_endpoints(&client, "main", addr, &ep2, &gate, Duration::ZERO, 2, Duration::ZERO).unwrap();
        assert_eq!(cash.len(), 1);
        assert_eq!(cash[0].satoshis, 3333);
        assert!(items.is_empty());
        assert_eq!(h2.load(Ordering::SeqCst), 2);
        t2.join().unwrap();

        // 3. BRC-CLOUD + Bitails fail -> WhatsOnChain 429 retries and succeeds.
        let (a3, h3, t3) = start_server("woc_retry_ok", txid.clone());
        let ep3 = ScanEndpoints {
            brc_cloud_base: format!("http://{a3}"),
            bitails_base: format!("http://{a3}/bitails"),
            woc_base: format!("http://{a3}/woc"),
        };
        let (cash, items) = scan_address_utxos_with_endpoints(&client, "main", addr, &ep3, &gate, Duration::ZERO, 2, Duration::ZERO).unwrap();
        assert_eq!(cash.len(), 1);
        assert_eq!(cash[0].satoshis, 7777);
        assert!(items.is_empty());
        assert_eq!(h3.load(Ordering::SeqCst), 4);
        t3.join().unwrap();

        // 4. All providers failing / WoC 429 exhausted returns clear retryable error.
        let (a4, _h4, t4) = start_server("woc_429_exhausted", txid);
        let ep4 = ScanEndpoints {
            brc_cloud_base: format!("http://{a4}"),
            bitails_base: format!("http://{a4}/bitails"),
            woc_base: format!("http://{a4}/woc"),
        };
        let err = scan_address_utxos_with_endpoints(&client, "main", addr, &ep4, &gate, Duration::ZERO, 1, Duration::ZERO).unwrap_err();
        assert!(err.contains("429") && err.to_lowercase().contains("retry"), "unexpected err: {err}");
        t4.join().unwrap();
    }

    #[test]
    fn handcash_utxo_set_worker_roundtrip_verifies_signatures_and_unseals_gzip() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use handcash_primitives::keys::verify_ecdsa_der;
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let mut keyring = HandCashKeyring::from_extended_keys(SHARE_ONE, SHARE_TWO).unwrap();
        let sk0 = keyring.private_key_at("m/0/0").unwrap();
        let addr0 = sk0.p2pkh_address(false).unwrap();
        let (lock0, _) = p2pkh_lock_for_address(&addr0).unwrap();
        let txid = "aa".repeat(32);
        let cursor = "11".repeat(12);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let listen_addr = listener.local_addr().unwrap();
        let addr0_srv = addr0.clone();
        let lock0_srv = lock0.clone();
        let txid_srv = txid.clone();
        let cursor_srv = cursor.clone();
        let server = std::thread::spawn(move || {
            let ring_rng = ring::rand::SystemRandom::new();
            for page_idx in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = vec![0u8; 16_384];
                let n = stream.read(&mut buf).unwrap();
                let raw = String::from_utf8_lossy(&buf[..n]);
                let body_str = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                let req: serde_json::Value = serde_json::from_str(body_str).unwrap();
                assert_eq!(req["v"], 1);
                let ts = req["timestamp"].as_i64().unwrap();
                let nonce = req["nonce"].as_str().unwrap();
                let response_key = req["responseKey"].as_str().unwrap();
                let after = req["after"].as_str();
                let limit = req["limit"].as_u64().unwrap() as u32;
                let preimage = utxo_set_preimage(ts, nonce, response_key, after, limit);
                let digest: [u8; 32] = Sha256::digest(preimage.as_bytes()).into();
                let proofs = req["proofs"].as_array().unwrap();
                assert_eq!(proofs.len(), HANDCASH_UTXO_SET_PROBE_PATHS.len());
                for p in proofs {
                    let pk = hex::decode(p["publicKey"].as_str().unwrap()).unwrap();
                    let sig = hex::decode(p["signature"].as_str().unwrap()).unwrap();
                    assert!(verify_ecdsa_der(&pk, &digest, &sig).unwrap(), "proof signature must verify");
                }

                let (status, resp_body) = if page_idx == 2 {
                    ("404 Not Found", serde_json::json!({ "error": "unknown-keys" }).to_string())
                } else {
                    let payload = if page_idx == 0 {
                        assert!(after.is_none());
                        serde_json::json!({
                            "utxos": [{
                                "txid": txid_srv, "vout": 0, "satoshis": 12345,
                                "script": lock0_srv, "address": addr0_srv,
                                "path": "m/0/0", "type": "standard", "status": "available", "height": 850000
                            }],
                            "next": cursor_srv,
                        })
                    } else {
                        assert_eq!(after, Some(cursor_srv.as_str()));
                        serde_json::json!({
                            "utxos": [{
                                "txid": txid_srv, "vout": 1, "satoshis": 1,
                                "script": format!("{lock0_srv}0063036f726468"), "address": addr0_srv,
                                "path": "m/0/0", "type": "ordinal", "status": "available", "height": 850001
                            }],
                            "next": serde_json::Value::Null,
                        })
                    };
                    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
                    gz.write_all(&serde_json::to_vec(&payload).unwrap()).unwrap();
                    let plain_gz = gz.finish().unwrap();
                    let ephem = EphemeralPrivateKey::generate(&ECDH_P256, &ring_rng).unwrap();
                    let ephem_pub = ephem.compute_public_key().unwrap();
                    let peer_raw = BASE64.decode(response_key).unwrap();
                    let info = format!("{HANDCASH_UTXO_SET_PROTOCOL} response");
                    let aes_key = agreement::agree_ephemeral(
                        ephem,
                        &UnparsedPublicKey::new(&ECDH_P256, &peer_raw),
                        |shared| {
                            let mut okm = [0u8; 32];
                            Hkdf::<Sha256>::new(Some(nonce.as_bytes()), shared)
                                .expand(info.as_bytes(), &mut okm)
                                .unwrap();
                            okm
                        },
                    ).unwrap();
                    let iv = [7u8; 12];
                    let cipher = Aes256Gcm::new_from_slice(&aes_key).unwrap();
                    let ct = cipher.encrypt(Nonce::from_slice(&iv), Payload { msg: &plain_gz, aad: nonce.as_bytes() }).unwrap();
                    (
                        "200 OK",
                        serde_json::json!({
                            "v": 1,
                            "key": BASE64.encode(ephem_pub.as_ref()),
                            "iv": BASE64.encode(iv),
                            "data": BASE64.encode(ct),
                        }).to_string(),
                    )
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}", resp_body.len());
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        let base = format!("http://{listen_addr}");
        let rows = fetch_handcash_utxo_set_with_base(&client, &mut keyring, &base, 1_700_000_000_000).unwrap();
        assert_eq!(rows.len(), 2);
        let verified = verify_handcash_utxo_set(&mut keyring, &rows, &BTreeMap::new(), false);
        assert_eq!(verified.cash_utxos.len(), 1);
        assert_eq!(verified.cash_utxos[0].satoshis, 12345);
        assert_eq!(verified.item_utxos.len(), 1);
        assert_eq!(verified.rejected, 0);

        let err = fetch_handcash_utxo_set_with_base(&client, &mut keyring, &base, 1_700_000_000_000).unwrap_err();
        assert!(matches!(err, UtxoSetFetchError::UnknownKeys(_)));
        server.join().unwrap();
    }
}
