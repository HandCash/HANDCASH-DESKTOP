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
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::signer::{
    address_to_locking_script, build_and_sign_p2pkh_tx, estimate_p2pkh_fee,
    p2pkh_locking_script_from_pubkey, SigningInputSpec, DEFAULT_BSV_DUST_THRESHOLD_SATS,
};
use handcash_bitcoin::tx::{Transaction, TxOutput};
use handcash_engine::send::DEFAULT_SAT_PER_KB;
use handcash_primitives::encoding::{decode_hex, encode_hex};
use handcash_primitives::keys::{
    decode_p2pkh_address, decrypt_brc2, derive_mnemonic_hd_path, entropy_to_mnemonic, hash160,
    mnemonic_to_seed, parse_mnemonic, sign_ecdsa_der, Bip32Node, SecretKeyBytes,
};
use flate2::read::GzDecoder;
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LEGACY_IMPORT_STORE_PREFIX: &str = "handcash.brc100.vault.legacy_imports";
const JS_IMPORT_STORE_KEY: &str = "handcash.import.sources.v1";
const LEGACY_IMPORT_ENVELOPE_VERSION: u32 = 1;
const LEGACY_IMPORT_ENVELOPE_V2: u32 = 2;
/// Maximum 1-sat item inputs packed into one raw P2PKH legacy sweep transaction.
/// Each P2PKH item costs ~182 B (148 B in + 34 B out), so 100 items is ~18.4 KB raw
/// (well under 100 KB relay limits and aligned with `IMPORT_CHUNK = 100`).
/// Proof-carrying BRC-150 migrates stay lower (24 items/tx) because parent proofs add size.
pub const MAX_ITEMS_PER_SWEEP_TX: usize = 100;
const SCAN_CONCURRENCY: usize = 2;
const WOC_MIN_SPACING: Duration = Duration::from_millis(400);
const WOC_MAX_RETRIES: u32 = 3;
const WOC_RETRY_BASE_BACKOFF: Duration = Duration::from_secs(1);
const WOC_RETRY_MAX_BACKOFF: Duration = Duration::from_secs(30);
const WOC_SPENT_CHUNK: usize = 20;
const WOC_ITEM_FALLBACK_CAP: usize = 500;
const TERANODE_UTXO_CHUNK: usize = 500;
const TERANODE_MAX_RETRIES: u32 = 2;
const TERANODE_RETRY_BASE_BACKOFF: Duration = Duration::from_millis(500);
const BROADCAST_MAX_RETRIES: u32 = 3;
const SWEEP_INTER_BATCH_SPACING: Duration = Duration::from_millis(250);
const SWEEP_RETRY_BASE_MS: i64 = 30_000;
const SWEEP_RETRY_MAX_MS: i64 = 30 * 60 * 1_000;
const SWEEP_METADATA_SYNC_EVERY_BATCHES: usize = 10;
const TERANODE_UTXO_OK: u64 = 0;
const TERANODE_UTXO_SPENT: u64 = 1;
const TERANODE_UTXO_NOT_FOUND: u64 = 3;
const TERANODE_UTXO_HOSTS_MAIN: &[&str] = &[
    "https://mainnet.gorillanode.io/api/v1",
    "https://mainnet2.gorillanode.io/api/v1",
];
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locking_script_hex: Option<String>,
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
    #[serde(default)]
    pub attempt_count: u32,
    #[serde(default)]
    pub last_attempt_ms: i64,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Live progress snapshot emitted during batched legacy item sweeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SweepProgress {
    pub message: String,
    pub percent: Option<u8>,
    pub swept_items: usize,
    pub total_items: usize,
    pub txs_sent: usize,
    pub batch: usize,
    pub total_batches: usize,
}

/// Summary returned by `sweep_source_items_with_progress`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SweepOutcome {
    pub last_txid: String,
    pub swept_items: usize,
    pub skipped_already_swept: usize,
    pub skipped_stale: usize,
    pub skipped_unspendable: usize,
    pub txs_sent: usize,
    pub remaining_items: usize,
    pub paused: bool,
    pub note: Option<String>,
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

    pub fn pending_sweep_item_count(&self) -> usize {
        self.item_utxos
            .iter()
            .filter(|u| self.checkpoint.swept_outpoints.contains(&outpoint_key(u)))
            .count()
    }

    pub fn to_view(&self) -> ImportedSourceView {
        ImportedSourceView {
            id: self.id.clone(),
            kind: self.kind,
            label: self.label.clone(),
            handle: self.handle.clone(),
            cash_sats: self.cash_sats(),
            item_count: self.item_count(),
            pending_sweep_items: self.pending_sweep_item_count(),
            has_scan: self.has_scan || self.scan_complete,
            scan_complete: self.scan_complete,
            last_sweep_summary: self.last_sweep_summary.clone(),
        }
    }

    pub fn handcash_keyring(&self) -> Result<Option<HandCashKeyring>, String> {
        let Some((ref first, ref second)) = self.handcash_shares else { return Ok(None); };
        match self.kind {
            ImportSourceKind::HandCash => HandCashKeyring::from_extended_keys(first, second).map(Some),
            ImportSourceKind::HandCashSsss => HandCashKeyring::from_ssss_shares(first, second).map(Some),
            _ => Ok(None),
        }
    }

    pub fn browser_items(&self) -> Vec<ImportBrowserItem> {
        self.item_utxos.iter().map(format_browser_item).collect()
    }

    /// Filter and slice 1-sat items for a single browser page without allocating all rows.
    pub fn browser_items_page(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> (Vec<ImportBrowserItem>, usize) {
        let q = query.trim().to_ascii_lowercase();
        let mut total = 0usize;
        let mut page = Vec::with_capacity(limit.min(self.item_utxos.len()));
        for u in &self.item_utxos {
            let matches = if q.is_empty() {
                true
            } else {
                let outpoint = format!("{}_{}", u.txid, u.vout);
                outpoint.to_ascii_lowercase().contains(&q)
                    || u.address.to_ascii_lowercase().contains(&q)
            };
            if matches {
                if total >= offset && page.len() < limit {
                    page.push(format_browser_item(u));
                }
                total += 1;
            }
        }
        (page, total)
    }
}

fn format_browser_item(u: &LegacyUtxo) -> ImportBrowserItem {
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
        "handcash-ssss" => ImportSourceKind::HandCashSsss,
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
            Some(serde_json::json!({ "kind": src.kind.as_str(), "first": first, "second": second }))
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
        ImportSourceKind::HandCash | ImportSourceKind::HandCashSsss => SecretFields {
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
        if matches!(kind, ImportSourceKind::HandCash | ImportSourceKind::HandCashSsss) {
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
            if let Some(mut src) = convert_js_source(val, testnet) {
                let replace = map
                    .get(&src.id)
                    .map(|prev| src.updated_at > prev.updated_at)
                    .unwrap_or(true);
                if replace {
                    // Never allow a newer JS mirror summary to erase local swept checkpoints
                    // or unconfirmed signed sweep records.
                    if let Some(prev) = map.get(&src.id) {
                        for op in &prev.checkpoint.swept_outpoints {
                            src.checkpoint.swept_outpoints.insert(op.trim().to_ascii_lowercase());
                        }
                        let known_txids: HashSet<String> = src
                            .checkpoint
                            .signed_sweeps
                            .iter()
                            .map(|r| r.txid.clone())
                            .collect();
                        for rec in &prev.checkpoint.signed_sweeps {
                            if !known_txids.contains(&rec.txid) {
                                src.checkpoint.signed_sweeps.push(rec.clone());
                            }
                        }
                        if src.item_utxos.is_empty() && !prev.item_utxos.is_empty() {
                            src.item_utxos = prev.item_utxos.clone();
                        }
                        if src.cash_utxos.is_empty() && !prev.cash_utxos.is_empty() {
                            src.cash_utxos = prev.cash_utxos.clone();
                        }
                    }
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

fn save_source_for_account_mode(
    services: &AppServices,
    scope: &AccountScope,
    mut src: StoredLegacySource,
    mirror_and_sync: bool,
) -> Result<bool, String> {
    let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    if src.created_at <= 0 { src.created_at = now; }
    src.updated_at = now;
    let js_val = if mirror_and_sync { to_js_source_value(&src) } else { None };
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
    if mirror_and_sync {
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
    }
    Ok(existing)
}

pub fn save_source_for_account(services: &AppServices, scope: &AccountScope, src: StoredLegacySource) -> Result<bool, String> {
    save_source_for_account_mode(services, scope, src, true)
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
/// HandCash Paymail bsvalias discovery origin (`/.well-known/bsvalias`).
pub const HANDCASH_BSVALIAS_ORIGIN: &str = "https://cloud.handcash.io";
/// Legacy HandCash paymail domain for `{alias}@{domain.tld}` template expansion.
pub const HANDCASH_BSVALIAS_DOMAIN: &str = "handcash.io";
/// BRFC capability id for Paymail Public Profile (`{ name, avatar }`).
pub const BSVALIAS_PUBLIC_PROFILE_CAPABILITY: &str = "f12f968c92d6";
const BSVALIAS_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(3600);
/// Maximum avatar payload size accepted by `AppServices::save_public_identity_profile`.
pub const PROFILE_IMAGE_MAX_BYTES: usize = 65_536;
const PROFILE_AVATAR_DOWNLOAD_CAP_BYTES: usize = 2 * 1024 * 1024;
const PROFILE_FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const PROFILE_MAX_REDIRECTS: usize = 3;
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
/// When ownership is verified and networking is enabled, also populates an unset wallet profile
/// (display name/username and profile picture) best-effort from the public paymail profile.
pub fn probe_source_handcash_handle(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    raw_handle: &str,
) -> Result<HandleProbe, String> {
    probe_source_handcash_handle_with_bases(
        services,
        scope,
        source_id,
        raw_handle,
        HANDCASH_PKI_BASE_URL,
        if services.is_network_disabled() {
            None
        } else {
            Some(HANDCASH_BSVALIAS_ORIGIN)
        },
    )
}

pub fn probe_source_handcash_handle_with_base(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    raw_handle: &str,
    pki_base: &str,
) -> Result<HandleProbe, String> {
    probe_source_handcash_handle_with_bases(services, scope, source_id, raw_handle, pki_base, None)
}

pub fn probe_source_handcash_handle_with_bases(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    raw_handle: &str,
    pki_base: &str,
    bsvalias_origin: Option<&str>,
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
        if let Some(origin) = bsvalias_origin {
            let _ = sync_legacy_handcash_profile_via_bsvalias(services, scope, None, &probe.handle, origin);
        }
    }
    Ok(probe)
}

/// Public profile metadata returned by the discovered Paymail `f12f968c92d6` capability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandCashPublicProfile {
    pub handle: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// Sanitize a display name or handle to fit `save_public_identity_profile` constraints
/// (non-empty, not an email address, at most 64 UTF-8 bytes).
fn sanitize_profile_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('@') && trimmed.contains('.') {
        return None;
    }
    if trimmed.len() <= 64 {
        return Some(trimmed.to_string());
    }
    let mut end = 64;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let sliced = trimmed[..end].trim();
    if sliced.is_empty() { None } else { Some(sliced.to_string()) }
}

/// Strict magic-byte detection for safe raster avatar formats (never SVG/HTML/scriptable formats).
fn detect_raster_avatar_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

fn is_valid_avatar_data_url(data_url: &str, max_bytes: usize) -> bool {
    let trimmed = data_url.trim();
    let Some(rest) = trimmed.strip_prefix("data:") else { return false; };
    let Some((meta, b64)) = rest.split_once(";base64,") else { return false; };
    let ct = meta.trim().to_ascii_lowercase();
    if !matches!(ct.as_str(), "image/png" | "image/jpeg" | "image/webp" | "image/gif") {
        return false;
    }
    BASE64
        .decode(b64.trim())
        .is_ok_and(|bytes| !bytes.is_empty() && bytes.len() <= max_bytes && detect_raster_avatar_mime(&bytes).is_some())
}

fn encode_avatar_data_url(bytes: &[u8], max_bytes: usize) -> Option<String> {
    let mime = detect_raster_avatar_mime(bytes)?;
    if bytes.len() <= max_bytes {
        return Some(format!("data:{mime};base64,{}", BASE64.encode(bytes)));
    }
    #[cfg(any(feature = "aeon", feature = "desktop"))]
    {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(2048);
        limits.max_image_height = Some(2048);
        limits.max_alloc = Some(32 * 1024 * 1024);
        reader.limits(limits);
        let decoded = reader.decode().ok()?;
        for max_dim in [256u32, 192, 128, 96] {
            let resized = if decoded.width() > max_dim || decoded.height() > max_dim {
                decoded.resize(max_dim, max_dim, image::imageops::FilterType::Triangle)
            } else {
                decoded.clone()
            };
            let mut png_buf = Vec::new();
            if resized
                .write_to(&mut std::io::Cursor::new(&mut png_buf), image::ImageFormat::Png)
                .is_ok()
                && png_buf.len() <= max_bytes
            {
                return Some(format!("data:image/png;base64,{}", BASE64.encode(&png_buf)));
            }
            let rgb = resized.to_rgb8();
            for quality in [82u8, 70, 58] {
                let mut jpg_buf = Vec::new();
                let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg_buf, quality);
                if encoder
                    .encode(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
                    .is_ok()
                    && jpg_buf.len() <= max_bytes
                {
                    return Some(format!("data:image/jpeg;base64,{}", BASE64.encode(&jpg_buf)));
                }
            }
        }
    }
    let _ = max_bytes;
    None
}

fn build_profile_http_client() -> Result<reqwest::blocking::Client, String> {
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= PROFILE_MAX_REDIRECTS {
            return attempt.stop();
        }
        if crate::native_services::validate_https_or_loopback_url(attempt.url().as_str()).is_ok() {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    reqwest::blocking::Client::builder()
        .timeout(PROFILE_FETCH_TIMEOUT)
        .redirect(redirect_policy)
        .build()
        .map_err(|e| e.to_string())
}

const MAX_BSVALIAS_TEMPLATE_CACHE_ENTRIES: usize = 64;

fn bsvalias_profile_template_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, std::time::Instant)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (String, std::time::Instant)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn insert_bsvalias_profile_template(origin: String, template: String) {
    let mut cache = bsvalias_profile_template_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, (_, fetched_at)| fetched_at.elapsed() < BSVALIAS_DISCOVERY_CACHE_TTL);
    while cache.len() >= MAX_BSVALIAS_TEMPLATE_CACHE_ENTRIES && !cache.contains_key(&origin) {
        let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, (_, fetched_at))| *fetched_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        cache.remove(&oldest_key);
    }
    cache.insert(origin, (template, std::time::Instant::now()));
}

fn expand_bsvalias_template(
    template: &str,
    alias: &str,
    domain: &str,
    origin_url: &reqwest::Url,
) -> Result<String, String> {
    if !template.contains("{alias}") {
        return Err("bsvalias public-profile template missing {alias}".into());
    }
    let expanded = template
        .replace("{alias}", alias)
        .replace("{domain.tld}", domain);
    if expanded.contains('{') || expanded.contains('}') {
        return Err("bsvalias public-profile template contains unknown placeholder".into());
    }
    let target = crate::native_services::validate_https_or_loopback_url(&expanded)?;
    if origin_url.scheme() == "https" && target.scheme() != "https" {
        return Err("bsvalias public-profile capability cannot downgrade from https".into());
    }
    Ok(expanded)
}

/// Discover the Paymail `f12f968c92d6` public-profile URL template via `/.well-known/bsvalias`.
pub fn discover_bsvalias_public_profile_template(
    bsvalias_origin: &str,
) -> Result<Option<String>, String> {
    let origin_trimmed = bsvalias_origin.trim().trim_end_matches('/');
    let origin_url = crate::native_services::validate_https_or_loopback_url(origin_trimmed)?;
    let well_known_url = format!("{origin_trimmed}/.well-known/bsvalias");
    let client = build_profile_http_client()?;
    let resp = client
        .get(&well_known_url)
        .header("accept", "application/json")
        .send()
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("bsvalias discovery {status}"));
    }
    let body: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    let Some(template) = body
        .get("capabilities")
        .and_then(|c| c.get(BSVALIAS_PUBLIC_PROFILE_CAPABILITY))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    // Validate template shape and URL safety before returning or caching it.
    let _ = expand_bsvalias_template(template, "probe", HANDCASH_BSVALIAS_DOMAIN, &origin_url)?;
    Ok(Some(template.to_string()))
}

fn resolve_bsvalias_public_profile_url(
    handle: &str,
    bsvalias_origin: &str,
) -> Result<Option<String>, String> {
    let origin_trimmed = bsvalias_origin.trim().trim_end_matches('/');
    let origin_url = crate::native_services::validate_https_or_loopback_url(origin_trimmed)?;
    let cached = bsvalias_profile_template_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(origin_trimmed)
        .filter(|(_, fetched_at)| fetched_at.elapsed() < BSVALIAS_DISCOVERY_CACHE_TTL)
        .map(|(tpl, _)| tpl.clone());
    let template = match cached {
        Some(tpl) => tpl,
        None => {
            let Some(tpl) = discover_bsvalias_public_profile_template(origin_trimmed)? else {
                return Ok(None);
            };
            insert_bsvalias_profile_template(origin_trimmed.to_string(), tpl.clone());
            tpl
        }
    };
    let url = expand_bsvalias_template(&template, handle, HANDCASH_BSVALIAS_DOMAIN, &origin_url)?;
    Ok(Some(url))
}

/// Fetch public HandCash display name and avatar URL for `raw_handle` via `/.well-known/bsvalias`.
pub fn fetch_handcash_public_profile(raw_handle: &str) -> Result<Option<HandCashPublicProfile>, String> {
    fetch_handcash_public_profile_via_bsvalias(raw_handle, HANDCASH_BSVALIAS_ORIGIN)
}

pub fn fetch_handcash_public_profile_via_bsvalias(
    raw_handle: &str,
    bsvalias_origin: &str,
) -> Result<Option<HandCashPublicProfile>, String> {
    let handle = normalize_handcash_handle(raw_handle)
        .ok_or_else(|| "Invalid HandCash handle".to_string())?;
    let Some(url) = resolve_bsvalias_public_profile_url(&handle, bsvalias_origin)? else {
        return Ok(None);
    };
    let client = build_profile_http_client()?;
    let resp = client
        .get(&url)
        .header("accept", "application/json")
        .send()
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    if status == 400 || status == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("HandCash public profile {status}"));
    }
    let body: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    let name = body
        .get("name")
        .and_then(serde_json::Value::as_str)
        .and_then(sanitize_profile_name);
    let avatar_url = body
        .get("avatar")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|u| crate::native_services::validate_https_or_loopback_url(u).is_ok())
        .map(ToString::to_string);
    Ok(Some(HandCashPublicProfile {
        handle,
        name,
        avatar_url,
    }))
}

/// Download a validated HTTPS (or loopback) raster avatar image and return a bounded
/// `data:image/*;base64,...` URI no larger than `max_bytes`.
pub fn fetch_profile_avatar_data_url(avatar_url: &str, max_bytes: usize) -> Option<String> {
    crate::native_services::validate_https_or_loopback_url(avatar_url).ok()?;
    let client = build_profile_http_client().ok()?;
    let resp = client
        .get(avatar_url.trim())
        .header("accept", "image/png,image/jpeg,image/webp,image/gif")
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if let Some(len) = resp.content_length() {
        if len as usize > PROFILE_AVATAR_DOWNLOAD_CAP_BYTES {
            return None;
        }
    }
    let mut bytes = Vec::new();
    resp.take((PROFILE_AVATAR_DOWNLOAD_CAP_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() > PROFILE_AVATAR_DOWNLOAD_CAP_BYTES {
        return None;
    }
    encode_avatar_data_url(&bytes, max_bytes)
}

fn active_session_matches_scope(
    services: &AppServices,
    scope: &AccountScope,
    expected_generation: Option<u64>,
) -> Option<SessionSummary> {
    let summary = services.current_session_summary()?;
    if !summary.identity_key.eq_ignore_ascii_case(&scope.identity_key)
        || !summary.chain.eq_ignore_ascii_case(&scope.chain)
        || summary.account_index != scope.account_index
    {
        return None;
    }
    if let Some(gen) = expected_generation {
        if summary.generation != gen {
            return None;
        }
    }
    let held_here = services
        .list_vault_accounts()
        .into_iter()
        .find(|a| a.index == summary.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !held_here {
        return None;
    }
    Some(summary)
}

fn is_default_vault_account_name(index: u32, name: &str) -> bool {
    let trimmed = name.trim();
    if index == 0 {
        trimmed.eq_ignore_ascii_case("Primary")
    } else {
        trimmed.eq_ignore_ascii_case(&format!("Wallet {index}"))
    }
}

/// Returns true when the account already displays a user-set name that migration
/// must not shadow or replace (any non-empty profile resolved via `account_profile_for`
/// — including a presented profile on another identity key, a linked BAP identity on
/// this key, or a sibling card — or a custom non-default vault account label).
/// Called only when `identity_profile_for` for `scope.identity_key` is `None`.
fn has_protected_account_display_name(services: &AppServices, scope: &AccountScope) -> bool {
    if services
        .account_profile_for(&scope.chain, scope.account_index, &scope.identity_key)
        .is_some_and(|p| !p.name.trim().is_empty())
    {
        return true;
    }
    services
        .list_vault_accounts()
        .into_iter()
        .find(|a| a.index == scope.account_index)
        .is_some_and(|a| {
            let trimmed = a.name.trim();
            !trimmed.is_empty() && !is_default_vault_account_name(a.index, trimmed)
        })
}

/// Populate the active account's self-published profile (name and avatar) from imported
/// account metadata without overwriting fields the user has already customized.
/// Returns `Ok(true)` if the profile was written, `Ok(false)` if skipped/already complete.
pub fn apply_imported_account_profile(
    services: &AppServices,
    scope: &AccountScope,
    expected_generation: Option<u64>,
    handle: Option<&str>,
    display_name: Option<&str>,
    avatar_url: Option<&str>,
    avatar_data_url: Option<&str>,
) -> Result<bool, String> {
    let Some(_) = active_session_matches_scope(services, scope, expected_generation) else {
        return Ok(false);
    };
    let existing = services.identity_profile_for(&scope.chain, &scope.identity_key);
    if let Some(ref prof) = existing {
        if !prof.name.trim().is_empty() && prof.image_data_url.is_some() {
            return Ok(false);
        }
    } else if has_protected_account_display_name(services, scope) {
        return Ok(false);
    }
    let final_name = match existing {
        Some(ref prof) if !prof.name.trim().is_empty() => prof.name.clone(),
        _ => display_name
            .and_then(sanitize_profile_name)
            .or_else(|| {
                handle
                    .and_then(normalize_handcash_handle)
                    .and_then(|h| sanitize_profile_name(&h))
            })
            .unwrap_or_default(),
    };
    if final_name.is_empty() {
        return Ok(false);
    }
    let final_desc = existing
        .as_ref()
        .map(|p| p.description.clone())
        .unwrap_or_default();
    let existing_avatar = existing.as_ref().and_then(|p| p.image_data_url.clone());
    let new_avatar = if existing_avatar.is_some() {
        None
    } else if let Some(data_url) = avatar_data_url.filter(|u| is_valid_avatar_data_url(u, PROFILE_IMAGE_MAX_BYTES)) {
        Some(data_url.trim().to_string())
    } else if let Some(url) = avatar_url.filter(|_| !services.is_network_disabled()) {
        fetch_profile_avatar_data_url(url, PROFILE_IMAGE_MAX_BYTES)
    } else {
        None
    };
    if existing.is_some() && new_avatar.is_none() {
        return Ok(false);
    }
    let final_avatar = existing_avatar.or(new_avatar);
    let Some(summary) = active_session_matches_scope(services, scope, expected_generation) else {
        return Ok(false);
    };
    // Re-check right before writing so a user edit made during avatar fetch is never overwritten.
    let latest_direct = services.identity_profile_for(&scope.chain, &scope.identity_key);
    let (write_name, write_desc, write_avatar) = if let Some(ref prof) = latest_direct {
        let keep_name = if !prof.name.trim().is_empty() {
            prof.name.clone()
        } else {
            final_name
        };
        let keep_avatar = prof.image_data_url.clone().or(final_avatar);
        if keep_avatar == prof.image_data_url && keep_name == prof.name {
            return Ok(false);
        }
        (keep_name, prof.description.clone(), keep_avatar)
    } else {
        if has_protected_account_display_name(services, scope) {
            return Ok(false);
        }
        (final_name, final_desc, final_avatar)
    };
    services.save_public_identity_profile(
        &summary,
        &scope.identity_key,
        &write_name,
        &write_desc,
        write_avatar.as_deref(),
    )?;
    services.notify_snapshot_changed();
    Ok(true)
}

/// Resolve missing display name/avatar from the discovered Paymail public profile
/// (`/.well-known/bsvalias` capability `f12f968c92d6`, best-effort) and apply any
/// missing fields to the active account's profile.
pub fn sync_legacy_handcash_profile_via_bsvalias(
    services: &AppServices,
    scope: &AccountScope,
    expected_generation: Option<u64>,
    raw_handle: &str,
    bsvalias_origin: &str,
) -> Result<bool, String> {
    if active_session_matches_scope(services, scope, expected_generation).is_none() {
        return Ok(false);
    }
    let existing = services.identity_profile_for(&scope.chain, &scope.identity_key);
    if existing.is_none() && has_protected_account_display_name(services, scope) {
        return Ok(false);
    }
    let has_name = existing.as_ref().is_some_and(|p| !p.name.trim().is_empty());
    let has_avatar = existing.as_ref().is_some_and(|p| p.image_data_url.is_some());
    if has_name && has_avatar {
        return Ok(false);
    }
    let mut resolved_name = None;
    let mut resolved_avatar_url = None;
    if !services.is_network_disabled() {
        if let Ok(Some(remote)) = fetch_handcash_public_profile_via_bsvalias(raw_handle, bsvalias_origin) {
            resolved_name = remote.name;
            resolved_avatar_url = remote.avatar_url;
        }
    }
    apply_imported_account_profile(
        services,
        scope,
        expected_generation,
        Some(raw_handle),
        resolved_name.as_deref(),
        resolved_avatar_url.as_deref(),
        None,
    )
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

/// GF(256) multiplication with AES irreducible polynomial `0x11b` (matching `dart_ssss` `GF256`).
fn gf256_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p: u8 = 0;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    p
}

/// Multiplicative inverse in GF(256) (`a^254`, with `0 -> 0`).
fn gf256_inv(a: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    let mut result: u8 = 1;
    let mut base = a;
    let mut exp: u8 = 254;
    while exp > 0 {
        if (exp & 1) != 0 {
            result = gf256_mul(result, base);
        }
        base = gf256_mul(base, base);
        exp >>= 1;
    }
    result
}

fn gf256_div(dividend: u8, divisor: u8) -> u8 {
    if dividend == 0 {
        return 0;
    }
    gf256_mul(dividend, gf256_inv(divisor))
}

/// Parse a legacy HandCash SSSS share: either a BIP-39 recovery phrase (typically 12 words)
/// or a raw hex entropy share (typically 32 hex chars / 16 bytes).
/// Returns `(normalized_input, entropy_bytes)`.
fn parse_ssss_share(raw: &str, field_name: &str) -> Result<(String, Vec<u8>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field_name} is empty."));
    }
    if let Ok((canonical, entropy)) = parse_mnemonic(trimmed) {
        return Ok((canonical, entropy.to_vec()));
    }
    let compact: String = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if matches!(compact.len(), 32 | 40 | 48 | 56 | 64) && compact.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = decode_hex(&compact)
            .map_err(|_| format!("{field_name} is not valid hex."))?;
        return Ok((compact, bytes));
    }
    Err(format!("{field_name} must be a valid 12-word recovery phrase or 32-character hex share."))
}

