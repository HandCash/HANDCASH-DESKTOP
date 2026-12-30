// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Non-destructive BRC-38 JSON -> SQLite WAL bootstrap importer.
//!
//! Splits legacy fat BRC-38 rows (`outputs`, `transactions`, `provenTxs`, `provenTxReqs`)
//! into hot indexed SQLite metadata tables + deduplicated SHA-256 cold blobs.

use crate::store::{AccountStore, StorageError, UtxoState};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use handcash_primitives::encoding::{encode_hex, sha256};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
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
    #[serde(default)]
    pub skipped_unverified_outputs: usize,
}

/// Summary of non-destructive custody-journal replay into SQLite (`utxos` + `items`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustodyReplayStats {
    pub utxos_upserted: usize,
    pub items_upserted: usize,
    pub skipped_spent: usize,
    pub skipped_released: usize,
    pub skipped_other: usize,
}

fn is_asset_item_basket(basket: &str) -> bool {
    matches!(basket, "1sat" | "bntft" | "bntnft" | "iptft" | "iptnft")
}

fn extract_item_catalog_metadata(
    derivation_json: Option<&str>,
    tags: &[String],
    fallback_outpoint: &str,
) -> (String, String, String, Option<String>) {
    let mut origin: Option<String> = None;
    let mut name = String::new();
    let mut mime = String::new();
    let mut issuer: Option<String> = None;

    if let Some(raw) = derivation_json {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
            if let Some(v) = map.get("origin").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                origin = Some(v.to_string());
            }
            if let Some(v) = map.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                name = v.to_string();
            }
            if let Some(v) = map
                .get("mimeType")
                .or_else(|| map.get("mime"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                mime = v.to_string();
            }
            if let Some(v) = map
                .get("issuer")
                .or_else(|| map.get("issuerKey"))
                .or_else(|| map.get("issuerIdentityKey"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                issuer = Some(v.to_ascii_lowercase());
            }
        }
    }

    for tag in tags {
        if origin.is_none() {
            if let Some(rest) = tag.strip_prefix("origin:").map(str::trim).filter(|s| !s.is_empty()) {
                origin = Some(rest.to_string());
            }
        }
        if name.is_empty() {
            if let Some(rest) = tag.strip_prefix("name:").map(str::trim).filter(|s| !s.is_empty()) {
                name = rest.to_string();
            }
        }
    }

    (origin.unwrap_or_else(|| fallback_outpoint.to_string()), name, mime, issuer)
}

fn normalize_journal_outpoint(raw: &str) -> Option<(String, String, u32)> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let (txid, vout_str) = trimmed.rsplit_once('.').or_else(|| trimmed.rsplit_once('_'))?;
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let vout: u32 = vout_str.parse().ok()?;
    Some((format!("{txid}.{vout}"), txid.to_string(), vout))
}

