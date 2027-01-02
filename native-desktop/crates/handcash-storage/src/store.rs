// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Per-account SQLite WAL store: 1 dedicated writer + concurrent read-only pool.

use crate::schema;
use handcash_primitives::encoding::{encode_hex, sha256};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Maximum rows returned per read slice so UI pages are always bounded and instant.
pub const MAX_PAGE_SLICE: usize = 100;

#[derive(Debug)]
pub enum StorageError {
    Sql(rusqlite::Error),
    Io(std::io::Error),
    Conflict(String),
    InvalidInput(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sql(e) => write!(f, "sqlite error: {e}"),
            Self::Io(e) => write!(f, "storage io error: {e}"),
            Self::Conflict(msg) => write!(f, "storage conflict: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid storage input: {msg}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<rusqlite::Error> for StorageError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sql(e)
    }
}

impl From<std::io::Error> for StorageError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Spendable funding UTXO along with its optional raw locking script bytes and `created_at_ms`.
pub type FundingUtxoWithScript = (UtxoRecord, Option<Vec<u8>>, i64);
/// UTXO record paired with its optional raw locking script bytes.
pub type UtxoWithScript = (UtxoRecord, Option<Vec<u8>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UtxoState {
    Spendable,
    Reserved,
    UnconfirmedChange,
    Spent,
    Quarantined,
    DoubleSpent,
    ReorgOrphaned,
}

impl UtxoState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spendable => "spendable",
            Self::Reserved => "reserved",
            Self::UnconfirmedChange => "unconfirmed_change",
            Self::Spent => "spent",
            Self::Quarantined => "quarantined",
            Self::DoubleSpent => "double_spent",
            Self::ReorgOrphaned => "reorg_orphaned",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "spendable" => Some(Self::Spendable),
            "reserved" => Some(Self::Reserved),
            "unconfirmed_change" => Some(Self::UnconfirmedChange),
            "spent" => Some(Self::Spent),
            "quarantined" => Some(Self::Quarantined),
            "double_spent" => Some(Self::DoubleSpent),
            "reorg_orphaned" => Some(Self::ReorgOrphaned),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UtxoRecord {
    pub outpoint: String,
    pub txid: String,
    pub vout: u32,
    pub satoshis: u64,
    pub basket: String,
    pub state: UtxoState,
    pub is_change: bool,
    pub derivation_json: Option<String>,
    pub script_blob_hash: Option<String>,
    pub spent_by_txid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BalanceBreakdown {
    pub spendable_sats: u64,
    pub pending_change_sats: u64,
    pub displayed_sats: u64,
    pub spendable_utxo_count: u64,
    pub item_count: u64,
    #[serde(default)]
    pub pending_ingestion_sats: u64,
    #[serde(default)]
    pub pending_ingestion_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingIngestionRecord {
    pub outpoint: String,
    pub txid: String,
    pub vout: u32,
    pub address: String,
    pub satoshis: u64,
    pub derivation_json: Option<String>,
    pub state: String,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub next_retry_at_ms: i64,
    pub discovered_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemCardRow {
    pub outpoint: String,
    pub origin_outpoint: String,
    pub basket: String,
    pub authenticity_status: String,
    pub authenticity_reason: Option<String>,
    pub verified_at_ms: Option<u64>,
    pub issuer_key: Option<String>,
    pub name: String,
    pub mime: String,
    pub art_blob_hash: Option<String>,
    pub sort_key: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemCardPage {
    pub items: Vec<ItemCardRow>,
    pub next_cursor: Option<(i64, String)>,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRow {
    pub activity_id: String,
    pub txid: Option<String>,
    pub kind: String,
    pub direction: String,
    pub satoshis: i64,
    pub status: String,
    pub title: String,
    pub counterparty: Option<String>,
    pub app_origin: Option<String>,
    pub sort_ts_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPage {
    pub rows: Vec<ActivityRow>,
    pub next_cursor: Option<(i64, String)>,
    pub total: u64,
}

/// NFT (`1sat`) or token (`bsv21`/`bnt`) asset created or spent by an activity transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityTxAsset {
    pub txid: String,
    pub outpoint: String,
    pub origin_outpoint: String,
    pub basket: String,
    /// `"created"` (incoming/minted/imported) or `"spent"` (outgoing/sent/burned).
    pub role: String,
    pub name: String,
    pub mime: String,
    pub authenticity_status: String,
    pub art_blob_hash: Option<String>,
    pub derivation_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewOutputSpec {
    pub vout: u32,
    pub satoshis: u64,
    pub basket: String,
    pub is_change: bool,
    pub derivation_json: Option<String>,
    pub script_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct CommitSignedTx {
    pub intent_id: String,
    pub txid: String,
    pub description: String,
    pub kind: String,
    pub net_satoshis: i64,
    pub fee_sats: u64,
    pub counterparty: Option<String>,
    pub app_origin: Option<String>,
    pub spent_outpoints: Vec<String>,
    pub new_outputs: Vec<NewOutputSpec>,
    pub raw_tx: Vec<u8>,
    pub atomic_beef: Vec<u8>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxEntry {
    pub id: String,
    pub kind: String,
    pub txid: Option<String>,
    pub payload_blob_hash: String,
    pub attempts: u32,
    pub status: String,
}

/// Lightweight transaction confirmation & cached-BEEF size metadata for coin selection
/// and hydration pruning.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TxFundingMeta {
    pub txid: String,
    pub is_mined: bool,
    pub beef_byte_len: usize,
    pub created_at_ms: i64,
    #[serde(default)]
    pub is_rejected: bool,
    #[serde(default)]
    pub is_queued: bool,
}

/// Joined transaction lifecycle + outbox retry metadata for Activity & Payment Details.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TxLifecycleMeta {
    pub txid: String,
    pub status: String,
    pub arc_status: Option<String>,
    pub failure_reason: Option<String>,
    pub conflict_txid: Option<String>,
    pub double_spent_outpoints: Vec<String>,
    pub block_height: Option<u64>,
    pub has_beef: bool,
    pub outbox_status: Option<String>,
    pub outbox_attempts: u32,
    pub outbox_next_retry_at_ms: Option<i64>,
    pub outbox_last_error: Option<String>,
    pub outbox_last_tried_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FactRecord {
    pub fact_id: String,
    pub kind: String,
    pub subject: String,
    pub body_json: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FactSegment {
    pub segment_id: String,
    pub root_hash: String,
    pub fact_count: u64,
    pub sealed_at_ms: i64,
    pub uploaded_at_ms: Option<i64>,
}

/// Compact BRC-150 provenance verdict outcome replicated across devices of the same vault
/// (never carries raw BEEF or proof bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicatedProvenItem {
    pub outpoint: String,
    pub origin_outpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_key: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mime: String,
    pub verified_at_ms: i64,
}

/// Compact validated BNT/IPT token transaction verdict replicated across devices of the same vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicatedValidatedToken {
    pub asset_id: String,
    pub txid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy_txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy_vout: Option<u32>,
    pub verified_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockHeaderRow {
    pub height: u64,
    pub hash: String,
    pub version: u32,
    pub previous_hash: String,
    pub merkle_root: String,
    pub time: u32,
    pub bits: u32,
    pub nonce: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofRequestRow {
    pub txid: String,
    pub state: String,
    pub attempts: u32,
    pub next_retry_at_ms: i64,
}

/// BRC-264 / BRC-265 durable spending key lifecycle record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpendingKeyRecord {
    pub pub_key_hash: String,
    pub lifecycle_state: String,
    pub hygiene_tier: String,
    pub provenance: String,
    pub role: Option<String>,
    pub derivation_index: Option<u32>,
    pub privacy_context: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub retired_at_ms: Option<i64>,
}

/// Extract the 20-byte P2PKH `pubKeyHash` as 40-char lowercase hex from a standard
/// 25-byte `OP_DUP OP_HASH160 <20> OP_EQUALVERIFY OP_CHECKSIG` locking script.
pub fn pub_key_hash_hex_from_p2pkh(script: &[u8]) -> Option<String> {
    if script.len() == 25
        && script[0] == 0x76
        && script[1] == 0xa9
        && script[2] == 0x14
        && script[23] == 0x88
        && script[24] == 0xac
    {
        Some(encode_hex(&script[3..23]))
    } else {
        None
    }
}

/// Per-account SQLite WAL database with 1 serialized writer and N concurrent readers.
pub struct AccountStore {
    db_path: PathBuf,
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next_reader: AtomicUsize,
}

impl AccountStore {
    /// Open or initialize an account database at `db_path` with `read_pool_size` concurrent readers.
    pub fn open(db_path: impl AsRef<Path>, read_pool_size: usize) -> Result<Self, StorageError> {
        let db_path = db_path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }

        let writer = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        schema::configure_writer(&writer)?;
        schema::migrate(&writer)?;
        let has_proof_requests = writer
            .query_row("SELECT 1 FROM proof_requests LIMIT 1", [], |_| Ok(()))
            .optional()?
            .is_some();
        if has_proof_requests {
            let _ = writer.execute(
                "DELETE FROM proof_requests
                 WHERE txid IN (
                     SELECT txid FROM transactions
                     WHERE status IN ('mined', 'invalidated', 'proven_rejected', 'rejected', 'abandoned')
                 )",
                [],
            );
        }
        // Heal any unspent change outputs regressed to `unconfirmed_change` while their
        // creating transaction is already `mined` (e.g. from older stale BRC-38 merges).
        // Uses `idx_utxos_unconfirmed_change` and exact PK lookup on `transactions(txid)`.
        let _ = writer.execute(
            "UPDATE utxos
             SET state = 'spendable'
             WHERE state = 'unconfirmed_change'
               AND spent_by_txid IS NULL
               AND EXISTS (
                   SELECT 1 FROM transactions t
                   WHERE t.txid = utxos.txid
                     AND t.status = 'mined'
               )",
            [],
        );
        // Heal any outputs stuck in `spent` whose `spent_by_txid` points to a non-spending
        // local transaction (`abandoned`, `draft`, `proven_rejected`, `rejected`, `invalidated`).
        // Driven from `idx_transactions_status` + `idx_utxos_spent_by` to avoid O(utxos * txs) scans.
        let _ = writer.execute(
            "UPDATE utxos
             SET state = CASE
                     WHEN is_change = 1 AND EXISTS (
                         SELECT 1 FROM transactions t
                         WHERE t.txid = utxos.txid
                           AND t.status IN ('draft', 'signed', 'nosend', 'queued', 'accepted', 'broadcast', 'seen', 'broadcasting')
                     ) THEN 'unconfirmed_change'
                     ELSE 'spendable'
                 END,
                 spent_by_txid = NULL
             WHERE state = 'spent'
               AND spent_by_txid IS NOT NULL
               AND spent_by_txid IN (
                   SELECT txid FROM transactions
                   WHERE status IN ('abandoned', 'draft', 'proven_rejected', 'rejected', 'invalidated')
               )",
            [],
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600));
        }

        let pool_len = read_pool_size.clamp(1, 8);
        let mut readers = Vec::with_capacity(pool_len);
        for _ in 0..pool_len {
            let reader = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            schema::configure_reader(&reader)?;
            readers.push(Mutex::new(reader));
        }

        Ok(Self {
            db_path,
            writer: Mutex::new(writer),
            readers,
            next_reader: AtomicUsize::new(0),
        })
    }

    pub fn path(&self) -> &Path {
        &self.db_path
    }

    fn with_reader<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let len = self.readers.len();
        let start = self.next_reader.fetch_add(1, Ordering::Relaxed) % len;
        for offset in 0..len {
            let idx = (start + offset) % len;
            if let Ok(conn) = self.readers[idx].try_lock() {
                return f(&conn);
            }
        }
        let conn = self.readers[start]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        f(&conn)
    }

    pub(crate) fn with_writer<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let mut conn = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut conn)
    }

    /// Query the active `PRAGMA synchronous` level on the writer connection
    /// (`0=OFF`, `1=NORMAL`, `2=FULL`, `3=EXTRA`).
    pub fn writer_synchronous_mode(&self) -> Result<i64, StorageError> {
        self.with_writer(|conn| {
            let mode: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            Ok(mode)
        })
    }

    /// Store an immutable content-addressed blob once, returning its lowercase SHA-256 hex key.
    pub fn put_blob(&self, kind: &str, data: &[u8], now_ms: i64) -> Result<String, StorageError> {
        let hash = encode_hex(&sha256(data));
        self.with_writer(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![hash, kind, data.len() as i64, data, now_ms],
            )?;
            Ok(hash)
        })
    }

    /// Read a cold blob by its SHA-256 hash using the concurrent read pool.
    pub fn get_blob(&self, sha256_hex: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.with_reader(|conn| {
            let bytes = conn
                .query_row(
                    "SELECT data FROM blobs WHERE sha256 = ?1",
                    [sha256_hex],
                    |row| row.get::<_, Vec<u8>>(0),
                )
                .optional()?;
            Ok(bytes)
        })
    }

    /// Return the stored byte length of a cold blob without allocating its payload.
    pub fn get_blob_len(&self, sha256_hex: &str) -> Result<Option<usize>, StorageError> {
        self.with_reader(|conn| {
            let len = conn
                .query_row(
                    "SELECT length(data) FROM blobs WHERE sha256 = ?1",
                    [sha256_hex],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            Ok(len.and_then(|n| (n >= 0).then_some(n as usize)))
        })
    }

    /// Read a cold blob by its SHA-256 hash only when its stored byte length is `<= max_bytes`.
    /// Returns `Ok(None)` when the blob is missing or exceeds `max_bytes`.
    pub fn get_blob_capped(
        &self,
        sha256_hex: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let cap_i64 = i64::try_from(max_bytes).unwrap_or(i64::MAX);
        self.with_reader(|conn| {
            let bytes = conn
                .query_row(
                    "SELECT data FROM blobs WHERE sha256 = ?1 AND byte_len >= 0 AND byte_len <= ?2",
                    params![sha256_hex, cap_i64],
                    |row| row.get::<_, Vec<u8>>(0),
                )
                .optional()?;
            Ok(bytes)
        })
    }

    /// Batch-read cold blobs by SHA-256 hash using the concurrent read pool (chunked for SQLite parameter limits).
    pub fn get_blobs_batch(&self, hashes: &[String]) -> Result<HashMap<String, Vec<u8>>, StorageError> {
        if hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let mut unique: Vec<&str> = Vec::with_capacity(hashes.len());
        let mut seen: HashSet<&str> = HashSet::with_capacity(hashes.len());
        for h in hashes {
            if !h.is_empty() && seen.insert(h.as_str()) {
                unique.push(h.as_str());
            }
        }
        if unique.is_empty() {
            return Ok(HashMap::new());
        }
        self.with_reader(|conn| {
            let mut out = HashMap::with_capacity(unique.len());
            for chunk in unique.chunks(500) {
                let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
                let sql = format!("SELECT sha256, data FROM blobs WHERE sha256 IN ({placeholders})");
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter().copied()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                })?;
                for row in rows {
                    let (k, v) = row?;
                    out.insert(k, v);
                }
            }
            Ok(out)
        })
    }

    /// Look up the local BEEF or raw transaction bytes for a txid from cold storage.
    pub fn get_tx_source_bytes(&self, txid: &str) -> Result<Option<(String, Vec<u8>)>, StorageError> {
        self.get_tx_source_bytes_with_beef_cap(txid, None)
    }

    /// Like [`Self::get_tx_source_bytes`], but skips `beef_blob_hash` when the stored BEEF
    /// exceeds `max_beef_bytes` (checked via `length(data)` before allocating), falling back
    /// to `raw_blob_hash`. Prevents background sync/verification loops from loading bloated
    /// multi-hundred-MB BEEF blobs on every tick.
    pub fn get_tx_source_bytes_capped(
        &self,
        txid: &str,
        max_beef_bytes: usize,
    ) -> Result<Option<(String, Vec<u8>)>, StorageError> {
        self.get_tx_source_bytes_with_beef_cap(txid, Some(max_beef_bytes))
    }

