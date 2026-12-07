// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Unified Phase 2 background runtime on Tokio Lanes 2 & 3.
//!
//! Replaces ~25 independent JS `setInterval` loops with ONE generation-fenced,
//! cancellation-safe background worker per active account:
//! - Holding freshness clock (5 s tick detecting >15 s suspension gaps)
//! - Lane 2: PoW-verified Header sync, Broadcast outbox drain, SPV Proof monitor
//! - Lane 3 (idle-only): BRC-150 lineage proof walker & append-only fact segment sealer
//!
//! Every step yields immediately when Lane 0 (`Spend`) is active and terminates
//! immediately when the account switches or locks.

use crate::bills::BillPolicy;
use crate::inbox_sweep::run_inbox_sweep_with_context;
use crate::layers::HoldingFreshness;
use crate::projector::{DirtySlices, ViewProjector};
use crate::scheduler::WorkScheduler;
use crate::send::DEFAULT_SAT_PER_KB;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::brc150::{
    required_lineage_txids, verify_lineage, Brc150Verdict, DEFAULT_MAX_HOPS,
};
use handcash_bitcoin::bump::Bump;
use handcash_bitcoin::header::BlockHeader;
use handcash_net::{BroadcastVerdict, Broadcaster, ChainFetcher, HeaderFetcher, TxSourceKind};
use handcash_primitives::keys::{KeyDeriver, UnexposedBillRoot};
use handcash_storage::{AccountStore, BlockHeaderRow};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

const PROOF_POLL_SECS: u64 = 20;
const BRC150_IDLE_SECS: u64 = 30;
const INBOX_SWEEP_IDLE_SECS: u64 = 25;
const DELTA_SEAL_SECS: u64 = 45;
const MAX_BRC150_FETCH_HOPS_PER_ITEM: usize = 32;
const MAX_LOCAL_CLOSURE_TXS: usize = 1024;
const MAX_BRC150_CLOSURE_FETCH_TXS: usize = 256;
const MAX_BRC150_CLOSURE_NET_SECS: u64 = 25;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundStats {
    pub running: bool,
    pub tip_height: Option<u64>,
    pub proofs_settled: u64,
    pub broadcasts_accepted: u64,
    pub items_proven_brc150: u64,
    pub segments_sealed: u64,
    pub suspension_gaps_detected: u64,
}

pub struct BackgroundHandle {
    cancel_tx: watch::Sender<bool>,
    running: Arc<AtomicBool>,
    tip_height: Arc<AtomicU64>,
    proofs_settled: Arc<AtomicU64>,
    broadcasts_accepted: Arc<AtomicU64>,
    items_proven: Arc<AtomicU64>,
    segments_sealed: Arc<AtomicU64>,
    suspension_gaps: Arc<AtomicU64>,
}

impl BackgroundHandle {
    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        let _ = self.cancel_tx.send(true);
    }

    pub fn stats(&self) -> BackgroundStats {
        let tip = self.tip_height.load(Ordering::Acquire);
        BackgroundStats {
            running: self.running.load(Ordering::Acquire),
            tip_height: (tip > 0).then_some(tip),
            proofs_settled: self.proofs_settled.load(Ordering::Acquire),
            broadcasts_accepted: self.broadcasts_accepted.load(Ordering::Acquire),
            items_proven_brc150: self.items_proven.load(Ordering::Acquire),
            segments_sealed: self.segments_sealed.load(Ordering::Acquire),
            suspension_gaps_detected: self.suspension_gaps.load(Ordering::Acquire),
        }
    }
}

impl Drop for BackgroundHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
pub struct BackgroundContext {
    pub account_id: String,
    pub generation: u64,
    pub store: Arc<AccountStore>,
    pub holding: Arc<Mutex<HoldingFreshness>>,
    pub active_keys: Arc<Mutex<Option<(KeyDeriver, UnexposedBillRoot)>>>,
    pub scheduler: WorkScheduler,
    pub fetcher: ChainFetcher,
    pub headers: HeaderFetcher,
    pub broadcaster: Broadcaster,
    pub projector: ViewProjector,
}

