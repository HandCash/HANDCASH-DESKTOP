// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-38 JSON exporter from per-account SQLite WAL (`AccountStore`) and `ToolboxDb`.
//!
//! Produces a canonical BRC-38 JSON document (`brc: 38`, `schema: "brc-38"`, no null fields)
//! ready for `handcash_primitives::brc39::encrypt_brc39` and `Brc39Archive::write_snapshot`.
#![allow(clippy::type_complexity)]

use crate::store::{AccountStore, StorageError};
use crate::toolbox_db::ToolboxDb;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

/// Maximum raw byte size of a single transaction's `inputBEEF` blob included in BRC-38 exports.
/// Oversized ancestor bundles (for example multi-hundred-MB inscription chains attached to an
/// unconfirmed spend) exceed cloud BRC-39 limits and cause huge memory spikes; `rawTx` and all
/// UTXO/derivation rows are still exported intact.
const MAX_EXPORT_INPUT_BEEF_BYTES: usize = 4 * 1024 * 1024;

fn iso8601_utc_from_ms(ms: i64) -> String {
    let clamped = ms.max(0) as u64;
    let secs = clamped / 1000;
    let millis = clamped % 1000;
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

/// Export the current state of `AccountStore` as a valid BRC-38 JSON string (no null values).
pub fn export_brc38_json(store: &AccountStore, exported_at_ms: i64) -> Result<String, StorageError> {
    export_brc38_json_inner(store, None, exported_at_ms)
}

/// Export the current state of `AccountStore` bound to `identity_key` (`HC-S07-01`, `HC-S07-04`).
pub fn export_brc38_json_for_identity(
    store: &AccountStore,
    identity_key: &str,
    exported_at_ms: i64,
) -> Result<String, StorageError> {
    let clean = identity_key.trim().to_ascii_lowercase();
    let ik = (!clean.is_empty()).then_some(clean.as_str());
    export_brc38_json_inner(store, ik, exported_at_ms)
}

fn export_brc38_json_inner(
    store: &AccountStore,
    identity_key: Option<&str>,
    exported_at_ms: i64,
) -> Result<String, StorageError> {
    store.with_writer(|conn| {
        let mut basket_id_by_name: HashMap<String, i64> = HashMap::new();
        let mut output_baskets: Vec<Value> = Vec::new();
        let mut next_basket_id = 1i64;

        let mut ensure_basket = |name: &str| -> i64 {
            if let Some(&id) = basket_id_by_name.get(name) {
                return id;
            }
            let id = next_basket_id;
            next_basket_id += 1;
            basket_id_by_name.insert(name.to_string(), id);
            output_baskets.push(json!({
                "basketId": id,
                "name": name,
            }));
            id
        };
        ensure_basket("default");
        ensure_basket("1sat");

        let mut blob_cache: HashMap<String, String> = HashMap::new();
        let mut load_blob_b64_capped =
            |hash_opt: Option<String>, max_bytes: Option<usize>| -> Option<String> {
                let h = hash_opt?;
                if let Some(cached) = blob_cache.get(&h) {
                    if let Some(cap) = max_bytes {
                        if cached.len() > cap.saturating_mul(4) / 3 + 4 {
                            return None;
                        }
                    }
                    return Some(cached.clone());
                }
                if let Some(cap) = max_bytes {
                    let byte_len: i64 = conn
                        .query_row(
                            "SELECT length(data) FROM blobs WHERE sha256 = ?1",
                            [&h],
                            |r| r.get(0),
                        )
                        .ok()?;
                    if byte_len < 0 || (byte_len as usize) > cap {
                        return None;
                    }
                }
                let bytes: Vec<u8> = conn
                    .query_row("SELECT data FROM blobs WHERE sha256 = ?1", [&h], |r| r.get(0))
                    .ok()?;
                let b64 = BASE64.encode(&bytes);
                // Only cache small reusable blobs (scripts/BUMPs); caching unique rawTx/BEEF
                // blobs duplicates the entire export payload in memory alongside `doc`.
                if bytes.len() <= 4096 {
                    blob_cache.insert(h, b64.clone());
                }
                Some(b64)
            };

        let mut tx_stmt = conn.prepare(
            "SELECT txid, status, is_outgoing, satoshis, description,
                    block_height, merkle_root, raw_blob_hash, beef_blob_hash, bump_blob_hash, created_at_ms,
                    EXISTS (SELECT 1 FROM utxos u WHERE u.txid = transactions.txid) AS has_utxo
             FROM transactions
             ORDER BY created_at_ms ASC, txid ASC",
        )?;
        let tx_rows: Vec<(
            String,
            String,
            i64,
            i64,
            String,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            i64,
        )> = tx_stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut proven_txs = Vec::new();
        let mut transactions = Vec::new();
        let mut tx_row_id_by_txid: HashMap<String, i64> = HashMap::new();
        let mut non_spending_txids: HashSet<String> = HashSet::new();
        let mut mined_txids: HashSet<String> = HashSet::new();
        let mut next_proven_id = 1i64;

        for (
            txid,
            status,
            is_outgoing,
            satoshis,
            description,
            block_height,
            merkle_root,
            raw_hash,
            beef_hash,
            bump_hash,
            created_at_ms,
            has_utxo,
        ) in tx_rows
        {
            // Skip external ancestor/cache rows that own no wallet UTXOs; they can
            // account for tens of megabytes of rawTx/inputBEEF bloat in BRC-39 backups.
            if status == "cached" && has_utxo == 0 {
                continue;
            }
            let tx_row_id = (transactions.len() + 1) as i64;
            tx_row_id_by_txid.insert(txid.clone(), tx_row_id);
            if matches!(status.as_str(), "abandoned" | "proven_rejected" | "invalidated" | "rejected" | "draft") {
                non_spending_txids.insert(txid.clone());
            }
            if status == "mined" {
                mined_txids.insert(txid.clone());
            }
            let is_non_spending = matches!(
                status.as_str(),
                "abandoned" | "proven_rejected" | "invalidated" | "rejected" | "draft" | "cached"
            );
            let raw_b64 = load_blob_b64_capped(raw_hash, None);
            let bump_b64 = load_blob_b64_capped(bump_hash, None);
            let has_bump = bump_b64.is_some();
            let is_proven = status == "mined"
                || has_bump
                || (block_height.is_some() && merkle_root.is_some());
            // Confirmed/mined transactions already carry `rawTx` in `provenTxs` and can
            // fetch missing BUMPs on chain; omit their `inputBEEF` and cap unconfirmed
            // `inputBEEF` blobs so a single bloated ancestor bundle never breaks BRC-39.
            let need_input_beef = !is_non_spending && !is_proven;
            let beef_b64 = if need_input_beef {
                load_blob_b64_capped(beef_hash, Some(MAX_EXPORT_INPUT_BEEF_BYTES))
            } else {
                None
            };
            let created_iso = iso8601_utc_from_ms(created_at_ms);

            let mut proven_id_opt = None;
            if is_proven {
                let pid = next_proven_id;
                next_proven_id += 1;
                proven_id_opt = Some(pid);
                let mut p_obj = Map::new();
                p_obj.insert("provenTxId".into(), Value::from(pid));
                p_obj.insert("txid".into(), Value::from(txid.clone()));
                p_obj.insert("created_at".into(), Value::from(created_iso.clone()));
                p_obj.insert("updated_at".into(), Value::from(created_iso.clone()));
                if let Some(h) = block_height {
                    p_obj.insert("height".into(), Value::from(h));
                }
                if let Some(mr) = merkle_root {
                    p_obj.insert("merkleRoot".into(), Value::from(mr));
                }
                if let Some(ref rb) = raw_b64 {
                    p_obj.insert("rawTx".into(), Value::from(rb.clone()));
                }
                if let Some(bp) = bump_b64 {
                    p_obj.insert("merklePath".into(), Value::from(bp));
                }
                proven_txs.push(Value::Object(p_obj));
            }

            let brc38_status = match status.as_str() {
                "mined" => "completed",
                "abandoned" | "proven_rejected" | "invalidated" | "rejected" => "failed",
                "draft" => "unsigned",
                _ => "unproven",
            };
            let mut t_obj = Map::new();
            t_obj.insert("transactionId".into(), Value::from(tx_row_id));
            t_obj.insert("txid".into(), Value::from(txid));
            t_obj.insert("status".into(), Value::from(brc38_status));
            t_obj.insert("isOutgoing".into(), Value::from(is_outgoing != 0));
            t_obj.insert("satoshis".into(), Value::from(satoshis));
            t_obj.insert("description".into(), Value::from(description));
            t_obj.insert("created_at".into(), Value::from(created_iso.clone()));
            t_obj.insert("updated_at".into(), Value::from(created_iso));
            if let Some(pid) = proven_id_opt {
                t_obj.insert("provenTxId".into(), Value::from(pid));
            }
            // Do not duplicate rawTx on transactions[] when provenTxs[] already carries it.
            if proven_id_opt.is_none() {
                if let Some(rb) = raw_b64 {
                    t_obj.insert("rawTx".into(), Value::from(rb));
                }
            }
            if let Some(bf) = beef_b64 {
                t_obj.insert("inputBEEF".into(), Value::from(bf));
            }
            transactions.push(Value::Object(t_obj));
        }

        let mut utxo_stmt = conn.prepare(
            "SELECT txid, vout, satoshis, basket, state, is_change,
                    derivation_json, script_blob_hash, spent_by_txid, created_at_ms
             FROM utxos
             ORDER BY created_at_ms ASC, outpoint ASC",
        )?;
        let utxo_rows: Vec<(
            String,
            u32,
            i64,
            String,
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        )> = utxo_stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut tag_id_by_name: HashMap<String, i64> = HashMap::new();
        let mut output_tags: Vec<Value> = Vec::new();
        let mut output_tag_map: Vec<Value> = Vec::new();
        let mut next_tag_id = 1i64;
        let mut ensure_tag = |tag: &str| -> i64 {
            if let Some(&id) = tag_id_by_name.get(tag) {
                return id;
            }
            let id = next_tag_id;
            next_tag_id += 1;
            tag_id_by_name.insert(tag.to_string(), id);
            output_tags.push(json!({
                "outputTagId": id,
                "tag": tag,
                "isDeleted": false,
            }));
            id
        };

        let mut outputs = Vec::with_capacity(utxo_rows.len());
        for (
            idx,
            (
                txid,
                vout,
                satoshis,
                basket,
                state,
                is_change,
                derivation_json,
                script_hash,
                spent_by_txid,
                created_at_ms,
            ),
        ) in utxo_rows.into_iter().enumerate()
        {
            // Monotonic unique outputId (`HC-S07-04`).
            let output_id = (idx + 1) as i64;
            let basket_id = ensure_basket(&basket);
            let spendable = state == "spendable"
                || state == "reserved"
                || (state == "unconfirmed_change"
                    && spent_by_txid.is_none()
                    && mined_txids.contains(&txid));
            let out_iso = iso8601_utc_from_ms(created_at_ms);
            let mut o_obj = Map::new();
            o_obj.insert("outputId".into(), Value::from(output_id));
            o_obj.insert("txid".into(), Value::from(txid.clone()));
            if let Some(&tx_row_id) = tx_row_id_by_txid.get(&txid) {
                o_obj.insert("transactionId".into(), Value::from(tx_row_id));
            }
            o_obj.insert("vout".into(), Value::from(vout));
            o_obj.insert("satoshis".into(), Value::from(satoshis));
            o_obj.insert("basketId".into(), Value::from(basket_id));
            o_obj.insert("spendable".into(), Value::from(spendable));
            o_obj.insert("change".into(), Value::from(is_change != 0));
            o_obj.insert("created_at".into(), Value::from(out_iso.clone()));
            o_obj.insert("updated_at".into(), Value::from(out_iso));
            if let Some(dj) = derivation_json.filter(|s| !s.is_empty()) {
                if let Ok(parsed) = serde_json::from_str::<Value>(&dj) {
                    if let Some(dp) = parsed
                        .get("derivationPrefix")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        o_obj.insert("derivationPrefix".into(), Value::from(dp));
                    }
                    if let Some(ds) = parsed
                        .get("derivationSuffix")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        o_obj.insert("derivationSuffix".into(), Value::from(ds));
                    }
                    if let Some(sik) = parsed
                        .get("senderIdentityKey")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        o_obj.insert("senderIdentityKey".into(), Value::from(sik));
                    }
                    if let Some(tags) = parsed.get("tags").and_then(Value::as_array) {
                        for t in tags.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                            let tag_id = ensure_tag(t);
                            output_tag_map.push(json!({
                                "outputId": output_id,
                                "outputTagId": tag_id,
                                "isDeleted": false,
                            }));
                        }
                    }
                }
                o_obj.insert("customInstructions".into(), Value::from(dj));
            }
            if let Some(sb) = load_blob_b64_capped(script_hash, None) {
                o_obj.insert("lockingScript".into(), Value::from(sb));
            }
            // Never export sticky spentBy pointing to abandoned/failed/draft txs (`HC-S07-02`).
            if let Some(spent_txid) = spent_by_txid {
                if !non_spending_txids.contains(&spent_txid) {
                    if let Some(&spent_row_id) = tx_row_id_by_txid.get(&spent_txid) {
                        o_obj.insert("spentBy".into(), Value::from(spent_row_id));
                    }
                }
            }
            outputs.push(Value::Object(o_obj));
        }

        let exported_iso = iso8601_utc_from_ms(exported_at_ms);
        let users: Vec<Value> = match identity_key {
            Some(ik) => vec![json!({
                "userId": 1,
                "identityKey": ik,
                "created_at": exported_iso,
                "updated_at": exported_iso,
            })],
            None => Vec::new(),
        };
        let mut doc = Map::new();
        doc.insert("brc".into(), Value::from(38));
        doc.insert("schema".into(), Value::from("brc-38"));
        doc.insert("exportedAt".into(), Value::from(exported_at_ms));
        if let Some(ik) = identity_key {
            doc.insert("identityKey".into(), Value::from(ik));
        }
        doc.insert(
            "tables".into(),
            json!({
                "users": users,
                "outputBaskets": output_baskets,
                "outputTags": output_tags,
                "outputTagMap": output_tag_map,
                "txLabels": [],
                "txLabelMap": [],
                "provenTxs": proven_txs,
                "provenTxReqs": [],
                "transactions": transactions,
                "outputs": outputs,
                "certificates": [],
                "certificateFields": [],
                "commissions": [],
                "monitorEvents": [],
                "syncStates": [],
                "settings": [],
            }),
        );
        Ok(Value::Object(doc).to_string())
    })
}