    fn get_tx_source_bytes_with_beef_cap(
        &self,
        txid: &str,
        max_beef_bytes: Option<usize>,
    ) -> Result<Option<(String, Vec<u8>)>, StorageError> {
        let key = txid.trim().to_ascii_lowercase();
        let cap_i64 = max_beef_bytes.map(|c| c as i64);
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT
                    CASE WHEN b_beef.data IS NOT NULL AND (?2 IS NULL OR COALESCE(b_beef.byte_len, length(b_beef.data)) <= ?2)
                         THEN b_beef.data ELSE NULL END,
                    b_raw.data
                 FROM transactions t
                 LEFT JOIN blobs b_beef ON b_beef.sha256 = t.beef_blob_hash
                 LEFT JOIN blobs b_raw ON b_raw.sha256 = t.raw_blob_hash
                 WHERE t.txid = ?1",
            )?;
            let row: Option<(Option<Vec<u8>>, Option<Vec<u8>>)> = stmt
                .query_row(params![&key, cap_i64], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((beef_opt, raw_opt)) = row else {
                return Ok(None);
            };
            if let Some(bytes) = beef_opt {
                return Ok(Some(("beef".into(), bytes)));
            }
            if let Some(bytes) = raw_opt {
                return Ok(Some(("raw".into(), bytes)));
            }
            Ok(None)
        })
    }

    /// Look up only the local raw transaction bytes for a txid from cold storage.
    /// Used as a fallback when `beef_blob_hash` holds an `inputBEEF` that omits `txid`.
    pub fn get_tx_raw_bytes(&self, txid: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let key = txid.trim().to_ascii_lowercase();
        self.with_reader(|conn| {
            let raw_hash: Option<String> = conn
                .query_row(
                    "SELECT raw_blob_hash FROM transactions WHERE txid = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let Some(h) = raw_hash else {
                return Ok(None);
            };
            let bytes = conn
                .query_row("SELECT data FROM blobs WHERE sha256 = ?1", [&h], |r| {
                    r.get::<_, Vec<u8>>(0)
                })
                .optional()?;
            Ok(bytes)
        })
    }

    /// Look up the local BUMP (merkle proof) bytes for a mined txid from cold storage.
    pub fn get_tx_bump_bytes(&self, txid: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let key = txid.trim().to_ascii_lowercase();
        self.with_reader(|conn| {
            let bump_hash: Option<String> = conn
                .query_row(
                    "SELECT bump_blob_hash FROM transactions WHERE txid = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let Some(h) = bump_hash else {
                return Ok(None);
            };
            let bytes = conn
                .query_row("SELECT data FROM blobs WHERE sha256 = ?1", [&h], |r| {
                    r.get::<_, Vec<u8>>(0)
                })
                .optional()?;
            Ok(bytes)
        })
    }

    /// Look up exact UTXO rows by outpoint using the primary key index (no full-basket scan).
    pub fn get_utxos_by_outpoints(
        &self,
        outpoints: &[String],
    ) -> Result<Vec<UtxoRecord>, StorageError> {
        if outpoints.is_empty() {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT outpoint, txid, vout, satoshis, basket, state, is_change,
                        derivation_json, script_blob_hash, spent_by_txid
                 FROM utxos
                 WHERE outpoint = ?1",
            )?;
            let mut out = Vec::with_capacity(outpoints.len());
            for op in outpoints {
                let row = stmt
                    .query_row([op.as_str()], |r| {
                        let state_str: String = r.get(5)?;
                        let is_change_i: i64 = r.get(6)?;
                        Ok(UtxoRecord {
                            outpoint: r.get(0)?,
                            txid: r.get(1)?,
                            vout: r.get::<_, i64>(2)? as u32,
                            satoshis: r.get::<_, i64>(3)?.max(0) as u64,
                            basket: r.get(4)?,
                            state: UtxoState::parse(&state_str).unwrap_or(UtxoState::Spendable),
                            is_change: is_change_i != 0,
                            derivation_json: r.get(7)?,
                            script_blob_hash: r.get(8)?,
                            spent_by_txid: r.get(9)?,
                        })
                    })
                    .optional()?;
                if let Some(rec) = row {
                    out.push(rec);
                }
            }
            Ok(out)
        })
    }

    /// List spendable funding UTXOs (`is_change = 1`, `basket = 'default'`, `satoshis > 1`,
    /// `state IN ('spendable', 'unconfirmed_change')`), strictly quarantining 1-sat and non-default
    /// basket UTXOs (ordinals/tokens) out of normal coin selection and fee funding.
    pub fn list_spendable_funding_utxos(&self) -> Result<Vec<UtxoRecord>, StorageError> {
        self.list_spendable_default_basket_utxos(1)
    }

    /// List spendable `default`-basket UTXOs including 1-sat market ordinal pad UTXOs
    /// (`basket = 'default'`, `satoshis > 0`). Only for ordinal-v2 market purchase pad pairing;
    /// still strictly excludes `1sat`, `bnt*`, and all non-default baskets.
    pub fn list_spendable_funding_utxos_including_market_pads(&self) -> Result<Vec<UtxoRecord>, StorageError> {
        self.list_spendable_default_basket_utxos(0)
    }

    /// List wallet-owned `default`-basket outputs (`satoshis > 1`) created by `txid`
    /// or any unconfirmed descendant of `txid` that can safely anchor a Child Pays For
    /// Parent (CPFP) fee-bump transaction.
    /// Strictly excludes `1sat`, `bnt*`, `ipt*`, spent, reserved, and double-spent outputs.
    pub fn list_cpfp_candidate_utxos_for_tx(&self, txid: &str) -> Result<Vec<UtxoRecord>, StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "WITH RECURSIVE chain(txid, depth) AS (
                    SELECT ?1, 0
                    UNION
                    SELECT lower(u.spent_by_txid), c.depth + 1
                    FROM chain c
                    JOIN utxos u ON lower(u.txid) = c.txid
                    LEFT JOIN transactions t ON lower(t.txid) = lower(u.spent_by_txid)
                    WHERE u.spent_by_txid IS NOT NULL
                      AND length(u.spent_by_txid) = 64
                      AND c.depth < 32
                      AND COALESCE(lower(t.status), '') NOT IN ('mined', 'invalidated', 'abandoned')
                )
                SELECT u.outpoint, u.txid, u.vout, u.satoshis, u.basket, u.state, u.is_change,
                       u.derivation_json, u.script_blob_hash, u.spent_by_txid
                FROM utxos u
                JOIN chain c ON lower(u.txid) = c.txid
                WHERE u.basket = 'default'
                  AND u.satoshis > 1
                  AND u.state IN ('spendable', 'unconfirmed_change', 'quarantined')
                ORDER BY
                   c.depth ASC,
                   CASE u.state WHEN 'quarantined' THEN 1 ELSE 0 END,
                   u.satoshis DESC,
                   u.vout ASC",
            )?;
            let rows = stmt.query_map([&needle], |r| {
                let state_str: String = r.get(5)?;
                let is_change_i: i64 = r.get(6)?;
                Ok(UtxoRecord {
                    outpoint: r.get(0)?,
                    txid: r.get(1)?,
                    vout: r.get::<_, i64>(2)? as u32,
                    satoshis: r.get::<_, i64>(3)?.max(0) as u64,
                    basket: r.get(4)?,
                    state: UtxoState::parse(&state_str).unwrap_or(UtxoState::Spendable),
                    is_change: is_change_i != 0,
                    derivation_json: r.get(7)?,
                    script_blob_hash: r.get(8)?,
                    spent_by_txid: r.get(9)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// List wallet-owned `1sat`, `bntnft`, or `bntft` outputs created by `txid` (or an
    /// unconfirmed descendant) that can anchor a lossless self-transfer CPFP when no
    /// `default`-basket BSV change output exists on the transaction.
    pub fn list_cpfp_item_or_token_candidates_for_tx(
        &self,
        txid: &str,
    ) -> Result<Vec<UtxoRecord>, StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "WITH RECURSIVE chain(txid, depth) AS (
                    SELECT ?1, 0
                    UNION
                    SELECT lower(u.spent_by_txid), c.depth + 1
                    FROM chain c
                    JOIN utxos u ON lower(u.txid) = c.txid
                    LEFT JOIN transactions t ON lower(t.txid) = lower(u.spent_by_txid)
                    WHERE u.spent_by_txid IS NOT NULL
                      AND length(u.spent_by_txid) = 64
                      AND c.depth < 32
                      AND COALESCE(lower(t.status), '') NOT IN ('mined', 'invalidated', 'abandoned')
                )
                SELECT u.outpoint, u.txid, u.vout, u.satoshis, u.basket, u.state, u.is_change,
                       u.derivation_json, u.script_blob_hash, u.spent_by_txid
                FROM utxos u
                JOIN chain c ON lower(u.txid) = c.txid
                WHERE u.basket IN ('1sat', 'bntnft', 'bntft')
                  AND u.satoshis >= 1
                  AND u.state IN ('spendable', 'unconfirmed_change', 'quarantined')
                ORDER BY
                   c.depth ASC,
                   CASE u.basket WHEN '1sat' THEN 0 WHEN 'bntnft' THEN 1 ELSE 2 END,
                   CASE u.state WHEN 'quarantined' THEN 1 ELSE 0 END,
                   u.vout ASC",
            )?;
            let rows = stmt.query_map([&needle], |r| {
                let state_str: String = r.get(5)?;
                let is_change_i: i64 = r.get(6)?;
                Ok(UtxoRecord {
                    outpoint: r.get(0)?,
                    txid: r.get(1)?,
                    vout: r.get::<_, i64>(2)? as u32,
                    satoshis: r.get::<_, i64>(3)?.max(0) as u64,
                    basket: r.get(4)?,
                    state: UtxoState::parse(&state_str).unwrap_or(UtxoState::Spendable),
                    is_change: is_change_i != 0,
                    derivation_json: r.get(7)?,
                    script_blob_hash: r.get(8)?,
                    spent_by_txid: r.get(9)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Thaw a `quarantined` output back to `unconfirmed_change` specifically for a user-initiated
    /// CPFP fee-bump, refusing if the parent tx is mined, invalidated, double-spent, or permanently
    /// consensus-invalid.
    pub fn thaw_quarantined_utxo_for_cpfp(&self, outpoint: &str, now_ms: i64) -> Result<bool, StorageError> {
        let op = outpoint.trim();
        if op.is_empty() {
            return Ok(false);
        }
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, String, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT u.state, u.txid, t.status, t.failure_reason
                     FROM utxos u
                     LEFT JOIN transactions t ON lower(t.txid) = lower(u.txid)
                     WHERE u.outpoint = ?1",
                    [op],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((state, _txid, tx_status, failure_reason)) = row else {
                return Ok(false);
            };
            if state != "quarantined" {
                return Ok(false);
            }
            let st = tx_status.unwrap_or_default().to_ascii_lowercase();
            let reason = failure_reason.unwrap_or_default();
            if matches!(st.as_str(), "mined" | "invalidated" | "abandoned")
                || is_explicit_double_spend_reason(&reason)
                || is_definite_permanent_consensus_rejection(&reason)
            {
                return Ok(false);
            }
            let changed = tx.execute(
                "UPDATE utxos SET state = 'unconfirmed_change', updated_at_ms = ?1
                 WHERE outpoint = ?2 AND state = 'quarantined'",
                params![now_ms, op],
            )?;
            tx.commit()?;
            Ok(changed > 0)
        })
    }

    fn list_spendable_default_basket_utxos(&self, min_satoshis_exclusive: i64) -> Result<Vec<UtxoRecord>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT u.outpoint, u.txid, u.vout, u.satoshis, u.basket, u.state, u.is_change,
                        u.derivation_json, u.script_blob_hash, u.spent_by_txid
                 FROM utxos u
                 LEFT JOIN transactions t ON t.txid = u.txid
                 WHERE u.is_change = 1
                   AND u.basket = 'default'
                   AND u.state IN ('spendable', 'unconfirmed_change')
                   AND u.satoshis > ?1
                   AND COALESCE(t.status, 'mined') NOT IN ('proven_rejected', 'rejected', 'invalidated', 'abandoned', 'reorg_orphaned')
                 ORDER BY
                    CASE WHEN (t.raw_blob_hash IS NOT NULL OR t.beef_blob_hash IS NOT NULL) THEN 0 ELSE 1 END,
                    CASE
                        WHEN u.state = 'spendable' AND COALESCE(t.status, 'mined') = 'mined' THEN 0
                        WHEN COALESCE(t.status, '') = 'broadcast' THEN 1
                        WHEN u.state = 'spendable' THEN 2
                        ELSE 3
                    END,
                    u.satoshis DESC,
                    u.outpoint ASC",
            )?;
            let rows = stmt.query_map([min_satoshis_exclusive], |r| {
                let state_str: String = r.get(5)?;
                let is_change_i: i64 = r.get(6)?;
                Ok(UtxoRecord {
                    outpoint: r.get(0)?,
                    txid: r.get(1)?,
                    vout: r.get::<_, i64>(2)? as u32,
                    satoshis: r.get::<_, i64>(3)?.max(0) as u64,
                    basket: r.get(4)?,
                    state: UtxoState::parse(&state_str).unwrap_or(UtxoState::Spendable),
                    is_change: is_change_i != 0,
                    derivation_json: r.get(7)?,
                    script_blob_hash: r.get(8)?,
                    spent_by_txid: r.get(9)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// List spendable funding UTXOs along with their raw locking script bytes (if cached)
    /// and `created_at_ms`, for BRC-264/265 key-group selection, hygiene classification,
    /// and inbox sweep planning.
    pub fn list_spendable_funding_utxos_with_scripts(
        &self,
    ) -> Result<Vec<FundingUtxoWithScript>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT u.outpoint, u.txid, u.vout, u.satoshis, u.basket, u.state, u.is_change,
                        u.derivation_json, u.script_blob_hash, u.spent_by_txid, b.data, u.created_at_ms
                 FROM utxos u
                 LEFT JOIN transactions t ON t.txid = u.txid
                 LEFT JOIN blobs b ON b.sha256 = u.script_blob_hash
                 WHERE u.is_change = 1
                   AND u.basket = 'default'
                   AND u.state IN ('spendable', 'unconfirmed_change')
                   AND u.satoshis > 1
                   AND COALESCE(t.status, 'mined') NOT IN ('proven_rejected', 'rejected', 'invalidated', 'abandoned', 'reorg_orphaned')
                 ORDER BY
                    CASE WHEN (t.raw_blob_hash IS NOT NULL OR t.beef_blob_hash IS NOT NULL) THEN 0 ELSE 1 END,
                    CASE
                        WHEN u.state = 'spendable' AND COALESCE(t.status, 'mined') = 'mined' THEN 0
                        WHEN COALESCE(t.status, '') = 'broadcast' THEN 1
                        WHEN u.state = 'spendable' THEN 2
                        ELSE 3
                    END,
                    u.satoshis DESC,
                    u.outpoint ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let state_str: String = r.get(5)?;
                let is_change_i: i64 = r.get(6)?;
                let script: Option<Vec<u8>> = r.get(10)?;
                let created_at_ms: i64 = r.get(11)?;
                Ok((
                    UtxoRecord {
                        outpoint: r.get(0)?,
                        txid: r.get(1)?,
                        vout: r.get::<_, i64>(2)? as u32,
                        satoshis: r.get::<_, i64>(3)?.max(0) as u64,
                        basket: r.get(4)?,
                        state: UtxoState::parse(&state_str).unwrap_or(UtxoState::Spendable),
                        is_change: is_change_i != 0,
                        derivation_json: r.get(7)?,
                        script_blob_hash: r.get(8)?,
                        spent_by_txid: r.get(9)?,
                    },
                    script,
                    created_at_ms,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Atomically allocate the next monotonic hardened derivation index for a BRC-265 role
    /// (`receive_bills`, `vault_bills`, `change_bills`). Durably persisted before returning
    /// so no index is ever re-issued across restarts or dropped broadcasts.
    pub fn allocate_bill_index(&self, role: &str, _now_ms: i64) -> Result<u32, StorageError> {
        let meta_key = format!("brc265.next_index.{role}");
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current_meta: u32 = tx
                .query_row("SELECT value FROM meta WHERE key = ?1", [&meta_key], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            let max_recorded: Option<i64> = tx
                .query_row(
                    "SELECT MAX(derivation_index) FROM spending_keys WHERE role = ?1",
                    [role],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let next_idx = current_meta.max(
                max_recorded
                    .and_then(|m| u32::try_from(m.saturating_add(1)).ok())
                    .unwrap_or(0),
            );
            let after = next_idx.checked_add(1).ok_or_else(|| {
                StorageError::Conflict(format!("BRC-265 derivation index overflow for role {role}"))
            })?;
            tx.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                params![meta_key, after.to_string()],
            )?;
            tx.commit()?;
            Ok(next_idx)
        })
    }

    /// Durably register or advance a spending key's lifecycle state.
    /// Enforces BRC-264 §1 monotonicity: `spending`, `exposed`, and `retired` keys
    /// MUST NEVER transition back to `unused` or `assigned`.
    pub fn register_spending_key(
        &self,
        rec: &SpendingKeyRecord,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let pkh = rec.pub_key_hash.trim().to_ascii_lowercase();
        if pkh.len() != 40 {
            return Err(StorageError::InvalidInput("pub_key_hash must be 40-char hex".into()));
        }
        self.with_writer(|conn| {
            let existing: Option<String> = conn
                .query_row(
                    "SELECT lifecycle_state FROM spending_keys WHERE pub_key_hash = ?1",
                    [&pkh],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(prev) = existing.as_deref() {
                let prev_terminal_or_spent = matches!(prev, "spending" | "exposed" | "retired");
                let next_early = matches!(rec.lifecycle_state.as_str(), "unused" | "assigned");
                if prev_terminal_or_spent && next_early {
                    return Err(StorageError::Conflict(format!(
                        "BRC-264 violation: cannot regress spending key {pkh} from {prev} to {}",
                        rec.lifecycle_state
                    )));
                }
            }
            conn.execute(
                "INSERT INTO spending_keys (
                    pub_key_hash, lifecycle_state, hygiene_tier, provenance, role,
                    derivation_index, privacy_context, created_at_ms, updated_at_ms, retired_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(pub_key_hash) DO UPDATE SET
                    lifecycle_state = excluded.lifecycle_state,
                    hygiene_tier = excluded.hygiene_tier,
                    provenance = excluded.provenance,
                    role = COALESCE(spending_keys.role, excluded.role),
                    derivation_index = COALESCE(spending_keys.derivation_index, excluded.derivation_index),
                    privacy_context = COALESCE(excluded.privacy_context, spending_keys.privacy_context),
                    updated_at_ms = excluded.updated_at_ms,
                    retired_at_ms = COALESCE(spending_keys.retired_at_ms, excluded.retired_at_ms)",
                params![
                    pkh,
                    rec.lifecycle_state,
                    rec.hygiene_tier,
                    rec.provenance,
                    rec.role,
                    rec.derivation_index.map(i64::from),
                    rec.privacy_context,
                    if rec.created_at_ms > 0 { rec.created_at_ms } else { now_ms },
                    now_ms,
                    rec.retired_at_ms,
                ],
            )?;
            Ok(())
        })
    }

    /// Look up a spending key lifecycle record by its 40-char lowercase `pubKeyHash` hex.
    pub fn get_spending_key(
        &self,
        pub_key_hash: &str,
    ) -> Result<Option<SpendingKeyRecord>, StorageError> {
        let pkh = pub_key_hash.trim().to_ascii_lowercase();
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT pub_key_hash, lifecycle_state, hygiene_tier, provenance, role,
                            derivation_index, privacy_context, created_at_ms, updated_at_ms, retired_at_ms
                     FROM spending_keys WHERE pub_key_hash = ?1",
                    [&pkh],
                    |r| {
                        Ok(SpendingKeyRecord {
                            pub_key_hash: r.get(0)?,
                            lifecycle_state: r.get(1)?,
                            hygiene_tier: r.get(2)?,
                            provenance: r.get(3)?,
                            role: r.get(4)?,
                            derivation_index: r.get::<_, Option<i64>>(5)?.and_then(|v| u32::try_from(v).ok()),
                            privacy_context: r.get(6)?,
                            created_at_ms: r.get(7)?,
                            updated_at_ms: r.get(8)?,
                            retired_at_ms: r.get(9)?,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    /// List all tracked spending key lifecycle records.
    pub fn list_spending_keys(&self) -> Result<Vec<SpendingKeyRecord>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT pub_key_hash, lifecycle_state, hygiene_tier, provenance, role,
                        derivation_index, privacy_context, created_at_ms, updated_at_ms, retired_at_ms
                 FROM spending_keys ORDER BY created_at_ms ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(SpendingKeyRecord {
                    pub_key_hash: r.get(0)?,
                    lifecycle_state: r.get(1)?,
                    hygiene_tier: r.get(2)?,
                    provenance: r.get(3)?,
                    role: r.get(4)?,
                    derivation_index: r.get::<_, Option<i64>>(5)?.and_then(|v| u32::try_from(v).ok()),
                    privacy_context: r.get(6)?,
                    created_at_ms: r.get(7)?,
                    updated_at_ms: r.get(8)?,
                    retired_at_ms: r.get(9)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Record incoming funding to `pub_key_hash` per BRC-264 §1 & §4.3.
    /// If the key is already `spending`, `exposed`, or `retired`, transitions it to `exposed`
    /// (`tier2_exposed_p2pkh` / `exposed_onchain`) so the sweep engine isolates or quarantines it.
    /// Returns the resulting lifecycle state (`"funded"` or `"exposed"`).
    pub fn record_incoming_key_funding(
        &self,
        pub_key_hash: &str,
        hygiene_tier: &str,
        provenance: &str,
        role: Option<&str>,
        privacy_context: Option<&str>,
        now_ms: i64,
    ) -> Result<String, StorageError> {
        let pkh = pub_key_hash.trim().to_ascii_lowercase();
        if pkh.len() != 40 {
            return Err(StorageError::InvalidInput("pub_key_hash must be 40-char hex".into()));
        }
        self.with_writer(|conn| {
            let existing: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT lifecycle_state, hygiene_tier, provenance FROM spending_keys WHERE pub_key_hash = ?1",
                    [&pkh],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (next_state, next_tier, next_prov) = match existing {
                Some((prev_state, _, _))
                    if matches!(prev_state.as_str(), "spending" | "exposed" | "retired") =>
                {
                    ("exposed", "tier2_exposed_p2pkh", "exposed_onchain")
                }
                Some((prev_state, prev_tier, prev_prov)) if prev_state == "assigned" => {
                    if prev_tier == "tier0_self_hash_locked" && prev_prov == "unexposed_self" {
                        ("funded", "tier0_self_hash_locked", "unexposed_self")
                    } else {
                        ("funded", hygiene_tier, provenance)
                    }
                }
                _ => ("funded", hygiene_tier, provenance),
            };
            conn.execute(
                "INSERT INTO spending_keys (
                    pub_key_hash, lifecycle_state, hygiene_tier, provenance, role,
                    derivation_index, privacy_context, created_at_ms, updated_at_ms, retired_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?7, NULL)
                 ON CONFLICT(pub_key_hash) DO UPDATE SET
                    lifecycle_state = excluded.lifecycle_state,
                    hygiene_tier = excluded.hygiene_tier,
                    provenance = excluded.provenance,
                    role = COALESCE(spending_keys.role, excluded.role),
                    privacy_context = COALESCE(excluded.privacy_context, spending_keys.privacy_context),
                    updated_at_ms = excluded.updated_at_ms",
                params![pkh, next_state, next_tier, next_prov, role, privacy_context, now_ms],
            )?;
            Ok(next_state.to_string())
        })
    }

    /// Permanently retire one or more spending keys (BRC-264 §1 & §5.1).
    pub fn retire_spending_keys(
        &self,
        pub_key_hashes: &[String],
        now_ms: i64,
    ) -> Result<(), StorageError> {
        if pub_key_hashes.is_empty() {
            return Ok(());
        }
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for raw in pub_key_hashes {
                let pkh = raw.trim().to_ascii_lowercase();
                if pkh.len() != 40 {
                    continue;
                }
                tx.execute(
                    "INSERT INTO spending_keys (
                        pub_key_hash, lifecycle_state, hygiene_tier, provenance, role,
                        derivation_index, privacy_context, created_at_ms, updated_at_ms, retired_at_ms
                     ) VALUES (?1, 'retired', 'tier2_exposed_p2pkh', 'exposed_onchain', NULL, NULL, NULL, ?2, ?2, ?2)
                     ON CONFLICT(pub_key_hash) DO UPDATE SET
                        lifecycle_state = 'retired',
                        updated_at_ms = excluded.updated_at_ms,
                        retired_at_ms = COALESCE(spending_keys.retired_at_ms, excluded.retired_at_ms)",
                    params![pkh, now_ms],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Quarantine an output (e.g. `EXPOSED_DUST` on a retired key) so it is excluded from normal spends.
    pub fn quarantine_utxo(&self, outpoint: &str, now_ms: i64) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE utxos SET state = 'quarantined', lock_owner = NULL, lock_expires_at_ms = NULL, updated_at_ms = ?1
                 WHERE outpoint = ?2 AND state IN ('spendable', 'unconfirmed_change', 'reserved')",
                params![now_ms, outpoint],
            )?;
            Ok(())
        })
    }

    /// List all active (spendable / reserved / unconfirmed_change) UTXOs in a basket
    /// along with their optional raw locking script bytes (for BRC-100 `listOutputs`).
    pub fn list_utxos_by_basket(
        &self,
        basket: &str,
    ) -> Result<Vec<UtxoWithScript>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT u.outpoint, u.txid, u.vout, u.satoshis, u.basket, u.state, u.is_change,
                        u.derivation_json, u.script_blob_hash, u.spent_by_txid, b.data
                 FROM utxos u
                 LEFT JOIN blobs b ON b.sha256 = u.script_blob_hash
                 WHERE u.basket = ?1
                   AND u.state IN ('spendable', 'reserved', 'unconfirmed_change')
                 ORDER BY u.created_at_ms DESC, u.outpoint DESC",
            )?;
            let rows = stmt.query_map([basket], |r| {
                let state_str: String = r.get(5)?;
                let is_change_i: i64 = r.get(6)?;
                Ok((
                    UtxoRecord {
                        outpoint: r.get(0)?,
                        txid: r.get(1)?,
                        vout: r.get::<_, i64>(2)? as u32,
                        satoshis: r.get::<_, i64>(3)?.max(0) as u64,
                        basket: r.get(4)?,
                        state: UtxoState::parse(&state_str).unwrap_or(UtxoState::Spendable),
                        is_change: is_change_i != 0,
                        derivation_json: r.get(7)?,
                        script_blob_hash: r.get(8)?,
                        spent_by_txid: r.get(9)?,
                    },
                    r.get::<_, Option<Vec<u8>>>(10)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// List all UTXOs (including spent deploy outputs) in BNT/IPT baskets along with
    /// their optional raw locking script bytes so BNT snapshot discovery can recover
    /// deploy metadata and avoid resurrecting spent outputs from legacy ToolboxDb.
    pub fn list_all_bnt_basket_utxos(&self) -> Result<Vec<UtxoWithScript>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT u.outpoint, u.txid, u.vout, u.satoshis, u.basket, u.state, u.is_change,
                        u.derivation_json, u.script_blob_hash, u.spent_by_txid, b.data
                 FROM utxos u
                 LEFT JOIN blobs b ON b.sha256 = u.script_blob_hash AND b.byte_len <= 2097152
                 WHERE u.basket IN ('bntft', 'bntnft', 'iptft', 'iptnft', 'bnt')
                 ORDER BY u.created_at_ms DESC, u.outpoint DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                let state_str: String = r.get(5)?;
                let is_change_i: i64 = r.get(6)?;
                Ok((
                    UtxoRecord {
                        outpoint: r.get(0)?,
                        txid: r.get(1)?,
                        vout: r.get::<_, i64>(2)? as u32,
                        satoshis: r.get::<_, i64>(3)?.max(0) as u64,
                        basket: r.get(4)?,
                        state: UtxoState::parse(&state_str).unwrap_or(UtxoState::Spendable),
                        is_change: is_change_i != 0,
                        derivation_json: r.get(7)?,
                        script_blob_hash: r.get(8)?,
                        spent_by_txid: r.get(9)?,
                    },
                    r.get::<_, Option<Vec<u8>>>(10)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// True when this account store has any persisted wallet rows (including spent UTXOs
    /// or historical transactions). Used to distinguish an authoritative zero balance from an
    /// uninitialized store.
    pub fn has_wallet_state(&self) -> Result<bool, StorageError> {
        self.with_reader(|conn| {
            let has_utxos: i64 =
                conn.query_row("SELECT EXISTS(SELECT 1 FROM utxos LIMIT 1)", [], |r| r.get(0))?;
            if has_utxos != 0 {
                return Ok(true);
            }
            let has_txs: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM transactions LIMIT 1)",
                [],
                |r| r.get(0),
            )?;
            if has_txs != 0 {
                return Ok(true);
            }
            let has_act: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM activity_view LIMIT 1)",
                [],
                |r| r.get(0),
            )?;
            Ok(has_act != 0)
        })
    }

    /// True when this account store has any active (spendable / reserved / unconfirmed_change)
    /// UTXOs in any basket — including 0-sat token/item outputs.
    pub fn has_active_outputs(&self) -> Result<bool, StorageError> {
        self.with_reader(|conn| {
            let has: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM utxos WHERE state IN ('spendable', 'reserved', 'unconfirmed_change') LIMIT 1)",
                [],
                |r| r.get(0),
            )?;
            Ok(has != 0)
        })
    }

    /// True when this account store has at least one row in `utxos` (any state).
    /// Used by BRC-38 export to check whether `tables.outputs` is non-empty without
    /// parsing the full exported JSON document.
    pub fn has_any_outputs(&self) -> Result<bool, StorageError> {
        self.with_reader(|conn| {
            let has: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM utxos LIMIT 1)",
                [],
                |r| r.get(0),
            )?;
            Ok(has != 0)
        })
    }

    /// Txids of transactions that were signed/queued locally but never accepted/mined.
    pub fn list_unbroadcast_txids(&self) -> Result<Vec<String>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT txid FROM transactions
                 WHERE status IN ('draft', 'signed', 'queued')
                 ORDER BY created_at_ms ASC, txid ASC",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Void every unbroadcast transaction locally (BRC-249 displaced-holder handover):
    /// marks transactions `abandoned`, fails their `outbox` broadcast rows so nothing
    /// broadcasts them, and clears their pending `proof_requests`. Returns voided txids.
    pub fn void_unbroadcast_transactions(&self, now_ms: i64) -> Result<Vec<String>, StorageError> {
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut txids = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT txid FROM transactions WHERE status IN ('draft', 'signed', 'queued')",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                for row in rows {
                    txids.push(row?);
                }
            }
            for txid in &txids {
                tx.execute(
                    "UPDATE transactions SET status = 'abandoned', updated_at_ms = ?1 WHERE txid = ?2",
                    params![now_ms, txid],
                )?;
                tx.execute(
                    "UPDATE outbox SET status = 'failed', updated_at_ms = ?1 WHERE txid = ?2 AND status = 'queued'",
                    params![now_ms, txid],
                )?;
                tx.execute("DELETE FROM proof_requests WHERE txid = ?1", [txid])?;
                tx.execute(
                    "UPDATE activity_view SET status = 'failed' WHERE txid = ?1 AND status IN ('pending', 'queued', 'signed')",
                    [txid],
                )?;
            }
            tx.commit()?;
            Ok(txids)
        })
    }

    /// List all currently active (spendable / unconfirmed_change) outpoints so chain sync
    /// can probe and reconcile externally spent outputs directly against local storage.
    pub fn list_active_outpoints(&self) -> Result<Vec<(String, String, u32)>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT outpoint, txid, vout
                 FROM utxos
                 WHERE state IN ('spendable', 'unconfirmed_change')
                 ORDER BY updated_at_ms ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)? as u32))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Read a key from the per-account `meta` table.
    pub fn get_meta(&self, key: &str) -> Result<Option<String>, StorageError> {
        self.with_reader(|conn| {
            conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(Into::into)
        })
    }

    /// Write a key into the per-account `meta` table.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
            Ok(())
        })
    }

    /// List up to `limit` active (spendable / unconfirmed_change) outpoints starting strictly
    /// after the cursor stored under `cursor_key` in `meta`, wrapping around to the beginning
    /// so wallets with more active UTXOs than the probe batch eventually check every output.
    /// Callers advance `cursor_key` to the last actually-probed outpoint (so rate-limited
    /// responses retry from the right spot).
    pub fn list_active_outpoints_rotating(
        &self,
        cursor_key: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, u32)>, StorageError> {
        let cap = limit.max(1) as i64;
        self.with_reader(|conn| {
            let cursor: Option<String> = conn
                .query_row("SELECT value FROM meta WHERE key = ?1", [cursor_key], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?;
            let mut out: Vec<(String, String, u32)> = Vec::new();
            if let Some(after) = cursor.as_deref().filter(|s| !s.is_empty()) {
                let mut stmt = conn.prepare(
                    "SELECT outpoint, txid, vout
                     FROM utxos
                     WHERE state IN ('spendable', 'unconfirmed_change')
                       AND outpoint > ?1
                     ORDER BY outpoint ASC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![after, cap], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)? as u32,
                    ))
                })?;
                for row in rows {
                    out.push(row?);
                }
                let remaining = cap - out.len() as i64;
                if remaining > 0 {
                    let mut wrap_stmt = conn.prepare(
                        "SELECT outpoint, txid, vout
                         FROM utxos
                         WHERE state IN ('spendable', 'unconfirmed_change')
                           AND outpoint <= ?1
                         ORDER BY outpoint ASC
                         LIMIT ?2",
                    )?;
                    let wrap_rows = wrap_stmt.query_map(params![after, remaining], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)? as u32,
                        ))
                    })?;
                    for row in wrap_rows {
                        out.push(row?);
                    }
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT outpoint, txid, vout
                     FROM utxos
                     WHERE state IN ('spendable', 'unconfirmed_change')
                     ORDER BY outpoint ASC
                     LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![cap], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)? as u32,
                    ))
                })?;
                for row in rows {
                    out.push(row?);
                }
            }
            Ok(out)
        })
    }

    /// Mark an active/reserved outpoint as `spent` (e.g. when chain reconciliation confirms
    /// it was spent externally). Immediately removes it from spendable balance and item views.
    pub fn mark_outpoint_spent(
        &self,
        outpoint: &str,
        spent_by_txid: Option<&str>,
        now_ms: i64,
    ) -> Result<bool, StorageError> {
        self.with_writer(|conn| {
            let updated = conn.execute(
                "UPDATE utxos
                 SET state = 'spent',
                     spent_by_txid = COALESCE(spent_by_txid, ?1),
                     lock_owner = NULL,
                     lock_expires_at_ms = NULL,
                     updated_at_ms = ?2
                 WHERE outpoint = ?3
                   AND state != 'spent'",
                params![spent_by_txid, now_ms, outpoint],
            )?;
            Ok(updated > 0)
        })
    }

    /// Instant indexed balance breakdown (<1 ms; never scans scripts or blobs).
    pub fn balance_summary(&self) -> Result<BalanceBreakdown, StorageError> {
        self.with_reader(|conn| {
            let (spendable, spendable_count): (i64, i64) = conn.query_row(
                "SELECT COALESCE(SUM(satoshis), 0), COUNT(*)
                 FROM utxos
                 WHERE is_change = 1 AND basket = 'default' AND satoshis > 1 AND state = 'spendable'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let pending_change: i64 = conn.query_row(
                "SELECT COALESCE(SUM(satoshis), 0)
                 FROM utxos
                 WHERE is_change = 1 AND basket = 'default' AND satoshis > 1 AND state = 'unconfirmed_change'",
                [],
                |r| r.get(0),
            )?;
            let reserved: i64 = conn.query_row(
                "SELECT COALESCE(SUM(satoshis), 0)
                 FROM utxos
                 WHERE is_change = 1 AND basket = 'default' AND satoshis > 1 AND state = 'reserved'",
                [],
                |r| r.get(0),
            )?;
            let item_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM items i
                 JOIN utxos u ON u.outpoint = i.outpoint
                 WHERE u.state IN ('spendable', 'reserved', 'unconfirmed_change')",
                [],
                |r| r.get(0),
            )?;
            let (pending_ing_sats, pending_ing_count): (i64, i64) = conn
                .query_row(
                    "SELECT COALESCE(SUM(p.satoshis), 0), COUNT(*)
                     FROM pending_ingestion p
                     LEFT JOIN utxos u ON u.outpoint = p.outpoint
                     WHERE p.state != 'failed' AND u.outpoint IS NULL",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((0, 0));
            let spendable_u64 = spendable.max(0) as u64;
            let pending_u64 = pending_change.max(0) as u64;
            let reserved_u64 = reserved.max(0) as u64;
            Ok(BalanceBreakdown {
                spendable_sats: spendable_u64,
                pending_change_sats: pending_u64,
                displayed_sats: spendable_u64
                    .saturating_add(pending_u64)
                    .saturating_add(reserved_u64),
                spendable_utxo_count: spendable_count.max(0) as u64,
                item_count: item_count.max(0) as u64,
                pending_ingestion_sats: pending_ing_sats.max(0) as u64,
                pending_ingestion_count: pending_ing_count.max(0) as u64,
            })
        })
    }

    /// Strictly read-only balance summary from an existing `wallet.sqlite3` file without
    /// creating, migrating, or activating the account (used for read-only viewed accounts).
    pub fn balance_summary_readonly(path: &Path) -> Option<BalanceBreakdown> {
        if !path.is_file() {
            return None;
        }
        let conn = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(250));
        let has_rows: i64 = conn
            .query_row("SELECT (SELECT COUNT(*) FROM utxos) + (SELECT COUNT(*) FROM transactions)", [], |r| r.get(0))
            .ok()?;
        if has_rows <= 0 {
            return None;
        }
        let (spendable, spendable_count): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(satoshis), 0), COUNT(*) FROM utxos WHERE is_change = 1 AND basket = 'default' AND satoshis > 1 AND state = 'spendable'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?;
        let pending_change: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(satoshis), 0) FROM utxos WHERE is_change = 1 AND basket = 'default' AND satoshis > 1 AND state = 'unconfirmed_change'",
                [],
                |r| r.get(0),
            )
            .ok()?;
        let reserved: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(satoshis), 0) FROM utxos WHERE is_change = 1 AND basket = 'default' AND satoshis > 1 AND state = 'reserved'",
                [],
                |r| r.get(0),
            )
            .ok()?;
        let item_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM items i JOIN utxos u ON u.outpoint = i.outpoint WHERE u.state IN ('spendable', 'reserved', 'unconfirmed_change')",
                [],
                |r| r.get(0),
            )
            .ok()?;
        let (pending_ing_sats, pending_ing_count): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(p.satoshis), 0), COUNT(*)
                 FROM pending_ingestion p
                 LEFT JOIN utxos u ON u.outpoint = p.outpoint
                 WHERE p.state != 'failed' AND u.outpoint IS NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((0, 0));
        let spendable_u64 = spendable.max(0) as u64;
        let pending_u64 = pending_change.max(0) as u64;
        let reserved_u64 = reserved.max(0) as u64;
        Some(BalanceBreakdown {
            spendable_sats: spendable_u64,
            pending_change_sats: pending_u64,
            displayed_sats: spendable_u64
                .saturating_add(pending_u64)
                .saturating_add(reserved_u64),
            spendable_utxo_count: spendable_count.max(0) as u64,
            item_count: item_count.max(0) as u64,
            pending_ingestion_sats: pending_ing_sats.max(0) as u64,
            pending_ingestion_count: pending_ing_count.max(0) as u64,
        })
    }

    /// Enqueue a discovered receive-address output into `pending_ingestion` if it is not
    /// already present in `utxos` or `pending_ingestion`. Returns `true` if newly queued.
    pub fn enqueue_pending_ingestion(&self, rec: &PendingIngestionRecord) -> Result<bool, StorageError> {
        let txid_low = rec.txid.trim().to_ascii_lowercase();
        let outpoint = format!("{txid_low}.{}", rec.vout);
        self.with_writer(|conn| {
            let already_utxo: i64 = conn.query_row(
                "SELECT COUNT(*) FROM utxos WHERE outpoint = ?1",
                params![&outpoint],
                |r| r.get(0),
            )?;
            if already_utxo > 0 {
                return Ok(false);
            }
            let changed = conn.execute(
                "INSERT OR IGNORE INTO pending_ingestion
                 (outpoint, txid, vout, address, satoshis, derivation_json, state, attempts, last_error, next_retry_at_ms, discovered_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    &outpoint,
                    &txid_low,
                    rec.vout as i64,
                    rec.address.trim(),
                    rec.satoshis as i64,
                    &rec.derivation_json,
                    if rec.state.is_empty() { "discovered" } else { rec.state.as_str() },
                    rec.attempts as i64,
                    &rec.last_error,
                    rec.next_retry_at_ms,
                    rec.discovered_at_ms,
                    rec.updated_at_ms,
                ],
            )?;
            Ok(changed > 0)
        })
    }

    /// List due pending-ingestion rows (`state != 'failed'` and `next_retry_at_ms <= now_ms`)
    /// that are not already persisted in `utxos`.
    pub fn list_due_pending_ingestions(
        &self,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<PendingIngestionRecord>, StorageError> {
        let lim = limit.clamp(1, 200) as i64;
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT p.outpoint, p.txid, p.vout, p.address, p.satoshis, p.derivation_json,
                        p.state, p.attempts, p.last_error, p.next_retry_at_ms,
                        p.discovered_at_ms, p.updated_at_ms
                 FROM pending_ingestion p
                 LEFT JOIN utxos u ON u.outpoint = p.outpoint
                 WHERE p.state != 'failed'
                   AND p.next_retry_at_ms <= ?1
                   AND u.outpoint IS NULL
                 ORDER BY p.discovered_at_ms ASC, p.outpoint ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![now_ms, lim], |r| {
                Ok(PendingIngestionRecord {
                    outpoint: r.get(0)?,
                    txid: r.get(1)?,
                    vout: r.get::<_, i64>(2)?.max(0) as u32,
                    address: r.get(3)?,
                    satoshis: r.get::<_, i64>(4)?.max(0) as u64,
                    derivation_json: r.get(5)?,
                    state: r.get(6)?,
                    attempts: r.get::<_, i64>(7)?.max(0) as u32,
                    last_error: r.get(8)?,
                    next_retry_at_ms: r.get(9)?,
                    discovered_at_ms: r.get(10)?,
                    updated_at_ms: r.get(11)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Schedule a retry for a pending-ingestion row after a transient fetch/network error.
    pub fn mark_pending_ingestion_retry(
        &self,
        outpoint: &str,
        err: &str,
        next_retry_at_ms: i64,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE pending_ingestion
                 SET state = 'retry_wait',
                     attempts = attempts + 1,
                     last_error = ?2,
                     next_retry_at_ms = ?3,
                     updated_at_ms = ?4
                 WHERE outpoint = ?1",
                params![outpoint, err, next_retry_at_ms, now_ms],
            )?;
            Ok(())
        })
    }

    /// Permanently mark a pending-ingestion row as failed (verification mismatch or max retries).
    pub fn mark_pending_ingestion_failed(
        &self,
        outpoint: &str,
        err: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE pending_ingestion
                 SET state = 'failed',
                     attempts = attempts + 1,
                     last_error = ?2,
                     updated_at_ms = ?3
                 WHERE outpoint = ?1",
                params![outpoint, err, now_ms],
            )?;
            Ok(())
        })
    }

    /// Remove a pending-ingestion row once it has been verified and persisted into `utxos`.
    pub fn remove_pending_ingestion(&self, outpoint: &str) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "DELETE FROM pending_ingestion WHERE outpoint = ?1",
                params![outpoint],
            )?;
            Ok(())
        })
    }

    /// Return `(pending_ingestion_sats, pending_ingestion_count)` for active queued rows.
    pub fn pending_ingestion_totals(&self) -> Result<(u64, u64), StorageError> {
        self.with_reader(|conn| {
            let (sats, count): (i64, i64) = conn.query_row(
                "SELECT COALESCE(SUM(p.satoshis), 0), COUNT(*)
                 FROM pending_ingestion p
                 LEFT JOIN utxos u ON u.outpoint = p.outpoint
                 WHERE p.state != 'failed' AND u.outpoint IS NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((sats.max(0) as u64, count.max(0) as u64))
        })
    }

    /// Bounded keyset-paginated item catalog read (clamped to `MAX_PAGE_SLICE = 100`).
    pub fn read_items_page(
        &self,
        basket: &str,
        cursor: Option<(i64, &str)>,
        requested_limit: usize,
    ) -> Result<ItemCardPage, StorageError> {
        let limit = requested_limit.clamp(1, MAX_PAGE_SLICE) as i64;
        self.with_reader(|conn| {
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM items i
                 JOIN utxos u ON u.outpoint = i.outpoint
                 WHERE i.basket = ?1 AND u.state IN ('spendable', 'reserved', 'unconfirmed_change')",
                [basket],
                |r| r.get(0),
            )?;

            let mut rows_out = Vec::new();
            let fetch_limit = limit + 1;
            if let Some((sort_key, outpoint)) = cursor {
                let mut stmt = conn.prepare(
                    "SELECT i.outpoint, i.origin_outpoint, i.basket, i.authenticity_status,
                            i.authenticity_reason, i.verified_at_ms, i.issuer_key,
                            i.name, i.mime, i.art_blob_hash, i.sort_key
                     FROM items i
                     JOIN utxos u ON u.outpoint = i.outpoint
                     WHERE i.basket = ?1
                       AND u.state IN ('spendable', 'reserved', 'unconfirmed_change')
                       AND (i.sort_key < ?2 OR (i.sort_key = ?2 AND i.outpoint < ?3))
                     ORDER BY i.sort_key DESC, i.outpoint DESC
                     LIMIT ?4",
                )?;
                let iter = stmt.query_map(params![basket, sort_key, outpoint, fetch_limit], map_item_row)?;
                for row in iter {
                    rows_out.push(row?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT i.outpoint, i.origin_outpoint, i.basket, i.authenticity_status,
                            i.authenticity_reason, i.verified_at_ms, i.issuer_key,
                            i.name, i.mime, i.art_blob_hash, i.sort_key
                     FROM items i
                     JOIN utxos u ON u.outpoint = i.outpoint
                     WHERE i.basket = ?1
                       AND u.state IN ('spendable', 'reserved', 'unconfirmed_change')
                     ORDER BY i.sort_key DESC, i.outpoint DESC
                     LIMIT ?2",
                )?;
                let iter = stmt.query_map(params![basket, fetch_limit], map_item_row)?;
                for row in iter {
                    rows_out.push(row?);
                }
            }

            let has_more = rows_out.len() > limit as usize;
            if has_more {
                rows_out.truncate(limit as usize);
            }
            let next_cursor = if has_more {
                rows_out
                    .last()
                    .map(|last| (last.sort_key, last.outpoint.clone()))
            } else {
                None
            };
            Ok(ItemCardPage {
                items: rows_out,
                next_cursor,
                total: total.max(0) as u64,
            })
        })
    }

    /// Single-query bounded item catalog read for snapshot hydration (avoids repeating
    /// `SELECT COUNT(*)` JOINs across dozens of 100-row pages on heavy accounts).
    pub fn read_items_all_for_basket(
        &self,
        basket: &str,
        max_rows: usize,
    ) -> Result<(Vec<ItemCardRow>, u64), StorageError> {
        let limit = max_rows.clamp(1, 50_000) as i64;
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT i.outpoint, i.origin_outpoint, i.basket, i.authenticity_status,
                        i.authenticity_reason, i.verified_at_ms, i.issuer_key,
                        i.name, i.mime, i.art_blob_hash, i.sort_key
                 FROM items i
                 JOIN utxos u ON u.outpoint = i.outpoint
                 WHERE i.basket = ?1
                   AND u.state IN ('spendable', 'reserved', 'unconfirmed_change')
                 ORDER BY i.sort_key DESC, i.outpoint DESC
                 LIMIT ?2",
            )?;
            let mut rows_out = Vec::new();
            let iter = stmt.query_map(params![basket, limit], map_item_row)?;
            for row in iter {
                rows_out.push(row?);
            }
            let total: u64 = if (rows_out.len() as i64) < limit {
                rows_out.len() as u64
            } else {
                conn.query_row(
                    "SELECT COUNT(*) FROM items i
                     JOIN utxos u ON u.outpoint = i.outpoint
                     WHERE i.basket = ?1 AND u.state IN ('spendable', 'reserved', 'unconfirmed_change')",
                    [basket],
                    |r| r.get::<_, i64>(0),
                )?
                .max(0) as u64
            };
            Ok((rows_out, total))
        })
    }

    /// Bounded keyset-paginated Activity feed read (clamped to `MAX_PAGE_SLICE = 100`).
    pub fn read_activity_page(
        &self,
        cursor: Option<(i64, &str)>,
        requested_limit: usize,
    ) -> Result<ActivityPage, StorageError> {
        let limit = requested_limit.clamp(1, MAX_PAGE_SLICE) as i64;
        self.with_reader(|conn| {
            let total: i64 = conn.query_row("SELECT COUNT(*) FROM activity_view", [], |r| r.get(0))?;
            let mut rows_out = Vec::new();
            let fetch_limit = limit + 1;

            if let Some((sort_ts, act_id)) = cursor {
                let mut stmt = conn.prepare(
                    "SELECT activity_id, txid, kind, direction, satoshis, status,
                            title, counterparty, app_origin, sort_ts_ms
                     FROM activity_view
                     WHERE sort_ts_ms < ?1 OR (sort_ts_ms = ?1 AND activity_id < ?2)
                     ORDER BY sort_ts_ms DESC, activity_id DESC
                     LIMIT ?3",
                )?;
                let iter = stmt.query_map(params![sort_ts, act_id, fetch_limit], map_activity_row)?;
                for row in iter {
                    rows_out.push(row?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT activity_id, txid, kind, direction, satoshis, status,
                            title, counterparty, app_origin, sort_ts_ms
                     FROM activity_view
                     ORDER BY sort_ts_ms DESC, activity_id DESC
                     LIMIT ?1",
                )?;
                let iter = stmt.query_map(params![fetch_limit], map_activity_row)?;
                for row in iter {
                    rows_out.push(row?);
                }
            }

            let has_more = rows_out.len() > limit as usize;
            if has_more {
                rows_out.truncate(limit as usize);
            }
            let next_cursor = if has_more {
                rows_out
                    .last()
                    .map(|last| (last.sort_ts_ms, last.activity_id.clone()))
            } else {
                None
            };
            Ok(ActivityPage {
                rows: rows_out,
                next_cursor,
                total: total.max(0) as u64,
            })
        })
    }

    /// Fetch all `1sat`, `bsv21`, and `bnt` assets created or spent by the given transaction IDs.
    /// Used to enrich Activity rows (including older history items not in the first items page)
    /// with NFT names, origins, images, batch counts, and token amounts/symbols/icons.
    pub fn read_activity_tx_assets(
        &self,
        txids: &[String],
    ) -> Result<Vec<ActivityTxAsset>, StorageError> {
        let normalized: Vec<String> = txids
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        if normalized.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: std::collections::HashSet<String> = normalized.iter().cloned().collect();
        self.with_reader(|conn| {
            let mut out = Vec::new();
            for chunk in normalized.chunks(200) {
                let placeholders = (1..=chunk.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT u.txid, u.spent_by_txid, u.outpoint, u.basket, u.derivation_json,
                            COALESCE(i.origin_outpoint, u.outpoint),
                            COALESCE(i.name, ''),
                            COALESCE(i.mime, ''),
                            COALESCE(i.authenticity_status, 'unproven'),
                            i.art_blob_hash
                     FROM utxos u
                     LEFT JOIN items i ON i.outpoint = u.outpoint
                     WHERE u.basket IN ('1sat', 'bsv21', 'bnt', 'bntft', 'bntnft', 'iptft', 'iptnft')
                       AND (u.txid IN ({placeholders}) OR u.spent_by_txid IN ({placeholders}))
                     ORDER BY u.created_at_ms ASC, u.vout ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let params_refs: Vec<&dyn rusqlite::ToSql> =
                    chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
                let rows = stmt.query_map(params_refs.as_slice(), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, Option<String>>(9)?,
                    ))
                })?;
                for row in rows {
                    let (
                        created_txid,
                        spent_by_txid,
                        outpoint,
                        basket,
                        derivation_json,
                        origin_outpoint,
                        name,
                        mime,
                        authenticity_status,
                        art_blob_hash,
                    ) = row?;
                    let c_low = created_txid.trim().to_ascii_lowercase();
                    if wanted.contains(&c_low) {
                        out.push(ActivityTxAsset {
                            txid: c_low,
                            outpoint: outpoint.clone(),
                            origin_outpoint: origin_outpoint.clone(),
                            basket: basket.clone(),
                            role: "created".into(),
                            name: name.clone(),
                            mime: mime.clone(),
                            authenticity_status: authenticity_status.clone(),
                            art_blob_hash: art_blob_hash.clone(),
                            derivation_json: derivation_json.clone(),
                        });
                    }
                    if let Some(sp) = spent_by_txid {
                        let s_low = sp.trim().to_ascii_lowercase();
                        if wanted.contains(&s_low) {
                            out.push(ActivityTxAsset {
                                txid: s_low,
                                outpoint,
                                origin_outpoint,
                                basket,
                                role: "spent".into(),
                                name,
                                mime,
                                authenticity_status,
                                art_blob_hash,
                                derivation_json,
                            });
                        }
                    }
                }
            }
            Ok(out)
        })
    }

    /// Return true if any spendable or unconfirmed funding UTXO is missing `derivation_json`.
    pub fn has_unkeyed_funding_utxos(&self) -> Result<bool, StorageError> {
        self.with_reader(|conn| {
            let found: i64 = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM utxos
                    WHERE is_change = 1
                      AND state IN ('spendable', 'unconfirmed_change')
                      AND satoshis > 0
                      AND (derivation_json IS NULL OR TRIM(derivation_json) = '')
                )",
                [],
                |r| r.get(0),
            )?;
            Ok(found != 0)
        })
    }

    /// Backfill `derivation_json` on existing UTXOs whose `derivation_json` is NULL or blank.
    /// Never modifies state, balances, or already-keyed rows.
    pub fn backfill_utxo_derivations(
        &self,
        entries: &[(String, String)],
        now_ms: i64,
    ) -> Result<usize, StorageError> {
        if entries.is_empty() {
            return Ok(0);
        }
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut updated = 0usize;
            {
                let mut stmt = tx.prepare(
                    "UPDATE utxos
                     SET derivation_json = ?2, updated_at_ms = ?3
                     WHERE outpoint = ?1
                       AND (derivation_json IS NULL OR TRIM(derivation_json) = '')",
                )?;
                for (outpoint, deriv_json) in entries {
                    updated += stmt.execute(params![outpoint, deriv_json, now_ms])?;
                }
            }
            tx.commit()?;
            Ok(updated)
        })
    }

    /// Insert or update a UTXO row (used by chain ingest and bootstrap import).
    ///
    /// Preserves terminal and protected local states (`spent`, `double_spent`, `reserved`,
    /// and `quarantined`) so background chain/sync upserts can never clobber active spend
    /// reservations or quarantine flags back to spendable (HC-S06-02).
    pub fn upsert_utxo(&self, rec: &UtxoRecord, now_ms: i64) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO utxos (
                    outpoint, txid, vout, satoshis, basket, state, is_change,
                    derivation_json, script_blob_hash, spent_by_txid, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
                 ON CONFLICT(outpoint) DO UPDATE SET
                    state = CASE
                        WHEN utxos.state IN ('spent', 'double_spent', 'reserved', 'quarantined', 'reorg_orphaned') THEN utxos.state
                        ELSE excluded.state
                    END,
                    spent_by_txid = COALESCE(utxos.spent_by_txid, excluded.spent_by_txid),
                    derivation_json = COALESCE(excluded.derivation_json, utxos.derivation_json),
                    script_blob_hash = COALESCE(excluded.script_blob_hash, utxos.script_blob_hash),
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    rec.outpoint,
                    rec.txid,
                    rec.vout,
                    rec.satoshis as i64,
                    rec.basket,
                    rec.state.as_str(),
                    if rec.is_change { 1 } else { 0 },
                    rec.derivation_json,
                    rec.script_blob_hash,
                    rec.spent_by_txid,
                    now_ms,
                ],
            )?;
            Ok(())
        })
    }

    /// Insert or update an item catalog row.
    /// Enforces `proven-means-proven`: never downgrades `proven_brc150` back to `unproven`.
    pub fn upsert_item(&self, item: &ItemCardRow, now_ms: i64) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO items (
                    outpoint, origin_outpoint, basket, authenticity_status, authenticity_reason,
                    verified_at_ms, issuer_key, name, mime, art_blob_hash, sort_key, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(outpoint) DO UPDATE SET
                    authenticity_status = CASE
                        WHEN items.authenticity_status = 'proven_brc150' THEN 'proven_brc150'
                        ELSE excluded.authenticity_status
                    END,
                    authenticity_reason = CASE
                        WHEN items.authenticity_status = 'proven_brc150' THEN NULL
                        ELSE excluded.authenticity_reason
                    END,
                    verified_at_ms = COALESCE(items.verified_at_ms, excluded.verified_at_ms),
                    issuer_key = COALESCE(excluded.issuer_key, items.issuer_key),
                    name = CASE WHEN excluded.name != '' THEN excluded.name ELSE items.name END,
                    mime = CASE WHEN excluded.mime != '' THEN excluded.mime ELSE items.mime END,
                    art_blob_hash = COALESCE(excluded.art_blob_hash, items.art_blob_hash),
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    item.outpoint,
                    item.origin_outpoint,
                    item.basket,
                    item.authenticity_status,
                    item.authenticity_reason,
                    item.verified_at_ms.map(|v| v as i64),
                    item.issuer_key,
                    item.name,
                    item.mime,
                    item.art_blob_hash,
                    item.sort_key,
                    now_ms,
                ],
            )?;
            Ok(())
        })
    }

    /// Atomically reserve UTXOs for a spend intent (`BEGIN IMMEDIATE`).
    /// Expires stale reservations first; fails closed if any input is unavailable.
    pub fn reserve_utxos(
        &self,
        intent_id: &str,
        outpoints: &[String],
        now_ms: i64,
        ttl_ms: i64,
    ) -> Result<Vec<UtxoRecord>, StorageError> {
        if intent_id.trim().is_empty() || outpoints.is_empty() {
            return Err(StorageError::InvalidInput(
                "intent_id and outpoints must be non-empty".into(),
            ));
        }
        let expires_at = now_ms.saturating_add(ttl_ms.max(1_000));
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Release expired unsigned reservations only (never thaws quarantined/spent),
            // restoring each UTXO's true state from its creating transaction.
            Self::release_expired_reservations_in_tx(&tx, now_ms)?;

            struct ReservableRow {
                txid: String,
                vout: u32,
                satoshis: i64,
                basket: String,
                state: String,
                is_change: i64,
                derivation_json: Option<String>,
                script_blob_hash: Option<String>,
                lock_owner: Option<String>,
            }
            let mut reserved = Vec::with_capacity(outpoints.len());
            {
                let mut sel_stmt = tx.prepare_cached(
                    "SELECT txid, vout, satoshis, basket, state, is_change, derivation_json, script_blob_hash, lock_owner
                     FROM utxos WHERE outpoint = ?1",
                )?;
                let mut upd_stmt = tx.prepare_cached(
                    "UPDATE utxos
                     SET state = 'reserved', lock_owner = ?1, lock_expires_at_ms = ?2, updated_at_ms = ?3
                     WHERE outpoint = ?4",
                )?;
                for op in outpoints {
                    let row: Option<ReservableRow> = sel_stmt
                        .query_row([op], |r| {
                            Ok(ReservableRow {
                                txid: r.get(0)?,
                                vout: r.get(1)?,
                                satoshis: r.get(2)?,
                                basket: r.get(3)?,
                                state: r.get(4)?,
                                is_change: r.get(5)?,
                                derivation_json: r.get(6)?,
                                script_blob_hash: r.get(7)?,
                                lock_owner: r.get(8)?,
                            })
                        })
                        .optional()?;
                    let Some(row) = row else {
                        return Err(StorageError::Conflict(format!("utxo not found: {op}")));
                    };
                    if row.state != "spendable" && row.state != "unconfirmed_change" {
                        return Err(StorageError::Conflict(format!(
                            "utxo {op} is not reservable (state={}, owner={:?})",
                            row.state, row.lock_owner
                        )));
                    }
                    upd_stmt.execute(params![intent_id, expires_at, now_ms, op])?;
                    reserved.push(UtxoRecord {
                        outpoint: op.clone(),
                        txid: row.txid,
                        vout: row.vout,
                        satoshis: row.satoshis.max(0) as u64,
                        basket: row.basket,
                        state: UtxoState::Reserved,
                        is_change: row.is_change != 0,
                        derivation_json: row.derivation_json,
                        script_blob_hash: row.script_blob_hash,
                        spent_by_txid: None,
                    });
                }
            }
            tx.commit()?;
            Ok(reserved)
        })
    }

    /// Reap all expired unsigned UTXO reservations (`state = 'reserved'` with
    /// `lock_expires_at_ms <= now_ms`), restoring each UTXO to `'spendable'`,
    /// `'unconfirmed_change'`, or `'quarantined'` according to its creating tx status.
    pub fn release_expired_reservations(&self, now_ms: i64) -> Result<usize, StorageError> {
        let has_expired = self.with_reader(|conn| {
            let found: i64 = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM utxos
                    WHERE state = 'reserved'
                      AND lock_expires_at_ms IS NOT NULL
                      AND lock_expires_at_ms <= ?1
                    LIMIT 1
                )",
                [now_ms],
                |r| r.get(0),
            )?;
            Ok(found != 0)
        })?;
        if !has_expired {
            return Ok(0);
        }
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = Self::release_expired_reservations_in_tx(&tx, now_ms)?;
            tx.commit()?;
            Ok(changed)
        })
    }

    fn release_expired_reservations_in_tx(
        tx: &rusqlite::Transaction<'_>,
        now_ms: i64,
    ) -> Result<usize, rusqlite::Error> {
        tx.execute(
            "UPDATE utxos
             SET state = CASE
                     WHEN EXISTS (
                         SELECT 1 FROM transactions t
                         WHERE t.txid = utxos.txid
                           AND t.status IN ('proven_rejected', 'rejected', 'invalidated', 'abandoned')
                     ) THEN 'quarantined'
                     WHEN EXISTS (
                         SELECT 1 FROM transactions t
                         WHERE t.txid = utxos.txid
                           AND t.status = 'reorg_orphaned'
                     ) THEN 'reorg_orphaned'
                     WHEN is_change = 1 AND EXISTS (
                         SELECT 1 FROM transactions t
                         WHERE t.txid = utxos.txid
                           AND t.status IN ('draft', 'signed', 'nosend', 'queued', 'accepted', 'broadcast', 'seen')
                     ) THEN 'unconfirmed_change'
                     ELSE 'spendable'
                 END,
                 lock_owner = NULL,
                 lock_expires_at_ms = NULL,
                 updated_at_ms = ?1
             WHERE state = 'reserved'
               AND lock_expires_at_ms IS NOT NULL
               AND lock_expires_at_ms <= ?1",
            [now_ms],
        )
    }

    /// Release an unsigned reservation (only touches rows still locked by `intent_id`),
    /// restoring each UTXO's true state from its creating transaction.
    pub fn release_reservation(&self, intent_id: &str, now_ms: i64) -> Result<usize, StorageError> {
        self.with_writer(|conn| {
            let changed = conn.execute(
                "UPDATE utxos
                 SET state = CASE
                         WHEN EXISTS (
                             SELECT 1 FROM transactions t
                             WHERE t.txid = utxos.txid
                               AND t.status IN ('proven_rejected', 'rejected', 'invalidated', 'abandoned')
                         ) THEN 'quarantined'
                         WHEN EXISTS (
                             SELECT 1 FROM transactions t
                             WHERE t.txid = utxos.txid
                               AND t.status = 'reorg_orphaned'
                         ) THEN 'reorg_orphaned'
                         WHEN is_change = 1 AND EXISTS (
                             SELECT 1 FROM transactions t
                             WHERE t.txid = utxos.txid
                               AND t.status IN ('draft', 'signed', 'nosend', 'queued', 'accepted', 'broadcast', 'seen')
                         ) THEN 'unconfirmed_change'
                         ELSE 'spendable'
                     END,
                     lock_owner = NULL,
                     lock_expires_at_ms = NULL,
                     updated_at_ms = ?1
                 WHERE state = 'reserved' AND lock_owner = ?2",
                params![now_ms, intent_id],
            )?;
            Ok(changed)
        })
    }

    /// Atomic point-of-no-return commit for a signed transaction.
    /// Seals inputs as `spent`, inserts new outputs, writes `transactions(status='signed')`,
    /// updates `activity_view`, appends an immutable `facts` entry, and enqueues `outbox`.
    pub fn commit_signed_tx(&self, commit: &CommitSignedTx) -> Result<String, StorageError> {
        self.commit_signed_tx_with_options(commit, true, &[])
    }

    /// Atomic point-of-no-return commit with explicit `enqueue_broadcast` (`noSend` isolation,
    /// HC-S11-01) and optional `extra_spent_outpoints` (atomic custom-input sealing, HC-S11-06).
    ///
    /// When `enqueue_broadcast` is `false`, NO durable `broadcast` outbox row or proof polling
    /// request is created and the transaction is recorded with status `'nosend'`.
    /// Any `extra_spent_outpoints` present in local `utxos` are validated and sealed as `'spent'`
    /// inside the same `BEGIN IMMEDIATE` transaction (failing closed on conflict).
    pub fn commit_signed_tx_with_options(
        &self,
        commit: &CommitSignedTx,
        enqueue_broadcast: bool,
        extra_spent_outpoints: &[String],
    ) -> Result<String, StorageError> {
        self.with_writer(|conn| {
            // HC-S06-01: guarantee synchronous = FULL before point-of-no-return spend commits.
            conn.pragma_update(None, "synchronous", "FULL")?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

            let raw_hash = encode_hex(&sha256(&commit.raw_tx));
            let beef_hash = encode_hex(&sha256(&commit.atomic_beef));
            tx.execute(
                "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                 VALUES (?1, 'raw_tx', ?2, ?3, ?4)",
                params![raw_hash, commit.raw_tx.len() as i64, commit.raw_tx, commit.now_ms],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                 VALUES (?1, 'beef', ?2, ?3, ?4)",
                params![
                    beef_hash,
                    commit.atomic_beef.len() as i64,
                    commit.atomic_beef,
                    commit.now_ms
                ],
            )?;

            // Verify every spent input is owned by this reservation (or spendable), capture its
            // P2PKH pubKeyHash for BRC-264 durable retirement, and mark spent.
            let mut spent_pub_key_hashes: BTreeSet<String> = BTreeSet::new();
            let mut sealed_outpoints: BTreeSet<String> = BTreeSet::new();
            {
                let mut sel_script = tx.prepare_cached(
                    "SELECT b.data FROM utxos u
                     LEFT JOIN blobs b ON b.sha256 = u.script_blob_hash
                     WHERE u.outpoint = ?1",
                )?;
                let mut upd_spent = tx.prepare_cached(
                    "UPDATE utxos
                     SET state = 'spent', spent_by_txid = ?1, lock_owner = NULL,
                         lock_expires_at_ms = NULL, updated_at_ms = ?2
                     WHERE outpoint = ?3
                       AND (lock_owner = ?4 OR state IN ('spendable', 'unconfirmed_change'))",
                )?;
                for op in &commit.spent_outpoints {
                    let op_low = op.trim().to_ascii_lowercase();
                    sealed_outpoints.insert(op_low);
                    let script_opt: Option<Vec<u8>> = sel_script
                        .query_row([op], |r| r.get(0))
                        .optional()?
                        .flatten();
                    if let Some(script) = script_opt.as_deref() {
                        if let Some(pkh) = pub_key_hash_hex_from_p2pkh(script) {
                            spent_pub_key_hashes.insert(pkh);
                        }
                    }
                    let updated = upd_spent.execute(params![
                        commit.txid,
                        commit.now_ms,
                        op,
                        commit.intent_id
                    ])?;
                    if updated == 0 {
                        return Err(StorageError::Conflict(format!(
                            "cannot seal input {op}: not reserved by {}",
                            commit.intent_id
                        )));
                    }
                }
            }

            // HC-S11-06: Atomically validate and seal any locally tracked custom inputs inside
            // the same SQLite transaction before broadcast.
            for raw_op in extra_spent_outpoints {
                let op_low = raw_op.trim().to_ascii_lowercase();
                if op_low.is_empty() || !sealed_outpoints.insert(op_low.clone()) {
                    continue;
                }
                type ExistingUtxoRow = (String, String, Option<String>, Option<Vec<u8>>);
                let existing: Option<ExistingUtxoRow> = tx
                    .query_row(
                        "SELECT u.outpoint, u.state, u.lock_owner, b.data
                         FROM utxos u
                         LEFT JOIN blobs b ON b.sha256 = u.script_blob_hash
                         WHERE lower(u.outpoint) = ?1",
                        [&op_low],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                if let Some((stored_op, st, owner, script_opt)) = existing {
                    let allowed = owner.as_deref() == Some(commit.intent_id.as_str())
                        || matches!(st.as_str(), "spendable" | "unconfirmed_change");
                    if !allowed {
                        return Err(StorageError::Conflict(format!(
                            "cannot seal custom input {stored_op}: state is {st}"
                        )));
                    }
                    if let Some(script) = script_opt.as_deref() {
                        if let Some(pkh) = pub_key_hash_hex_from_p2pkh(script) {
                            spent_pub_key_hashes.insert(pkh);
                        }
                    }
                    tx.execute(
                        "UPDATE utxos
                         SET state = 'spent', spent_by_txid = ?1, lock_owner = NULL,
                             lock_expires_at_ms = NULL, updated_at_ms = ?2
                         WHERE outpoint = ?3",
                        params![commit.txid, commit.now_ms, stored_op],
                    )?;
                }
            }

            // BRC-264 §1.3 & §5.1: durably retire every spent input key BEFORE broadcast.
            if !spent_pub_key_hashes.is_empty() {
                let mut retire_stmt = tx.prepare_cached(
                    "INSERT INTO spending_keys (
                        pub_key_hash, lifecycle_state, hygiene_tier, provenance, role,
                        derivation_index, privacy_context, created_at_ms, updated_at_ms, retired_at_ms
                     ) VALUES (?1, 'retired', 'tier2_exposed_p2pkh', 'exposed_onchain', NULL, NULL, NULL, ?2, ?2, ?2)
                     ON CONFLICT(pub_key_hash) DO UPDATE SET
                        lifecycle_state = 'retired',
                        updated_at_ms = excluded.updated_at_ms,
                        retired_at_ms = COALESCE(spending_keys.retired_at_ms, excluded.retired_at_ms)",
                )?;
                for pkh in &spent_pub_key_hashes {
                    retire_stmt.execute(params![pkh, commit.now_ms])?;
                }
            }

            // Record transaction as 'signed' (or 'nosend' when broadcast is explicitly disabled).
            let initial_status = if enqueue_broadcast { "signed" } else { "nosend" };
            tx.execute(
                "INSERT INTO transactions (
                    txid, status, is_outgoing, satoshis, fee_sats, description,
                    raw_blob_hash, beef_blob_hash, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
                 ON CONFLICT(txid) DO UPDATE SET
                    status = CASE WHEN transactions.status = 'mined' THEN 'mined' ELSE excluded.status END,
                    raw_blob_hash = COALESCE(transactions.raw_blob_hash, excluded.raw_blob_hash),
                    beef_blob_hash = COALESCE(transactions.beef_blob_hash, excluded.beef_blob_hash),
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    commit.txid,
                    initial_status,
                    commit.net_satoshis,
                    commit.fee_sats as i64,
                    commit.description,
                    raw_hash,
                    beef_hash,
                    commit.now_ms,
                ],
            )?;

            // Insert new change / wallet outputs.
            for out in &commit.new_outputs {
                let script_hash = if let Some(script) = &out.script_bytes {
                    let h = encode_hex(&sha256(script));
                    tx.execute(
                        "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                         VALUES (?1, 'script', ?2, ?3, ?4)",
                        params![h, script.len() as i64, script, commit.now_ms],
                    )?;
                    Some(h)
                } else {
                    None
                };
                let outpoint = format!("{}.{}", commit.txid, out.vout);
                let state = if out.is_change {
                    UtxoState::UnconfirmedChange
                } else {
                    UtxoState::Spendable
                };
                tx.execute(
                    "INSERT OR REPLACE INTO utxos (
                        outpoint, txid, vout, satoshis, basket, state, is_change,
                        derivation_json, script_blob_hash, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        outpoint,
                        commit.txid,
                        out.vout,
                        out.satoshis as i64,
                        out.basket,
                        state.as_str(),
                        if out.is_change { 1 } else { 0 },
                        out.derivation_json,
                        script_hash,
                        commit.now_ms,
                    ],
                )?;
                // Advance newly funded output keys in spending_keys atomically.
                if let Some(script) = out.script_bytes.as_deref() {
                    if let Some(pkh) = pub_key_hash_hex_from_p2pkh(script) {
                        let parsed = out
                            .derivation_json
                            .as_deref()
                            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
                        let is_brc265 = parsed
                            .as_ref()
                            .and_then(|v| v.get("type"))
                            .and_then(|v| v.as_str())
                            == Some("brc265_bill");
                        let tier = if is_brc265 {
                            "tier0_self_hash_locked"
                        } else {
                            "tier1_counterparty_hash_locked"
                        };
                        let prov = if is_brc265 {
                            "unexposed_self"
                        } else {
                            "identity_rooted"
                        };
                        let role = parsed
                            .as_ref()
                            .and_then(|v| v.get("role"))
                            .and_then(|v| v.as_str())
                            .map(ToString::to_string);
                        let deriv_idx = parsed
                            .as_ref()
                            .and_then(|v| v.get("index"))
                            .and_then(|v| v.as_i64());
                        tx.execute(
                            "INSERT INTO spending_keys (
                                pub_key_hash, lifecycle_state, hygiene_tier, provenance, role,
                                derivation_index, privacy_context, created_at_ms, updated_at_ms, retired_at_ms
                             ) VALUES (?1, 'funded', ?2, ?3, ?4, ?5, NULL, ?6, ?6, NULL)
                             ON CONFLICT(pub_key_hash) DO UPDATE SET
                                lifecycle_state = CASE
                                    WHEN spending_keys.lifecycle_state IN ('spending', 'exposed', 'retired') THEN 'exposed'
                                    ELSE 'funded'
                                END,
                                hygiene_tier = CASE
                                    WHEN spending_keys.lifecycle_state IN ('spending', 'exposed', 'retired') THEN 'tier2_exposed_p2pkh'
                                    ELSE excluded.hygiene_tier
                                END,
                                provenance = CASE
                                    WHEN spending_keys.lifecycle_state IN ('spending', 'exposed', 'retired') THEN 'exposed_onchain'
                                    ELSE excluded.provenance
                                END,
                                role = COALESCE(spending_keys.role, excluded.role),
                                derivation_index = COALESCE(spending_keys.derivation_index, excluded.derivation_index),
                                updated_at_ms = excluded.updated_at_ms",
                            params![pkh, tier, prov, role, deriv_idx, commit.now_ms],
                        )?;
                    }
                }
            }

            // Update materialized Activity view atomically.
            let act_id = format!("tx:{}", commit.txid);
            tx.execute(
                "INSERT OR REPLACE INTO activity_view (
                    activity_id, txid, kind, direction, satoshis, status,
                    title, counterparty, app_origin, sort_ts_ms
                 ) VALUES (?1, ?2, ?3, 'out', ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    act_id,
                    commit.txid,
                    commit.kind,
                    commit.net_satoshis,
                    initial_status,
                    commit.description,
                    commit.counterparty,
                    commit.app_origin,
                    commit.now_ms,
                ],
            )?;

            // HC-S11-01: Never enqueue noSend transactions into durable broadcast outbox or
            // proof polling.
            if enqueue_broadcast {
                // Track lightweight proof request (no blob duplication).
                tx.execute(
                    "INSERT OR IGNORE INTO proof_requests (txid, state, attempts, next_retry_at_ms, notified, updated_at_ms)
                     VALUES (?1, 'pending', 0, ?2, 0, ?2)",
                    params![commit.txid, commit.now_ms],
                )?;

                // Enqueue durable broadcast job.
                let outbox_id = format!("broadcast:{}", commit.txid);
                tx.execute(
                    "INSERT OR IGNORE INTO outbox (id, kind, txid, payload_blob_hash, attempts, next_retry_at_ms, status, created_at_ms, updated_at_ms)
                     VALUES (?1, 'broadcast', ?2, ?3, 0, ?4, 'queued', ?4, ?4)",
                    params![outbox_id, commit.txid, beef_hash, commit.now_ms],
                )?;
            }

            // Append immutable content-addressed fact.
            let fact_body = serde_json::json!({
                "txid": commit.txid,
                "kind": commit.kind,
                "feeSats": commit.fee_sats,
                "spentOutpoints": commit.spent_outpoints,
                "beefHash": beef_hash,
            })
            .to_string();
            let fact_id = insert_fact_in_tx(&tx, "tx_signed", &commit.txid, &fact_body, commit.now_ms)?;

            tx.commit()?;
            Ok(fact_id)
        })
    }

    /// Mark a transaction SPV-mined, promote its unconfirmed change to spendable,
    /// store the BUMP once by hash, and immediately prune the retired proof request.
    pub fn mark_tx_mined(
        &self,
        txid: &str,
        block_height: u64,
        merkle_root: &str,
        bump_bytes: &[u8],
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let bump_hash = encode_hex(&sha256(bump_bytes));
            tx.execute(
                "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                 VALUES (?1, 'bump', ?2, ?3, ?4)",
                params![bump_hash, bump_bytes.len() as i64, bump_bytes, now_ms],
            )?;
            tx.execute(
                "UPDATE transactions
                 SET status = 'mined', block_height = ?1, merkle_root = ?2,
                     bump_blob_hash = ?3, failure_reason = NULL, updated_at_ms = ?4
                 WHERE txid = ?5",
                params![block_height as i64, merkle_root, bump_hash, now_ms, txid],
            )?;
            tx.execute(
                "UPDATE outbox
                 SET status = 'delivered', last_error = NULL, updated_at_ms = ?1
                 WHERE lower(txid) = lower(?2) AND kind = 'broadcast'",
                params![now_ms, txid],
            )?;
            tx.execute(
                "UPDATE utxos
                 SET state = 'spendable', updated_at_ms = ?1
                 WHERE txid = ?2 AND state IN ('unconfirmed_change', 'reorg_orphaned')",
                params![now_ms, txid],
            )?;
            tx.execute(
                "UPDATE activity_view SET status = 'mined' WHERE txid = ?1",
                [txid],
            )?;
            // Auto-prune proof_requests once mined — prevents multi-MB proof-req bloat forever.
            tx.execute("DELETE FROM proof_requests WHERE txid = ?1", [txid])?;

            // Any unconfirmed local ancestor spent by a mined transaction is necessarily on the
            // network; promote it to 'seen' (never 'mined' without its own BUMP, HC-S13-04) so
            // stale low-fee retry banners clear and proof polling picks up its own BUMP.
            let _ = propagate_seen_to_ancestors_in_tx(&tx, &txid.trim().to_ascii_lowercase(), &[], now_ms)?;

            let fact_body = serde_json::json!({
                "txid": txid,
                "blockHeight": block_height,
                "merkleRoot": merkle_root,
                "bumpHash": bump_hash,
            })
            .to_string();
            insert_fact_in_tx(&tx, "tx_mined", txid, &fact_body, now_ms)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Enqueue a lightweight background proof request for an unconfirmed transaction
    /// (e.g. an internalized BRC-29 payment/refund) so Lane 2 fetches its BUMP once mined
    /// and future spends prune its unconfirmed ancestry.
    pub fn enqueue_proof_request(&self, txid: &str, now_ms: i64) -> Result<bool, StorageError> {
        let key = txid.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Ok(false);
        }
        self.with_writer(|conn| {
            let is_terminal_or_proven: bool = conn
                .query_row(
                    "SELECT (lower(status) IN ('mined', 'invalidated', 'proven_rejected', 'rejected', 'abandoned')
                             OR (bump_blob_hash IS NOT NULL AND bump_blob_hash != ''))
                     FROM transactions WHERE lower(txid) = ?1",
                    [&key],
                    |r| Ok(r.get::<_, i64>(0)? != 0),
                )
                .optional()?
                .unwrap_or(false);
            if is_terminal_or_proven {
                return Ok(false);
            }
            let inserted = conn.execute(
                "INSERT OR IGNORE INTO proof_requests (txid, state, attempts, next_retry_at_ms, notified, updated_at_ms)
                 VALUES (?1, 'pending', 0, ?2, 0, ?2)",
                params![key, now_ms],
            )?;
            Ok(inserted > 0)
        })
    }

    /// Append an immutable fact (idempotent by SHA-256 content address).
    pub fn append_fact(
        &self,
        kind: &str,
        subject: &str,
        body_json: &str,
        now_ms: i64,
    ) -> Result<String, StorageError> {
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id = insert_fact_in_tx(&tx, kind, subject, body_json, now_ms)?;
            tx.commit()?;
            Ok(id)
        })
    }

    /// Merge remote facts by pure set union (`INSERT OR IGNORE`); returns count of newly added facts.
    pub fn merge_facts(&self, incoming: &[FactRecord]) -> Result<usize, StorageError> {
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut next_seq: i64 = tx.query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM facts",
                [],
                |r| r.get(0),
            )?;
            let mut added = 0usize;
            for fact in incoming {
                let changed = tx.execute(
                    "INSERT OR IGNORE INTO facts (fact_id, seq, kind, subject, body_json, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        fact.fact_id,
                        next_seq,
                        fact.kind,
                        fact.subject,
                        fact.body_json,
                        fact.created_at_ms,
                    ],
                )?;
                if changed > 0 {
                    added += 1;
                    next_seq += 1;
                }
            }
            tx.commit()?;
            Ok(added)
        })
    }

    /// Seal up to `max_facts` unsealed facts into one immutable, tamper-evident segment.
    pub fn seal_fact_segment(
        &self,
        max_facts: usize,
        now_ms: i64,
    ) -> Result<Option<(FactSegment, Vec<FactRecord>)>, StorageError> {
        let limit = max_facts.clamp(1, 2048) as i64;
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut facts = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT fact_id, kind, subject, body_json, created_at_ms
                     FROM facts WHERE segment_id IS NULL
                     ORDER BY seq ASC LIMIT ?1",
                )?;
                let iter = stmt.query_map([limit], |r| {
                    Ok(FactRecord {
                        fact_id: r.get(0)?,
                        kind: r.get(1)?,
                        subject: r.get(2)?,
                        body_json: r.get(3)?,
                        created_at_ms: r.get(4)?,
                    })
                })?;
                for row in iter {
                    facts.push(row?);
                }
            }
            if facts.is_empty() {
                return Ok(None);
            }
            let sorted_ids: BTreeSet<&str> = facts.iter().map(|f| f.fact_id.as_str()).collect();
            let mut root_input = Vec::new();
            for id in &sorted_ids {
                root_input.extend_from_slice(id.as_bytes());
                root_input.push(b'\n');
            }
            let root_hash = encode_hex(&sha256(&root_input));
            let segment_id = format!("seg-{}", &root_hash[..16]);

            tx.execute(
                "INSERT OR IGNORE INTO fact_segments (segment_id, root_hash, fact_count, sealed_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![segment_id, root_hash, facts.len() as i64, now_ms],
            )?;
            for f in &facts {
                tx.execute(
                    "UPDATE facts SET segment_id = ?1 WHERE fact_id = ?2",
                    params![segment_id, f.fact_id],
                )?;
            }
            tx.commit()?;
            Ok(Some((
                FactSegment {
                    segment_id,
                    root_hash,
                    fact_count: facts.len() as u64,
                    sealed_at_ms: now_ms,
                    uploaded_at_ms: None,
                },
                facts,
            )))
        })
    }

    /// List queued outbox entries ready for delivery.
    pub fn list_due_outbox(&self, now_ms: i64, limit: usize) -> Result<Vec<OutboxEntry>, StorageError> {
        self.list_due_outbox_inner(None, now_ms, limit)
    }

    /// List queued outbox entries of a specific `kind` ready for delivery (prevents
    /// non-broadcast rows from starving broadcast draining).
    pub fn list_due_outbox_by_kind(
        &self,
        kind: &str,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<OutboxEntry>, StorageError> {
        self.list_due_outbox_inner(Some(kind), now_ms, limit)
    }

    fn list_due_outbox_inner(
        &self,
        kind: Option<&str>,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<OutboxEntry>, StorageError> {
        let cap = limit.clamp(1, 100) as i64;
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(k) = kind {
                let mut stmt = conn.prepare(
                    "SELECT id, kind, txid, payload_blob_hash, attempts, status
                     FROM outbox
                     WHERE status = 'queued' AND kind = ?1 AND next_retry_at_ms <= ?2
                     ORDER BY next_retry_at_ms ASC LIMIT ?3",
                )?;
                for row in stmt.query_map(params![k, now_ms, cap], |r| {
                    Ok(OutboxEntry {
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        txid: r.get(2)?,
                        payload_blob_hash: r.get(3)?,
                        attempts: r.get::<_, i64>(4)?.max(0) as u32,
                        status: r.get(5)?,
                    })
                })? {
                    out.push(row?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, kind, txid, payload_blob_hash, attempts, status
                     FROM outbox
                     WHERE status = 'queued' AND next_retry_at_ms <= ?1
                     ORDER BY next_retry_at_ms ASC LIMIT ?2",
                )?;
                for row in stmt.query_map(params![now_ms, cap], |r| {
                    Ok(OutboxEntry {
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        txid: r.get(2)?,
                        payload_blob_hash: r.get(3)?,
                        attempts: r.get::<_, i64>(4)?.max(0) as u32,
                        status: r.get(5)?,
                    })
                })? {
                    out.push(row?);
                }
            }
            Ok(out)
        })
    }

    fn normalize_header_hex32(raw: &str, field: &str) -> Result<String, StorageError> {
        let norm = raw.trim().to_ascii_lowercase();
        if norm.len() != 64 || !norm.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(StorageError::InvalidInput(format!(
                "invalid 32-byte hex for {field}: {raw}"
            )));
        }
        Ok(norm)
    }

    /// Persist a PoW-verified block header in SQLite WAL.
    ///
    /// Refuses unanchored `INSERT OR REPLACE` overwrites (`HC-S13-01`): if a different
    /// header already exists at `header.height`, callers must prove a heavier anchored
    /// branch via [`Self::replace_headers_for_reorg`]. Also verifies `previous_hash`
    /// linkage against any already-stored adjacent parent (`height - 1`) or child (`height + 1`).
    pub fn put_verified_header(
        &self,
        header: &BlockHeaderRow,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let hash = Self::normalize_header_hex32(&header.hash, "header.hash")?;
        let previous_hash =
            Self::normalize_header_hex32(&header.previous_hash, "header.previous_hash")?;
        let merkle_root =
            Self::normalize_header_hex32(&header.merkle_root, "header.merkle_root")?;
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some((existing_hash, existing_mr)) = tx
                .query_row(
                    "SELECT hash, merkle_root FROM block_headers WHERE height = ?1",
                    [header.height as i64],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            {
                if existing_hash.eq_ignore_ascii_case(&hash)
                    && existing_mr.eq_ignore_ascii_case(&merkle_root)
                {
                    tx.commit()?;
                    return Ok(());
                }
                return Err(StorageError::Conflict(format!(
                    "refusing unanchored header overwrite at height {} (existing {}, candidate {})",
                    header.height, existing_hash, hash
                )));
            }
            if header.height > 0 {
                if let Some(parent_hash) = tx
                    .query_row(
                        "SELECT hash FROM block_headers WHERE height = ?1",
                        [(header.height - 1) as i64],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                {
                    if !parent_hash.eq_ignore_ascii_case(&previous_hash) {
                        return Err(StorageError::InvalidInput(format!(
                            "header at height {} previous_hash {} does not link to stored parent {}",
                            header.height, previous_hash, parent_hash
                        )));
                    }
                }
            }
            if let Some(child_prev) = tx
                .query_row(
                    "SELECT previous_hash FROM block_headers WHERE height = ?1",
                    [(header.height + 1) as i64],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                if !child_prev.eq_ignore_ascii_case(&hash) {
                    return Err(StorageError::InvalidInput(format!(
                        "header at height {} hash {} does not link to stored child previous_hash {}",
                        header.height, hash, child_prev
                    )));
                }
            }
            tx.execute(
                "INSERT INTO block_headers (
                    height, hash, version, previous_hash, merkle_root,
                    time, bits, nonce, verified_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    header.height as i64,
                    hash,
                    header.version as i64,
                    previous_hash,
                    merkle_root,
                    header.time as i64,
                    header.bits as i64,
                    header.nonce as i64,
                    now_ms,
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Atomically replace stored headers above `fork_height` with a verified heavier branch.
    /// Requires an already-stored anchor header at `fork_height` whose hash matches
    /// `branch[0].previous_hash`, and contiguous `previous_hash` linkage throughout `branch`.
    pub fn replace_headers_for_reorg(
        &self,
        fork_height: u64,
        branch: &[BlockHeaderRow],
        now_ms: i64,
    ) -> Result<usize, StorageError> {
        if branch.is_empty() {
            return Err(StorageError::InvalidInput(
                "reorg branch must not be empty".into(),
            ));
        }
        type NormalizedHeaderRow = (u64, String, u32, String, String, u32, u32, u32);
        let mut normalized: Vec<NormalizedHeaderRow> = Vec::with_capacity(branch.len());
        let mut expected_height = fork_height.saturating_add(1);
        let mut expected_prev: Option<String> = None;
        for hdr in branch {
            if hdr.height != expected_height {
                return Err(StorageError::InvalidInput(format!(
                    "non-contiguous reorg branch height: expected {expected_height}, got {}",
                    hdr.height
                )));
            }
            let hash = Self::normalize_header_hex32(&hdr.hash, "branch.hash")?;
            let prev = Self::normalize_header_hex32(&hdr.previous_hash, "branch.previous_hash")?;
            let mr = Self::normalize_header_hex32(&hdr.merkle_root, "branch.merkle_root")?;
            if let Some(ref exp_p) = expected_prev {
                if &prev != exp_p {
                    return Err(StorageError::InvalidInput(format!(
                        "broken previous_hash link in reorg branch at height {}",
                        hdr.height
                    )));
                }
            }
            expected_prev = Some(hash.clone());
            expected_height = expected_height.saturating_add(1);
            normalized.push((hdr.height, hash, hdr.version, prev, mr, hdr.time, hdr.bits, hdr.nonce));
        }

        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let anchor_hash: Option<String> = tx
                .query_row(
                    "SELECT hash FROM block_headers WHERE height = ?1",
                    [fork_height as i64],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(anchor_hash) = anchor_hash else {
                return Err(StorageError::InvalidInput(format!(
                    "unanchored reorg: missing stored header at fork height {fork_height}"
                )));
            };
            if !anchor_hash.eq_ignore_ascii_case(&normalized[0].3) {
                return Err(StorageError::InvalidInput(format!(
                    "unanchored reorg: branch[0].previous_hash {} != anchor hash {}",
                    normalized[0].3, anchor_hash
                )));
            }
            tx.execute(
                "DELETE FROM block_headers WHERE height > ?1",
                [fork_height as i64],
            )?;
            for (height, hash, version, prev, mr, time, bits, nonce) in &normalized {
                tx.execute(
                    "INSERT INTO block_headers (
                        height, hash, version, previous_hash, merkle_root,
                        time, bits, nonce, verified_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        *height as i64,
                        hash,
                        *version as i64,
                        prev,
                        mr,
                        *time as i64,
                        *bits as i64,
                        *nonce as i64,
                        now_ms,
                    ],
                )?;
            }
            tx.commit()?;
            Ok(normalized.len())
        })
    }

    /// List stored headers in `[min_height, max_height]` ordered by ascending height.
    pub fn list_headers_range(
        &self,
        min_height: u64,
        max_height: u64,
    ) -> Result<Vec<BlockHeaderRow>, StorageError> {
        if min_height > max_height {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT height, hash, version, previous_hash, merkle_root, time, bits, nonce
                 FROM block_headers
                 WHERE height >= ?1 AND height <= ?2
                 ORDER BY height ASC",
            )?;
            let mut out = Vec::new();
            for row in stmt.query_map(params![min_height as i64, max_height as i64], |r| {
                Ok(BlockHeaderRow {
                    height: r.get::<_, i64>(0)?.max(0) as u64,
                    hash: r.get(1)?,
                    version: r.get::<_, i64>(2)?.max(0) as u32,
                    previous_hash: r.get(3)?,
                    merkle_root: r.get(4)?,
                    time: r.get::<_, i64>(5)?.max(0) as u32,
                    bits: r.get::<_, i64>(6)?.max(0) as u32,
                    nonce: r.get::<_, i64>(7)?.max(0) as u32,
                })
            })? {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Read a cached PoW-verified header by height using the concurrent read pool.
    pub fn get_header(&self, height: u64) -> Result<Option<BlockHeaderRow>, StorageError> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT height, hash, version, previous_hash, merkle_root, time, bits, nonce
                     FROM block_headers WHERE height = ?1",
                    [height as i64],
                    |r| {
                        Ok(BlockHeaderRow {
                            height: r.get::<_, i64>(0)?.max(0) as u64,
                            hash: r.get(1)?,
                            version: r.get::<_, i64>(2)?.max(0) as u32,
                            previous_hash: r.get(3)?,
                            merkle_root: r.get(4)?,
                            time: r.get::<_, i64>(5)?.max(0) as u32,
                            bits: r.get::<_, i64>(6)?.max(0) as u32,
                            nonce: r.get::<_, i64>(7)?.max(0) as u32,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    pub fn latest_header_height(&self) -> Result<Option<u64>, StorageError> {
        self.with_reader(|conn| {
            let h: Option<i64> =
                conn.query_row("SELECT MAX(height) FROM block_headers", [], |r| r.get(0))?;
            Ok(h.map(|v| v.max(0) as u64))
        })
    }

    /// Store fetched BEEF or raw transaction bytes in cold blobs and link them on `transactions`.
    pub fn upsert_tx_blob(
        &self,
        txid: &str,
        kind: &str,
        bytes: &[u8],
        now_ms: i64,
    ) -> Result<String, StorageError> {
        let key = txid.trim().to_ascii_lowercase();
        let hash = encode_hex(&sha256(bytes));
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![hash, kind, bytes.len() as i64, bytes, now_ms],
            )?;
            let is_beef = kind == "beef";
            if is_beef {
                tx.execute(
                    "INSERT INTO transactions (txid, status, beef_blob_hash, created_at_ms, updated_at_ms)
                     VALUES (?1, 'cached', ?2, ?3, ?3)
                     ON CONFLICT(txid) DO UPDATE SET
                        beef_blob_hash = COALESCE(excluded.beef_blob_hash, transactions.beef_blob_hash),
                        updated_at_ms = excluded.updated_at_ms",
                    params![key, hash, now_ms],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO transactions (txid, status, raw_blob_hash, created_at_ms, updated_at_ms)
                     VALUES (?1, 'cached', ?2, ?3, ?3)
                     ON CONFLICT(txid) DO UPDATE SET
                        raw_blob_hash = COALESCE(excluded.raw_blob_hash, transactions.raw_blob_hash),
                        updated_at_ms = excluded.updated_at_ms",
                    params![key, hash, now_ms],
                )?;
            }
            tx.commit()?;
            Ok(hash)
        })
    }

    /// Batch-store fetched or compacted BEEF/raw transaction blobs in a single write transaction.
    pub fn upsert_tx_blobs_batch(
        &self,
        entries: &[(String, &str, Vec<u8>)],
        now_ms: i64,
    ) -> Result<(), StorageError> {
        if entries.is_empty() {
            return Ok(());
        }
        let hashed: Vec<(String, &str, String, &[u8])> = entries
            .iter()
            .map(|(txid, kind, bytes)| {
                (txid.trim().to_ascii_lowercase(), *kind, encode_hex(&sha256(bytes)), bytes.as_slice())
            })
            .collect();
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut blob_stmt = tx.prepare_cached(
                    "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                let mut beef_stmt = tx.prepare_cached(
                    "INSERT INTO transactions (txid, status, beef_blob_hash, created_at_ms, updated_at_ms)
                     VALUES (?1, 'cached', ?2, ?3, ?3)
                     ON CONFLICT(txid) DO UPDATE SET
                        beef_blob_hash = COALESCE(excluded.beef_blob_hash, transactions.beef_blob_hash),
                        updated_at_ms = excluded.updated_at_ms",
                )?;
                let mut raw_stmt = tx.prepare_cached(
                    "INSERT INTO transactions (txid, status, raw_blob_hash, created_at_ms, updated_at_ms)
                     VALUES (?1, 'cached', ?2, ?3, ?3)
                     ON CONFLICT(txid) DO UPDATE SET
                        raw_blob_hash = COALESCE(excluded.raw_blob_hash, transactions.raw_blob_hash),
                        updated_at_ms = excluded.updated_at_ms",
                )?;
                for (key, kind, hash, bytes) in &hashed {
                    blob_stmt.execute(params![hash, kind, bytes.len() as i64, *bytes, now_ms])?;
                    if *kind == "beef" {
                        beef_stmt.execute(params![key, hash, now_ms])?;
                    } else {
                        raw_stmt.execute(params![key, hash, now_ms])?;
                    }
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Record an incoming on-chain receive transaction in `transactions` and `activity_view`
    /// if no incoming (`direction = 'in'`) activity row already exists for `txid`.
    /// Self-sends keep both their outgoing `tx:<txid>` row and an incoming `tx:<txid>:in` row
    /// (matching JS `activityRecords.ts` direction folding).
    pub fn record_received_activity_if_missing(
        &self,
        txid: &str,
        satoshis: u64,
        title: &str,
        counterparty: Option<&str>,
        confirmed: bool,
        now_ms: i64,
    ) -> Result<bool, StorageError> {
        let key = txid.trim().to_ascii_lowercase();
        let status = if confirmed { "mined" } else { "unconfirmed" };
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO transactions (
                    txid, status, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, 0, ?3, 0, ?4, ?5, ?5)
                 ON CONFLICT(txid) DO UPDATE SET
                    status = CASE
                        WHEN transactions.status = 'cached' THEN excluded.status
                        ELSE transactions.status
                    END,
                    satoshis = CASE
                        WHEN transactions.is_outgoing = 0 AND transactions.satoshis = 0 THEN excluded.satoshis
                        ELSE transactions.satoshis
                    END,
                    description = CASE
                        WHEN transactions.description IS NULL OR TRIM(transactions.description) = '' THEN excluded.description
                        ELSE transactions.description
                    END,
                    updated_at_ms = excluded.updated_at_ms",
                params![key, status, satoshis as i64, title, now_ms],
            )?;
            let has_in: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM activity_view WHERE txid = ?1 AND direction = 'in')",
                    [&key],
                    |r| r.get::<_, i64>(0),
                )
                .map(|v| v != 0)?;
            if has_in {
                tx.commit()?;
                return Ok(false);
            }
            let base_id = format!("tx:{key}");
            let base_taken: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM activity_view WHERE activity_id = ?1)",
                    [&base_id],
                    |r| r.get::<_, i64>(0),
                )
                .map(|v| v != 0)?;
            let act_id = if base_taken {
                format!("tx:{key}:in")
            } else {
                base_id
            };
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO activity_view (
                    activity_id, txid, kind, direction, satoshis, status,
                    title, counterparty, app_origin, sort_ts_ms
                 ) VALUES (?1, ?2, 'receive', 'in', ?3, ?4, ?5, ?6, NULL, ?7)",
                params![act_id, key, satoshis as i64, status, title, counterparty, now_ms],
            )?;
            tx.commit()?;
            Ok(inserted > 0)
        })
    }

    /// Delete stale `proof_requests` rows belonging to terminal transactions
    /// (`mined`, `invalidated`, `proven_rejected`, `rejected`, `abandoned`).
    pub fn prune_terminal_proof_requests(&self) -> Result<usize, StorageError> {
        self.with_writer(|conn| {
            let deleted = conn.execute(
                "DELETE FROM proof_requests
                 WHERE lower(txid) IN (
                     SELECT lower(txid) FROM transactions
                     WHERE lower(status) IN ('mined', 'invalidated', 'proven_rejected', 'rejected', 'abandoned')
                 )",
                [],
            )?;
            Ok(deleted)
        })
    }

    /// List proof requests due for polling (Lane 2 proof monitor), excluding terminal transactions.
    pub fn list_due_proof_requests(
        &self,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<ProofRequestRow>, StorageError> {
        let cap = limit.clamp(1, 50) as i64;
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT p.txid, p.state, p.attempts, p.next_retry_at_ms
                 FROM proof_requests p
                 LEFT JOIN transactions t ON lower(t.txid) = lower(p.txid)
                 WHERE p.state != 'completed'
                   AND p.next_retry_at_ms <= ?1
                   AND COALESCE(lower(t.status), '') NOT IN ('mined', 'invalidated', 'proven_rejected', 'rejected', 'abandoned')
                 ORDER BY p.next_retry_at_ms ASC LIMIT ?2",
            )?;
            let mut out = Vec::new();
            for row in stmt.query_map(params![now_ms, cap], |r| {
                Ok(ProofRequestRow {
                    txid: r.get(0)?,
                    state: r.get(1)?,
                    attempts: r.get::<_, i64>(2)?.max(0) as u32,
                    next_retry_at_ms: r.get(3)?,
                })
            })? {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn bump_proof_request_retry(
        &self,
        txid: &str,
        next_retry_at_ms: i64,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE proof_requests
                 SET attempts = attempts + 1, next_retry_at_ms = ?1, updated_at_ms = ?2
                 WHERE txid = ?3",
                params![next_retry_at_ms, now_ms, txid],
            )?;
            Ok(())
        })
    }

    pub fn mark_outbox_delivered(&self, id: &str, now_ms: i64) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE outbox SET status = 'delivered', updated_at_ms = ?1 WHERE id = ?2",
                params![now_ms, id],
            )?;
            Ok(())
        })
    }

    pub fn bump_outbox_retry(
        &self,
        id: &str,
        next_retry_at_ms: i64,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE outbox
                 SET attempts = attempts + 1, next_retry_at_ms = ?1, last_tried_at_ms = ?2, updated_at_ms = ?2
                 WHERE id = ?3",
                params![next_retry_at_ms, now_ms, id],
            )?;
            Ok(())
        })
    }

    pub fn bump_outbox_retry_with_error(
        &self,
        id: &str,
        next_retry_at_ms: i64,
        last_error: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let truncated: String = last_error.trim().chars().take(240).collect();
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE outbox
                 SET attempts = attempts + 1, next_retry_at_ms = ?1, last_error = ?2, last_tried_at_ms = ?3, updated_at_ms = ?3
                 WHERE id = ?4",
                params![next_retry_at_ms, truncated, now_ms, id],
            )?;
            Ok(())
        })
    }

    /// Update transaction status without ever downgrading a `mined` transaction.
    pub fn update_tx_status(
        &self,
        txid: &str,
        status: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.update_tx_status_with_arc(txid, status, None, now_ms)
    }

    /// Update transaction status and optional ARC status without ever downgrading `mined`.
    ///
    /// When advancing to `seen`, delegates to [`Self::mark_tx_seen_with_ancestors`] so the
    /// transaction's broadcast outbox row is closed, stale failure reasons are cleared, and
    /// unconfirmed local ancestors (e.g. a low-fee parent accelerated by CPFP) advance to `seen`.
    pub fn update_tx_status_with_arc(
        &self,
        txid: &str,
        status: &str,
        arc_status: Option<&str>,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let normalized = if status.eq_ignore_ascii_case("rejected") {
            "proven_rejected"
        } else {
            status
        };
        if normalized.eq_ignore_ascii_case("seen") {
            let _ = self.mark_tx_seen_with_ancestors(txid, arc_status, &[], now_ms)?;
            return Ok(());
        }
        let is_pre_seen = !matches!(
            normalized.to_ascii_lowercase().as_str(),
            "mined" | "reorg_orphaned" | "invalidated" | "proven_rejected" | "abandoned"
        );
        self.with_writer(|conn| {
            if is_pre_seen {
                conn.execute(
                    "UPDATE transactions
                     SET status = CASE WHEN status IN ('mined', 'seen') THEN status ELSE ?1 END,
                         arc_status = CASE
                             WHEN upper(COALESCE(arc_status, '')) IN ('MINED', 'IMMUTABLE', 'SEEN_ON_NETWORK', 'SEEN_MULTIPLE_NODES', 'ACCEPTED_BY_NETWORK', 'STUMP_PROCESSING') THEN arc_status
                             ELSE COALESCE(?2, arc_status)
                         END,
                         updated_at_ms = ?3
                     WHERE txid = ?4",
                    params![normalized, arc_status, now_ms, txid],
                )?;
                conn.execute(
                    "UPDATE activity_view
                     SET status = CASE WHEN status IN ('mined', 'seen') THEN status ELSE ?1 END
                     WHERE txid = ?2",
                    params![normalized, txid],
                )?;
            } else {
                conn.execute(
                    "UPDATE transactions
                     SET status = CASE WHEN status = 'mined' THEN 'mined' ELSE ?1 END,
                         arc_status = COALESCE(?2, arc_status),
                         updated_at_ms = ?3
                     WHERE txid = ?4",
                    params![normalized, arc_status, now_ms, txid],
                )?;
                conn.execute(
                    "UPDATE activity_view
                     SET status = CASE WHEN status = 'mined' THEN 'mined' ELSE ?1 END
                     WHERE txid = ?2",
                    params![normalized, txid],
                )?;
            }
            Ok(())
        })
    }

    /// Mark `txid` as `seen` on the network, close its broadcast outbox row, clear stale
    /// retry errors, enqueue a BUMP proof request, and propagate `seen` (never `mined`)
    /// to unconfirmed local ancestors (via `utxos.spent_by_txid` and `extra_ancestor_txids`).
    ///
    /// Never downgrades `mined` and never promotes `invalidated`, double-spent, or permanently
    /// consensus-rejected transactions. Returns the number of ancestors promoted.
    pub fn mark_tx_seen_with_ancestors(
        &self,
        txid: &str,
        arc_status: Option<&str>,
        extra_ancestor_txids: &[String],
        now_ms: i64,
    ) -> Result<usize, StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Ok(0);
        }
        let arc_to_set = arc_status
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("SEEN_ON_NETWORK");
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT status, failure_reason FROM transactions WHERE lower(txid) = ?1",
                    [&needle],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((cur_status, cur_reason)) = current else {
                return Ok(0);
            };
            let st_low = cur_status.trim().to_ascii_lowercase();
            let reason_str = cur_reason.as_deref().unwrap_or("");
            if matches!(st_low.as_str(), "invalidated" | "abandoned")
                || (st_low == "proven_rejected"
                    && (is_explicit_double_spend_reason(reason_str)
                        || is_definite_permanent_consensus_rejection(reason_str)))
            {
                return Ok(0);
            }
            if st_low != "mined" {
                tx.execute(
                    "UPDATE transactions
                     SET status = 'seen',
                         arc_status = CASE WHEN upper(COALESCE(arc_status, '')) = 'MINED' THEN arc_status ELSE ?1 END,
                         failure_reason = NULL,
                         updated_at_ms = ?2
                     WHERE lower(txid) = ?3",
                    params![arc_to_set, now_ms, needle],
                )?;
                tx.execute(
                    "UPDATE activity_view
                     SET status = CASE WHEN status = 'mined' THEN 'mined' ELSE 'seen' END
                     WHERE lower(txid) = ?1",
                    [&needle],
                )?;
                tx.execute(
                    "UPDATE outbox
                     SET status = 'delivered', last_error = NULL, updated_at_ms = ?1
                     WHERE lower(txid) = ?2 AND kind = 'broadcast'",
                    params![now_ms, needle],
                )?;
                tx.execute(
                    "UPDATE utxos
                     SET state = 'unconfirmed_change', updated_at_ms = ?1
                     WHERE lower(txid) = ?2 AND state = 'quarantined'",
                    params![now_ms, needle],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO proof_requests (txid, state, attempts, next_retry_at_ms, notified, updated_at_ms)
                     VALUES (?1, 'pending', 0, ?2, 0, ?2)",
                    params![needle, now_ms],
                )?;
            } else {
                tx.execute(
                    "UPDATE outbox
                     SET status = 'delivered', last_error = NULL, updated_at_ms = ?1
                     WHERE lower(txid) = ?2 AND kind = 'broadcast'",
                    params![now_ms, needle],
                )?;
            }
            let promoted = propagate_seen_to_ancestors_in_tx(&tx, &needle, extra_ancestor_txids, now_ms)?;
            tx.commit()?;
            Ok(promoted)
        })
    }

    /// Return `Some((descendant_txid, status))` if any local descendant spending an output
    /// of `txid` (transitively via `utxos.spent_by_txid`) is already `seen` or `mined`.
    pub fn find_seen_or_mined_descendant(
        &self,
        txid: &str,
    ) -> Result<Option<(String, String)>, StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        self.with_reader(|conn| {
            conn.query_row(
                "WITH RECURSIVE desc_tx(txid, depth) AS (
                    SELECT lower(u.spent_by_txid), 1
                    FROM utxos u
                    WHERE lower(u.txid) = ?1
                      AND u.spent_by_txid IS NOT NULL
                      AND length(u.spent_by_txid) = 64
                      AND lower(u.spent_by_txid) != ?1
                    UNION
                    SELECT lower(u.spent_by_txid), d.depth + 1
                    FROM utxos u
                    JOIN desc_tx d ON lower(u.txid) = d.txid
                    WHERE d.depth < 32
                      AND u.spent_by_txid IS NOT NULL
                      AND length(u.spent_by_txid) = 64
                      AND lower(u.spent_by_txid) != ?1
                )
                SELECT lower(t.txid), lower(t.status)
                FROM desc_tx d
                JOIN transactions t ON lower(t.txid) = d.txid
                WHERE lower(t.status) IN ('seen', 'mined')
                   OR upper(COALESCE(t.arc_status, '')) IN ('SEEN_ON_NETWORK', 'MINED')
                LIMIT 1",
                [&needle],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(StorageError::from)
        })
    }

    /// Read the stored `failure_reason` for a transaction (if any).
    pub fn get_tx_failure_reason(&self, txid: &str) -> Result<Option<String>, StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        self.with_reader(|conn| {
            Ok(conn
                .query_row(
                    "SELECT failure_reason FROM transactions WHERE lower(txid) = ?1",
                    [&needle],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten())
        })
    }

    /// Batch-read `(status, failure_reason)` for a set of txids (used to detect
    /// permanently rejected ancestors inside a transaction's BEEF).
    pub fn list_tx_statuses_and_reasons(
        &self,
        txids: &[String],
    ) -> Result<std::collections::HashMap<String, (String, Option<String>)>, StorageError> {
        let mut out = std::collections::HashMap::new();
        let unique: Vec<String> = txids
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique.is_empty() {
            return Ok(out);
        }
        self.with_reader(|conn| {
            for chunk in unique.chunks(200) {
                let placeholders = (1..=chunk.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT lower(txid), status, failure_reason FROM transactions WHERE lower(txid) IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let params_vec: Vec<&dyn rusqlite::ToSql> =
                    chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
                for row in stmt.query_map(params_vec.as_slice(), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))
                })? {
                    let (id, st, reason) = row?;
                    out.insert(id, (st, reason));
                }
            }
            Ok(out)
        })
    }

    /// Mark an unconfirmed transaction `proven_rejected` because one of its unconfirmed
    /// ancestors is permanently rejected (e.g. `TX_INVALID` or `invalidated`).
    ///
    /// Never downgrades a `mined` transaction and NEVER releases or flags signed inputs
    /// (a signed transaction is final intent); only quarantines this transaction's own
    /// unconfirmed change outputs, fails queued broadcast outbox rows, and drops proof polling.
    pub fn mark_tx_blocked_by_rejected_ancestor(
        &self,
        txid: &str,
        ancestor_txid: &str,
        ancestor_reason: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let tx_needle = txid.trim().to_ascii_lowercase();
        let anc_short = &ancestor_txid.trim()[..ancestor_txid.trim().len().min(12)];
        let full_reason: String = format!("Blocked by rejected ancestor {anc_short}: {}", ancestor_reason.trim())
            .chars()
            .take(240)
            .collect();
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let is_mined: bool = tx
                .query_row(
                    "SELECT status = 'mined' FROM transactions WHERE lower(txid) = ?1",
                    [&tx_needle],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0)
                != 0;
            if is_mined {
                return Ok(());
            }
            tx.execute(
                "UPDATE transactions
                 SET status = 'proven_rejected',
                     arc_status = 'REJECTED',
                     failure_reason = ?1,
                     updated_at_ms = ?2
                 WHERE lower(txid) = ?3",
                params![full_reason, now_ms, tx_needle],
            )?;
            tx.execute(
                "UPDATE activity_view
                 SET status = CASE WHEN status = 'mined' THEN 'mined' ELSE 'proven_rejected' END
                 WHERE lower(txid) = ?1",
                [&tx_needle],
            )?;
            tx.execute(
                "UPDATE outbox
                 SET status = 'failed', last_error = ?1, last_tried_at_ms = ?2, updated_at_ms = ?2
                 WHERE lower(txid) = ?3 AND status IN ('queued', 'delivered')",
                params![full_reason, now_ms, tx_needle],
            )?;
            tx.execute("DELETE FROM proof_requests WHERE lower(txid) = ?1", [&tx_needle])?;
            tx.execute(
                "UPDATE utxos
                 SET state = 'quarantined',
                     lock_owner = NULL,
                     lock_expires_at_ms = NULL,
                     updated_at_ms = ?1
                 WHERE lower(txid) = ?2 AND state IN ('unconfirmed_change', 'spendable', 'reserved')",
                params![now_ms, tx_needle],
            )?;
            let fact_body = serde_json::json!({
                "txid": tx_needle,
                "status": "proven_rejected",
                "reason": full_reason,
                "rejectedAncestor": ancestor_txid.trim().to_ascii_lowercase(),
            })
            .to_string();
            insert_fact_in_tx(&tx, "tx_rejected", &tx_needle, &fact_body, now_ms)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Record that a broadcast (or rebroadcast) was accepted: update status without downgrading
    /// `mined`, clear stale `failure_reason`, un-quarantine change outputs belonging to this tx,
    /// and ensure a `proof_requests` row exists so settlement tracks it.
    pub fn mark_tx_broadcast_accepted(
        &self,
        txid: &str,
        arc_status: Option<&str>,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE transactions
                 SET status = CASE WHEN status IN ('mined', 'seen') THEN status ELSE 'accepted' END,
                     arc_status = CASE
                         WHEN upper(COALESCE(arc_status, '')) IN ('MINED', 'IMMUTABLE', 'SEEN_ON_NETWORK', 'SEEN_MULTIPLE_NODES', 'ACCEPTED_BY_NETWORK', 'STUMP_PROCESSING') THEN arc_status
                         ELSE COALESCE(?1, arc_status)
                     END,
                     failure_reason = CASE WHEN status IN ('mined', 'seen') THEN failure_reason ELSE NULL END,
                     updated_at_ms = ?2
                 WHERE lower(txid) = ?3",
                params![arc_status, now_ms, needle],
            )?;
            tx.execute(
                "UPDATE activity_view
                 SET status = CASE WHEN status IN ('mined', 'seen') THEN status ELSE 'accepted' END
                 WHERE lower(txid) = ?1",
                [&needle],
            )?;
            tx.execute(
                "UPDATE utxos
                 SET state = 'unconfirmed_change', updated_at_ms = ?1
                 WHERE lower(txid) = ?2 AND state = 'quarantined'",
                params![now_ms, needle],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO proof_requests (txid, state, attempts, next_retry_at_ms, notified, updated_at_ms)
                 VALUES (?1, 'pending', 0, ?2, 0, ?2)",
                params![needle, now_ms],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Record a proven rejection or confirmed double-spend invalidation.
    ///
    /// Automatic voiding & input flagging ONLY trigger when the transaction is confirmed
    /// double-spent (`conflict_txid`, `invalidated`, `DOUBLE_SPEND_ATTEMPTED`, `already spent`,
    /// or explicit conflicting outpoints). Conflicting inputs are flagged `double_spent` in
    /// `utxos`, the voided tx's unconfirmed change is quarantined, and non-conflicting inputs
    /// that only this voided tx tried to spend are released back to `spendable` when the
    /// node named the exact conflicting outpoint(s). A non-double-spend rejection never
    /// releases signed inputs (a signed tx is a signed tx).
    pub fn mark_tx_rejected(
        &self,
        txid: &str,
        status: &str,
        reason: &str,
        conflict_txid: Option<&str>,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.mark_tx_rejected_with_conflicts(txid, status, reason, conflict_txid, &[], now_ms)
    }

    /// Same as [`Self::mark_tx_rejected`] with optional conflicting input outpoints reported
    /// by the network (e.g. Arcade 466 `UTXO_SPENT: <txid>:<vout> utxo already spent by tx ...`).
    pub fn mark_tx_rejected_with_conflicts(
        &self,
        txid: &str,
        status: &str,
        reason: &str,
        conflict_txid: Option<&str>,
        conflict_outpoints: &[String],
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let tx_needle = txid.trim().to_ascii_lowercase();
        let clean_conflict = conflict_txid
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit()));
        let low_reason = reason.to_ascii_lowercase();
        let mut norm_outpoints: Vec<String> = conflict_outpoints
            .iter()
            .map(|op| op.trim().to_ascii_lowercase().replace([':', '.'], "_"))
            .filter(|op| {
                let bytes = op.as_bytes();
                bytes.len() >= 66
                    && bytes[..64].iter().all(|b| b.is_ascii_hexdigit())
                    && bytes[64] == b'_'
                    && bytes[65..].iter().all(|b| b.is_ascii_digit())
            })
            .collect();
        norm_outpoints.sort();
        norm_outpoints.dedup();
        let is_confirmed_double_spend = clean_conflict.is_some()
            || !norm_outpoints.is_empty()
            || status.eq_ignore_ascii_case("invalidated")
            || is_explicit_double_spend_reason(&low_reason);
        let is_definite_permanent_non_double_spend = !is_confirmed_double_spend
            && is_definite_permanent_consensus_rejection(&low_reason);
        let is_consensus_script_invalid = is_definite_permanent_non_double_spend
            || low_reason.contains("blocked by rejected ancestor");
        let should_quarantine_change = is_confirmed_double_spend || is_consensus_script_invalid;
        let norm_status = if is_confirmed_double_spend {
            "invalidated"
        } else {
            "proven_rejected"
        };
        let truncated_reason: String = reason.trim().chars().take(240).collect();
        let arc_status = if is_confirmed_double_spend {
            "DOUBLE_SPEND_ATTEMPTED"
        } else {
            "REJECTED"
        };
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let is_mined: bool = tx
                .query_row(
                    "SELECT status = 'mined' FROM transactions WHERE lower(txid) = ?1",
                    [&tx_needle],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0)
                != 0;
            if is_mined {
                return Ok(());
            }
            tx.execute(
                "UPDATE transactions
                 SET status = ?1,
                     arc_status = ?2,
                     failure_reason = ?3,
                     conflict_txid = COALESCE(?4, conflict_txid),
                     updated_at_ms = ?5
                 WHERE lower(txid) = ?6",
                params![norm_status, arc_status, truncated_reason, clean_conflict, now_ms, tx_needle],
            )?;
            tx.execute(
                "UPDATE activity_view
                 SET status = CASE WHEN status = 'mined' THEN 'mined' ELSE ?1 END
                 WHERE lower(txid) = ?2",
                params![norm_status, tx_needle],
            )?;
            tx.execute(
                "UPDATE outbox
                 SET status = 'failed', last_error = ?1, last_tried_at_ms = ?2, updated_at_ms = ?2
                 WHERE lower(txid) = ?3 AND status = 'queued'",
                params![truncated_reason, now_ms, tx_needle],
            )?;
            tx.execute("DELETE FROM proof_requests WHERE lower(txid) = ?1", [&tx_needle])?;
            if should_quarantine_change {
                tx.execute(
                    "UPDATE utxos
                     SET state = 'quarantined',
                         lock_owner = NULL,
                         lock_expires_at_ms = NULL,
                         updated_at_ms = ?1
                     WHERE lower(txid) = ?2 AND state IN ('unconfirmed_change', 'spendable', 'reserved', 'reorg_orphaned')",
                    params![now_ms, tx_needle],
                )?;
            }

            let mut flagged_double_spent: Vec<String> = Vec::new();
            let mut restored_non_conflicting: usize = 0;
            if is_confirmed_double_spend {
                // Automatic voiding & input flagging ONLY on confirmed double-spend.
                let spent_by_this: Vec<String> = {
                    let mut stmt = tx.prepare(
                        "SELECT outpoint FROM utxos WHERE lower(spent_by_txid) = ?1 AND state = 'spent'",
                    )?;
                    let mut rows = Vec::new();
                    for r in stmt.query_map([&tx_needle], |r| r.get::<_, String>(0))? {
                        rows.push(r?);
                    }
                    rows
                };
                let competing_tag = clean_conflict.as_deref().unwrap_or(&tx_needle);
                if !norm_outpoints.is_empty() {
                    let conflict_set: std::collections::HashSet<&str> =
                        norm_outpoints.iter().map(String::as_str).collect();
                    for op in &norm_outpoints {
                        let updated = tx.execute(
                            "UPDATE utxos
                             SET state = 'double_spent',
                                 spent_by_txid = ?1,
                                 lock_owner = NULL,
                                 lock_expires_at_ms = NULL,
                                 updated_at_ms = ?2
                             WHERE replace(replace(lower(outpoint), '.', '_'), ':', '_') = ?3",
                            params![competing_tag, now_ms, op],
                        )?;
                        if updated > 0 {
                            flagged_double_spent.push(op.clone());
                        }
                    }
                    // Release non-conflicting inputs that only this voided tx tried to spend.
                    for op in &spent_by_this {
                        let op_low = op.to_ascii_lowercase();
                        let op_canon = op_low.replace(['.', ':'], "_");
                        if !conflict_set.contains(op_canon.as_str()) {
                            restored_non_conflicting += Self::restore_sealed_input_in_tx(&tx, &op_low, now_ms)?;
                        }
                    }
                } else {
                    // Confirmed double-spend without specific outpoint: flag every input of
                    // the voided tx as double_spent so none can be accidentally re-spent.
                    for op in &spent_by_this {
                        let op_low = op.to_ascii_lowercase();
                        let updated = tx.execute(
                            "UPDATE utxos
                             SET state = 'double_spent',
                                 spent_by_txid = ?1,
                                 lock_owner = NULL,
                                 lock_expires_at_ms = NULL,
                                 updated_at_ms = ?2
                             WHERE lower(outpoint) = ?3",
                            params![competing_tag, now_ms, op_low],
                        )?;
                        if updated > 0 {
                            flagged_double_spent.push(op_low);
                        }
                    }
                }
            } else if is_definite_permanent_non_double_spend {
                // HC-S11-03 / HC-S06-04: Definite pre-broadcast or permanent consensus/script
                // rejection (non-double-spend): the tx can never confirm on chain, so restore
                // its sealed inputs automatically to their parent-appropriate state.
                let spent_by_this: Vec<String> = {
                    let mut stmt = tx.prepare(
                        "SELECT outpoint FROM utxos WHERE lower(spent_by_txid) = ?1 AND state = 'spent'",
                    )?;
                    let mut rows = Vec::new();
                    for r in stmt.query_map([&tx_needle], |r| r.get::<_, String>(0))? {
                        rows.push(r?);
                    }
                    rows
                };
                for op in &spent_by_this {
                    let op_low = op.to_ascii_lowercase();
                    restored_non_conflicting += Self::restore_sealed_input_in_tx(&tx, &op_low, now_ms)?;
                }
            }

            let fact_body = serde_json::json!({
                "txid": tx_needle,
                "status": norm_status,
                "reason": truncated_reason,
                "conflictTxid": clean_conflict,
                "doubleSpentOutpoints": flagged_double_spent,
                "restoredNonConflictingInputs": restored_non_conflicting,
            })
            .to_string();
            insert_fact_in_tx(&tx, "tx_rejected", &tx_needle, &fact_body, now_ms)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Revert a transaction ONLY after the caller has cryptographically verified locally
    /// that the transaction (or an unproven ancestor) is invalid (never for a signed valid tx,
    /// nor for mined/seen/double-spent rows). Marks the tx `proven_rejected`, fails queued
    /// outbox rows, quarantines any unconfirmed outputs created by this tx, and restores its
    /// sealed inputs via [`Self::restore_sealed_input_in_tx`].
    ///
    /// Returns `(restored_inputs, quarantined_outputs)`.
    pub fn revert_verifiably_invalid_tx(
        &self,
        txid: &str,
        validation_reason: &str,
        now_ms: i64,
    ) -> Result<(usize, usize), StorageError> {
        let tx_needle = txid.trim().to_ascii_lowercase();
        let reason_trimmed = validation_reason.trim();
        if reason_trimmed.is_empty() {
            return Err(StorageError::InvalidInput(
                "revert_verifiably_invalid_tx requires a concrete validation failure reason".into(),
            ));
        }
        let truncated_reason: String = reason_trimmed.chars().take(240).collect();
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, Option<i64>, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT lower(status), block_height, upper(COALESCE(arc_status, '')), conflict_txid
                     FROM transactions
                     WHERE lower(txid) = ?1",
                    [&tx_needle],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((st, block_height, arc_opt, conflict_opt)) = row else {
                return Err(StorageError::Conflict(format!(
                    "transaction {tx_needle} not found"
                )));
            };
            let arc_up = arc_opt.unwrap_or_default();
            if st == "mined"
                || block_height.is_some_and(|h| h > 0)
                || matches!(arc_up.as_str(), "MINED" | "IMMUTABLE")
            {
                return Err(StorageError::Conflict(
                    "Cannot revert a mined transaction.".into(),
                ));
            }
            if st == "seen"
                || matches!(
                    arc_up.as_str(),
                    "SEEN_ON_NETWORK" | "SEEN_MULTIPLE_NODES" | "ACCEPTED_BY_NETWORK"
                )
            {
                return Err(StorageError::Conflict(
                    "Cannot revert a transaction already seen on the network.".into(),
                ));
            }
            if st == "invalidated" || conflict_opt.is_some() {
                return Err(StorageError::Conflict(
                    "Cannot manually revert a double-spent transaction; it is voided automatically.".into(),
                ));
            }
            tx.execute(
                "UPDATE transactions
                 SET status = 'proven_rejected',
                     arc_status = 'REJECTED',
                     failure_reason = ?1,
                     updated_at_ms = ?2
                 WHERE lower(txid) = ?3",
                params![truncated_reason, now_ms, tx_needle],
            )?;
            tx.execute(
                "UPDATE activity_view
                 SET status = CASE WHEN status = 'mined' THEN 'mined' ELSE 'proven_rejected' END
                 WHERE lower(txid) = ?1",
                params![tx_needle],
            )?;
            tx.execute(
                "UPDATE outbox
                 SET status = 'failed', last_error = ?1, last_tried_at_ms = ?2, updated_at_ms = ?2
                 WHERE lower(txid) = ?3 AND status = 'queued'",
                params![truncated_reason, now_ms, tx_needle],
            )?;
            tx.execute("DELETE FROM proof_requests WHERE lower(txid) = ?1", [&tx_needle])?;
            let quarantined_outputs = tx.execute(
                "UPDATE utxos
                 SET state = 'quarantined',
                     lock_owner = NULL,
                     lock_expires_at_ms = NULL,
                     updated_at_ms = ?1
                 WHERE lower(txid) = ?2
                   AND state IN ('unconfirmed_change', 'spendable', 'reserved', 'reorg_orphaned')",
                params![now_ms, tx_needle],
            )?;
            let spent_by_this: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT outpoint FROM utxos WHERE lower(spent_by_txid) = ?1 AND state = 'spent'",
                )?;
                let mut rows = Vec::new();
                for r in stmt.query_map([&tx_needle], |r| r.get::<_, String>(0))? {
                    rows.push(r?);
                }
                rows
            };
            let mut restored_inputs = 0usize;
            for op in &spent_by_this {
                let op_low = op.to_ascii_lowercase();
                restored_inputs += Self::restore_sealed_input_in_tx(&tx, &op_low, now_ms)?;
            }
            let fact_body = serde_json::json!({
                "txid": tx_needle,
                "status": "proven_rejected",
                "reason": truncated_reason,
                "restoredInputs": restored_inputs,
                "quarantinedOutputs": quarantined_outputs,
            })
            .to_string();
            insert_fact_in_tx(&tx, "tx_reverted_invalid", &tx_needle, &fact_body, now_ms)?;
            tx.commit()?;
            Ok((restored_inputs, quarantined_outputs))
        })
    }

    fn restore_sealed_input_in_tx(
        tx: &rusqlite::Transaction<'_>,
        op_low: &str,
        now_ms: i64,
    ) -> Result<usize, rusqlite::Error> {
        tx.execute(
            "UPDATE utxos
             SET state = CASE
                     WHEN EXISTS (
                         SELECT 1 FROM transactions t
                         WHERE lower(t.txid) = lower(utxos.txid)
                           AND t.status IN ('proven_rejected', 'rejected', 'invalidated', 'abandoned')
                     ) THEN 'quarantined'
                     WHEN EXISTS (
                         SELECT 1 FROM transactions t
                         WHERE lower(t.txid) = lower(utxos.txid)
                           AND t.status = 'reorg_orphaned'
                     ) THEN 'reorg_orphaned'
                     WHEN is_change = 1 AND EXISTS (
                         SELECT 1 FROM transactions t
                         WHERE lower(t.txid) = lower(utxos.txid)
                           AND t.status IN ('draft', 'signed', 'nosend', 'queued', 'accepted', 'broadcast', 'seen')
                     ) THEN 'unconfirmed_change'
                     ELSE 'spendable'
                 END,
                 spent_by_txid = NULL,
                 lock_owner = NULL,
                 lock_expires_at_ms = NULL,
                 updated_at_ms = ?1
             WHERE lower(outpoint) = ?2 AND state = 'spent'",
            params![now_ms, op_low],
        )
    }

    /// List distinct txids of `cached` (unconfirmed incoming) transactions that currently
    /// hold `spendable` or `unconfirmed_change` UTXOs, so background/startup validation
    /// can quarantine any incoming tx whose ancestor is rejected or invalid.
    pub fn list_spendable_cached_txids(&self) -> Result<Vec<String>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT lower(u.txid)
                 FROM utxos u
                 JOIN transactions t ON lower(t.txid) = lower(u.txid)
                 WHERE t.status = 'cached'
                   AND u.state IN ('spendable', 'unconfirmed_change')",
            )?;
            let mut out = Vec::new();
            for r in stmt.query_map([], |r| r.get::<_, String>(0))? {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Quarantine outputs of an unconfirmed incoming (`cached`) transaction whose ancestor
    /// is rejected/invalidated or whose unproven script/signature failed local validation.
    pub fn quarantine_invalid_cached_tx(
        &self,
        txid: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<usize, StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        let truncated: String = reason.trim().chars().take(240).collect();
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let is_mined: bool = tx
                .query_row(
                    "SELECT status = 'mined' FROM transactions WHERE lower(txid) = ?1",
                    [&needle],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0)
                != 0;
            if is_mined {
                return Ok(0);
            }
            tx.execute(
                "UPDATE transactions
                 SET status = 'proven_rejected',
                     arc_status = COALESCE(arc_status, 'REJECTED'),
                     failure_reason = ?1,
                     updated_at_ms = ?2
                 WHERE lower(txid) = ?3 AND status = 'cached'",
                params![truncated, now_ms, needle],
            )?;
            let updated = tx.execute(
                "UPDATE utxos
                 SET state = 'quarantined',
                     lock_owner = NULL,
                     lock_expires_at_ms = NULL,
                     updated_at_ms = ?1
                 WHERE lower(txid) = ?2 AND state IN ('spendable', 'unconfirmed_change', 'reserved')",
                params![now_ms, needle],
            )?;
            tx.commit()?;
            Ok(updated)
        })
    }

    /// Transition a previously mined (or mempool) transaction to `reorg_orphaned` when header
    /// verification detects its block was replaced by a heavier chain: clears stale
    /// `bump_blob_hash` (HC-S13-02), marks the orphaned tx's own change/outputs non-spendable
    /// (`reorg_orphaned`, HC-S06-03), and re-queues proof/broadcast.
    pub fn mark_tx_orphaned(
        &self,
        txid: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StorageError> {
        let tx_needle = txid.trim().to_ascii_lowercase();
        let truncated_reason: String = reason.trim().chars().take(240).collect();
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let beef_hash: Option<String> = tx
                .query_row(
                    "SELECT beef_blob_hash FROM transactions WHERE lower(txid) = ?1",
                    [&tx_needle],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let changed = tx.execute(
                "UPDATE transactions
                 SET status = 'reorg_orphaned', block_height = NULL, merkle_root = NULL,
                     bump_blob_hash = NULL, failure_reason = ?1, updated_at_ms = ?2
                 WHERE lower(txid) = ?3 AND status IN ('mined', 'seen', 'accepted', 'broadcast')",
                params![truncated_reason, now_ms, tx_needle],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            // HC-S06-03: Mark the orphaned tx's own outputs/change non-spendable so coin
            // selection never builds on an orphaned block.
            tx.execute(
                "UPDATE utxos
                 SET state = 'reorg_orphaned',
                     lock_owner = NULL,
                     lock_expires_at_ms = NULL,
                     updated_at_ms = ?1
                 WHERE lower(txid) = ?2 AND state IN ('spendable', 'unconfirmed_change', 'reserved')",
                params![now_ms, tx_needle],
            )?;
            tx.execute(
                "UPDATE activity_view SET status = 'reorg_orphaned' WHERE lower(txid) = ?1",
                [&tx_needle],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO proof_requests (txid, state, attempts, next_retry_at_ms, notified, updated_at_ms)
                 VALUES (?1, 'pending', 0, ?2, 0, ?2)",
                params![tx_needle, now_ms],
            )?;
            if let Some(hash) = beef_hash.filter(|h| !h.trim().is_empty()) {
                let outbox_id = format!("broadcast:{tx_needle}");
                tx.execute(
                    "INSERT INTO outbox (id, kind, txid, payload_blob_hash, attempts, next_retry_at_ms, status, last_error, last_tried_at_ms, created_at_ms, updated_at_ms)
                     VALUES (?1, 'broadcast', ?2, ?3, 0, ?4, 'queued', ?5, NULL, ?4, ?4)
                     ON CONFLICT(id) DO UPDATE SET status = 'queued', next_retry_at_ms = ?4, last_error = ?5, updated_at_ms = ?4",
                    params![outbox_id, tx_needle, hash, now_ms, truncated_reason],
                )?;
            }
            let fact_body = serde_json::json!({
                "txid": tx_needle,
                "reason": truncated_reason,
            })
            .to_string();
            insert_fact_in_tx(&tx, "tx_orphaned", &tx_needle, &fact_body, now_ms)?;
            tx.commit()?;
            Ok(true)
        })
    }

    /// Batch-read confirmation status, cached BEEF byte length, and creation timestamp
    /// for a set of txids (used to prefer mined/small-BEEF UTXOs during coin selection
    /// and to decide when to probe for mined BUMPs during hydration).
    pub fn list_tx_funding_meta(
        &self,
        txids: &[String],
    ) -> Result<std::collections::HashMap<String, TxFundingMeta>, StorageError> {
        let mut out = std::collections::HashMap::new();
        let unique: Vec<String> = txids
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique.is_empty() {
            return Ok(out);
        }
        self.with_reader(|conn| {
            for chunk in unique.chunks(200) {
                let placeholders = (1..=chunk.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT t.txid,
                            (t.status = 'mined' OR (t.bump_blob_hash IS NOT NULL AND t.bump_blob_hash != '')) AS is_mined,
                            COALESCE(b.byte_len, 0) AS beef_byte_len,
                            t.created_at_ms,
                            (t.status IN ('proven_rejected', 'abandoned', 'reorg_orphaned', 'failed', 'double_spent')
                             OR upper(COALESCE(t.arc_status, '')) IN ('REJECTED', 'DOUBLE_SPEND_ATTEMPTED', 'INVALID')) AS is_rejected,
                            (t.status = 'queued') AS is_queued
                     FROM transactions t
                     LEFT JOIN blobs b ON b.sha256 = t.beef_blob_hash
                     WHERE lower(t.txid) IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let params_vec: Vec<&dyn rusqlite::ToSql> =
                    chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
                for row in stmt.query_map(params_vec.as_slice(), |r| {
                    let txid: String = r.get(0)?;
                    let is_mined: i64 = r.get(1)?;
                    let beef_len: i64 = r.get(2)?;
                    let created_at_ms: i64 = r.get(3)?;
                    let is_rejected: i64 = r.get(4)?;
                    let is_queued: i64 = r.get(5)?;
                    let mined = is_mined != 0;
                    Ok(TxFundingMeta {
                        txid: txid.to_ascii_lowercase(),
                        is_mined: mined,
                        beef_byte_len: beef_len.max(0) as usize,
                        created_at_ms,
                        is_rejected: !mined && is_rejected != 0,
                        is_queued: !mined && is_queued != 0,
                    })
                })? {
                    let meta = row?;
                    out.insert(meta.txid.clone(), meta);
                }
            }
            Ok(out)
        })
    }

    /// Batch-read transaction lifecycle + broadcast outbox retry diagnostics for a set of txids.
    pub fn list_tx_lifecycle_map(
        &self,
        txids: &[String],
    ) -> Result<std::collections::HashMap<String, TxLifecycleMeta>, StorageError> {
        let mut out = std::collections::HashMap::new();
        let unique: Vec<String> = txids
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique.is_empty() {
            return Ok(out);
        }
        self.with_reader(|conn| {
            for chunk in unique.chunks(200) {
                let placeholders = (1..=chunk.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT t.txid, t.status, t.arc_status, t.failure_reason, t.conflict_txid,
                            t.block_height, (t.beef_blob_hash IS NOT NULL AND t.beef_blob_hash != '') AS has_beef,
                            o.status, COALESCE(o.attempts, 0), o.next_retry_at_ms, o.last_error, o.last_tried_at_ms
                     FROM transactions t
                     LEFT JOIN outbox o ON o.txid = t.txid AND o.kind = 'broadcast'
                     WHERE lower(t.txid) IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let params_vec: Vec<&dyn rusqlite::ToSql> =
                    chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
                for row in stmt.query_map(params_vec.as_slice(), |r| {
                    let txid: String = r.get(0)?;
                    let block_height: Option<i64> = r.get(5)?;
                    let has_beef: i64 = r.get(6)?;
                    Ok(TxLifecycleMeta {
                        txid: txid.to_ascii_lowercase(),
                        status: r.get(1)?,
                        arc_status: r.get(2)?,
                        failure_reason: r.get(3)?,
                        conflict_txid: r.get(4)?,
                        double_spent_outpoints: Vec::new(),
                        block_height: block_height.and_then(|h| u64::try_from(h).ok()),
                        has_beef: has_beef != 0,
                        outbox_status: r.get(7)?,
                        outbox_attempts: r.get::<_, i64>(8)?.max(0) as u32,
                        outbox_next_retry_at_ms: r.get(9)?,
                        outbox_last_error: r.get(10)?,
                        outbox_last_tried_at_ms: r.get(11)?,
                    })
                })? {
                    let mut meta = row?;
                    let mut ds_ops: Vec<String> = Vec::new();
                    if let Some(ref c_txid) = meta.conflict_txid {
                        let mut ds_stmt = conn.prepare(
                            "SELECT outpoint FROM utxos WHERE state = 'double_spent' AND (lower(spent_by_txid) = ?1 OR lower(spent_by_txid) = ?2) ORDER BY outpoint ASC",
                        )?;
                        for r in ds_stmt.query_map(params![&meta.txid, c_txid.to_ascii_lowercase()], |r| r.get::<_, String>(0))? {
                            ds_ops.push(r?);
                        }
                    } else {
                        let mut ds_stmt = conn.prepare(
                            "SELECT outpoint FROM utxos WHERE state = 'double_spent' AND lower(spent_by_txid) = ?1 ORDER BY outpoint ASC",
                        )?;
                        for r in ds_stmt.query_map([&meta.txid], |r| r.get::<_, String>(0))? {
                            ds_ops.push(r?);
                        }
                    }
                    meta.double_spent_outpoints = ds_ops;
                    out.insert(meta.txid.clone(), meta);
                }
            }
            Ok(out)
        })
    }

    /// List unconfirmed outgoing/signed transactions due for an Arcade landing check.
    ///
    /// Respects broadcast outbox backoff (`status = 'queued' AND next_retry_at_ms > now_ms`)
    /// so Lane 2 never bypasses retry backoff or hammers fallback miners, and throttles old
    /// raw-only rows (no BEEF and no queued outbox row) to `raw_only_interval_ms` so legacy
    /// un-broadcastable transactions never starve real unconfirmed transactions.
    pub fn list_due_unconfirmed_landing_txids(
        &self,
        now_ms: i64,
        raw_only_interval_ms: i64,
        limit: usize,
    ) -> Result<Vec<String>, StorageError> {
        self.list_due_unconfirmed_landing_txids_prioritized(
            now_ms,
            2 * 60_000,
            0,
            raw_only_interval_ms,
            limit,
        )
    }

    /// Like [`Self::list_due_unconfirmed_landing_txids`], but prioritizes fresh sends
    /// (`created_at_ms > now_ms - fresh_window_ms`) ahead of older unconfirmed rows and
    /// throttles older rows (`created_at_ms <= now_ms - fresh_window_ms`) to
    /// `stale_interval_ms` so a fast landing poller checks fresh sends immediately
    /// without hammering Arcade for older stuck rows.
    pub fn list_due_unconfirmed_landing_txids_prioritized(
        &self,
        now_ms: i64,
        fresh_window_ms: i64,
        stale_interval_ms: i64,
        raw_only_interval_ms: i64,
        limit: usize,
    ) -> Result<Vec<String>, StorageError> {
        let cap = limit.clamp(1, 50) as i64;
        let raw_stale_cutoff_ms = now_ms.saturating_sub(raw_only_interval_ms.max(0));
        let fresh_cutoff_ms = now_ms.saturating_sub(fresh_window_ms.max(0));
        let stale_poll_cutoff_ms = now_ms.saturating_sub(stale_interval_ms.max(0));
        let throttle_older = if stale_interval_ms > 0 { 1i64 } else { 0i64 };
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT t.txid
                 FROM transactions t
                 LEFT JOIN outbox o ON o.id = 'broadcast:' || lower(t.txid)
                 WHERE t.status IN ('signed', 'queued', 'accepted', 'broadcast', 'unconfirmed', 'pending', 'reorg_orphaned')
                   AND NOT (COALESCE(o.status, '') = 'queued' AND COALESCE(o.next_retry_at_ms, 0) > ?1)
                   AND NOT (
                       (t.beef_blob_hash IS NULL OR t.beef_blob_hash = '')
                       AND COALESCE(o.status, '') != 'queued'
                       AND t.created_at_ms <= ?2
                       AND t.updated_at_ms > ?2
                   )
                   AND NOT (
                       ?5 = 1
                       AND t.created_at_ms <= ?3
                       AND t.updated_at_ms > ?4
                   )
                 ORDER BY CASE WHEN t.created_at_ms > ?3 THEN 0 ELSE 1 END ASC,
                          t.updated_at_ms ASC,
                          t.created_at_ms ASC
                 LIMIT ?6",
            )?;
            let mut out = Vec::new();
            for r in stmt.query_map(
                params![
                    now_ms,
                    raw_stale_cutoff_ms,
                    fresh_cutoff_ms,
                    stale_poll_cutoff_ms,
                    throttle_older,
                    cap
                ],
                |r| r.get::<_, String>(0),
            )? {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Check whether any input outpoint (`<txid>.<vout>`) of `subject_txid` is already marked
    /// spent by a *different* confirmed (`mined` with block height) transaction in local SQLite.
    /// Returns `Some((outpoint, mined_competing_txid))` on a proven local conflict.
    pub fn find_mined_input_conflict(
        &self,
        subject_txid: &str,
        outpoints: &[String],
    ) -> Result<Option<(String, String)>, StorageError> {
        if outpoints.is_empty() {
            return Ok(None);
        }
        let subject = subject_txid.trim().to_ascii_lowercase();
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT u.spent_by_txid
                 FROM utxos u
                 JOIN transactions t ON lower(t.txid) = lower(u.spent_by_txid)
                 WHERE lower(u.outpoint) = ?1
                   AND u.state IN ('spent', 'double_spent')
                   AND u.spent_by_txid IS NOT NULL
                   AND lower(u.spent_by_txid) != ?2
                   AND lower(t.status) = 'mined'
                   AND t.block_height IS NOT NULL
                 LIMIT 1",
            )?;
            for op in outpoints {
                let op_norm = op.trim().to_ascii_lowercase();
                if op_norm.is_empty() {
                    continue;
                }
                if let Some(competing) = stmt
                    .query_row(params![op_norm, subject], |r| r.get::<_, String>(0))
                    .optional()?
                {
                    return Ok(Some((op_norm, competing.to_ascii_lowercase())));
                }
            }
            Ok(None)
        })
    }

    /// List unconfirmed outgoing/signed transactions whose landing status should be checked on Arcade.
    pub fn list_unconfirmed_landing_txids(&self, limit: usize) -> Result<Vec<String>, StorageError> {
        let cap = limit.clamp(1, 50) as i64;
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT txid FROM transactions
                 WHERE status IN ('signed', 'queued', 'accepted', 'broadcast', 'unconfirmed', 'pending', 'reorg_orphaned')
                 ORDER BY updated_at_ms ASC, created_at_ms ASC LIMIT ?1",
            )?;
            let mut out = Vec::new();
            for r in stmt.query_map([cap], |r| r.get::<_, String>(0))? {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Bump `updated_at_ms` for an unconfirmed transaction after a neutral landing poll
    /// (`Unknown`) so round-robin polling rotates fairly across all older unconfirmed txs.
    pub fn touch_tx_updated_at(&self, txid: &str, now_ms: i64) -> Result<(), StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE transactions SET updated_at_ms = ?1 WHERE lower(txid) = ?2",
                params![now_ms, needle],
            )?;
            Ok(())
        })
    }

    /// List mined transactions with `block_height >= min_height` to detect header-chain reorgs.
    pub fn list_mined_txs_from_height(&self, min_height: u64) -> Result<Vec<(String, u64, String)>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT txid, block_height, COALESCE(merkle_root, '') FROM transactions
                 WHERE status = 'mined' AND block_height IS NOT NULL AND block_height >= ?1",
            )?;
            let mut out = Vec::new();
            for r in stmt.query_map([min_height as i64], |r| {
                let txid: String = r.get(0)?;
                let h: i64 = r.get(1)?;
                let mr: String = r.get(2)?;
                Ok((txid, h.max(0) as u64, mr))
            })? {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Queue or make immediately due a broadcast outbox row for `txid` when its signed BEEF exists.
    /// Never creates a new transaction and refuses mined or invalidated transactions.
    pub fn requeue_outbox_broadcast_now(
        &self,
        txid: &str,
        now_ms: i64,
    ) -> Result<Option<OutboxEntry>, StorageError> {
        let needle = txid.trim().to_ascii_lowercase();
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT status, beef_blob_hash FROM transactions WHERE lower(txid) = ?1",
                    [&needle],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((status, beef_hash)) = row else {
                return Ok(None);
            };
            let st_low = status.to_ascii_lowercase();
            if matches!(st_low.as_str(), "mined" | "seen" | "invalidated" | "abandoned") {
                return Ok(None);
            }
            let Some(hash) = beef_hash.filter(|h| !h.trim().is_empty()) else {
                return Ok(None);
            };
            let outbox_id = format!("broadcast:{needle}");
            tx.execute(
                "INSERT INTO outbox (id, kind, txid, payload_blob_hash, attempts, next_retry_at_ms, status, created_at_ms, updated_at_ms)
                 VALUES (?1, 'broadcast', ?2, ?3, 0, ?4, 'queued', ?4, ?4)
                 ON CONFLICT(id) DO UPDATE SET status = 'queued', next_retry_at_ms = ?4, updated_at_ms = ?4",
                params![outbox_id, needle, hash, now_ms],
            )?;
            let entry = tx.query_row(
                "SELECT id, kind, txid, payload_blob_hash, attempts, status FROM outbox WHERE id = ?1",
                [&outbox_id],
                |r| {
                    Ok(OutboxEntry {
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        txid: r.get(2)?,
                        payload_blob_hash: r.get(3)?,
                        attempts: r.get::<_, i64>(4)?.max(0) as u32,
                        status: r.get(5)?,
                    })
                },
            )?;
            tx.commit()?;
            Ok(Some(entry))
        })
    }

    /// List txids that have a signed BEEF and are eligible for safe broadcast retry.
    pub fn list_recoverable_broadcast_txids(&self, limit: usize) -> Result<Vec<String>, StorageError> {
        let cap = limit.clamp(1, 50) as i64;
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT t.txid
                 FROM transactions t
                 LEFT JOIN outbox o ON o.txid = t.txid AND o.kind = 'broadcast'
                 WHERE t.beef_blob_hash IS NOT NULL AND t.beef_blob_hash != ''
                   AND t.status NOT IN ('mined', 'invalidated', 'abandoned', 'seen')
                   AND (o.status = 'queued' OR t.status IN ('signed', 'queued', 'reorg_orphaned', 'proven_rejected', 'failed'))
                 ORDER BY t.updated_at_ms DESC LIMIT ?1",
            )?;
            let mut out = Vec::new();
            for r in stmt.query_map([cap], |r| r.get::<_, String>(0))? {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Remove a single clearable (failed / rejected / invalidated / abandoned / unsigned-failed) row from `activity_view`.
    pub fn delete_clearable_activity_row(&self, activity_id: &str) -> Result<bool, StorageError> {
        self.with_writer(|conn| {
            let deleted = conn.execute(
                "DELETE FROM activity_view
                 WHERE activity_id = ?1
                   AND lower(status) IN ('failed', 'rejected', 'proven_rejected', 'invalidated', 'abandoned', 'error')",
                [activity_id],
            )?;
            Ok(deleted > 0)
        })
    }

    /// Remove all clearable failed/invalidated/abandoned rows from `activity_view`.
    pub fn clear_all_clearable_failed_activity(&self) -> Result<(usize, usize), StorageError> {
        self.with_writer(|conn| {
            let removed = conn.execute(
                "DELETE FROM activity_view
                 WHERE lower(status) IN ('failed', 'rejected', 'proven_rejected', 'invalidated', 'abandoned', 'error')",
                [],
            )?;
            Ok((removed, 0))
        })
    }

    /// List held `1sat` items whose BRC-150 provenance is still `unproven` (Lane 3 worker).
    /// Never-locally-verified items scan first (hidden no-art items ahead of already-visible
    /// art-cached items, newest first within each group); previously attempted unproven items
    /// rotate round-robin by oldest `updated_at_ms` so no single failing item can deadlock the queue.
    pub fn list_unproven_items(&self, limit: usize) -> Result<Vec<ItemCardRow>, StorageError> {
        let cap = limit.clamp(1, 50) as i64;
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT i.outpoint, i.origin_outpoint, i.basket, i.authenticity_status,
                        i.authenticity_reason, i.verified_at_ms, i.issuer_key,
                        i.name, i.mime, i.art_blob_hash, i.sort_key
                 FROM items i
                 JOIN utxos u ON u.outpoint = i.outpoint
                 WHERE i.basket = '1sat'
                   AND i.authenticity_status != 'proven_brc150'
                   AND u.state IN ('spendable', 'reserved', 'unconfirmed_change')
                 ORDER BY
                   CASE WHEN i.authenticity_reason IS NULL OR i.authenticity_reason IN ('', 'pending', 'imported_brc38', 'overlay_hydrating', 'replayed_custody_journal') THEN 0 ELSE 1 END ASC,
                   CASE WHEN (i.authenticity_reason IS NULL OR i.authenticity_reason IN ('', 'pending', 'imported_brc38', 'overlay_hydrating', 'replayed_custody_journal')) AND i.art_blob_hash IS NULL THEN 0 ELSE 1 END ASC,
                   CASE WHEN i.authenticity_reason IS NULL OR i.authenticity_reason IN ('', 'pending', 'imported_brc38', 'overlay_hydrating', 'replayed_custody_journal') THEN -i.sort_key ELSE i.updated_at_ms END ASC,
                   i.sort_key DESC
                 LIMIT ?1",
            )?;
            let mut out = Vec::new();
            for row in stmt.query_map([cap], map_item_row)? {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Record an unsuccessful BRC-150 verification attempt so the item rotates to the back
    /// of the unproven queue instead of head-of-line blocking subsequent items.
    pub fn mark_item_brc150_attempted(
        &self,
        outpoint: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let trimmed = reason.trim();
        let stored_reason = if trimmed.is_empty() {
            "unproven"
        } else {
            trimmed
        };
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE items
                 SET authenticity_reason = ?1,
                     updated_at_ms = ?2
                 WHERE outpoint = ?3
                   AND authenticity_status != 'proven_brc150'",
                params![stored_reason, now_ms, outpoint],
            )?;
            Ok(())
        })
    }

    /// Attach extracted inscription artwork bytes to an existing item row without changing its
    /// authenticity status, persisting the blob in SQLite so future loads need zero network.
    pub fn attach_item_art_blob(
        &self,
        outpoint: &str,
        content_type: &str,
        art_bytes: &[u8],
        now_ms: i64,
    ) -> Result<bool, StorageError> {
        let base_ct = content_type
            .trim()
            .to_ascii_lowercase()
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if art_bytes.is_empty() || art_bytes.len() > 1_048_576 || !base_ct.starts_with("image/") {
            return Ok(false);
        }
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let h = encode_hex(&sha256(art_bytes));
            tx.execute(
                "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                 VALUES (?1, 'art', ?2, ?3, ?4)",
                params![h, art_bytes.len() as i64, art_bytes, now_ms],
            )?;
            let changed = tx.execute(
                "UPDATE items
                 SET art_blob_hash = COALESCE(art_blob_hash, ?1),
                     mime = CASE WHEN mime = '' OR mime = 'application/octet-stream' THEN ?2 ELSE mime END,
                     updated_at_ms = ?3
                 WHERE outpoint = ?4 AND art_blob_hash IS NULL",
                params![h, base_ct, now_ms, outpoint],
            )?;
            tx.commit()?;
            Ok(changed > 0)
        })
    }

    /// Upgrade an item to `proven_brc150` atomically after full cryptographic BRC-150 verification.
    #[allow(clippy::too_many_arguments)]
    pub fn mark_item_proven_brc150(
        &self,
        outpoint: &str,
        origin_outpoint: &str,
        content_type: &str,
        name: Option<&str>,
        issuer_key: Option<&str>,
        art_bytes: Option<&[u8]>,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let base_ct = content_type
                .trim()
                .to_ascii_lowercase()
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let is_image = base_ct.starts_with("image/");
            let art_hash = if let Some(bytes) = art_bytes.filter(|b| {
                if b.is_empty() {
                    return false;
                }
                if is_image {
                    return true;
                }
                if b.len() > 1_048_576 {
                    return false;
                }
                (base_ct == "model/gltf-binary" && b.starts_with(b"glTF"))
                    || base_ct == "model/gltf+json"
            }) {
                let h = encode_hex(&sha256(bytes));
                tx.execute(
                    "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                     VALUES (?1, 'art', ?2, ?3, ?4)",
                    params![h, bytes.len() as i64, bytes, now_ms],
                )?;
                Some(h)
            } else {
                None
            };
            tx.execute(
                "UPDATE items
                 SET origin_outpoint = ?1,
                     authenticity_status = 'proven_brc150',
                     authenticity_reason = NULL,
                     verified_at_ms = ?2,
                     mime = CASE WHEN ?3 != '' THEN ?3 ELSE mime END,
                     name = COALESCE(?4, name),
                     issuer_key = COALESCE(?5, issuer_key),
                     art_blob_hash = COALESCE(?6, art_blob_hash),
                     updated_at_ms = ?2
                 WHERE outpoint = ?7",
                params![
                    origin_outpoint,
                    now_ms,
                    content_type,
                    name,
                    issuer_key,
                    art_hash,
                    outpoint,
                ],
            )?;
            let fact_body = serde_json::json!({
                "outpoint": outpoint,
                "originOutpoint": origin_outpoint,
                "contentType": content_type,
                "artHash": art_hash,
            })
            .to_string();
            insert_fact_in_tx(&tx, "item_proven_brc150", outpoint, &fact_body, now_ms)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Export compact `proven_brc150` verdict outcomes for same-vault cross-device replication
    /// (never exports unproven rows or raw BEEF blobs).
    pub fn export_proven_items(&self) -> Result<Vec<ReplicatedProvenItem>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT outpoint, origin_outpoint, issuer_key, name, mime, COALESCE(verified_at_ms, updated_at_ms)
                 FROM items
                 WHERE authenticity_status = 'proven_brc150'
                 ORDER BY outpoint ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ReplicatedProvenItem {
                    outpoint: r.get(0)?,
                    origin_outpoint: r.get(1)?,
                    issuer_key: r.get(2)?,
                    name: r.get(3)?,
                    mime: r.get(4)?,
                    verified_at_ms: r.get(5)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Apply vault-authenticated `proven_brc150` verdicts from another device of the same vault
    /// so this device skips redundant BRC-150 re-validation. Monotonic: never downgrades an
    /// already-proven item and preserves richer local display fields.
    pub fn apply_replicated_proven_items(
        &self,
        incoming: &[ReplicatedProvenItem],
        now_ms: i64,
    ) -> Result<usize, StorageError> {
        if incoming.is_empty() {
            return Ok(0);
        }
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut upgraded = 0usize;
            for item in incoming {
                let outpoint = item.outpoint.trim().to_ascii_lowercase().replace('_', ".");
                let origin = item.origin_outpoint.trim().to_ascii_lowercase();
                if outpoint.is_empty() || origin.is_empty() {
                    continue;
                }
                let verified_at = if item.verified_at_ms > 0 { item.verified_at_ms } else { now_ms };
                let changed = tx.execute(
                    "UPDATE items
                     SET origin_outpoint = CASE
                             WHEN authenticity_status != 'proven_brc150' OR origin_outpoint = outpoint THEN ?1
                             ELSE origin_outpoint
                         END,
                         authenticity_status = 'proven_brc150',
                         authenticity_reason = CASE
                             WHEN authenticity_status = 'proven_brc150' THEN authenticity_reason
                             ELSE 'verified_on_sibling_device'
                         END,
                         verified_at_ms = COALESCE(verified_at_ms, ?2),
                         issuer_key = COALESCE(issuer_key, ?3),
                         name = CASE WHEN name = '' AND ?4 != '' THEN ?4 ELSE name END,
                         mime = CASE WHEN mime = '' AND ?5 != '' THEN ?5 ELSE mime END,
                         updated_at_ms = ?6
                     WHERE outpoint = ?7 AND authenticity_status != 'proven_brc150'",
                    params![
                        origin,
                        verified_at,
                        item.issuer_key.as_deref().filter(|s| !s.trim().is_empty()),
                        item.name.trim(),
                        item.mime.trim(),
                        now_ms,
                        outpoint,
                    ],
                )?;
                if changed > 0 {
                    upgraded += 1;
                }
            }
            tx.commit()?;
            Ok(upgraded)
        })
    }

    /// Record a validated BNT/IPT `(asset_id, txid)` pair (and optional deploy outpoint) so
    /// neither this device nor sibling devices of the same vault need to re-validate it.
    pub fn mark_token_validated(
        &self,
        asset_id: &str,
        txid: &str,
        deploy_txid: Option<&str>,
        deploy_vout: Option<u32>,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let asset = asset_id.trim().to_ascii_lowercase();
        let tx = txid.trim().to_ascii_lowercase();
        if asset.is_empty() || tx.len() != 64 || !tx.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(StorageError::InvalidInput("invalid asset_id or txid".into()));
        }
        let deploy_tx = deploy_txid.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO validated_tokens (asset_id, txid, deploy_txid, deploy_vout, verified_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(asset_id, txid) DO UPDATE SET
                    deploy_txid = COALESCE(validated_tokens.deploy_txid, excluded.deploy_txid),
                    deploy_vout = COALESCE(validated_tokens.deploy_vout, excluded.deploy_vout)",
                params![asset, tx, deploy_tx, deploy_vout.map(i64::from), now_ms],
            )?;
            Ok(())
        })
    }

    /// True when `(asset_id, txid)` was already validated locally or on a same-vault sibling device.
    pub fn is_token_validated(&self, asset_id: &str, txid: &str) -> Result<bool, StorageError> {
        let asset = asset_id.trim().to_ascii_lowercase();
        let tx = txid.trim().to_ascii_lowercase();
        self.with_reader(|conn| {
            let hit: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM validated_tokens WHERE asset_id = ?1 AND txid = ?2",
                    params![asset, tx],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(hit.is_some())
        })
    }

    /// Export validated BNT/IPT token verdicts for same-vault cross-device replication.
    pub fn export_validated_tokens(&self) -> Result<Vec<ReplicatedValidatedToken>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT asset_id, txid, deploy_txid, deploy_vout, verified_at_ms
                 FROM validated_tokens
                 ORDER BY asset_id ASC, txid ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ReplicatedValidatedToken {
                    asset_id: r.get(0)?,
                    txid: r.get(1)?,
                    deploy_txid: r.get(2)?,
                    deploy_vout: r.get::<_, Option<i64>>(3)?.and_then(|v| u32::try_from(v).ok()),
                    verified_at_ms: r.get(4)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Grow-only union of validated BNT/IPT token verdicts from a same-vault sibling device.
    pub fn apply_replicated_validated_tokens(
        &self,
        incoming: &[ReplicatedValidatedToken],
        now_ms: i64,
    ) -> Result<usize, StorageError> {
        if incoming.is_empty() {
            return Ok(0);
        }
        self.with_writer(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut added = 0usize;
            for tok in incoming {
                let asset = tok.asset_id.trim().to_ascii_lowercase();
                let txid = tok.txid.trim().to_ascii_lowercase();
                if asset.is_empty() || txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                let deploy_tx = tok.deploy_txid.as_deref().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
                let verified_at = if tok.verified_at_ms > 0 { tok.verified_at_ms } else { now_ms };
                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO validated_tokens (asset_id, txid, deploy_txid, deploy_vout, verified_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![asset, txid, deploy_tx, tok.deploy_vout.map(i64::from), verified_at],
                )?;
                if inserted > 0 {
                    added += 1;
                }
            }
            tx.commit()?;
            Ok(added)
        })
    }
}

