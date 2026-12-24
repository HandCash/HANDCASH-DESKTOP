// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Durable two-phase chain ingestion pipeline.
//!
//! Replaces ad-hoc single-pass address scanning with a durable queue (`pending_ingestion`):
//! 1. **Discovery (`discover_address_utxos`)**: scans receive addresses and immediately
//!    persists newly discovered funding outputs (`satoshis > 1`) into `pending_ingestion`,
//!    notifying `ViewProjector` so the UI displays `pending_ingestion_sats` right away.
//! 2. **Drain & Verify (`drain_pending_ingestions`)**: fetches tx bytes (deduplicated by
//!    txid), pre-fetches BUMP headers, verifies txid/script/satoshis and BEEF SPV
//!    (`HC-S13-04`), persists into `utxos`, and removes from `pending_ingestion`.
//!    Transient network failures schedule exponential backoff retries instead of
//!    silently dropping outputs.

use crate::background::{load_or_fetch_verified_header, BackgroundContext};
use crate::bills::BillPolicy;
use crate::projector::DirtySlices;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::header::Network;
use handcash_net::{FetchedTxSource, TxSourceKind};
use handcash_storage::{AccountStore, PendingIngestionRecord};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_INGEST_ATTEMPTS: u32 = 8;
const DRAIN_BATCH_LIMIT: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressIngestSummary {
    pub scanned: usize,
    #[serde(default)]
    pub queued: usize,
    #[serde(default)]
    pub queued_sats: u64,
    pub imported: usize,
    pub imported_sats: u64,
    #[serde(default)]
    pub pending_sats: u64,
    #[serde(default)]
    pub pending_count: u64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Exponential backoff delay in ms for transient fetch failures (5s -> 15s -> 45s -> ... capped at 5m).
fn retry_backoff_ms(attempts: u32) -> i64 {
    let base_ms: i64 = 5_000;
    let mult = 3_i64.saturating_pow(attempts.min(5));
    base_ms.saturating_mul(mult).min(300_000)
}

/// Verify and persist one discovered receive-address funding output (`satoshis > 1`)
/// from its fetched BEEF or raw transaction bytes. Fails closed if the output does not
/// exist, does not match `expected_script`, or does not match `expected_satoshis`.
///
/// Security (`HC-S13-04`): NEVER trusts indexer-asserted confirmation flags to mark a
/// transaction `mined`. Only a BEEF whose BUMP passes unified `verify_beef_spv_in_store`
/// against a verified best-chain header marks the transaction `mined`; all other inputs
/// are recorded as unconfirmed and queued for BUMP proof settlement.
/// Returns `Ok(true)` when newly persisted, `Ok(false)` when already known in SQLite.
#[allow(clippy::too_many_arguments)]
pub fn verify_and_persist_output(
    store: &AccountStore,
    address: &str,
    expected_script: &[u8],
    txid: &str,
    vout: u32,
    expected_satoshis: u64,
    _indexer_confirmed: bool,
    source_kind: TxSourceKind,
    source_bytes: &[u8],
    derivation_json: Option<String>,
    now_ms: i64,
) -> Result<bool, String> {
    let txid_low = txid.trim().to_ascii_lowercase();
    if expected_satoshis <= 1 {
        return Ok(false);
    }
    let outpoint = format!("{txid_low}.{vout}");
    if !store
        .get_utxos_by_outpoints(std::slice::from_ref(&outpoint))
        .map_err(|e| e.to_string())?
        .is_empty()
    {
        let _ = store.remove_pending_ingestion(&outpoint);
        return Ok(false);
    }

    let network = if address.trim().starts_with(['m', 'n', '2']) {
        Network::Testnet
    } else {
        Network::Mainnet
    };

    let (tx, verified_mined): (handcash_bitcoin::tx::Transaction, Option<(u64, String, Vec<u8>)>) =
        match source_kind {
            TxSourceKind::Beef => {
                let mut beef = Beef::from_bytes(source_bytes)
                    .map_err(|e| format!("invalid BEEF for {txid_low}: {e}"))?;
                beef.link_matching_bumps();
                let verified = crate::spend_pipeline::verify_beef_spv_in_store(
                    store,
                    &beef,
                    Some(&txid_low),
                    network,
                    HashMap::new(),
                )
                .map_err(|e| format!("BEEF SPV verification failed for {txid_low}: {e}"))?;
                let tx = beef
                    .find_tx(&txid_low)
                    .cloned()
                    .ok_or_else(|| format!("tx {txid_low} missing from BEEF"))?;
                let mined = verified
                    .mined_block_height
                    .zip(verified.mined_merkle_root)
                    .and_then(|(h, mr)| {
                        beef.find_bump(&txid_low)
                            .map(|b| (h, mr, b.to_bytes()))
                    });
                (tx, mined)
            }
            TxSourceKind::RawTx => {
                let tx = handcash_bitcoin::tx::Transaction::from_bytes(source_bytes)
                    .map_err(|e| format!("invalid raw tx for {txid_low}: {e}"))?;
                // Raw tx has no verified BUMP — never credit as mined (`HC-S13-04`).
                (tx, None)
            }
        };

    let actual_txid = tx.txid_hex().map_err(|e| format!("txid calc failed: {e}"))?;
    if !actual_txid.eq_ignore_ascii_case(&txid_low) {
        return Err(format!(
            "fetched txid mismatch: expected {txid_low}, got {actual_txid}"
        ));
    }
    let Some(tx_out) = tx.outputs.get(vout as usize) else {
        return Err(format!("output {outpoint} out of range"));
    };
    if tx_out.satoshis != expected_satoshis {
        return Err(format!(
            "output {outpoint} satoshis mismatch: indexer={}, tx={}",
            expected_satoshis, tx_out.satoshis
        ));
    }
    if tx_out.locking_script != expected_script {
        return Err(format!(
            "output {outpoint} locking script does not pay {address}"
        ));
    }

    let kind_str = match source_kind {
        TxSourceKind::Beef => "beef",
        TxSourceKind::RawTx => "raw",
    };
    store
        .upsert_tx_blob(&txid_low, kind_str, source_bytes, now_ms)
        .map_err(|e| e.to_string())?;
    let script_hash = store
        .put_blob("script", expected_script, now_ms)
        .map_err(|e| e.to_string())?;
    let rec = handcash_storage::UtxoRecord {
        outpoint: outpoint.clone(),
        txid: txid_low.clone(),
        vout,
        satoshis: tx_out.satoshis,
        basket: "default".into(),
        state: handcash_storage::UtxoState::Spendable,
        is_change: true,
        derivation_json,
        script_blob_hash: Some(script_hash),
        spent_by_txid: None,
    };
    store.upsert_utxo(&rec, now_ms).map_err(|e| e.to_string())?;
    let _ = store.remove_pending_ingestion(&outpoint);

    if let Some(pkh) = handcash_storage::pub_key_hash_hex_from_p2pkh(expected_script) {
        if let Ok(key_state) = store.record_incoming_key_funding(
            &pkh,
            "tier1_counterparty_hash_locked",
            "identity_rooted",
            Some("receive_address"),
            Some("identity_self"),
            now_ms,
        ) {
            let policy = BillPolicy::default();
            if key_state == "exposed" && tx_out.satoshis < policy.dust_threshold_sats {
                let _ = store.quarantine_utxo(&outpoint, now_ms);
            }
        }
    }

    let title = format!("Received {} sats", tx_out.satoshis);
    let _ = store.record_received_activity_if_missing(
        &txid_low,
        tx_out.satoshis,
        &title,
        Some(address),
        verified_mined.is_some(),
        now_ms,
    );
    if let Some((height, merkle_root, bump_bytes)) = verified_mined {
        let _ = store.mark_tx_mined(&txid_low, height, &merkle_root, &bump_bytes, now_ms);
    } else {
        let _ = store.enqueue_proof_request(&txid_low, now_ms);
    }
    Ok(true)
}

/// Verify and persist with safe `TxSourceKind::RawTx` fallback when a fetched BEEF
/// fails SPV verification (e.g. missing historical header or pruned parent).
/// Preserves `HC-S13-04`: the fallback never credits `mined`.
#[allow(clippy::too_many_arguments)]
pub fn verify_and_persist_output_with_fallback(
    store: &AccountStore,
    address: &str,
    expected_script: &[u8],
    txid: &str,
    vout: u32,
    expected_satoshis: u64,
    source_kind: TxSourceKind,
    source_bytes: &[u8],
    derivation_json: Option<String>,
    now_ms: i64,
) -> Result<bool, String> {
    match verify_and_persist_output(
        store,
        address,
        expected_script,
        txid,
        vout,
        expected_satoshis,
        false,
        source_kind,
        source_bytes,
        derivation_json.clone(),
        now_ms,
    ) {
        Ok(inserted) => Ok(inserted),
        Err(err) if source_kind == TxSourceKind::Beef => {
            eprintln!(
                "[ingestion] BEEF verify failed for {} ({err}); falling back to unconfirmed raw tx + proof poll",
                &txid[..txid.len().min(12)]
            );
            let Some(raw_bytes) = Beef::from_bytes(source_bytes)
                .ok()
                .and_then(|b| b.find_tx(txid).cloned())
                .and_then(|tx| tx.to_bytes().ok())
            else {
                return Err(err);
            };
            verify_and_persist_output(
                store,
                address,
                expected_script,
                txid,
                vout,
                expected_satoshis,
                false,
                TxSourceKind::RawTx,
                &raw_bytes,
                derivation_json,
                now_ms,
            )
        }
        Err(err) => Err(err),
    }
}

/// Phase 1: Discover unspent funding outputs on `address` and durably enqueue any
/// not yet in `utxos` into `pending_ingestion`, immediately notifying `ViewProjector`.
pub async fn discover_address_utxos(
    ctx: &BackgroundContext,
    address: &str,
    derivation_json: Option<String>,
) -> Result<AddressIngestSummary, String> {
    let addr = address.trim();
    if addr.is_empty() {
        return Ok(AddressIngestSummary::default());
    }
    // Validate address upfront.
    let _ = handcash_bitcoin::signer::address_to_locking_script(addr)
        .map_err(|e| format!("invalid receive address {addr}: {e}"))?;
    let is_testnet = ctx.account_id.starts_with("test:") || ctx.fetcher.is_testnet();
    let fetcher = ctx.fetcher.with_testnet(is_testnet);
    let rows = fetcher
        .fetch_address_unspent(addr)
        .await
        .map_err(|e| e.to_string())?;
    let mut summary = AddressIngestSummary {
        scanned: rows.len(),
        ..Default::default()
    };
    if rows.is_empty() {
        let (ps, pc) = ctx.store.pending_ingestion_totals().unwrap_or((0, 0));
        summary.pending_sats = ps;
        summary.pending_count = pc;
        return Ok(summary);
    }

    let candidates: Vec<_> = rows.into_iter().filter(|r| r.satoshis > 1).collect();
    if !candidates.is_empty() {
        let candidate_ops: Vec<String> = candidates
            .iter()
            .map(|r| format!("{}.{}", r.txid.trim().to_ascii_lowercase(), r.vout))
            .collect();
        let existing_ops: HashSet<String> = ctx
            .store
            .get_utxos_by_outpoints(&candidate_ops)
            .unwrap_or_default()
            .into_iter()
            .map(|u| u.outpoint)
            .collect();
        let now = now_ms();
        for row in candidates {
            let txid_low = row.txid.trim().to_ascii_lowercase();
            let outpoint = format!("{txid_low}.{}", row.vout);
            if existing_ops.contains(&outpoint) {
                continue;
            }
            let rec = PendingIngestionRecord {
                outpoint,
                txid: txid_low,
                vout: row.vout,
                address: addr.to_string(),
                satoshis: row.satoshis,
                derivation_json: derivation_json.clone(),
                state: "discovered".into(),
                attempts: 0,
                last_error: None,
                next_retry_at_ms: 0,
                discovered_at_ms: now,
                updated_at_ms: now,
            };
            if let Ok(true) = ctx.store.enqueue_pending_ingestion(&rec) {
                summary.queued += 1;
                summary.queued_sats = summary.queued_sats.saturating_add(row.satoshis);
            }
        }
    }

    let (ps, pc) = ctx.store.pending_ingestion_totals().unwrap_or((0, 0));
    summary.pending_sats = ps;
    summary.pending_count = pc;
    if summary.queued > 0 {
        let bal = ctx.store.balance_summary().ok();
        ctx.projector.mark_dirty(
            &ctx.account_id,
            ctx.generation,
            DirtySlices {
                balance: true,
                items: false,
                activity: false,
                sync: true,
            },
            bal,
        );
    }
    Ok(summary)
}

/// Phase 2: Drain due `pending_ingestion` rows, deduplicating tx fetches by txid,
/// verifying each output, persisting to `utxos`, and scheduling backoff retries on
/// transient network errors.
pub async fn drain_pending_ingestions(ctx: &BackgroundContext) -> AddressIngestSummary {
    let mut summary = AddressIngestSummary::default();
    let now = now_ms();
    let due = match ctx.store.list_due_pending_ingestions(now, DRAIN_BATCH_LIMIT) {
        Ok(rows) => rows,
        Err(_) => return summary,
    };
    if due.is_empty() {
        let (ps, pc) = ctx.store.pending_ingestion_totals().unwrap_or((0, 0));
        summary.pending_sats = ps;
        summary.pending_count = pc;
        return summary;
    }

    let is_testnet = ctx.account_id.starts_with("test:") || ctx.fetcher.is_testnet();
    let fetcher = ctx.fetcher.with_testnet(is_testnet);
    let mut tx_cache: HashMap<String, Result<FetchedTxSource, String>> = HashMap::new();
    let mut changed_pending = false;

    for item in due {
        if ctx.scheduler.is_spend_active() {
            break;
        }
        let expected_script = match handcash_bitcoin::signer::address_to_locking_script(&item.address) {
            Ok(s) => s,
            Err(e) => {
                let _ = ctx.store.mark_pending_ingestion_failed(
                    &item.outpoint,
                    &format!("invalid address: {e}"),
                    now_ms(),
                );
                changed_pending = true;
                continue;
            }
        };

        let fetched = if let Some(cached) = tx_cache.get(&item.txid) {
            cached.clone()
        } else {
            let res = fetcher
                .fetch_tx_source(&item.txid, true)
                .await
                .map_err(|e| e.to_string());
            if let Ok(ref src) = res {
                if src.kind == TxSourceKind::Beef {
                    if let Ok(parsed) = Beef::from_bytes(&src.bytes) {
                        for bump in &parsed.bumps {
                            let _ = load_or_fetch_verified_header(ctx, bump.block_height).await;
                        }
                    }
                }
            }
            tx_cache.insert(item.txid.clone(), res.clone());
            res
        };

        let src = match fetched {
            Ok(s) => s,
            Err(err) => {
                let t_now = now_ms();
                if item.attempts + 1 >= MAX_INGEST_ATTEMPTS {
                    let _ = ctx
                        .store
                        .mark_pending_ingestion_failed(&item.outpoint, &err, t_now);
                } else {
                    let next_retry = t_now.saturating_add(retry_backoff_ms(item.attempts));
                    let _ = ctx.store.mark_pending_ingestion_retry(
                        &item.outpoint,
                        &err,
                        next_retry,
                        t_now,
                    );
                }
                changed_pending = true;
                continue;
            }
        };

        match verify_and_persist_output_with_fallback(
            &ctx.store,
            &item.address,
            &expected_script,
            &item.txid,
            item.vout,
            item.satoshis,
            src.kind,
            &src.bytes,
            item.derivation_json.clone(),
            now_ms(),
        ) {
            Ok(true) => {
                summary.imported += 1;
                summary.imported_sats = summary.imported_sats.saturating_add(item.satoshis);
                changed_pending = true;
            }
            Ok(false) => {
                let _ = ctx.store.remove_pending_ingestion(&item.outpoint);
                changed_pending = true;
            }
            Err(err) => {
                let _ = ctx
                    .store
                    .mark_pending_ingestion_failed(&item.outpoint, &err, now_ms());
                changed_pending = true;
            }
        }
    }

    let (ps, pc) = ctx.store.pending_ingestion_totals().unwrap_or((0, 0));
    summary.pending_sats = ps;
    summary.pending_count = pc;
    if summary.imported > 0 || changed_pending {
        let bal = ctx.store.balance_summary().ok();
        ctx.projector.mark_dirty(
            &ctx.account_id,
            ctx.generation,
            DirtySlices {
                balance: true,
                items: false,
                activity: summary.imported > 0,
                sync: true,
            },
            bal,
        );
    }
    summary
}

/// Full two-phase address ingestion: discover new UTXOs into `pending_ingestion`,
/// then drain due pending items.
pub async fn ingest_receive_address_utxos(
    ctx: &BackgroundContext,
    address: &str,
    derivation_json: Option<String>,
) -> Result<AddressIngestSummary, String> {
    let mut summary = discover_address_utxos(ctx, address, derivation_json).await?;
    let drained = drain_pending_ingestions(ctx).await;
    summary.imported = summary.imported.saturating_add(drained.imported);
    summary.imported_sats = summary.imported_sats.saturating_add(drained.imported_sats);
    summary.pending_sats = drained.pending_sats;
    summary.pending_count = drained.pending_count;
    Ok(summary)
}

/// Ingest one known receive-address funding output (`satoshis > 1`) from an already-fetched
/// BEEF or raw transaction, pre-fetching any BUMP headers and falling back to unconfirmed
/// raw-tx ingest + proof polling if BEEF verification cannot yet complete.
#[allow(clippy::too_many_arguments)]
pub async fn ingest_single_tx_address_output(
    ctx: &BackgroundContext,
    address: &str,
    txid: &str,
    vout: u32,
    expected_satoshis: u64,
    source_kind: TxSourceKind,
    source_bytes: &[u8],
    derivation_json: Option<String>,
) -> Result<bool, String> {
    let addr = address.trim();
    let expected_script = handcash_bitcoin::signer::address_to_locking_script(addr)
        .map_err(|e| format!("invalid receive address {addr}: {e}"))?;
    if source_kind == TxSourceKind::Beef {
        if let Ok(parsed) = Beef::from_bytes(source_bytes) {
            for bump in &parsed.bumps {
                let _ = load_or_fetch_verified_header(ctx, bump.block_height).await;
            }
        }
    }
    let inserted = verify_and_persist_output_with_fallback(
        &ctx.store,
        addr,
        &expected_script,
        txid,
        vout,
        expected_satoshis,
        source_kind,
        source_bytes,
        derivation_json,
        now_ms(),
    )?;
    if inserted {
        let bal = ctx.store.balance_summary().ok();
        ctx.projector.mark_dirty(
            &ctx.account_id,
            ctx.generation,
            DirtySlices {
                balance: true,
                items: false,
                activity: true,
                sync: true,
            },
            bal,
        );
    }
    Ok(inserted)
}