/// Export a BRC-38 delta of `(since_ms, until_ms]` excluding never-broadcast or voided
/// transactions (BRC-249 displaced-holder handover). Returns `Ok(None)` if no rows fall
/// inside the window.
pub fn export_brc38_delta_json(
    store: &AccountStore,
    since_ms: i64,
    until_ms: i64,
) -> Result<Option<String>, StorageError> {
    store.with_writer(|conn| {
        let mut basket_id_by_name: HashMap<String, i64> = HashMap::new();
        let mut output_baskets: Vec<Value> = Vec::new();
        let mut next_basket_id = 1i64;

        let mut ensure_basket = |name: &str| -> i64 {
            if let Some(&id) = basket_id_by_name.get(name) {
                return id;
            }
            let id = next_basket_id;
            next_basket_id += 1;
            basket_id_by_name.insert(name.to_string(), id);
            output_baskets.push(json!({
                "basketId": id,
                "name": name,
            }));
            id
        };
        ensure_basket("default");
        ensure_basket("1sat");

        let mut blob_cache: HashMap<String, String> = HashMap::new();
        let mut load_blob_b64_capped =
            |hash_opt: Option<String>, max_bytes: Option<usize>| -> Option<String> {
                let h = hash_opt?;
                if let Some(cached) = blob_cache.get(&h) {
                    if let Some(cap) = max_bytes {
                        if cached.len() > cap.saturating_mul(4) / 3 + 4 {
                            return None;
                        }
                    }
                    return Some(cached.clone());
                }
                if let Some(cap) = max_bytes {
                    let byte_len: i64 = conn
                        .query_row(
                            "SELECT length(data) FROM blobs WHERE sha256 = ?1",
                            [&h],
                            |r| r.get(0),
                        )
                        .ok()?;
                    if byte_len < 0 || (byte_len as usize) > cap {
                        return None;
                    }
                }
                let bytes: Vec<u8> = conn
                    .query_row("SELECT data FROM blobs WHERE sha256 = ?1", [&h], |r| r.get(0))
                    .ok()?;
                let b64 = BASE64.encode(&bytes);
                if bytes.len() <= 4096 {
                    blob_cache.insert(h, b64.clone());
                }
                Some(b64)
            };

        // Track unbroadcast/failed txids so their outputs are also excluded from the handover delta.
        let mut excluded_txids: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut ex_stmt = conn.prepare(
                "SELECT txid FROM transactions WHERE status IN ('draft', 'signed', 'queued', 'abandoned', 'proven_rejected', 'invalidated', 'rejected')",
            )?;
            let rows = ex_stmt.query_map([], |r| r.get::<_, String>(0))?;
            for row in rows {
                excluded_txids.insert(row?);
            }
        }

        let mut tx_stmt = conn.prepare(
            "SELECT txid, status, is_outgoing, satoshis, description,
                    block_height, merkle_root, raw_blob_hash, beef_blob_hash, bump_blob_hash, created_at_ms,
                    EXISTS (SELECT 1 FROM utxos u WHERE u.txid = transactions.txid) AS has_utxo
             FROM transactions
             WHERE status NOT IN ('draft', 'signed', 'queued', 'abandoned', 'proven_rejected', 'invalidated', 'rejected')
               AND updated_at_ms > ?1 AND created_at_ms <= ?2
             ORDER BY created_at_ms ASC, txid ASC",
        )?;
        let tx_rows: Vec<(
            String,
            String,
            i64,
            i64,
            String,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            i64,
        )> = tx_stmt
            .query_map(rusqlite::params![since_ms, until_ms], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut proven_txs = Vec::new();
        let mut transactions = Vec::new();
        let mut tx_row_id_by_txid: HashMap<String, i64> = HashMap::new();
        let mut mined_txids: HashSet<String> = HashSet::new();
        let mut next_proven_id = 1i64;

        for (
            txid,
            status,
            is_outgoing,
            satoshis,
            description,
            block_height,
            merkle_root,
            raw_hash,
            beef_hash,
            bump_hash,
            created_at_ms,
            has_utxo,
        ) in tx_rows
        {
            if status == "cached" && has_utxo == 0 {
                continue;
            }
            let tx_row_id = (transactions.len() + 1) as i64;
            tx_row_id_by_txid.insert(txid.clone(), tx_row_id);
            if status == "mined" {
                mined_txids.insert(txid.clone());
            }
            let raw_b64 = load_blob_b64_capped(raw_hash, None);
            let bump_b64 = load_blob_b64_capped(bump_hash, None);
            let has_bump = bump_b64.is_some();
            let is_proven = status == "mined" || block_height.is_some() || has_bump;
            let need_input_beef = status != "cached" && !is_proven;
            let beef_b64 = if need_input_beef {
                load_blob_b64_capped(beef_hash, Some(MAX_EXPORT_INPUT_BEEF_BYTES))
            } else {
                None
            };

            let mut proven_id_opt = None;
            if is_proven {
                let pid = next_proven_id;
                next_proven_id += 1;
                proven_id_opt = Some(pid);
                let mut p_obj = Map::new();
                p_obj.insert("provenTxId".into(), Value::from(pid));
                p_obj.insert("txid".into(), Value::from(txid.clone()));
                if let Some(h) = block_height {
                    p_obj.insert("height".into(), Value::from(h));
                }
                if let Some(mr) = merkle_root {
                    p_obj.insert("merkleRoot".into(), Value::from(mr));
                }
                if let Some(ref rb) = raw_b64 {
                    p_obj.insert("rawTx".into(), Value::from(rb.clone()));
                }
                if let Some(bp) = bump_b64 {
                    p_obj.insert("merklePath".into(), Value::from(bp));
                }
                proven_txs.push(Value::Object(p_obj));
            }

            let brc38_status = match status.as_str() {
                "mined" => "completed",
                "abandoned" | "proven_rejected" | "invalidated" | "rejected" => "failed",
                "draft" => "unsigned",
                _ => "unproven",
            };
            let mut t_obj = Map::new();
            t_obj.insert("transactionId".into(), Value::from(tx_row_id));
            t_obj.insert("txid".into(), Value::from(txid));
            t_obj.insert("status".into(), Value::from(brc38_status));
            t_obj.insert("isOutgoing".into(), Value::from(is_outgoing != 0));
            t_obj.insert("satoshis".into(), Value::from(satoshis));
            t_obj.insert("description".into(), Value::from(description));
            t_obj.insert("created_at".into(), Value::from(created_at_ms.to_string()));
            if let Some(pid) = proven_id_opt {
                t_obj.insert("provenTxId".into(), Value::from(pid));
            }
            if proven_id_opt.is_none() {
                if let Some(rb) = raw_b64 {
                    t_obj.insert("rawTx".into(), Value::from(rb));
                }
            }
            if let Some(bf) = beef_b64 {
                t_obj.insert("inputBEEF".into(), Value::from(bf));
            }
            transactions.push(Value::Object(t_obj));
        }

        let mut utxo_stmt = conn.prepare(
            "SELECT txid, vout, satoshis, basket, state, is_change,
                    derivation_json, script_blob_hash, spent_by_txid, created_at_ms
             FROM utxos
             WHERE updated_at_ms > ?1 AND created_at_ms <= ?2
             ORDER BY created_at_ms ASC, outpoint ASC",
        )?;
        let utxo_rows: Vec<(
            String,
            u32,
            i64,
            String,
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        )> = utxo_stmt
            .query_map(rusqlite::params![since_ms, until_ms], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut tag_id_by_name: HashMap<String, i64> = HashMap::new();
        let mut output_tags: Vec<Value> = Vec::new();
        let mut output_tag_map: Vec<Value> = Vec::new();
        let mut next_tag_id = 1i64;
        let mut ensure_tag = |tag: &str| -> i64 {
            if let Some(&id) = tag_id_by_name.get(tag) {
                return id;
            }
            let id = next_tag_id;
            next_tag_id += 1;
            tag_id_by_name.insert(tag.to_string(), id);
            output_tags.push(json!({
                "outputTagId": id,
                "tag": tag,
                "isDeleted": false,
            }));
            id
        };

        let mut outputs = Vec::new();
        for (
            idx,
            (
                txid,
                vout,
                satoshis,
                basket,
                state,
                is_change,
                derivation_json,
                script_hash,
                spent_by_txid,
                created_at_ms,
            ),
        ) in utxo_rows.into_iter().enumerate()
        {
            if excluded_txids.contains(&txid) {
                continue;
            }
            let output_id = (idx + 1) as i64;
            let basket_id = ensure_basket(&basket);
            let spendable = state == "spendable"
                || state == "reserved"
                || (state == "unconfirmed_change"
                    && spent_by_txid.is_none()
                    && mined_txids.contains(&txid));
            let out_iso = iso8601_utc_from_ms(created_at_ms);
            let mut o_obj = Map::new();
            o_obj.insert("outputId".into(), Value::from(output_id));
            o_obj.insert("txid".into(), Value::from(txid.clone()));
            if let Some(&tx_row_id) = tx_row_id_by_txid.get(&txid) {
                o_obj.insert("transactionId".into(), Value::from(tx_row_id));
            }
            o_obj.insert("vout".into(), Value::from(vout));
            o_obj.insert("satoshis".into(), Value::from(satoshis));
            o_obj.insert("basketId".into(), Value::from(basket_id));
            o_obj.insert("spendable".into(), Value::from(spendable));
            o_obj.insert("change".into(), Value::from(is_change != 0));
            o_obj.insert("created_at".into(), Value::from(out_iso.clone()));
            o_obj.insert("updated_at".into(), Value::from(out_iso));
            if let Some(dj) = derivation_json.filter(|s| !s.is_empty()) {
                if let Ok(parsed) = serde_json::from_str::<Value>(&dj) {
                    if let Some(dp) = parsed
                        .get("derivationPrefix")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        o_obj.insert("derivationPrefix".into(), Value::from(dp));
                    }
                    if let Some(ds) = parsed
                        .get("derivationSuffix")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        o_obj.insert("derivationSuffix".into(), Value::from(ds));
                    }
                    if let Some(sik) = parsed
                        .get("senderIdentityKey")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        o_obj.insert("senderIdentityKey".into(), Value::from(sik));
                    }
                    if let Some(tags) = parsed.get("tags").and_then(Value::as_array) {
                        for t in tags.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                            let tag_id = ensure_tag(t);
                            output_tag_map.push(json!({
                                "outputId": output_id,
                                "outputTagId": tag_id,
                                "isDeleted": false,
                            }));
                        }
                    }
                }
                o_obj.insert("customInstructions".into(), Value::from(dj));
            }
            if let Some(sb) = load_blob_b64_capped(script_hash, None) {
                o_obj.insert("lockingScript".into(), Value::from(sb));
            }
            if let Some(spent_txid) = spent_by_txid {
                if !excluded_txids.contains(&spent_txid) {
                    if let Some(&spent_row_id) = tx_row_id_by_txid.get(&spent_txid) {
                        o_obj.insert("spentBy".into(), Value::from(spent_row_id));
                    }
                }
            }
            outputs.push(Value::Object(o_obj));
        }

        if transactions.is_empty() && outputs.is_empty() {
            return Ok(None);
        }

        let doc = json!({
            "brc": 38,
            "schema": "brc-38",
            "exportedAt": until_ms,
            "tables": {
                "users": [],
                "outputBaskets": output_baskets,
                "outputTags": output_tags,
                "outputTagMap": output_tag_map,
                "txLabels": [],
                "txLabelMap": [],
                "provenTxs": proven_txs,
                "provenTxReqs": [],
                "transactions": transactions,
                "outputs": outputs,
                "certificates": [],
                "certificateFields": [],
                "commissions": [],
                "monitorEvents": [],
                "syncStates": [],
                "settings": [],
            }
        });
        Ok(Some(doc.to_string()))
    })
}