fn insert_fact_in_tx(
    tx: &rusqlite::Transaction<'_>,
    kind: &str,
    subject: &str,
    body_json: &str,
    now_ms: i64,
) -> Result<String, StorageError> {
    let canonical = format!("{kind}\0{subject}\0{body_json}");
    let fact_id = encode_hex(&sha256(canonical.as_bytes()));
    let next_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM facts",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO facts (fact_id, seq, kind, subject, body_json, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![fact_id, next_seq, kind, subject, body_json, now_ms],
    )?;
    Ok(fact_id)
}

fn map_item_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ItemCardRow> {
    Ok(ItemCardRow {
        outpoint: r.get(0)?,
        origin_outpoint: r.get(1)?,
        basket: r.get(2)?,
        authenticity_status: r.get(3)?,
        authenticity_reason: r.get(4)?,
        verified_at_ms: r.get::<_, Option<i64>>(5)?.map(|v| v.max(0) as u64),
        issuer_key: r.get(6)?,
        name: r.get(7)?,
        mime: r.get(8)?,
        art_blob_hash: r.get(9)?,
        sort_key: r.get(10)?,
    })
}

fn map_activity_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ActivityRow> {
    Ok(ActivityRow {
        activity_id: r.get(0)?,
        txid: r.get(1)?,
        kind: r.get(2)?,
        direction: r.get(3)?,
        satoshis: r.get(4)?,
        status: r.get(5)?,
        title: r.get(6)?,
        counterparty: r.get(7)?,
        app_origin: r.get(8)?,
        sort_ts_ms: r.get(9)?,
    })
}

