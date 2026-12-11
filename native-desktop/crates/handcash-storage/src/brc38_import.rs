// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Non-destructive BRC-38 JSON -> SQLite WAL bootstrap importer.
//!
//! Splits legacy fat BRC-38 rows (`outputs`, `transactions`, `provenTxs`, `provenTxReqs`)
//! into hot indexed SQLite metadata tables + deduplicated SHA-256 cold blobs.

use crate::store::{AccountStore, StorageError, UtxoState};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use handcash_primitives::encoding::{encode_hex, sha256};
use rusqlite::{params, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Brc38ImportStats {
    pub transactions: usize,
    pub utxos: usize,
    pub items: usize,
    pub blobs_written: usize,
    pub skipped_retired_proof_reqs: usize,
}

fn decode_b64(val: Option<&Value>) -> Option<Vec<u8>> {
    let s = val?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    BASE64.decode(s).ok()
}

fn parse_ts_ms(val: Option<&Value>, fallback: i64) -> i64 {
    crate::parse_timestamp_ms(val).unwrap_or(fallback)
}

/// Build a UTXO's `derivation_json` from a BRC-38 / Toolbox output row, preserving
/// `customInstructions` and merging/synthesizing top-level BRC-29 `derivationPrefix`,
/// `derivationSuffix`, and `senderIdentityKey` fields when present.
pub fn extract_output_derivation_json(row: &Value) -> Option<String> {
    let custom = row
        .get("customInstructions")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let prefix = row
        .get("derivationPrefix")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let suffix = row
        .get("derivationSuffix")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let sender = row
        .get("senderIdentityKey")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (custom, prefix, suffix) {
        (Some(ci), Some(p), Some(s)) => {
            if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(ci) {
                let has_prefix = map
                    .get("derivationPrefix")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|v| !v.is_empty());
                let has_suffix = map
                    .get("derivationSuffix")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|v| !v.is_empty());
                if !has_prefix {
                    map.insert("derivationPrefix".into(), Value::String(p.to_string()));
                }
                if !has_suffix {
                    map.insert("derivationSuffix".into(), Value::String(s.to_string()));
                }
                if let Some(sik) = sender {
                    let has_sender = map
                        .get("senderIdentityKey")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|v| !v.is_empty());
                    if !has_sender {
                        map.insert("senderIdentityKey".into(), Value::String(sik.to_string()));
                    }
                }
                return Some(Value::Object(map).to_string());
            }
            Some(ci.to_string())
        }
        (Some(ci), _, _) => Some(ci.to_string()),
        (None, Some(p), Some(s)) => {
            let mut map = serde_json::Map::new();
            map.insert("type".into(), Value::String("brc29".into()));
            map.insert("derivationPrefix".into(), Value::String(p.to_string()));
            map.insert("derivationSuffix".into(), Value::String(s.to_string()));
            if let Some(sik) = sender {
                map.insert("senderIdentityKey".into(), Value::String(sik.to_string()));
            }
            Some(Value::Object(map).to_string())
        }
        _ => None,
    }
}

fn merge_output_tags_into_derivation_json(base: Option<String>, tags: &[String]) -> Option<String> {
    if tags.is_empty() {
        return base;
    }
    let tag_values: Vec<Value> = tags.iter().map(|t| Value::String(t.clone())).collect();
    match base {
        Some(raw) => {
            if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(&raw) {
                let merged = match map.get_mut("tags").and_then(Value::as_array_mut) {
                    Some(existing) => {
                        for t in tags {
                            if !existing.iter().any(|v| v.as_str() == Some(t.as_str())) {
                                existing.push(Value::String(t.clone()));
                            }
                        }
                        true
                    }
                    None => false,
                };
                if !merged {
                    map.insert("tags".into(), Value::Array(tag_values));
                }
                Some(Value::Object(map).to_string())
            } else {
                let mut map = serde_json::Map::new();
                map.insert("customInstructions".into(), Value::String(raw));
                map.insert("tags".into(), Value::Array(tag_values));
                Some(Value::Object(map).to_string())
            }
        }
        None => {
            let mut map = serde_json::Map::new();
            map.insert("tags".into(), Value::Array(tag_values));
            Some(Value::Object(map).to_string())
        }
    }
}