/// Replay `custody.journal` entries (`wallet payment` and `basket insertion` recipes) into
/// SQLite `utxos` and `items` non-destructively. Never resurrects already-spent UTXOs or
/// downgrades `proven_brc150` authenticity.
pub fn replay_custody_journal_entries(
    store: &AccountStore,
    entries: &[Value],
    now_ms: i64,
) -> Result<CustodyReplayStats, StorageError> {
    use std::collections::HashSet;
    let mut stats = CustodyReplayStats::default();
    if entries.is_empty() {
        return Ok(stats);
    }

    let mut spent: HashSet<String> = HashSet::new();
    let mut released: HashSet<String> = HashSet::new();
    for entry in entries {
        let kind = entry.get("k").and_then(Value::as_str).unwrap_or("");
        let Some(op_raw) = entry.get("op").and_then(Value::as_str) else {
            continue;
        };
        let Some((op, _, _)) = normalize_journal_outpoint(op_raw) else {
            continue;
        };
        match kind {
            "spent" => { spent.insert(op); }
            "released" => { released.insert(op); }
            _ => {}
        }
    }

    store.with_writer(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (idx, entry) in entries.iter().enumerate() {
            if entry.get("k").and_then(Value::as_str) != Some("out") {
                continue;
            }
            let Some(op_raw) = entry.get("op").and_then(Value::as_str) else {
                stats.skipped_other += 1;
                continue;
            };
            let Some((outpoint, txid, vout)) = normalize_journal_outpoint(op_raw) else {
                stats.skipped_other += 1;
                continue;
            };
            if spent.contains(&outpoint) {
                stats.skipped_spent += 1;
                continue;
            }
            let satoshis = entry.get("sats").and_then(Value::as_i64).unwrap_or(0).max(0);
            let Some(recipe) = entry.get("r").and_then(Value::as_object) else {
                stats.skipped_other += 1;
                continue;
            };
            let protocol = recipe.get("p").and_then(Value::as_str).unwrap_or("");
            let (basket, is_change, derivation_json, tags): (String, i64, Option<String>, Vec<String>) = match protocol {
                "wallet payment" => {
                    let prefix = recipe.get("prefix").and_then(Value::as_str).map(str::trim).unwrap_or("");
                    let suffix = recipe.get("suffix").and_then(Value::as_str).map(str::trim).unwrap_or("");
                    if prefix.is_empty() || suffix.is_empty() {
                        stats.skipped_other += 1;
                        continue;
                    }
                    let mut map = serde_json::Map::new();
                    map.insert("type".into(), Value::String("brc29".into()));
                    map.insert("derivationPrefix".into(), Value::String(prefix.to_string()));
                    map.insert("derivationSuffix".into(), Value::String(suffix.to_string()));
                    if let Some(sender) = recipe.get("sender").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                        map.insert("senderIdentityKey".into(), Value::String(sender.to_ascii_lowercase()));
                    }
                    ("default".to_string(), 1, Some(Value::Object(map).to_string()), Vec::new())
                }
                "basket insertion" => {
                    if released.contains(&outpoint) {
                        stats.skipped_released += 1;
                        continue;
                    }
                    let basket = recipe
                        .get("basket")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("default")
                        .to_string();
                    let ci = recipe
                        .get("ci")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let tags: Vec<String> = recipe
                        .get("tags")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                                .collect()
                        })
                        .unwrap_or_default();
                    let dj = merge_output_tags_into_derivation_json(ci, &tags);
                    (basket, 0, dj, tags)
                }
                _ => {
                    stats.skipped_other += 1;
                    continue;
                }
            };

            tx.execute(
                "INSERT INTO utxos (
                    outpoint, txid, vout, satoshis, basket, state, is_change,
                    derivation_json, script_blob_hash, spent_by_txid, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'spendable', ?6, ?7, NULL, NULL, ?8, ?9)
                 ON CONFLICT(outpoint) DO UPDATE SET
                    derivation_json = CASE
                        WHEN utxos.derivation_json IS NULL OR TRIM(utxos.derivation_json) = '' THEN excluded.derivation_json
                        ELSE utxos.derivation_json
                    END,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    outpoint,
                    txid,
                    vout,
                    satoshis,
                    basket,
                    is_change,
                    derivation_json,
                    now_ms + idx as i64,
                    now_ms,
                ],
            )?;
            stats.utxos_upserted += 1;

            if is_asset_item_basket(&basket) {
                let (origin_outpoint, name, mime, issuer_key) =
                    extract_item_catalog_metadata(derivation_json.as_deref(), &tags, &outpoint);
                tx.execute(
                    "INSERT INTO items (
                        outpoint, origin_outpoint, basket, authenticity_status,
                        authenticity_reason, issuer_key, name, mime, sort_key, updated_at_ms
                     ) VALUES (?1, ?2, ?3, 'unproven', 'replayed_custody_journal', ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(outpoint) DO UPDATE SET
                        origin_outpoint = CASE
                            WHEN items.origin_outpoint = items.outpoint AND excluded.origin_outpoint != items.outpoint
                                THEN excluded.origin_outpoint
                            ELSE items.origin_outpoint
                        END,
                        issuer_key = COALESCE(items.issuer_key, excluded.issuer_key),
                        name = CASE WHEN items.name = '' AND excluded.name != '' THEN excluded.name ELSE items.name END,
                        mime = CASE WHEN items.mime = '' AND excluded.mime != '' THEN excluded.mime ELSE items.mime END,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        outpoint,
                        origin_outpoint,
                        basket,
                        issuer_key,
                        name,
                        mime,
                        now_ms + idx as i64,
                        now_ms,
                    ],
                )?;
                stats.items_upserted += 1;
            }
        }
        tx.commit()?;
        Ok(stats)
    })
}

/// Optional SPV verifier callback `(txid, raw_tx_opt, merkle_path_opt, height_opt) -> bool`.
pub type VerifyProvenTxFn<'a> = &'a dyn Fn(&str, Option<&[u8]>, Option<&[u8]>, Option<i64>) -> bool;
/// Optional output ownership verifier callback `(txid, vout, satoshis, locking_script_opt, derivation_json_opt) -> bool`.
pub type VerifyOutputOwnershipFn<'a> =
    &'a dyn Fn(&str, u32, i64, Option<&[u8]>, Option<&str>) -> bool;

/// Authentication and verification policy for BRC-38 imports (`HC-S07-01`, `HC-S31-06`).
#[derive(Default)]
pub struct Brc38ImportPolicy<'a> {
    /// Expected owning account identity key (compressed 33-byte pubkey hex, lowercase).
    /// Any document declaring a different `identityKey`, `userIdentityKey`, or
    /// `tables.users[*].identityKey` is rejected before mutating SQLite.
    pub expected_identity_key: Option<&'a str>,
    /// When `true` and `expected_identity_key` is `Some(_)`, also reject documents that
    /// omit identity binding metadata altogether.
    pub require_identity_match: bool,
    /// When `true`, only mark a transaction `mined` when a `provenTx` provides a non-empty
    /// `merklePath` (and passes `verify_proven_tx` if provided); otherwise downgrade to
    /// `signed` (`unproven`) so chain sync must verify SPV.
    pub require_spv_for_mined: bool,
    /// Optional SPV verifier `(txid, raw_tx_opt, merkle_path_opt, height_opt) -> bool`.
    pub verify_proven_tx: Option<VerifyProvenTxFn<'a>>,
    /// Optional output ownership verifier `(txid, vout, satoshis, locking_script_opt, derivation_json_opt) -> bool`.
    /// Spendable outputs failing ownership verification are skipped.
    pub verify_output_ownership: Option<VerifyOutputOwnershipFn<'a>>,
}

fn decode_b64(val: Option<&Value>) -> Option<Vec<u8>> {
    let s = val?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    BASE64.decode(s).ok()
}

fn decode_script_bytes(val: Option<&Value>) -> Option<Vec<u8>> {
    let s = val?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    if s.len() >= 4 && s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        if let Ok(bytes) = handcash_primitives::encoding::decode_hex(s) {
            return Some(bytes);
        }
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
    raw_bytes: Option<Vec<u8>>,
    bump_bytes: Option<Vec<u8>>,
}