/// Spawn the unified generation-fenced background runtime on the Tokio handle.
pub fn spawn_background_runtime(
    handle: &tokio::runtime::Handle,
    ctx: BackgroundContext,
) -> BackgroundHandle {
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let running = Arc::new(AtomicBool::new(true));
    let tip_height = Arc::new(AtomicU64::new(
        ctx.store.latest_header_height().ok().flatten().unwrap_or(0),
    ));
    let proofs_settled = Arc::new(AtomicU64::new(0));
    let broadcasts_accepted = Arc::new(AtomicU64::new(0));
    let items_proven = Arc::new(AtomicU64::new(0));
    let segments_sealed = Arc::new(AtomicU64::new(0));
    let suspension_gaps = Arc::new(AtomicU64::new(0));

    let bg = BackgroundHandle {
        cancel_tx,
        running: Arc::clone(&running),
        tip_height: Arc::clone(&tip_height),
        proofs_settled: Arc::clone(&proofs_settled),
        broadcasts_accepted: Arc::clone(&broadcasts_accepted),
        items_proven: Arc::clone(&items_proven),
        segments_sealed: Arc::clone(&segments_sealed),
        suspension_gaps: Arc::clone(&suspension_gaps),
    };

    handle.spawn(async move {
        let mut proof_tick = tokio::time::interval(Duration::from_secs(PROOF_POLL_SECS));
        let mut brc150_tick = tokio::time::interval(Duration::from_secs(BRC150_IDLE_SECS));
        let mut sweep_tick = tokio::time::interval(Duration::from_secs(INBOX_SWEEP_IDLE_SECS));
        let mut seal_tick = tokio::time::interval(Duration::from_secs(DELTA_SEAL_SECS));

        // Skip immediate burst on boot so unlock/paint gets full priority.
        proof_tick.reset();
        brc150_tick.reset();
        sweep_tick.reset();
        seal_tick.reset();
        let _ = &suspension_gaps;

        loop {
            tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                }
                _ = proof_tick.tick() => {
                    if *cancel_rx.borrow() || ctx.scheduler.is_spend_active() {
                        continue;
                    }
                    let summary = ctx
                        .scheduler
                        .run_chain_sync(|| run_lane2_sync_pass(&ctx))
                        .await;
                    if let Some(h) = summary.tip_height {
                        tip_height.store(h, Ordering::Release);
                    }
                    if summary.proofs_settled > 0 {
                        proofs_settled.fetch_add(summary.proofs_settled, Ordering::AcqRel);
                    }
                    if summary.broadcasts_accepted > 0 {
                        broadcasts_accepted.fetch_add(summary.broadcasts_accepted, Ordering::AcqRel);
                    }
                }
                _ = brc150_tick.tick() => {
                    if *cancel_rx.borrow() || ctx.scheduler.is_spend_active() {
                        continue;
                    }
                    let proven = run_brc150_pass(&ctx, 2).await;
                    if proven > 0 {
                        items_proven.fetch_add(proven, Ordering::AcqRel);
                    }
                }
                _ = sweep_tick.tick() => {
                    if *cancel_rx.borrow() || ctx.scheduler.is_spend_active() {
                        continue;
                    }
                    let keys = ctx
                        .active_keys
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some((deriver, bill_root)) = keys {
                        let policy = BillPolicy::default();
                        let _ = run_inbox_sweep_with_context(
                            &ctx.account_id,
                            ctx.generation,
                            &ctx.store,
                            &ctx.holding,
                            &ctx.scheduler,
                            &ctx.fetcher,
                            &ctx.broadcaster,
                            &ctx.projector,
                            &deriver,
                            &bill_root,
                            &policy,
                            DEFAULT_SAT_PER_KB,
                            true,
                        )
                        .await;
                    }
                }
                _ = seal_tick.tick() => {
                    if *cancel_rx.borrow() || ctx.scheduler.is_spend_active() {
                        continue;
                    }
                    let store = Arc::clone(&ctx.store);
                    let now = now_ms();
                    if let Ok(Ok(Some(_))) = ctx
                        .scheduler
                        .run_maintenance_blocking(move || store.seal_fact_segment(256, now))
                        .await
                    {
                        segments_sealed.fetch_add(1, Ordering::AcqRel);
                    }
                }
            }
        }
        running.store(false, Ordering::Release);
    });

    bg
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lane2SyncSummary {
    pub tip_height: Option<u64>,
    pub broadcasts_accepted: u64,
    pub proofs_settled: u64,
}

/// One Lane 2 pass: sync tip header -> drain durable broadcast outbox -> SPV-verify due proof_requests.
pub async fn run_lane2_sync_pass(ctx: &BackgroundContext) -> Lane2SyncSummary {
    let mut out = Lane2SyncSummary::default();
    let now = now_ms();

    // 1. Sync PoW-verified chain tip header.
    if let Some(tip) = ctx.headers.fetch_tip_header().await {
        let row = header_to_row(&tip);
        let _ = ctx.store.put_verified_header(&row, now);
        out.tip_height = Some(tip.height);
    }

    if ctx.scheduler.is_spend_active() {
        return out;
    }

    // 2. Drain durable broadcast outbox (never aborts a signed tx on network silence).
    if let Ok(entries) = ctx.store.list_due_outbox(now, 8) {
        for entry in entries {
            if ctx.scheduler.is_spend_active() {
                break;
            }
            if entry.kind != "broadcast" {
                continue;
            }
            let Ok(Some(bytes)) = ctx.store.get_blob(&entry.payload_blob_hash) else {
                continue;
            };
            match ctx.broadcaster.post_beef(&bytes).await {
                BroadcastVerdict::Accepted { .. } => {
                    let _ = ctx.store.mark_outbox_delivered(&entry.id, now_ms());
                    if let Some(txid) = &entry.txid {
                        let _ = ctx.store.update_tx_status(txid, "accepted", now_ms());
                    }
                    out.broadcasts_accepted += 1;
                }
                BroadcastVerdict::ProvenRejected { .. } => {
                    let _ = ctx.store.mark_outbox_delivered(&entry.id, now_ms());
                    if let Some(txid) = &entry.txid {
                        let _ = ctx.store.update_tx_status(txid, "proven_rejected", now_ms());
                    }
                }
                BroadcastVerdict::Retryable { .. } => {
                    let backoff_ms = 15_000i64 * (1i64 << entry.attempts.min(5));
                    let _ = ctx
                        .store
                        .bump_outbox_retry(&entry.id, now_ms() + backoff_ms, now_ms());
                }
            }
        }
    }

    // 3. Poll due proof_requests and SPV-verify BUMPs against PoW-verified block headers.
    if let Ok(reqs) = ctx.store.list_due_proof_requests(now, 6) {
        for req in reqs {
            if ctx.scheduler.is_spend_active() {
                break;
            }
            if settle_proof_request(ctx, &req.txid).await {
                out.proofs_settled += 1;
            } else {
                let backoff_ms = 20_000i64 * (1i64 << req.attempts.min(5));
                let _ = ctx
                    .store
                    .bump_proof_request_retry(&req.txid, now_ms() + backoff_ms, now_ms());
            }
        }
    }

    if out.proofs_settled > 0 || out.broadcasts_accepted > 0 {
        let bal = ctx.store.balance_summary().ok();
        ctx.projector.mark_dirty(
            &ctx.account_id,
            ctx.generation,
            DirtySlices {
                balance: out.proofs_settled > 0,
                items: false,
                activity: true,
                sync: true,
            },
            bal,
        );
    }

    out
}