/// Recompose two legacy HandCash SSSS shares into master BIP-39 entropy bytes.
/// Matches `handcash_mobile_app` `EntropyFactory.recomposeEntropy` + `dart_ssss` `SecretScheme(2, 2)`
/// over GF(256) (`0x11b`), using each share's leading byte (`share[0]`) as its x-coordinate.
pub fn recompose_handcash_ssss_entropy(share_a: &[u8], share_b: &[u8]) -> Result<Vec<u8>, String> {
    if share_a.len() != share_b.len() || !matches!(share_a.len(), 16 | 20 | 24 | 28 | 32) {
        return Err("Legacy HandCash SSSS shares must both be valid 16..32-byte shares of matching length.".into());
    }
    if share_a == share_b {
        return Err("Both fields hold the same share. Enter your recovery phrase and the extra cloud share from support.".into());
    }
    let x1 = share_a[0];
    let x2 = share_b[0];
    if x1 == x2 {
        // Matches Dart Map literal `{ s1[0]: s1, s2[0]: s2 }` collapse when byte 0 collides.
        return Ok(share_b.to_vec());
    }
    let denom = x1 ^ x2;
    let l0 = gf256_div(x2, denom);
    let l1 = gf256_div(x1, denom);
    let mut out = Vec::with_capacity(share_a.len());
    for (&y1, &y2) in share_a.iter().zip(share_b.iter()) {
        out.push(gf256_mul(y1, l0) ^ gf256_mul(y2, l1));
    }
    Ok(out)
}

#[derive(Clone)]
enum HandCashKeyringBackend {
    Multiplicative {
        share_one: Bip32Node,
        share_two: Bip32Node,
        root_cache: BTreeMap<String, (Bip32Node, Bip32Node)>,
    },
    SingleRoot {
        root: Bip32Node,
        root_cache: BTreeMap<String, Bip32Node>,
    },
}

/// Full HandCash HD keyring supporting both two-party multiplicative xprvs (`d = (d1 * d2) mod n`)
/// and legacy HandCash SSSS recomposed single-root wallets (`m/{root}/{index}`).
#[derive(Clone)]
pub struct HandCashKeyring {
    backend: HandCashKeyringBackend,
}

impl HandCashKeyring {
    pub fn from_extended_keys(first: &str, second: &str) -> Result<Self, String> {
        if let Some(problem) = describe_key_pair_problem(first, second) {
            return Err(problem);
        }
        let (share_one, _) = Bip32Node::from_xprv(first.trim()).map_err(|e| e.to_string())?;
        let (share_two, _) = Bip32Node::from_xprv(second.trim()).map_err(|e| e.to_string())?;
        Ok(Self {
            backend: HandCashKeyringBackend::Multiplicative {
                share_one,
                share_two,
                root_cache: BTreeMap::new(),
            },
        })
    }

    pub fn from_ssss_shares(user_share: &str, cloud_share: &str) -> Result<Self, String> {
        let (_, s1) = parse_ssss_share(user_share, "Legacy recovery phrase")?;
        let (_, s2) = parse_ssss_share(cloud_share, "Cloud share")?;
        let recomposed_entropy = recompose_handcash_ssss_entropy(&s1, &s2)?;
        let mnemonic = entropy_to_mnemonic(&recomposed_entropy)
            .map_err(|e| format!("Failed to encode recomposed SSSS entropy: {e}"))?;
        let seed = mnemonic_to_seed(&mnemonic, "")
            .map_err(|e| format!("Failed to derive seed from recomposed SSSS entropy: {e}"))?;
        let root = Bip32Node::from_seed(&seed[..])
            .map_err(|e| format!("Failed to derive HD root from recomposed SSSS seed: {e}"))?;
        Ok(Self {
            backend: HandCashKeyringBackend::SingleRoot {
                root,
                root_cache: BTreeMap::new(),
            },
        })
    }