struct ProvenMeta {
    height: Option<i64>,
    merkle_root: Option<String>,
    raw_hash: Option<String>,
    bump_hash: Option<String>,
}

/// Import a BRC-38 JSON document into SQLite WAL tables + deduplicated cold blobs.
/// Never overwrites `spent` UTXOs or downgrades `proven_brc150` items.
pub fn import_brc38_json(
    store: &AccountStore,
    json: &str,
    now_ms: i64,
) -> Result<Brc38ImportStats, StorageError> {
    let root: Value = serde_json::from_str(json)
        .map_err(|e| StorageError::InvalidInput(format!("invalid BRC-38 JSON: {e}")))?;
    let Some(tables) = root.get("tables").and_then(|t| t.as_object()) else {
        return Err(StorageError::InvalidInput(
            "BRC-38 document missing tables object".into(),
        ));
    };

    let mut stats = Brc38ImportStats::default();

    store.with_writer(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // 1. Basket ID -> Basket Name map.
        let mut baskets: HashMap<i64, String> = HashMap::new();
        if let Some(rows) = tables.get("outputBaskets").and_then(|v| v.as_array()) {
            for row in rows {
                if let (Some(id), Some(name)) = (
                    row.get("basketId").and_then(|v| v.as_i64()),
                    row.get("name").and_then(|v| v.as_str()),
                ) {
                    baskets.insert(id, name.to_string());
                }
            }
        }

        // 1b. OutputTag ID -> tag string & outputId -> Vec<tag> (preserves BNT/IPT metadata tags).
        let mut output_tags: HashMap<i64, String> = HashMap::new();
        if let Some(rows) = tables.get("outputTags").and_then(|v| v.as_array()) {
            for row in rows {
                let deleted = row.get("isDeleted").and_then(|v| v.as_bool()).unwrap_or(false)
                    || row.get("isDeleted").and_then(|v| v.as_i64()) == Some(1);
                if deleted {
                    continue;
                }
                if let (Some(id), Some(tag)) = (
                    row.get("outputTagId").and_then(|v| v.as_i64()),
                    row.get("tag").and_then(|v| v.as_str()),
                ) {
                    let t = tag.trim();
                    if !t.is_empty() {
                        output_tags.insert(id, t.to_string());
                    }
                }
            }
        }
        let mut tags_by_output_id: HashMap<i64, Vec<String>> = HashMap::new();
        for map_key in ["outputTagMap", "outputTagsMap"] {
            if let Some(rows) = tables.get(map_key).and_then(|v| v.as_array()) {
                for row in rows {
                    let deleted = row.get("isDeleted").and_then(|v| v.as_bool()).unwrap_or(false)
                        || row.get("isDeleted").and_then(|v| v.as_i64()) == Some(1);
                    if deleted {
                        continue;
                    }
                    if let (Some(out_id), Some(tag_id)) = (
                        row.get("outputId").and_then(|v| v.as_i64()),
                        row.get("outputTagId").and_then(|v| v.as_i64()),
                    ) {
                        if let Some(tag) = output_tags.get(&tag_id) {
                            let list = tags_by_output_id.entry(out_id).or_default();
                            if !list.iter().any(|existing| existing == tag) {
                                list.push(tag.clone());
                            }
                        }
                    }
                }
            }
        }

        // 2. ProvenTxs: store rawTx & merklePath once in cold blobs, indexed by provenTxId.
        let mut proven_by_id: HashMap<i64, ProvenMeta> = HashMap::new();
        if let Some(rows) = tables.get("provenTxs").and_then(|v| v.as_array()) {
            for row in rows {
                let Some(pid) = row.get("provenTxId").and_then(|v| v.as_i64()) else {
                    continue;
                };
                if row.get("txid").and_then(|v| v.as_str()).is_none() {
                    continue;
                }
                let height = row.get("height").and_then(|v| v.as_i64());
                let merkle_root = row
                    .get("merkleRoot")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let raw_hash = decode_b64(row.get("rawTx")).map(|b| {
                    let h = encode_hex(&sha256(&b));
                    let inserted = tx
                        .execute(
                            "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                             VALUES (?1, 'raw_tx', ?2, ?3, ?4)",
                            params![h, b.len() as i64, b, now_ms],
                        )
                        .unwrap_or(0);
                    if inserted > 0 {
                        stats.blobs_written += 1;
                    }
                    h
                });
                let bump_hash = decode_b64(row.get("merklePath")).map(|b| {
                    let h = encode_hex(&sha256(&b));
                    let inserted = tx
                        .execute(
                            "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                             VALUES (?1, 'bump', ?2, ?3, ?4)",
                            params![h, b.len() as i64, b, now_ms],
                        )
                        .unwrap_or(0);
                    if inserted > 0 {
                        stats.blobs_written += 1;
                    }
                    h
                });
                proven_by_id.insert(
                    pid,
                    ProvenMeta {
                        height,
                        merkle_root,
                        raw_hash,
                        bump_hash,
                    },
                );
            }
        }

        // 3. Transactions table + transactionId -> txid map.
        let mut txid_by_row_id: HashMap<i64, String> = HashMap::new();
        let mut tx_status_by_row_id: HashMap<i64, String> = HashMap::new();
        if let Some(rows) = tables.get("transactions").and_then(|v| v.as_array()) {
            for (idx, row) in rows.iter().enumerate() {
                let row_id = row.get("transactionId").and_then(|v| v.as_i64()).unwrap_or(0);
                let Some(txid_raw) = row.get("txid").and_then(|v| v.as_str()) else {
                    continue;
                };
                let txid = txid_raw.trim().to_ascii_lowercase();
                if txid.is_empty() {
                    continue;
                }
                if row_id > 0 {
                    txid_by_row_id.insert(row_id, txid.clone());
                }
                let raw_status = row
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unproven");
                let proven_id = row.get("provenTxId").and_then(|v| v.as_i64());
                let proven = proven_id.and_then(|id| proven_by_id.get(&id));
                let status = if proven.is_some() || raw_status == "completed" {
                    "mined"
                } else if raw_status == "failed" {
                    "abandoned"
                } else {
                    "signed"
                };
                if row_id > 0 {
                    tx_status_by_row_id.insert(row_id, status.to_string());
                }

                let is_outgoing = row.get("isOutgoing").and_then(|v| v.as_bool()).unwrap_or(false);
                let satoshis = row.get("satoshis").and_then(|v| v.as_i64()).unwrap_or(0);
                let description = row
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let ts = parse_ts_ms(
                    row.get("created_at")
                        .or_else(|| row.get("createdAt"))
                        .or_else(|| row.get("updated_at"))
                        .or_else(|| row.get("updatedAt")),
                    now_ms - (rows.len() - idx) as i64,
                );

                let raw_hash = proven
                    .and_then(|p| p.raw_hash.clone())
                    .or_else(|| {
                        decode_b64(row.get("rawTx")).map(|b| {
                            let h = encode_hex(&sha256(&b));
                            if tx
                                .execute(
                                    "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                                     VALUES (?1, 'raw_tx', ?2, ?3, ?4)",
                                    params![h, b.len() as i64, b, now_ms],
                                )
                                .unwrap_or(0)
                                > 0
                            {
                                stats.blobs_written += 1;
                            }
                            h
                        })
                    });
                let beef_hash = decode_b64(row.get("inputBEEF")).map(|b| {
                    let h = encode_hex(&sha256(&b));
                    if tx
                        .execute(
                            "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                             VALUES (?1, 'beef', ?2, ?3, ?4)",
                            params![h, b.len() as i64, b, now_ms],
                        )
                        .unwrap_or(0)
                        > 0
                    {
                        stats.blobs_written += 1;
                    }
                    h
                });
                let bump_hash = proven.and_then(|p| p.bump_hash.clone());
                let height = proven.and_then(|p| p.height);
                let merkle_root = proven.and_then(|p| p.merkle_root.clone());

                tx.execute(
                    "INSERT INTO transactions (
                        txid, status, is_outgoing, satoshis, fee_sats, description,
                        block_height, merkle_root, raw_blob_hash, beef_blob_hash, bump_blob_hash,
                        created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                     ON CONFLICT(txid) DO UPDATE SET
                        status = CASE WHEN transactions.status = 'mined' THEN 'mined' ELSE excluded.status END,
                        block_height = COALESCE(transactions.block_height, excluded.block_height),
                        merkle_root = COALESCE(transactions.merkle_root, excluded.merkle_root),
                        raw_blob_hash = COALESCE(transactions.raw_blob_hash, excluded.raw_blob_hash),
                        beef_blob_hash = COALESCE(transactions.beef_blob_hash, excluded.beef_blob_hash),
                        bump_blob_hash = COALESCE(transactions.bump_blob_hash, excluded.bump_blob_hash),
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        txid,
                        status,
                        if is_outgoing { 1 } else { 0 },
                        satoshis,
                        description,
                        height,
                        merkle_root,
                        raw_hash,
                        beef_hash,
                        bump_hash,
                        ts,
                        now_ms,
                    ],
                )?;

                let act_id = format!("tx:{txid}");
                let dir = if is_outgoing { "out" } else { "in" };
                tx.execute(
                    "INSERT OR REPLACE INTO activity_view (
                        activity_id, txid, kind, direction, satoshis, status,
                        title, counterparty, app_origin, sort_ts_ms
                     ) VALUES (?1, ?2, 'tx', ?3, ?4, ?5, ?6, NULL, NULL, ?7)",
                    params![act_id, txid, dir, satoshis, status, description, ts],
                )?;
                stats.transactions += 1;
            }
        }

        // 4. Proof requests: skip retired completed+proven ones immediately (stops 36MB bloat).
        if let Some(rows) = tables.get("provenTxReqs").and_then(|v| v.as_array()) {
            for row in rows {
                let status = row.get("status").and_then(|v| v.as_str()).unwrap_or("");
                let notified = row.get("notified").and_then(|v| v.as_bool()).unwrap_or(false)
                    || row.get("notified").and_then(|v| v.as_i64()) == Some(1);
                let proven_id = row.get("provenTxId").and_then(|v| v.as_i64());
                if status == "completed" && notified && proven_id.is_some_and(|id| proven_by_id.contains_key(&id)) {
                    stats.skipped_retired_proof_reqs += 1;
                    continue;
                }
                if let Some(txid) = row.get("txid").and_then(|v| v.as_str()) {
                    let txid_lc = txid.trim().to_ascii_lowercase();
                    if !txid_lc.is_empty() {
                        if let Some(raw_bytes) = decode_b64(row.get("rawTx")) {
                            let h = encode_hex(&sha256(&raw_bytes));
                            if tx
                                .execute(
                                    "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                                     VALUES (?1, 'raw_tx', ?2, ?3, ?4)",
                                    params![h, raw_bytes.len() as i64, raw_bytes, now_ms],
                                )
                                .unwrap_or(0)
                                > 0
                            {
                                stats.blobs_written += 1;
                            }
                            let _ = tx.execute(
                                "UPDATE transactions
                                 SET raw_blob_hash = COALESCE(raw_blob_hash, ?1),
                                     updated_at_ms = ?2
                                 WHERE txid = ?3",
                                params![h, now_ms, txid_lc],
                            );
                        }
                        tx.execute(
                            "INSERT OR IGNORE INTO proof_requests (txid, state, attempts, next_retry_at_ms, notified, updated_at_ms)
                             VALUES (?1, ?2, 0, ?3, ?4, ?3)",
                            params![txid_lc, if status == "completed" { "completed" } else { "pending" }, now_ms, if notified { 1 } else { 0 }],
                        )?;
                    }
                }
            }
        }

        // 5. Outputs -> hot `utxos` + `items` (for 1sat / bntft / bntnft) + cold `blobs` for scripts.
        if let Some(rows) = tables.get("outputs").and_then(|v| v.as_array()) {
            for (idx, row) in rows.iter().enumerate() {
                let tx_row_id = row.get("transactionId").and_then(|v| v.as_i64()).unwrap_or(0);
                let txid = row
                    .get("txid")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .or_else(|| txid_by_row_id.get(&tx_row_id).cloned());
                let Some(txid) = txid else {
                    continue;
                };
                let vout = row.get("vout").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let outpoint = format!("{txid}.{vout}");
                let satoshis = row.get("satoshis").and_then(|v| v.as_i64()).unwrap_or(0).max(0);
                let basket = row
                    .get("basketId")
                    .and_then(|v| v.as_i64())
                    .and_then(|id| baskets.get(&id).cloned())
                    .unwrap_or_else(|| "default".into());
                let spendable = row.get("spendable").and_then(|v| v.as_bool()).unwrap_or(false)
                    || row.get("spendable").and_then(|v| v.as_i64()) == Some(1);
                let is_change = row.get("change").and_then(|v| v.as_bool()).unwrap_or(false)
                    || row.get("change").and_then(|v| v.as_i64()) == Some(1);
                let spent_by_row = row.get("spentBy").and_then(|v| v.as_i64());
                let spent_by_txid = spent_by_row.and_then(|id| txid_by_row_id.get(&id).cloned());
                let creator_status = tx_status_by_row_id
                    .get(&tx_row_id)
                    .map(String::as_str)
                    .unwrap_or("mined");

                let state = if spent_by_row.is_some() {
                    UtxoState::Spent
                } else if spendable {
                    UtxoState::Spendable
                } else if is_change && creator_status == "signed" {
                    UtxoState::UnconfirmedChange
                } else {
                    UtxoState::Spent
                };

                let script_hash = decode_b64(row.get("lockingScript")).map(|b| {
                    let h = encode_hex(&sha256(&b));
                    if tx
                        .execute(
                            "INSERT OR IGNORE INTO blobs (sha256, kind, byte_len, data, created_at_ms)
                             VALUES (?1, 'script', ?2, ?3, ?4)",
                            params![h, b.len() as i64, b, now_ms],
                        )
                        .unwrap_or(0)
                        > 0
                    {
                        stats.blobs_written += 1;
                    }
                    h
                });

                let output_id = row.get("outputId").and_then(|v| v.as_i64()).unwrap_or(idx as i64);
                let row_tags = tags_by_output_id
                    .get(&output_id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let derivation_json = merge_output_tags_into_derivation_json(
                    extract_output_derivation_json(row),
                    row_tags,
                );

                tx.execute(
                    "INSERT INTO utxos (
                        outpoint, txid, vout, satoshis, basket, state, is_change,
                        derivation_json, script_blob_hash, spent_by_txid, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                     ON CONFLICT(outpoint) DO UPDATE SET
                        state = CASE WHEN utxos.state = 'spent' THEN 'spent' ELSE excluded.state END,
                        derivation_json = CASE
                            WHEN utxos.derivation_json IS NULL OR TRIM(utxos.derivation_json) = '' THEN excluded.derivation_json
                            ELSE utxos.derivation_json
                        END,
                        spent_by_txid = COALESCE(utxos.spent_by_txid, excluded.spent_by_txid),
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        outpoint,
                        txid,
                        vout,
                        satoshis,
                        basket,
                        state.as_str(),
                        if is_change { 1 } else { 0 },
                        derivation_json,
                        script_hash,
                        spent_by_txid,
                        output_id,
                        now_ms,
                    ],
                )?;
                stats.utxos += 1;

                if matches!(basket.as_str(), "1sat" | "bntft" | "bntnft") {
                    tx.execute(
                        "INSERT OR IGNORE INTO items (
                            outpoint, origin_outpoint, basket, authenticity_status,
                            authenticity_reason, name, mime, sort_key, updated_at_ms
                         ) VALUES (?1, ?1, ?2, 'unproven', 'imported_brc38', '', '', ?3, ?4)",
                        params![outpoint, basket, output_id, now_ms],
                    )?;
                    stats.items += 1;
                }
            }
        }

        tx.commit()?;
        Ok(stats)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn imports_brc38_splitting_cold_blobs_and_skipping_retired_proof_reqs() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-import-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();

        let txid1 = "aa".repeat(32);
        let raw_b64 = BASE64.encode(b"fake-raw-tx-bytes");
        let script_b64 = BASE64.encode(b"fake-locking-script");
        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [
                    { "basketId": 1, "name": "default" },
                    { "basketId": 2, "name": "1sat" }
                ],
                "provenTxs": [
                    { "provenTxId": 10, "txid": txid1, "height": 900000, "merkleRoot": "bb".repeat(32), "rawTx": raw_b64 }
                ],
                "provenTxReqs": [
                    { "provenTxReqId": 99, "txid": txid1, "status": "completed", "notified": true, "provenTxId": 10, "rawTx": raw_b64 }
                ],
                "transactions": [
                    { "transactionId": 5, "txid": txid1, "status": "completed", "provenTxId": 10, "isOutgoing": false, "satoshis": 25000, "description": "Deposit" }
                ],
                "outputs": [
                    { "outputId": 101, "transactionId": 5, "vout": 0, "satoshis": 25000, "basketId": 1, "spendable": true, "change": true, "lockingScript": script_b64 },
                    { "outputId": 102, "transactionId": 5, "vout": 1, "satoshis": 1, "basketId": 2, "spendable": true, "change": false, "lockingScript": script_b64 }
                ]
            }
        });

        let stats = import_brc38_json(&store, &doc.to_string(), 10_000).unwrap();
        assert_eq!(stats.transactions, 1);
        assert_eq!(stats.utxos, 2);
        assert_eq!(stats.items, 1);
        assert_eq!(stats.skipped_retired_proof_reqs, 1);
        // raw_tx + 1 deduplicated lockingScript (shared by both outputs!).
        assert_eq!(stats.blobs_written, 2);

        let bal = store.balance_summary().unwrap();
        assert_eq!(bal.spendable_sats, 25_000);
        assert_eq!(bal.item_count, 1);
        assert_eq!(
            store.get_tx_source_bytes(&txid1).unwrap(),
            Some(("raw".into(), b"fake-raw-tx-bytes".to_vec()))
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn imports_raw_tx_from_proven_tx_reqs_for_unproven_transactions() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-req-raw-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();

        let txid = "cc".repeat(32);
        let raw_b64 = BASE64.encode(b"unproven-req-raw-tx");
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "unproven", "isOutgoing": true, "satoshis": 55319, "description": "Import P2PKH" }
                ],
                "provenTxReqs": [
                    { "provenTxReqId": 1, "txid": txid, "status": "unmined", "notified": false, "rawTx": raw_b64 }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 55319, "basketId": 1, "spendable": true, "change": true }
                ]
            }
        });

        import_brc38_json(&store, &doc.to_string(), 10_000).unwrap();
        assert_eq!(
            store.get_tx_source_bytes(&txid).unwrap(),
            Some(("raw".into(), b"unproven-req-raw-tx".to_vec()))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn import_parses_iso8601_and_epoch_second_timestamps() {
        let path = std::env::temp_dir().join(format!("hc-brc38-ts-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let store = AccountStore::open(&path, 2).unwrap();
        let tx1 = "11".repeat(32);
        let tx2 = "22".repeat(32);
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": tx1, "status": "completed", "isOutgoing": false, "satoshis": 500, "description": "ISO UTC", "created_at": "2026-01-15T12:34:56.789Z" },
                    { "transactionId": 2, "txid": tx2, "status": "completed", "isOutgoing": true, "satoshis": -100, "description": "ISO Offset", "created_at": "2026-01-15T14:34:56+02:00" }
                ],
                "outputs": []
            }
        });
        import_brc38_json(&store, &doc.to_string(), 999).unwrap();
        let page = store.read_activity_page(None, 10).unwrap();
        assert_eq!(page.rows.len(), 2);
        // 2026-01-15T12:34:56.789Z = 1768480496789 ms; 2026-01-15T14:34:56+02:00 = 1768480496000 ms
        assert_eq!(page.rows[0].sort_ts_ms, 1_768_480_496_789);
        assert_eq!(page.rows[1].sort_ts_ms, 1_768_480_496_000);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn import_preserves_brc29_derivation_columns_and_backfills_existing_unkeyed_utxo() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-deriv-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();

        let txid = "dd".repeat(32);
        let unkeyed_doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "completed", "isOutgoing": true, "satoshis": -100, "description": "Prev" }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 1, "satoshis": 12000, "basketId": 1, "spendable": true, "change": true }
                ]
            }
        });
        import_brc38_json(&store, &unkeyed_doc.to_string(), 1_000).unwrap();
        assert!(store.has_unkeyed_funding_utxos().unwrap());

        // Re-importing with top-level BRC-29 derivationPrefix/derivationSuffix (no customInstructions)
        // must synthesize derivation_json and backfill the previously-unkeyed UTXO.
        let keyed_doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "completed", "isOutgoing": true, "satoshis": -100, "description": "Prev" }
                ],
                "outputs": [
                    {
                        "outputId": 1,
                        "transactionId": 1,
                        "vout": 1,
                        "satoshis": 12000,
                        "basketId": 1,
                        "spendable": true,
                        "change": true,
                        "derivationPrefix": "cHJl",
                        "derivationSuffix": "c3Vm",
                        "senderIdentityKey": "02" .repeat(33)
                    }
                ]
            }
        });
        import_brc38_json(&store, &keyed_doc.to_string(), 2_000).unwrap();
        assert!(!store.has_unkeyed_funding_utxos().unwrap());
        let utxos = store.list_spendable_funding_utxos().unwrap();
        assert_eq!(utxos.len(), 1);
        let dj: Value = serde_json::from_str(utxos[0].derivation_json.as_deref().unwrap()).unwrap();
        assert_eq!(dj["derivationPrefix"].as_str(), Some("cHJl"));
        assert_eq!(dj["derivationSuffix"].as_str(), Some("c3Vm"));
        assert_eq!(dj["senderIdentityKey"].as_str(), Some("02".repeat(33).as_str()));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn imports_brc38_output_tags_into_derivation_json_for_bnt_nfts_and_tokens() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-bnt-tags-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();

        let txid = "dd".repeat(32);
        let asset_id = "ab".repeat(20);
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 7, "name": "bntnft" }],
                "outputTags": [
                    { "outputTagId": 1, "tag": "bnt", "isDeleted": false },
                    { "outputTagId": 2, "tag": format!("bntnft:{asset_id}"), "isDeleted": false },
                    { "outputTagId": 3, "tag": "name:Dragon Sword", "isDeleted": false }
                ],
                "outputTagMap": [
                    { "outputId": 77, "outputTagId": 1, "isDeleted": false },
                    { "outputId": 77, "outputTagId": 2, "isDeleted": false },
                    { "outputId": 77, "outputTagId": 3, "isDeleted": false }
                ],
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "completed", "isOutgoing": false, "satoshis": 1, "description": "BNT NFT" }
                ],
                "outputs": [
                    {
                        "outputId": 77,
                        "transactionId": 1,
                        "vout": 0,
                        "satoshis": 1,
                        "basketId": 7,
                        "spendable": true,
                        "change": false,
                        "customInstructions": "{\"kind\":\"item\"}"
                    }
                ]
            }
        });

        import_brc38_json(&store, &doc.to_string(), 3_000).unwrap();
        let rows = store.list_all_bnt_basket_utxos().unwrap();
        assert_eq!(rows.len(), 1);
        let dj: Value = serde_json::from_str(rows[0].0.derivation_json.as_deref().unwrap()).unwrap();
        let tags: Vec<&str> = dj["tags"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(tags.contains(&"bnt"));
        assert!(tags.contains(&format!("bntnft:{asset_id}").as_str()));
        assert!(tags.contains(&"name:Dragon Sword"));

        let _ = std::fs::remove_file(&path);
    }
}