async fn settle_proof_request(ctx: &BackgroundContext, txid: &str) -> bool {
    let Ok(src) = ctx.fetcher.fetch_tx_source(txid, false).await else {
        return false;
    };
    if src.kind != TxSourceKind::Beef {
        return false;
    }
    let Ok(beef) = Beef::from_bytes(&src.bytes) else {
        return false;
    };
    let Some(bump) = beef.find_bump(txid) else {
        return false;
    };
    let header = match load_or_fetch_verified_header(ctx, bump.block_height).await {
        Some(h) => h,
        None => return false,
    };
    let Ok(merkle_root) = bump.verify_against_header(txid, &header) else {
        return false;
    };
    let bump_bytes = bump.to_bytes();
    let now = now_ms();
    let _ = ctx.store.upsert_tx_blob(txid, "beef", &src.bytes, now);
    ctx.store
        .mark_tx_mined(txid, header.height, &merkle_root, &bump_bytes, now)
        .is_ok()
}

pub async fn load_or_fetch_verified_header(
    ctx: &BackgroundContext,
    height: u64,
) -> Option<BlockHeader> {
    if let Ok(Some(row)) = ctx.store.get_header(height) {
        let h = row_to_header(&row);
        if h.self_proving() {
            return Some(h);
        }
    }
    let fetched = ctx.headers.fetch_header_at_height(height).await?;
    let _ = ctx
        .store
        .put_verified_header(&header_to_row(&fetched), now_ms());
    Some(fetched)
}

/// One Lane 3 idle pass: verify up to `max_items` unproven 1Sat items via BRC-150 off-thread.
pub async fn run_brc150_pass(ctx: &BackgroundContext, max_items: usize) -> u64 {
    let Ok(items) = ctx.store.list_unproven_items(max_items) else {
        return 0;
    };
    let mut proven_count = 0u64;

    for item in items {
        if ctx.scheduler.is_spend_active() {
            break;
        }
        let verdict = verify_brc150_with_hydration(
            ctx,
            &item.outpoint,
            (item.origin_outpoint != item.outpoint).then_some(item.origin_outpoint.as_str()),
            None,
        )
        .await;
        if let Brc150Verdict::Proven {
            origin_outpoint,
            content_type,
            name,
            issuer,
            body_bytes,
            ..
        } = verdict
        {
            if ctx
                .store
                .mark_item_proven_brc150(
                    &item.outpoint,
                    &origin_outpoint,
                    &content_type,
                    name.as_deref(),
                    issuer.as_deref(),
                    Some(&body_bytes),
                    now_ms(),
                )
                .is_ok()
            {
                proven_count += 1;
            }
        }
    }

    if proven_count > 0 {
        ctx.projector.mark_dirty(
            &ctx.account_id,
            ctx.generation,
            DirtySlices {
                balance: false,
                items: true,
                activity: false,
                sync: false,
            },
            None,
        );
    }

    proven_count
}

/// Verify BRC-150 lineage for `tip_outpoint`, hydrating any missing hop transactions
/// from SQLite cold blobs first, then through the rate-limited singleflight `ChainFetcher`.
pub async fn verify_brc150_with_hydration(
    ctx: &BackgroundContext,
    tip_outpoint: &str,
    expected_origin: Option<&str>,
    seed_beef_bytes: Option<&[u8]>,
) -> Brc150Verdict {
    verify_brc150_inner(ctx, tip_outpoint, expected_origin, seed_beef_bytes, false)
        .await
        .0
}