pub use handcash_primitives::rejection::{
    is_definite_permanent_consensus_rejection, is_explicit_double_spend_reason,
};

fn propagate_seen_to_ancestors_in_tx(
    tx: &rusqlite::Transaction<'_>,
    root_txid: &str,
    extra_ancestor_txids: &[String],
    now_ms: i64,
) -> Result<usize, StorageError> {
    let root = root_txid.trim().to_ascii_lowercase();
    let mut candidates: BTreeSet<String> = BTreeSet::new();
    for t in extra_ancestor_txids {
        let low = t.trim().to_ascii_lowercase();
        if low.len() == 64 && low.bytes().all(|b| b.is_ascii_hexdigit()) && low != root {
            candidates.insert(low);
        }
    }
    if root.len() == 64 && root.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut stmt = tx.prepare(
            "WITH RECURSIVE anc(txid, depth) AS (
                SELECT lower(u.txid), 1
                FROM utxos u
                WHERE lower(u.spent_by_txid) = ?1
                  AND length(u.txid) = 64
                  AND lower(u.txid) != ?1
                UNION
                SELECT lower(u.txid), a.depth + 1
                FROM utxos u
                JOIN anc a ON lower(u.spent_by_txid) = a.txid
                WHERE a.depth < 32
                  AND length(u.txid) = 64
                  AND lower(u.txid) != ?1
            )
            SELECT DISTINCT txid FROM anc",
        )?;
        for row in stmt.query_map([&root], |r| r.get::<_, String>(0))? {
            let anc = row?;
            if anc != root {
                candidates.insert(anc);
            }
        }
    }
    let mut promoted = 0usize;
    for anc in candidates {
        let current: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT status, failure_reason FROM transactions WHERE lower(txid) = ?1",
                [&anc],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((cur_status, cur_reason)) = current else {
            continue;
        };
        let st_low = cur_status.trim().to_ascii_lowercase();
        let reason_str = cur_reason.as_deref().unwrap_or("");
        if matches!(st_low.as_str(), "mined" | "invalidated" | "abandoned")
            || (st_low == "proven_rejected"
                && (is_explicit_double_spend_reason(reason_str)
                    || is_definite_permanent_consensus_rejection(reason_str)))
        {
            continue;
        }
        if st_low == "seen" && cur_reason.is_none() {
            tx.execute(
                "UPDATE outbox
                 SET status = 'delivered', last_error = NULL, updated_at_ms = ?1
                 WHERE lower(txid) = ?2 AND kind = 'broadcast'
                   AND (status != 'delivered' OR last_error IS NOT NULL)",
                params![now_ms, anc],
            )?;
            continue;
        }
        tx.execute(
            "UPDATE transactions
             SET status = 'seen',
                 arc_status = CASE WHEN upper(COALESCE(arc_status, '')) = 'MINED' THEN arc_status ELSE 'SEEN_ON_NETWORK' END,
                 failure_reason = NULL,
                 updated_at_ms = ?1
             WHERE lower(txid) = ?2",
            params![now_ms, anc],
        )?;
        tx.execute(
            "UPDATE activity_view
             SET status = CASE WHEN status = 'mined' THEN 'mined' ELSE 'seen' END
             WHERE lower(txid) = ?1",
            [&anc],
        )?;
        tx.execute(
            "UPDATE outbox
             SET status = 'delivered', last_error = NULL, updated_at_ms = ?1
             WHERE lower(txid) = ?2 AND kind = 'broadcast'",
            params![now_ms, anc],
        )?;
        tx.execute(
            "UPDATE utxos
             SET state = 'unconfirmed_change', updated_at_ms = ?1
             WHERE lower(txid) = ?2 AND state = 'quarantined'",
            params![now_ms, anc],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO proof_requests (txid, state, attempts, next_retry_at_ms, notified, updated_at_ms)
             VALUES (?1, 'pending', 0, ?2, 0, ?2)",
            params![anc, now_ms],
        )?;
        promoted += 1;
    }
    Ok(promoted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_db(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-storage-{name}-{nanos}.sqlite3"))
    }

    #[test]
    fn revert_verifiably_invalid_tx_restores_inputs_and_refuses_mined_seen_or_double_spent() {
        let path = temp_db("revert-invalid");
        let store = AccountStore::open(&path, 2).unwrap();
        let now = 1_700_000_000_000i64;
        let parent_txid = "11".repeat(32);
        let child_txid = "22".repeat(32);
        let parent_op = format!("{parent_txid}.0");
        let change_op = format!("{child_txid}.0");
        store.with_writer(|conn| {
            conn.execute(
                "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, block_height, created_at_ms, updated_at_ms)
                 VALUES (?1, 'mined', 0, 1000, 0, 'parent', 900000, ?2, ?2)",
                params![parent_txid, now],
            )?;
            conn.execute(
                "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, spent_by_txid, is_change, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, 0, 1000, 'default', 'spent', ?3, 0, ?4, ?4)",
                params![parent_op, parent_txid, child_txid, now],
            )?;
            conn.execute(
                "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms)
                 VALUES (?1, 'queued', 1, -10, 10, 'Burn invalid', ?2, ?2)",
                params![child_txid, now],
            )?;
            conn.execute(
                "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, 0, 990, 'default', 'unconfirmed_change', 1, ?3, ?3)",
                params![change_op, child_txid, now],
            )?;
            conn.execute(
                "INSERT INTO outbox (id, kind, txid, payload_blob_hash, status, attempts, next_retry_at_ms, created_at_ms, updated_at_ms)
                 VALUES (?1, 'broadcast', ?2, 'deadbeef', 'queued', 3, ?3, ?3, ?3)",
                params![format!("broadcast:{child_txid}"), child_txid, now],
            )?;
            Ok(())
        }).unwrap();

        let (restored, quarantined) = store
            .revert_verifiably_invalid_tx(&child_txid, "input 0 failed local P2PKH signature verification", now + 1)
            .unwrap();
        assert_eq!(restored, 1);
        assert_eq!(quarantined, 1);
        let parent_state: String = store
            .with_reader(|c| Ok(c.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&parent_op], |r| r.get(0))?))
            .unwrap();
        assert_eq!(parent_state, "spendable");
        let change_state: String = store
            .with_reader(|c| Ok(c.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&change_op], |r| r.get(0))?))
            .unwrap();
        assert_eq!(change_state, "quarantined");

        let err = store.revert_verifiably_invalid_tx(&parent_txid, "bad script", now + 2).unwrap_err();
        assert!(err.to_string().contains("mined"), "unexpected error: {err}");

        let seen_txid = "33".repeat(32);
        store.with_writer(|conn| {
            conn.execute(
                "INSERT INTO transactions (txid, status, arc_status, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms)
                 VALUES (?1, 'seen', 'SEEN_ON_NETWORK', 1, -10, 10, 'seen', ?2, ?2)",
                params![seen_txid, now],
            )?;
            Ok(())
        }).unwrap();
        let err = store.revert_verifiably_invalid_tx(&seen_txid, "bad script", now + 3).unwrap_err();
        assert!(err.to_string().contains("seen"), "unexpected error: {err}");

        let ds_txid = "44".repeat(32);
        store.with_writer(|conn| {
            conn.execute(
                "INSERT INTO transactions (txid, status, arc_status, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms)
                 VALUES (?1, 'invalidated', 'DOUBLE_SPEND_ATTEMPTED', 1, -10, 10, 'ds', ?2, ?2)",
                params![ds_txid, now],
            )?;
            Ok(())
        }).unwrap();
        let err = store.revert_verifiably_invalid_tx(&ds_txid, "bad script", now + 4).unwrap_err();
        assert!(err.to_string().contains("double-spent"), "unexpected error: {err}");

        assert!(is_definite_permanent_consensus_rejection("Transaction unlocking scripts are invalid"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn wal_store_handles_atomic_reserve_sign_mine_and_bounded_paging() {
        let path = temp_db("lifecycle");
        let store = AccountStore::open(&path, 2).unwrap();

        // Seed 150 items + 2 change UTXOs.
        let txid0 = "11".repeat(32);
        store
            .upsert_utxo(
                &UtxoRecord {
                    outpoint: format!("{txid0}.0"),
                    txid: txid0.clone(),
                    vout: 0,
                    satoshis: 50_000,
                    basket: "default".into(),
                    state: UtxoState::Spendable,
                    is_change: true,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                1_000,
            )
            .unwrap();
        for i in 0..150u32 {
            let op = format!("{txid0}.{}", i + 1);
            store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: op.clone(),
                        txid: txid0.clone(),
                        vout: i + 1,
                        satoshis: 1,
                        basket: "1sat".into(),
                        state: UtxoState::Spendable,
                        is_change: false,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    1_000 + i as i64,
                )
                .unwrap();
            store
                .upsert_item(
                    &ItemCardRow {
                        outpoint: op.clone(),
                        origin_outpoint: op,
                        basket: "1sat".into(),
                        authenticity_status: "unproven".into(),
                        authenticity_reason: Some("pending".into()),
                        verified_at_ms: None,
                        issuer_key: None,
                        name: format!("Item #{i}"),
                        mime: "image/png".into(),
                        art_blob_hash: None,
                        sort_key: 1_000 + i as i64,
                    },
                    1_000 + i as i64,
                )
                .unwrap();
        }

        let bal = store.balance_summary().unwrap();
        assert_eq!(bal.spendable_sats, 50_000);
        assert_eq!(bal.item_count, 150);

        // Keyset paging clamps 500 -> 100 and returns next cursor.
        let p1 = store.read_items_page("1sat", None, 500).unwrap();
        assert_eq!(p1.items.len(), 100);
        assert_eq!(p1.total, 150);
        let cursor = p1.next_cursor.as_ref().unwrap();
        let p2 = store
            .read_items_page("1sat", Some((cursor.0, &cursor.1)), 100)
            .unwrap();
        assert_eq!(p2.items.len(), 50);
        assert_eq!(p2.next_cursor, None);

        // Atomic reservation blocks double-reserve without dipping displayed balance.
        let op0 = format!("{txid0}.0");
        store
            .reserve_utxos("intent-1", std::slice::from_ref(&op0), 2_000, 30_000)
            .unwrap();
        let bal_reserved = store.balance_summary().unwrap();
        assert_eq!(bal_reserved.spendable_sats, 0);
        assert_eq!(bal_reserved.pending_change_sats, 0);
        assert_eq!(bal_reserved.displayed_sats, 50_000);
        assert!(matches!(
            store.reserve_utxos("intent-2", std::slice::from_ref(&op0), 2_100, 30_000),
            Err(StorageError::Conflict(_))
        ));

        // Commit signed tx seals input, credits unconfirmed change, writes activity + outbox + fact.
        let spend_txid = "22".repeat(32);
        store
            .commit_signed_tx(&CommitSignedTx {
                intent_id: "intent-1".into(),
                txid: spend_txid.clone(),
                description: "Send test".into(),
                kind: "send".into(),
                net_satoshis: -10_200,
                fee_sats: 200,
                counterparty: None,
                app_origin: None,
                spent_outpoints: vec![op0.clone()],
                new_outputs: vec![NewOutputSpec {
                    vout: 1,
                    satoshis: 39_800,
                    basket: "default".into(),
                    is_change: true,
                    derivation_json: Some(r#"{"prefix":"a","suffix":"b"}"#.into()),
                    script_bytes: Some(vec![0x76, 0xa9]),
                }],
                raw_tx: vec![1, 2, 3, 4],
                atomic_beef: vec![5, 6, 7, 8],
                now_ms: 3_000,
            })
            .unwrap();

        let bal2 = store.balance_summary().unwrap();
        assert_eq!(bal2.spendable_sats, 0);
        assert_eq!(bal2.pending_change_sats, 39_800);
        assert_eq!(bal2.displayed_sats, 39_800);
        assert_eq!(store.list_due_outbox(3_000, 10).unwrap().len(), 1);
        assert_eq!(
            store.get_tx_source_bytes(&spend_txid).unwrap(),
            Some(("beef".into(), vec![5, 6, 7, 8]))
        );

        // Marking mined promotes change to spendable and prunes proof_requests.
        store
            .mark_tx_mined(&spend_txid, 900_000, &"aa".repeat(32), &[9, 9, 9], 4_000)
            .unwrap();
        let bal3 = store.balance_summary().unwrap();
        assert_eq!(bal3.spendable_sats, 39_800);
        assert_eq!(bal3.pending_change_sats, 0);

        // Facts seal cleanly and set-union merge is idempotent.
        let (seg, facts) = store.seal_fact_segment(100, 5_000).unwrap().unwrap();
        assert_eq!(seg.fact_count, 2);
        assert_eq!(store.merge_facts(&facts).unwrap(), 0);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn large_blobs_and_wallet_rows_survive_reopen() {
        let path = temp_db("large-blob-reopen");
        let large_len = 12 * 1024 * 1024 + 37; // > 12 MB chat attachment payload
        let mut large_bytes = vec![0u8; large_len];
        for (i, b) in large_bytes.iter_mut().enumerate() {
            *b = ((i * 31 + 7) & 0xff) as u8;
        }
        let blob_hash = {
            let store = AccountStore::open(&path, 2).unwrap();
            let h1 = store.put_blob("chat_attachment", &large_bytes, 1_000).unwrap();
            // Content-addressed dedup: storing again returns identical SHA-256 hash.
            let h2 = store.put_blob("chat_attachment", &large_bytes, 2_000).unwrap();
            assert_eq!(h1, h2);
            store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: format!("{}.0", "33".repeat(32)),
                        txid: "33".repeat(32),
                        vout: 0,
                        satoshis: 12_345,
                        basket: "default".into(),
                        state: UtxoState::Spendable,
                        is_change: true,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    1_000,
                )
                .unwrap();
            h1
        };

        // Reopen from disk and verify exact byte-for-byte persistence.
        let reopened = AccountStore::open(&path, 2).unwrap();
        assert_eq!(reopened.balance_summary().unwrap().spendable_sats, 12_345);
        let got = reopened.get_blob(&blob_hash).unwrap().expect("large blob must persist across reopen");
        assert_eq!(got.len(), large_bytes.len());
        assert_eq!(got, large_bytes);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn read_activity_tx_assets_returns_created_and_spent_nfts_and_tokens() {
        let path = temp_db("act-assets");
        let store = AccountStore::open(&path, 2).unwrap();
        let nft_tx = "aa".repeat(32);
        let spend_tx = "bb".repeat(32);
        let tok_tx = "cc".repeat(32);

        store.upsert_utxo(&UtxoRecord {
            outpoint: format!("{nft_tx}.0"),
            txid: nft_tx.clone(),
            vout: 0,
            satoshis: 1,
            basket: "1sat".into(),
            state: UtxoState::Spent,
            is_change: false,
            derivation_json: None,
            script_blob_hash: None,
            spent_by_txid: Some(spend_tx.clone()),
        }, 1_000).unwrap();
        store.upsert_item(&ItemCardRow {
            outpoint: format!("{nft_tx}.0"),
            origin_outpoint: format!("{nft_tx}.0"),
            basket: "1sat".into(),
            authenticity_status: "proven_brc150".into(),
            authenticity_reason: None,
            verified_at_ms: Some(1_000),
            issuer_key: None,
            name: "Pixel Fox #7".into(),
            mime: "image/png".into(),
            art_blob_hash: None,
            sort_key: 1,
        }, 1_000).unwrap();
        store.upsert_utxo(&UtxoRecord {
            outpoint: format!("{tok_tx}.0"),
            txid: tok_tx.clone(),
            vout: 0,
            satoshis: 1,
            basket: "bsv21".into(),
            state: UtxoState::Spendable,
            is_change: false,
            derivation_json: Some(r#"{"p":"bsv-20","op":"deploy+mint","amt":"1000","sym":"REF"}"# .into()),
            script_blob_hash: None,
            spent_by_txid: None,
        }, 2_000).unwrap();

        let assets = store.read_activity_tx_assets(&[nft_tx.clone(), spend_tx.clone(), tok_tx.clone()]).unwrap();
        assert_eq!(assets.len(), 3);
        assert!(assets.iter().any(|a| a.txid == nft_tx && a.role == "created" && a.name == "Pixel Fox #7" && a.authenticity_status == "proven_brc150"));
        assert!(assets.iter().any(|a| a.txid == spend_tx && a.role == "spent" && a.name == "Pixel Fox #7"));
        assert!(assets.iter().any(|a| a.txid == tok_tx && a.basket == "bsv21" && a.derivation_json.as_deref().is_some_and(|j| j.contains("REF"))));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn list_spendable_funding_utxos_prefers_locally_hydrated_mined_over_larger_unhydrated_signed() {
        let path = temp_db("funding-order");
        let store = AccountStore::open(&path, 2).unwrap();
        let ghost_txid = "90".repeat(32);
        let mined_txid = "e6".repeat(32);
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": ghost_txid, "status": "unproven", "isOutgoing": true, "satoshis": 55319 },
                    { "transactionId": 2, "txid": mined_txid, "status": "completed", "isOutgoing": false, "satoshis": 7627, "rawTx": "AQIDBA==" }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 2, "satoshis": 55319, "basketId": 1, "spendable": true, "change": true },
                    { "outputId": 2, "transactionId": 2, "vout": 2, "satoshis": 7627, "basketId": 1, "spendable": true, "change": true }
                ]
            }
        });
        crate::import_brc38_json(&store, &doc.to_string(), 1_000).unwrap();

        let utxos = store.list_spendable_funding_utxos().unwrap();
        assert_eq!(utxos.len(), 2);
        assert_eq!(utxos[0].txid, mined_txid);
        assert_eq!(utxos[1].txid, ghost_txid);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn has_active_outputs_detects_zero_sat_token_and_void_unbroadcast_clears_outbox() {
        let path = temp_db("custody-safety");
        let store = AccountStore::open(&path, 2).unwrap();
        assert!(!store.has_active_outputs().unwrap());
        assert!(!store.has_any_outputs().unwrap());

        // 0-sat token output in non-default basket (`bntft`): displayed_sats=0, item_count=0, but active!
        let token_txid = "11".repeat(32);
        let unbroadcast_txid = "22".repeat(32);
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [
                    { "basketId": 1, "name": "default" },
                    { "basketId": 2, "name": "bntft" }
                ],
                "transactions": [
                    { "transactionId": 1, "txid": token_txid, "status": "completed", "isOutgoing": false, "satoshis": 0 }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 0, "basketId": 2, "spendable": true, "change": false }
                ]
            }
        });
        crate::import_brc38_json(&store, &doc.to_string(), 1_000).unwrap();
        let bal = store.balance_summary().unwrap();
        assert_eq!(bal.displayed_sats, 0);
        assert!(store.has_active_outputs().unwrap(), "0-sat token UTXO must count as active output");
        assert!(store.has_any_outputs().unwrap(), "imported UTXO must count for has_any_outputs");

        // Insert an unbroadcast signed transaction + queued outbox entry + proof request.
        let commit = CommitSignedTx {
            intent_id: "intent-unbroadcast".into(),
            txid: unbroadcast_txid.clone(),
            raw_tx: vec![1, 2, 3, 4],
            atomic_beef: vec![5, 6, 7, 8],
            spent_outpoints: Vec::new(),
            new_outputs: Vec::new(),
            kind: "send".into(),
            net_satoshis: -500,
            fee_sats: 10,
            description: "Unbroadcast spend".into(),
            counterparty: None,
            app_origin: None,
            now_ms: 2_000,
        };
        store.commit_signed_tx(&commit).unwrap();
        assert_eq!(store.list_unbroadcast_txids().unwrap(), vec![unbroadcast_txid.clone()]);
        assert_eq!(store.list_due_outbox(3_000, 10).unwrap().len(), 1);

        // Delta export must exclude unbroadcast tx but include completed token tx.
        let delta = crate::export_brc38_delta_json(&store, 500, 3_000).unwrap().unwrap();
        assert!(delta.contains(&token_txid));
        assert!(!delta.contains(&unbroadcast_txid));

        // Void unbroadcast transactions marks them abandoned and fails outbox.
        let voided = store.void_unbroadcast_transactions(3_500).unwrap();
        assert_eq!(voided, vec![unbroadcast_txid.clone()]);
        assert!(store.list_unbroadcast_txids().unwrap().is_empty());
        assert!(store.list_due_outbox(4_000, 10).unwrap().is_empty());

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn self_send_records_two_distinct_activity_rows_send_and_receive() {
        let path = temp_db("self-send-two-rows");
        let store = AccountStore::open(&path, 2).unwrap();
        let txid = "aa".repeat(32);

        let commit = CommitSignedTx {
            intent_id: "intent-self-send".into(),
            txid: txid.clone(),
            raw_tx: vec![1, 2, 3, 4],
            atomic_beef: vec![5, 6, 7, 8],
            spent_outpoints: Vec::new(),
            new_outputs: Vec::new(),
            kind: "send".into(),
            net_satoshis: -1010,
            fee_sats: 10,
            description: "Sent 1000 sats to self".into(),
            counterparty: Some("$alice".into()),
            app_origin: None,
            now_ms: 5_000,
        };
        store.commit_signed_tx(&commit).unwrap();

        let inserted = store
            .record_received_activity_if_missing(
                &txid,
                1000,
                "Received 1000 sats",
                Some("$alice"),
                false,
                5_001,
            )
            .unwrap();
        assert!(inserted, "self-send must insert a separate receive activity row");

        // Idempotent on repeat call.
        let inserted_again = store
            .record_received_activity_if_missing(
                &txid,
                1000,
                "Received 1000 sats",
                Some("$alice"),
                false,
                5_002,
            )
            .unwrap();
        assert!(!inserted_again);

        let rows = store.read_activity_page(None, 10).unwrap().rows;
        assert_eq!(rows.len(), 2, "self-send must show 2 activity records (send + receive)");
        assert!(rows.iter().any(|r| {
            r.txid.as_deref() == Some(txid.as_str())
                && r.direction == "out"
                && r.kind == "send"
                && r.activity_id == format!("tx:{txid}")
        }));
        assert!(rows.iter().any(|r| {
            r.txid.as_deref() == Some(txid.as_str())
                && r.direction == "in"
                && r.kind == "receive"
                && r.activity_id == format!("tx:{txid}:in")
                && r.satoshis == 1000
        }));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn confirmed_double_spend_flags_conflicting_inputs_and_never_releases_non_double_spend_rejection() {
        let path = temp_db("double-spend-input-flagging");
        let store = AccountStore::open(&path, 2).unwrap();

        let in_conflict = format!("{}_0", "11".repeat(32));
        let in_clean = format!("{}_1", "22".repeat(32));
        let in_other = format!("{}_0", "33".repeat(32));
        for (op, txid, vout, sats) in [
            (&in_conflict, "11".repeat(32), 0u32, 40_000u64),
            (&in_clean, "22".repeat(32), 1u32, 60_000u64),
            (&in_other, "33".repeat(32), 0u32, 50_000u64),
        ] {
            store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: op.clone(),
                        txid,
                        vout,
                        satoshis: sats,
                        basket: "default".into(),
                        state: UtxoState::Spendable,
                        is_change: true,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    1_000,
                )
                .unwrap();
        }

        // Tx 1 spends both in_conflict and in_clean, producing unconfirmed change.
        let tx1 = "44".repeat(32);
        let conflict_tx = "99".repeat(32);
        store
            .commit_signed_tx(&CommitSignedTx {
                intent_id: "intent-ds-1".into(),
                txid: tx1.clone(),
                raw_tx: vec![1, 2, 3],
                atomic_beef: vec![4, 5, 6],
                spent_outpoints: vec![in_conflict.clone(), in_clean.clone()],
                new_outputs: vec![NewOutputSpec {
                    vout: 0,
                    satoshis: 20_000,
                    basket: "default".into(),
                    is_change: true,
                    derivation_json: None,
                    script_bytes: None,
                }],
                kind: "send".into(),
                net_satoshis: -80_000,
                fee_sats: 100,
                description: "Send 80000 sats".into(),
                counterparty: None,
                app_origin: None,
                now_ms: 2_000,
            })
            .unwrap();

        // Confirmed double-spend naming in_conflict flags in_conflict as double_spent,
        // quarantines tx1's change, and releases non-conflicting in_clean back to spendable.
        store
            .mark_tx_rejected_with_conflicts(
                &tx1,
                "proven_rejected",
                &format!("UTXO_SPENT (70): {}:0 utxo already spent by tx {conflict_tx}[0]", "11".repeat(32)),
                Some(&conflict_tx),
                std::slice::from_ref(&in_conflict),
                3_000,
            )
            .unwrap();

        let lc = store
            .list_tx_lifecycle_map(std::slice::from_ref(&tx1))
            .unwrap();
        let meta = lc.get(&tx1).expect("tx1 lifecycle");
        assert_eq!(meta.status, "invalidated");
        assert_eq!(meta.arc_status.as_deref(), Some("DOUBLE_SPEND_ATTEMPTED"));
        assert_eq!(meta.conflict_txid.as_deref(), Some(conflict_tx.as_str()));
        assert_eq!(meta.double_spent_outpoints, vec![in_conflict.clone()]);

        let bal = store.balance_summary().unwrap();
        // Spendable: in_clean (60_000) + in_other (50_000) = 110_000; in_conflict is double_spent and tx1 change is quarantined.
        assert_eq!(bal.spendable_sats, 110_000);
        assert_eq!(bal.pending_change_sats, 0);

        // Tx 2 spends in_other and gets a non-double-spend rejection: its signed input must stay spent.
        let tx2 = "55".repeat(32);
        store
            .commit_signed_tx(&CommitSignedTx {
                intent_id: "intent-rej-2".into(),
                txid: tx2.clone(),
                raw_tx: vec![7, 8, 9],
                atomic_beef: vec![10, 11, 12],
                spent_outpoints: vec![in_other.clone()],
                new_outputs: Vec::new(),
                kind: "send".into(),
                net_satoshis: -50_000,
                fee_sats: 100,
                description: "Send 50000 sats".into(),
                counterparty: None,
                app_origin: None,
                now_ms: 4_000,
            })
            .unwrap();
        store
            .mark_tx_rejected(&tx2, "proven_rejected", "mempool policy rejected", None, 5_000)
            .unwrap();
        let bal_after = store.balance_summary().unwrap();
        assert_eq!(bal_after.spendable_sats, 60_000, "non-double-spend rejection must not release signed inputs");

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn release_expired_reservations_restores_exact_states_and_keeps_active_locks() {
        let path = temp_db("expired-res-reap");
        let store = AccountStore::open(&path, 2).unwrap();
        let tx_mined = "aa".repeat(32);
        let tx_unconf = "bb".repeat(32);
        let tx_rej = "cc".repeat(32);
        let tx_live = "dd".repeat(32);

        store.with_writer(|conn| {
            for (txid, st) in [
                (&tx_mined, "mined"),
                (&tx_unconf, "accepted"),
                (&tx_rej, "proven_rejected"),
                (&tx_live, "mined"),
            ] {
                conn.execute(
                    "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 1, -100, 10, '', 1000, 1000)",
                    params![txid, st],
                )?;
            }
            for (txid, sats, owner, exp) in [
                (&tx_mined, 20_000i64, "sweep-old", 2_000i64),
                (&tx_unconf, 100_000i64, "sweep-old", 2_000i64),
                (&tx_rej, 5_000i64, "sweep-old", 2_000i64),
                (&tx_live, 30_000i64, "sweep-live", 9_000i64),
            ] {
                let op = format!("{txid}.0");
                conn.execute(
                    "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, lock_owner, lock_expires_at_ms, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 0, ?3, 'default', 'reserved', 1, ?4, ?5, 1000, 1000)",
                    params![op, txid, sats, owner, exp],
                )?;
            }
            Ok(())
        }).unwrap();

        let before = store.balance_summary().unwrap();
        assert_eq!(before.spendable_sats, 0);
        assert_eq!(before.pending_change_sats, 0);
        assert_eq!(before.displayed_sats, 155_000, "reserved UTXOs stay in displayed balance until committed or quarantined");
        let released = store.release_expired_reservations(5_000).unwrap();
        assert_eq!(released, 3);

        let bal = store.balance_summary().unwrap();
        assert_eq!(bal.spendable_sats, 20_000, "mined UTXO restored to spendable");
        assert_eq!(bal.pending_change_sats, 100_000, "unmined UTXO restored to unconfirmed_change");
        assert_eq!(bal.displayed_sats, 150_000, "rejected output quarantined and live reservation kept in displayed_sats");

        let rows = store.get_utxos_by_outpoints(&[
            format!("{tx_mined}.0"),
            format!("{tx_unconf}.0"),
            format!("{tx_rej}.0"),
            format!("{tx_live}.0"),
        ]).unwrap();
        let state_of = |t: &str| rows.iter().find(|r| r.txid == t).unwrap().state;
        assert_eq!(state_of(&tx_mined), UtxoState::Spendable);
        assert_eq!(state_of(&tx_unconf), UtxoState::UnconfirmedChange);
        assert_eq!(state_of(&tx_rej), UtxoState::Quarantined);
        assert_eq!(state_of(&tx_live), UtxoState::Reserved);

        let funding = store.list_spendable_funding_utxos().unwrap();
        assert_eq!(funding.len(), 2);
        assert!(!funding.iter().any(|u| u.txid == tx_rej));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn list_unconfirmed_landing_txids_rotates_oldest_first_without_starving_ancestors() {
        let path = temp_db("landing-round-robin");
        let store = AccountStore::open(&path, 2).unwrap();
        let tx_old = "11".repeat(32);
        let tx_mid = "22".repeat(32);
        let tx_new = "33".repeat(32);

        store.with_writer(|conn| {
            for (txid, ts) in [(&tx_old, 1_000i64), (&tx_mid, 2_000i64), (&tx_new, 3_000i64)] {
                conn.execute(
                    "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms)
                     VALUES (?1, 'accepted', 1, -100, 10, '', ?2, ?2)",
                    params![txid, ts],
                )?;
            }
            Ok(())
        }).unwrap();

        assert_eq!(store.list_unconfirmed_landing_txids(2).unwrap(), vec![tx_old.clone(), tx_mid.clone()]);
        store.touch_tx_updated_at(&tx_old, 4_000).unwrap();
        assert_eq!(store.list_unconfirmed_landing_txids(2).unwrap(), vec![tx_mid.clone(), tx_new.clone()]);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn mark_tx_blocked_by_rejected_ancestor_quarantines_change_without_releasing_signed_inputs() {
        let path = temp_db("blocked-ancestor");
        let store = AccountStore::open(&path, 2).unwrap();
        let anc = "aa".repeat(32);
        let child = "bb".repeat(32);
        let inp_op = format!("{anc}.0");
        let chg_op = format!("{child}.0");

        store.with_writer(|conn| {
            conn.execute(
                "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, failure_reason, created_at_ms, updated_at_ms)
                 VALUES (?1, 'proven_rejected', 1, -1000, 50, 'root', 'TX_INVALID (31): Script failed an OP_EQUALVERIFY operation', 1000, 1000)",
                [&anc],
            )?;
            conn.execute(
                "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms)
                 VALUES (?1, 'accepted', 1, -500, 50, 'child', 2000, 2000)",
                [&child],
            )?;
            conn.execute(
                "INSERT INTO activity_view (activity_id, txid, kind, direction, satoshis, status, title, sort_ts_ms)
                 VALUES (?1, ?2, 'send', 'out', -500, 'accepted', 'Send 500 sats', 2000)",
                params![format!("tx:{child}"), child],
            )?;
            conn.execute(
                "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, spent_by_txid, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, 0, 1000, 'default', 'spent', 1, ?3, 1000, 2000)",
                params![inp_op, anc, child],
            )?;
            conn.execute(
                "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, 0, 450, 'default', 'unconfirmed_change', 1, 2000, 2000)",
                params![chg_op, child],
            )?;
            Ok(())
        }).unwrap();

        let statuses = store.list_tx_statuses_and_reasons(&[anc.clone(), child.clone()]).unwrap();
        assert_eq!(statuses.get(&anc).unwrap().0, "proven_rejected");

        store.mark_tx_blocked_by_rejected_ancestor(
            &child,
            &anc,
            "TX_INVALID (31): Script failed an OP_EQUALVERIFY operation",
            3000,
        ).unwrap();

        let after = store.list_tx_statuses_and_reasons(std::slice::from_ref(&child)).unwrap();
        let (st, reason) = after.get(&child).unwrap();
        assert_eq!(st, "proven_rejected");
        assert!(reason.as_deref().unwrap_or("").contains("Blocked by rejected ancestor aaaaaaaaaaaa"));
        let utxos = store.get_utxos_by_outpoints(&[inp_op.clone(), chg_op.clone()]).unwrap();
        assert_eq!(utxos.iter().find(|u| u.outpoint == inp_op).unwrap().state, UtxoState::Spent, "signed input must not be released");
        assert_eq!(utxos.iter().find(|u| u.outpoint == chg_op).unwrap().state, UtxoState::Quarantined, "child unconfirmed change must be quarantined");

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn double_spend_matches_dot_outpoints_and_policy_rejection_preserves_change() {
        let path = temp_db("dot-conflict-and-change");
        let store = AccountStore::open(&path, 2).unwrap();
        let parent_a = "12".repeat(32);
        let parent_b = "34".repeat(32);
        let op_conflict = format!("{parent_a}.0");
        let op_clean = format!("{parent_b}.1");
        let tx_ds = "56".repeat(32);
        let tx_policy = "78".repeat(32);
        let conflict_tx = "9a".repeat(32);

        for (op, txid, vout, sats) in [(&op_conflict, &parent_a, 0, 50_000u64), (&op_clean, &parent_b, 1, 70_000u64)] {
            store.upsert_utxo(&UtxoRecord {
                outpoint: op.clone(),
                txid: txid.clone(),
                vout,
                satoshis: sats,
                basket: "default".into(),
                state: UtxoState::Spendable,
                is_change: true,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            }, 1_000).unwrap();
        }

        store.commit_signed_tx(&CommitSignedTx {
            intent_id: "dot-ds-1".into(),
            txid: tx_ds.clone(),
            raw_tx: vec![1, 2, 3],
            atomic_beef: vec![4, 5, 6],
            spent_outpoints: vec![op_conflict.clone(), op_clean.clone()],
            new_outputs: vec![NewOutputSpec {
                vout: 0,
                satoshis: 30_000,
                basket: "default".into(),
                is_change: true,
                derivation_json: None,
                script_bytes: None,
            }],
            kind: "send".into(),
            net_satoshis: -90_000,
            fee_sats: 100,
            description: "Send 90000 sats".into(),
            counterparty: None,
            app_origin: None,
            now_ms: 2_000,
        }).unwrap();

        // Arcade reports conflict outpoint using underscore/colon normalization while SQLite stores dot.
        let arc_conflict = format!("{parent_a}_0");
        store.mark_tx_rejected_with_conflicts(
            &tx_ds,
            "proven_rejected",
            &format!("UTXO_SPENT: {parent_a}:0 already spent by tx {conflict_tx}"),
            Some(&conflict_tx),
            std::slice::from_ref(&arc_conflict),
            3_000,
        ).unwrap();

        let utxos = store.get_utxos_by_outpoints(&[op_conflict.clone(), op_clean.clone(), format!("{tx_ds}.0")]).unwrap();
        assert_eq!(utxos.iter().find(|u| u.outpoint == op_conflict).unwrap().state, UtxoState::DoubleSpent);
        assert_eq!(utxos.iter().find(|u| u.outpoint == op_clean).unwrap().state, UtxoState::Spendable);
        assert_eq!(utxos.iter().find(|u| u.outpoint == format!("{tx_ds}.0")).unwrap().state, UtxoState::Quarantined);

        // Non-double-spend policy rejection must NOT hide the user's unconfirmed change.
        store.commit_signed_tx(&CommitSignedTx {
            intent_id: "policy-1".into(),
            txid: tx_policy.clone(),
            raw_tx: vec![7, 8, 9],
            atomic_beef: vec![10, 11, 12],
            spent_outpoints: vec![op_clean.clone()],
            new_outputs: vec![NewOutputSpec {
                vout: 0,
                satoshis: 40_000,
                basket: "default".into(),
                is_change: true,
                derivation_json: None,
                script_bytes: None,
            }],
            kind: "send".into(),
            net_satoshis: -30_000,
            fee_sats: 100,
            description: "Send 30000 sats".into(),
            counterparty: None,
            app_origin: None,
            now_ms: 4_000,
        }).unwrap();
        store.mark_tx_rejected(&tx_policy, "proven_rejected", "mempool policy rejected", None, 5_000).unwrap();
        let bal = store.balance_summary().unwrap();
        assert_eq!(bal.pending_change_sats, 40_000, "non-double-spend policy rejection must not hide change");

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn writer_enforces_pragma_synchronous_full_on_open_and_spend_commit() {
        let path = temp_db("pragma-sync-full");
        let store = AccountStore::open(&path, 1).unwrap();
        assert_eq!(
            store.writer_synchronous_mode().unwrap(),
            2,
            "writer connection must default to PRAGMA synchronous = FULL (2)"
        );

        let parent = "ab".repeat(32);
        let op = format!("{parent}.0");
        store
            .upsert_utxo(
                &UtxoRecord {
                    outpoint: op.clone(),
                    txid: parent,
                    vout: 0,
                    satoshis: 50_000,
                    basket: "default".into(),
                    state: UtxoState::Spendable,
                    is_change: true,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                1_000,
            )
            .unwrap();

        // Even if the connection pragma were lowered, commit_signed_tx must restore FULL.
        store
            .with_writer(|conn| {
                conn.pragma_update(None, "synchronous", "NORMAL")?;
                Ok(())
            })
            .unwrap();
        assert_eq!(store.writer_synchronous_mode().unwrap(), 1);

        store
            .commit_signed_tx(&CommitSignedTx {
                intent_id: "sync-full-1".into(),
                txid: "cd".repeat(32),
                raw_tx: vec![1, 2, 3],
                atomic_beef: vec![4, 5, 6],
                spent_outpoints: vec![op],
                new_outputs: vec![],
                kind: "send".into(),
                net_satoshis: -50_000,
                fee_sats: 100,
                description: "Spend with FULL sync".into(),
                counterparty: None,
                app_origin: None,
                now_ms: 2_000,
            })
            .unwrap();

        assert_eq!(
            store.writer_synchronous_mode().unwrap(),
            2,
            "commit_signed_tx must enforce PRAGMA synchronous = FULL (2)"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn upsert_utxo_preserves_reserved_quarantined_spent_and_double_spent() {
        let path = temp_db("upsert-preserve-states");
        let store = AccountStore::open(&path, 2).unwrap();

        let make = |tag: &str, state: UtxoState, deriv: Option<&str>| -> UtxoRecord {
            let txid = tag.repeat(32);
            UtxoRecord {
                outpoint: format!("{txid}.0"),
                txid,
                vout: 0,
                satoshis: 10_000,
                basket: "default".into(),
                state,
                is_change: true,
                derivation_json: deriv.map(ToString::to_string),
                script_blob_hash: None,
                spent_by_txid: None,
            }
        };

        let reserved_rec = make("11", UtxoState::Spendable, None);
        let quarantined_rec = make("22", UtxoState::Quarantined, None);
        let spent_rec = make("33", UtxoState::Spent, None);
        let ds_rec = make("44", UtxoState::DoubleSpent, None);
        let unconf_rec = make("55", UtxoState::UnconfirmedChange, None);

        for rec in [&reserved_rec, &quarantined_rec, &spent_rec, &ds_rec, &unconf_rec] {
            store.upsert_utxo(rec, 1_000).unwrap();
        }
        store
            .reserve_utxos("intent-keep", std::slice::from_ref(&reserved_rec.outpoint), 2_000, 60_000)
            .unwrap();

        // Simulate chain sync attempting to upsert all of them back to Spendable with enriched derivation.
        for rec in [&reserved_rec, &quarantined_rec, &spent_rec, &ds_rec, &unconf_rec] {
            let mut sync_rec = rec.clone();
            sync_rec.state = UtxoState::Spendable;
            sync_rec.derivation_json = Some("{\"enriched\":true}".into());
            store.upsert_utxo(&sync_rec, 3_000).unwrap();
        }

        let all = store
            .get_utxos_by_outpoints(&[
                reserved_rec.outpoint.clone(),
                quarantined_rec.outpoint.clone(),
                spent_rec.outpoint.clone(),
                ds_rec.outpoint.clone(),
                unconf_rec.outpoint.clone(),
            ])
            .unwrap();
        let state_of = |op: &str| all.iter().find(|u| u.outpoint == op).unwrap();

        assert_eq!(state_of(&reserved_rec.outpoint).state, UtxoState::Reserved);
        assert_eq!(state_of(&quarantined_rec.outpoint).state, UtxoState::Quarantined);
        assert_eq!(state_of(&spent_rec.outpoint).state, UtxoState::Spent);
        assert_eq!(state_of(&ds_rec.outpoint).state, UtxoState::DoubleSpent);
        assert_eq!(
            state_of(&unconf_rec.outpoint).state,
            UtxoState::Spendable,
            "unconfirmed_change must still promote to spendable on sync"
        );
        // Metadata enrichment still applies even while protected state is preserved.
        assert_eq!(
            state_of(&reserved_rec.outpoint).derivation_json.as_deref(),
            Some("{\"enriched\":true}")
        );

        // A competing reservation must still be rejected because the active lock stayed intact.
        assert!(store
            .reserve_utxos("competing-intent", std::slice::from_ref(&reserved_rec.outpoint), 4_000, 60_000)
            .is_err());

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn nosend_commit_never_enqueues_outbox_and_atomic_custom_input_sealing_rejects_spent() {
        let path = temp_db("nosend-and-custom-seal");
        let store = AccountStore::open(&path, 2).unwrap();
        let fund_tx = "11".repeat(32);
        let custom_tx = "22".repeat(32);
        let fund_op = format!("{fund_tx}.0");
        let custom_op = format!("{custom_tx}.0");
        for (op, tid, is_chg, sats) in [
            (&fund_op, &fund_tx, true, 50_000u64),
            (&custom_op, &custom_tx, false, 1u64),
        ] {
            store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: op.clone(),
                        txid: tid.clone(),
                        vout: 0,
                        satoshis: sats,
                        basket: if is_chg { "default" } else { "bnt" }.into(),
                        state: UtxoState::Spendable,
                        is_change: is_chg,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    1_000,
                )
                .unwrap();
        }

        let nosend_txid = "33".repeat(32);
        store
            .commit_signed_tx_with_options(
                &CommitSignedTx {
                    intent_id: "nosend-1".into(),
                    txid: nosend_txid.clone(),
                    description: "noSend action".into(),
                    kind: "action".into(),
                    net_satoshis: -1_000,
                    fee_sats: 100,
                    counterparty: None,
                    app_origin: None,
                    spent_outpoints: vec![fund_op.clone()],
                    new_outputs: vec![NewOutputSpec {
                        vout: 0,
                        satoshis: 49_000,
                        basket: "default".into(),
                        is_change: true,
                        derivation_json: None,
                        script_bytes: None,
                    }],
                    raw_tx: vec![1, 2, 3],
                    atomic_beef: vec![4, 5, 6],
                    now_ms: 2_000,
                },
                false,
                std::slice::from_ref(&custom_op),
            )
            .unwrap();

        // HC-S11-01: Zero outbox rows and excluded from recoverable broadcasts.
        assert!(store.list_due_outbox(9_999_999, 32).unwrap().is_empty());
        assert!(store.list_recoverable_broadcast_txids(32).unwrap().is_empty());

        // HC-S11-06: Custom input was atomically sealed as spent in the same commit.
        let rows = store.get_utxos_by_outpoints(std::slice::from_ref(&custom_op)).unwrap();
        assert_eq!(rows[0].state, UtxoState::Spent);
        assert_eq!(rows[0].spent_by_txid.as_deref(), Some(nosend_txid.as_str()));

        // Attempting a second commit sealing the already-spent custom input fails closed atomically
        // and must not seal the new funding UTXO.
        let chg_op = format!("{nosend_txid}.0");
        let second_err = store.commit_signed_tx_with_options(
            &CommitSignedTx {
                intent_id: "nosend-2".into(),
                txid: "44".repeat(32),
                description: "conflicting custom".into(),
                kind: "action".into(),
                net_satoshis: -100,
                fee_sats: 100,
                counterparty: None,
                app_origin: None,
                spent_outpoints: vec![chg_op.clone()],
                new_outputs: Vec::new(),
                raw_tx: vec![7, 8, 9],
                atomic_beef: vec![10, 11, 12],
                now_ms: 3_000,
            },
            true,
            std::slice::from_ref(&custom_op),
        );
        assert!(matches!(second_err, Err(StorageError::Conflict(_))));
        assert_eq!(
            store.get_utxos_by_outpoints(&[chg_op]).unwrap()[0].state,
            UtxoState::UnconfirmedChange,
            "rolled-back commit must leave funding UTXO unspent"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn reorg_orphan_demotes_outputs_excludes_from_coin_selection_and_clears_stale_bump() {
        let path = temp_db("reorg-orphan-demote");
        let store = AccountStore::open(&path, 2).unwrap();
        let fund_tx = "a1".repeat(32);
        let fund_op = format!("{fund_tx}.0");
        store
            .upsert_utxo(
                &UtxoRecord {
                    outpoint: fund_op.clone(),
                    txid: fund_tx,
                    vout: 0,
                    satoshis: 80_000,
                    basket: "default".into(),
                    state: UtxoState::Spendable,
                    is_change: true,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                1_000,
            )
            .unwrap();

        let mined_tx = "b2".repeat(32);
        let chg_op = format!("{mined_tx}.0");
        store
            .commit_signed_tx(&CommitSignedTx {
                intent_id: "reorg-1".into(),
                txid: mined_tx.clone(),
                description: "Mined send".into(),
                kind: "send".into(),
                net_satoshis: -30_000,
                fee_sats: 100,
                counterparty: None,
                app_origin: None,
                spent_outpoints: vec![fund_op],
                new_outputs: vec![NewOutputSpec {
                    vout: 0,
                    satoshis: 50_000,
                    basket: "default".into(),
                    is_change: true,
                    derivation_json: None,
                    script_bytes: None,
                }],
                raw_tx: vec![1, 2, 3],
                atomic_beef: vec![4, 5, 6],
                now_ms: 2_000,
            })
            .unwrap();
        store
            .mark_tx_mined(&mined_tx, 900_000, &"cc".repeat(32), &[0xde, 0xad, 0xbe, 0xef], 3_000)
            .unwrap();
        assert!(store.get_tx_bump_bytes(&mined_tx).unwrap().is_some());
        assert_eq!(store.list_spendable_funding_utxos().unwrap().len(), 1);

        // Reorg orphans the block: stale BUMP cleared + outputs marked reorg_orphaned.
        assert!(store.mark_tx_orphaned(&mined_tx, "Block replaced", 4_000).unwrap());
        assert!(
            store.get_tx_bump_bytes(&mined_tx).unwrap().is_none(),
            "HC-S13-02: stale bump_blob_hash must be cleared on reorg orphan"
        );
        assert_eq!(
            store.get_utxos_by_outpoints(std::slice::from_ref(&chg_op)).unwrap()[0].state,
            UtxoState::ReorgOrphaned,
            "HC-S06-03: orphaned tx change must be marked reorg_orphaned"
        );
        assert!(
            store.list_spendable_funding_utxos().unwrap().is_empty(),
            "HC-S06-03: reorg_orphaned outputs must be excluded from coin selection"
        );
        assert!(store.list_spendable_funding_utxos_with_scripts().unwrap().is_empty());
        assert_eq!(store.balance_summary().unwrap().displayed_sats, 0);

        // Upsert sync cannot silently clobber reorg_orphaned back to spendable.
        store
            .upsert_utxo(
                &UtxoRecord {
                    outpoint: chg_op.clone(),
                    txid: mined_tx.clone(),
                    vout: 0,
                    satoshis: 50_000,
                    basket: "default".into(),
                    state: UtxoState::Spendable,
                    is_change: true,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                4_500,
            )
            .unwrap();
        assert_eq!(
            store.get_utxos_by_outpoints(std::slice::from_ref(&chg_op)).unwrap()[0].state,
            UtxoState::ReorgOrphaned
        );

        // Once re-mined with a fresh BUMP on the winning chain, outputs promote back to spendable.
        store
            .mark_tx_mined(&mined_tx, 900_001, &"dd".repeat(32), &[0xca, 0xfe], 5_000)
            .unwrap();
        assert_eq!(
            store.get_utxos_by_outpoints(&[chg_op]).unwrap()[0].state,
            UtxoState::Spendable
        );
        assert_eq!(store.get_tx_bump_bytes(&mined_tx).unwrap().as_deref(), Some(&[0xca, 0xfe][..]));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn loose_conflict_does_not_invalidate_while_permanent_consensus_reject_restores_inputs() {
        let path = temp_db("conflict-and-perm-restore");
        let store = AccountStore::open(&path, 2).unwrap();
        let p1 = "c1".repeat(32);
        let p2 = "c2".repeat(32);
        let op1 = format!("{p1}.0");
        let op2 = format!("{p2}.0");
        for (op, tid, sats) in [(&op1, &p1, 25_000u64), (&op2, &p2, 35_000u64)] {
            store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: op.clone(),
                        txid: tid.clone(),
                        vout: 0,
                        satoshis: sats,
                        basket: "default".into(),
                        state: UtxoState::Spendable,
                        is_change: true,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    1_000,
                )
                .unwrap();
        }

        // 1. Loose 'conflict' string (HC-S12-01) must NOT flag inputs double_spent or invalidate.
        let tx_loose = "d1".repeat(32);
        store
            .commit_signed_tx(&CommitSignedTx {
                intent_id: "loose-1".into(),
                txid: tx_loose.clone(),
                description: "Send".into(),
                kind: "send".into(),
                net_satoshis: -10_000,
                fee_sats: 100,
                counterparty: None,
                app_origin: None,
                spent_outpoints: vec![op1.clone()],
                new_outputs: vec![NewOutputSpec {
                    vout: 0,
                    satoshis: 14_900,
                    basket: "default".into(),
                    is_change: true,
                    derivation_json: None,
                    script_bytes: None,
                }],
                raw_tx: vec![1, 2],
                atomic_beef: vec![3, 4],
                now_ms: 2_000,
            })
            .unwrap();
        store
            .mark_tx_rejected(&tx_loose, "proven_rejected", "HTTP 409 Conflict: relay policy", None, 2_500)
            .unwrap();
        let meta1 = store.list_tx_lifecycle_map(std::slice::from_ref(&tx_loose)).unwrap();
        assert_eq!(meta1[&tx_loose].status, "proven_rejected");
        assert!(meta1[&tx_loose].double_spent_outpoints.is_empty());
        assert_eq!(store.get_utxos_by_outpoints(&[op1]).unwrap()[0].state, UtxoState::Spent);

        // 2. Definite permanent non-double-spend consensus rejection (HC-S11-03 / HC-S06-04)
        // quarantines own change AND automatically restores sealed inputs.
        let tx_bad = "d2".repeat(32);
        let bad_chg = format!("{tx_bad}.0");
        store
            .commit_signed_tx(&CommitSignedTx {
                intent_id: "perm-1".into(),
                txid: tx_bad.clone(),
                description: "Bad script tx".into(),
                kind: "send".into(),
                net_satoshis: -15_000,
                fee_sats: 100,
                counterparty: None,
                app_origin: None,
                spent_outpoints: vec![op2.clone()],
                new_outputs: vec![NewOutputSpec {
                    vout: 0,
                    satoshis: 19_900,
                    basket: "default".into(),
                    is_change: true,
                    derivation_json: None,
                    script_bytes: None,
                }],
                raw_tx: vec![5, 6],
                atomic_beef: vec![7, 8],
                now_ms: 3_000,
            })
            .unwrap();
        store
            .mark_tx_rejected(
                &tx_bad,
                "proven_rejected",
                "TX_INVALID (31): Script failed an OP_EQUALVERIFY operation",
                None,
                3_500,
            )
            .unwrap();
        assert_eq!(
            store.get_utxos_by_outpoints(&[op2]).unwrap()[0].state,
            UtxoState::Spendable,
            "definite permanent non-double-spend consensus rejection must restore sealed input"
        );
        assert_eq!(
            store.get_utxos_by_outpoints(&[bad_chg]).unwrap()[0].state,
            UtxoState::Quarantined
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn list_spendable_funding_utxos_quarantines_one_sat_and_non_default_baskets() {
        let path = temp_db("funding-quarantine");
        let store = AccountStore::open(&path, 2).unwrap();
        let now = 1_700_000_000_000;

        let tx_a = "a1".repeat(32);
        let tx_b = "b2".repeat(32);
        let tx_c = "c3".repeat(32);
        let tx_d = "d4".repeat(32);

        // 1-sat UTXO in default basket with is_change = true (accidental ordinal).
        store
            .upsert_utxo(&UtxoRecord {
                outpoint: format!("{tx_a}.0"),
                txid: tx_a,
                vout: 0,
                satoshis: 1,
                basket: "default".into(),
                state: UtxoState::Spendable,
                is_change: true,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            }, now)
            .unwrap();

        // 1-sat ordinal in 1sat basket even if mistakenly flagged is_change = true.
        store
            .upsert_utxo(&UtxoRecord {
                outpoint: format!("{tx_b}.0"),
                txid: tx_b,
                vout: 0,
                satoshis: 1,
                basket: "1sat".into(),
                state: UtxoState::Spendable,
                is_change: true,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            }, now)
            .unwrap();

        // Multi-sat token output in bntft basket even if mistakenly flagged is_change = true.
        store
            .upsert_utxo(&UtxoRecord {
                outpoint: format!("{tx_c}.0"),
                txid: tx_c,
                vout: 0,
                satoshis: 50_000,
                basket: "bntft".into(),
                state: UtxoState::Spendable,
                is_change: true,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            }, now)
            .unwrap();

        // Valid funding UTXO (>1 sat, default basket, is_change = true).
        let valid_op = format!("{tx_d}.0");
        store
            .upsert_utxo(&UtxoRecord {
                outpoint: valid_op.clone(),
                txid: tx_d,
                vout: 0,
                satoshis: 5_000,
                basket: "default".into(),
                state: UtxoState::Spendable,
                is_change: true,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            }, now)
            .unwrap();

        let funding = store.list_spendable_funding_utxos().unwrap();
        assert_eq!(funding.len(), 1);
        assert_eq!(funding[0].outpoint, valid_op);

        let funding_with_scripts = store.list_spendable_funding_utxos_with_scripts().unwrap();
        assert_eq!(funding_with_scripts.len(), 1);
        assert_eq!(funding_with_scripts[0].0.outpoint, valid_op);

        let bal = store.balance_summary().unwrap();
        assert_eq!(bal.spendable_sats, 5_000, "balance_summary must exclude 1-sat and non-default baskets");
        assert_eq!(bal.spendable_utxo_count, 1);
        assert_eq!(bal.displayed_sats, 5_000);

        let ro_bal = AccountStore::balance_summary_readonly(&path).unwrap();
        assert_eq!(ro_bal.spendable_sats, 5_000);
        assert_eq!(ro_bal.displayed_sats, 5_000);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn rotating_active_outpoints_walks_all_rows_and_wraps() {
        let path = temp_db("rotating-active-outpoints");
        let store = AccountStore::open(&path, 1).unwrap();
        let now = 1_700_000_000_000i64;
        for i in 0..5u8 {
            let txid = format!("{i:02x}").repeat(32);
            store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: format!("{txid}.0"),
                        txid,
                        vout: 0,
                        satoshis: 1_000,
                        basket: "default".into(),
                        state: UtxoState::Spendable,
                        is_change: true,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    now,
                )
                .unwrap();
        }

        let key = "test_probe_cursor";
        let b1 = store.list_active_outpoints_rotating(key, 2).unwrap();
        assert_eq!(b1.len(), 2);
        store.set_meta(key, &b1.last().unwrap().0).unwrap();

        let b2 = store.list_active_outpoints_rotating(key, 2).unwrap();
        assert_eq!(b2.len(), 2);
        store.set_meta(key, &b2.last().unwrap().0).unwrap();

        let b3 = store.list_active_outpoints_rotating(key, 2).unwrap();
        assert_eq!(b3.len(), 2);
        // First item of b3 is the 5th outpoint; second wraps back to the 1st.
        assert_eq!(b3[1].0, b1[0].0);

        let mut seen = std::collections::HashSet::new();
        for (op, _, _) in b1.into_iter().chain(b2).chain(b3) {
            seen.insert(op);
        }
        assert_eq!(seen.len(), 5, "rotating cursor must visit every active outpoint");

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn replicated_proven_items_and_validated_tokens_skip_revalidation_across_devices() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p1 = std::env::temp_dir().join(format!("hc-rep-dev1-{nanos}.sqlite3"));
        let p2 = std::env::temp_dir().join(format!("hc-rep-dev2-{nanos}.sqlite3"));
        let dev1 = AccountStore::open(&p1, 2).unwrap();
        let dev2 = AccountStore::open(&p2, 2).unwrap();

        let tip_tx = "aa".repeat(32);
        let origin_tx = "bb".repeat(32);
        let tip_op = format!("{tip_tx}.0");
        let origin_op = format!("{origin_tx}_0");
        for dev in [&dev1, &dev2] {
            dev.upsert_utxo(&UtxoRecord {
                outpoint: tip_op.clone(),
                txid: tip_tx.clone(),
                vout: 0,
                satoshis: 1,
                basket: "1sat".into(),
                state: UtxoState::Spendable,
                is_change: false,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            }, 1_000).unwrap();
            dev.upsert_item(&ItemCardRow {
                outpoint: tip_op.clone(),
                origin_outpoint: tip_op.clone(),
                basket: "1sat".into(),
                authenticity_status: "unproven".into(),
                authenticity_reason: Some("imported_brc38".into()),
                verified_at_ms: None,
                issuer_key: None,
                name: String::new(),
                mime: String::new(),
                art_blob_hash: None,
                sort_key: 1,
            }, 1_000).unwrap();
        }

        // Device 1 cryptographically validates the item and a BNT token tx.
        dev1.mark_item_proven_brc150(&tip_op, &origin_op, "image/png", Some("Fox #1"), None, None, 2_000).unwrap();
        let asset_id = "cc".repeat(20);
        let tok_tx = "dd".repeat(32);
        let dep_tx = "ee".repeat(32);
        dev1.mark_token_validated(&asset_id, &tok_tx, Some(&dep_tx), Some(0), 2_000).unwrap();

        // Replicate compact proof outcomes to Device 2.
        assert_eq!(dev2.list_unproven_items(10).unwrap().len(), 1);
        assert!(!dev2.is_token_validated(&asset_id, &tok_tx).unwrap());

        let exported_items = dev1.export_proven_items().unwrap();
        assert_eq!(exported_items.len(), 1);
        assert_eq!(dev2.apply_replicated_proven_items(&exported_items, 3_000).unwrap(), 1);
        assert_eq!(dev2.list_unproven_items(10).unwrap().len(), 0);
        let page = dev2.read_items_page("1sat", None, 10).unwrap();
        assert_eq!(page.items[0].authenticity_status, "proven_brc150");
        assert_eq!(page.items[0].origin_outpoint, origin_op);
        assert_eq!(page.items[0].name, "Fox #1");

        let exported_tokens = dev1.export_validated_tokens().unwrap();
        assert_eq!(exported_tokens.len(), 1);
        assert_eq!(dev2.apply_replicated_validated_tokens(&exported_tokens, 3_000).unwrap(), 1);
        assert!(dev2.is_token_validated(&asset_id, &tok_tx).unwrap());
        // Idempotent on repeat.
        assert_eq!(dev2.apply_replicated_validated_tokens(&exported_tokens, 4_000).unwrap(), 0);

        for p in [&p1, &p2] {
            let _ = std::fs::remove_file(p);
            let _ = std::fs::remove_file(format!("{}-wal", p.display()));
            let _ = std::fs::remove_file(format!("{}-shm", p.display()));
        }
    }

    #[test]
    fn terminal_proof_requests_due_landing_backoff_and_mined_conflict_work() {
        let path = temp_db("legacy-retry-stop");
        let store = AccountStore::open(&path, 2).unwrap();
        let tx_abandoned = "aa".repeat(32);
        let tx_rejected = "bb".repeat(32);
        let tx_backed_off = "cc".repeat(32);
        let tx_raw_old = "dd".repeat(32);
        let tx_raw_new = "ee".repeat(32);
        let tx_fresh = "ff".repeat(32);
        let parent_tx = "12".repeat(32);
        let mined_winner = "34".repeat(32);
        let now = 10_000_000i64;
        let interval = 30 * 60_000i64;

        store
            .with_writer(|conn| {
                for (txid, st, beef, cr, up) in [
                    (&tx_abandoned, "abandoned", None, 1_000i64, 1_000i64),
                    (&tx_rejected, "proven_rejected", None, 1_000, 1_000),
                    (&tx_backed_off, "queued", Some("beefhash"), 1_000, 1_000),
                    (&tx_raw_old, "signed", None, now - interval - 5_000, now - 1_000),
                    (&tx_raw_new, "signed", None, now - 60_000, now - 1_000),
                    (&tx_fresh, "accepted", Some("beefhash2"), now - 60_000, now - 2_000),
                ] {
                    conn.execute(
                        "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, beef_blob_hash, created_at_ms, updated_at_ms)
                         VALUES (?1, ?2, 1, -100, 10, '', ?3, ?4, ?5)",
                        params![txid, st, beef, cr, up],
                    )?;
                }
                // Terminal proof requests (simulating pre-fix DB rows).
                for txid in [&tx_abandoned, &tx_rejected, &tx_fresh] {
                    conn.execute(
                        "INSERT INTO proof_requests (txid, state, attempts, next_retry_at_ms, notified, updated_at_ms)
                         VALUES (?1, 'pending', 50, 0, 0, 1000)",
                        [txid],
                    )?;
                }
                // Backed-off broadcast outbox row.
                conn.execute(
                    "INSERT INTO outbox (id, kind, txid, payload_blob_hash, attempts, next_retry_at_ms, status, created_at_ms, updated_at_ms)
                     VALUES (?1, 'broadcast', ?2, 'beefhash', 5, ?3, 'queued', 1000, 1000)",
                    params![format!("broadcast:{tx_backed_off}"), tx_backed_off, now + 60_000],
                )?;
                // Mined competing spender of parent_tx.0.
                conn.execute(
                    "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, block_height, created_at_ms, updated_at_ms)
                     VALUES (?1, 'mined', 1, -100, 10, 'winner', 961905, 1000, 1000)",
                    [&mined_winner],
                )?;
                conn.execute(
                    "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, spent_by_txid, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 0, 1000, 'default', 'spent', 0, ?3, 1000, 1000)",
                    params![format!("{parent_tx}.0"), parent_tx, mined_winner],
                )?;
                Ok(())
            })
            .unwrap();

        // 1. enqueue_proof_request and list_due_proof_requests skip terminal rows; prune cleans them.
        assert!(!store.enqueue_proof_request(&tx_abandoned, now).unwrap());
        assert!(!store.enqueue_proof_request(&tx_rejected, now).unwrap());
        let due_proofs: Vec<String> = store
            .list_due_proof_requests(now, 10)
            .unwrap()
            .into_iter()
            .map(|r| r.txid)
            .collect();
        assert_eq!(due_proofs, vec![tx_fresh.clone()]);
        assert_eq!(store.prune_terminal_proof_requests().unwrap(), 2);

        // 2. list_due_unconfirmed_landing_txids skips backed-off outbox rows and throttles old raw-only rows.
        let due_landing = store.list_due_unconfirmed_landing_txids(now, interval, 10).unwrap();
        assert_eq!(due_landing, vec![tx_fresh.clone(), tx_raw_new.clone()]);

        // Once backoff expires and raw-only interval elapses, both become due again.
        let due_later = store
            .list_due_unconfirmed_landing_txids(now + interval + 1_000, interval, 10)
            .unwrap();
        assert!(due_later.contains(&tx_backed_off));
        assert!(due_later.contains(&tx_raw_old));

        // 3. Incoming unconfirmed receive rows are also polled for Seen on chain landing.
        let tx_incoming_unconf = "cc".repeat(32);
        store
            .record_received_activity_if_missing(
                &tx_incoming_unconf,
                22_000,
                "lilb.it casino payout",
                None,
                false,
                now,
            )
            .unwrap();
        let due_with_incoming = store
            .list_due_unconfirmed_landing_txids(now + interval + 1_000, interval, 20)
            .unwrap();
        assert!(due_with_incoming.contains(&tx_incoming_unconf));
        store
            .mark_tx_seen_with_ancestors(&tx_incoming_unconf, Some("SEEN_ON_NETWORK"), &[], now + interval + 2_000)
            .unwrap();
        let lc_map = store.list_tx_lifecycle_map(&[tx_incoming_unconf.clone()]).unwrap();
        assert_eq!(lc_map.get(&tx_incoming_unconf).map(|m| m.status.as_str()), Some("seen"));

        // 4. find_mined_input_conflict detects conflict for another tx, ignores the mined tx itself.
        let op = format!("{parent_tx}.0");
        assert_eq!(
            store.find_mined_input_conflict(&tx_raw_old, &[op.clone()]).unwrap(),
            Some((op.clone(), mined_winner.clone()))
        );
        assert_eq!(store.find_mined_input_conflict(&mined_winner, &[op]).unwrap(), None);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn get_blob_capped_and_prioritized_landing_query_prefer_fresh_sends() {
        let path = temp_db("landing-prioritized-cap");
        let store = AccountStore::open(&path, 2).unwrap();
        let now = 2_000_000_000_000i64;
        let fresh_window = 2 * 60_000i64;
        let stale_interval = 20_000i64;
        let raw_interval = 30 * 60_000i64;

        let small_hash = store.put_blob("beef", &[1u8; 64], now).unwrap();
        let big_hash = store.put_blob("beef", &[2u8; 512], now).unwrap();
        assert_eq!(store.get_blob_len(&small_hash).unwrap(), Some(64));
        assert_eq!(store.get_blob_len(&big_hash).unwrap(), Some(512));
        assert_eq!(store.get_blob_len("deadbeef").unwrap(), None);
        assert_eq!(store.get_blob_capped(&small_hash, 128).unwrap().map(|v| v.len()), Some(64));
        assert_eq!(store.get_blob_capped(&big_hash, 128).unwrap(), None);

        let tx_old_due = "11".repeat(32);
        let tx_old_throttled = "22".repeat(32);
        let tx_fresh = "33".repeat(32);
        store
            .with_writer(|conn| {
                for (txid, cr, up) in [
                    (&tx_old_due, now - 600_000, now - 30_000),
                    (&tx_old_throttled, now - 600_000, now - 5_000),
                    (&tx_fresh, now - 10_000, now - 1_000),
                ] {
                    conn.execute(
                        "INSERT INTO transactions (txid, status, is_outgoing, satoshis, fee_sats, description, beef_blob_hash, created_at_ms, updated_at_ms)
                         VALUES (?1, 'accepted', 1, -100, 10, '', ?2, ?3, ?4)",
                        params![txid, &small_hash, cr, up],
                    )?;
                }
                Ok(())
            })
            .unwrap();

        let due = store
            .list_due_unconfirmed_landing_txids_prioritized(
                now,
                fresh_window,
                stale_interval,
                raw_interval,
                10,
            )
            .unwrap();
        // Fresh send beats older stuck row even though older row has earlier updated_at_ms;
        // recently-polled older row (<20s ago) is throttled out.
        assert_eq!(due, vec![tx_fresh.clone(), tx_old_due.clone()]);

        // After stale_interval passes, the throttled older row becomes due too.
        let due_later = store
            .list_due_unconfirmed_landing_txids_prioritized(
                now + stale_interval,
                fresh_window,
                stale_interval,
                raw_interval,
                10,
            )
            .unwrap();
        assert_eq!(due_later[0], tx_fresh);
        assert!(due_later.contains(&tx_old_due));
        assert!(due_later.contains(&tx_old_throttled));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn seen_and_mined_descendant_heals_insufficient_fee_parent_without_promoting_invalidated() {
        let path = temp_db("cpfp-parent-seen");
        let store = AccountStore::open(&path, 2).unwrap();
        let now = 2_000_000_000_000i64;
        let parent_low_fee = "a1".repeat(32);
        let parent_double_spent = "a2".repeat(32);
        let child_cpfp = "b1".repeat(32);

        store
            .with_writer(|conn| {
                conn.execute(
                    "INSERT INTO transactions (txid, status, arc_status, failure_reason, is_outgoing, satoshis, fee_sats, description, beef_blob_hash, created_at_ms, updated_at_ms)
                     VALUES (?1, 'proven_rejected', 'REJECTED', 'TX_POLICY (39): insufficient-fee', 1, -100, 1, 'og low fee', 'beef_og', ?2, ?2)",
                    params![parent_low_fee, now],
                )?;
                conn.execute(
                    "INSERT INTO transactions (txid, status, arc_status, failure_reason, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms)
                     VALUES (?1, 'invalidated', 'DOUBLE_SPEND_ATTEMPTED', 'already spent', 1, -100, 1, 'ds parent', ?2, ?2)",
                    params![parent_double_spent, now],
                )?;
                conn.execute(
                    "INSERT INTO transactions (txid, status, arc_status, is_outgoing, satoshis, fee_sats, description, created_at_ms, updated_at_ms)
                     VALUES (?1, 'queued', 'PENDING_RETRY', 1, -50, 200, 'cpfp child', ?2, ?2)",
                    params![child_cpfp, now],
                )?;
                conn.execute(
                    "INSERT INTO activity_view (activity_id, txid, kind, direction, satoshis, status, title, sort_ts_ms)
                     VALUES ('tx:og', ?1, 'payment', 'out', -100, 'proven_rejected', 'OG', ?2)",
                    params![parent_low_fee, now],
                )?;
                conn.execute(
                    "INSERT INTO outbox (id, kind, txid, payload_blob_hash, attempts, next_retry_at_ms, status, last_error, created_at_ms, updated_at_ms)
                     VALUES (?1, 'broadcast', ?2, 'beef_og', 9, ?3, 'queued', 'TX_POLICY (39): insufficient-fee', ?4, ?4)",
                    params![format!("broadcast:{parent_low_fee}"), parent_low_fee, now + 60_000, now],
                )?;
                conn.execute(
                    "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, spent_by_txid, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 0, 1000, 'default', 'spent', 1, ?3, ?4, ?4)",
                    params![format!("{parent_low_fee}.0"), parent_low_fee, child_cpfp, now],
                )?;
                conn.execute(
                    "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 1, 500, 'default', 'quarantined', 1, ?3, ?3)",
                    params![format!("{parent_low_fee}.1"), parent_low_fee, now],
                )?;
                conn.execute(
                    "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, spent_by_txid, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 0, 500, 'default', 'spent', 1, ?3, ?4, ?4)",
                    params![format!("{parent_double_spent}.0"), parent_double_spent, child_cpfp, now],
                )?;
                Ok(())
            })
            .unwrap();

        // Before child is seen, parent has no seen/mined descendant.
        assert_eq!(store.find_seen_or_mined_descendant(&parent_low_fee).unwrap(), None);

        // Marking child seen promotes the low-fee parent to seen, closes its outbox,
        // clears failure_reason/last_error, un-quarantines change, and skips invalidated parent.
        let promoted = store
            .mark_tx_seen_with_ancestors(&child_cpfp, Some("SEEN_ON_NETWORK"), &[], now + 1_000)
            .unwrap();
        assert_eq!(promoted, 1);
        assert_eq!(
            store.find_seen_or_mined_descendant(&parent_low_fee).unwrap(),
            Some((child_cpfp.clone(), "seen".into()))
        );
        let (og_status, og_arc, og_reason, ds_status, ob_status, ob_err, chg_state): (
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            Option<String>,
            String,
        ) = store
            .with_reader(|conn| {
                let (st, arc, rs): (String, Option<String>, Option<String>) = conn.query_row(
                    "SELECT status, arc_status, failure_reason FROM transactions WHERE txid = ?1",
                    [&parent_low_fee],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                let ds: String = conn.query_row(
                    "SELECT status FROM transactions WHERE txid = ?1",
                    [&parent_double_spent],
                    |r| r.get(0),
                )?;
                let (obs, obe): (String, Option<String>) = conn.query_row(
                    "SELECT status, last_error FROM outbox WHERE txid = ?1",
                    [&parent_low_fee],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let cs: String = conn.query_row(
                    "SELECT state FROM utxos WHERE outpoint = ?1",
                    [format!("{parent_low_fee}.1")],
                    |r| r.get(0),
                )?;
                Ok((st, arc, rs, ds, obs, obe, cs))
            })
            .unwrap();
        assert_eq!(og_status, "seen");
        assert_eq!(og_arc.as_deref(), Some("SEEN_ON_NETWORK"));
        assert_eq!(og_reason, None);
        assert_eq!(ds_status, "invalidated");
        assert_eq!(ob_status, "delivered");
        assert_eq!(ob_err, None);
        assert_eq!(chg_state, "unconfirmed_change");
        assert!(store.requeue_outbox_broadcast_now(&parent_low_fee, now + 2_000).unwrap().is_none());

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn list_unproven_items_rotates_past_attempted_failures() {
        let path = std::env::temp_dir().join(format!(
            "handcash-brc150-unproven-rotate-{}.sqlite",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        let store = AccountStore::open(&path, 2).unwrap();
        let now = 1_700_000_000_000i64;
        for (ch, sort_key) in [('a', 300i64), ('b', 200), ('c', 100)] {
            let txid = ch.to_string().repeat(64);
            let op = format!("{txid}.0");
            store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: op.clone(),
                        txid,
                        vout: 0,
                        satoshis: 1,
                        basket: "1sat".into(),
                        state: UtxoState::Spendable,
                        is_change: false,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    now,
                )
                .unwrap();
            store
                .upsert_item(
                    &ItemCardRow {
                        outpoint: op.clone(),
                        origin_outpoint: op,
                        basket: "1sat".into(),
                        authenticity_status: "unproven".into(),
                        authenticity_reason: None,
                        verified_at_ms: None,
                        issuer_key: None,
                        name: String::new(),
                        mime: String::new(),
                        art_blob_hash: None,
                        sort_key,
                    },
                    now,
                )
                .unwrap();
        }

        let first = store.list_unproven_items(2).unwrap();
        assert_eq!(first.len(), 2);
        assert!(first[0].outpoint.starts_with("aaaa"));
        assert!(first[1].outpoint.starts_with("bbbb"));

        store
            .mark_item_brc150_attempted(&first[0].outpoint, "missing parent", now + 1_000)
            .unwrap();
        store
            .mark_item_brc150_attempted(&first[1].outpoint, "missing parent", now + 2_000)
            .unwrap();

        let second = store.list_unproven_items(2).unwrap();
        assert_eq!(second.len(), 2);
        assert!(second[0].outpoint.starts_with("cccc"), "never-attempted item must not be starved");
        assert!(second[1].outpoint.starts_with("aaaa"), "oldest attempted item should rotate next");

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn list_unproven_items_prioritizes_hidden_no_art_and_unverified_overlay_rows() {
        let path = std::env::temp_dir().join(format!(
            "handcash-brc150-unproven-noart-{}.sqlite",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        let store = AccountStore::open(&path, 2).unwrap();
        let now = 1_700_000_000_000i64;
        let rows = [
            ('a', 500i64, Some("art-a"), None),
            ('b', 400, None, Some("overlay_hydrating")),
            ('c', 300, None, Some("imported_brc38")),
            ('d', 200, None, None),
            ('e', 100, None, Some("missing parent")),
        ];
        for (ch, sort_key, art, reason) in rows {
            let txid = ch.to_string().repeat(64);
            let op = format!("{txid}.0");
            store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: op.clone(),
                        txid,
                        vout: 0,
                        satoshis: 1,
                        basket: "1sat".into(),
                        state: UtxoState::Spendable,
                        is_change: false,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    now,
                )
                .unwrap();
            store
                .upsert_item(
                    &ItemCardRow {
                        outpoint: op.clone(),
                        origin_outpoint: op,
                        basket: "1sat".into(),
                        authenticity_status: "unproven".into(),
                        authenticity_reason: reason.map(str::to_string),
                        verified_at_ms: None,
                        issuer_key: None,
                        name: String::new(),
                        mime: String::new(),
                        art_blob_hash: art.map(str::to_string),
                        sort_key,
                    },
                    now,
                )
                .unwrap();
        }

        let ordered = store.list_unproven_items(5).unwrap();
        let prefixes: Vec<&str> = ordered.iter().map(|r| &r.outpoint[..4]).collect();
        assert_eq!(prefixes, vec!["bbbb", "cccc", "dddd", "aaaa", "eeee"]);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn open_repairs_mined_unconfirmed_change_outputs() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-repair-mined-chg-{nanos}.sqlite3"));
        let tx_mined = "11".repeat(32);
        let op_mined = format!("{tx_mined}.0");
        let tx_unmined = "22".repeat(32);
        let op_unmined = format!("{tx_unmined}.0");
        {
            let store = AccountStore::open(&path, 1).unwrap();
            store
                .with_writer(|conn| {
                    conn.execute(
                        "INSERT INTO transactions (txid, status, is_outgoing, satoshis, description, created_at_ms, updated_at_ms)
                         VALUES (?1, 'mined', 1, -100, 'mined tx', 1000, 1000),
                                (?2, 'seen', 1, -100, 'seen tx', 1001, 1001)",
                        params![tx_mined, tx_unmined],
                    )?;
                    conn.execute(
                        "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, created_at_ms, updated_at_ms)
                         VALUES (?1, ?2, 0, 5000, 'default', 'unconfirmed_change', 1, 1000, 1000),
                                (?3, ?4, 0, 6000, 'default', 'unconfirmed_change', 1, 1001, 1001)",
                        params![op_mined, tx_mined, op_unmined, tx_unmined],
                    )?;
                    Ok(())
                })
                .unwrap();
        }
        let reopened = AccountStore::open(&path, 1).unwrap();
        let st_mined: String = reopened
            .with_writer(|conn| {
                conn.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&op_mined], |r| r.get(0))
                    .map_err(Into::into)
            })
            .unwrap();
        let st_unmined: String = reopened
            .with_writer(|conn| {
                conn.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&op_unmined], |r| r.get(0))
                    .map_err(Into::into)
            })
            .unwrap();
        assert_eq!(st_mined, "spendable");
        assert_eq!(st_unmined, "unconfirmed_change");

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }
}