fn declared_document_identities(root: &Value, tables: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for field in ["identityKey", "userIdentityKey"] {
        if let Some(s) = root.get(field).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            let lc = s.to_ascii_lowercase();
            if !out.contains(&lc) {
                out.push(lc);
            }
        }
    }
    if let Some(s) = root
        .get("user")
        .and_then(|u| u.get("identityKey"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lc = s.to_ascii_lowercase();
        if !out.contains(&lc) {
            out.push(lc);
        }
    }
    if let Some(users) = tables.get("users").and_then(Value::as_array) {
        for user in users {
            if let Some(s) = user.get("identityKey").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                let lc = s.to_ascii_lowercase();
                if !out.contains(&lc) {
                    out.push(lc);
                }
            }
        }
    }
    out
}

/// Import a BRC-38 JSON document into SQLite WAL tables + deduplicated cold blobs.
/// Never overwrites genuinely `spent` UTXOs or downgrades `proven_brc150` items.
pub fn import_brc38_json(
    store: &AccountStore,
    json: &str,
    now_ms: i64,
) -> Result<Brc38ImportStats, StorageError> {
    import_brc38_json_authenticated(store, json, now_ms, &Brc38ImportPolicy::default())
}

/// Authenticated BRC-38 JSON importer enforcing identity binding, SPV verification for
/// `mined` status, output ownership verification, and non-sticky `spentBy` handling
/// (`HC-S07-01`, `HC-S07-02`, `HC-S31-06`).
pub fn import_brc38_json_authenticated(
    store: &AccountStore,
    json: &str,
    now_ms: i64,
    policy: &Brc38ImportPolicy<'_>,
) -> Result<Brc38ImportStats, StorageError> {
    let root: Value = serde_json::from_str(json)
        .map_err(|e| StorageError::InvalidInput(format!("invalid BRC-38 JSON: {e}")))?;
    let Some(root_obj) = root.as_object() else {
        return Err(StorageError::InvalidInput("BRC-38 root must be a JSON object".into()));
    };
    let schema = root_obj.get("schema").and_then(Value::as_str);
    if root_obj.get("brc").and_then(Value::as_u64) != Some(38)
        && !matches!(schema, Some("brc-38") | Some("bsv-wallet-toolbox-storage-v1"))
    {
        return Err(StorageError::InvalidInput(
            "BRC-38 document missing brc=38 or recognized BRC-38 schema".into(),
        ));
    }
    let Some(tables) = root.get("tables").and_then(|t| t.as_object()) else {
        return Err(StorageError::InvalidInput(
            "BRC-38 document missing tables object".into(),
        ));
    };

    // Enforce identity binding before touching SQLite (`HC-S07-01`).
    if let Some(expected_raw) = policy.expected_identity_key.map(str::trim).filter(|s| !s.is_empty()) {
        let expected = expected_raw.to_ascii_lowercase();
        let declared = declared_document_identities(&root, tables);
        if let Some(other) = declared.iter().find(|ik| **ik != expected) {
            return Err(StorageError::InvalidInput(format!(
                "BRC-38 document belongs to identity {other}, expected {expected}"
            )));
        }
        if policy.require_identity_match && declared.is_empty() {
            return Err(StorageError::InvalidInput(
                "BRC-38 document missing authenticated identityKey".into(),
            ));
        }
    }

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
        for map_key in ["outputTagMaps", "outputTagMap", "outputTagsMap"] {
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
                let raw_bytes = decode_b64(row.get("rawTx"));
                let raw_hash = raw_bytes.as_ref().map(|b| {
                    let h = encode_hex(&sha256(b));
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
                let bump_bytes = decode_b64(row.get("merklePath"));
                let bump_hash = bump_bytes.as_ref().map(|b| {
                    let h = encode_hex(&sha256(b));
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
                        raw_bytes,
                        bump_bytes,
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
                let spv_verified = if policy.require_spv_for_mined {
                    match proven {
                        Some(p) if p.bump_bytes.as_ref().is_some_and(|b| !b.is_empty()) => {
                            match policy.verify_proven_tx {
                                Some(verify) => verify(
                                    &txid,
                                    p.raw_bytes.as_deref(),
                                    p.bump_bytes.as_deref(),
                                    p.height,
                                ),
                                None => true,
                            }
                        }
                        _ => false,
                    }
                } else {
                    proven.is_some() || raw_status == "completed"
                };
                let status = if raw_status == "failed" || raw_status == "nosend" {
                    "abandoned"
                } else if raw_status == "unsigned" || raw_status == "unprocessed" {
                    "draft"
                } else if spv_verified {
                    "mined"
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
                let bump_hash = if spv_verified { proven.and_then(|p| p.bump_hash.clone()) } else { None };
                let height = if spv_verified { proven.and_then(|p| p.height) } else { None };
                let merkle_root = if spv_verified { proven.and_then(|p| p.merkle_root.clone()) } else { None };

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
                    "INSERT INTO activity_view (
                        activity_id, txid, kind, direction, satoshis, status,
                        title, counterparty, app_origin, sort_ts_ms
                     ) VALUES (?1, ?2, 'tx', ?3, ?4, ?5, ?6, NULL, NULL, ?7)
                     ON CONFLICT(activity_id) DO UPDATE SET
                        txid = COALESCE(activity_view.txid, excluded.txid),
                        kind = CASE WHEN activity_view.kind != '' THEN activity_view.kind ELSE excluded.kind END,
                        direction = excluded.direction,
                        satoshis = excluded.satoshis,
                        status = CASE WHEN activity_view.status = 'mined' THEN 'mined' ELSE excluded.status END,
                        title = CASE WHEN activity_view.title != '' THEN activity_view.title ELSE excluded.title END,
                        counterparty = COALESCE(activity_view.counterparty, excluded.counterparty),
                        app_origin = COALESCE(activity_view.app_origin, excluded.app_origin),
                        sort_ts_ms = excluded.sort_ts_ms",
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
                        let tx_status: Option<String> = tx
                            .query_row(
                                "SELECT status FROM transactions WHERE lower(txid) = ?1",
                                [&txid_lc],
                                |r| r.get(0),
                            )
                            .optional()?;
                        let is_terminal = tx_status.as_deref().is_some_and(|s| {
                            matches!(
                                s.to_ascii_lowercase().as_str(),
                                "mined" | "invalidated" | "proven_rejected" | "rejected" | "abandoned"
                            )
                        });
                        if is_terminal {
                            stats.skipped_retired_proof_reqs += 1;
                            continue;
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
                let spent_by_row = row.get("spentBy").and_then(|v| v.as_i64()).filter(|&id| id > 0);
                let spent_by_status = spent_by_row
                    .and_then(|id| tx_status_by_row_id.get(&id))
                    .map(String::as_str);
                let spent_by_resolved = spent_by_row.and_then(|id| txid_by_row_id.get(&id).cloned());
                // Avoid sticky spentBy lockouts (`HC-S07-02`): ignore dangling spentBy references
                // or spentBy pointing to failed/abandoned/draft transactions.
                let valid_spent_by = match (spent_by_resolved, spent_by_status) {
                    (Some(_), Some("abandoned" | "draft" | "proven_rejected" | "rejected" | "invalidated")) => None,
                    (Some(stx), _) => Some(stx),
                    (None, _) => None,
                };
                let creator_status = tx_status_by_row_id
                    .get(&tx_row_id)
                    .map(String::as_str)
                    .unwrap_or("mined");

                let state = if valid_spent_by.is_some() {
                    UtxoState::Spent
                } else if spendable {
                    UtxoState::Spendable
                } else if is_change && creator_status == "signed" {
                    UtxoState::UnconfirmedChange
                } else {
                    UtxoState::Spent
                };

                let script_bytes = decode_script_bytes(row.get("lockingScript"));
                let output_id = row.get("outputId").and_then(|v| v.as_i64()).unwrap_or(idx as i64);
                let row_tags = tags_by_output_id
                    .get(&output_id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let derivation_json = merge_output_tags_into_derivation_json(
                    extract_output_derivation_json(row),
                    row_tags,
                );

                // Verify output ownership before crediting spendable UTXOs (`HC-S07-01`, `HC-S31-06`).
                if matches!(state, UtxoState::Spendable | UtxoState::UnconfirmedChange) {
                    if let Some(verify_own) = policy.verify_output_ownership {
                        if !verify_own(
                            &txid,
                            vout,
                            satoshis,
                            script_bytes.as_deref(),
                            derivation_json.as_deref(),
                        ) {
                            stats.skipped_unverified_outputs += 1;
                            continue;
                        }
                    }
                }

                let script_hash = script_bytes.as_ref().map(|b| {
                    let h = encode_hex(&sha256(b));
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

                tx.execute(
                    "INSERT INTO utxos (
                        outpoint, txid, vout, satoshis, basket, state, is_change,
                        derivation_json, script_blob_hash, spent_by_txid, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                     ON CONFLICT(outpoint) DO UPDATE SET
                        state = CASE
                            WHEN utxos.state = 'spent' AND (
                                utxos.spent_by_txid IS NULL
                                OR NOT EXISTS (
                                    SELECT 1 FROM transactions t
                                    WHERE lower(t.txid) = lower(utxos.spent_by_txid)
                                      AND lower(t.status) IN ('abandoned', 'draft', 'proven_rejected', 'rejected', 'invalidated')
                                )
                            ) THEN 'spent'
                            WHEN utxos.state IN ('reserved', 'quarantined', 'double_spent', 'reorg_orphaned') AND excluded.state != 'spent' THEN utxos.state
                            WHEN utxos.state = 'spendable' AND excluded.state = 'unconfirmed_change' THEN 'spendable'
                            WHEN excluded.state = 'unconfirmed_change' AND excluded.spent_by_txid IS NULL AND EXISTS (
                                SELECT 1 FROM transactions t
                                WHERE lower(t.txid) = lower(excluded.txid)
                                  AND lower(t.status) = 'mined'
                            ) THEN 'spendable'
                            WHEN utxos.state = 'unconfirmed_change' AND excluded.state = 'spent' AND excluded.spent_by_txid IS NULL AND EXISTS (
                                SELECT 1 FROM transactions t
                                WHERE lower(t.txid) = lower(excluded.txid)
                                  AND lower(t.status) IN ('signed', 'nosend', 'queued', 'accepted', 'broadcast', 'seen', 'broadcasting')
                            ) THEN utxos.state
                            ELSE excluded.state
                        END,
                        derivation_json = CASE
                            WHEN utxos.derivation_json IS NULL OR TRIM(utxos.derivation_json) = '' THEN excluded.derivation_json
                            ELSE utxos.derivation_json
                        END,
                        spent_by_txid = CASE
                            WHEN utxos.spent_by_txid IS NOT NULL AND EXISTS (
                                SELECT 1 FROM transactions t
                                WHERE lower(t.txid) = lower(utxos.spent_by_txid)
                                  AND lower(t.status) IN ('abandoned', 'draft', 'proven_rejected', 'rejected', 'invalidated')
                            ) THEN excluded.spent_by_txid
                            ELSE COALESCE(utxos.spent_by_txid, excluded.spent_by_txid)
                        END,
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
                        valid_spent_by,
                        output_id,
                        now_ms,
                    ],
                )?;
                stats.utxos += 1;

                if is_asset_item_basket(basket.as_str()) {
                    let (origin_outpoint, item_name, item_mime, item_issuer) =
                        extract_item_catalog_metadata(derivation_json.as_deref(), row_tags, &outpoint);
                    tx.execute(
                        "INSERT INTO items (
                            outpoint, origin_outpoint, basket, authenticity_status,
                            authenticity_reason, issuer_key, name, mime, sort_key, updated_at_ms
                         ) VALUES (?1, ?2, ?3, 'unproven', 'imported_brc38', ?4, ?5, ?6, ?7, ?8)
                         ON CONFLICT(outpoint) DO UPDATE SET
                            origin_outpoint = CASE
                                WHEN items.origin_outpoint = items.outpoint AND excluded.origin_outpoint != items.outpoint
                                    THEN excluded.origin_outpoint
                                ELSE items.origin_outpoint
                            END,
                            issuer_key = COALESCE(items.issuer_key, excluded.issuer_key),
                            name = CASE WHEN items.name = '' AND excluded.name != '' THEN excluded.name ELSE items.name END,
                            mime = CASE WHEN items.mime = '' AND excluded.mime != '' THEN excluded.mime ELSE items.mime END,
                            updated_at_ms = excluded.updated_at_ms",
                        params![
                            outpoint,
                            origin_outpoint,
                            basket,
                            item_issuer,
                            item_name,
                            item_mime,
                            output_id,
                            now_ms
                        ],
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

    #[test]
    fn authenticated_import_rejects_wrong_identity_and_unverified_spv_and_ownership() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-auth-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();

        let owner_ik = format!("02{}", "11".repeat(32));
        let attacker_ik = format!("03{}", "22".repeat(32));
        let txid = "ee".repeat(32);
        let script_b64 = BASE64.encode(b"fake-script");

        // 1. Document belonging to a different identity must fail closed before mutating SQLite.
        let wrong_id_doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "identityKey": attacker_ik,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "completed", "isOutgoing": false, "satoshis": 50000, "description": "Spoofed" }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 50000, "basketId": 1, "spendable": true, "change": true, "lockingScript": script_b64 }
                ]
            }
        });
        let policy = Brc38ImportPolicy {
            expected_identity_key: Some(&owner_ik),
            require_identity_match: true,
            require_spv_for_mined: true,
            verify_proven_tx: None,
            verify_output_ownership: None,
        };
        let err = import_brc38_json_authenticated(&store, &wrong_id_doc.to_string(), 1_000, &policy)
            .unwrap_err();
        assert!(err.to_string().contains("identity"));
        assert_eq!(store.balance_summary().unwrap().spendable_sats, 0);

        // 2. Document missing identityKey must be rejected when require_identity_match = true.
        let missing_id_doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": { "transactions": [], "outputs": [] }
        });
        assert!(import_brc38_json_authenticated(&store, &missing_id_doc.to_string(), 1_000, &policy).is_err());

        // 3. Matching identity but unproven (no merklePath) + foreign output ownership:
        //    tx must be downgraded from completed/mined to signed, and foreign output skipped.
        let matching_unverified = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "identityKey": owner_ik,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "completed", "isOutgoing": false, "satoshis": 50000, "description": "Unproven" }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 50000, "basketId": 1, "spendable": true, "change": true, "lockingScript": script_b64 }
                ]
            }
        });
        let reject_foreign = |_txid: &str, _vout: u32, _sats: i64, _script: Option<&[u8]>, _deriv: Option<&str>| false;
        let strict_policy = Brc38ImportPolicy {
            expected_identity_key: Some(&owner_ik),
            require_identity_match: true,
            require_spv_for_mined: true,
            verify_proven_tx: None,
            verify_output_ownership: Some(&reject_foreign),
        };
        let stats = import_brc38_json_authenticated(&store, &matching_unverified.to_string(), 2_000, &strict_policy).unwrap();
        assert_eq!(stats.skipped_unverified_outputs, 1);
        assert_eq!(stats.utxos, 0);
        assert_eq!(store.balance_summary().unwrap().spendable_sats, 0);
        let page = store.read_activity_page(None, 10).unwrap();
        assert_eq!(page.rows[0].status, "signed");

        // 4. Standard BRC-38 v1 root.user.identityKey binds identity under require_identity_match = true.
        let txid_v1 = "ff".repeat(32);
        let v1_matching_doc = serde_json::json!({
            "brc": 38,
            "title": "User Wallet Data Format",
            "formatVersion": 1,
            "user": { "userId": 1, "identityKey": owner_ik },
            "tables": {
                "transactions": [
                    { "transactionId": 1, "txid": txid_v1, "status": "completed", "isOutgoing": false, "satoshis": 1000, "description": "BRC-38 v1" }
                ],
                "outputs": []
            }
        });
        let v1_stats = import_brc38_json_authenticated(&store, &v1_matching_doc.to_string(), 3_000, &policy).unwrap();
        assert_eq!(v1_stats.transactions, 1);

        // 5. Mismatched root.user.identityKey (alone or conflicting with root.identityKey) must fail closed.
        let txid_spoof = "cc".repeat(32);
        let v1_wrong_user = serde_json::json!({
            "brc": 38,
            "formatVersion": 1,
            "user": { "userId": 1, "identityKey": attacker_ik },
            "tables": {
                "transactions": [
                    { "transactionId": 1, "txid": txid_spoof, "status": "completed", "isOutgoing": false, "satoshis": 99999, "description": "Spoofed v1" }
                ],
                "outputs": []
            }
        });
        assert!(import_brc38_json_authenticated(&store, &v1_wrong_user.to_string(), 4_000, &policy).is_err());

        let v1_conflicting_user = serde_json::json!({
            "brc": 38,
            "identityKey": owner_ik,
            "user": { "userId": 1, "identityKey": attacker_ik },
            "tables": { "transactions": [], "outputs": [] }
        });
        assert!(import_brc38_json_authenticated(&store, &v1_conflicting_user.to_string(), 4_000, &policy).is_err());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn failed_or_dangling_spent_by_does_not_cause_sticky_lockout() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-spentby-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();

        let tx_fund = "aa".repeat(32);
        let tx_failed = "bb".repeat(32);
        // Output with spentBy referencing a failed tx AND another with dangling spentBy=999
        // must remain spendable rather than permanently locked out (`HC-S07-02`).
        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": tx_fund, "status": "completed", "isOutgoing": false, "satoshis": 30000, "description": "Fund" },
                    { "transactionId": 2, "txid": tx_failed, "status": "failed", "isOutgoing": true, "satoshis": -10000, "description": "Failed spend" }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 15000, "basketId": 1, "spendable": true, "change": true, "spentBy": 2 },
                    { "outputId": 2, "transactionId": 1, "vout": 1, "satoshis": 15000, "basketId": 1, "spendable": true, "change": true, "spentBy": 999 }
                ]
            }
        });
        import_brc38_json(&store, &doc.to_string(), 1_000).unwrap();
        assert_eq!(store.balance_summary().unwrap().spendable_sats, 30_000);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn imports_canonical_ts_output_tag_maps_and_migrated_item_metadata_and_ipt_baskets() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-tagmaps-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();

        let txid = "e1".repeat(32);
        let origin_txid = "f2".repeat(32);
        let origin = format!("{origin_txid}_0");
        let ipt_txid = "a3".repeat(32);
        let asset_id = "bc".repeat(20);
        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [
                    { "basketId": 2, "name": "1sat" },
                    { "basketId": 9, "name": "iptnft" }
                ],
                "outputTags": [
                    { "outputTagId": 1, "tag": "ordinal", "isDeleted": false },
                    { "outputTagId": 2, "tag": "phrase-migrate", "isDeleted": false },
                    { "outputTagId": 3, "tag": format!("origin:{origin}"), "isDeleted": false },
                    { "outputTagId": 4, "tag": format!("iptnft:{asset_id}"), "isDeleted": false }
                ],
                "outputTagMaps": [
                    { "outputId": 10, "outputTagId": 1, "isDeleted": false },
                    { "outputId": 10, "outputTagId": 2, "isDeleted": false },
                    { "outputId": 10, "outputTagId": 3, "isDeleted": false },
                    { "outputId": 11, "outputTagId": 4, "isDeleted": false }
                ],
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "completed", "isOutgoing": true, "satoshis": -10, "description": "Migrate items" },
                    { "transactionId": 2, "txid": ipt_txid, "status": "completed", "isOutgoing": false, "satoshis": 1, "description": "Handle IPT" }
                ],
                "outputs": [
                    {
                        "outputId": 10,
                        "transactionId": 1,
                        "vout": 0,
                        "satoshis": 1,
                        "basketId": 2,
                        "spendable": true,
                        "change": false,
                        "customInstructions": serde_json::json!({
                            "name": "Migrated Pixel Fox #7",
                            "mimeType": "image/png",
                            "derivationPrefix": "cHJl",
                            "derivationSuffix": "c3Vm"
                        }).to_string()
                    },
                    {
                        "outputId": 11,
                        "transactionId": 2,
                        "vout": 0,
                        "satoshis": 1,
                        "basketId": 9,
                        "spendable": true,
                        "change": false,
                        "customInstructions": serde_json::json!({ "name": "$alice" }).to_string()
                    }
                ]
            }
        });

        let stats = import_brc38_json(&store, &doc.to_string(), 5_000).unwrap();
        assert_eq!(stats.items, 2);

        let page_1sat = store.read_items_page("1sat", None, 10).unwrap();
        assert_eq!(page_1sat.items.len(), 1);
        assert_eq!(page_1sat.items[0].origin_outpoint, origin);
        assert_eq!(page_1sat.items[0].name, "Migrated Pixel Fox #7");
        assert_eq!(page_1sat.items[0].mime, "image/png");

        let utxos = store.list_utxos_by_basket("1sat").unwrap();
        let dj: Value = serde_json::from_str(utxos[0].0.derivation_json.as_deref().unwrap()).unwrap();
        let tags: Vec<&str> = dj["tags"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(tags.contains(&"phrase-migrate"));
        assert!(tags.contains(&format!("origin:{origin}").as_str()));

        let page_ipt = store.read_items_page("iptnft", None, 10).unwrap();
        assert_eq!(page_ipt.items.len(), 1);
        assert_eq!(page_ipt.items[0].name, "$alice");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn replays_mobile_custody_journal_migrated_items_and_respects_tombstones() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-custody-replay-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();

        let live_tx = "11".repeat(32);
        let spent_tx = "22".repeat(32);
        let released_tx = "33".repeat(32);
        let change_tx = "44".repeat(32);
        let origin = format!("{}_0", "99".repeat(32));
        let entries = vec![
            serde_json::json!({
                "k": "out",
                "op": format!("{live_tx}.0"),
                "sats": 1,
                "r": {
                    "p": "basket insertion",
                    "basket": "1sat",
                    "ci": serde_json::json!({
                        "origin": origin,
                        "name": "Post-Migration Card",
                        "derivationPrefix": "cHJl",
                        "derivationSuffix": "c3Vm"
                    }).to_string(),
                    "tags": ["ordinal", "phrase-migrate", format!("origin:{origin}")]
                }
            }),
            serde_json::json!({
                "k": "out",
                "op": format!("{spent_tx}.0"),
                "sats": 1,
                "r": { "p": "basket insertion", "basket": "1sat" }
            }),
            serde_json::json!({ "k": "spent", "op": format!("{spent_tx}.0") }),
            serde_json::json!({
                "k": "out",
                "op": format!("{released_tx}.0"),
                "sats": 1,
                "r": { "p": "basket insertion", "basket": "1sat" }
            }),
            serde_json::json!({ "k": "released", "op": format!("{released_tx}.0") }),
            serde_json::json!({
                "k": "out",
                "op": format!("{change_tx}.1"),
                "sats": 5000,
                "r": { "p": "wallet payment", "prefix": "cA==", "suffix": "cw==" }
            }),
        ];

        let stats = replay_custody_journal_entries(&store, &entries, 10_000).unwrap();
        assert_eq!(stats.utxos_upserted, 2);
        assert_eq!(stats.items_upserted, 1);
        assert_eq!(stats.skipped_spent, 1);
        assert_eq!(stats.skipped_released, 1);

        let items = store.read_items_page("1sat", None, 10).unwrap();
        assert_eq!(items.items.len(), 1);
        assert_eq!(items.items[0].outpoint, format!("{live_tx}.0"));
        assert_eq!(items.items[0].origin_outpoint, origin);
        assert_eq!(items.items[0].name, "Post-Migration Card");
        assert_eq!(store.balance_summary().unwrap().spendable_sats, 5000);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn brc38_merge_preserves_double_spent_and_reorg_orphaned_states() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-monotonic-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();
        let txid = "44".repeat(32);
        let op_ds = format!("{txid}.0");
        let op_ro = format!("{txid}.1");

        // First import both as spendable.
        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid, "status": "completed", "satoshis": 20000 }],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 10000, "basketId": 1, "spendable": true, "change": true },
                    { "outputId": 2, "transactionId": 1, "vout": 1, "satoshis": 10000, "basketId": 1, "spendable": true, "change": true }
                ]
            }
        });
        let json_str = serde_json::to_string(&doc).unwrap();
        import_brc38_json(&store, &json_str, 1_000).unwrap();

        // Transition local rows to double_spent and reorg_orphaned.
        store.with_writer(|conn| {
            conn.execute("UPDATE utxos SET state = 'double_spent' WHERE outpoint = ?1", [&op_ds])?;
            conn.execute("UPDATE utxos SET state = 'reorg_orphaned' WHERE outpoint = ?1", [&op_ro])?;
            Ok(())
        }).unwrap();

        // Re-merge the older backup where both look spendable: neither may resurrect.
        import_brc38_json(&store, &json_str, 2_000).unwrap();
        let (st_ds, st_ro): (String, String) = store.with_writer(|conn| {
            let a: String = conn.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&op_ds], |r| r.get(0))?;
            let b: String = conn.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&op_ro], |r| r.get(0))?;
            Ok((a, b))
        }).unwrap();
        assert_eq!(st_ds, "double_spent");
        assert_eq!(st_ro, "reorg_orphaned");
        assert_eq!(store.balance_summary().unwrap().spendable_sats, 0);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn brc38_import_skips_proof_requests_for_abandoned_transactions() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-abandoned-pr-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();
        let tx_failed = "55".repeat(32);
        let tx_live = "66".repeat(32);
        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "transactions": [
                    { "transactionId": 1, "txid": tx_failed, "status": "failed", "satoshis": -100 },
                    { "transactionId": 2, "txid": tx_live, "status": "unproven", "satoshis": -200 }
                ],
                "provenTxReqs": [
                    { "txid": tx_failed, "status": "nosend", "notified": false },
                    { "txid": tx_live, "status": "unmined", "notified": false }
                ]
            }
        });
        let stats = import_brc38_json(&store, &doc.to_string(), 1_000).unwrap();
        assert_eq!(stats.skipped_retired_proof_reqs, 1);
        let due: Vec<String> = store
            .list_due_proof_requests(2_000, 10)
            .unwrap()
            .into_iter()
            .map(|r| r.txid)
            .collect();
        assert_eq!(due, vec![tx_live]);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn brc38_import_preserves_existing_activity_metadata_on_conflict() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-act-preserve-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();
        let txid = "77".repeat(32);
        let act_id = format!("tx:{txid}");

        store.with_writer(|conn| {
            conn.execute(
                "INSERT INTO activity_view (
                    activity_id, txid, kind, direction, satoshis, status,
                    title, counterparty, app_origin, sort_ts_ms
                 ) VALUES (?1, ?2, 'payment', 'out', -500, 'mined', 'Coffee for Bob', '$bob', 'https://app.example', 1000)",
                params![act_id, txid],
            )?;
            Ok(())
        }).unwrap();

        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "unproven", "satoshis": -500, "description": "" }
                ]
            }
        });
        import_brc38_json(&store, &doc.to_string(), 2_000).unwrap();

        let (kind, status, title, counterparty, app_origin): (String, String, String, Option<String>, Option<String>) =
            store.with_writer(|conn| {
                conn.query_row(
                    "SELECT kind, status, title, counterparty, app_origin FROM activity_view WHERE activity_id = ?1",
                    [&act_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .map_err(Into::into)
            }).unwrap();
        assert_eq!(kind, "payment");
        assert_eq!(status, "mined");
        assert_eq!(title, "Coffee for Bob");
        assert_eq!(counterparty.as_deref(), Some("$bob"));
        assert_eq!(app_origin.as_deref(), Some("https://app.example"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn brc38_merge_protects_unconfirmed_change_without_spent_by() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-unconf-chg-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();
        let txid = "88".repeat(32);
        let spender_txid = "99".repeat(32);
        let op = format!("{txid}.0");

        // Initial import marks change output on signed tx as unconfirmed_change.
        let initial_doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid, "status": "unproven", "satoshis": 5000 }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 5000, "basketId": 1, "spendable": false, "change": true }]
            }
        });
        import_brc38_json(&store, &initial_doc.to_string(), 1_000).unwrap();
        let st: String = store.with_writer(|conn| {
            conn.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&op], |r| r.get(0))
                .map_err(Into::into)
        }).unwrap();
        assert_eq!(st, "unconfirmed_change");

        // A stale/incomplete row with spendable=false, status=unproven (live signed), and no spentBy must not overwrite to spent.
        let stale_doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid, "status": "unproven", "satoshis": 5000 }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 5000, "basketId": 1, "spendable": false, "change": true }]
            }
        });
        import_brc38_json(&store, &stale_doc.to_string(), 2_000).unwrap();
        let st: String = store.with_writer(|conn| {
            conn.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&op], |r| r.get(0))
                .map_err(Into::into)
        }).unwrap();
        assert_eq!(st, "unconfirmed_change");

        // Once the creating tx is completed/mined with spendable=false and no spentBy,
        // it represents a spent output rather than live unconfirmed change.
        let spent_mined_doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid, "status": "completed", "satoshis": 5000 }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 5000, "basketId": 1, "spendable": false, "change": true }]
            }
        });
        import_brc38_json(&store, &spent_mined_doc.to_string(), 2_500).unwrap();
        let st: String = store.with_writer(|conn| {
            conn.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&op], |r| r.get(0))
                .map_err(Into::into)
        }).unwrap();
        assert_eq!(st, "spent");

        // A real spend with a valid spent_by_txid must also transition unconfirmed_change to spent.
        let txid2 = "77".repeat(32);
        let op2 = format!("{txid2}.0");
        let initial_doc2 = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid2, "status": "unproven", "satoshis": 5000 }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 5000, "basketId": 1, "spendable": false, "change": true }]
            }
        });
        import_brc38_json(&store, &initial_doc2.to_string(), 2_800).unwrap();
        let spent_doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": txid2, "status": "completed", "satoshis": 5000 },
                    { "transactionId": 2, "txid": spender_txid, "status": "completed", "satoshis": -5000 }
                ],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 5000, "basketId": 1, "spendable": false, "change": true, "spentBy": 2 }]
            }
        });
        import_brc38_json(&store, &spent_doc.to_string(), 3_000).unwrap();
        let (st, sb): (String, Option<String>) = store.with_writer(|conn| {
            conn.query_row("SELECT state, spent_by_txid FROM utxos WHERE outpoint = ?1", [&op2], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(Into::into)
        }).unwrap();
        assert_eq!(st, "spent");
        assert_eq!(sb.as_deref(), Some(spender_txid.as_str()));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn brc38_merge_never_downgrades_spendable_or_mined_to_unconfirmed_change() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-no-downgrade-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 2).unwrap();
        let txid = "aa".repeat(32);
        let op = format!("{txid}.0");

        // Start with a mined tx and spendable change output.
        let mined_doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid, "status": "completed", "satoshis": 5000 }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 5000, "basketId": 1, "spendable": true, "change": true }]
            }
        });
        import_brc38_json(&store, &mined_doc.to_string(), 1_000).unwrap();

        // A stale merge carrying the same tx as unproven with spendable=false, change=true
        // must not downgrade the spendable output back to unconfirmed_change.
        let stale_doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid, "status": "unproven", "satoshis": 5000 }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 5000, "basketId": 1, "spendable": false, "change": true }]
            }
        });
        import_brc38_json(&store, &stale_doc.to_string(), 2_000).unwrap();

        let st: String = store
            .with_writer(|conn| {
                conn.query_row("SELECT state FROM utxos WHERE outpoint = ?1", [&op], |r| r.get(0))
                    .map_err(Into::into)
            })
            .unwrap();
        assert_eq!(st, "spendable");

        let _ = std::fs::remove_file(&path);
    }
}