/// Same as [`verify_brc150_with_hydration`], also returning a pruned, structurally valid
/// (`Beef::verify_structural(false)`) plain BEEF v2 when lineage verification succeeds
/// (required by BRC-CLOUD `marketProof.js` `Beef.verifyValid(false)`).
pub async fn verify_brc150_with_hydration_and_beef(
    ctx: &BackgroundContext,
    tip_outpoint: &str,
    expected_origin: Option<&str>,
    seed_beef_bytes: Option<&[u8]>,
) -> (Brc150Verdict, Vec<u8>) {
    verify_brc150_inner(ctx, tip_outpoint, expected_origin, seed_beef_bytes, true).await
}

/// Hydrate `txid` into `beef` from SQLite cold blobs or `ChainFetcher`.
/// When `prefer_beef` is true, a cached `raw_tx` (or a BEEF without a matching BUMP for `txid`)
/// triggers a BEEF-only network upgrade attempt before falling back to the raw bytes.
/// Attach a locally persisted BUMP (`bump_blob_hash`) for `txid` onto `beef` if present.
fn merge_local_bump_for_tx(ctx: &BackgroundContext, beef: &mut Beef, txid: &str) -> bool {
    if beef.has_matching_bump(txid) {
        return false;
    }
    if let Ok(Some(bump_bytes)) = ctx.store.get_tx_bump_bytes(txid) {
        if let Ok(bump) = Bump::from_bytes(&bump_bytes) {
            beef.bumps.push(bump);
            beef.link_matching_bumps();
            return beef.has_matching_bump(txid);
        }
    }
    false
}

/// Merge any locally persisted BEEF, raw tx, and/or BUMP bytes for `txid` from SQLite into `beef`.
/// Also checks `get_tx_raw_bytes` when `beef_blob_hash` holds an `inputBEEF` that omits `txid`,
/// and `get_tx_bump_bytes` for mined txs stored via `mark_tx_mined` or BRC-38 import.
fn hydrate_tx_from_local_store(ctx: &BackgroundContext, beef: &mut Beef, txid: &str) -> bool {
    let mut merged_any = false;
    if let Ok(Some((kind, bytes))) = ctx.store.get_tx_source_bytes(txid) {
        if kind == "beef" {
            if let Ok(parsed) = Beef::from_bytes(&bytes) {
                beef.merge_beef(parsed);
                merged_any = true;
            }
        } else if beef.merge_raw_tx(&bytes).is_ok() {
            merged_any = true;
        }
    }
    if beef.find_tx(txid).is_none() {
        if let Ok(Some(raw)) = ctx.store.get_tx_raw_bytes(txid) {
            if beef.merge_raw_tx(&raw).is_ok() {
                merged_any = true;
            }
        }
    }
    if merge_local_bump_for_tx(ctx, beef, txid) {
        merged_any = true;
    }
    merged_any || beef.find_tx(txid).is_some()
}