/// Export the current state of a Wallet Toolbox SQLite database (`ToolboxDb`) as a valid BRC-38 JSON string (no null values).
pub fn export_brc38_from_toolbox(tb: &ToolboxDb, exported_at_ms: i64) -> Result<String, String> {
    let baskets_res = tb.execute_read("findOutputBaskets", &json!({}), None)?;
    let mut output_baskets = Vec::new();
    if let Some(arr) = baskets_res.as_array() {
        for b in arr {
            if let (Some(id), Some(name)) = (b.get("basketId").and_then(Value::as_i64), b.get("name").and_then(Value::as_str)) {
                output_baskets.push(json!({
                    "basketId": id,
                    "name": name,
                }));
            }
        }
    }
    if output_baskets.is_empty() {
        output_baskets.push(json!({ "basketId": 1, "name": "default" }));
        output_baskets.push(json!({ "basketId": 2, "name": "1sat" }));
    }

    let ptx_res = tb.execute_read("findProvenTxs", &json!({}), None)?;
    let mut proven_txs = Vec::new();
    if let Some(arr) = ptx_res.as_array() {
        for p in arr {
            let Some(pid) = p.get("provenTxId").and_then(Value::as_i64) else {
                continue;
            };
            let Some(txid) = p.get("txid").and_then(Value::as_str) else {
                continue;
            };
            let mut obj = Map::new();
            obj.insert("provenTxId".into(), Value::from(pid));
            obj.insert("txid".into(), Value::from(txid));
            if let Some(h) = p.get("height").and_then(Value::as_i64) {
                obj.insert("height".into(), Value::from(h));
            }
            if let Some(mr) = p.get("merkleRoot").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                obj.insert("merkleRoot".into(), Value::from(mr));
            }
            if let Some(rt) = p.get("rawTx").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                obj.insert("rawTx".into(), Value::from(rt));
            }
            if let Some(mp) = p.get("merklePath").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                obj.insert("merklePath".into(), Value::from(mp));
            }
            proven_txs.push(Value::Object(obj));
        }
    }

    let txs_res = tb.execute_read("findTransactions", &json!({}), None)?;
    let mut transactions = Vec::new();
    if let Some(arr) = txs_res.as_array() {
        for t in arr {
            let Some(tid) = t.get("transactionId").and_then(Value::as_i64) else {
                continue;
            };
            let Some(txid) = t.get("txid").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                continue;
            };
            let mut obj = Map::new();
            obj.insert("transactionId".into(), Value::from(tid));
            obj.insert("txid".into(), Value::from(txid));
            let status = t.get("status").and_then(Value::as_str).unwrap_or("unproven");
            obj.insert("status".into(), Value::from(status));
            obj.insert(
                "isOutgoing".into(),
                Value::from(t.get("isOutgoing").and_then(Value::as_bool).unwrap_or(false)),
            );
            obj.insert(
                "satoshis".into(),
                Value::from(t.get("satoshis").and_then(Value::as_i64).unwrap_or(0)),
            );
            obj.insert(
                "description".into(),
                Value::from(t.get("description").and_then(Value::as_str).unwrap_or("")),
            );
            if let Some(ca) = t.get("created_at").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                obj.insert("created_at".into(), Value::from(ca));
            }
            if let Some(pid) = t.get("provenTxId").and_then(Value::as_i64) {
                obj.insert("provenTxId".into(), Value::from(pid));
            }
            if let Some(rt) = t.get("rawTx").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                obj.insert("rawTx".into(), Value::from(rt));
            }
            if let Some(bf) = t.get("inputBEEF").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                obj.insert("inputBEEF".into(), Value::from(bf));
            }
            transactions.push(Value::Object(obj));
        }
    }

    let outs_res = tb.execute_read("findOutputs", &json!({ "includeLockingScripts": true }), None)?;
    let mut outputs = Vec::new();
    if let Some(arr) = outs_res.as_array() {
        for o in arr {
            let Some(oid) = o.get("outputId").and_then(Value::as_i64) else {
                continue;
            };
            let mut obj = Map::new();
            obj.insert("outputId".into(), Value::from(oid));
            if let Some(tid) = o.get("transactionId").and_then(Value::as_i64) {
                obj.insert("transactionId".into(), Value::from(tid));
            }
            if let Some(txid) = o.get("txid").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                obj.insert("txid".into(), Value::from(txid));
            }
            obj.insert(
                "vout".into(),
                Value::from(o.get("vout").and_then(Value::as_i64).unwrap_or(0)),
            );
            obj.insert(
                "satoshis".into(),
                Value::from(o.get("satoshis").and_then(Value::as_i64).unwrap_or(0)),
            );
            obj.insert(
                "basketId".into(),
                Value::from(o.get("basketId").and_then(Value::as_i64).unwrap_or(1)),
            );
            obj.insert(
                "spendable".into(),
                Value::from(o.get("spendable").and_then(Value::as_bool).unwrap_or(false)),
            );
            obj.insert(
                "change".into(),
                Value::from(o.get("change").and_then(Value::as_bool).unwrap_or(false)),
            );
            if let Some(dp) = o
                .get("derivationPrefix")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                obj.insert("derivationPrefix".into(), Value::from(dp));
            }
            if let Some(ds) = o
                .get("derivationSuffix")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                obj.insert("derivationSuffix".into(), Value::from(ds));
            }
            if let Some(sik) = o
                .get("senderIdentityKey")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                obj.insert("senderIdentityKey".into(), Value::from(sik));
            }
            if let Some(ci) = o
                .get("customInstructions")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                obj.insert("customInstructions".into(), Value::from(ci));
            }
            if let Some(ls) = o
                .get("lockingScript")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                obj.insert("lockingScript".into(), Value::from(ls));
            }
            if let Some(sb) = o.get("spentBy").and_then(Value::as_i64) {
                obj.insert("spentBy".into(), Value::from(sb));
            }
            outputs.push(Value::Object(obj));
        }
    }

    let doc = json!({
        "brc": 38,
        "schema": "brc-38",
        "exportedAt": exported_at_ms,
        "tables": {
            "outputBaskets": output_baskets,
            "provenTxs": proven_txs,
            "provenTxReqs": [],
            "transactions": transactions,
            "outputs": outputs,
        }
    });
    Ok(doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brc38_import::import_brc38_json;
    use handcash_primitives::brc39::validate_brc38_json;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn export_and_import_brc38_roundtrip_preserves_state_and_validates_brc39() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p1 = std::env::temp_dir().join(format!("hc-brc38-exp1-{nanos}.sqlite3"));
        let p2 = std::env::temp_dir().join(format!("hc-brc38-exp2-{nanos}.sqlite3"));
        let s1 = AccountStore::open(&p1, 1).unwrap();
        let s2 = AccountStore::open(&p2, 1).unwrap();

        let txid1 = "cc".repeat(32);
        let raw_b64 = BASE64.encode(b"sample-raw-tx");
        let script_b64 = BASE64.encode(b"sample-script");
        let seed_doc = json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [
                    { "basketId": 1, "name": "default" },
                    { "basketId": 2, "name": "1sat" }
                ],
                "provenTxs": [
                    { "provenTxId": 1, "txid": txid1, "height": 850000, "rawTx": raw_b64 }
                ],
                "transactions": [
                    { "transactionId": 1, "txid": txid1, "status": "completed", "provenTxId": 1, "isOutgoing": false, "satoshis": 42000, "description": "Receive" }
                ],
                "outputs": [
                    { "outputId": 10, "transactionId": 1, "vout": 0, "satoshis": 42000, "basketId": 1, "spendable": true, "change": true, "lockingScript": script_b64 },
                    { "outputId": 11, "transactionId": 1, "vout": 1, "satoshis": 1, "basketId": 2, "spendable": true, "change": false, "lockingScript": script_b64 }
                ]
            }
        });
        import_brc38_json(&s1, &seed_doc.to_string(), 5_000).unwrap();

        let exported = export_brc38_json(&s1, 6_000).unwrap();
        // Must pass strict BRC-39 structural & no-null validation.
        validate_brc38_json(&exported).unwrap();

        let stats = import_brc38_json(&s2, &exported, 7_000).unwrap();
        assert_eq!(stats.transactions, 1);
        assert_eq!(stats.utxos, 2);
        assert_eq!(stats.items, 1);
        assert_eq!(s2.balance_summary().unwrap().spendable_sats, 42_000);
        assert_eq!(s2.balance_summary().unwrap().item_count, 1);

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn export_brc38_conforms_with_unique_output_ids_iso_timestamps_tags_and_identity() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-conform-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 1).unwrap();
        let ik = format!("02{}", "ab".repeat(32));
        let txid = "dd".repeat(32);
        let seed = json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [
                    { "basketId": 1, "name": "default" },
                    { "basketId": 2, "name": "bntft" }
                ],
                "outputTags": [{ "outputTagId": 1, "tag": "bnt", "isDeleted": false }],
                "outputTagMap": [{ "outputId": 2, "outputTagId": 1, "isDeleted": false }],
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "completed", "isOutgoing": false, "satoshis": 2000, "description": "Multi" }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 1000, "basketId": 1, "spendable": true, "change": true },
                    { "outputId": 2, "transactionId": 1, "vout": 1, "satoshis": 1000, "basketId": 2, "spendable": true, "change": false }
                ]
            }
        });
        import_brc38_json(&store, &seed.to_string(), 1_700_000_000_000).unwrap();
        let exported = export_brc38_json_for_identity(&store, &ik, 1_700_000_005_000).unwrap();
        let doc = validate_brc38_json(&exported).unwrap();
        assert_eq!(doc["identityKey"].as_str(), Some(ik.as_str()));
        assert_eq!(doc["tables"]["users"][0]["identityKey"].as_str(), Some(ik.as_str()));
        let outs = doc["tables"]["outputs"].as_array().unwrap();
        assert_eq!(outs.len(), 2);
        assert_ne!(outs[0]["outputId"], outs[1]["outputId"]);
        assert!(doc["tables"]["transactions"][0]["created_at"].as_str().unwrap().ends_with('Z'));
        assert_eq!(doc["tables"]["outputTags"][0]["tag"].as_str(), Some("bnt"));
        assert_eq!(doc["tables"]["outputTagMap"].as_array().unwrap().len(), 1);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn export_brc38_omits_oversized_and_mined_input_beef_while_preserving_raw_tx() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-beef-cap-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 1).unwrap();
        let tx_oversized = "aa".repeat(32);
        let tx_small = "bb".repeat(32);
        let tx_mined = "cc".repeat(32);
        let raw_bytes = b"small-raw-tx".to_vec();
        let small_beef = b"small-beef".to_vec();
        let huge_beef = vec![0x42u8; MAX_EXPORT_INPUT_BEEF_BYTES + 128];

        store
            .with_writer(|conn| {
                conn.execute(
                    "INSERT INTO blobs (sha256, kind, byte_len, data, created_at_ms) VALUES (?1, 'raw_tx', ?2, ?3, 1)",
                    rusqlite::params!["raw_h", raw_bytes.len() as i64, raw_bytes],
                )?;
                conn.execute(
                    "INSERT INTO blobs (sha256, kind, byte_len, data, created_at_ms) VALUES (?1, 'beef', ?2, ?3, 1)",
                    rusqlite::params!["small_bf", small_beef.len() as i64, small_beef],
                )?;
                conn.execute(
                    "INSERT INTO blobs (sha256, kind, byte_len, data, created_at_ms) VALUES (?1, 'beef', ?2, ?3, 1)",
                    rusqlite::params!["huge_bf", huge_beef.len() as i64, huge_beef],
                )?;
                conn.execute(
                    "INSERT INTO transactions (txid, status, is_outgoing, satoshis, description, raw_blob_hash, beef_blob_hash, created_at_ms, updated_at_ms)
                     VALUES (?1, 'accepted', 1, -82, 'Burn 2 collectables', 'raw_h', 'huge_bf', 1000, 1000)",
                    [&tx_oversized],
                )?;
                conn.execute(
                    "INSERT INTO transactions (txid, status, is_outgoing, satoshis, description, raw_blob_hash, beef_blob_hash, created_at_ms, updated_at_ms)
                     VALUES (?1, 'accepted', 1, -50, 'Small unconfirmed', 'raw_h', 'small_bf', 1001, 1001)",
                    [&tx_small],
                )?;
                conn.execute(
                    "INSERT INTO transactions (txid, status, is_outgoing, satoshis, description, raw_blob_hash, beef_blob_hash, created_at_ms, updated_at_ms)
                     VALUES (?1, 'mined', 0, 500, 'Confirmed no bump', 'raw_h', 'small_bf', 1002, 1002)",
                    [&tx_mined],
                )?;
                Ok(())
            })
            .unwrap();

        let exported = export_brc38_json(&store, 2_000).unwrap();
        let doc = validate_brc38_json(&exported).unwrap();
        let txs = doc["tables"]["transactions"].as_array().unwrap();
        let find_tx = |id: &str| txs.iter().find(|t| t["txid"].as_str() == Some(id)).unwrap();

        let over = find_tx(&tx_oversized);
        assert!(over.get("rawTx").is_some(), "rawTx must be preserved");
        assert!(over.get("inputBEEF").is_none(), "oversized inputBEEF must be omitted");

        let small = find_tx(&tx_small);
        assert!(small.get("inputBEEF").is_some(), "small unconfirmed inputBEEF must be kept");

        let mined = find_tx(&tx_mined);
        assert!(mined.get("inputBEEF").is_none(), "mined tx must omit inputBEEF");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn export_brc38_maps_invalidated_and_rejected_to_failed_and_non_spending() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-inv-rej-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 1).unwrap();
        let tx_inv = "dd".repeat(32);
        let tx_rej = "ee".repeat(32);
        let tx_orig = "ff".repeat(32);
        store
            .with_writer(|conn| {
                conn.execute(
                    "INSERT INTO transactions (txid, status, is_outgoing, satoshis, description, created_at_ms, updated_at_ms)
                     VALUES (?1, 'invalidated', 1, -100, 'Invalidated tx', 1000, 1000),
                            (?2, 'rejected', 1, -50, 'Rejected tx', 1001, 1001),
                            (?3, 'mined', 0, 200, 'Origin tx', 900, 900)",
                    rusqlite::params![tx_inv, tx_rej, tx_orig],
                )?;
                conn.execute(
                    "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, spent_by_txid, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 0, 200, 'default', 'spendable', 1, ?3, 900, 900)",
                    rusqlite::params![format!("{tx_orig}.0"), tx_orig, tx_inv],
                )?;
                Ok(())
            })
            .unwrap();

        let exported = export_brc38_json(&store, 2_000).unwrap();
        let doc = validate_brc38_json(&exported).unwrap();
        let txs = doc["tables"]["transactions"].as_array().unwrap();
        let find_tx = |id: &str| txs.iter().find(|t| t["txid"].as_str() == Some(id)).unwrap();
        assert_eq!(find_tx(&tx_inv)["status"].as_str(), Some("failed"));
        assert_eq!(find_tx(&tx_rej)["status"].as_str(), Some("failed"));
        let outs = doc["tables"]["outputs"].as_array().unwrap();
        let orig_out = outs.iter().find(|o| o["txid"].as_str() == Some(tx_orig.as_str())).unwrap();
        assert!(orig_out.get("spentBy").is_none(), "invalidated tx must not be exported as spentBy");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn export_brc38_marks_mined_unconfirmed_change_spendable() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-brc38-mined-chg-{nanos}.sqlite3"));
        let store = AccountStore::open(&path, 1).unwrap();
        let tx_mined = "aa".repeat(32);
        let tx_unmined = "bb".repeat(32);
        let tx_quarantined = "cc".repeat(32);
        store
            .with_writer(|conn| {
                conn.execute(
                    "INSERT INTO transactions (txid, status, is_outgoing, satoshis, description, created_at_ms, updated_at_ms)
                     VALUES (?1, 'mined', 1, -100, 'Mined tx', 1000, 1000),
                            (?2, 'seen', 1, -100, 'Seen tx', 1001, 1001),
                            (?3, 'invalidated', 1, -100, 'Inv tx', 1002, 1002)",
                    rusqlite::params![tx_mined, tx_unmined, tx_quarantined],
                )?;
                // Bypass AccountStore::open repair by inserting the regressed rows after open.
                conn.execute(
                    "INSERT INTO utxos (outpoint, txid, vout, satoshis, basket, state, is_change, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 0, 7166885, 'default', 'unconfirmed_change', 1, 1000, 1000),
                            (?3, ?4, 0, 5000, 'default', 'unconfirmed_change', 1, 1001, 1001),
                            (?5, ?6, 0, 9000, 'default', 'quarantined', 1, 1002, 1002)",
                    rusqlite::params![
                        format!("{tx_mined}.0"), tx_mined,
                        format!("{tx_unmined}.0"), tx_unmined,
                        format!("{tx_quarantined}.0"), tx_quarantined,
                    ],
                )?;
                Ok(())
            })
            .unwrap();

        let exported = export_brc38_json(&store, 2_000).unwrap();
        let doc = validate_brc38_json(&exported).unwrap();
        let outs = doc["tables"]["outputs"].as_array().unwrap();
        let find_out = |id: &str| outs.iter().find(|o| o["txid"].as_str() == Some(id)).unwrap();
        assert_eq!(find_out(&tx_mined)["spendable"].as_bool(), Some(true));
        assert_eq!(find_out(&tx_unmined)["spendable"].as_bool(), Some(false));
        assert_eq!(find_out(&tx_quarantined)["spendable"].as_bool(), Some(false));

        let _ = std::fs::remove_file(&path);
    }
}