    pub fn private_key_at(&mut self, path: &str) -> Result<SecretKeyBytes, String> {
        let trimmed = path.trim();
        match &mut self.backend {
            HandCashKeyringBackend::Multiplicative { share_one, share_two, root_cache } => {
                let (k1, k2) = if trimmed == "m" {
                    (
                        share_one.private_key().map_err(|e| e.to_string())?,
                        share_two.private_key().map_err(|e| e.to_string())?,
                    )
                } else {
                    let sep = trimmed.rfind('/').ok_or_else(|| format!("Not a HandCash path: {trimmed}"))?;
                    let root_path = &trimmed[..sep];
                    let child_index: u32 = trimmed[sep + 1..].parse().map_err(|_| format!("Not a HandCash path: {trimmed}"))?;
                    if child_index >= 0x8000_0000 {
                        return Err(format!("Hardened child not supported in HandCash path: {trimmed}"));
                    }
                    let (r1, r2) = if let Some(cached) = root_cache.get(root_path) {
                        cached.clone()
                    } else {
                        let pair = if root_path.is_empty() || root_path == "m" {
                            (share_one.clone(), share_two.clone())
                        } else {
                            let a = share_one.derive_path(root_path).map_err(|e| format!("Invalid HandCash root path {root_path}: {e}"))?;
                            let b = share_two.derive_path(root_path).map_err(|e| format!("Invalid HandCash root path {root_path}: {e}"))?;
                            (a, b)
                        };
                        root_cache.insert(root_path.to_string(), pair.clone());
                        pair
                    };
                    let c1 = r1.derive_child(child_index).map_err(|e| format!("Failed deriving share 1 at {trimmed}: {e}"))?.private_key().map_err(|e| e.to_string())?;
                    let c2 = r2.derive_child(child_index).map_err(|e| format!("Failed deriving share 2 at {trimmed}: {e}"))?.private_key().map_err(|e| e.to_string())?;
                    (c1, c2)
                };
                k1.mul_mod_n(&k2).map_err(|_| format!("Recovered an invalid key at {trimmed}."))
            }
            HandCashKeyringBackend::SingleRoot { root, root_cache } => {
                if trimmed == "m" {
                    return root.private_key().map_err(|e| e.to_string());
                }
                let sep = trimmed.rfind('/').ok_or_else(|| format!("Not a HandCash path: {trimmed}"))?;
                let root_path = &trimmed[..sep];
                let child_index: u32 = trimmed[sep + 1..].parse().map_err(|_| format!("Not a HandCash path: {trimmed}"))?;
                if child_index >= 0x8000_0000 {
                    return Err(format!("Hardened child not supported in HandCash path: {trimmed}"));
                }
                let r = if let Some(cached) = root_cache.get(root_path) {
                    cached.clone()
                } else {
                    let node = if root_path.is_empty() || root_path == "m" {
                        root.clone()
                    } else {
                        root.derive_path(root_path).map_err(|e| format!("Invalid HandCash root path {root_path}: {e}"))?
                    };
                    root_cache.insert(root_path.to_string(), node.clone());
                    node
                };
                r.derive_child(child_index)
                    .map_err(|e| format!("Failed deriving key at {trimmed}: {e}"))?
                    .private_key()
                    .map_err(|e| e.to_string())
            }
        }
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
        if row.satoshis == 0 || row.status.trim().eq_ignore_ascii_case("spent") { continue; }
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
        let utxo = LegacyUtxo {
            txid: row.txid.to_ascii_lowercase(),
            vout: row.vout,
            satoshis: row.satoshis,
            address: dk.address.clone(),
            locking_script_hex: if row.satoshis == 1 || !exact_p2pkh { Some(script_lower) } else { None },
        };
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
        ImportSourceKind::HandCashSsss => {
            let (first, _) = parse_ssss_share(&fields.primary, "Legacy recovery phrase")?;
            let (second, _) = parse_ssss_share(&fields.secondary, "Cloud share")?;
            let mut keyring = HandCashKeyring::from_ssss_shares(&first, &second)?;
            keys = keyring.derive_initial_keys(testnet)?;
            js_secret = Some(serde_json::json!({ "kind": "handcash-ssss", "first": first, "second": second }));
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
            locking_script_hex: None,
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
    max_retries: u32,
    base_backoff: Duration,
) -> Result<Vec<handcash_net::AddressUnspentRow>, String> {
    let url = format!("{}/address/{addr}/unspent", base.trim_end_matches('/'));
    let mut last_err = String::new();
    for attempt in 0..=max_retries {
        match client.get(&url).send() {
            Ok(resp) if resp.status().is_success() => {
                let val: serde_json::Value = resp.json().map_err(|e| format!("Invalid Bitails UTXO response: {e}"))?;
                let valid_shape = val.get("unspent").and_then(|v| v.as_array()).is_some() || val.as_array().is_some();
                if !valid_shape {
                    return Err(format!("Invalid Bitails UTXO payload for {addr}"));
                }
                return Ok(handcash_net::fetcher::parse_bitails_unspent_json(&val));
            }
            Ok(resp) if resp.status().as_u16() == 429 => {
                let retry_after = parse_retry_after_secs(
                    resp.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()),
                );
                last_err = format!("Bitails rate-limited (HTTP 429) for {addr}. Please wait a moment and retry the scan.");
                if attempt < max_retries {
                    std::thread::sleep(woc_backoff_delay(attempt, base_backoff, retry_after));
                    continue;
                }
                return Err(last_err);
            }
            Ok(resp) => {
                return Err(format!("Bitails returned HTTP {} for {addr}", resp.status().as_u16()));
            }
            Err(e) => {
                return Err(format!("Bitails scan failed for {addr}: {e}"));
            }
        }
    }
    Err(last_err)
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
    // 2. Secondary: Bitails explorer (with HTTP 429 exponential backoff).
    let bitails_err = match fetch_unspent_bitails(
        client,
        &endpoints.bitails_base,
        addr,
        woc_max_retries,
        woc_base_backoff,
    ) {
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum SweepBroadcastError {
    MissingOrSpent(String),
    PermanentInvalid(String),
    ChainLimit(String),
    Retryable(String),
}

impl SweepBroadcastError {
    fn into_message(self) -> String {
        match self {
            Self::MissingOrSpent(msg)
            | Self::PermanentInvalid(msg)
            | Self::ChainLimit(msg)
            | Self::Retryable(msg) => msg,
        }
    }
}

fn sweep_retry_backoff_ms(attempt_count: u32) -> i64 {
    let mult = 1i64.checked_shl(attempt_count.min(6)).unwrap_or(64);
    SWEEP_RETRY_BASE_MS.saturating_mul(mult).min(SWEEP_RETRY_MAX_MS)
}

fn is_too_long_mempool_chain_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("too-long-mempool-chain")
        || low.contains("too many unconfirmed ancestors")
        || low.contains("ancestor limit")
        || low.contains("mempool chain")
}

fn is_permanent_invalid_broadcast_error(err: &str) -> bool {
    let low = err.trim().to_ascii_lowercase();
    if low.is_empty()
        || is_missing_or_spent_broadcast_error(&low)
        || is_too_long_mempool_chain_error(&low)
        || handcash_net::broadcast::is_transient_arcade_reason(&low)
    {
        return false;
    }
    if handcash_net::broadcast::is_definite_permanent_consensus_rejection(&low) {
        return true;
    }
    [
        "bad-txns-duplicate-inputs",
        "bad-txns-inputs-duplicate",
        "bad-txns-fee-outofrange",
        "64: dust",
        "tx-dust",
        "tx-size",
        "validation_failed",
    ]
    .iter()
    .any(|m| low.contains(m))
}

fn is_already_known_tx_body(body: &str) -> bool {
    let low = body.to_ascii_lowercase();
    low.contains("txn-already-known")
        || low.contains("txn-already-in-mempool")
        || low.contains("already in mempool")
        || low.contains("already known")
}

fn is_missing_or_spent_broadcast_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("missing inputs")
        || low.contains("missing-inputs")
        || low.contains("missingorspent")
        || low.contains("bad-txns-inputs-missingorspent")
        || low.contains("bad-txns-inputs-spent")
        || low.contains("utxo_spent")
        || low.contains("txn-mempool-conflict")
        || low.contains("already spent")
        || low.contains("already-spent")
        || low.contains("inputs spent")
        || low.contains("has no output")
        || low.contains("parent rejected")
}

fn is_script_or_signature_broadcast_error(err: &str) -> bool {
    let low = err.trim().to_ascii_lowercase();
    [
        "signature must be zero",
        "check(multi)sig",
        "checksig",
        "op_equalverify",
        "script failed",
        "mandatory-script-verify",
        "non-mandatory-script-verify",
        "invalid_script",
        "invalid_signature",
        "sig_verify_failed",
    ]
    .iter()
    .any(|m| low.contains(m))
}

fn normalize_outpoints(set: &BTreeSet<String>) -> BTreeSet<String> {
    set.iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn dedup_utxos(utxos: Vec<LegacyUtxo>) -> Vec<LegacyUtxo> {
    let mut seen = HashSet::with_capacity(utxos.len());
    let mut out = Vec::with_capacity(utxos.len());
    for u in utxos {
        if seen.insert(outpoint_key(&u)) {
            out.push(u);
        }
    }
    out
}

/// Deduplicate `utxos`, filter out any already in `swept_outpoints`, and optionally restrict
/// to `selected` (lowercase `txid_vout`). Returns `(kept, skipped_already_swept)`.
fn filter_unswept_dedup_utxos(
    utxos: &[LegacyUtxo],
    swept_outpoints: &BTreeSet<String>,
    selected: Option<&HashSet<String>>,
) -> (Vec<LegacyUtxo>, usize) {
    let mut seen = HashSet::with_capacity(utxos.len());
    let mut kept = Vec::with_capacity(utxos.len());
    let mut skipped_swept = 0usize;
    for u in utxos {
        let key = outpoint_key(u);
        if !seen.insert(key.clone()) {
            continue;
        }
        if let Some(sel) = selected {
            if !sel.contains(&key) {
                continue;
            }
        }
        if swept_outpoints.contains(&key) {
            skipped_swept += 1;
            continue;
        }
        kept.push(u.clone());
    }
    (kept, skipped_swept)
}

fn verify_p2pkh_key_matches_address(dk: &DerivedLegacyKey, address: &str) -> Result<Vec<u8>, String> {
    let pk = dk.privkey.public_key_compressed().map_err(|e| e.to_string())?;
    let locking_script = p2pkh_locking_script_from_pubkey(&pk);
    let h160 = hash160(&pk);
    let (_, expected_h160) = decode_p2pkh_address(address)
        .map_err(|e| format!("Invalid UTXO address {address}: {e}"))?;
    if h160 != expected_h160 {
        return Err(format!("Ownership check refused: signing key does not match {address}."));
    }
    Ok(locking_script)
}

/// Fetch and parse a raw on-chain transaction (Bitails `/download/tx/{txid}/hex`, then
/// rate-limited WhatsOnChain `/tx/{txid}/hex`), caching parsed transactions by `txid`
/// so multi-output origin txs are fetched once and large ordinal scripts are never truncated.
fn fetch_raw_tx_parsed_cached(
    client: &reqwest::blocking::Client,
    net: &str,
    txid: &str,
    woc_gate: &Mutex<Option<Instant>>,
    tx_cache: &mut std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
) -> Option<handcash_bitcoin::tx::Transaction> {
    let key = txid.trim().to_ascii_lowercase();
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if let Some(cached) = tx_cache.get(&key) {
        return Some(cached.clone());
    }
    let bitails_raw_url = if net == "main" {
        format!("https://api.bitails.io/download/tx/{key}/hex")
    } else {
        format!("https://test-api.bitails.io/download/tx/{key}/hex")
    };
    if let Ok(resp) = client.get(&bitails_raw_url).send() {
        if resp.status().is_success() {
            if let Ok(raw_hex) = resp.text() {
                if let Ok(raw_bytes) = decode_hex(raw_hex.trim()) {
                    if let Ok(tx) = handcash_bitcoin::tx::Transaction::from_bytes(&raw_bytes) {
                        tx_cache.insert(key, tx.clone());
                        return Some(tx);
                    }
                }
            }
        }
    }
    pace_woc_request(woc_gate, Duration::from_millis(350));
    let woc_raw_url = format!("https://api.whatsonchain.com/v1/bsv/{net}/tx/{key}/hex");
    if let Ok(resp) = client.get(&woc_raw_url).send() {
        if resp.status().is_success() {
            if let Ok(raw_hex) = resp.text() {
                if let Ok(raw_bytes) = decode_hex(raw_hex.trim()) {
                    if let Ok(tx) = handcash_bitcoin::tx::Transaction::from_bytes(&raw_bytes) {
                        tx_cache.insert(key, tx.clone());
                        return Some(tx);
                    }
                }
            }
        }
    }
    None
}

/// Fetch the exact, untruncated prevout locking script hex for an unspent output.
/// Prefers parsing raw on-chain transaction bytes (cached by `txid`) so large 1-sat
/// inscription envelopes are never truncated; falls back to JSON endpoints only when
/// raw download fails and refuses truncated WoC JSON scripts.
fn fetch_prevout_locking_script_hex_cached(
    client: &reqwest::blocking::Client,
    net: &str,
    txid: &str,
    vout: u32,
    woc_gate: &Mutex<Option<Instant>>,
    tx_cache: &mut std::collections::HashMap<String, handcash_bitcoin::tx::Transaction>,
) -> Option<String> {
    if let Some(tx) = fetch_raw_tx_parsed_cached(client, net, txid, woc_gate, tx_cache) {
        if let Some(out) = tx.outputs.get(vout as usize) {
            if !out.locking_script.is_empty() {
                return Some(encode_hex(&out.locking_script));
            }
        }
    }
    let bitails_url = if net == "main" {
        format!("https://api.bitails.io/tx/{txid}")
    } else {
        format!("https://test-api.bitails.io/tx/{txid}")
    };
    if let Ok(resp) = client.get(&bitails_url).send() {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<serde_json::Value>() {
                if let Some(outputs) = val.get("outputs").and_then(|v| v.as_array()) {
                    if let Some(out) = outputs.iter().find(|o| o.get("index").and_then(|v| v.as_u64()) == Some(vout as u64)) {
                        if let Some(hex) = out.get("script").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                            return Some(hex.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
    }
    pace_woc_request(woc_gate, Duration::from_millis(350));
    let woc_url = format!("https://api.whatsonchain.com/v1/bsv/{net}/tx/{txid}");
    if let Ok(resp) = client.get(&woc_url).send() {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<serde_json::Value>() {
                if let Some(vouts) = val.get("vout").and_then(|v| v.as_array()) {
                    if let Some(out) = vouts.iter().find(|o| o.get("n").and_then(|v| v.as_u64()) == Some(vout as u64)) {
                        let truncated = out
                            .get("scriptPubKey")
                            .and_then(|s| s.get("isTruncated"))
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if !truncated {
                            if let Some(hex) = out
                                .get("scriptPubKey")
                                .and_then(|s| s.get("hex"))
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                return Some(hex.to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// Advance past a leading `OP_FALSE OP_IF ... OP_ENDIF` 1-sat ordinal inscription envelope.
/// Returns the byte offset immediately after the matching `OP_ENDIF`, or `None` if malformed.
fn skip_leading_ord_envelope(script: &[u8]) -> Option<usize> {
    if script.len() < 3 || script[0] != 0x00 || script[1] != 0x63 {
        return None;
    }
    let mut i = 2usize;
    let mut depth = 1usize;
    while i < script.len() {
        let op = script[i];
        i += 1;
        match op {
            0x01..=0x4b => {
                let len = op as usize;
                if i.saturating_add(len) > script.len() {
                    return None;
                }
                i += len;
            }
            0x4c => {
                if i >= script.len() {
                    return None;
                }
                let len = script[i] as usize;
                i += 1;
                if i.saturating_add(len) > script.len() {
                    return None;
                }
                i += len;
            }
            0x4d => {
                if i + 2 > script.len() {
                    return None;
                }
                let len = u16::from_le_bytes([script[i], script[i + 1]]) as usize;
                i += 2;
                if i.saturating_add(len) > script.len() {
                    return None;
                }
                i += len;
            }
            0x4e => {
                if i + 4 > script.len() {
                    return None;
                }
                let len = u32::from_le_bytes([script[i], script[i + 1], script[i + 2], script[i + 3]]) as usize;
                i += 4;
                if i.saturating_add(len) > script.len() {
                    return None;
                }
                i += len;
            }
            0x63 | 0x64 => depth = depth.saturating_add(1),
            0x68 => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// True only when `full_script` is directly spendable by a plain `<sig> <pubkey>` P2PKH
/// `scriptSig`: exact P2PKH, P2PKH + ord envelope / OP_RETURN, or ord envelope + P2PKH.
/// Rejects OrdLock marketplace contracts, multisig, and arbitrary smart contracts.
fn is_spendable_p2pkh_or_ord_script(full_script: &[u8], bare_p2pkh: &[u8]) -> bool {
    if full_script == bare_p2pkh {
        return true;
    }
    let valid_trailing = |tail: &[u8]| -> bool {
        tail.is_empty()
            || tail.starts_with(&[0x6a])
            || tail.starts_with(&[0x00, 0x6a])
            || tail.starts_with(&[0x00, 0x63])
    };
    if let Some(tail) = full_script.strip_prefix(bare_p2pkh) {
        return valid_trailing(tail);
    }
    if let Some(after_env) = skip_leading_ord_envelope(full_script) {
        if let Some(tail) = full_script[after_env..].strip_prefix(bare_p2pkh) {
            return valid_trailing(tail);
        }
    }
    false
}

fn resolve_item_signing_locking_script_strict(dk: &DerivedLegacyKey, utxo: &LegacyUtxo) -> Result<Vec<u8>, String> {
    let bare_p2pkh = verify_p2pkh_key_matches_address(dk, &utxo.address)?;
    let Some(script_hex) = utxo.locking_script_hex.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(format!("Missing prevout locking script for {}:{}; refusing bare-P2PKH guess.", utxo.txid, utxo.vout));
    };
    let full_script = decode_hex(script_hex)
        .map_err(|e| format!("Invalid locking script hex for {}:{}: {e}", utxo.txid, utxo.vout))?;
    if !is_spendable_p2pkh_or_ord_script(&full_script, &bare_p2pkh) {
        return Err(format!("Non-P2PKH/contract locking script for {}:{} (not plain P2PKH or 1-sat ordinal).", utxo.txid, utxo.vout));
    }
    Ok(full_script)
}

/// Compact confirmed sweep records so `StoredLegacySource` stays small and never triggers
/// HTTP 413 on `account-meta` sync.
fn compact_legacy_checkpoint(cp: &mut ScanCheckpoint) {
    const MAX_CONFIRMED_HISTORY: usize = 25;
    for rec in &mut cp.signed_sweeps {
        if rec.broadcast_confirmed {
            rec.raw_tx_hex.clear();
            rec.input_outpoints.clear();
        }
    }
    let confirmed_count = cp.signed_sweeps.iter().filter(|r| r.broadcast_confirmed).count();
    if confirmed_count > MAX_CONFIRMED_HISTORY {
        let mut to_drop = confirmed_count - MAX_CONFIRMED_HISTORY;
        cp.signed_sweeps.retain(|r| {
            if r.broadcast_confirmed && to_drop > 0 {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
    }
}

/// Extract a specific rejected input index from node/broadcaster error messages (e.g. `input 14`, `vin 14`, `inputs[14]`).
fn parse_rejected_input_index(reason: &str) -> Option<usize> {
    let low = reason.to_ascii_lowercase();
    for pat in ["input ", "vin ", "vin:", "inputs[", "input["] {
        if let Some(pos) = low.find(pat) {
            let rest = &low[pos + pat.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                if let Ok(idx) = digits.parse::<usize>() {
                    return Some(idx);
                }
            }
        }
    }
    None
}

#[cfg(test)]
fn resolve_signing_locking_script(dk: &DerivedLegacyKey, utxo: &LegacyUtxo) -> Result<Vec<u8>, String> {
    let bare_p2pkh = verify_p2pkh_key_matches_address(dk, &utxo.address)?;
    if let Some(script_hex) = utxo.locking_script_hex.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let full_script = decode_hex(script_hex)
            .map_err(|e| format!("Invalid locking script hex for {}:{}: {e}", utxo.txid, utxo.vout))?;
        let contains_p2pkh = full_script
            .windows(bare_p2pkh.len())
            .any(|w| w == bare_p2pkh.as_slice());
        if !contains_p2pkh {
            return Err(format!("Ownership check refused: locking script for {}:{} does not pay {}.", utxo.txid, utxo.vout, utxo.address));
        }
        return Ok(full_script);
    }
    Ok(bare_p2pkh)
}

fn rollback_rejected_sweep(src: &mut StoredLegacySource, txid: &str, input_outpoints: &[String]) {
    src.checkpoint.signed_sweeps.retain(|r| r.txid != txid);
    let still_claimed: BTreeSet<String> = src
        .checkpoint
        .signed_sweeps
        .iter()
        .flat_map(|r| r.input_outpoints.iter().map(|s| s.trim().to_ascii_lowercase()))
        .collect();
    let remove_set: HashSet<String> = input_outpoints
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    src.checkpoint.swept_outpoints.retain(|op| {
        let norm = op.trim().to_ascii_lowercase();
        !(remove_set.contains(&norm) && !still_claimed.contains(&norm))
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutpointProbeStatus {
    Unspent,
    Spent,
    NotFound,
    Unknown,
}

fn outpoint_key(u: &LegacyUtxo) -> String {
    format!("{}_{}", u.txid.trim().to_ascii_lowercase(), u.vout)
}

/// Pack outpoints as concatenated 36-byte `[txid internal byte order][vout u32 LE]` records.
fn teranode_utxo_request_body(utxos: &[LegacyUtxo]) -> (Vec<u8>, Vec<String>) {
    let mut body = Vec::with_capacity(utxos.len() * 36);
    let mut keys = Vec::with_capacity(utxos.len());
    for u in utxos {
        let Ok(mut raw) = decode_hex(u.txid.trim()) else {
            continue;
        };
        if raw.len() != 32 {
            continue;
        }
        raw.reverse();
        body.extend_from_slice(&raw);
        body.extend_from_slice(&u.vout.to_le_bytes());
        keys.push(outpoint_key(u));
    }
    (body, keys)
}

/// Classify one entry from Teranode `POST /api/v1/utxos/json`.
/// `0` = unspent, `1` (with 64-hex `spendingData.txId`) = spent (mempool or confirmed),
/// `3` = not found (pruned spent or never seen). Anything else stays `Unknown`.
fn classify_teranode_utxo_entry(entry: &serde_json::Value) -> OutpointProbeStatus {
    let Some(obj) = entry.as_object() else {
        return OutpointProbeStatus::Unknown;
    };
    match obj.get("status").and_then(|v| v.as_u64()) {
        Some(TERANODE_UTXO_OK) => OutpointProbeStatus::Unspent,
        Some(TERANODE_UTXO_SPENT) => {
            let has_spender = obj
                .get("spendingData")
                .and_then(|v| v.as_object())
                .and_then(|s| s.get("txId"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| is_hex_len(s.trim(), 64));
            if has_spender {
                OutpointProbeStatus::Spent
            } else {
                OutpointProbeStatus::Unknown
            }
        }
        Some(TERANODE_UTXO_NOT_FOUND) => OutpointProbeStatus::NotFound,
        _ => OutpointProbeStatus::Unknown,
    }
}

/// Classify one entry from WhatsOnChain `POST /utxos/spent`.
/// No `spentIn` and no `error` = unspent; confirmed `spentIn` with 64-hex txid = spent;
/// `spentIn.status == "Unknown UTXO"` = not found. Transient errors stay `Unknown`.
fn classify_woc_bulk_spent_entry(entry: &serde_json::Value) -> OutpointProbeStatus {
    let Some(obj) = entry.as_object() else {
        return OutpointProbeStatus::Unknown;
    };
    if obj
        .get("error")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
    {
        return OutpointProbeStatus::Unknown;
    }
    let Some(spent_in) = obj.get("spentIn").filter(|v| !v.is_null()) else {
        return OutpointProbeStatus::Unspent;
    };
    let Some(spent_obj) = spent_in.as_object() else {
        return OutpointProbeStatus::Unknown;
    };
    let status = spent_obj
        .get("status")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .unwrap_or("");
    if status.eq_ignore_ascii_case("unknown utxo") {
        return OutpointProbeStatus::NotFound;
    }
    let has_nonzero_txid = spent_obj
        .get("txid")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .is_some_and(|s| is_hex_len(s, 64) && !s.bytes().all(|b| b == b'0'));
    if has_nonzero_txid {
        OutpointProbeStatus::Spent
    } else {
        OutpointProbeStatus::Unknown
    }
}

/// Combine Teranode + WoC answers for one outpoint:
/// - Either naming a spender wins (`Spent`).
/// - Otherwise either proving unspent keeps the coin (`Unspent`).
/// - Only dual-source `NotFound` marks a coin missing/unspendable.
/// - Any single-source missing or error stays `Unknown` (fail safe: keep).
fn combine_outpoint_status(
    teranode: OutpointProbeStatus,
    woc: OutpointProbeStatus,
) -> OutpointProbeStatus {
    use OutpointProbeStatus::*;
    match (teranode, woc) {
        (Spent, _) | (_, Spent) => Spent,
        (Unspent, _) | (_, Unspent) => Unspent,
        (NotFound, NotFound) => NotFound,
        _ => Unknown,
    }
}

fn probe_teranode_utxos_with_hosts_and_retry(
    client: &reqwest::blocking::Client,
    hosts: &[&str],
    utxos: &[LegacyUtxo],
    max_retries: u32,
    base_backoff: Duration,
) -> BTreeMap<String, OutpointProbeStatus> {
    let mut out = BTreeMap::new();
    if hosts.is_empty() || utxos.is_empty() {
        return out;
    }
    for chunk in utxos.chunks(TERANODE_UTXO_CHUNK) {
        let (body, keys) = teranode_utxo_request_body(chunk);
        if keys.is_empty() {
            continue;
        }
        let mut resolved = false;
        for attempt in 0..=max_retries {
            for host in hosts {
                let url = format!("{}/utxos/json", host.trim_end_matches('/'));
                let resp = match client
                    .post(&url)
                    .header(reqwest::header::ACCEPT, "application/json")
                    .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                    .body(body.clone())
                    .send()
                {
                    Ok(r) => r,
                    Err(_) => continue,
                };
                let status = resp.status();
                if status.as_u16() == 429 || status.is_server_error() {
                    if let Some(ra) = parse_retry_after_secs(
                        resp.headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|v| v.to_str().ok()),
                    ) {
                        if attempt < max_retries {
                            std::thread::sleep(ra);
                        }
                    }
                    continue;
                }
                if !status.is_success() {
                    continue;
                }
                let Ok(val) = resp.json::<serde_json::Value>() else {
                    continue;
                };
                let Some(rows) = val.as_array() else {
                    continue;
                };
                if rows.len() != keys.len() {
                    continue;
                }
                for (key, entry) in keys.iter().zip(rows.iter()) {
                    out.insert(key.clone(), classify_teranode_utxo_entry(entry));
                }
                resolved = true;
                break;
            }
            if resolved {
                break;
            }
            if attempt < max_retries {
                std::thread::sleep(woc_backoff_delay(attempt, base_backoff, None));
            }
        }
    }
    out
}

fn probe_teranode_utxos_with_hosts(
    client: &reqwest::blocking::Client,
    hosts: &[&str],
    utxos: &[LegacyUtxo],
) -> BTreeMap<String, OutpointProbeStatus> {
    probe_teranode_utxos_with_hosts_and_retry(
        client,
        hosts,
        utxos,
        TERANODE_MAX_RETRIES,
        TERANODE_RETRY_BASE_BACKOFF,
    )
}

fn probe_woc_spent_with_base(
    client: &reqwest::blocking::Client,
    woc_base: &str,
    utxos: &[LegacyUtxo],
    woc_gate: &Mutex<Option<Instant>>,
    min_spacing: Duration,
    max_retries: u32,
    base_backoff: Duration,
) -> BTreeMap<String, OutpointProbeStatus> {
    let mut out = BTreeMap::new();
    if utxos.is_empty() {
        return out;
    }
    let url = format!("{}/utxos/spent", woc_base.trim_end_matches('/'));
    for chunk in utxos.chunks(WOC_SPENT_CHUNK) {
        let payload: Vec<serde_json::Value> = chunk
            .iter()
            .map(|u| serde_json::json!({ "txid": u.txid, "vout": u.vout }))
            .collect();
        let body = serde_json::json!({ "utxos": payload });
        let mut rows: Option<Vec<serde_json::Value>> = None;
        for attempt in 0..=max_retries {
            pace_woc_request(woc_gate, min_spacing);
            match client.post(&url).json(&body).send() {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(val) = resp.json::<serde_json::Value>() {
                        rows = val.as_array().cloned();
                    }
                    break;
                }
                Ok(resp)
                    if (resp.status().as_u16() == 429 || resp.status().is_server_error())
                        && attempt < max_retries =>
                {
                    let retry_after = parse_retry_after_secs(
                        resp.headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|v| v.to_str().ok()),
                    );
                    std::thread::sleep(woc_backoff_delay(attempt, base_backoff, retry_after));
                }
                _ => break,
            }
        }
        let Some(rows) = rows else {
            continue;
        };
        for entry in &rows {
            let Some(utxo_obj) = entry.get("utxo").and_then(|v| v.as_object()) else {
                continue;
            };
            let Some(txid) = utxo_obj.get("txid").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(vout) = utxo_obj.get("vout").and_then(|v| v.as_u64()) else {
                continue;
            };
            let key = format!("{}_{vout}", txid.trim().to_ascii_lowercase());
            out.insert(key, classify_woc_bulk_spent_entry(entry));
        }
    }
    out
}

/// Probe outpoints against Teranode (mempool + confirmed) and WoC (confirmed + Unknown UTXO).
/// Returns `(stale_outpoints, unverified_count)` where `stale_outpoints` contains only
/// proven-spent outpoints and dual-source `NotFound` outpoints.
#[allow(clippy::too_many_arguments)]
fn stale_outpoints_with_endpoints(
    client: &reqwest::blocking::Client,
    teranode_hosts: &[&str],
    woc_base: &str,
    utxos: &[LegacyUtxo],
    woc_gate: &Mutex<Option<Instant>>,
    min_spacing: Duration,
    max_retries: u32,
    base_backoff: Duration,
    probe_woc_for_all: bool,
) -> (BTreeSet<String>, usize) {
    if utxos.is_empty() {
        return (BTreeSet::new(), 0);
    }
    let tera = probe_teranode_utxos_with_hosts(client, teranode_hosts, utxos);
    let woc_targets: Vec<LegacyUtxo> = if probe_woc_for_all {
        utxos
            .iter()
            .filter(|u| tera.get(&outpoint_key(u)).copied() != Some(OutpointProbeStatus::Spent))
            .cloned()
            .collect()
    } else if !tera.is_empty() {
        let need_woc: Vec<LegacyUtxo> = utxos
            .iter()
            .filter(|u| {
                matches!(
                    tera.get(&outpoint_key(u)).copied().unwrap_or(OutpointProbeStatus::Unknown),
                    OutpointProbeStatus::NotFound | OutpointProbeStatus::Unknown
                )
            })
            .cloned()
            .collect();
        if need_woc.len() <= WOC_ITEM_FALLBACK_CAP {
            need_woc
        } else {
            Vec::new()
        }
    } else if utxos.len() <= WOC_ITEM_FALLBACK_CAP {
        utxos.to_vec()
    } else {
        Vec::new()
    };
    let woc = probe_woc_spent_with_base(
        client,
        woc_base,
        &woc_targets,
        woc_gate,
        min_spacing,
        max_retries,
        base_backoff,
    );
    let mut stale = BTreeSet::new();
    let mut unverified = 0usize;
    for u in utxos {
        let key = outpoint_key(u);
        let t = tera.get(&key).copied().unwrap_or(OutpointProbeStatus::Unknown);
        let w = woc.get(&key).copied().unwrap_or(OutpointProbeStatus::Unknown);
        match combine_outpoint_status(t, w) {
            OutpointProbeStatus::Spent | OutpointProbeStatus::NotFound => {
                stale.insert(key);
            }
            OutpointProbeStatus::Unknown => {
                unverified += 1;
            }
            OutpointProbeStatus::Unspent => {}
        }
    }
    (stale, unverified)
}

fn stale_outpoints_with_client(
    client: &reqwest::blocking::Client,
    net: &str,
    utxos: &[LegacyUtxo],
    woc_gate: &Mutex<Option<Instant>>,
    probe_woc_for_all: bool,
) -> (BTreeSet<String>, usize) {
    if utxos.is_empty() {
        return (BTreeSet::new(), 0);
    }
    let teranode_hosts: &[&str] = if net == "main" {
        TERANODE_UTXO_HOSTS_MAIN
    } else {
        &[]
    };
    let woc_base = format!("https://api.whatsonchain.com/v1/bsv/{net}");
    stale_outpoints_with_endpoints(
        client,
        teranode_hosts,
        &woc_base,
        utxos,
        woc_gate,
        WOC_MIN_SPACING,
        WOC_MAX_RETRIES,
        WOC_RETRY_BASE_BACKOFF,
        probe_woc_for_all,
    )
}

fn stale_outpoints(net: &str, utxos: &[LegacyUtxo], probe_woc_for_all: bool) -> (BTreeSet<String>, usize) {
    if utxos.is_empty() {
        return (BTreeSet::new(), 0);
    }
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    else {
        return (BTreeSet::new(), utxos.len());
    };
    let woc_gate: Mutex<Option<Instant>> = Mutex::new(None);
    stale_outpoints_with_client(&client, net, utxos, &woc_gate, probe_woc_for_all)
}

#[cfg(test)]
fn confirmed_spent_outpoints_with_base(
    client: &reqwest::blocking::Client,
    woc_base: &str,
    utxos: &[LegacyUtxo],
    woc_gate: &Mutex<Option<Instant>>,
    min_spacing: Duration,
    max_retries: u32,
    base_backoff: Duration,
) -> BTreeSet<String> {
    probe_woc_spent_with_base(
        client,
        woc_base,
        utxos,
        woc_gate,
        min_spacing,
        max_retries,
        base_backoff,
    )
    .into_iter()
    .filter_map(|(k, st)| (st == OutpointProbeStatus::Spent).then_some(k))
    .collect()
}

#[allow(clippy::too_many_arguments)]
fn broadcast_raw_tx_with_endpoints_retry(
    client: &reqwest::blocking::Client,
    woc_base: &str,
    bitails_base: Option<&str>,
    raw_hex: &str,
    woc_gate: &Mutex<Option<Instant>>,
    min_spacing: Duration,
    max_retries: u32,
    base_backoff: Duration,
) -> Result<(), SweepBroadcastError> {
    let woc_url = format!("{}/tx/raw", woc_base.trim_end_matches('/'));
    let mut errors = Vec::new();
    let mut missing_or_spent = false;
    let mut permanent_invalid = false;
    let mut chain_limit = false;

    for attempt in 0..=max_retries {
        pace_woc_request(woc_gate, min_spacing);
        match client
            .post(&woc_url)
            .json(&serde_json::json!({ "txhex": raw_hex }))
            .send()
        {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let retry_after = parse_retry_after_secs(
                    resp.headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok()),
                );
                let body = resp.text().unwrap_or_default();
                if (200..300).contains(&status) || is_already_known_tx_body(&body) {
                    return Ok(());
                }
                if is_missing_or_spent_broadcast_error(&body) {
                    missing_or_spent = true;
                } else if is_too_long_mempool_chain_error(&body) {
                    chain_limit = true;
                } else if is_permanent_invalid_broadcast_error(&body) {
                    permanent_invalid = true;
                } else if status == 429 || status >= 500 {
                    if attempt < max_retries {
                        std::thread::sleep(woc_backoff_delay(attempt, base_backoff, retry_after));
                        continue;
                    }
                }
                let trimmed = body.trim();
                if trimmed.is_empty() {
                    errors.push(format!("Broadcast rejected (HTTP {status})"));
                } else {
                    errors.push(format!("Broadcast rejected (HTTP {status}): {trimmed}"));
                }
                break;
            }
            Err(e) => {
                if attempt < max_retries {
                    std::thread::sleep(woc_backoff_delay(attempt, base_backoff, None));
                    continue;
                }
                errors.push(format!("Sweep broadcast failed: {e}"));
                break;
            }
        }
    }

    if let Some(base) = bitails_base {
        let bitails_url = format!("{}/tx/broadcast", base.trim_end_matches('/'));
        for attempt in 0..=max_retries {
            match client
                .post(&bitails_url)
                .json(&serde_json::json!({ "raw": raw_hex }))
                .send()
            {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let retry_after = parse_retry_after_secs(
                        resp.headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|v| v.to_str().ok()),
                    );
                    let body = resp.text().unwrap_or_default();
                    if matches!(
                        handcash_net::broadcast::classify_bitails_post(status, &body),
                        Some(handcash_net::BroadcastVerdict::Accepted { .. })
                    ) {
                        return Ok(());
                    }
                    if is_missing_or_spent_broadcast_error(&body) {
                        missing_or_spent = true;
                    } else if is_too_long_mempool_chain_error(&body) {
                        chain_limit = true;
                    } else if is_permanent_invalid_broadcast_error(&body) {
                        permanent_invalid = true;
                    } else if status == 429 || status >= 500 {
                        if attempt < max_retries {
                            std::thread::sleep(woc_backoff_delay(attempt, base_backoff, retry_after));
                            continue;
                        }
                    }
                    let trimmed = body.trim();
                    if trimmed.is_empty() {
                        errors.push(format!("Bitails rejected (HTTP {status})"));
                    } else {
                        errors.push(format!("Bitails rejected (HTTP {status}): {trimmed}"));
                    }
                    break;
                }
                Err(e) => {
                    if attempt < max_retries {
                        std::thread::sleep(woc_backoff_delay(attempt, base_backoff, None));
                        continue;
                    }
                    errors.push(format!("Bitails broadcast failed: {e}"));
                    break;
                }
            }
        }
    }

    let msg = errors.join("; ");
    if missing_or_spent {
        Err(SweepBroadcastError::MissingOrSpent(msg))
    } else if chain_limit {
        Err(SweepBroadcastError::ChainLimit(msg))
    } else if permanent_invalid {
        Err(SweepBroadcastError::PermanentInvalid(msg))
    } else {
        Err(SweepBroadcastError::Retryable(msg))
    }
}

#[cfg(test)]
fn broadcast_raw_tx_with_endpoints(
    client: &reqwest::blocking::Client,
    woc_base: &str,
    bitails_base: Option<&str>,
    raw_hex: &str,
) -> Result<(), SweepBroadcastError> {
    let gate = Mutex::new(None);
    broadcast_raw_tx_with_endpoints_retry(
        client,
        woc_base,
        bitails_base,
        raw_hex,
        &gate,
        Duration::ZERO,
        0,
        Duration::ZERO,
    )
}

fn classify_arcade_rejection_error(status: u16, reason: &str) -> SweepBroadcastError {
    let msg = format!("Arcade V2 rejected (HTTP {status}): {reason}");
    if is_missing_or_spent_broadcast_error(reason) {
        SweepBroadcastError::MissingOrSpent(msg)
    } else if is_too_long_mempool_chain_error(reason) {
        SweepBroadcastError::ChainLimit(msg)
    } else if is_permanent_invalid_broadcast_error(reason) {
        SweepBroadcastError::PermanentInvalid(msg)
    } else {
        SweepBroadcastError::Retryable(msg)
    }
}

/// Poll Arcade V2 `GET /tx/{txid}` after an async `202 RECEIVED` POST so we never mark
/// a sweep batch `broadcast_confirmed` or chain the next batch onto a rejected change output.
fn confirm_arcade_v2_broadcast(
    client: &reqwest::blocking::Client,
    arcade_url: &str,
    txid: &str,
    post_status: u16,
    post_body: &str,
    stop_flag: Option<&AtomicBool>,
) -> Result<(), SweepBroadcastError> {
    if matches!(
        handcash_net::broadcast::classify_arcade_tx_query(post_body),
        handcash_net::ArcadeTxQueryStatus::SeenOnNetwork { .. }
    ) {
        return Ok(());
    }
    let query_url = format!("{}/{}", arcade_url.trim_end_matches('/'), txid.trim());
    let delays_ms = [150u64, 300, 600, 1_000];
    let mut last_status = String::from("RECEIVED");
    for delay in delays_ms {
        if sleep_with_stop(Duration::from_millis(delay), stop_flag) {
            return Err(SweepBroadcastError::Retryable(
                "Arcade V2 confirmation paused".into(),
            ));
        }
        let Ok(resp) = client.get(&query_url).send() else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let body = resp.text().unwrap_or_default();
        match handcash_net::broadcast::classify_arcade_tx_query(&body) {
            handcash_net::ArcadeTxQueryStatus::SeenOnNetwork { .. } => return Ok(()),
            handcash_net::ArcadeTxQueryStatus::Rejected { reason, .. } => {
                return Err(classify_arcade_rejection_error(post_status, &reason));
            }
            handcash_net::ArcadeTxQueryStatus::PendingRetry { status, reason } => {
                if is_missing_or_spent_broadcast_error(&reason) {
                    return Err(SweepBroadcastError::MissingOrSpent(format!(
                        "Arcade V2 rejected ({status}): {reason}"
                    )));
                }
                return Err(SweepBroadcastError::Retryable(format!(
                    "Arcade V2 pending retry ({status}): {reason}"
                )));
            }
            handcash_net::ArcadeTxQueryStatus::Sent { status } => {
                last_status = status;
            }
            handcash_net::ArcadeTxQueryStatus::Unknown => {}
        }
    }
    Err(SweepBroadcastError::Retryable(format!(
        "Arcade V2 did not confirm validation within 2s (last status: {last_status})"
    )))
}

/// Broadcast a sweep transaction: Arcade V2 (Extended Format) primary with async validation
/// confirmation, then Bitails, then WoC.
fn broadcast_sweep_tx_with_client(
    client: &reqwest::blocking::Client,
    net: &str,
    txid: &str,
    raw_hex: &str,
    ef_hex: Option<&str>,
    woc_gate: &Mutex<Option<Instant>>,
    stop_flag: Option<&AtomicBool>,
) -> Result<&'static str, SweepBroadcastError> {
    let mut arcade_err: Option<SweepBroadcastError> = None;
    if let Some(ef) = ef_hex.filter(|s| !s.is_empty()) {
        let arcade_url = if net == "main" {
            "https://arcade-v2-us-1.bsvblockchain.tech/tx"
        } else {
            "https://arcade-v2-testnet-us-1.bsvblockchain.tech/tx"
        };
        if let Ok(resp) = client
            .post(arcade_url)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({ "rawTx": ef }))
            .send()
        {
            let status = resp.status().as_u16();
            let body = resp.text().unwrap_or_default();
            match handcash_net::broadcast::classify_arcade_post(status, &body) {
                handcash_net::BroadcastVerdict::Accepted { .. } => {
                    match confirm_arcade_v2_broadcast(client, arcade_url, txid, status, &body, stop_flag) {
                        Ok(()) => return Ok("arcade-v2"),
                        Err(err) => arcade_err = Some(err),
                    }
                }
                handcash_net::BroadcastVerdict::ProvenRejected { reason, .. } => {
                    arcade_err = Some(classify_arcade_rejection_error(status, &reason));
                }
                handcash_net::BroadcastVerdict::Retryable { reason } => {
                    arcade_err = Some(if is_missing_or_spent_broadcast_error(&reason) {
                        SweepBroadcastError::MissingOrSpent(format!(
                            "Arcade V2 rejected (HTTP {status}): {reason}"
                        ))
                    } else {
                        SweepBroadcastError::Retryable(format!(
                            "Arcade V2 retryable (HTTP {status}): {reason}"
                        ))
                    });
                }
            }
        }
    }
    match broadcast_raw_tx_with_client(client, net, raw_hex, woc_gate) {
        Ok(()) => Ok("woc-or-bitails"),
        Err(fb_err) => {
            if let Some(ae) = arcade_err {
                let combined = format!("{}; {}", ae.clone().into_message(), fb_err.clone().into_message());
                Err(match (ae, fb_err) {
                    (SweepBroadcastError::MissingOrSpent(_), _) | (_, SweepBroadcastError::MissingOrSpent(_)) => {
                        SweepBroadcastError::MissingOrSpent(combined)
                    }
                    (SweepBroadcastError::ChainLimit(_), _) | (_, SweepBroadcastError::ChainLimit(_)) => {
                        SweepBroadcastError::ChainLimit(combined)
                    }
                    (SweepBroadcastError::PermanentInvalid(_), _) | (_, SweepBroadcastError::PermanentInvalid(_)) => {
                        SweepBroadcastError::PermanentInvalid(combined)
                    }
                    _ => SweepBroadcastError::Retryable(combined),
                })
            } else {
                Err(fb_err)
            }
        }
    }
}

fn broadcast_raw_tx_with_client(
    client: &reqwest::blocking::Client,
    net: &str,
    raw_hex: &str,
    woc_gate: &Mutex<Option<Instant>>,
) -> Result<(), SweepBroadcastError> {
    let woc_base = format!("https://api.whatsonchain.com/v1/bsv/{net}");
    let bitails_base = (net == "main").then_some("https://api.bitails.io");
    broadcast_raw_tx_with_endpoints_retry(
        client,
        &woc_base,
        bitails_base,
        raw_hex,
        woc_gate,
        WOC_MIN_SPACING,
        BROADCAST_MAX_RETRIES,
        WOC_RETRY_BASE_BACKOFF,
    )
}

fn broadcast_raw_tx_with_fallback(net: &str, raw_hex: &str) -> Result<(), SweepBroadcastError> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| SweepBroadcastError::Retryable(format!("HTTP client init failed: {e}")))?;
    let gate = Mutex::new(None);
    broadcast_raw_tx_with_client(&client, net, raw_hex, &gate)
}

#[derive(Default, Debug)]
struct PendingSweepRetryResult {
    recovered_txs: usize,
    recovered_items: usize,
    last_txid: Option<String>,
    recovered_change_outpoints: Vec<String>,
    still_pending_error: Option<String>,
}

fn extract_source_change_utxos(
    txid: &str,
    raw_bytes: &[u8],
    keys: &[DerivedLegacyKey],
    swept_outpoints: &BTreeSet<String>,
    existing_cash: &[LegacyUtxo],
) -> Vec<LegacyUtxo> {
    let Ok(tx) = Transaction::from_bytes(raw_bytes) else {
        return Vec::new();
    };
    let script_to_addr: HashMap<Vec<u8>, String> = keys
        .iter()
        .filter_map(|k| address_to_locking_script(&k.address).ok().map(|s| (s, k.address.clone())))
        .collect();
    if script_to_addr.is_empty() {
        return Vec::new();
    }
    let existing_keys: HashSet<String> = existing_cash.iter().map(outpoint_key).collect();
    let mut recovered = Vec::new();
    for (vout, out) in tx.outputs.iter().enumerate() {
        if out.satoshis <= 1 {
            continue;
        }
        let Some(addr) = script_to_addr.get(&out.locking_script) else {
            continue;
        };
        let utxo = LegacyUtxo {
            txid: txid.to_ascii_lowercase(),
            vout: vout as u32,
            satoshis: out.satoshis,
            address: addr.clone(),
            locking_script_hex: None,
        };
        let key = outpoint_key(&utxo);
        if !swept_outpoints.contains(&key) && !existing_keys.contains(&key) {
            recovered.push(utxo);
        }
    }
    recovered
}

fn retry_pending_signed_sweeps_with_client(
    services: &AppServices,
    scope: &AccountScope,
    src: &mut StoredLegacySource,
    client: &reqwest::blocking::Client,
    woc_gate: &Mutex<Option<Instant>>,
    ignore_backoff: bool,
) -> PendingSweepRetryResult {
    let net = if src.testnet { "test" } else { "main" };
    let mut result = PendingSweepRetryResult::default();
    let mut changed = false;
    let mut confirmed_ops: HashSet<String> = HashSet::new();
    let mut recovered_change: Vec<LegacyUtxo> = Vec::new();
    let mut rejected: Vec<(String, Vec<String>)> = Vec::new();
    let now = now_ms();
    for idx in 0..src.checkpoint.signed_sweeps.len() {
        let (raw_tx_hex, txid, attempt_count, last_attempt_ms) = {
            let rec = &src.checkpoint.signed_sweeps[idx];
            if rec.broadcast_confirmed || rec.raw_tx_hex.trim().is_empty() {
                continue;
            }
            (rec.raw_tx_hex.clone(), rec.txid.clone(), rec.attempt_count, rec.last_attempt_ms)
        };
        if !ignore_backoff && attempt_count > 0 && last_attempt_ms > 0 {
            let wait_ms = sweep_retry_backoff_ms(attempt_count.saturating_sub(1));
            if now < last_attempt_ms.saturating_add(wait_ms) {
                if result.still_pending_error.is_none() {
                    result.still_pending_error = src.checkpoint.signed_sweeps[idx]
                        .last_error
                        .clone()
                        .or_else(|| Some("pending sweep backoff active".into()));
                }
                continue;
            }
        }
        match broadcast_raw_tx_with_client(client, net, &raw_tx_hex, woc_gate) {
            Ok(()) => {
                let raw_bytes = decode_hex(&raw_tx_hex).ok();
                if let Some(bytes) = raw_bytes.as_deref() {
                    recovered_change.extend(extract_source_change_utxos(
                        &txid,
                        bytes,
                        &src.keys,
                        &src.checkpoint.swept_outpoints,
                        &src.cash_utxos,
                    ));
                }
                let rec = &mut src.checkpoint.signed_sweeps[idx];
                rec.broadcast_confirmed = true;
                rec.raw_tx_hex.clear();
                rec.last_error = None;
                let _ = sync_swept_tx_into_wallet(services, &rec.txid, raw_bytes.as_deref(), Some(&src.label));
                for op in &rec.input_outpoints {
                    confirmed_ops.insert(op.trim().to_ascii_lowercase());
                }
                src.last_sweep_txid = Some(txid.clone());
                result.last_txid = Some(txid);
                result.recovered_txs += 1;
                changed = true;
            }
            Err(SweepBroadcastError::MissingOrSpent(_))
            | Err(SweepBroadcastError::PermanentInvalid(_)) => {
                let ops = src.checkpoint.signed_sweeps[idx].input_outpoints.clone();
                rejected.push((txid, ops));
            }
            Err(SweepBroadcastError::ChainLimit(msg))
            | Err(SweepBroadcastError::Retryable(msg)) => {
                let rec = &mut src.checkpoint.signed_sweeps[idx];
                rec.attempt_count = rec.attempt_count.saturating_add(1);
                rec.last_attempt_ms = now_ms();
                rec.last_error = Some(msg.clone());
                if result.still_pending_error.is_none() {
                    result.still_pending_error = Some(msg);
                }
                changed = true;
            }
        }
    }
    if !confirmed_ops.is_empty() {
        result.recovered_items = src
            .item_utxos
            .iter()
            .filter(|u| confirmed_ops.contains(&outpoint_key(u)))
            .count();
        src.item_utxos.retain(|u| !confirmed_ops.contains(&outpoint_key(u)));
        src.cash_utxos.retain(|u| !confirmed_ops.contains(&outpoint_key(u)));
    }
    if !recovered_change.is_empty() {
        let mut existing_cash: HashSet<String> = src.cash_utxos.iter().map(outpoint_key).collect();
        for chg in recovered_change {
            let key = outpoint_key(&chg);
            if !confirmed_ops.contains(&key) && existing_cash.insert(key.clone()) {
                result.recovered_change_outpoints.push(key);
                src.cash_utxos.push(chg);
            }
        }
    }
    for (txid, ops) in rejected {
        rollback_rejected_sweep(src, &txid, &ops);
        changed = true;
    }
    if changed {
        src.checkpoint.updated_at_ms = now_ms();
        let _ = save_source_for_account(services, scope, src.clone());
    }
    result
}

/// Outpoints from `checkpoint.swept_outpoints` whose sweep transaction was confirmed broadcast.
/// Unconfirmed pending-retry sweeps are excluded so live scans never hide unswept items from the
/// user's count before they have actually landed on-chain and in the wallet.
fn confirmed_swept_outpoints(checkpoint: &ScanCheckpoint) -> BTreeSet<String> {
    let unconfirmed: BTreeSet<String> = checkpoint
        .signed_sweeps
        .iter()
        .filter(|r| !r.broadcast_confirmed)
        .flat_map(|r| r.input_outpoints.iter().map(|s| s.trim().to_ascii_lowercase()))
        .collect();
    checkpoint
        .swept_outpoints
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && !unconfirmed.contains(s))
        .collect()
}

/// Retry any signed sweeps persisted before an unexpected crash/restart (never-abort-signed),
/// and clear sweeps that the network permanently rejects for missing/spent inputs or invalidity.
pub fn retry_pending_signed_sweeps(services: &AppServices, scope: &AccountScope, src: &mut StoredLegacySource) -> usize {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    else {
        return 0;
    };
    let gate = Mutex::new(None);
    retry_pending_signed_sweeps_with_client(services, scope, src, &client, &gate, false).recovered_txs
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
    if let Ok(retry_client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    {
        let gate = Mutex::new(None);
        let _ = retry_pending_signed_sweeps_with_client(services, scope, &mut src, &retry_client, &gate, true);
    }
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
                        let mut cash = dedup_utxos(verified.cash_utxos);
                        let mut items = dedup_utxos(verified.item_utxos);
                        let (stale_cash, _) = stale_outpoints(net, &cash, true);
                        if !stale_cash.is_empty() {
                            cash.retain(|u| !stale_cash.contains(&outpoint_key(u)));
                        }
                        let (stale_items, _) = stale_outpoints(net, &items, false);
                        if !stale_items.is_empty() {
                            items.retain(|u| !stale_items.contains(&outpoint_key(u)));
                        }
                        let swept_norm = normalize_outpoints(&src.checkpoint.swept_outpoints);
                        src.checkpoint.swept_outpoints = swept_norm;
                        let confirmed_swept = confirmed_swept_outpoints(&src.checkpoint);
                        cash.retain(|u| !confirmed_swept.contains(&outpoint_key(u)));
                        items.retain(|u| !confirmed_swept.contains(&outpoint_key(u)));
                        src.cash_utxos = cash;
                        src.item_utxos = items;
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
    let mut cash = dedup_utxos(cash);
    let mut items = dedup_utxos(items);
    let (stale_cash, _) = stale_outpoints_with_client(&client, net, &cash, &woc_gate, true);
    if !stale_cash.is_empty() {
        cash.retain(|u| !stale_cash.contains(&outpoint_key(u)));
    }
    let (stale_items, _) = stale_outpoints_with_client(&client, net, &items, &woc_gate, false);
    if !stale_items.is_empty() {
        items.retain(|u| !stale_items.contains(&outpoint_key(u)));
    }
    src.checkpoint.swept_outpoints = normalize_outpoints(&src.checkpoint.swept_outpoints);
    let confirmed_swept = confirmed_swept_outpoints(&src.checkpoint);
    cash.retain(|u| !confirmed_swept.contains(&outpoint_key(u)));
    items.retain(|u| !confirmed_swept.contains(&outpoint_key(u)));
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
    let net = if src.testnet { "test" } else { "main" };
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client init failed: {e}"))?;
    let woc_gate: Mutex<Option<Instant>> = Mutex::new(None);
    let _ = retry_pending_signed_sweeps_with_client(services, scope, &mut src, &client, &woc_gate, true);
    src.checkpoint.swept_outpoints = normalize_outpoints(&src.checkpoint.swept_outpoints);
    let (eligible_cash, skipped_swept_cash) =
        filter_unswept_dedup_utxos(&src.cash_utxos, &src.checkpoint.swept_outpoints, None);
    src.cash_utxos = eligible_cash;
    if src.cash_utxos.is_empty() {
        if skipped_swept_cash > 0 {
            return Err("Coins were already swept or are awaiting confirmation. Rescan to refresh this wallet.".into());
        }
        return Err("No spendable coins found to sweep.".into());
    }
    let (stale, unverified) = stale_outpoints_with_client(&client, net, &src.cash_utxos, &woc_gate, true);
    if !stale.is_empty() {
        src.cash_utxos.retain(|u| !stale.contains(&outpoint_key(u)));
        src.checkpoint.updated_at_ms = now_ms();
        if src.cash_utxos.is_empty() {
            let _ = save_source_for_account(services, scope, src);
            return Err("Those coins were already spent or unavailable on-chain. Rescan to refresh this wallet.".into());
        }
        let _ = save_source_for_account(services, scope, src.clone());
    }
    let dest_script = address_to_locking_script(destination_address)
        .map_err(|e| format!("Invalid destination address: {e}"))?;
    let mut inputs = Vec::with_capacity(src.cash_utxos.len());
    let mut input_outpoints = Vec::with_capacity(src.cash_utxos.len());
    let mut total_in = 0u64;
    for utxo in &src.cash_utxos {
        let dk = src.keys.iter().find(|k| k.address == utxo.address)
            .ok_or_else(|| format!("Missing signing key for {}", utxo.address))?;
        let locking_script = verify_p2pkh_key_matches_address(dk, &utxo.address)?;
        total_in = total_in.saturating_add(utxo.satoshis);
        input_outpoints.push(outpoint_key(utxo));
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
        input_outpoints: input_outpoints.clone(), satoshis: send_sats, broadcast_confirmed: false, created_at_ms: now_ms(),
        attempt_count: 0, last_attempt_ms: now_ms(), last_error: None,
    });
    src.checkpoint.updated_at_ms = now_ms();
    save_source_for_account(services, scope, src.clone())?;

    match broadcast_raw_tx_with_client(&client, net, &raw_hex, &woc_gate) {
        Ok(()) => {}
        Err(SweepBroadcastError::MissingOrSpent(reason)) => {
            rollback_rejected_sweep(&mut src, &txid, &input_outpoints);
            src.checkpoint.updated_at_ms = now_ms();
            let _ = save_source_for_account(services, scope, src);
            let detail = if unverified > 0 {
                format!(
                    "{reason} — cleared the rejected sweep ({unverified} coin(s) could not be verified before signing; retry after explorers respond)."
                )
            } else {
                format!(
                    "{reason} — cleared the rejected sweep so you can Rescan and retry with unspent coins only."
                )
            };
            return Err(detail);
        }
        Err(SweepBroadcastError::PermanentInvalid(reason)) => {
            rollback_rejected_sweep(&mut src, &txid, &input_outpoints);
            src.checkpoint.updated_at_ms = now_ms();
            let _ = save_source_for_account(services, scope, src);
            return Err(format!("{reason} — cleared the invalid sweep so it will not retry."));
        }
        Err(err) => {
            let msg = err.into_message();
            if let Some(last) = src.checkpoint.signed_sweeps.iter_mut().rev().find(|r| r.txid == txid) {
                last.attempt_count = last.attempt_count.saturating_add(1);
                last.last_attempt_ms = now_ms();
                last.last_error = Some(msg.clone());
            }
            src.checkpoint.updated_at_ms = now_ms();
            let _ = save_source_for_account(services, scope, src);
            return Err(msg);
        }
    }

    if let Some(last) = src.checkpoint.signed_sweeps.iter_mut().rev().find(|r| r.txid == txid) {
        last.broadcast_confirmed = true;
        last.raw_tx_hex.clear();
        last.last_error = None;
    }
    src.cash_utxos.clear();
    src.last_sweep_txid = Some(txid.clone());
    src.checkpoint.updated_at_ms = now_ms();
    let source_label = src.label.clone();
    save_source_for_account(services, scope, src)?;
    let _ = sync_swept_tx_into_wallet(services, &txid, Some(&raw_bytes), Some(&source_label));
    Ok(txid)
}

/// Split `items` into safe sweep batches of at most `MAX_ITEMS_PER_SWEEP_TX` items.
fn plan_item_sweep_batches(items: &[LegacyUtxo], max_per_tx: usize) -> Vec<&[LegacyUtxo]> {
    let step = max_per_tx.max(1);
    items.chunks(step).collect()
}

/// Select just enough funding UTXOs (largest first) to cover `item_count` outputs + fee.
/// Returns indices into `cash_utxos` so callers avoid sweeping unneeded fee inputs.
fn select_funding_utxos(
    cash_utxos: &[LegacyUtxo],
    item_sats_in: u64,
    item_count: usize,
    outputs: &[TxOutput],
    sat_per_kb: u64,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..cash_utxos.len()).collect();
    order.sort_by(|&a, &b| cash_utxos[b].satoshis.cmp(&cash_utxos[a].satoshis));
    let item_sats_out = item_count as u64;
    let mut picked = Vec::new();
    let mut total_in = item_sats_in;
    for idx in order {
        let fee = estimate_p2pkh_fee(item_count + picked.len(), outputs, sat_per_kb);
        if total_in >= item_sats_out.saturating_add(fee) {
            break;
        }
        total_in = total_in.saturating_add(cash_utxos[idx].satoshis);
        picked.push(idx);
    }
    picked
}

const SWEEP_FEE_VARIANCE_MARGIN_SATS: u64 = 32;
const SWEEP_EXTRA_INPUT_FEE_EST_SATS: u64 = 16;

/// Estimate fee for one 1-sat item sweep batch including 1 funding input and 1 change output.
fn estimate_item_sweep_batch_fee(item_count: usize, dest_script: &[u8], sat_per_kb: u64) -> u64 {
    let outputs = vec![
        TxOutput {
            satoshis: 1,
            locking_script: dest_script.to_vec(),
        };
        item_count.saturating_add(1)
    ];
    estimate_p2pkh_fee(item_count.saturating_add(1), &outputs, sat_per_kb)
        .saturating_add(SWEEP_FEE_VARIANCE_MARGIN_SATS)
}

/// Estimate how many sats (if any) must be sent from the active main wallet to cover
/// network fees for sweeping the selected (or all unswept) 1-sat items from `src`.
/// Returns `0` when the legacy source already has enough BSV to pay its own fees.
pub fn estimate_main_wallet_fee_needed(
    src: &StoredLegacySource,
    selected_outpoints: Option<&[String]>,
    destination_address: &str,
) -> u64 {
    let Ok(dest_script) = address_to_locking_script(destination_address) else {
        return 0;
    };
    let selected_set: Option<HashSet<String>> = selected_outpoints.map(|sel| {
        sel.iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    });
    let swept = normalize_outpoints(&src.checkpoint.swept_outpoints);
    let (pending_items, _) = filter_unswept_dedup_utxos(&src.item_utxos, &swept, selected_set.as_ref());
    if pending_items.is_empty() {
        return 0;
    }
    let key_addrs: HashSet<&str> = src.keys.iter().map(|k| k.address.as_str()).collect();
    let (usable_cash, _) = filter_unswept_dedup_utxos(&src.cash_utxos, &swept, None);
    let usable_cash: Vec<LegacyUtxo> = usable_cash
        .into_iter()
        .filter(|u| key_addrs.contains(u.address.as_str()))
        .collect();
    let existing_cash_sats: u64 = usable_cash.iter().map(|u| u.satoshis).sum();
    let batches = plan_item_sweep_batches(&pending_items, MAX_ITEMS_PER_SWEEP_TX);
    let Some((first, rest)) = batches.split_first() else {
        return 0;
    };
    let remaining_lens: Vec<usize> = rest.iter().map(|b| b.len()).collect();
    let extra_in_fee = (usable_cash.len() as u64).saturating_mul(SWEEP_EXTRA_INPUT_FEE_EST_SATS);
    let current_needed = estimate_item_sweep_batch_fee(first.len(), &dest_script, DEFAULT_SAT_PER_KB)
        .saturating_add(extra_in_fee);
    let all_needed = remaining_lens.iter().fold(current_needed, |acc, &n| {
        acc.saturating_add(estimate_item_sweep_batch_fee(n, &dest_script, DEFAULT_SAT_PER_KB))
    });
    if existing_cash_sats >= all_needed {
        return 0;
    }
    let (preferred_top_up, _) = plan_main_wallet_fee_top_up(
        existing_cash_sats,
        usable_cash.len(),
        first.len(),
        &remaining_lens,
        &dest_script,
        DEFAULT_SAT_PER_KB,
    );
    preferred_top_up
}

/// Plan `(preferred_top_up, min_top_up)` satoshis to send from the main wallet when the
/// legacy source does not hold enough BSV to cover item sweep fees.
fn plan_main_wallet_fee_top_up(
    existing_cash_sats: u64,
    existing_cash_count: usize,
    current_batch_items: usize,
    remaining_batch_lens: &[usize],
    dest_script: &[u8],
    sat_per_kb: u64,
) -> (u64, u64) {
    let extra_in_fee = (existing_cash_count as u64).saturating_mul(SWEEP_EXTRA_INPUT_FEE_EST_SATS);
    let current_needed = estimate_item_sweep_batch_fee(current_batch_items, dest_script, sat_per_kb)
        .saturating_add(extra_in_fee);
    let all_needed = remaining_batch_lens.iter().fold(current_needed, |acc, &n| {
        acc.saturating_add(estimate_item_sweep_batch_fee(n, dest_script, sat_per_kb))
    });
    let min_top_up = current_needed
        .saturating_sub(existing_cash_sats)
        .max(DEFAULT_BSV_DUST_THRESHOLD_SATS);
    let preferred_top_up = all_needed
        .saturating_sub(existing_cash_sats)
        .max(min_top_up);
    (preferred_top_up, min_top_up)
}

fn extract_tx_output_for_script(
    tx: &Transaction,
    target_script: &[u8],
    expected_sats: u64,
) -> Option<u32> {
    tx.outputs
        .iter()
        .position(|o| o.locking_script == target_script && o.satoshis == expected_sats)
        .map(|i| i as u32)
}

/// Fund a legacy source's sweep fees from the active main wallet via a normal BRC-29-safe
/// `send_bsv_async` payment (keeps the main wallet's BEEF ancestry pure).
fn fund_legacy_source_from_main_wallet(
    services: &AppServices,
    scope: &AccountScope,
    net: &str,
    funding_addr: &str,
    preferred_amount: u64,
    min_amount: u64,
) -> Result<(LegacyUtxo, String), String> {
    let Some(summary) = services.current_session_summary() else {
        return Err("Unlock your wallet to pay sweep fees from your main balance.".into());
    };
    if AccountScope::from_summary(&summary) != *scope {
        return Err("Active account changed while funding sweep fees.".into());
    }
    let funding_script = address_to_locking_script(funding_addr)
        .map_err(|e| format!("Invalid legacy funding address: {e}"))?;
    let mut amount = preferred_amount;
    let txid = match services.engine.block_on(services.send_bsv_async(
        funding_addr,
        amount,
        "Legacy item sweep fee funding",
    )) {
        Ok(id) => id,
        Err(err) => {
            let is_short = err.to_ascii_lowercase().contains("insufficient");
            if preferred_amount > min_amount && is_short {
                amount = min_amount;
                services.engine.block_on(services.send_bsv_async(
                    funding_addr,
                    amount,
                    "Legacy item sweep fee funding",
                ))?
            } else {
                return Err(err);
            }
        }
    };
    let (kind, bytes) = services
        .engine
        .get_tx_source_bytes_for_account(&summary.account_id, &txid)
        .map_err(|e| format!("Could not load fee-funding tx {txid}: {e}"))?
        .ok_or_else(|| format!("Fee-funding tx {txid} missing from wallet store"))?;
    let tx = if kind == "beef" {
        Beef::from_bytes(&bytes)
            .map_err(|e| format!("Invalid fee-funding BEEF for {txid}: {e}"))?
            .find_tx(&txid)
            .cloned()
            .ok_or_else(|| format!("Fee-funding tx {txid} not found inside BEEF"))?
    } else {
        Transaction::from_bytes(&bytes)
            .map_err(|e| format!("Invalid fee-funding raw tx {txid}: {e}"))?
    };
    let vout = extract_tx_output_for_script(&tx, &funding_script, amount)
        .ok_or_else(|| format!("Fee-funding output for {funding_addr} not found in {txid}"))?;
    if let Ok(raw) = tx.to_bytes() {
        // Best-effort relay directly to WoC/Bitails so the sweep tx sees the parent right away.
        let _ = broadcast_raw_tx_with_fallback(net, &encode_hex(&raw));
    }
    Ok((
        LegacyUtxo {
            txid: txid.clone(),
            vout,
            satoshis: amount,
            address: funding_addr.to_string(),
            locking_script_hex: None,
        },
        txid,
    ))
}

/// Sweep 1-sat legacy item UTXOs from `src.item_utxos` into the active wallet's `1sat`
/// destination address in safe batches of at most `MAX_ITEMS_PER_SWEEP_TX` (100) per tx,
/// funded by `src.cash_utxos` (or automatically topped up from the active main wallet when
/// the legacy source lacks enough BSV) and checkpointed before each broadcast.
///
/// Intermediate change stays on the source's funding key whenever items remain so subsequent
/// batches can keep paying fees without draining the legacy source on batch 1.
pub fn sweep_source_items(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    selected_outpoints: Option<&[String]>,
    destination_address: &str,
) -> Result<String, String> {
    sweep_source_items_with_progress(
        services,
        scope,
        source_id,
        selected_outpoints,
        destination_address,
        None,
        false,
        |_| {},
    )
    .map(|outcome| outcome.last_txid)
}

/// Hardened batched item sweep with cooperative pause, live progress callbacks,
/// shared HTTP client/rate-limit gate, up-front dedup & swept-outpoint filtering,
/// per-batch Teranode-first staleness probing, and non-retryable rejection rollback.
pub fn sweep_source_items_with_progress<F>(
    services: &AppServices,
    scope: &AccountScope,
    source_id: &str,
    selected_outpoints: Option<&[String]>,
    destination_address: &str,
    stop_flag: Option<&AtomicBool>,
    allow_main_wallet_fee_funding: bool,
    mut on_progress: F,
) -> Result<SweepOutcome, String>
where
    F: FnMut(SweepProgress),
{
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
    compact_legacy_checkpoint(&mut src.checkpoint);
    let net = if src.testnet { "test" } else { "main" };
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client init failed: {e}"))?;
    let woc_gate: Mutex<Option<Instant>> = Mutex::new(None);

    // Settle any pending sweeps saved before an earlier crash/restart before planning
    // new batches so we never double-spend an already-signed in-flight batch.
    let has_pending = src
        .checkpoint
        .signed_sweeps
        .iter()
        .any(|r| !r.broadcast_confirmed && !r.raw_tx_hex.trim().is_empty());
    let pending_res = if has_pending {
        on_progress(SweepProgress {
            message: "Checking previous pending sweeps…".into(),
            percent: Some(0),
            swept_items: 0,
            total_items: 0,
            txs_sent: 0,
            batch: 0,
            total_batches: 0,
        });
        retry_pending_signed_sweeps_with_client(services, scope, &mut src, &client, &woc_gate, true)
    } else {
        PendingSweepRetryResult::default()
    };
    if let Some(pending_err) = pending_res.still_pending_error {
        return Err(format!(
            "Previous pending sweep batch still could not be broadcast ({pending_err}). Wait a moment and retry."
        ));
    }

    src.checkpoint.swept_outpoints = normalize_outpoints(&src.checkpoint.swept_outpoints);
    let selected_set: Option<HashSet<String>> = selected_outpoints.map(|sel| {
        sel.iter().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
    });
    let (pending_items, skipped_already_swept) = filter_unswept_dedup_utxos(
        &src.item_utxos,
        &src.checkpoint.swept_outpoints,
        selected_set.as_ref(),
    );
    if pending_items.is_empty() {
        if pending_res.recovered_txs > 0 {
            let remaining_items = src
                .item_utxos
                .iter()
                .filter(|u| !src.checkpoint.swept_outpoints.contains(&outpoint_key(u)))
                .count();
            let last_txid = pending_res.last_txid.unwrap_or_default();
            src.last_sweep_summary = Some(format!(
                "Swept {} 1-sat item(s) in {} tx(s); last: {last_txid}",
                pending_res.recovered_items,
                pending_res.recovered_txs
            ));
            src.checkpoint.updated_at_ms = now_ms();
            let _ = save_source_for_account_mode(services, scope, src, true);
            return Ok(SweepOutcome {
                last_txid,
                swept_items: pending_res.recovered_items,
                skipped_already_swept,
                skipped_stale: 0,
                skipped_unspendable: 0,
                txs_sent: pending_res.recovered_txs,
                remaining_items,
                paused: false,
                note: None,
            });
        }
        if skipped_already_swept > 0 {
            let confirmed_txids: Vec<String> = src
                .checkpoint
                .signed_sweeps
                .iter()
                .filter(|r| r.broadcast_confirmed)
                .map(|r| r.txid.clone())
                .collect();
            let mut synced_ok = 0usize;
            let mut sync_failed = 0usize;
            for txid in &confirmed_txids {
                if sync_swept_tx_into_wallet(services, txid, None, Some(&src.label)).is_ok() {
                    synced_ok += 1;
                } else {
                    sync_failed += 1;
                }
            }
            let sync_note = if sync_failed > 0 {
                format!("Synced {synced_ok}/{} confirmed sweep tx(s) into wallet ({sync_failed} failed — try Settings → Recover from transaction or Rescan).", confirmed_txids.len())
            } else {
                format!("Synced {synced_ok} confirmed sweep tx(s) into wallet; check Activity and Collectables or Rescan to refresh.")
            };
            return Err(format!(
                "All {skipped_already_swept} selected 1-sat item(s) are marked swept or awaiting confirmation in this importer's checkpoint. {sync_note}"
            ));
        }
        return Err("No 1-sat items selected or found to sweep.".into());
    }
    let dest_script = address_to_locking_script(destination_address)
        .map_err(|e| format!("Invalid destination address: {e}"))?;
    let key_map: HashMap<String, usize> = src
        .keys
        .iter()
        .enumerate()
        .map(|(idx, k)| (k.address.clone(), idx))
        .collect();
    // Filter and dedup cash UTXOs up front against swept_outpoints and available signing keys.
    let (usable_cash, _) = filter_unswept_dedup_utxos(
        &src.cash_utxos,
        &src.checkpoint.swept_outpoints,
        None,
    );
    src.cash_utxos = usable_cash
        .into_iter()
        .filter(|u| key_map.contains_key(&u.address))
        .collect();
    src.item_utxos = dedup_utxos(std::mem::take(&mut src.item_utxos));

    const DEFAULT_SWEEP_BATCH_SIZE: usize = 50;
    let mut adaptive_batch_cap = DEFAULT_SWEEP_BATCH_SIZE.min(MAX_ITEMS_PER_SWEEP_TX);
    let mut queue: VecDeque<Vec<LegacyUtxo>> =
        plan_item_sweep_batches(&pending_items, adaptive_batch_cap)
            .into_iter()
            .map(|b| b.to_vec())
            .collect();
    let total_items = pending_items.len().saturating_add(pending_res.recovered_items);
    let mut total_swept = pending_res.recovered_items;
    let mut txs_sent = pending_res.recovered_txs;
    let mut sync_failed = 0usize;
    let mut last_txid = pending_res.last_txid.unwrap_or_default();
    let mut skipped_stale = 0usize;
    let mut skipped_unspendable = 0usize;
    let mut stale_seen: BTreeSet<String> = BTreeSet::new();
    let mut unspendable_seen: BTreeSet<String> = BTreeSet::new();
    let mut main_wallet_funded_sats = 0u64;
    let mut fresh_funding_outpoints: BTreeSet<String> = pending_res.recovered_change_outpoints.iter().cloned().collect();
    let mut probed_fresh_cash: BTreeSet<String> = pending_res.recovered_change_outpoints.into_iter().collect();
    let mut paused = false;
    let mut pause_note: Option<String> = None;
    let mut batch_num = 0usize;
    let mut raw_tx_cache: std::collections::HashMap<String, handcash_bitcoin::tx::Transaction> =
        std::collections::HashMap::new();
    let mut refreshed_scripts: HashSet<String> = HashSet::new();

    while let Some(mut batch) = queue.pop_front() {
        if batch.len() > adaptive_batch_cap {
            let tail = batch.split_off(adaptive_batch_cap);
            queue.push_front(tail);
        }
        if stop_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
            paused = true;
            let remaining_after = src
                .item_utxos
                .iter()
                .filter(|u| !src.checkpoint.swept_outpoints.contains(&outpoint_key(u)))
                .count();
            src.last_sweep_summary = Some(format!(
                "Paused after sweeping {total_swept}/{total_items} 1-sat item(s) in {txs_sent} tx(s) ({remaining_after} remaining)"
            ));
            src.checkpoint.updated_at_ms = now_ms();
            let _ = save_source_for_account_mode(services, scope, src.clone(), true);
            break;
        }
        batch_num = batch_num.saturating_add(1);
        let total_batches = batch_num.saturating_add(queue.len());
        let pct = ((total_swept
            .saturating_add(skipped_stale)
            .saturating_add(skipped_unspendable))
            .saturating_mul(100)
            / total_items.max(1))
            .min(99) as u8;
        on_progress(SweepProgress {
            message: format!(
                "Batch {batch_num}/{total_batches} · checking {} item(s) ({total_swept}/{total_items} swept)…",
                batch.len()
            ),
            percent: Some(pct),
            swept_items: total_swept,
            total_items,
            txs_sent,
            batch: batch_num,
            total_batches,
        });
        let mut items: Vec<LegacyUtxo> = batch
            .iter()
            .filter(|u| {
                let k = outpoint_key(u);
                !src.checkpoint.swept_outpoints.contains(&k)
                    && !stale_seen.contains(&k)
                    && !unspendable_seen.contains(&k)
            })
            .cloned()
            .collect();
        if items.is_empty() {
            continue;
        }
        // Probe items via Teranode first (avoiding 300 redundant WoC calls on 6,000 items)
        // and only falling back to WoC for NotFound/Unknown entries or Teranode outages.
        let (stale_items, _) = stale_outpoints_with_client(&client, net, &items, &woc_gate, false);
        if !stale_items.is_empty() {
            src.item_utxos.retain(|u| !stale_items.contains(&outpoint_key(u)));
            items.retain(|u| !stale_items.contains(&outpoint_key(u)));
            for k in &stale_items {
                if stale_seen.insert(k.clone()) {
                    skipped_stale = skipped_stale.saturating_add(1);
                }
            }
            src.checkpoint.updated_at_ms = now_ms();
            let _ = save_source_for_account_mode(services, scope, src.clone(), false);
            if items.is_empty() {
                continue;
            }
        }

        let mut missing_retries = 0u32;
        let (txid, raw_bytes, input_outpoints, change, change_vout, funding_change_addr, remaining_after) = loop {
            let mut inputs = Vec::with_capacity(items.len() + 2);
            let mut input_outpoints = Vec::with_capacity(items.len() + 2);
            let mut outputs = Vec::with_capacity(items.len() + 1);
            let mut valid_items = Vec::with_capacity(items.len());
            let mut total_in = 0u64;
            for item in &items {
                if stop_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
                    paused = true;
                    break;
                }
                let Some(&key_idx) = key_map.get(&item.address) else {
                    if unspendable_seen.insert(outpoint_key(item)) {
                        skipped_unspendable = skipped_unspendable.saturating_add(1);
                    }
                    continue;
                };
                let dk = &src.keys[key_idx];
                let mut item_for_sign = item.clone();
                if item_for_sign
                    .locking_script_hex
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
                {
                    if let Some(fetched_hex) = fetch_prevout_locking_script_hex_cached(
                        &client,
                        net,
                        &item.txid,
                        item.vout,
                        &woc_gate,
                        &mut raw_tx_cache,
                    ) {
                        item_for_sign.locking_script_hex = Some(fetched_hex.clone());
                        if let Some(stored) = src
                            .item_utxos
                            .iter_mut()
                            .find(|u| u.txid == item.txid && u.vout == item.vout)
                        {
                            stored.locking_script_hex = Some(fetched_hex);
                        }
                    }
                }
                let locking_script = match resolve_item_signing_locking_script_strict(dk, &item_for_sign) {
                    Ok(s) => s,
                    Err(reason) => {
                        let op = outpoint_key(item);
                        if unspendable_seen.insert(op.clone()) {
                            skipped_unspendable = skipped_unspendable.saturating_add(1);
                            services.host_log.append(
                                "warn",
                                "legacy-import",
                                &format!("skipping unspendable item {op}: {reason}"),
                            );
                        }
                        continue;
                    }
                };
                total_in = total_in.saturating_add(item.satoshis);
                input_outpoints.push(outpoint_key(item));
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
                valid_items.push(item_for_sign);
            }
            if paused {
                let remaining_after = src
                    .item_utxos
                    .iter()
                    .filter(|u| !src.checkpoint.swept_outpoints.contains(&outpoint_key(u)))
                    .count();
                src.last_sweep_summary = Some(format!(
                    "Paused after sweeping {total_swept}/{total_items} 1-sat item(s) in {txs_sent} tx(s) ({remaining_after} remaining)"
                ));
                src.checkpoint.updated_at_ms = now_ms();
                let _ = save_source_for_account_mode(services, scope, src.clone(), true);
                items.clear();
                break (String::new(), Vec::new(), Vec::new(), 0, None, None, remaining_after);
            }
            items = valid_items;
            if items.is_empty() {
                break (String::new(), Vec::new(), Vec::new(), 0, None, None, 0);
            }
            // Pick just enough verified funding cash UTXOs to cover the fee.
            // If a newly selected cash UTXO has not yet been probed in this run, probe it first
            // (double-checked via Teranode + WoC) so we never sign with a stale fee input.
            // If the legacy source is short, automatically top up from the active main wallet.
            let item_sats = items.len() as u64;
            let base_inputs_len = inputs.len();
            let base_outpoints_len = input_outpoints.len();
            let base_total_in = total_in;
            let mut funding_change_addr: Option<String>;
            let mut funding_change_script: Option<Vec<u8>>;
            let mut tried_main_wallet_funding = false;
            loop {
                inputs.truncate(base_inputs_len);
                input_outpoints.truncate(base_outpoints_len);
                total_in = base_total_in;
                funding_change_addr = None;
                funding_change_script = None;
                let selected_funding = select_funding_utxos(
                    &src.cash_utxos,
                    total_in,
                    items.len(),
                    &outputs,
                    DEFAULT_SAT_PER_KB,
                );
                let unprobed_cash: Vec<LegacyUtxo> = selected_funding
                    .iter()
                    .map(|&idx| &src.cash_utxos[idx])
                    .filter(|u| {
                        let k = outpoint_key(u);
                        !fresh_funding_outpoints.contains(&k) && !probed_fresh_cash.contains(&k)
                    })
                    .cloned()
                    .collect();
                if !unprobed_cash.is_empty() {
                    let (stale_cash, _) = stale_outpoints_with_client(&client, net, &unprobed_cash, &woc_gate, true);
                    if !stale_cash.is_empty() {
                        src.cash_utxos.retain(|u| !stale_cash.contains(&outpoint_key(u)));
                        src.checkpoint.updated_at_ms = now_ms();
                        let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                    }
                    for u in &unprobed_cash {
                        let k = outpoint_key(u);
                        if !stale_cash.contains(&k) {
                            probed_fresh_cash.insert(k);
                        }
                    }
                    if !stale_cash.is_empty() {
                        continue;
                    }
                }
                for &idx in &selected_funding {
                    let utxo = &src.cash_utxos[idx];
                    let Some(&key_idx) = key_map.get(&utxo.address) else {
                        continue;
                    };
                    let dk = &src.keys[key_idx];
                    let locking_script = verify_p2pkh_key_matches_address(dk, &utxo.address)
                        .map_err(|e| format!("{e}{}", progress_suffix(total_swept, txs_sent)))?;
                    if funding_change_addr.is_none() {
                        funding_change_addr = Some(utxo.address.clone());
                        funding_change_script = Some(locking_script.clone());
                    }
                    total_in = total_in.saturating_add(utxo.satoshis);
                    input_outpoints.push(outpoint_key(utxo));
                    inputs.push(SigningInputSpec {
                        prev_txid: utxo.txid.clone(),
                        prev_vout: utxo.vout,
                        satoshis: utxo.satoshis,
                        locking_script,
                        privkey: dk.privkey.clone(),
                    });
                }
                let fee = estimate_p2pkh_fee(inputs.len(), &outputs, DEFAULT_SAT_PER_KB);
                if total_in >= item_sats.saturating_add(fee) {
                    break;
                }
                if tried_main_wallet_funding {
                    let _ = save_source_for_account_mode(services, scope, src.clone(), true);
                    return Err(format!(
                        "Legacy source needs at least {} sats to cover fee ({fee} sats) for {} item(s){}.",
                        item_sats.saturating_add(fee),
                        items.len(),
                        progress_suffix(total_swept, txs_sent)
                    ));
                }
                if !allow_main_wallet_fee_funding {
                    let _ = save_source_for_account_mode(services, scope, src.clone(), true);
                    return Err(format!(
                        "Legacy source needs at least {} sats to cover fee ({fee} sats) for {} item(s){}. Main-wallet fee funding requires explicit user permission.",
                        item_sats.saturating_add(fee),
                        items.len(),
                        progress_suffix(total_swept, txs_sent)
                    ));
                }
                tried_main_wallet_funding = true;
                let funding_addr = items[0].address.clone();
                let existing_cash_sats: u64 = src.cash_utxos.iter().map(|u| u.satoshis).sum();
                let remaining_lens: Vec<usize> = queue
                    .iter()
                    .map(|b| b.len())
                    .collect();
                let (preferred_top_up, min_top_up) = plan_main_wallet_fee_top_up(
                    existing_cash_sats,
                    src.cash_utxos.len(),
                    items.len(),
                    &remaining_lens,
                    &dest_script,
                    DEFAULT_SAT_PER_KB,
                );
                match fund_legacy_source_from_main_wallet(
                    services,
                    scope,
                    net,
                    &funding_addr,
                    preferred_top_up,
                    min_top_up,
                ) {
                    Ok((utxo, _top_up_txid)) => {
                        main_wallet_funded_sats = main_wallet_funded_sats.saturating_add(utxo.satoshis);
                        let fkey = outpoint_key(&utxo);
                        fresh_funding_outpoints.insert(fkey.clone());
                        probed_fresh_cash.insert(fkey);
                        src.cash_utxos.push(utxo);
                        src.checkpoint.updated_at_ms = now_ms();
                        save_source_for_account(services, scope, src.clone())?;
                        continue;
                    }
                    Err(fund_err) => {
                        let _ = save_source_for_account_mode(services, scope, src.clone(), true);
                        return Err(format!(
                            "Legacy source needs at least {} sats to cover fee ({fee} sats) for {} item(s){}. Could not fund fee from main wallet: {fund_err}",
                            item_sats.saturating_add(fee),
                            items.len(),
                            progress_suffix(total_swept, txs_sent)
                        ));
                    }
                }
            };
            let batch_set: HashSet<String> = items.iter().map(outpoint_key).collect();
            let remaining_after = src
                .item_utxos
                .iter()
                .filter(|u| {
                    let k = outpoint_key(u);
                    !batch_set.contains(&k) && !src.checkpoint.swept_outpoints.contains(&k)
                })
                .count();
            // Include the change output byte cost when computing change.
            let change_script = if remaining_after > 0 {
                funding_change_script.unwrap_or_else(|| dest_script.clone())
            } else {
                dest_script.clone()
            };
            let mut with_change = outputs.clone();
            with_change.push(TxOutput {
                satoshis: 0,
                locking_script: change_script.clone(),
            });
            let fee_with_change = estimate_p2pkh_fee(inputs.len(), &with_change, DEFAULT_SAT_PER_KB);
            let change = total_in.saturating_sub(item_sats.saturating_add(fee_with_change));
            let change_vout = if change >= 1 {
                let vout = outputs.len() as u32;
                outputs.push(TxOutput {
                    satoshis: change,
                    locking_script: change_script,
                });
                Some(vout)
            } else {
                None
            };
            let (tx, _, _) = build_and_sign_p2pkh_tx(&inputs, outputs, None, DEFAULT_SAT_PER_KB)
                .map_err(|e| {
                    let _ = save_source_for_account_mode(services, scope, src.clone(), true);
                    format!(
                        "Could not sign 1-sat item sweep tx: {e}{}",
                        progress_suffix(total_swept, txs_sent)
                    )
                })?;
            let raw_bytes = tx
                .to_bytes()
                .map_err(|e| format!("Could not serialize item sweep tx: {e}"))?;
            let raw_hex = encode_hex(&raw_bytes);
            let ef_prevouts: Vec<(u64, &[u8])> = inputs
                .iter()
                .map(|inp| (inp.satoshis, inp.locking_script.as_slice()))
                .collect();
            let ef_hex = tx.to_ef_bytes(&ef_prevouts).ok().map(|b| encode_hex(&b));
            let txid = tx
                .txid_hex()
                .map_err(|e| format!("Could not compute item sweep txid: {e}"))?;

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
                attempt_count: 0,
                last_attempt_ms: now_ms(),
                last_error: None,
            });
            src.checkpoint.updated_at_ms = now_ms();
            // Durable pre-broadcast checkpoint on disk (no cloud metadata sync storm per batch).
            save_source_for_account_mode(services, scope, src.clone(), false)?;

            on_progress(SweepProgress {
                message: format!(
                    "Batch {batch_num}/{total_batches} · broadcasting {} item(s) ({total_swept}/{total_items} swept)…",
                    items.len()
                ),
                percent: Some(pct),
                swept_items: total_swept,
                total_items,
                txs_sent,
                batch: batch_num,
                total_batches,
            });

            let mut retryable_retries = 0u8;
            let broadcast_res = loop {
                match broadcast_sweep_tx_with_client(&client, net, &txid, &raw_hex, ef_hex.as_deref(), &woc_gate, stop_flag) {
                    Err(SweepBroadcastError::Retryable(reason))
                        if retryable_retries < 2
                            && !stop_flag.is_some_and(|f| f.load(Ordering::Relaxed)) =>
                    {
                        retryable_retries = retryable_retries.saturating_add(1);
                        if let Some(last) = src.checkpoint.signed_sweeps.iter_mut().rev().find(|r| r.txid == txid) {
                            last.attempt_count = last.attempt_count.saturating_add(1);
                            last.last_attempt_ms = now_ms();
                            last.last_error = Some(reason.clone());
                        }
                        src.checkpoint.updated_at_ms = now_ms();
                        let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                        let wait_secs = 2u64.saturating_mul(u64::from(retryable_retries));
                        on_progress(SweepProgress {
                            message: format!(
                                "Batch {batch_num}/{total_batches} · broadcast timed out, retrying ({retryable_retries}/2) in {wait_secs}s…",
                            ),
                            percent: Some(pct),
                            swept_items: total_swept,
                            total_items,
                            txs_sent,
                            batch: batch_num,
                            total_batches,
                        });
                        if sleep_with_stop(Duration::from_secs(wait_secs), stop_flag) {
                            break Err(SweepBroadcastError::Retryable(reason));
                        }
                    }
                    other => break other,
                }
            };
            match broadcast_res {
                Ok(provider) => {
                    services.host_log.append(
                        "info",
                        "legacy-import",
                        &format!("batch {batch_num} ({} items) broadcast via {provider}: {}", items.len(), &txid[..txid.len().min(12)]),
                    );
                    break (txid, raw_bytes, input_outpoints, change, change_vout, funding_change_addr, remaining_after);
                }
                Err(SweepBroadcastError::MissingOrSpent(reason)) => {
                    services.host_log.append(
                        "warn",
                        "legacy-import",
                        &format!("batch {batch_num} ({} items) MissingOrSpent: {reason}", items.len()),
                    );
                    rollback_rejected_sweep(&mut src, &txid, &input_outpoints);
                    // If a chained unconfirmed change UTXO's parent was rejected, drop that dead
                    // unconfirmed change UTXO immediately so we switch to a confirmed fee UTXO.
                    if reason.to_ascii_lowercase().contains("parent rejected") {
                        let used_set: HashSet<String> = input_outpoints.iter().cloned().collect();
                        let dead_fresh: HashSet<String> = used_set
                            .iter()
                            .filter(|k| fresh_funding_outpoints.contains(*k))
                            .cloned()
                            .collect();
                        if !dead_fresh.is_empty() {
                            src.cash_utxos.retain(|u| !dead_fresh.contains(&outpoint_key(u)));
                            for k in &dead_fresh {
                                fresh_funding_outpoints.remove(k);
                                probed_fresh_cash.remove(k);
                            }
                            src.checkpoint.updated_at_ms = now_ms();
                            let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                            continue;
                        }
                    }
                    // Re-probe every input in this rejected batch against BOTH Teranode and WoC
                    // (including unconfirmed spends) so we can drop the bad input(s) and retry.
                    if missing_retries < 2 {
                        let input_set: HashSet<String> = input_outpoints.iter().cloned().collect();
                        let mut batch_utxos: Vec<LegacyUtxo> = items.clone();
                        for u in &src.cash_utxos {
                            if input_set.contains(&outpoint_key(u)) {
                                batch_utxos.push(u.clone());
                            }
                        }
                        let (stale_batch, _) = stale_outpoints_with_client(
                            &client,
                            net,
                            &batch_utxos,
                            &woc_gate,
                            true,
                        );
                        let (dropped_items, dropped_cash) = prune_stale_from_batch_utxos(
                            &mut src,
                            &mut items,
                            &stale_batch,
                            &mut stale_seen,
                            &mut fresh_funding_outpoints,
                            &mut probed_fresh_cash,
                        );
                        if dropped_items > 0 || dropped_cash > 0 {
                            skipped_stale = skipped_stale.saturating_add(dropped_items);
                            src.checkpoint.updated_at_ms = now_ms();
                            let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                            missing_retries = missing_retries.saturating_add(1);
                            if items.is_empty() {
                                break (String::new(), Vec::new(), Vec::new(), 0, None, None, remaining_after);
                            }
                            on_progress(SweepProgress {
                                message: format!(
                                    "Batch {batch_num}/{total_batches} · skipped {} spent/missing input(s), retrying {} item(s)…",
                                    dropped_items.saturating_add(dropped_cash),
                                    items.len()
                                ),
                                percent: Some(pct),
                                swept_items: total_swept,
                                total_items,
                                txs_sent,
                                batch: batch_num,
                                total_batches,
                            });
                            continue;
                        }
                    }
                    if let Some(bad_idx) = parse_rejected_input_index(&reason) {
                        if bad_idx < items.len() && items.len() > 1 {
                            let bad = items.remove(bad_idx);
                            let op = outpoint_key(&bad);
                            src.item_utxos.retain(|u| outpoint_key(u) != op);
                            if stale_seen.insert(op.clone()) {
                                skipped_stale = skipped_stale.saturating_add(1);
                            }
                            services.host_log.append(
                                "warn",
                                "legacy-import",
                                &format!("dropped rejected input #{bad_idx} ({op}), retrying {} item(s)", items.len()),
                            );
                            src.checkpoint.updated_at_ms = now_ms();
                            let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                            continue;
                        }
                    }
                    if items.len() > 1 {
                        let mid = items.len() / 2;
                        adaptive_batch_cap = mid.max(10).min(adaptive_batch_cap);
                        let right = items.split_off(mid);
                        let left = std::mem::take(&mut items);
                        let split_count = left.len().saturating_add(right.len());
                        queue.push_front(right);
                        queue.push_front(left);
                        src.checkpoint.updated_at_ms = now_ms();
                        let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                        on_progress(SweepProgress {
                            message: format!(
                                "Batch {batch_num} hit spent/missing input ({reason}) — splitting {split_count} item(s) to isolate and keep going…"
                            ),
                            percent: Some(pct),
                            swept_items: total_swept,
                            total_items,
                            txs_sent,
                            batch: batch_num,
                            total_batches: batch_num.saturating_add(queue.len()),
                        });
                        break (String::new(), Vec::new(), Vec::new(), 0, None, None, remaining_after);
                    }
                    // Single item left: if we used a cash UTXO and another cash UTXO exists, drop the used cash UTXO and retry once.
                    let input_set: HashSet<String> = input_outpoints.iter().cloned().collect();
                    if src.cash_utxos.len() > 1 && missing_retries < 3 {
                        let before = src.cash_utxos.len();
                        src.cash_utxos.retain(|u| !input_set.contains(&outpoint_key(u)));
                        if src.cash_utxos.len() < before && !src.cash_utxos.is_empty() {
                            missing_retries = missing_retries.saturating_add(1);
                            continue;
                        }
                    }
                    if let Some(bad) = items.pop() {
                        let op = outpoint_key(&bad);
                        if unspendable_seen.insert(op.clone()) {
                            skipped_unspendable = skipped_unspendable.saturating_add(1);
                        }
                        src.checkpoint.updated_at_ms = now_ms();
                        let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                        on_progress(SweepProgress {
                            message: format!(
                                "Skipped 1 unavailable item ({}); continuing…",
                                format_short_outpoints(&[op], 1)
                            ),
                            percent: Some(pct),
                            swept_items: total_swept,
                            total_items,
                            txs_sent,
                            batch: batch_num,
                            total_batches,
                        });
                    }
                    break (String::new(), Vec::new(), Vec::new(), 0, None, None, remaining_after);
                }
                Err(SweepBroadcastError::PermanentInvalid(reason)) => {
                    services.host_log.append(
                        "warn",
                        "legacy-import",
                        &format!("batch {batch_num} ({} items) PermanentInvalid: {reason}", items.len()),
                    );
                    rollback_rejected_sweep(&mut src, &txid, &input_outpoints);
                    // Legacy UTXO APIs often return a bare 25-byte P2PKH stub even for origin
                    // 1-sat inscription UTXOs whose real on-chain script includes the full `ord`
                    // envelope (causing BIP-143 CHECKSIG failure). Refresh real untruncated scripts
                    // from raw on-chain txs and retry the batch before splitting.
                    if is_script_or_signature_broadcast_error(&reason) {
                        let mut refreshed_count = 0usize;
                        for item in &mut items {
                            let op = outpoint_key(item);
                            let cur_hex = item.locking_script_hex.as_deref().map(str::trim).unwrap_or("");
                            if (cur_hex.is_empty() || cur_hex.len() == 50) && refreshed_scripts.insert(op.clone()) {
                                if let Some(real_hex) = fetch_prevout_locking_script_hex_cached(
                                    &client,
                                    net,
                                    &item.txid,
                                    item.vout,
                                    &woc_gate,
                                    &mut raw_tx_cache,
                                ) {
                                    if !real_hex.eq_ignore_ascii_case(cur_hex) {
                                        item.locking_script_hex = Some(real_hex.clone());
                                        if let Some(stored) = src
                                            .item_utxos
                                            .iter_mut()
                                            .find(|u| u.txid == item.txid && u.vout == item.vout)
                                        {
                                            stored.locking_script_hex = Some(real_hex);
                                        }
                                        refreshed_count = refreshed_count.saturating_add(1);
                                    }
                                }
                            }
                        }
                        if refreshed_count > 0 {
                            services.host_log.append(
                                "info",
                                "legacy-import",
                                &format!("refreshed {refreshed_count} full on-chain locking script(s) for batch {batch_num}; re-signing"),
                            );
                            src.checkpoint.updated_at_ms = now_ms();
                            let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                            on_progress(SweepProgress {
                                message: format!(
                                    "Batch {batch_num}/{total_batches} · refreshed {refreshed_count} full inscription script(s), re-signing…"
                                ),
                                percent: Some(pct),
                                swept_items: total_swept,
                                total_items,
                                txs_sent,
                                batch: batch_num,
                                total_batches,
                            });
                            continue;
                        }
                    }
                    if let Some(bad_idx) = parse_rejected_input_index(&reason) {
                        if bad_idx < items.len() && items.len() > 1 {
                            let bad = items.remove(bad_idx);
                            let op = outpoint_key(&bad);
                            if unspendable_seen.insert(op.clone()) {
                                skipped_unspendable = skipped_unspendable.saturating_add(1);
                            }
                            services.host_log.append(
                                "warn",
                                "legacy-import",
                                &format!("dropped invalid input #{bad_idx} ({op}), retrying {} item(s)", items.len()),
                            );
                            src.checkpoint.updated_at_ms = now_ms();
                            let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                            continue;
                        }
                    }
                    if items.len() > 1 {
                        let mid = items.len() / 2;
                        adaptive_batch_cap = mid.max(10).min(adaptive_batch_cap);
                        let right = items.split_off(mid);
                        let left = std::mem::take(&mut items);
                        let split_count = left.len().saturating_add(right.len());
                        queue.push_front(right);
                        queue.push_front(left);
                        src.checkpoint.updated_at_ms = now_ms();
                        let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                        on_progress(SweepProgress {
                            message: format!(
                                "Batch {batch_num} rejected by network ({reason}) — splitting {split_count} item(s) to isolate the bad one…"
                            ),
                            percent: Some(pct),
                            swept_items: total_swept,
                            total_items,
                            txs_sent,
                            batch: batch_num,
                            total_batches: batch_num.saturating_add(queue.len()),
                        });
                        break (String::new(), Vec::new(), Vec::new(), 0, None, None, remaining_after);
                    }
                    if let Some(bad) = items.pop() {
                        let op = outpoint_key(&bad);
                        if unspendable_seen.insert(op.clone()) {
                            skipped_unspendable = skipped_unspendable.saturating_add(1);
                        }
                        src.checkpoint.updated_at_ms = now_ms();
                        let _ = save_source_for_account_mode(services, scope, src.clone(), false);
                        on_progress(SweepProgress {
                            message: format!(
                                "Skipped 1 unspendable item ({}); continuing…",
                                format_short_outpoints(&[op], 1)
                            ),
                            percent: Some(pct),
                            swept_items: total_swept,
                            total_items,
                            txs_sent,
                            batch: batch_num,
                            total_batches,
                        });
                    }
                    break (String::new(), Vec::new(), Vec::new(), 0, None, None, remaining_after);
                }
                Err(SweepBroadcastError::ChainLimit(reason)) => {
                    services.host_log.append(
                        "warn",
                        "legacy-import",
                        &format!("batch {batch_num} ({} items) ChainLimit: {reason}", items.len()),
                    );
                    // Both broadcasters rejected due to mempool chain limit, so the tx is not in the mempool.
                    rollback_rejected_sweep(&mut src, &txid, &input_outpoints);
                    paused = true;
                    pause_note = Some(format!(
                        "Paused at mempool chain limit after {total_swept}/{total_items} item(s) — wait for a block to confirm, then resume",
                    ));
                    src.last_sweep_summary = pause_note.clone();
                    src.checkpoint.updated_at_ms = now_ms();
                    let _ = save_source_for_account_mode(services, scope, src.clone(), true);
                    items.clear();
                    break (String::new(), Vec::new(), Vec::new(), 0, None, None, remaining_after);
                }
                Err(SweepBroadcastError::Retryable(reason)) => {
                    if let Some(last) = src.checkpoint.signed_sweeps.iter_mut().rev().find(|r| r.txid == txid) {
                        last.attempt_count = last.attempt_count.saturating_add(1);
                        last.last_attempt_ms = now_ms();
                        last.last_error = Some(reason.clone());
                    }
                    src.last_sweep_summary = Some(format!(
                        "Paused after {total_swept}/{total_items} 1-sat item(s) in {txs_sent} tx(s) ({remaining_after} remaining; pending retry)"
                    ));
                    src.checkpoint.updated_at_ms = now_ms();
                    let _ = save_source_for_account_mode(services, scope, src, true);
                    return Err(format!(
                        "{reason}{}",
                        progress_suffix(total_swept, txs_sent)
                    ));
                }
            }
        };
        if paused {
            break;
        }
        if items.is_empty() {
            continue;
        }

        if let Some(last) = src.checkpoint.signed_sweeps.iter_mut().rev().find(|r| r.txid == txid) {
            last.broadcast_confirmed = true;
            last.last_error = None;
        }
        compact_legacy_checkpoint(&mut src.checkpoint);
        let swept_set: HashSet<String> = input_outpoints.into_iter().collect();
        src.item_utxos.retain(|u| !swept_set.contains(&outpoint_key(u)));
        src.cash_utxos.retain(|u| !swept_set.contains(&outpoint_key(u)));
        if remaining_after > 0 {
            if let (Some(vout), Some(addr)) = (change_vout, funding_change_addr) {
                let chg_utxo = LegacyUtxo {
                    txid: txid.clone(),
                    vout,
                    satoshis: change,
                    address: addr,
                    locking_script_hex: None,
                };
                let ckey = outpoint_key(&chg_utxo);
                fresh_funding_outpoints.insert(ckey.clone());
                probed_fresh_cash.insert(ckey);
                src.cash_utxos.push(chg_utxo);
            }
        }
        total_swept += items.len();
        txs_sent += 1;
        last_txid = txid.clone();
        src.last_sweep_txid = Some(txid.clone());
        if sync_swept_tx_into_wallet(services, &txid, Some(&raw_bytes), Some(&src.label)).is_err() {
            sync_failed += 1;
        }
        let stale_note = if skipped_stale > 0 {
            format!(", {skipped_stale} already spent")
        } else {
            String::new()
        };
        let already_note = if skipped_already_swept > 0 {
            format!(", {skipped_already_swept} skipped")
        } else {
            String::new()
        };
        let funded_note = if main_wallet_funded_sats > 0 {
            format!(", funded {main_wallet_funded_sats} sats from main wallet")
        } else {
            String::new()
        };
        let sync_note = if sync_failed > 0 {
            format!(", {sync_failed} wallet sync(s) failed — run Recover from tx")
        } else {
            String::new()
        };
        src.last_sweep_summary = Some(if remaining_after > 0 {
            format!("Swept {total_swept} 1-sat item(s) in {txs_sent} tx(s) ({remaining_after} remaining{stale_note}{already_note}{funded_note}{sync_note}); last: {txid}")
        } else {
            format!("Swept {total_swept} 1-sat item(s) in {txs_sent} tx(s){stale_note}{already_note}{funded_note}{sync_note}; last: {txid}")
        });
        src.checkpoint.updated_at_ms = now_ms();
        let is_last = queue.is_empty();
        let sync_now = is_last || txs_sent % SWEEP_METADATA_SYNC_EVERY_BATCHES == 0;
        save_source_for_account_mode(services, scope, src.clone(), sync_now)?;

        let done_pct = ((total_swept
            .saturating_add(skipped_stale)
            .saturating_add(skipped_unspendable))
            .saturating_mul(100)
            / total_items.max(1))
            .min(100) as u8;
        on_progress(SweepProgress {
            message: if skipped_unspendable > 0 {
                format!(
                    "Swept {total_swept}/{total_items} item(s) in {txs_sent} tx(s) ({skipped_unspendable} skipped)"
                )
            } else {
                format!(
                    "Swept {total_swept}/{total_items} item(s) in {txs_sent} tx(s)"
                )
            },
            percent: Some(done_pct),
            swept_items: total_swept,
            total_items,
            txs_sent,
            batch: batch_num,
            total_batches,
        });

        if !is_last && !SWEEP_INTER_BATCH_SPACING.is_zero() {
            if sleep_with_stop(SWEEP_INTER_BATCH_SPACING, stop_flag) {
                paused = true;
                break;
            }
        }
    }

    let remaining_items = src
        .item_utxos
        .iter()
        .filter(|u| !src.checkpoint.swept_outpoints.contains(&outpoint_key(u)))
        .count();
    if total_swept == 0 && !paused {
        let _ = save_source_for_account_mode(services, scope, src, true);
        if skipped_unspendable > 0 && skipped_stale == 0 {
            return Err(format!(
                "None of the selected 1-sat item(s) could be swept ({skipped_unspendable} had unsupported or unspendable scripts)."
            ));
        }
        return Err("Selected 1-sat item(s) were already spent or unavailable on-chain. Rescan to refresh this wallet.".into());
    }
    Ok(SweepOutcome {
        last_txid,
        swept_items: total_swept,
        skipped_already_swept,
        skipped_stale,
        skipped_unspendable,
        txs_sent,
        remaining_items,
        paused,
        note: pause_note,
    })
}

fn sleep_with_stop(duration: Duration, stop_flag: Option<&AtomicBool>) -> bool {
    let step = Duration::from_millis(150);
    let mut remaining = duration;
    while !remaining.is_zero() {
        if stop_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return true;
        }
        let chunk = remaining.min(step);
        std::thread::sleep(chunk);
        remaining = remaining.saturating_sub(chunk);
    }
    stop_flag.is_some_and(|f| f.load(Ordering::Relaxed))
}

/// Sync a confirmed legacy sweep tx into the wallet engine (funding outputs -> activity,
/// 1-sat outputs -> `1sat` basket, history backup dirty, UI patch bump).
/// When raw tx bytes are available, internalizes directly without external indexer round-trips.
fn sync_swept_tx_into_wallet(
    services: &AppServices,
    txid: &str,
    raw_bytes: Option<&[u8]>,
    source_label: Option<&str>,
) -> Result<(), String> {
    let txid = txid.trim();
    if txid.len() != 64 {
        return Err("invalid txid length".into());
    }
    if let Some(bytes) = raw_bytes.filter(|b| !b.is_empty()) {
        match services
            .engine
            .block_on(services.internalize_raw_sweep_tx_async(txid, bytes, source_label))
        {
            Ok(_) => return Ok(()),
            Err(e) => {
                services.host_log.append(
                    "warn",
                    "legacy-import",
                    &format!("internalize_raw_sweep_tx_async failed for {}: {e}", &txid[..txid.len().min(12)]),
                );
            }
        }
    }
    let res = services
        .engine
        .block_on(services.recover_from_tx_async(txid))
        .map(|_| ());
    if let Err(ref e) = res {
        services.host_log.append(
            "warn",
            "legacy-import",
            &format!("recover_from_tx_async failed for {}: {e}", &txid[..txid.len().min(12)]),
        );
    }
    res
}

fn progress_suffix(total_swept: usize, txs_sent: usize) -> String {
    if total_swept == 0 {
        String::new()
    } else {
        format!(" ({total_swept} item(s) already swept across {txs_sent} tx(s))")
    }
}

fn prune_stale_from_batch_utxos(
    src: &mut StoredLegacySource,
    items: &mut Vec<LegacyUtxo>,
    stale: &BTreeSet<String>,
    stale_seen: &mut BTreeSet<String>,
    fresh_funding_outpoints: &mut BTreeSet<String>,
    probed_fresh_cash: &mut BTreeSet<String>,
) -> (usize, usize) {
    if stale.is_empty() {
        return (0, 0);
    }
    let mut dropped_items = 0usize;
    items.retain(|u| {
        let k = outpoint_key(u);
        if stale.contains(&k) {
            if stale_seen.insert(k) {
                dropped_items = dropped_items.saturating_add(1);
            }
            false
        } else {
            true
        }
    });
    src.item_utxos.retain(|u| !stale.contains(&outpoint_key(u)));
    let cash_before = src.cash_utxos.len();
    src.cash_utxos.retain(|u| !stale.contains(&outpoint_key(u)));
    let dropped_cash = cash_before.saturating_sub(src.cash_utxos.len());
    for k in stale {
        fresh_funding_outpoints.remove(k);
        probed_fresh_cash.remove(k);
    }
    (dropped_items, dropped_cash)
}

fn format_short_outpoints(outpoints: &[String], limit: usize) -> String {
    let shown: Vec<String> = outpoints
        .iter()
        .take(limit)
        .map(|op| {
            if let Some((txid, vout)) = op.split_once('_') {
                let prefix = &txid[..txid.len().min(8)];
                format!("{prefix}…:{vout}")
            } else {
                op.clone()
            }
        })
        .collect();
    if outpoints.len() > limit {
        format!("{} +{} more", shown.join(", "), outpoints.len() - limit)
    } else {
        shown.join(", ")
    }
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

    #[test]
    fn sweep_broadcast_falls_back_handles_missing_inputs_and_filters_spent_utxos() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let txid = "c".repeat(64);
        let spender = "d".repeat(64);
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({
                "utxo": { "txid": txid, "vout": 0 },
                "spentIn": { "txid": spender, "status": "confirmed" }
            })),
            OutpointProbeStatus::Spent
        );
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({
                "utxo": { "txid": txid, "vout": 1 },
                "spentIn": null
            })),
            OutpointProbeStatus::Unspent
        );
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({
                "utxo": { "txid": txid, "vout": 2 },
                "spentIn": { "status": "Unknown UTXO" }
            })),
            OutpointProbeStatus::NotFound
        );
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({
                "utxo": { "txid": txid, "vout": 3 },
                "error": "timeout"
            })),
            OutpointProbeStatus::Unknown
        );

        // verify_handcash_utxo_set skips spent and zero-satoshi rows.
        let mut keyring = HandCashKeyring::from_extended_keys(SHARE_ONE, SHARE_TWO).unwrap();
        let sk0 = keyring.private_key_at("m/0/0").unwrap();
        let addr0 = sk0.p2pkh_address(false).unwrap();
        let (lock0, _) = p2pkh_lock_for_address(&addr0).unwrap();
        let rows = vec![
            HandCashUtxoRow { txid: txid.clone(), vout: 0, satoshis: 5000, script: lock0.clone(), address: addr0.clone(), path: "m/0/0".into(), utxo_type: "standard".into(), status: "spent".into(), height: Some(800_000) },
            HandCashUtxoRow { txid: txid.clone(), vout: 1, satoshis: 0, script: lock0.clone(), address: addr0.clone(), path: "m/0/0".into(), utxo_type: "standard".into(), status: "available".into(), height: Some(800_000) },
            HandCashUtxoRow { txid: txid.clone(), vout: 2, satoshis: 2500, script: lock0, address: addr0.clone(), path: "m/0/0".into(), utxo_type: "standard".into(), status: "available".into(), height: Some(800_000) },
        ];
        let verified = verify_handcash_utxo_set(&mut keyring, &rows, &BTreeMap::new(), false);
        assert_eq!(verified.cash_utxos.len(), 1);
        assert_eq!(verified.cash_utxos[0].vout, 2);

        // rollback_rejected_sweep preserves outpoints still referenced by another sweep record.
        let op_shared = format!("{txid}_0");
        let op_only_bad = format!("{txid}_1");
        let mut src = StoredLegacySource {
            id: "src-1".into(),
            kind: ImportSourceKind::Wif,
            label: "Test".into(),
            handle: None,
            testnet: false,
            created_at: 0,
            updated_at: 0,
            js_secret: None,
            keys: Vec::new(),
            handcash_shares: None,
            cash_utxos: Vec::new(),
            item_utxos: Vec::new(),
            cached_cash_sats: 0,
            cached_item_count: 0,
            has_scan: true,
            scan_complete: true,
            scan_error: None,
            last_sweep_txid: None,
            last_sweep_summary: None,
            checkpoint: ScanCheckpoint {
                swept_outpoints: [op_shared.clone(), op_only_bad.clone()].into_iter().collect(),
                signed_sweeps: vec![
                    SignedSweepRecord {
                        txid: "keep".into(),
                        raw_tx_hex: String::new(),
                        destination: addr0.clone(),
                        input_outpoints: vec![op_shared.clone()],
                        satoshis: 1000,
                        broadcast_confirmed: true,
                        created_at_ms: 0,
                        attempt_count: 0,
                        last_attempt_ms: 0,
                        last_error: None,
                    },
                    SignedSweepRecord {
                        txid: "bad".into(),
                        raw_tx_hex: String::new(),
                        destination: addr0.clone(),
                        input_outpoints: vec![op_shared.clone(), op_only_bad.clone()],
                        satoshis: 1000,
                        broadcast_confirmed: false,
                        created_at_ms: 0,
                        attempt_count: 0,
                        last_attempt_ms: 0,
                        last_error: None,
                    },
                ],
                ..Default::default()
            },
        };
        rollback_rejected_sweep(&mut src, "bad", &[op_shared.clone(), op_only_bad.clone()]);
        assert_eq!(src.checkpoint.signed_sweeps.len(), 1);
        assert!(src.checkpoint.swept_outpoints.contains(&op_shared));
        assert!(!src.checkpoint.swept_outpoints.contains(&op_only_bad));

        let start_server = |responses: Vec<(&'static str, String)>| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let listen_addr = listener.local_addr().unwrap();
            let handle = std::thread::spawn(move || {
                for (status, body) in responses {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            });
            (listen_addr, handle)
        };

        let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();

        // 1. WoC already-known counts as accepted without hitting Bitails.
        let (a1, t1) = start_server(vec![("400 Bad Request", "txn-already-in-mempool".into())]);
        let woc1 = format!("http://{a1}");
        assert!(broadcast_raw_tx_with_endpoints(&client, &woc1, None, "00").is_ok());
        t1.join().unwrap();

        // 2. WoC 503 falls back to Bitails 201 { txid }.
        let (a2, t2) = start_server(vec![
            ("503 Service Unavailable", "unavailable".into()),
            ("201 Created", serde_json::json!({ "txid": txid }).to_string()),
        ]);
        let base2 = format!("http://{a2}");
        assert!(broadcast_raw_tx_with_endpoints(&client, &base2, Some(&base2), "00").is_ok());
        t2.join().unwrap();

        // 3. WoC + Bitails missing-inputs classifies as MissingOrSpent.
        let (a3, t3) = start_server(vec![
            ("400 Bad Request", "Missing inputs".into()),
            ("201 Created", serde_json::json!({ "error": { "code": -25, "message": "missing-inputs" } }).to_string()),
        ]);
        let base3 = format!("http://{a3}");
        let err = broadcast_raw_tx_with_endpoints(&client, &base3, Some(&base3), "00").unwrap_err();
        assert!(matches!(err, SweepBroadcastError::MissingOrSpent(_)), "unexpected err: {err:?}");
        t3.join().unwrap();

        // 4. Bulk /utxos/spent helper drops only confirmed-spent entries.
        let (a4, t4) = start_server(vec![(
            "200 OK",
            serde_json::json!([
                { "utxo": { "txid": txid, "vout": 0 }, "spentIn": { "txid": spender, "status": "confirmed" } },
                { "utxo": { "txid": txid, "vout": 1 }, "spentIn": null },
                { "utxo": { "txid": txid, "vout": 2 }, "spentIn": { "status": "Unknown UTXO" } }
            ]).to_string(),
        )]);
        let gate = Mutex::new(None);
        let utxos = vec![
            LegacyUtxo { txid: txid.clone(), vout: 0, satoshis: 100, address: addr0.clone(), locking_script_hex: None },
            LegacyUtxo { txid: txid.clone(), vout: 1, satoshis: 200, address: addr0.clone(), locking_script_hex: None },
            LegacyUtxo { txid: txid.clone(), vout: 2, satoshis: 300, address: addr0.clone(), locking_script_hex: None },
        ];
        let spent = confirmed_spent_outpoints_with_base(
            &client,
            &format!("http://{a4}"),
            &utxos,
            &gate,
            Duration::ZERO,
            0,
            Duration::ZERO,
        );
        assert_eq!(spent.len(), 1);
        assert!(spent.contains(&format!("{txid}_0")));
        t4.join().unwrap();

        // 5. >20 outpoints chunk at WOC_SPENT_CHUNK (20) and retry HTTP 429.
        let many: Vec<LegacyUtxo> = (0..21u32)
            .map(|vout| LegacyUtxo {
                txid: txid.clone(),
                vout,
                satoshis: 100,
                address: addr0.clone(),
                locking_script_hex: None,
            })
            .collect();
        let chunk_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let chunk_addr = chunk_listener.local_addr().unwrap();
        let txid_s = txid.clone();
        let spender_s = spender.clone();
        let t5 = std::thread::spawn(move || {
            let mut counts = Vec::new();
            let responses = vec![
                ("429 Too Many Requests", String::new()),
                (
                    "200 OK",
                    serde_json::json!([{
                        "utxo": { "txid": txid_s, "vout": 0 },
                        "spentIn": { "txid": spender_s, "status": "confirmed" }
                    }]).to_string(),
                ),
                (
                    "200 OK",
                    serde_json::json!([{
                        "utxo": { "txid": txid_s, "vout": 20 },
                        "spentIn": { "txid": spender_s, "status": "confirmed" }
                    }]).to_string(),
                ),
            ];
            for (status, body) in responses {
                let (mut stream, _) = chunk_listener.accept().unwrap();
                let mut req = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut tmp).unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdr = String::from_utf8_lossy(&req[..pos]);
                            for line in hdr.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            header_end = Some(pos + 4);
                        }
                    }
                    if let Some(end) = header_end {
                        if req.len() >= end + content_len {
                            break;
                        }
                    }
                }
                if let Some(end) = header_end {
                    let parsed: serde_json::Value = serde_json::from_slice(&req[end..end + content_len]).unwrap();
                    let len = parsed["utxos"].as_array().unwrap().len();
                    assert!(len <= WOC_SPENT_CHUNK, "chunk exceeded WOC limit: {len}");
                    counts.push(len);
                }
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
            counts
        });
        let spent_many = confirmed_spent_outpoints_with_base(
            &client,
            &format!("http://{chunk_addr}"),
            &many,
            &gate,
            Duration::ZERO,
            1,
            Duration::ZERO,
        );
        let counts = t5.join().unwrap();
        assert_eq!(counts, vec![20, 20, 1]);
        assert!(spent_many.contains(&format!("{txid}_0")));
        assert!(spent_many.contains(&format!("{txid}_20")));

        // 6. Teranode binary request body uses reversed txid + LE vout.
        let sample = vec![LegacyUtxo {
            txid: txid.clone(),
            vout: 0x0403_0201,
            satoshis: 10,
            address: addr0.clone(),
            locking_script_hex: None,
        }];
        let (req_body, req_keys) = teranode_utxo_request_body(&sample);
        assert_eq!(req_body.len(), 36);
        let mut expected_txid = decode_hex(&txid).unwrap();
        expected_txid.reverse();
        assert_eq!(&req_body[..32], expected_txid.as_slice());
        assert_eq!(&req_body[32..36], &0x0403_0201u32.to_le_bytes());
        assert_eq!(req_keys, vec![format!("{txid}_{}", 0x0403_0201u32)]);

        // 7. Combination truth table.
        assert_eq!(combine_outpoint_status(OutpointProbeStatus::Spent, OutpointProbeStatus::Unspent), OutpointProbeStatus::Spent);
        assert_eq!(combine_outpoint_status(OutpointProbeStatus::Unspent, OutpointProbeStatus::Spent), OutpointProbeStatus::Spent);
        assert_eq!(combine_outpoint_status(OutpointProbeStatus::NotFound, OutpointProbeStatus::Unspent), OutpointProbeStatus::Unspent);
        assert_eq!(combine_outpoint_status(OutpointProbeStatus::NotFound, OutpointProbeStatus::NotFound), OutpointProbeStatus::NotFound);
        assert_eq!(combine_outpoint_status(OutpointProbeStatus::NotFound, OutpointProbeStatus::Unknown), OutpointProbeStatus::Unknown);

        // 8. Combined Teranode + WoC probe catches mempool spends, dual not-found, and WoC confirmed spends,
        // while keeping unspent and single-source missing entries.
        let combo = vec![
            LegacyUtxo { txid: txid.clone(), vout: 0, satoshis: 100, address: addr0.clone(), locking_script_hex: None },
            LegacyUtxo { txid: txid.clone(), vout: 1, satoshis: 100, address: addr0.clone(), locking_script_hex: None },
            LegacyUtxo { txid: txid.clone(), vout: 2, satoshis: 100, address: addr0.clone(), locking_script_hex: None },
            LegacyUtxo { txid: txid.clone(), vout: 3, satoshis: 100, address: addr0.clone(), locking_script_hex: None },
            LegacyUtxo { txid: txid.clone(), vout: 4, satoshis: 100, address: addr0.clone(), locking_script_hex: None },
        ];
        let (ta, th) = start_server(vec![(
            "200 OK",
            serde_json::json!([
                { "status": TERANODE_UTXO_SPENT, "spendingData": { "txId": spender } },
                { "status": TERANODE_UTXO_NOT_FOUND },
                { "status": TERANODE_UTXO_NOT_FOUND },
                { "status": TERANODE_UTXO_OK },
                { "status": TERANODE_UTXO_NOT_FOUND }
            ])
            .to_string(),
        )]);
        let (wa, wh) = start_server(vec![(
            "200 OK",
            serde_json::json!([
                { "utxo": { "txid": txid, "vout": 1 }, "spentIn": { "txid": txid, "vin": 1, "status": "Unknown UTXO" }, "error": "" },
                { "utxo": { "txid": txid, "vout": 2 }, "error": "" },
                { "utxo": { "txid": txid, "vout": 3 }, "spentIn": { "txid": spender, "status": "confirmed" }, "error": "" },
                { "utxo": { "txid": txid, "vout": 4 }, "error": "timeout" }
            ])
            .to_string(),
        )]);
        let tera_base = format!("http://{ta}");
        let (stale_combo, unverified_combo) = stale_outpoints_with_endpoints(
            &client,
            &[tera_base.as_str()],
            &format!("http://{wa}"),
            &combo,
            &gate,
            Duration::ZERO,
            0,
            Duration::ZERO,
            true,
        );
        th.join().unwrap();
        wh.join().unwrap();
        assert_eq!(stale_combo.len(), 3);
        assert!(stale_combo.contains(&format!("{txid}_0")));
        assert!(stale_combo.contains(&format!("{txid}_1")));
        assert!(stale_combo.contains(&format!("{txid}_3")));
        assert!(!stale_combo.contains(&format!("{txid}_2")));
        assert!(!stale_combo.contains(&format!("{txid}_4")));
        assert_eq!(unverified_combo, 1);

        // 9. Teranode 503 falls back cleanly to WoC.
        let (tbad, thbad) = start_server(vec![("503 Service Unavailable", "unavailable".into())]);
        let (wfb, whfb) = start_server(vec![(
            "200 OK",
            serde_json::json!([
                { "utxo": { "txid": txid, "vout": 0 }, "spentIn": { "txid": spender, "status": "confirmed" } },
                { "utxo": { "txid": txid, "vout": 1 }, "error": "" }
            ])
            .to_string(),
        )]);
        let tbad_base = format!("http://{tbad}");
        let (stale_fb, unverified_fb) = stale_outpoints_with_endpoints(
            &client,
            &[tbad_base.as_str()],
            &format!("http://{wfb}"),
            &combo[..2],
            &gate,
            Duration::ZERO,
            0,
            Duration::ZERO,
            true,
        );
        thbad.join().unwrap();
        whfb.join().unwrap();
        assert_eq!(stale_fb, [format!("{txid}_0")].into_iter().collect());
        assert_eq!(unverified_fb, 0);
    }

    #[test]
    fn six_thousand_items_batch_paginate_and_pick_minimal_funding() {
        let txid = "e".repeat(64);
        let addr = "1LkcACs528gaqBWgvcEUVnYGwQQUKpuePQ".to_string();
        let items: Vec<LegacyUtxo> = (0..6_000u32)
            .map(|vout| LegacyUtxo {
                txid: txid.clone(),
                vout,
                satoshis: 1,
                address: addr.clone(),
                locking_script_hex: None,
            })
            .collect();
        let batches = plan_item_sweep_batches(&items, MAX_ITEMS_PER_SWEEP_TX);
        assert_eq!(batches.len(), 60);
        assert!(batches.iter().all(|b| b.len() <= MAX_ITEMS_PER_SWEEP_TX));
        assert_eq!(batches.iter().map(|b| b.len()).sum::<usize>(), 6_000);

        let src = StoredLegacySource {
            id: "src-6k".into(),
            kind: ImportSourceKind::Wif,
            label: "Big".into(),
            handle: None,
            testnet: false,
            created_at: 0,
            updated_at: 0,
            js_secret: None,
            keys: Vec::new(),
            handcash_shares: None,
            cash_utxos: Vec::new(),
            item_utxos: items,
            cached_cash_sats: 0,
            cached_item_count: 6_000,
            has_scan: true,
            scan_complete: true,
            scan_error: None,
            last_sweep_txid: None,
            last_sweep_summary: None,
            checkpoint: ScanCheckpoint::default(),
        };
        let (page0, total) = src.browser_items_page("", 0, 60);
        assert_eq!(total, 6_000);
        assert_eq!(page0.len(), 60);
        let (page99, total99) = src.browser_items_page("", 99 * 60, 60);
        assert_eq!(total99, 6_000);
        assert_eq!(page99.len(), 60);
        assert!(page99[59].outpoint.ends_with("_5999"));
        let (filtered, ftotal) = src.browser_items_page("_5999", 0, 60);
        assert_eq!(ftotal, 1);
        assert_eq!(filtered.len(), 1);

        let cash = vec![
            LegacyUtxo { txid: txid.clone(), vout: 0, satoshis: 500, address: addr.clone(), locking_script_hex: None },
            LegacyUtxo { txid: txid.clone(), vout: 1, satoshis: 50_000, address: addr.clone(), locking_script_hex: None },
            LegacyUtxo { txid: txid.clone(), vout: 2, satoshis: 1_000, address: addr, locking_script_hex: None },
        ];
        let out_script = address_to_locking_script("1LkcACs528gaqBWgvcEUVnYGwQQUKpuePQ").unwrap();
        let outputs = vec![TxOutput { satoshis: 1, locking_script: out_script.clone() }; 100];
        let picked = select_funding_utxos(&cash, 100, 100, &outputs, DEFAULT_SAT_PER_KB);
        assert_eq!(picked, vec![1]);

        // Zero-balance legacy sweep fee planning covers all batches or single-batch minimum,
        // respecting dust floor for tiny batches and subtracting existing legacy cash.
        let (pref_single, min_single) =
            plan_main_wallet_fee_top_up(0, 0, 51, &[], &out_script, DEFAULT_SAT_PER_KB);
        assert_eq!(pref_single, min_single);
        assert!(min_single >= 930);
        let (pref_multi, min_multi) =
            plan_main_wallet_fee_top_up(0, 0, 100, &[100, 37], &out_script, DEFAULT_SAT_PER_KB);
        assert!(pref_multi > min_multi * 2);
        let (pref_partial, min_partial) =
            plan_main_wallet_fee_top_up(500, 1, 51, &[], &out_script, DEFAULT_SAT_PER_KB);
        assert_eq!(pref_partial, min_partial);
        assert!(min_partial < min_single);
        assert!(min_partial >= DEFAULT_BSV_DUST_THRESHOLD_SATS);
        let (pref_tiny, min_tiny) =
            plan_main_wallet_fee_top_up(0, 0, 1, &[], &out_script, DEFAULT_SAT_PER_KB);
        assert_eq!(pref_tiny, DEFAULT_BSV_DUST_THRESHOLD_SATS);
        assert_eq!(min_tiny, DEFAULT_BSV_DUST_THRESHOLD_SATS);
    }

    #[test]
    fn imported_handcash_profile_fetches_resizes_and_preserves_existing() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        // 1. Name sanitization (trims, rejects emails, truncates on UTF-8 boundary).
        assert_eq!(sanitize_profile_name("  Alice Legacy  ").as_deref(), Some("Alice Legacy"));
        assert_eq!(sanitize_profile_name(""), None);
        assert_eq!(sanitize_profile_name("alice@example.com"), None);
        let long = "é".repeat(40); // 80 UTF-8 bytes
        let trunc = sanitize_profile_name(&long).unwrap();
        assert!(trunc.len() <= 64 && trunc.is_char_boundary(trunc.len()));

        // 2. Raster MIME check rejects scriptable/HTML payloads.
        let tiny_png: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        assert_eq!(detect_raster_avatar_mime(&tiny_png), Some("image/png"));
        assert_eq!(detect_raster_avatar_mime(b"<svg xmlns='http://www.w3.org/2000/svg'></svg>"), None);
        assert_eq!(detect_raster_avatar_mime(b"<html><body>hi</body></html>"), None);
        let tiny_data_url = encode_avatar_data_url(&tiny_png, PROFILE_IMAGE_MAX_BYTES).unwrap();
        assert!(tiny_data_url.starts_with("data:image/png;base64,"));
        assert!(is_valid_avatar_data_url(&tiny_data_url, PROFILE_IMAGE_MAX_BYTES));
        assert!(!is_valid_avatar_data_url("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=", PROFILE_IMAGE_MAX_BYTES));
        assert!(fetch_profile_avatar_data_url("http://evil.example.com/a.png", PROFILE_IMAGE_MAX_BYTES).is_none());

        // 3. Oversized noisy PNG is resized/compressed down to <= PROFILE_IMAGE_MAX_BYTES.
        #[cfg(any(feature = "aeon", feature = "desktop"))]
        {
            let mut img = image::RgbImage::new(320, 320);
            for (x, y, px) in img.enumerate_pixels_mut() {
                let r = ((x.wrapping_mul(37) ^ y.wrapping_mul(91)) & 0xff) as u8;
                let g = ((x.wrapping_mul(73).wrapping_add(y.wrapping_mul(17))) & 0xff) as u8;
                let b = ((x.wrapping_add(y).wrapping_mul(53)) & 0xff) as u8;
                *px = image::Rgb([r, g, b]);
            }
            let mut big_png = Vec::new();
            image::DynamicImage::ImageRgb8(img)
                .write_to(&mut std::io::Cursor::new(&mut big_png), image::ImageFormat::Png)
                .unwrap();
            assert!(big_png.len() > PROFILE_IMAGE_MAX_BYTES);
            let shrunk = encode_avatar_data_url(&big_png, PROFILE_IMAGE_MAX_BYTES).expect("resized avatar");
            assert!(is_valid_avatar_data_url(&shrunk, PROFILE_IMAGE_MAX_BYTES));
        }

        // 3b. bsvalias capability template rejects scheme downgrade, missing {alias}, and unknown placeholders.
        let https_origin = reqwest::Url::parse("https://cloud.handcash.io").unwrap();
        assert!(expand_bsvalias_template(
            "http://127.0.0.1:8080/profile/{alias}@{domain.tld}",
            "alice",
            HANDCASH_BSVALIAS_DOMAIN,
            &https_origin,
        ).is_err());
        assert!(expand_bsvalias_template(
            "https://cloud.handcash.io/profile/static",
            "alice",
            HANDCASH_BSVALIAS_DOMAIN,
            &https_origin,
        ).is_err());
        assert!(expand_bsvalias_template(
            "https://cloud.handcash.io/profile/{alias}/{other}",
            "alice",
            HANDCASH_BSVALIAS_DOMAIN,
            &https_origin,
        ).is_err());
        assert_eq!(
            expand_bsvalias_template(
                "https://cloud.handcash.io/moved/{alias}@{domain.tld}",
                "alice",
                HANDCASH_BSVALIAS_DOMAIN,
                &https_origin,
            ).unwrap(),
            "https://cloud.handcash.io/moved/alice@handcash.io"
        );

        // 4. End-to-end probe_source_handcash_handle_with_bases discovering f12f968c92d6 via /.well-known/bsvalias.
        let mut keyring = HandCashKeyring::from_extended_keys(SHARE_ONE, SHARE_TWO).unwrap();
        let target_pub = keyring.private_key_at("m/2/0").unwrap().public_key_hex().unwrap().to_ascii_lowercase();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let png_srv = tiny_png.clone();
        let base_srv = base_url.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("");
                let resp = if path.starts_with("/api/bsvalias/id/alice@handcash.io") {
                    let body = serde_json::json!({ "pubkey": target_pub }).to_string();
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                } else if path == "/.well-known/bsvalias" {
                    let body = serde_json::json!({
                        "bsvalias": "1.0",
                        "capabilities": {
                            BSVALIAS_PUBLIC_PROFILE_CAPABILITY: format!("{base_srv}/moved/public-profile/{{alias}}@{{domain.tld}}"),
                        },
                    }).to_string();
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                } else if path.starts_with("/moved/public-profile/alice@handcash.io") {
                    let body = serde_json::json!({
                        "name": "Alice Legacy",
                        "avatar": format!("{base_srv}/avatar/redirect"),
                    }).to_string();
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                } else if path == "/avatar/redirect" {
                    format!("HTTP/1.1 302 Found\r\nLocation: {base_srv}/avatar/pic.png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                } else {
                    let mut r = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png_srv.len()).into_bytes();
                    r.extend_from_slice(&png_srv);
                    let _ = stream.write_all(&r);
                    continue;
                };
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-legacy-profile-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("profileuser", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();
        let scope = AccountScope::from_summary(&summary);
        let parsed = parse_import_secret(
            ImportSourceKind::HandCash,
            &SecretFields { primary: SHARE_ONE.into(), secondary: SHARE_TWO.into(), ..Default::default() },
            false,
        ).unwrap();
        let sid = parsed.id.clone();
        save_source_for_account(&svc, &scope, parsed).unwrap();

        let pki_base = format!("{base_url}/api/bsvalias/id");
        let probe = probe_source_handcash_handle_with_bases(&svc, &scope, &sid, "$alice", &pki_base, Some(&base_url)).unwrap();
        server.join().unwrap();
        assert_eq!(probe.matched_path.as_deref(), Some("m/2/0"));
        let saved_prof = svc.identity_profile_for(&summary.chain, &summary.identity_key).expect("profile created");
        assert_eq!(saved_prof.name, "Alice Legacy");
        assert_eq!(saved_prof.image_data_url.as_deref(), Some(tiny_data_url.as_str()));

        // 5. Existing complete profile is never overwritten.
        let wrote = apply_imported_account_profile(&svc, &scope, Some(summary.generation), Some("bob"), Some("Bob Overwrite"), None, None).unwrap();
        assert!(!wrote);
        let kept = svc.identity_profile_for(&summary.chain, &summary.identity_key).unwrap();
        assert_eq!(kept.name, "Alice Legacy");

        // 6. Existing name-only profile keeps name & bio and only backfills missing avatar.
        svc.save_public_identity_profile(&summary, &summary.identity_key, "Custom Name", "Custom Bio", None).unwrap();
        let backfilled = apply_imported_account_profile(
            &svc,
            &scope,
            Some(summary.generation),
            Some("alice"),
            Some("Ignored Name"),
            None,
            Some(&tiny_data_url),
        ).unwrap();
        assert!(backfilled);
        let merged = svc.identity_profile_for(&summary.chain, &summary.identity_key).unwrap();
        assert_eq!(merged.name, "Custom Name");
        assert_eq!(merged.description, "Custom Bio");
        assert_eq!(merged.image_data_url.as_deref(), Some(tiny_data_url.as_str()));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn woc_bulk_spent_catches_unconfirmed_and_batch_prune_drops_bad_inputs() {
        let spender = "a".repeat(64);
        let zero = "0".repeat(64);
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({
                "spentIn": { "txid": spender, "status": "unconfirmed" }
            })),
            OutpointProbeStatus::Spent
        );
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({
                "spentIn": { "txid": spender }
            })),
            OutpointProbeStatus::Spent
        );
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({
                "spentIn": { "txid": zero, "status": "Unknown UTXO" }
            })),
            OutpointProbeStatus::NotFound
        );
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({ "spentIn": null })),
            OutpointProbeStatus::Unspent
        );
        assert_eq!(
            classify_woc_bulk_spent_entry(&serde_json::json!({
                "spentIn": { "txid": zero, "status": "unconfirmed" }
            })),
            OutpointProbeStatus::Unknown
        );

        let bad_item = LegacyUtxo { txid: "1".repeat(64), vout: 0, satoshis: 1, address: "1A".into(), locking_script_hex: None };
        let good_item = LegacyUtxo { txid: "2".repeat(64), vout: 1, satoshis: 1, address: "1A".into(), locking_script_hex: None };
        let bad_cash = LegacyUtxo { txid: "3".repeat(64), vout: 0, satoshis: 5000, address: "1A".into(), locking_script_hex: None };
        let good_cash = LegacyUtxo { txid: "4".repeat(64), vout: 2, satoshis: 9000, address: "1A".into(), locking_script_hex: None };
        let mut src = StoredLegacySource {
            id: "src-prune".into(),
            kind: ImportSourceKind::Wif,
            label: "Prune".into(),
            handle: None,
            testnet: false,
            created_at: 0,
            updated_at: 0,
            js_secret: None,
            keys: Vec::new(),
            handcash_shares: None,
            cash_utxos: vec![bad_cash.clone(), good_cash.clone()],
            item_utxos: vec![bad_item.clone(), good_item.clone()],
            cached_cash_sats: 0,
            cached_item_count: 0,
            has_scan: true,
            scan_complete: true,
            scan_error: None,
            last_sweep_txid: None,
            last_sweep_summary: None,
            checkpoint: ScanCheckpoint::default(),
        };
        let mut items = vec![bad_item.clone(), good_item.clone()];
        let stale: BTreeSet<String> = [outpoint_key(&bad_item), outpoint_key(&bad_cash)].into_iter().collect();
        let mut stale_seen = BTreeSet::new();
        let mut fresh = [outpoint_key(&bad_cash)].into_iter().collect();
        let mut probed = [outpoint_key(&bad_cash), outpoint_key(&good_cash)].into_iter().collect();
        let (di, dc) = prune_stale_from_batch_utxos(&mut src, &mut items, &stale, &mut stale_seen, &mut fresh, &mut probed);
        assert_eq!((di, dc), (1, 1));
        assert_eq!(items.len(), 1);
        assert_eq!(src.item_utxos.len(), 1);
        assert_eq!(src.cash_utxos.len(), 1);
        assert!(!fresh.contains(&outpoint_key(&bad_cash)));
        assert!(!probed.contains(&outpoint_key(&bad_cash)));
        assert!(probed.contains(&outpoint_key(&good_cash)));

        let short = format_short_outpoints(&[outpoint_key(&bad_item), outpoint_key(&good_item)], 1);
        assert_eq!(short, "11111111…:0 +1 more");
    }

    #[test]
    fn imported_profile_never_overwrites_presented_profile_or_custom_account_name() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-legacy-display-name-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("nameuser", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();
        let scope = AccountScope::from_summary(&summary);

        // 1. Custom vault account name prevents migration from writing a profile that hides it.
        let va_key = format!("handcash.vault-accounts.v1:{}", summary.identity_key);
        svc.durable.set(
            &va_key,
            &serde_json::json!({
                "version": 1,
                "accounts": [{ "index": 0, "name": "My Custom Wallet", "identityKey": summary.identity_key, "holding": { "kind": "here", "seq": 1 } }]
            }).to_string(),
            false,
        );
        assert!(has_protected_account_display_name(&svc, &scope));
        let wrote = apply_imported_account_profile(
            &svc,
            &scope,
            Some(summary.generation),
            Some("legacy"),
            Some("Legacy Name"),
            None,
            None,
        ).unwrap();
        assert!(!wrote);
        assert!(svc.identity_profile_for(&summary.chain, &summary.identity_key).is_none());

        // 2. Default account name + presented profile on another identity key also blocks overwrite.
        svc.durable.set(
            &va_key,
            &serde_json::json!({
                "version": 1,
                "accounts": [{ "index": 0, "name": "Primary", "identityKey": summary.identity_key, "holding": { "kind": "here", "seq": 1 } }]
            }).to_string(),
            false,
        );
        let other_ik = format!("02{}", "ab".repeat(32));
        let prof_key = format!("handcash.identityProfiles.v1:{}:{other_ik}", summary.chain);
        svc.durable.set(
            &prof_key,
            &serde_json::json!({ "name": "Chosen Display Name", "description": "" }).to_string(),
            false,
        );
        let pub_key = format!("handcash.publicIdentities.v1:wallet:{}:{}:{}", summary.chain, summary.account_index, summary.identity_key.to_ascii_lowercase());
        svc.durable.set(
            &pub_key,
            &serde_json::json!({ "version": 2, "owner": summary.identity_key.to_ascii_lowercase(), "presented": other_ik }).to_string(),
            false,
        );
        assert!(has_protected_account_display_name(&svc, &scope));
        let wrote2 = apply_imported_account_profile(
            &svc,
            &scope,
            Some(summary.generation),
            Some("legacy"),
            Some("Legacy Overwrite"),
            None,
            None,
        ).unwrap();
        assert!(!wrote2);
        assert!(svc.identity_profile_for(&summary.chain, &summary.identity_key).is_none());
        assert_eq!(
            svc.account_profile_for(&summary.chain, summary.account_index, &summary.identity_key).unwrap().name,
            "Chosen Display Name"
        );

        // 3. sync_legacy_handcash_profile_via_bsvalias also skips without writing.
        let wrote3 = sync_legacy_handcash_profile_via_bsvalias(
            &svc,
            &scope,
            Some(summary.generation),
            "$legacy",
            "http://127.0.0.1:1",
        ).unwrap();
        assert!(!wrote3);

        // 4. Published BAP identity on scope.identity_key (same key, no identityProfiles.v1 entry)
        // must also prevent migration from writing a shadowing self-published profile.
        use handcash_bitcoin::beef::Beef;
        use handcash_primitives::keys::{bap_id_for_address, sign_bsm, SecretKeyBytes};
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        fn push_bap_data(script: &mut Vec<u8>, data: &[u8]) {
            if data.len() <= 75 {
                script.push(data.len() as u8);
            } else if data.len() <= 255 {
                script.push(0x4c);
                script.push(data.len() as u8);
            } else {
                script.push(0x4d);
                script.extend_from_slice(&(data.len() as u16).to_le_bytes());
            }
            script.extend_from_slice(data);
        }
        let bap_sk = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let bap_addr = bap_sk.p2pkh_address(false).unwrap();
        let bap_id = bap_id_for_address(&bap_addr);
        let alias_json = r#"{"name":"BAP Display Name","description":"Verified BAP"}"#;
        let bap_prefix = b"1BAPSuaPnfGnSBM3GLV9yhxUdYe4vGbdMT";
        let aip_prefix = b"15PciHG22SNLQJXMoSUaWVi7WSqc7hCfva";
        let mut script = vec![0x6a];
        let parts: [&[u8]; 5] = [bap_prefix, b"ALIAS", bap_id.as_bytes(), alias_json.as_bytes(), b"|"];
        let mut aip_msg = vec![0x6a];
        for p in &parts {
            push_bap_data(&mut script, p);
            aip_msg.extend_from_slice(p);
        }
        let sig = sign_bsm(&bap_sk, &aip_msg).unwrap();
        push_bap_data(&mut script, aip_prefix);
        push_bap_data(&mut script, b"BITCOIN_ECDSA");
        push_bap_data(&mut script, bap_addr.as_bytes());
        push_bap_data(&mut script, &sig);
        let bap_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "bb".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput { satoshis: 0, locking_script: script }],
            lock_time: 0,
        };
        let mut bap_beef = Beef::default();
        bap_beef.merge_raw_tx(&bap_tx.to_bytes().unwrap()).unwrap();
        let bap_beef_b64 = BASE64.encode(bap_beef.to_bytes().unwrap());
        svc.durable.set(
            &format!("handcash.issuerIdentities.v1:{}", summary.chain),
            &serde_json::json!({ "version": 1, "entries": [{ "bapId": bap_id, "storedAt": 1 }] }).to_string(),
            false,
        );
        svc.durable.set(
            &format!("handcash.issuerIdentities.v1:{}:{bap_id}", summary.chain),
            &serde_json::json!({ "v": 1, "bapId": bap_id, "beefB64": bap_beef_b64 }).to_string(),
            false,
        );
        let own_ik = summary.identity_key.to_ascii_lowercase();
        svc.durable.set(
            &pub_key,
            &serde_json::json!({
                "version": 2,
                "owner": own_ik,
                "identities": [{ "identityKey": own_ik, "published": bap_id }]
            }).to_string(),
            false,
        );
        assert!(svc.identity_profile_for(&summary.chain, &summary.identity_key).is_none());
        let bap_view = svc.account_profile_for(&summary.chain, summary.account_index, &summary.identity_key).unwrap();
        assert_eq!(bap_view.name, "BAP Display Name");
        assert!(bap_view.identity_key.eq_ignore_ascii_case(&summary.identity_key));
        assert!(has_protected_account_display_name(&svc, &scope));
        let wrote4 = apply_imported_account_profile(
            &svc,
            &scope,
            Some(summary.generation),
            Some("legacy"),
            Some("Legacy Shadow"),
            None,
            None,
        ).unwrap();
        assert!(!wrote4);
        assert!(svc.identity_profile_for(&summary.chain, &summary.identity_key).is_none());
        assert_eq!(
            svc.account_profile_for(&summary.chain, summary.account_index, &summary.identity_key).unwrap().name,
            "BAP Display Name"
        );

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrapped_one_sat_item_uses_full_locking_script_for_bip143_signing() {
        let privkey = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let address = privkey.p2pkh_address(false).unwrap();
        let dk = DerivedLegacyKey {
            address: address.clone(),
            privkey: privkey.clone(),
            path: "m/0/0".into(),
        };
        let bare_p2pkh = p2pkh_locking_script_from_pubkey(&privkey.public_key_compressed().unwrap());
        // 1Sat Ordinal envelope (OP_FALSE OP_IF "ord" ... OP_ENDIF) followed by P2PKH.
        let mut wrapped_script = decode_hex("0063036f7264510a746578742f706c61696e0002686968").unwrap();
        wrapped_script.extend_from_slice(&bare_p2pkh);

        let wrapped_item = LegacyUtxo {
            txid: "aa".repeat(32),
            vout: 0,
            satoshis: 1,
            address: address.clone(),
            locking_script_hex: Some(encode_hex(&wrapped_script)),
        };
        let resolved = resolve_signing_locking_script(&dk, &wrapped_item).unwrap();
        assert_eq!(resolved, wrapped_script);

        let dest_script = address_to_locking_script(&address).unwrap();
        let cash_input = SigningInputSpec {
            prev_txid: "bb".repeat(32),
            prev_vout: 1,
            satoshis: 1_000,
            locking_script: bare_p2pkh.clone(),
            privkey: privkey.clone(),
        };
        let (tx_good, _, _) = build_and_sign_p2pkh_tx(
            &[
                SigningInputSpec {
                    prev_txid: wrapped_item.txid.clone(),
                    prev_vout: wrapped_item.vout,
                    satoshis: wrapped_item.satoshis,
                    locking_script: resolved,
                    privkey: privkey.clone(),
                },
                cash_input,
            ],
            vec![TxOutput { satoshis: 1, locking_script: dest_script.clone() }],
            None,
            DEFAULT_SAT_PER_KB,
        )
        .unwrap();
        assert!(handcash_bitcoin::signer::verify_p2pkh_input(&tx_good, 0, &wrapped_script, 1).unwrap());
        assert!(handcash_bitcoin::signer::verify_p2pkh_input(&tx_good, 1, &bare_p2pkh, 1_000).unwrap());

        // Signing a wrapped item with bare P2PKH fails verification against the real prevout script.
        let (tx_bad, _, _) = build_and_sign_p2pkh_tx(
            &[
                SigningInputSpec {
                    prev_txid: wrapped_item.txid.clone(),
                    prev_vout: wrapped_item.vout,
                    satoshis: wrapped_item.satoshis,
                    locking_script: bare_p2pkh.clone(),
                    privkey: privkey.clone(),
                },
                SigningInputSpec {
                    prev_txid: "bb".repeat(32),
                    prev_vout: 1,
                    satoshis: 1_000,
                    locking_script: bare_p2pkh,
                    privkey,
                },
            ],
            vec![TxOutput { satoshis: 1, locking_script: dest_script }],
            None,
            DEFAULT_SAT_PER_KB,
        )
        .unwrap();
        assert!(!handcash_bitcoin::signer::verify_p2pkh_input(&tx_bad, 0, &wrapped_script, 1).unwrap());

        // Refuse a locking script that does not pay the key's P2PKH address.
        let other_pk = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap().public_key_compressed().unwrap();
        let foreign_item = LegacyUtxo {
            txid: "cc".repeat(32),
            vout: 0,
            satoshis: 1,
            address,
            locking_script_hex: Some(encode_hex(&p2pkh_locking_script_from_pubkey(&other_pk))),
        };
        assert!(resolve_signing_locking_script(&dk, &foreign_item).is_err());
    }

    #[test]
    fn simulate_6265_item_sweep_end_to_end() {
        let privkey = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let pubkey = privkey.public_key_compressed().unwrap();
        let address = privkey.p2pkh_address(false).unwrap();
        let bare_p2pkh = p2pkh_locking_script_from_pubkey(&pubkey);
        let dest_sk = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let dest_pk = dest_sk.public_key_compressed().unwrap();
        let dest_address = dest_sk.p2pkh_address(false).unwrap();
        let dest_script = p2pkh_locking_script_from_pubkey(&dest_pk);
        let dk = DerivedLegacyKey {
            address: address.clone(),
            privkey: privkey.clone(),
            path: "m/44'/0'/0'/0/0".into(),
        };

        // Build a wrapped 1Sat ordinal envelope around the owner's bare P2PKH script.
        let mut wrapped_script = vec![0x00, 0x63, 0x03, b'o', b'r', b'd', 0x51, 0x01, 0x74, 0x00, 0x01, b'x', 0x68];
        wrapped_script.extend_from_slice(&bare_p2pkh);
        let wrapped_hex = encode_hex(&wrapped_script);

        let total_items = 6_265usize;
        let mut raw_items = Vec::with_capacity(total_items + 3);
        for i in 0..total_items {
            let is_wrapped = i % 3 == 0;
            raw_items.push(LegacyUtxo {
                txid: format!("{i:064x}"),
                vout: (i % 4) as u32,
                satoshis: 1,
                address: address.clone(),
                locking_script_hex: if is_wrapped { Some(wrapped_hex.clone()) } else { None },
            });
        }
        // Inject a duplicate and two already-swept outpoints to test filtering/dedup.
        raw_items.push(raw_items[0].clone());
        let already_swept_a = LegacyUtxo {
            txid: "ff".repeat(32),
            vout: 0,
            satoshis: 1,
            address: address.clone(),
            locking_script_hex: None,
        };
        let already_swept_b = LegacyUtxo {
            txid: "fe".repeat(32),
            vout: 1,
            satoshis: 1,
            address: address.clone(),
            locking_script_hex: Some(wrapped_hex.clone()),
        };
        raw_items.push(already_swept_a.clone());
        raw_items.push(already_swept_b.clone());

        let mut swept_outpoints: BTreeSet<String> = BTreeSet::new();
        swept_outpoints.insert(outpoint_key(&already_swept_a));
        swept_outpoints.insert(outpoint_key(&already_swept_b));

        let (pending_items, skipped_swept) = filter_unswept_dedup_utxos(&raw_items, &swept_outpoints, None);
        assert_eq!(pending_items.len(), total_items);
        assert_eq!(skipped_swept, 2);

        let batches = plan_item_sweep_batches(&pending_items, MAX_ITEMS_PER_SWEEP_TX);
        assert_eq!(batches.len(), 63);
        assert_eq!(batches[0].len(), 100);
        assert_eq!(batches[62].len(), 65);

        // Funding cash UTXO with headroom for fees across all 63 batches (~112k sats in fees).
        let funding_sats = 200_000u64;
        let mut cash_utxo = LegacyUtxo {
            txid: "aa".repeat(32),
            vout: 0,
            satoshis: funding_sats,
            address: address.clone(),
            locking_script_hex: None,
        };

        let mut total_swept = 0usize;
        let mut src = StoredLegacySource {
            id: "sim-6265".into(),
            kind: ImportSourceKind::Wif,
            label: "Sim 6265".into(),
            handle: None,
            testnet: false,
            created_at: 0,
            updated_at: 0,
            js_secret: None,
            keys: vec![dk.clone()],
            handcash_shares: None,
            cash_utxos: vec![cash_utxo.clone()],
            item_utxos: pending_items.clone(),
            cached_cash_sats: funding_sats,
            cached_item_count: total_items,
            has_scan: true,
            scan_complete: true,
            scan_error: None,
            last_sweep_txid: None,
            last_sweep_summary: None,
            checkpoint: ScanCheckpoint::default(),
        };

        for (batch_idx, batch) in batches.iter().enumerate() {
            let mut inputs = Vec::with_capacity(batch.len() + 1);
            let mut expected_scripts = Vec::with_capacity(batch.len() + 1);
            let mut input_outpoints = Vec::with_capacity(batch.len() + 1);
            let mut outputs = Vec::with_capacity(batch.len() + 1);
            let mut total_in = 0u64;
            let item_sats = batch.len() as u64;

            for item in *batch {
                let resolved = resolve_signing_locking_script(&dk, item).unwrap();
                expected_scripts.push((resolved.clone(), item.satoshis));
                inputs.push(SigningInputSpec {
                    prev_txid: item.txid.clone(),
                    prev_vout: item.vout,
                    satoshis: item.satoshis,
                    locking_script: resolved,
                    privkey: privkey.clone(),
                });
                input_outpoints.push(outpoint_key(item));
                outputs.push(TxOutput { satoshis: 1, locking_script: dest_script.clone() });
                total_in += item.satoshis;
            }

            let cash_script = resolve_signing_locking_script(&dk, &cash_utxo).unwrap();
            expected_scripts.push((cash_script.clone(), cash_utxo.satoshis));
            inputs.push(SigningInputSpec {
                prev_txid: cash_utxo.txid.clone(),
                prev_vout: cash_utxo.vout,
                satoshis: cash_utxo.satoshis,
                locking_script: cash_script,
                privkey: privkey.clone(),
            });
            input_outpoints.push(outpoint_key(&cash_utxo));
            total_in += cash_utxo.satoshis;

            let remaining_after = total_items - (total_swept + batch.len());
            let change_script = if remaining_after > 0 { bare_p2pkh.clone() } else { dest_script.clone() };
            let mut with_change = outputs.clone();
            with_change.push(TxOutput { satoshis: 0, locking_script: change_script.clone() });
            let fee_with_change = estimate_p2pkh_fee(inputs.len(), &with_change, DEFAULT_SAT_PER_KB);
            let change = total_in.saturating_sub(item_sats + fee_with_change);
            let change_vout = if change >= 1 {
                let v = outputs.len() as u32;
                outputs.push(TxOutput { satoshis: change, locking_script: change_script });
                Some(v)
            } else {
                None
            };

            let (tx, _, _) = build_and_sign_p2pkh_tx(&inputs, outputs, None, DEFAULT_SAT_PER_KB).unwrap();
            let txid = tx.txid_hex().unwrap();

            // Verify every input signature on the first, middle, and last batches.
            if batch_idx == 0 || batch_idx == 31 || batch_idx == 62 {
                for (vin, (script, sats)) in expected_scripts.iter().enumerate() {
                    assert!(
                        handcash_bitcoin::signer::verify_p2pkh_input(&tx, vin, script, *sats).unwrap(),
                        "batch {batch_idx} input {vin} failed signature verification"
                    );
                }
            }

            // Simulate a rejected broadcast rollback on batch 0 before accepting it.
            if batch_idx == 0 {
                for op in &input_outpoints {
                    src.checkpoint.swept_outpoints.insert(op.clone());
                }
                src.checkpoint.signed_sweeps.push(SignedSweepRecord {
                    txid: txid.clone(),
                    raw_tx_hex: encode_hex(&tx.to_bytes().unwrap()),
                    destination: dest_address.clone(),
                    input_outpoints: input_outpoints.clone(),
                    satoshis: item_sats + change,
                    broadcast_confirmed: false,
                    created_at_ms: 0,
                    attempt_count: 1,
                    last_attempt_ms: 0,
                    last_error: Some("mandatory-script-verify-flag-failed".into()),
                });
                rollback_rejected_sweep(&mut src, &txid, &input_outpoints);
                assert!(src.checkpoint.signed_sweeps.is_empty());
                assert!(src.checkpoint.swept_outpoints.is_empty());
            }

            if remaining_after > 0 {
                let vout = change_vout.expect("funding change exhausted before final batch");
                cash_utxo = LegacyUtxo {
                    txid,
                    vout,
                    satoshis: change,
                    address: address.clone(),
                    locking_script_hex: None,
                };
            }
            total_swept += batch.len();
        }
        assert_eq!(total_swept, total_items);
    }

    #[test]
    fn sweep_error_classifiers_catch_teranode_spent_and_checksig_rejections() {
        assert!(is_missing_or_spent_broadcast_error(
            "TX_INVALID (31): [Validate][5dc1] parent transaction 823ffa4c has no output 0"
        ));
        assert!(is_missing_or_spent_broadcast_error(
            "parent rejected (ancestor b89af387): retryable"
        ));
        assert!(is_script_or_signature_broadcast_error(
            "TX_INVALID (31): [ProcessTransaction][b89a] Signature must be zero for failed CHECK(MULTI)SIG operation"
        ));
        assert!(matches!(
            classify_arcade_rejection_error(
                467,
                "TX_INVALID (31): [ProcessTransaction][b89a] Signature must be zero for failed CHECK(MULTI)SIG operation"
            ),
            SweepBroadcastError::PermanentInvalid(_)
        ));
        assert!(matches!(
            classify_arcade_rejection_error(
                467,
                "TX_INVALID (31): [Validate][5dc1] parent transaction 823ffa4c has no output 0"
            ),
            SweepBroadcastError::MissingOrSpent(_)
        ));
    }

    #[test]
    fn handcash_ssss_recompose_and_import_matches_dart_ssss_gf256() {
        // Two distinct 16-byte shares: share_a as 12-word BIP-39 phrase, share_b as 32-char hex.
        let share_a_bytes: [u8; 16] = [
            0x03, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
            0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        ];
        let share_b_bytes: [u8; 16] = [
            0x05, 0xa1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6, 0x07,
            0x18, 0x29, 0x3a, 0x4b, 0x5c, 0x6d, 0x7e, 0x8f,
        ];
        let share_a_phrase = entropy_to_mnemonic(&share_a_bytes).unwrap();
        let share_b_hex = encode_hex(&share_b_bytes);

        // Verify GF(256) Lagrange interpolation at x=0: for byte 0 (y1=x1, y2=x2), f(0) == 0.
        let recomposed = recompose_handcash_ssss_entropy(&share_a_bytes, &share_b_bytes).unwrap();
        assert_eq!(recomposed.len(), 16);
        assert_eq!(recomposed[0], 0x00);
        // Order-independent for distinct x coordinates.
        assert_eq!(
            recomposed,
            recompose_handcash_ssss_entropy(&share_b_bytes, &share_a_bytes).unwrap()
        );
        // Identical shares must be rejected.
        assert!(recompose_handcash_ssss_entropy(&share_a_bytes, &share_a_bytes).is_err());

        // Verify full parse_import_secret + HandCashKeyring matches direct BIP-39 -> BIP-32 m/{root}/{idx}.
        let fields = SecretFields {
            primary: share_a_phrase.clone(),
            secondary: share_b_hex.clone(),
            passphrase: String::new(),
            label: "Old SSSS".into(),
        };
        let src = parse_import_secret(ImportSourceKind::HandCashSsss, &fields, false).unwrap();
        assert_eq!(src.kind, ImportSourceKind::HandCashSsss);
        let mut keyring = src.handcash_keyring().unwrap().expect("ssss keyring");

        let expected_mnemonic = entropy_to_mnemonic(&recomposed).unwrap();
        let expected_seed = mnemonic_to_seed(&expected_mnemonic, "").unwrap();
        let expected_root = Bip32Node::from_seed(&expected_seed[..]).unwrap();
        for path in ["m/0/0", "m/1/0", "m/2/0", "m/9/0"] {
            let got = keyring.private_key_at(path).unwrap().to_hex();
            let want = expected_root.derive_path(path).unwrap().private_key().unwrap().to_hex();
            assert_eq!(got, want, "mismatch at {path}");
        }

        // Persistence and JS-sync round-trip.
        let persisted = to_persisted(&src);
        let restored = from_persisted(persisted).unwrap();
        assert_eq!(restored.kind, ImportSourceKind::HandCashSsss);
        assert!(restored.handcash_keyring().unwrap().is_some());

        let js_val = to_js_source_value(&src).expect("js_val");
<<<<<<< HEAD
        let from_js = from_js_source_value(&js_val, false).expect("from_js");
=======
        let from_js = convert_js_source(&js_val, false).expect("from_js");
>>>>>>> 0844c290 (Fix Collect stuck pending scan)
        assert_eq!(from_js.kind, ImportSourceKind::HandCashSsss);
        assert_eq!(from_js.keys[0].address, src.keys[0].address);
    }
}