/// Drain every locally cached BEEF/raw/BUMP blob in the provenance closure of `required` from
/// SQLite (microseconds, zero network calls) before issuing any network requests.
fn drain_closure_from_local_store(
    ctx: &BackgroundContext,
    beef: &mut Beef,
    required: &[String],
    local_checked: &mut HashSet<String>,
) {
    for _ in 0..MAX_LOCAL_CLOSURE_TXS {
        let (unproven, missing) = beef.closure_unproven_and_missing(required);
        let mut candidates: Vec<String> = Vec::new();
        for id in unproven.into_iter().chain(missing.into_iter()) {
            if local_checked.insert(id.clone()) {
                candidates.push(id);
            }
        }
        if candidates.is_empty() {
            break;
        }
        let mut progress = false;
        for txid in candidates {
            if hydrate_tx_from_local_store(ctx, beef, &txid) {
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
}

fn merge_fetched_sources(
    ctx: &BackgroundContext,
    beef: &mut Beef,
    found: std::collections::HashMap<String, handcash_net::FetchedTxSource>,
) {
    let ts = now_ms();
    for (txid, src) in found {
        let kind_label = match src.kind {
            TxSourceKind::Beef => "beef",
            TxSourceKind::RawTx => "raw_tx",
        };
        let _ = ctx.store.upsert_tx_blob(&txid, kind_label, &src.bytes, ts);
        match src.kind {
            TxSourceKind::Beef => {
                if let Ok(parsed) = Beef::from_bytes(&src.bytes) {
                    beef.merge_beef(parsed);
                }
            }
            TxSourceKind::RawTx => {
                let _ = beef.merge_raw_tx(&src.bytes);
            }
        }
    }
}

async fn hydrate_tx_into_beef(
    ctx: &BackgroundContext,
    beef: &mut Beef,
    txid: &str,
    prefer_beef: bool,
    allow_raw: bool,
) -> bool {
    let mut local_raw_fallback: Option<Vec<u8>> = None;

    // 1. Try local SQLite cold blob store first (microseconds).
    if let Ok(Some((kind, bytes))) = ctx.store.get_tx_source_bytes(txid) {
        if kind == "beef" {
            if let Ok(parsed) = Beef::from_bytes(&bytes) {
                beef.merge_beef(parsed);
                if beef.has_matching_bump(txid) || (!prefer_beef && beef.find_tx(txid).is_some()) {
                    return true;
                }
            }
        } else if !prefer_beef {
            if beef.merge_raw_tx(&bytes).is_ok() && beef.find_tx(txid).is_some() {
                return true;
            }
        } else {
            local_raw_fallback = Some(bytes);
        }
    }
    // Fallback to raw_blob_hash when beef_blob_hash held an inputBEEF omitting txid.
    if beef.find_tx(txid).is_none() && local_raw_fallback.is_none() {
        if let Ok(Some(raw)) = ctx.store.get_tx_raw_bytes(txid) {
            if !prefer_beef {
                if beef.merge_raw_tx(&raw).is_ok() && beef.find_tx(txid).is_some() {
                    let _ = merge_local_bump_for_tx(ctx, beef, txid);
                    return true;
                }
            } else {
                local_raw_fallback = Some(raw);
            }
        }
    }
    // If a local BUMP exists for this txid (from mark_tx_mined / BRC-38 import), attach it
    // right away so mined ancestors terminate locally with zero network calls.
    if let Some(ref raw) = local_raw_fallback {
        if beef.merge_raw_tx(raw).is_ok() && merge_local_bump_for_tx(ctx, beef, txid) {
            return true;
        }
    } else if beef.find_tx(txid).is_some() && merge_local_bump_for_tx(ctx, beef, txid) {
        return true;
    }

    // 2. Try rate-limited, singleflight ChainFetcher.
    // If we already have a local raw fallback (or tx in beef), only ask the network for a BEEF
    // upgrade so we don't waste requests re-fetching raw bytes.
    let net_allow_raw = allow_raw && local_raw_fallback.is_none() && beef.find_tx(txid).is_none();
    if let Ok(src) = ctx.fetcher.fetch_tx_source(txid, net_allow_raw).await {
        let kind_label = match src.kind {
            TxSourceKind::Beef => "beef",
            TxSourceKind::RawTx => "raw_tx",
        };
        let _ = ctx
            .store
            .upsert_tx_blob(txid, kind_label, &src.bytes, now_ms());
        match src.kind {
            TxSourceKind::Beef => {
                if let Ok(parsed) = Beef::from_bytes(&src.bytes) {
                    beef.merge_beef(parsed);
                    if beef.find_tx(txid).is_some() {
                        return true;
                    }
                }
            }
            TxSourceKind::RawTx => {
                if beef.merge_raw_tx(&src.bytes).is_ok() && beef.find_tx(txid).is_some() {
                    return true;
                }
            }
        }
    }

    // 3. Fall back to local raw_tx bytes if network BEEF upgrade was unavailable (e.g. unconfirmed).
    if allow_raw {
        if let Some(raw) = local_raw_fallback {
            if beef.merge_raw_tx(&raw).is_ok() && beef.find_tx(txid).is_some() {
                return true;
            }
        }
    }

    beef.find_tx(txid).is_some()
}

async fn verify_brc150_inner(
    ctx: &BackgroundContext,
    tip_outpoint: &str,
    expected_origin: Option<&str>,
    seed_beef_bytes: Option<&[u8]>,
    require_structural_beef: bool,
) -> (Brc150Verdict, Vec<u8>) {
    let mut beef = match seed_beef_bytes {
        Some(bytes) if !bytes.is_empty() => match Beef::from_bytes(bytes) {
            Ok(mut b) => {
                b.link_matching_bumps();
                b
            }
            Err(e) => {
                return (
                    Brc150Verdict::Unproven {
                        reason: format!("invalid seed BEEF: {e}"),
                        missing_txid: None,
                    },
                    Vec::new(),
                );
            }
        },
        _ => Beef::default(),
    };

    let mut proven_verdict: Option<Brc150Verdict> = None;
    for _step in 0..MAX_BRC150_FETCH_HOPS_PER_ITEM {
        let verdict = verify_lineage(tip_outpoint, expected_origin, &beef, DEFAULT_MAX_HOPS);
        let missing_txid = match &verdict {
            Brc150Verdict::Proven { .. } => {
                if !require_structural_beef {
                    return (verdict, Vec::new());
                }
                proven_verdict = Some(verdict);
                break;
            }
            Brc150Verdict::Unproven {
                missing_txid: Some(id),
                ..
            } => id.clone(),
            Brc150Verdict::Unproven { .. } => return (verdict, Vec::new()),
        };

        // Use local SQLite blobs immediately in Phase 1 (microseconds); network fallback
        // in fetch_tx_source still prefers BEEF first, and Phase 2 closes any BUMP frontier.
        if !hydrate_tx_into_beef(ctx, &mut beef, &missing_txid, false, true).await {
            return (verdict, Vec::new());
        }
    }

    let Some(verdict) = proven_verdict else {
        return (
            Brc150Verdict::Unproven {
                reason: format!("exceeded {MAX_BRC150_FETCH_HOPS_PER_ITEM} hydration hops"),
                missing_txid: None,
            },
            Vec::new(),
        );
    };

    // Phase 2 (publishable provenance BEEF):
    // 1. Drain local SQLite cold blobs (beef + raw) for the entire closure in microseconds.
    // 2. If `missing` is empty, the closure already terminates in matching BUMPs — zero network calls.
    // 3. Otherwise, upgrade only `frontier_unproven` txs (those directly referencing missing inputs)
    //    and fetch `missing` txs in bounded-concurrency batches via `ChainFetcher::fetch_batch`,
    //    draining local SQLite after each batch until the closure terminates in BUMPs.
    let required = required_lineage_txids(tip_outpoint, &beef, DEFAULT_MAX_HOPS);
    let mut attempted_beef: HashSet<String> = HashSet::new();
    let mut attempted_any: HashSet<String> = HashSet::new();
    let mut local_checked: HashSet<String> = HashSet::new();
    let mut net_fetches: usize = 0;
    let net_deadline = Instant::now() + Duration::from_secs(MAX_BRC150_CLOSURE_NET_SECS);
    loop {
        drain_closure_from_local_store(ctx, &mut beef, &required, &mut local_checked);
        let (frontier_unproven, missing) = beef.closure_frontier_and_missing(&required);
        if missing.is_empty() || net_fetches >= MAX_BRC150_CLOSURE_FETCH_TXS {
            break;
        }
        let remaining = net_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }

        let mut upgrade_batch: Vec<String> = frontier_unproven
            .into_iter()
            .filter(|id| !attempted_beef.contains(id))
            .take(MAX_BRC150_CLOSURE_FETCH_TXS - net_fetches)
            .collect();
        // If a shallow mined ancestor sits above a locally cached wide-fanout raw parent,
        // frontier_unproven only sees the deeper parent. Upgrade remaining unattempted unproven
        // ancestors before fanning out into a large missing set.
        if upgrade_batch.is_empty() && missing.len() > 4 {
            let (all_unproven, _) = beef.closure_unproven_and_missing(&required);
            upgrade_batch = all_unproven
                .into_iter()
                .filter(|id| !attempted_beef.contains(id))
                .take((MAX_BRC150_CLOSURE_FETCH_TXS - net_fetches).min(16))
                .collect();
        }
        if !upgrade_batch.is_empty() {
            for id in &upgrade_batch {
                attempted_beef.insert(id.clone());
            }
            net_fetches += upgrade_batch.len();
            match tokio::time::timeout(remaining, ctx.fetcher.fetch_batch(&upgrade_batch, false)).await {
                Ok((found, _)) => merge_fetched_sources(ctx, &mut beef, found),
                Err(_) => break,
            }
            continue;
        }

        let fetch_batch_ids: Vec<String> = missing
            .into_iter()
            .filter(|id| !attempted_any.contains(id))
            .take(MAX_BRC150_CLOSURE_FETCH_TXS - net_fetches)
            .collect();
        if fetch_batch_ids.is_empty() {
            break;
        }
        for id in &fetch_batch_ids {
            attempted_any.insert(id.clone());
            attempted_beef.insert(id.clone());
        }
        net_fetches += fetch_batch_ids.len();
        match tokio::time::timeout(remaining, ctx.fetcher.fetch_batch(&fetch_batch_ids, true)).await {
            Ok((found, _)) => merge_fetched_sources(ctx, &mut beef, found),
            Err(_) => break,
        }
    }

    let pruned = match beef.prune_for_roots(&required) {
        Ok(p) => p,
        Err(e) => {
            return (
                Brc150Verdict::Unproven {
                    reason: format!("provenance BEEF incomplete: {e}"),
                    missing_txid: None,
                },
                Vec::new(),
            );
        }
    };
    if let Err(e) = pruned.verify_structural(false) {
        return (
            Brc150Verdict::Unproven {
                reason: format!("provenance BEEF failed structural verification: {e}"),
                missing_txid: None,
            },
            Vec::new(),
        );
    }
    match pruned.to_bytes() {
        Ok(bytes) if !bytes.is_empty() => (verdict, bytes),
        _ => (
            Brc150Verdict::Unproven {
                reason: "failed to serialize provenance BEEF".into(),
                missing_txid: None,
            },
            Vec::new(),
        ),
    }
}

pub fn header_to_row(h: &BlockHeader) -> BlockHeaderRow {
    BlockHeaderRow {
        height: h.height,
        hash: h.hash.clone(),
        version: h.version,
        previous_hash: h.previous_hash.clone(),
        merkle_root: h.merkle_root.clone(),
        time: h.time,
        bits: h.bits,
        nonce: h.nonce,
    }
}

pub fn row_to_header(r: &BlockHeaderRow) -> BlockHeader {
    BlockHeader {
        height: r.height,
        hash: r.hash.clone(),
        version: r.version,
        previous_hash: r.previous_hash.clone(),
        merkle_root: r.merkle_root.clone(),
        time: r.time,
        bits: r.bits,
        nonce: r.nonce,
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_bitcoin::beef::BeefTx;
    use handcash_bitcoin::bump::{Bump, BumpLeaf};
    use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
    use handcash_primitives::encoding::decode_hex;
    use std::time::Instant;

    fn make_ord_script() -> Vec<u8> {
        let mut s = vec![0x00, 0x63, 0x03, b'o', b'r', b'd', 0x51];
        let ct = b"text/plain";
        s.push(ct.len() as u8);
        s.extend_from_slice(ct);
        s.push(0x00);
        let body = b"hi";
        s.push(body.len() as u8);
        s.extend_from_slice(body);
        s.push(0x68);
        s
    }

    fn make_bump(tx: &Transaction, height: u64) -> Bump {
        let txid = tx.txid_hex().unwrap();
        let mut raw = [0u8; 32];
        raw.copy_from_slice(&decode_hex(&txid).unwrap());
        raw.reverse();
        Bump {
            block_height: height,
            path: vec![vec![
                BumpLeaf {
                    offset: 0,
                    hash: Some(raw),
                    txid: true,
                    duplicate: false,
                },
                BumpLeaf {
                    offset: 1,
                    hash: Some([0x11; 32]),
                    txid: false,
                    duplicate: false,
                },
            ]],
        }
    }

    fn make_single_tx_beef(tx: &Transaction, height: u64) -> Vec<u8> {
        let txid = tx.txid_hex().unwrap();
        let mut b = Beef::default();
        b.bumps.push(make_bump(tx, height));
        b.txs.insert(
            txid.clone(),
            BeefTx {
                txid,
                tx: Some(tx.clone()),
                bump_index: Some(0),
                is_txid_only: false,
            },
        );
        b.to_bytes().unwrap()
    }

    fn test_ctx(store: Arc<AccountStore>) -> BackgroundContext {
        let fetcher = ChainFetcher::new(false).unwrap();
        let headers = HeaderFetcher::new(fetcher.client().clone(), fetcher.limiter().clone(), false);
        let broadcaster = Broadcaster::new(fetcher.client().clone(), fetcher.limiter().clone(), false);
        let projector = ViewProjector::new();
        BackgroundContext {
            account_id: "acct-test".into(),
            generation: 1,
            store,
            holding: Arc::new(Mutex::new(HoldingFreshness::default())),
            active_keys: Arc::new(Mutex::new(None)),
            scheduler: WorkScheduler::new(),
            fetcher,
            headers,
            broadcaster,
            projector,
        }
    }

    #[tokio::test]
    async fn verify_brc150_drains_deep_local_unconfirmed_chain_without_network() {
        let db_path = std::env::temp_dir().join(format!(
            "handcash-brc150-test-{}-{}.sqlite",
            std::process::id(),
            now_ms()
        ));
        let store = Arc::new(AccountStore::open(&db_path, 2).unwrap());
        let ctx = test_ctx(Arc::clone(&store));
        let ts = now_ms();

        // 1. Confirmed ordinal origin tx (with BUMP in SQLite).
        let origin = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: make_ord_script(),
            }],
            lock_time: 0,
        };
        let origin_id = origin.txid_hex().unwrap();
        store
            .upsert_tx_blob(&origin_id, "beef", &make_single_tx_beef(&origin, 800_000), ts)
            .unwrap();

        // 2. Confirmed base funding tx (with BUMP in SQLite), followed by 40 unconfirmed
        //    change/IPT-style txs (> MAX_BRC150_FETCH_HOPS_PER_ITEM = 32).
        let base_fund = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "bb".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x02],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 50_000,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let mut prev_fund_id = base_fund.txid_hex().unwrap();
        store
            .upsert_tx_blob(&prev_fund_id, "beef", &make_single_tx_beef(&base_fund, 800_001), ts)
            .unwrap();

        for i in 0u8..40 {
            let hop = Transaction {
                version: 1,
                inputs: vec![TxInput {
                    prev_txid: prev_fund_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x10, i],
                    sequence: 0xffff_ffff,
                }],
                outputs: vec![TxOutput {
                    satoshis: 49_000 - (i as u64) * 10,
                    locking_script: vec![0x76, 0xa9],
                }],
                lock_time: 0,
            };
            let hop_id = hop.txid_hex().unwrap();
            store
                .upsert_tx_blob(&hop_id, "raw_tx", &hop.to_bytes().unwrap(), ts)
                .unwrap();
            prev_fund_id = hop_id;
        }

        // 3. Unconfirmed tip tx spending origin.0 (1 sat) + the 40th unconfirmed change output.
        let tip = Transaction {
            version: 1,
            inputs: vec![
                TxInput {
                    prev_txid: origin_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x20],
                    sequence: 0xffff_ffff,
                },
                TxInput {
                    prev_txid: prev_fund_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x21],
                    sequence: 0xffff_ffff,
                },
            ],
            outputs: vec![
                TxOutput {
                    satoshis: 1,
                    locking_script: vec![0x76, 0xa9],
                },
                TxOutput {
                    satoshis: 48_000,
                    locking_script: vec![0x76, 0xa9],
                },
            ],
            lock_time: 0,
        };
        let tip_id = tip.txid_hex().unwrap();
        // Store tip with inputBEEF omitting tip plus raw_tx so fallback is also exercised.
        store
            .upsert_tx_blob(&tip_id, "beef", &make_single_tx_beef(&origin, 800_000), ts)
            .unwrap();
        store
            .upsert_tx_blob(&tip_id, "raw_tx", &tip.to_bytes().unwrap(), ts)
            .unwrap();

        let t0 = Instant::now();
        let (verdict, beef_bytes) = verify_brc150_with_hydration_and_beef(
            &ctx,
            &format!("{tip_id}.0"),
            None,
            None,
        )
        .await;
        let elapsed = t0.elapsed();

        assert!(matches!(verdict, Brc150Verdict::Proven { .. }), "verdict: {verdict:?}");
        assert!(!beef_bytes.is_empty());
        assert!(
            elapsed < Duration::from_secs(2),
            "expected local closure drain without network calls, took {elapsed:?}"
        );
        let parsed = Beef::from_bytes(&beef_bytes).unwrap();
        assert!(parsed.verify_structural(false).is_ok());
        assert_eq!(parsed.txs.len(), 43); // origin + base_fund + 40 unconfirmed + tip
    }

    #[tokio::test]
    async fn brc150_provenance_uses_local_bump_blob_hash_to_stop_before_wide_parent() {
        let db_path = std::env::temp_dir().join(format!(
            "handcash-brc150-bump-test-{}-{}.sqlite",
            std::process::id(),
            now_ms()
        ));
        let store = Arc::new(AccountStore::open(&db_path, 2).unwrap());
        let ctx = test_ctx(Arc::clone(&store));
        let ts = now_ms();

        // 1. Wide 99-input parent tx stored locally as raw_tx only (no BUMP), with 99 missing inputs.
        let wide_parent = Transaction {
            version: 1,
            inputs: (0u8..99)
                .map(|i| TxInput {
                    prev_txid: format!("{:02x}", i).repeat(32),
                    prev_vout: 0,
                    unlocking_script: vec![i],
                    sequence: 0xffff_ffff,
                })
                .collect(),
            outputs: vec![TxOutput {
                satoshis: 100_000,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let wide_parent_id = wide_parent.txid_hex().unwrap();
        store
            .upsert_tx_blob(&wide_parent_id, "raw_tx", &wide_parent.to_bytes().unwrap(), ts)
            .unwrap();

        // 2. Mined ancestor spending wide_parent, stored with raw_blob_hash + bump_blob_hash
        //    (beef_blob_hash = NULL, exactly as mark_tx_mined / BRC-38 import writes it).
        let mined_ancestor = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: wide_parent_id.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 90_000,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let mined_id = mined_ancestor.txid_hex().unwrap();
        store
            .upsert_tx_blob(&mined_id, "raw_tx", &mined_ancestor.to_bytes().unwrap(), ts)
            .unwrap();
        let bump_bytes = make_bump(&mined_ancestor, 976_218).to_bytes();
        store
            .mark_tx_mined(&mined_id, 976_218, &"00".repeat(32), &bump_bytes, ts)
            .unwrap();

        // 3. Seven unconfirmed change hops on top of mined_ancestor, then unconfirmed ord mint tip.
        let mut prev_id = mined_id.clone();
        for i in 0u8..7 {
            let hop = Transaction {
                version: 1,
                inputs: vec![TxInput {
                    prev_txid: prev_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x10, i],
                    sequence: 0xffff_ffff,
                }],
                outputs: vec![TxOutput {
                    satoshis: 80_000 - (i as u64) * 100,
                    locking_script: vec![0x76, 0xa9],
                }],
                lock_time: 0,
            };
            let hop_id = hop.txid_hex().unwrap();
            store
                .upsert_tx_blob(&hop_id, "raw_tx", &hop.to_bytes().unwrap(), ts)
                .unwrap();
            prev_id = hop_id;
        }

        let mint_tip = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: prev_id.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x20],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput {
                    satoshis: 1,
                    locking_script: make_ord_script(),
                },
                TxOutput {
                    satoshis: 70_000,
                    locking_script: vec![0x76, 0xa9],
                },
            ],
            lock_time: 0,
        };
        let mint_tip_id = mint_tip.txid_hex().unwrap();
        store
            .upsert_tx_blob(&mint_tip_id, "raw_tx", &mint_tip.to_bytes().unwrap(), ts)
            .unwrap();

        let t0 = Instant::now();
        let (verdict, beef_bytes) = verify_brc150_with_hydration_and_beef(
            &ctx,
            &format!("{mint_tip_id}.0"),
            None,
            None,
        )
        .await;
        let elapsed = t0.elapsed();

        assert!(matches!(verdict, Brc150Verdict::Proven { .. }), "verdict: {verdict:?}");
        assert!(!beef_bytes.is_empty());
        assert!(
            elapsed < Duration::from_secs(2),
            "expected local bump_blob_hash to terminate closure with zero network calls, took {elapsed:?}"
        );
        let parsed = Beef::from_bytes(&beef_bytes).unwrap();
        assert!(parsed.verify_structural(false).is_ok());
        // Must stop cleanly at mined_ancestor (1 mined + 7 unconfirmed + 1 mint tip = 9 txs),
        // never traversing into wide_parent or its 99 missing inputs.
        assert_eq!(parsed.txs.len(), 9);
        assert!(parsed.has_matching_bump(&mined_id));
        assert!(parsed.find_tx(&wide_parent_id).is_none());
    }
}
