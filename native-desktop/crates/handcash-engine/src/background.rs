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

use crate::layers::HoldingFreshness;
use crate::projector::{DirtySlices, ViewProjector};
use crate::scheduler::WorkScheduler;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::brc150::{
    missing_txids_for_current_hop, parse_outpoint, required_lineage_txids, verify_lineage,
    Brc150Verdict, DEFAULT_MAX_HOPS,
};
use handcash_bitcoin::bump::Bump;
use handcash_bitcoin::header::{
    checkpoints_for_network, current_unix_secs, verify_checkpoint_consistency, BlockHeader,
    HeaderChain, Network, BSV_MAX_REORG, BSV_POW_LIMIT_BE,
};
use handcash_net::{
    ArcadeTxQueryStatus, BroadcastVerdict, Broadcaster, ChainFetcher, HeaderFetcher,
    ProvenanceBatchStatus, TxSourceKind,
};
use handcash_primitives::keys::{KeyDeriver, UnexposedBillRoot};
use handcash_storage::{AccountStore, BlockHeaderRow};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

const PROOF_POLL_SECS: u64 = 20;
const LANDING_POLL_SECS: u64 = 3;
const LANDING_FRESH_WINDOW_MS: i64 = 2 * 60_000;
const LANDING_STALE_INTERVAL_MS: i64 = 20_000;
const BRC150_IDLE_SECS: u64 = 30;
const BRC150_BACKLOG_SECS: u64 = 4;
const BRC150_ACTIVE_BACKLOG_MS: u64 = 1500;
const BRC150_DIRTY_EMIT_SECS: u64 = 2;
const BRC150_WAVE_YIELD_MS: u64 = 25;
const BRC150_BATCH_SIZE: usize = 50;
const INBOX_SWEEP_IDLE_SECS: u64 = 25;
const DELTA_SEAL_SECS: u64 = 45;
const MAX_LOCAL_CLOSURE_TXS: usize = 1024;
const MAX_BRC150_PHASE1_NET_FETCHES: usize = 256;
const MAX_BRC150_HOP_PREFETCH_BATCH: usize = 24;
const MAX_BRC150_WAVE_FRONTIER_TXS: usize = 60;
const MAX_BRC150_PASS_WAVES: usize = 128;
const MAX_BRC150_CLOSURE_FETCH_TXS: usize = 256;
const MAX_BRC150_CLOSURE_NET_SECS: u64 = 25;
/// Cap on BEEF blob size loaded by background sync/verification loops so a single
/// oversized ancestor bundle cannot spike RSS or stall Tokio workers every tick.
const MAX_BG_BEEF_BYTES: usize = 16 * 1024 * 1024;
/// Byte ceiling for the shared in-memory BEEF workspace during BRC-150 waves.
const MAX_SHARED_BEEF_BYTES: usize = 32 * 1024 * 1024;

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

    let brc150_ctx = ctx.clone();
    let mut brc150_cancel_rx = cancel_rx.clone();
    let brc150_items_proven = Arc::clone(&items_proven);
    handle.spawn(async move {
        // Run BRC-150 provenance verification on its own task so long Lane 2 sync passes
        // (address scans, pending ingestions, proof polling) can never starve Collectables scanning.
        let mut brc150_tick = tokio::time::interval(Duration::from_secs(BRC150_BACKLOG_SECS));
        brc150_tick.reset();
        loop {
            tokio::select! {
                _ = brc150_cancel_rx.changed() => {
                    if *brc150_cancel_rx.borrow() {
                        break;
                    }
                }
                _ = brc150_tick.tick() => {
                    if *brc150_cancel_rx.borrow() || brc150_ctx.scheduler.is_spend_active() {
                        continue;
                    }
                    let (proven, checked, had_unattempted, yielded) =
                        run_brc150_pass_detailed(&brc150_ctx, BRC150_BATCH_SIZE).await;
                    if proven > 0 {
                        brc150_items_proven.fetch_add(proven, Ordering::AcqRel);
                    }
                    let next_wait = if yielded {
                        Duration::from_secs(BRC150_BACKLOG_SECS)
                    } else if checked >= BRC150_BATCH_SIZE
                        && !brc150_ctx.scheduler.is_spend_active()
                    {
                        if proven > 0 {
                            Duration::from_millis(BRC150_ACTIVE_BACKLOG_MS)
                        } else if had_unattempted {
                            Duration::from_secs(1)
                        } else {
                            Duration::from_secs(BRC150_IDLE_SECS)
                        }
                    } else if proven > 0 && !brc150_ctx.scheduler.is_spend_active() {
                        Duration::from_millis(BRC150_ACTIVE_BACKLOG_MS)
                    } else {
                        Duration::from_secs(BRC150_IDLE_SECS)
                    };
                    brc150_tick = tokio::time::interval(next_wait);
                    brc150_tick.reset();
                }
            }
        }
    });

    let landing_ctx = ctx.clone();
    let mut landing_cancel_rx = cancel_rx.clone();
    let landing_broadcasts_accepted = Arc::clone(&broadcasts_accepted);
    handle.spawn(async move {
        // Run Arcade landing status checks on a dedicated 3 s task so fresh sends
        // transition to `seen` promptly even while Lane 2 runs slower header/address/proof work.
        let mut landing_tick = tokio::time::interval(Duration::from_secs(LANDING_POLL_SECS));
        landing_tick.reset();
        loop {
            tokio::select! {
                _ = landing_cancel_rx.changed() => {
                    if *landing_cancel_rx.borrow() {
                        break;
                    }
                }
                _ = landing_tick.tick() => {
                    if *landing_cancel_rx.borrow() || landing_ctx.scheduler.is_spend_active() {
                        continue;
                    }
                    let summary = run_landing_status_pass(&landing_ctx).await;
                    if summary.broadcasts_accepted > 0 {
                        landing_broadcasts_accepted
                            .fetch_add(summary.broadcasts_accepted, Ordering::AcqRel);
                    }
                }
            }
        }
    });

    handle.spawn(async move {
        let mut proof_tick = tokio::time::interval(Duration::from_secs(PROOF_POLL_SECS));
        let mut sweep_tick = tokio::time::interval(Duration::from_secs(INBOX_SWEEP_IDLE_SECS));
        let mut seal_tick = tokio::time::interval(Duration::from_secs(DELTA_SEAL_SECS));

        // Skip immediate burst on boot so unlock/paint gets full priority.
        proof_tick.reset();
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
                _ = sweep_tick.tick() => {
                    // Automatic background consolidation/inbox sweep is disabled.
                    // Hook an approval-based consolidation flow here (e.g. emit a pending
                    // suggestion to the UI instead of signing/broadcasting automatically).
                    let _ = (&ctx, &running);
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
    pub broadcasts_rejected: u64,
    pub txs_seen: u64,
    pub txs_orphaned: u64,
    pub proofs_settled: u64,
    pub address_utxos_ingested: usize,
    pub address_sats_ingested: u64,
}

/// Compare a newly verified best-chain header at `verified_header.height` against locally mined
/// transactions recorded at that height. Refuses to orphan unless `verified_header` passes PoW
/// and is already committed as the best-chain header in `store` (`HC-S13-01`).
pub fn detect_reorg_orphans_for_header(
    store: &AccountStore,
    verified_header: &BlockHeader,
    now_ms: i64,
) -> usize {
    if !verified_header.self_proving() {
        return 0;
    }
    let Ok(Some(stored)) = store.get_header(verified_header.height) else {
        return 0;
    };
    if !stored.hash.eq_ignore_ascii_case(&verified_header.hash) {
        return 0;
    }
    let Ok(mined) = store.list_mined_txs_from_height(verified_header.height) else {
        return 0;
    };
    let mut orphaned = 0usize;
    for (txid, height, stored_mr) in mined {
        if height != verified_header.height || stored_mr.trim().is_empty() {
            continue;
        }
        if !stored_mr.eq_ignore_ascii_case(&verified_header.merkle_root)
            && store
                .mark_tx_orphaned(&txid, "Block replaced by a heavier chain", now_ms)
                .unwrap_or(false)
        {
            orphaned += 1;
        }
    }
    orphaned
}

/// Verify a candidate reorg branch forking from an already-stored anchor at `fork_height`
/// using cumulative PoW (`HeaderChain::submit_branch`), atomically replace stored headers
/// above `fork_height`, and orphan any mined transactions whose block was replaced (`HC-S13-01`).
///
/// Rejects unanchored branches, forged low-difficulty headers, branches below checkpoints,
/// reorgs deeper than `BSV_MAX_REORG`, and equal-or-lesser chainwork branches.
pub fn apply_verified_reorg_branch(
    store: &AccountStore,
    network: Network,
    fork_height: u64,
    candidate_branch: &[BlockHeader],
    now_ms: i64,
) -> Result<usize, String> {
    apply_verified_reorg_branch_with_limit(
        store,
        network,
        fork_height,
        candidate_branch,
        BSV_POW_LIMIT_BE,
        current_unix_secs(),
        now_ms,
    )
}

pub(crate) fn apply_verified_reorg_branch_with_limit(
    store: &AccountStore,
    network: Network,
    fork_height: u64,
    candidate_branch: &[BlockHeader],
    pow_limit_be: [u8; 32],
    now_secs: Option<u64>,
    now_ms: i64,
) -> Result<usize, String> {
    if candidate_branch.is_empty() {
        return Err("empty candidate reorg branch".into());
    }
    if pow_limit_be == BSV_POW_LIMIT_BE {
        for cp in checkpoints_for_network(network) {
            if fork_height < cp.height
                && store
                    .latest_header_height()
                    .ok()
                    .flatten()
                    .is_some_and(|tip| tip >= cp.height)
            {
                return Err(format!(
                    "refusing reorg below hardcoded checkpoint at height {}",
                    cp.height
                ));
            }
        }
    }
    let anchor_row = store
        .get_header(fork_height)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("unanchored reorg: missing stored header at height {fork_height}"))?;
    let anchor_hdr = row_to_header(&anchor_row);
    let mut chain = HeaderChain::with_checkpoint_and_network(anchor_hdr, network, pow_limit_be)
        .map_err(|e| e.to_string())?;

    let current_tip = store
        .latest_header_height()
        .map_err(|e| e.to_string())?
        .unwrap_or(fork_height);
    if current_tip.saturating_sub(fork_height) > BSV_MAX_REORG {
        return Err(format!(
            "reorg depth {} exceeds maximum {}",
            current_tip.saturating_sub(fork_height),
            BSV_MAX_REORG
        ));
    }
    if current_tip > fork_height {
        let existing = store
            .list_headers_range(fork_height + 1, current_tip)
            .map_err(|e| e.to_string())?;
        for row in existing {
            let h = row_to_header(&row);
            // Replay contiguous stored best-chain headers to compute incumbent cumulative chainwork.
            if h.height == chain.tip().height + 1 {
                chain
                    .append_header(h, None)
                    .map_err(|e| format!("stored chain invalid at height {}: {e}", row.height))?;
            } else {
                return Err(format!(
                    "non-contiguous stored headers between {fork_height} and {current_tip}; refusing reorg"
                ));
            }
        }
    }

    chain
        .submit_branch(candidate_branch, now_secs)
        .map_err(|e| e.to_string())?;

    let rows: Vec<BlockHeaderRow> = candidate_branch.iter().map(header_to_row).collect();
    store
        .replace_headers_for_reorg(fork_height, &rows, now_ms)
        .map_err(|e| e.to_string())?;

    let mut orphaned = 0usize;
    for hdr in candidate_branch {
        // Re-check stored header via mark_tx_orphaned for each replaced height.
        if let Ok(mined) = store.list_mined_txs_from_height(hdr.height) {
            for (txid, height, stored_mr) in mined {
                if height != hdr.height || stored_mr.trim().is_empty() {
                    continue;
                }
                if !stored_mr.eq_ignore_ascii_case(&hdr.merkle_root)
                    && store
                        .mark_tx_orphaned(&txid, "Block replaced by a heavier chain", now_ms)
                        .unwrap_or(false)
                {
                    orphaned += 1;
                }
            }
        }
    }
    Ok(orphaned)
}

/// Persist a cross-source verified tip header into `ctx.store`, triggering an anchored
/// cumulative-chainwork reorg check only if it conflicts with already-stored headers.
pub(crate) async fn sync_tip_header_with_reorg_check(
    ctx: &BackgroundContext,
    tip: &BlockHeader,
    now_ms: i64,
) -> u64 {
    if !tip.self_proving() {
        return 0;
    }
    let row = header_to_row(tip);
    match ctx.store.put_verified_header(&row, now_ms) {
        Ok(()) => detect_reorg_orphans_for_header(&ctx.store, tip, now_ms) as u64,
        Err(handcash_storage::StorageError::Conflict(_))
        | Err(handcash_storage::StorageError::InvalidInput(_)) => {
            // Potential fork/reorg: walk back up to 12 blocks via cross-source verified headers
            // to find a stored common ancestor, then verify cumulative chainwork.
            let mut rev_branch = vec![tip.clone()];
            let mut cur = tip.clone();
            let max_walk = BSV_MAX_REORG;
            for _ in 0..max_walk {
                let Some(parent_h) = cur.height.checked_sub(1) else {
                    return 0;
                };
                if let Ok(Some(stored_parent)) = ctx.store.get_header(parent_h) {
                    if stored_parent.hash.eq_ignore_ascii_case(&cur.previous_hash) {
                        rev_branch.reverse();
                        return apply_verified_reorg_branch(
                            &ctx.store,
                            ctx.headers.network(),
                            parent_h,
                            &rev_branch,
                            now_ms,
                        )
                        .unwrap_or(0) as u64;
                    }
                }
                let Some(parent_hdr) = ctx.headers.fetch_header_at_height(parent_h).await else {
                    return 0;
                };
                if !cur.previous_hash.eq_ignore_ascii_case(&parent_hdr.hash) {
                    return 0;
                }
                rev_branch.push(parent_hdr.clone());
                cur = parent_hdr;
            }
            0
        }
        Err(_) => 0,
    }
}

pub use crate::ingestion::AddressIngestSummary;

/// Inspect unproven ancestors embedded in `beef_bytes` and return the first one
/// that is already marked permanently rejected (`TX_INVALID`, `invalidated`, etc.)
/// in local SQLite. Transient rejections (`node is syncing`) are ignored.
pub(crate) fn find_permanently_rejected_ancestor(
    store: &AccountStore,
    beef_bytes: &[u8],
) -> Option<(String, String)> {
    let ancestors = handcash_net::unproven_ancestor_txids(beef_bytes);
    if ancestors.is_empty() {
        return None;
    }
    let statuses = store.list_tx_statuses_and_reasons(&ancestors).ok()?;
    for anc in ancestors {
        if let Some((status, reason)) = statuses.get(&anc) {
            if handcash_net::is_permanent_rejection_reason(status, reason.as_deref()) {
                let msg = reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("ancestor permanently rejected by network")
                    .to_string();
                return Some((anc, msg));
            }
        }
    }
    None
}

/// Inspect a transaction's stored payload (BEEF or raw tx) and check whether any of its
/// inputs is already spent by a different confirmed (`mined`) transaction in local SQLite.
/// Returns `Some((input_outpoint, mined_competing_txid))`.
pub(crate) fn find_local_mined_double_spend(
    store: &AccountStore,
    txid: &str,
) -> Option<(String, String)> {
    // Only the subject transaction's inputs are needed — prefer the compact raw tx
    // over `beef_blob_hash` so a large ancestor BEEF is never parsed just for inputs.
    if let Ok(Some(raw)) = store.get_tx_raw_bytes(txid) {
        return find_local_mined_double_spend_from_bytes(store, txid, "raw", &raw);
    }
    let (kind, bytes) = store
        .get_tx_source_bytes_capped(txid, MAX_BG_BEEF_BYTES)
        .ok()??;
    find_local_mined_double_spend_from_bytes(store, txid, &kind, &bytes)
}

fn find_local_mined_double_spend_from_bytes(
    store: &AccountStore,
    txid: &str,
    kind: &str,
    bytes: &[u8],
) -> Option<(String, String)> {
    let needle = txid.trim().to_ascii_lowercase();
    let tx = if kind == "beef" {
        let mut beef = handcash_bitcoin::beef::Beef::from_bytes(bytes).ok()?;
        beef.link_matching_bumps();
        beef.find_tx(&needle)?.clone()
    } else {
        handcash_bitcoin::tx::Transaction::from_bytes(bytes).ok()?
    };
    let outpoints: Vec<String> = tx
        .inputs
        .iter()
        .map(|inp| format!("{}.{}", inp.prev_txid.to_ascii_lowercase(), inp.prev_vout))
        .collect();
    store.find_mined_input_conflict(&needle, &outpoints).ok()?
}

/// Check unproven ancestors inside `beef_bytes` for confirmed double-spends — first
/// locally against mined transactions in SQLite, and optionally on-chain via
/// `ChainFetcher::fetch_outpoint_spent` when a transaction is stuck in `PENDING_RETRY` /
/// `TX_MISSING_PARENT`.
///
/// Marks every confirmed double-spent ancestor `invalidated` first (quarantining all of
/// its outputs so nothing else spends them), then marks `subject_txid` `invalidated` with
/// the exact set of dead-parent direct input outpoints so non-conflicting unspent inputs
/// are automatically restored to `spendable` by `mark_tx_rejected_with_conflicts`.
///
/// Returns `Some(reason)` if `subject_txid` was voided as double-spent.
async fn detect_and_void_double_spent_ancestors(
    ctx: &BackgroundContext,
    subject_txid: &str,
    beef_bytes: &[u8],
    check_onchain: bool,
    now_ms: i64,
) -> Option<String> {
    let subject_low = subject_txid.trim().to_ascii_lowercase();
    let ancestors = handcash_net::unproven_ancestor_txids(beef_bytes);
    if ancestors.is_empty() {
        return None;
    }
    let mut beef = handcash_bitcoin::beef::Beef::from_bytes(beef_bytes).ok()?;
    beef.link_matching_bumps();
    let anc_set: std::collections::HashSet<String> = ancestors.iter().cloned().collect();
    let statuses = ctx.store.list_tx_statuses_and_reasons(&ancestors).ok().unwrap_or_default();

    const MAX_ONCHAIN_SPENT_PROBES: usize = 20;
    let mut probe_budget = if check_onchain { MAX_ONCHAIN_SPENT_PROBES } else { 0 };
    // anc_txid -> competing txid (if known)
    let mut dead_ancestors: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    let mut first_competing: Option<String> = None;

    for anc_txid in &ancestors {
        if beef.has_matching_bump(anc_txid) {
            continue;
        }
        if let Some((st, _reason)) = statuses.get(anc_txid) {
            if st.eq_ignore_ascii_case("invalidated") {
                dead_ancestors.entry(anc_txid.clone()).or_insert(None);
                continue;
            }
        }
        let Some(anc_tx) = beef.find_tx(anc_txid).cloned() else {
            continue;
        };
        let anc_outpoints: Vec<String> = anc_tx
            .inputs
            .iter()
            .map(|inp| format!("{}.{}", inp.prev_txid.to_ascii_lowercase(), inp.prev_vout))
            .collect();

        let mut conflict_ops: Vec<String> = Vec::new();
        let mut competing: Option<String> = None;

        // 1. Propagate any ancestor already known dead in this walk.
        for inp in &anc_tx.inputs {
            let prev = inp.prev_txid.to_ascii_lowercase();
            if let Some(comp) = dead_ancestors.get(&prev) {
                conflict_ops.push(format!("{prev}.{}", inp.prev_vout));
                if competing.is_none() {
                    competing = comp.clone();
                }
            }
        }

        // 2. Check local SQLite for confirmed mined input conflict (zero network).
        if conflict_ops.is_empty() {
            if let Ok(Some((op, miner_txid))) =
                ctx.store.find_mined_input_conflict(anc_txid, &anc_outpoints)
            {
                conflict_ops.push(op);
                competing = Some(miner_txid);
            }
        }

        // 3. On-chain confirmed spent check for stuck missing-parent ancestors.
        if conflict_ops.is_empty() && probe_budget > 0 {
            for inp in &anc_tx.inputs {
                if probe_budget == 0 {
                    break;
                }
                let prev = inp.prev_txid.to_ascii_lowercase();
                if anc_set.contains(&prev) {
                    continue;
                }
                probe_budget -= 1;
                if let Ok(Some(info)) = ctx.fetcher.fetch_outpoint_spent(&prev, inp.prev_vout).await {
                    if info.confirmed && !info.txid.eq_ignore_ascii_case(anc_txid) {
                        conflict_ops.push(format!("{prev}.{}", inp.prev_vout));
                        if competing.is_none() {
                            competing = Some(info.txid);
                        }
                    }
                }
            }
        }

        if !conflict_ops.is_empty() {
            let comp_short = competing
                .as_deref()
                .map(|c| &c[..c.len().min(12)])
                .unwrap_or("confirmed tx");
            let first_op = &conflict_ops[0];
            let reason = format!(
                "DOUBLE_SPEND_ATTEMPTED: input {first_op} already spent by mined tx {comp_short}"
            );
            let _ = ctx.store.mark_tx_rejected_with_conflicts(
                anc_txid,
                "invalidated",
                &reason,
                competing.as_deref(),
                &conflict_ops,
                now_ms,
            );
            if first_competing.is_none() {
                first_competing = competing.clone();
            }
            dead_ancestors.insert(anc_txid.clone(), competing);
        }
    }

    if dead_ancestors.is_empty() {
        return None;
    }

    let Some(subject_tx) = beef.find_tx(&subject_low).cloned() else {
        return None;
    };
    let mut dead_direct_ops: Vec<String> = Vec::new();
    let mut live_direct_ops: Vec<(String, u32)> = Vec::new();
    for inp in &subject_tx.inputs {
        let prev = inp.prev_txid.to_ascii_lowercase();
        if let Some(comp) = dead_ancestors.get(&prev) {
            dead_direct_ops.push(format!("{prev}.{}", inp.prev_vout));
            if first_competing.is_none() {
                first_competing = comp.clone();
            }
        } else {
            live_direct_ops.push((prev, inp.prev_vout));
        }
    }
    if dead_direct_ops.is_empty() {
        return None;
    }

    // Before restoring non-conflicting direct inputs, flag any of them that are also
    // already confirmed spent locally or on-chain so we never restore a spent coin.
    let live_strings: Vec<String> = live_direct_ops
        .iter()
        .map(|(t, v)| format!("{t}.{v}"))
        .collect();
    if let Ok(Some((op, miner_txid))) =
        ctx.store.find_mined_input_conflict(&subject_low, &live_strings)
    {
        dead_direct_ops.push(op);
        if first_competing.is_none() {
            first_competing = Some(miner_txid);
        }
    }
    if check_onchain {
        for (prev, vout) in &live_direct_ops {
            let op_str = format!("{prev}.{vout}");
            if dead_direct_ops.contains(&op_str) {
                continue;
            }
            if let Ok(Some(info)) = ctx.fetcher.fetch_outpoint_spent(prev, *vout).await {
                if info.confirmed && !info.txid.eq_ignore_ascii_case(&subject_low) {
                    dead_direct_ops.push(op_str);
                    if first_competing.is_none() {
                        first_competing = Some(info.txid);
                    }
                }
            }
        }
    }

    let first_dead_op = &dead_direct_ops[0];
    let comp_short = first_competing
        .as_deref()
        .map(|c| &c[..c.len().min(12)])
        .unwrap_or("confirmed tx");
    let reason = format!(
        "DOUBLE_SPEND_ATTEMPTED: input {first_dead_op} descends from double-spent ancestor (competing tx {comp_short})"
    );
    let _ = ctx.store.mark_tx_rejected_with_conflicts(
        &subject_low,
        "invalidated",
        &reason,
        first_competing.as_deref(),
        &dead_direct_ops,
        now_ms,
    );
    Some(reason)
}

fn is_missing_parent_reason(reason: &str) -> bool {
    let low = reason.to_ascii_lowercase();
    low.contains("tx_missing_parent") || low.contains("parent not yet accepted")
}

/// Retry threshold after which non-consensus policy rejections slow to `POLICY_RETRY_CAP_MS`
/// instead of terminating as `proven_rejected` (which would split-brain change vs. inputs).
const MAX_POLICY_REJECTION_RETRIES: u32 = 8;
/// Capped slow backoff (30 min) for locally valid transactions hitting node policy rejections.
const POLICY_RETRY_CAP_MS: i64 = 30 * 60_000;

fn should_mark_rejection_terminal(
    store: &AccountStore,
    txid: &str,
    reason: &str,
    conflict_txid: Option<&str>,
    conflict_outpoints: &[String],
    _attempts: Option<u32>,
) -> bool {
    let confirmed_double_spend = crate::spend_pipeline::is_confirmed_double_spend_rejection(
        reason,
        conflict_txid,
        conflict_outpoints,
    );
    if confirmed_double_spend {
        return true;
    }
    handcash_net::is_definite_permanent_consensus_rejection(reason)
        || !crate::send::tx_is_locally_valid_in_store(store, txid)
}

fn policy_rejection_backoff_ms(attempts: u32) -> i64 {
    if attempts >= MAX_POLICY_REJECTION_RETRIES {
        POLICY_RETRY_CAP_MS
    } else {
        30_000i64 * (1i64 << attempts.min(5))
    }
}

/// BRC-42 protocol for rotating non-identity BSV P2PKH receive addresses.
pub const BSV_RECEIVE_PROTOCOL: (u8, &str) = (2, "bsv receive address");
/// Default lookahead of rotating BSV receive addresses scanned on every Lane 2 pass.
pub const BSV_RECEIVE_DEFAULT_LOOKAHEAD: u32 = 5;

/// Canonical BRC-42 `derivation_json` for a rotating BSV receive address at `index`,
/// matching `handcash_engine::send::derive_utxo_signing_key_with_bill_root`.
pub fn bsv_receive_derivation_json(index: u32) -> String {
    serde_json::json!({
        "protocolID": [BSV_RECEIVE_PROTOCOL.0, BSV_RECEIVE_PROTOCOL.1],
        "keyID": index.to_string(),
        "counterparty": "self",
    })
    .to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LandingPassSummary {
    pub broadcasts_accepted: u64,
    pub broadcasts_rejected: u64,
    pub txs_seen: u64,
    pub status_updated: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum OutboxPayload {
    Beef(Vec<u8>),
    RawFallbackBeef(Vec<u8>),
    Oversized(usize),
    Missing,
}

fn load_outbox_payload_capped(
    store: &AccountStore,
    payload_blob_hash: &str,
    txid: Option<&str>,
    max_bytes: usize,
) -> OutboxPayload {
    let Ok(Some(blob_len)) = store.get_blob_len(payload_blob_hash) else {
        return OutboxPayload::Missing;
    };
    if blob_len <= max_bytes {
        return match store.get_blob_capped(payload_blob_hash, max_bytes) {
            Ok(Some(bytes)) => OutboxPayload::Beef(bytes),
            _ => OutboxPayload::Missing,
        };
    }
    // Outbox BEEF exceeds cap: fall back to a minimal single-tx BEEF built from raw_blob_hash
    // so fallback miners can broadcast the subject tx without allocating a huge ancestor chain.
    if let Some(tid) = txid {
        if let Ok(Some((kind, bytes))) = store.get_tx_source_bytes_capped(tid, max_bytes) {
            if kind == "beef" {
                return OutboxPayload::Beef(bytes);
            }
            if kind == "raw" && bytes.len() <= max_bytes {
                let mut beef = Beef::default();
                if let Ok(merged_txid) = beef.merge_raw_tx(&bytes) {
                    if let Ok(atomic) = beef.to_atomic_bytes(&merged_txid) {
                        return OutboxPayload::RawFallbackBeef(atomic);
                    }
                }
            }
        }
    }
    OutboxPayload::Oversized(blob_len)
}

/// Fast landing status pass: checks Arcade status for due unconfirmed transactions
/// (prioritizing fresh sends <2 min ahead of older rows throttled to 20 s) and emits
/// `DirtySlices { activity: true, sync: true, .. }` immediately on any transition.
pub async fn run_landing_status_pass(ctx: &BackgroundContext) -> LandingPassSummary {
    let mut out = LandingPassSummary::default();
    if ctx.scheduler.is_spend_active() {
        return out;
    }
    let now = now_ms();
    let Ok(unconfirmed) = ctx.store.list_due_unconfirmed_landing_txids_prioritized(
        now,
        LANDING_FRESH_WINDOW_MS,
        LANDING_STALE_INTERVAL_MS,
        POLICY_RETRY_CAP_MS,
        6,
    ) else {
        return out;
    };
    for txid in unconfirmed {
        if ctx.scheduler.is_spend_active() {
            break;
        }
        let ts = now_ms();
        if ctx
            .store
            .find_seen_or_mined_descendant(&txid)
            .ok()
            .flatten()
            .is_some()
        {
            let _ = ctx.store.mark_tx_seen_with_ancestors(
                &txid,
                Some("SEEN_ON_NETWORK"),
                &[],
                ts,
            );
            out.txs_seen += 1;
            continue;
        }
        if let Some((conflict_op, conflict_txid)) =
            find_local_mined_double_spend(&ctx.store, &txid)
        {
            let short = &conflict_txid[..conflict_txid.len().min(12)];
            let reason = format!(
                "DOUBLE_SPEND_ATTEMPTED: input {conflict_op} already spent by mined tx {short}"
            );
            let _ = ctx.store.mark_tx_rejected_with_conflicts(
                &txid,
                "invalidated",
                &reason,
                Some(&conflict_txid),
                &[conflict_op],
                ts,
            );
            out.broadcasts_rejected += 1;
            continue;
        }
        let cached_beef = ctx
            .store
            .get_tx_source_bytes_capped(&txid, MAX_BG_BEEF_BYTES)
            .ok()
            .flatten()
            .filter(|(kind, _)| kind == "beef")
            .map(|(_, bytes)| bytes);
        if let Some(ref bytes) = cached_beef {
            if let Some((anc_txid, anc_reason)) =
                find_permanently_rejected_ancestor(&ctx.store, bytes)
            {
                let _ = ctx.store.mark_tx_blocked_by_rejected_ancestor(
                    &txid,
                    &anc_txid,
                    &anc_reason,
                    ts,
                );
                out.broadcasts_rejected += 1;
                continue;
            }
        }
        match ctx.broadcaster.fetch_arcade_tx_status(&txid).await {
            ArcadeTxQueryStatus::SeenOnNetwork { status } => {
                let extra_ancestors = cached_beef
                    .as_deref()
                    .map(handcash_net::unproven_ancestor_txids)
                    .unwrap_or_default();
                let _ = ctx.store.mark_tx_seen_with_ancestors(
                    &txid,
                    Some(&status),
                    &extra_ancestors,
                    ts,
                );
                let _ = ctx.store.enqueue_proof_request(&txid, ts);
                out.txs_seen += 1;
            }
            ArcadeTxQueryStatus::Sent { status } => {
                let _ = ctx.store.update_tx_status_with_arc(&txid, "accepted", Some(&status), ts);
                out.status_updated += 1;
            }
            ArcadeTxQueryStatus::PendingRetry { status, reason } => {
                if is_missing_parent_reason(&reason) {
                    if let Some(ref bytes) = cached_beef {
                        if detect_and_void_double_spent_ancestors(&ctx, &txid, bytes, true, ts)
                            .await
                            .is_some()
                        {
                            out.broadcasts_rejected += 1;
                            continue;
                        }
                    }
                }
                let mut landed_via_fallback = false;
                let mut oversized_payload = false;
                if let Ok(Some(entry)) = ctx.store.requeue_outbox_broadcast_now(&txid, ts) {
                    match load_outbox_payload_capped(
                        &ctx.store,
                        &entry.payload_blob_hash,
                        Some(&txid),
                        MAX_BG_BEEF_BYTES,
                    ) {
                        OutboxPayload::Beef(bytes) | OutboxPayload::RawFallbackBeef(bytes) => {
                            if let BroadcastVerdict::Accepted { .. } =
                                ctx.broadcaster.post_beef_fallback(&bytes).await
                            {
                                let _ = ctx.store.mark_outbox_delivered(&entry.id, ts);
                                let _ = ctx.store.mark_tx_broadcast_accepted(
                                    &txid,
                                    Some("ANNOUNCED_TO_NETWORK"),
                                    ts,
                                );
                                out.broadcasts_accepted += 1;
                                landed_via_fallback = true;
                            }
                        }
                        OutboxPayload::Oversized(_) => {
                            oversized_payload = true;
                        }
                        OutboxPayload::Missing => {}
                    }
                    if !landed_via_fallback {
                        let _ = ctx.store.update_tx_status_with_arc(&txid, "queued", Some(&status), ts);
                        let backoff_ms = if oversized_payload {
                            POLICY_RETRY_CAP_MS
                        } else {
                            policy_rejection_backoff_ms(entry.attempts)
                        };
                        let _ = ctx.store.bump_outbox_retry_with_error(&entry.id, ts + backoff_ms, &reason, ts);
                    }
                } else {
                    let _ = ctx.store.update_tx_status_with_arc(&txid, "queued", Some(&status), ts);
                }
            }
            ArcadeTxQueryStatus::Rejected { reason, conflict_txid, conflict_outpoints, .. } => {
                if should_mark_rejection_terminal(
                    &ctx.store,
                    &txid,
                    &reason,
                    conflict_txid.as_deref(),
                    &conflict_outpoints,
                    None,
                ) {
                    let _ = ctx.store.mark_tx_rejected_with_conflicts(
                        &txid,
                        "proven_rejected",
                        &reason,
                        conflict_txid.as_deref(),
                        &conflict_outpoints,
                        ts,
                    );
                    out.broadcasts_rejected += 1;
                } else {
                    if let Ok(Some(entry)) = ctx.store.requeue_outbox_broadcast_now(&txid, ts) {
                        let backoff_ms = policy_rejection_backoff_ms(entry.attempts);
                        let _ = ctx.store.bump_outbox_retry_with_error(
                            &entry.id,
                            ts + backoff_ms,
                            &reason,
                            ts,
                        );
                    }
                    let _ = ctx.store.touch_tx_updated_at(&txid, ts);
                }
            }
            ArcadeTxQueryStatus::Unknown => {
                let _ = ctx.store.touch_tx_updated_at(&txid, ts);
            }
        }
    }

    if out.txs_seen > 0
        || out.broadcasts_accepted > 0
        || out.broadcasts_rejected > 0
        || out.status_updated > 0
    {
        let bal = if out.broadcasts_rejected > 0 {
            ctx.store.balance_summary().ok()
        } else {
            None
        };
        ctx.projector.mark_dirty(
            &ctx.account_id,
            ctx.generation,
            DirtySlices {
                balance: out.broadcasts_rejected > 0,
                items: false,
                activity: true,
                sync: true,
            },
            bal,
        );
    }

    out
}

/// One Lane 2 pass: sync tip header -> drain durable broadcast outbox -> SPV-verify due proof_requests.
pub async fn run_lane2_sync_pass(ctx: &BackgroundContext) -> Lane2SyncSummary {
    let mut out = Lane2SyncSummary::default();
    let now = now_ms();
    let expired_reservations_released = ctx.store.release_expired_reservations(now).unwrap_or(0);

    // 1. Sync cross-source verified chain tip header and evaluate anchored cumulative-work reorgs.
    if let Some(tip) = ctx.headers.fetch_tip_header().await {
        out.txs_orphaned += sync_tip_header_with_reorg_check(ctx, &tip, now).await;
        out.tip_height = ctx.store.latest_header_height().ok().flatten().or(Some(tip.height));
    }

    if ctx.scheduler.is_spend_active() {
        return out;
    }

    // 1b. Quarantine any unconfirmed incoming (`cached`) transactions whose ancestry is
    //     rejected/invalidated or fails local P2PKH verification so they can never be spent.
    if let Ok(cached_txids) = ctx.store.list_spendable_cached_txids() {
        for cached_tid in cached_txids {
            if let Ok(Some((kind, bytes))) =
                ctx.store.get_tx_source_bytes_capped(&cached_tid, MAX_BG_BEEF_BYTES)
            {
                let check = if kind == "beef" {
                    handcash_bitcoin::beef::Beef::from_bytes(&bytes)
                        .map_err(|e| format!("invalid cached BEEF: {e}"))
                        .and_then(|mut beef| {
                            beef.link_matching_bumps();
                            crate::spend_pipeline::upgrade_beef_from_local_store(
                                &ctx.store,
                                &mut beef,
                                std::slice::from_ref(&cached_tid),
                            );
                            crate::spend_pipeline::validate_beef_unproven_txs(
                                &ctx.store,
                                &beef,
                                std::slice::from_ref(&cached_tid),
                            )
                            .map_err(|e| e.to_string())
                        })
                } else {
                    crate::spend_pipeline::validate_raw_tx_against_store(&ctx.store, &bytes)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                };
                if let Err(reason) = check {
                    let _ = ctx.store.quarantine_invalid_cached_tx(&cached_tid, &reason, now);
                }
            }
        }
    }

    // 2. Drain durable broadcast outbox (never aborts a signed tx on network silence).
    if let Ok(entries) = ctx.store.list_due_outbox_by_kind("broadcast", now, 8) {
        for entry in entries {
            if ctx.scheduler.is_spend_active() {
                break;
            }
            let ts = now_ms();
            let (bytes, raw_fallback_only) = match load_outbox_payload_capped(
                &ctx.store,
                &entry.payload_blob_hash,
                entry.txid.as_deref(),
                MAX_BG_BEEF_BYTES,
            ) {
                OutboxPayload::Beef(bytes) => (bytes, false),
                OutboxPayload::RawFallbackBeef(bytes) => (bytes, true),
                OutboxPayload::Oversized(blob_len) => {
                    let reason = format!(
                        "outbox BEEF ({blob_len} bytes) exceeds background cap ({MAX_BG_BEEF_BYTES} bytes)"
                    );
                    let _ = ctx.store.bump_outbox_retry_with_error(
                        &entry.id,
                        ts + POLICY_RETRY_CAP_MS,
                        &reason,
                        ts,
                    );
                    continue;
                }
                OutboxPayload::Missing => continue,
            };
            if let Some(txid) = &entry.txid {
                if ctx
                    .store
                    .find_seen_or_mined_descendant(txid)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    let _ = ctx.store.mark_tx_seen_with_ancestors(
                        txid,
                        Some("SEEN_ON_NETWORK"),
                        &[],
                        ts,
                    );
                    out.txs_seen += 1;
                    continue;
                }
                if let Some((conflict_op, conflict_txid)) =
                    find_local_mined_double_spend_from_bytes(&ctx.store, txid, "beef", &bytes)
                {
                    let short = &conflict_txid[..conflict_txid.len().min(12)];
                    let reason = format!(
                        "DOUBLE_SPEND_ATTEMPTED: input {conflict_op} already spent by mined tx {short}"
                    );
                    let _ = ctx.store.mark_tx_rejected_with_conflicts(
                        txid,
                        "invalidated",
                        &reason,
                        Some(&conflict_txid),
                        &[conflict_op],
                        ts,
                    );
                    out.broadcasts_rejected += 1;
                    continue;
                }
                if !raw_fallback_only
                    && detect_and_void_double_spent_ancestors(&ctx, txid, &bytes, false, ts)
                        .await
                        .is_some()
                {
                    out.broadcasts_rejected += 1;
                    continue;
                }
            }
            if !raw_fallback_only {
                if let Some((anc_txid, anc_reason)) =
                    find_permanently_rejected_ancestor(&ctx.store, &bytes)
                {
                    if let Some(txid) = &entry.txid {
                        let _ = ctx.store.mark_tx_blocked_by_rejected_ancestor(
                            txid,
                            &anc_txid,
                            &anc_reason,
                            ts,
                        );
                    } else {
                        let _ = ctx.store.mark_outbox_delivered(&entry.id, ts);
                    }
                    out.broadcasts_rejected += 1;
                    continue;
                }
            }
            let (verdict, rejected_anc) = if raw_fallback_only {
                (ctx.broadcaster.post_beef_fallback(&bytes).await, None)
            } else {
                ctx.broadcaster.post_beef_chain(&bytes).await
            };
            if let Some((anc_txid, BroadcastVerdict::ProvenRejected {
                reason: anc_reason,
                conflict_txid,
                conflict_outpoints,
                ..
            })) = rejected_anc
            {
                if should_mark_rejection_terminal(
                    &ctx.store,
                    &anc_txid,
                    &anc_reason,
                    conflict_txid.as_deref(),
                    &conflict_outpoints,
                    Some(entry.attempts),
                ) {
                    let _ = ctx.store.mark_tx_rejected_with_conflicts(
                        &anc_txid,
                        "proven_rejected",
                        &anc_reason,
                        conflict_txid.as_deref(),
                        &conflict_outpoints,
                        ts,
                    );
                    if let Some(txid) = &entry.txid {
                        let _ = ctx.store.mark_tx_blocked_by_rejected_ancestor(
                            txid,
                            &anc_txid,
                            &anc_reason,
                            ts,
                        );
                    } else {
                        let _ = ctx.store.mark_outbox_delivered(&entry.id, ts);
                    }
                    out.broadcasts_rejected += 1;
                } else {
                    let backoff_ms = policy_rejection_backoff_ms(entry.attempts);
                    let _ = ctx.store.bump_outbox_retry_with_error(
                        &entry.id,
                        ts + backoff_ms,
                        &anc_reason,
                        ts,
                    );
                }
                continue;
            }
            match verdict {
                BroadcastVerdict::Accepted { .. } => {
                    let _ = ctx.store.mark_outbox_delivered(&entry.id, ts);
                    if let Some(txid) = &entry.txid {
                        let _ = ctx.store.update_tx_status_with_arc(txid, "accepted", Some("STORED"), ts);
                    }
                    out.broadcasts_accepted += 1;
                }
                BroadcastVerdict::ProvenRejected { reason, conflict_txid, conflict_outpoints, .. } => {
                    if let Some(txid) = &entry.txid {
                        if should_mark_rejection_terminal(
                            &ctx.store,
                            txid,
                            &reason,
                            conflict_txid.as_deref(),
                            &conflict_outpoints,
                            Some(entry.attempts),
                        ) {
                            let _ = ctx.store.mark_tx_rejected_with_conflicts(
                                txid,
                                "proven_rejected",
                                &reason,
                                conflict_txid.as_deref(),
                                &conflict_outpoints,
                                ts,
                            );
                            out.broadcasts_rejected += 1;
                        } else {
                            let backoff_ms = policy_rejection_backoff_ms(entry.attempts);
                            let _ = ctx.store.bump_outbox_retry_with_error(
                                &entry.id,
                                ts + backoff_ms,
                                &reason,
                                ts,
                            );
                        }
                    } else {
                        let _ = ctx.store.mark_outbox_delivered(&entry.id, ts);
                        out.broadcasts_rejected += 1;
                    }
                }
                BroadcastVerdict::Retryable { reason } => {
                    if is_missing_parent_reason(&reason) {
                        if let Some(txid) = &entry.txid {
                            if detect_and_void_double_spent_ancestors(&ctx, txid, &bytes, true, ts)
                                .await
                                .is_some()
                            {
                                out.broadcasts_rejected += 1;
                                continue;
                            }
                        }
                    }
                    let backoff_ms = if is_missing_parent_reason(&reason) {
                        policy_rejection_backoff_ms(entry.attempts)
                    } else {
                        15_000i64 * (1i64 << entry.attempts.min(5))
                    };
                    let _ = ctx
                        .store
                        .bump_outbox_retry_with_error(&entry.id, ts + backoff_ms, &reason, ts);
                }
            }
        }
    }

<<<<<<< HEAD
    // 2b. Check Arcade landing status for unconfirmed transactions (seen / pending retry / rejected).
    //     Respects outbox backoff and throttles old raw-only legacy rows (no BEEF, no queued outbox)
    //     so un-broadcastable transactions never hammer Arcade/fallbacks or starve real sends.
    if !ctx.scheduler.is_spend_active() {
        if let Ok(unconfirmed) =
            ctx.store
                .list_due_unconfirmed_landing_txids(now, POLICY_RETRY_CAP_MS, 6)
        {
            for txid in unconfirmed {
                if ctx.scheduler.is_spend_active() {
                    break;
                }
                let ts = now_ms();
                if ctx
                    .store
                    .find_seen_or_mined_descendant(&txid)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    let _ = ctx.store.mark_tx_seen_with_ancestors(
                        &txid,
                        Some("SEEN_ON_NETWORK"),
                        &[],
                        ts,
                    );
                    out.txs_seen += 1;
                    continue;
                }
                if let Some((conflict_op, conflict_txid)) =
                    find_local_mined_double_spend(&ctx.store, &txid)
                {
                    let short = &conflict_txid[..conflict_txid.len().min(12)];
                    let reason = format!(
                        "DOUBLE_SPEND_ATTEMPTED: input {conflict_op} already spent by mined tx {short}"
                    );
                    let _ = ctx.store.mark_tx_rejected_with_conflicts(
                        &txid,
                        "invalidated",
                        &reason,
                        Some(&conflict_txid),
                        &[conflict_op],
                        ts,
                    );
                    out.broadcasts_rejected += 1;
                    continue;
                }
                let cached_beef = ctx
                    .store
                    .get_tx_source_bytes_capped(&txid, MAX_BG_BEEF_BYTES)
                    .ok()
                    .flatten()
                    .filter(|(kind, _)| kind == "beef")
                    .map(|(_, bytes)| bytes);
                if let Some(ref bytes) = cached_beef {
                    if let Some((anc_txid, anc_reason)) =
                        find_permanently_rejected_ancestor(&ctx.store, bytes)
                    {
                        let _ = ctx.store.mark_tx_blocked_by_rejected_ancestor(
                            &txid,
                            &anc_txid,
                            &anc_reason,
                            ts,
                        );
                        out.broadcasts_rejected += 1;
                        continue;
                    }
                }
                match ctx.broadcaster.fetch_arcade_tx_status(&txid).await {
                    ArcadeTxQueryStatus::SeenOnNetwork { status } => {
                        let extra_ancestors = cached_beef
                            .as_deref()
                            .map(handcash_net::unproven_ancestor_txids)
                            .unwrap_or_default();
                        let _ = ctx.store.mark_tx_seen_with_ancestors(
                            &txid,
                            Some(&status),
                            &extra_ancestors,
                            ts,
                        );
                        let _ = ctx.store.enqueue_proof_request(&txid, ts);
                        out.txs_seen += 1;
                    }
                    ArcadeTxQueryStatus::Sent { status } => {
                        let _ = ctx.store.update_tx_status_with_arc(&txid, "accepted", Some(&status), ts);
                    }
                    ArcadeTxQueryStatus::PendingRetry { status, reason } => {
                        // If Arcade is stuck on a missing parent, check whether any unproven
                        // ancestor is already confirmed double-spent before looping fallbacks.
                        if is_missing_parent_reason(&reason) {
                            if let Some(ref bytes) = cached_beef {
                                if detect_and_void_double_spent_ancestors(&ctx, &txid, bytes, true, ts)
                                    .await
                                    .is_some()
                                {
                                    out.broadcasts_rejected += 1;
                                    continue;
                                }
                            }
                        }
                        // Arcade stalled or its backing Teranode is syncing: immediately try
                        // non-Arcade fallback miners (Bitails -> WhatsOnChain) if we have the
                        // stored BEEF so valid sends land instead of looping on Arcade.
                        let mut landed_via_fallback = false;
                        if let Ok(Some(entry)) = ctx.store.requeue_outbox_broadcast_now(&txid, ts) {
                            if let Ok(Some(bytes)) = ctx.store.get_blob(&entry.payload_blob_hash) {
                                if let BroadcastVerdict::Accepted { .. } =
                                    ctx.broadcaster.post_beef_fallback(&bytes).await
                                {
                                    let _ = ctx.store.mark_outbox_delivered(&entry.id, ts);
                                    let _ = ctx.store.mark_tx_broadcast_accepted(
                                        &txid,
                                        Some("ANNOUNCED_TO_NETWORK"),
                                        ts,
                                    );
                                    out.broadcasts_accepted += 1;
                                    landed_via_fallback = true;
                                }
                            }
                            if !landed_via_fallback {
                                let _ = ctx.store.update_tx_status_with_arc(&txid, "queued", Some(&status), ts);
                                let backoff_ms = policy_rejection_backoff_ms(entry.attempts);
                                let _ = ctx.store.bump_outbox_retry_with_error(&entry.id, ts + backoff_ms, &reason, ts);
                            }
                        } else {
                            let _ = ctx.store.update_tx_status_with_arc(&txid, "queued", Some(&status), ts);
                        }
                    }
                    ArcadeTxQueryStatus::Rejected { reason, conflict_txid, conflict_outpoints, .. } => {
                        if should_mark_rejection_terminal(
                            &ctx.store,
                            &txid,
                            &reason,
                            conflict_txid.as_deref(),
                            &conflict_outpoints,
                            None,
                        ) {
                            let _ = ctx.store.mark_tx_rejected_with_conflicts(
                                &txid,
                                "proven_rejected",
                                &reason,
                                conflict_txid.as_deref(),
                                &conflict_outpoints,
                                ts,
                            );
                            out.broadcasts_rejected += 1;
                        } else {
                            // Validly signed tx rejected by Arcade for a non-double-spend policy reason:
                            // never split-brain change vs. sealed inputs; keep queued with capped backoff.
                            if let Ok(Some(entry)) = ctx.store.requeue_outbox_broadcast_now(&txid, ts) {
                                let backoff_ms = policy_rejection_backoff_ms(entry.attempts);
                                let _ = ctx.store.bump_outbox_retry_with_error(
                                    &entry.id,
                                    ts + backoff_ms,
                                    &reason,
                                    ts,
                                );
                            }
                            let _ = ctx.store.touch_tx_updated_at(&txid, ts);
                        }
                    }
                    ArcadeTxQueryStatus::Unknown => {
                        let _ = ctx.store.touch_tx_updated_at(&txid, ts);
                    }
                }
            }
        }
    }
=======
    // 2b. Check Arcade landing status for due unconfirmed transactions (also runs on its own
    //     3 s `landing_tick` task in `spawn_background_runtime` for low-latency Activity updates).
    let landing = run_landing_status_pass(ctx).await;
    out.broadcasts_accepted += landing.broadcasts_accepted;
    out.broadcasts_rejected += landing.broadcasts_rejected;
    out.txs_seen += landing.txs_seen;
>>>>>>> 0844c290 (Fix Collect stuck pending scan)

    // 3. Poll due proof_requests and SPV-verify BUMPs against PoW-verified block headers.
    if let Ok(reqs) = ctx.store.list_due_proof_requests(now, 6) {
        for req in reqs {
            if ctx.scheduler.is_spend_active() {
                break;
            }
            if settle_proof_request(ctx, &req.txid).await {
                out.proofs_settled += 1;
            } else {
                let backoff_ms = if req.attempts >= MAX_POLICY_REJECTION_RETRIES {
                    POLICY_RETRY_CAP_MS
                } else {
                    20_000i64 * (1i64 << req.attempts.min(5))
                };
                let _ = ctx
                    .store
                    .bump_proof_request_retry(&req.txid, now_ms() + backoff_ms, now_ms());
            }
        }
    }

    // 3b. Scan the active account's legacy root P2PKH address AND rotating BSV receive addresses
    //     (`[2, "bsv receive address"]`) for incoming BSV funding UTXOs.
    if !ctx.scheduler.is_spend_active() {
        let is_testnet = ctx.account_id.starts_with("test:") || ctx.fetcher.is_testnet();
        let targets: Vec<(String, Option<String>)> = {
            let guard = ctx.active_keys.lock().unwrap_or_else(|e| e.into_inner());
            let mut out_targets = Vec::new();
            if let Some((deriver, _)) = guard.as_ref() {
                if let Ok(root_addr) = deriver.root_key().p2pkh_address(is_testnet) {
                    out_targets.push((root_addr, None));
                }
                for idx in 0..BSV_RECEIVE_DEFAULT_LOOKAHEAD {
                    if let Ok(child) = deriver.derive_private_key(
                        BSV_RECEIVE_PROTOCOL,
                        &idx.to_string(),
                        handcash_primitives::keys::Counterparty::SelfParty,
                    ) {
                        if let Ok(addr) = child.p2pkh_address(is_testnet) {
                            out_targets.push((addr, Some(bsv_receive_derivation_json(idx))));
                        }
                    }
                }
            }
            out_targets
        };
        for (addr, deriv) in targets {
            if ctx.scheduler.is_spend_active() {
                break;
            }
            if let Ok(ing) = ingest_receive_address_utxos_with_derivation(ctx, &addr, deriv).await {
                out.address_utxos_ingested = out.address_utxos_ingested.saturating_add(ing.imported);
                out.address_sats_ingested = out.address_sats_ingested.saturating_add(ing.imported_sats);
            }
        }
        if !ctx.scheduler.is_spend_active() {
            let drained = crate::ingestion::drain_pending_ingestions(ctx).await;
            out.address_utxos_ingested = out.address_utxos_ingested.saturating_add(drained.imported);
            out.address_sats_ingested = out.address_sats_ingested.saturating_add(drained.imported_sats);
        }
    }

    // 3c. Recover any pre-fix self-sent BRC-29 PeerPay outputs whose derivation nonce was
    //     previously discarded by `resolve_send_recipient`.
    if !ctx.scheduler.is_spend_active() {
        let rec = recover_legacy_self_peerpay_utxos_with_context(ctx).await;
        out.address_utxos_ingested = out.address_utxos_ingested.saturating_add(rec.imported);
        out.address_sats_ingested = out.address_sats_ingested.saturating_add(rec.imported_sats);
    }

    if expired_reservations_released > 0
        || out.proofs_settled > 0
        || out.broadcasts_accepted > 0
        || out.broadcasts_rejected > 0
        || out.txs_seen > 0
        || out.txs_orphaned > 0
        || out.address_utxos_ingested > 0
    {
        let bal = ctx.store.balance_summary().ok();
        ctx.projector.mark_dirty(
            &ctx.account_id,
            ctx.generation,
            DirtySlices {
                balance: expired_reservations_released > 0
                    || out.proofs_settled > 0
                    || out.broadcasts_rejected > 0
                    || out.txs_orphaned > 0
                    || out.address_utxos_ingested > 0,
                items: false,
                activity: true,
                sync: true,
            },
            bal,
        );
    }

    out
}

/// Verify and persist one discovered receive-address funding output (`satoshis > 1`)
/// from its fetched BEEF or raw transaction bytes. Fails closed if the output does not
/// exist, does not match `expected_script`, or does not match `expected_satoshis`.
///
/// Security (`HC-S13-04`): NEVER trusts indexer-asserted `_indexer_confirmed` to mark a
/// transaction `mined`. Only a BEEF whose BUMP passes unified `verify_beef_spv` against a
/// verified best-chain header marks the transaction `mined`; all other inputs are recorded
/// as `unconfirmed` and queued for BUMP proof settlement.
/// Returns `Ok(true)` when newly persisted, `Ok(false)` when already known in SQLite.
#[allow(clippy::too_many_arguments)]
pub fn ingest_discovered_address_output(
    store: &AccountStore,
    address: &str,
    expected_script: &[u8],
    txid: &str,
    vout: u32,
    expected_satoshis: u64,
    _indexer_confirmed: bool,
    source_kind: TxSourceKind,
    source_bytes: &[u8],
    now_ms: i64,
) -> Result<bool, String> {
    crate::ingestion::verify_and_persist_output(
        store,
        address,
        expected_script,
        txid,
        vout,
        expected_satoshis,
        _indexer_confirmed,
        source_kind,
        source_bytes,
        None,
        now_ms,
    )
}

/// Same as [`ingest_discovered_address_output`] but attaches explicit `derivation_json`
/// (e.g. rotating `[2, "bsv receive address"]` BRC-42 metadata so the UTXO can be spent).
#[allow(clippy::too_many_arguments)]
pub fn ingest_discovered_address_output_with_derivation(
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
    crate::ingestion::verify_and_persist_output(
        store,
        address,
        expected_script,
        txid,
        vout,
        expected_satoshis,
        _indexer_confirmed,
        source_kind,
        source_bytes,
        derivation_json,
        now_ms,
    )
}

/// Ingest a discovered receive-address output with safe `TxSourceKind::RawTx` fallback when
/// a fetched BEEF fails SPV verification (e.g. missing historical header or pruned parent).
/// Preserves `HC-S13-04`: the fallback never credits `mined`; it verifies txid/script/satoshis,
/// stores the output as unconfirmed, and enqueues BUMP proof settlement.
#[allow(clippy::too_many_arguments)]
pub fn ingest_discovered_address_output_with_fallback(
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
    crate::ingestion::verify_and_persist_output_with_fallback(
        store,
        address,
        expected_script,
        txid,
        vout,
        expected_satoshis,
        source_kind,
        source_bytes,
        derivation_json,
        now_ms,
    )
}

/// Ingest one known receive-address funding output (`satoshis > 1`) from an already-fetched
/// BEEF or raw transaction, pre-fetching any BUMP headers and falling back to unconfirmed
/// raw-tx ingest + proof polling if BEEF verification cannot yet complete.
#[allow(clippy::too_many_arguments)]
pub async fn ingest_single_tx_address_output_with_context(
    ctx: &BackgroundContext,
    address: &str,
    txid: &str,
    vout: u32,
    expected_satoshis: u64,
    source_kind: TxSourceKind,
    source_bytes: &[u8],
    derivation_json: Option<String>,
) -> Result<bool, String> {
    crate::ingestion::ingest_single_tx_address_output(
        ctx,
        address,
        txid,
        vout,
        expected_satoshis,
        source_kind,
        source_bytes,
        derivation_json,
    )
    .await
}

/// Scan `address` for unspent BSV funding UTXOs (`satoshis > 1`) not yet in local SQLite,
/// durably enqueue them into `pending_ingestion`, hydrate each from BEEF/raw tx, verify its
/// script and value, and ingest into `AccountStore`.
pub async fn ingest_receive_address_utxos_with_context(
    ctx: &BackgroundContext,
    address: &str,
) -> Result<AddressIngestSummary, String> {
    crate::ingestion::ingest_receive_address_utxos(ctx, address, None).await
}

/// Same as [`ingest_receive_address_utxos_with_context`] with optional BRC-42 `derivation_json`.
pub async fn ingest_receive_address_utxos_with_derivation(
    ctx: &BackgroundContext,
    address: &str,
    derivation_json: Option<String>,
) -> Result<AddressIngestSummary, String> {
    crate::ingestion::ingest_receive_address_utxos(ctx, address, derivation_json).await
}

fn legacy_self_peerpay_scanned() -> &'static Mutex<HashSet<String>> {
    static SCANNED: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    SCANNED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Recover self-sent BRC-29 PeerPay outputs created before immediate self-send ingestion
/// was wired, where `resolve_send_recipient` derived `(prefix, suffix)` from
/// `sha256("handcash-peerpay:{own_ik}:{t}")` and discarded the nonce.
///
/// Fail-closed: only persists an output when the derived BRC-29 private key's P2PKH
/// locking script matches the transaction output's locking script byte-for-byte, and
/// never overwrites or resurrects an outpoint already present in `utxos`.
pub fn recover_legacy_self_peerpay_utxos(
    store: &AccountStore,
    deriver: &KeyDeriver,
    account_scope: Option<&str>,
    now_ms: i64,
    max_lookback_ms: i64,
) -> AddressIngestSummary {
    recover_legacy_self_peerpay_utxos_inner(store, deriver, account_scope, now_ms, max_lookback_ms).0
}

fn recover_legacy_self_peerpay_utxos_inner(
    store: &AccountStore,
    deriver: &KeyDeriver,
    account_scope: Option<&str>,
    now_ms: i64,
    max_lookback_ms: i64,
) -> (AddressIngestSummary, usize) {
    use base64::Engine as _;
    use handcash_primitives::keys::Counterparty;
    use sha2::{Digest, Sha256};

    let mut summary = AddressIngestSummary::default();
    let mut activity_added = 0usize;
    let Ok(own_ik_low) = deriver.root_key().public_key_hex() else {
        return (summary, activity_added);
    };
    let own_ik_low = own_ik_low.to_ascii_lowercase();
    let Ok(page) = store.read_activity_page(None, 200) else {
        return (summary, activity_added);
    };

    for row in page.rows {
        if row.direction != "out" || row.kind != "send" {
            continue;
        }
        let Some(cp) = row.counterparty.as_deref() else {
            continue;
        };
        if !cp.trim().eq_ignore_ascii_case(&own_ik_low) {
            continue;
        }
        let Some(txid) = row.txid.as_deref() else {
            continue;
        };
        let txid_low = txid.trim().to_ascii_lowercase();
        let scan_key = account_scope.map(|scope| format!("{scope}:{txid_low}"));
        if let Some(ref k) = scan_key {
            if legacy_self_peerpay_scanned()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(k)
            {
                continue;
            }
        }

        let tx = match store.get_tx_raw_bytes(&txid_low) {
            Ok(Some(raw)) => handcash_bitcoin::tx::Transaction::from_bytes(&raw).ok(),
            _ => match store.get_tx_source_bytes(&txid_low) {
                Ok(Some((kind, bytes))) if kind == "beef" => Beef::from_bytes(&bytes)
                    .ok()
                    .and_then(|b| b.find_tx(&txid_low).cloned()),
                Ok(Some((_, bytes))) => handcash_bitcoin::tx::Transaction::from_bytes(&bytes).ok(),
                _ => None,
            },
        };
        let Some(tx) = tx else {
            continue;
        };

        let candidates: Vec<(u32, u64, Vec<u8>)> = tx
            .outputs
            .iter()
            .enumerate()
            .filter_map(|(idx, o)| {
                if o.satoshis > 1
                    && o.locking_script.len() == 25
                    && o.locking_script[0] == 0x76
                    && o.locking_script[1] == 0xa9
                    && o.locking_script[2] == 0x14
                    && o.locking_script[23] == 0x88
                    && o.locking_script[24] == 0xac
                {
                    Some((idx as u32, o.satoshis, o.locking_script.clone()))
                } else {
                    None
                }
            })
            .collect();
        if candidates.is_empty() {
            if let Some(k) = scan_key {
                legacy_self_peerpay_scanned()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(k);
            }
            continue;
        }

        let candidate_ops: Vec<String> = candidates
            .iter()
            .map(|(vout, _, _)| format!("{txid_low}.{vout}"))
            .collect();
        let existing_utxos = store
            .get_utxos_by_outpoints(&candidate_ops)
            .unwrap_or_default();
        // Backfill the companion receive activity row for already-recovered self-send UTXOs.
        for u in &existing_utxos {
            if u.derivation_json
                .as_deref()
                .is_some_and(|d| d.contains("identity_self"))
            {
                let title = format!("Received {} sats", u.satoshis);
                if store
                    .record_received_activity_if_missing(
                        &txid_low,
                        u.satoshis,
                        &title,
                        Some(&own_ik_low),
                        row.status == "mined",
                        row.sort_ts_ms.saturating_add(1),
                    )
                    .unwrap_or(false)
                {
                    activity_added += 1;
                }
            }
        }
        let existing_ops: HashSet<String> = existing_utxos
            .into_iter()
            .map(|u| u.outpoint)
            .collect();
        let mut missing: Vec<(u32, u64, Vec<u8>)> = candidates
            .into_iter()
            .filter(|(vout, _, _)| !existing_ops.contains(&format!("{txid_low}.{vout}")))
            .collect();
        if missing.is_empty() {
            if let Some(k) = scan_key {
                legacy_self_peerpay_scanned()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(k);
            }
            continue;
        }

        summary.scanned += missing.len();
        let anchor_ts = row.sort_ts_ms;
        let own_cp = Counterparty::PublicKeyHex(own_ik_low.clone());
        let try_ts = |t: i64, targets: &[(u32, u64, Vec<u8>)]| -> Option<(usize, String, String)> {
            let nonce = Sha256::digest(format!("handcash-peerpay:{own_ik_low}:{t}").as_bytes());
            let prefix = base64::engine::general_purpose::STANDARD.encode(&nonce[..12]);
            let suffix = base64::engine::general_purpose::STANDARD.encode(&nonce[12..24]);
            let key_id = format!("{prefix} {suffix}");
            let sk = deriver
                .derive_private_key(crate::send::BRC29_PROTOCOL, &key_id, own_cp.clone())
                .ok()?;
            let pk = sk.public_key_compressed().ok()?;
            let script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pk);
            let pos = targets.iter().position(|(_, _, s)| *s == script)?;
            Some((pos, prefix, suffix))
        };

        let mut recovered: Vec<(u32, u64, Vec<u8>, String, String)> = Vec::new();
        let mut check_t = |t: i64| -> bool {
            if missing.is_empty() {
                return true;
            }
            if let Some((pos, prefix, suffix)) = try_ts(t, &missing) {
                let (vout, sats, script) = missing.remove(pos);
                recovered.push((vout, sats, script, prefix, suffix));
            }
            missing.is_empty()
        };

        let mut done = false;
        for delta in 0..=max_lookback_ms.max(0) {
            if check_t(anchor_ts.saturating_sub(delta)) {
                done = true;
                break;
            }
        }
        if !done {
            let forward_cap = max_lookback_ms.clamp(0, 1_000);
            for delta in 1..=forward_cap {
                if check_t(anchor_ts.saturating_add(delta)) {
                    break;
                }
            }
        }

        for (vout, sats, script, prefix, suffix) in recovered {
            let outpoint = format!("{txid_low}.{vout}");
            let Ok(script_hash) = store.put_blob("script", &script, now_ms) else {
                continue;
            };
            let deriv_json = serde_json::json!({
                "protocol": "wallet payment",
                "derivationPrefix": prefix,
                "derivationSuffix": suffix,
                "senderIdentityKey": own_ik_low,
                "hygieneTier": "tier1_counterparty_hash_locked",
                "provenance": "identity_rooted",
                "privacyContext": "identity_self",
            })
            .to_string();
            let rec = handcash_storage::UtxoRecord {
                outpoint: outpoint.clone(),
                txid: txid_low.clone(),
                vout,
                satoshis: sats,
                basket: "default".into(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: true,
                derivation_json: Some(deriv_json),
                script_blob_hash: Some(script_hash),
                spent_by_txid: None,
            };
            if store.upsert_utxo(&rec, now_ms).is_ok() {
                let title = format!("Received {} sats", sats);
                if store
                    .record_received_activity_if_missing(
                        &txid_low,
                        sats,
                        &title,
                        Some(&own_ik_low),
                        row.status == "mined",
                        row.sort_ts_ms.saturating_add(1),
                    )
                    .unwrap_or(false)
                {
                    activity_added += 1;
                }
                summary.imported += 1;
                summary.imported_sats = summary.imported_sats.saturating_add(sats);
            }
        }

        if let Some(k) = scan_key {
            legacy_self_peerpay_scanned()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(k);
        }
    }

    (summary, activity_added)
}

pub async fn recover_legacy_self_peerpay_utxos_with_context(
    ctx: &BackgroundContext,
) -> AddressIngestSummary {
    let deriver = ctx
        .active_keys
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(d, _)| d.clone());
    let Some(deriver) = deriver else {
        return AddressIngestSummary::default();
    };
    let store = Arc::clone(&ctx.store);
    let account_id = ctx.account_id.clone();
    let now = now_ms();
    let (summary, activity_added) = tokio::task::spawn_blocking(move || {
        recover_legacy_self_peerpay_utxos_inner(&store, &deriver, Some(&account_id), now, 60_000)
    })
    .await
    .unwrap_or_default();
    if summary.imported > 0 || activity_added > 0 {
        let bal = ctx.store.balance_summary().ok();
        ctx.projector.mark_dirty(
            &ctx.account_id,
            ctx.generation,
            DirtySlices {
                balance: summary.imported > 0,
                items: false,
                activity: true,
                sync: summary.imported > 0,
            },
            bal,
        );
    }
    summary
}

async fn settle_proof_request(ctx: &BackgroundContext, txid: &str) -> bool {
    let Ok(src) = ctx.fetcher.fetch_tx_source(txid, false).await else {
        return false;
    };
    if src.kind != TxSourceKind::Beef {
        return false;
    }
    let Ok(mut beef) = Beef::from_bytes(&src.bytes) else {
        return false;
    };
    beef.link_matching_bumps();
    let mut header_map = std::collections::HashMap::new();
    for bump in &beef.bumps {
        if let std::collections::hash_map::Entry::Vacant(e) = header_map.entry(bump.block_height) {
            if let Some(h) = load_or_fetch_verified_header(ctx, bump.block_height).await {
                e.insert(h);
            }
        }
    }
    let Ok(verified) = crate::spend_pipeline::verify_beef_spv_in_store(
        &ctx.store,
        &beef,
        Some(txid),
        ctx.headers.network(),
        header_map,
    ) else {
        return false;
    };
    let (Some(mined_height), Some(merkle_root)) =
        (verified.mined_block_height, verified.mined_merkle_root)
    else {
        return false;
    };
    let Some(bump) = beef.find_bump(txid) else {
        return false;
    };
    let bump_bytes = bump.to_bytes();
    let now = now_ms();
    let compact_beef = beef
        .to_atomic_bytes(txid)
        .unwrap_or_else(|_| src.bytes.clone());
    let _ = ctx.store.upsert_tx_blob(txid, "beef", &compact_beef, now);
    ctx.store
        .mark_tx_mined(txid, mined_height, &merkle_root, &bump_bytes, now)
        .is_ok()
}

pub async fn load_or_fetch_verified_header(
    ctx: &BackgroundContext,
    height: u64,
) -> Option<BlockHeader> {
    let network = ctx.headers.network();
    for cp in checkpoints_for_network(network) {
        if cp.height == height {
            return Some(cp);
        }
    }
    if let Ok(Some(row)) = ctx.store.get_header(height) {
        let h = row_to_header(&row);
        if h.self_proving() && verify_checkpoint_consistency(&h, network).is_ok() {
            return Some(h);
        }
    }
    let fetched = ctx.headers.fetch_header_at_height(height).await?;
    if !fetched.self_proving() || verify_checkpoint_consistency(&fetched, network).is_err() {
        return None;
    }
    // Refuse to persist or trust a header that conflicts with an already-stored header
    // or breaks previous_hash linkage (`HC-S13-01`).
    if ctx
        .store
        .put_verified_header(&header_to_row(&fetched), now_ms())
        .is_err()
    {
        return None;
    }
    Some(fetched)
}

/// One Lane 3 idle pass: verify up to `max_items` unproven 1Sat items via BRC-150 off-thread.
pub async fn run_brc150_pass(ctx: &BackgroundContext, max_items: usize) -> u64 {
    run_brc150_pass_detailed(ctx, max_items).await.0
}

async fn run_brc150_pass_detailed(
    ctx: &BackgroundContext,
    max_items: usize,
) -> (u64, usize, bool, bool) {
    let Ok(items) = ctx.store.list_unproven_items(max_items) else {
        return (0, 0, false, false);
    };
    let checked = items.len();
    let had_unattempted = items.iter().any(|it| {
        matches!(
            it.authenticity_reason.as_deref(),
            None | Some("")
                | Some("pending")
                | Some("imported_brc38")
                | Some("overlay_hydrating")
                | Some("replayed_custody_journal")
        )
    });
    let mut proven_count = 0u64;
    let mut unproven_count = 0u64;
    let mut hydrating_count = 0u64;
    let mut yielded_for_spend = false;

    // Pre-fetch deduplicated provenance BEEF bundles in one batch from the BRC-CLOUD
    // 1Sat provenance overlay. Local cryptographic verification in `verify_brc150_inner_with_cache`
    // still decides `proven_brc150`; on miss/hydrating/unavailable we fall back seamlessly to local/WoC.
    let mut overlay_seeds: std::collections::HashMap<String, Vec<u8>> =
        std::collections::HashMap::new();
    if !items.is_empty() && !ctx.scheduler.is_spend_active() {
        let outpoints: Vec<String> = items
            .iter()
            .map(|it| it.outpoint.replace('.', "_"))
            .collect();
        if let Ok(batch) = ctx.fetcher.fetch_provenance_beef_batch(&outpoints).await {
            use base64::engine::general_purpose::STANDARD as BASE64;
            use base64::Engine;
            let mut shared_origin_bytes: std::collections::HashMap<String, Vec<u8>> =
                std::collections::HashMap::new();
            for (txid, b64) in batch.shared_origins {
                if let Ok(bytes) = BASE64.decode(b64.trim()) {
                    if !bytes.is_empty() {
                        shared_origin_bytes.insert(txid.to_ascii_lowercase(), bytes);
                    }
                }
            }
            for row in batch.items {
                if row.status == ProvenanceBatchStatus::Hydrating {
                    hydrating_count += 1;
                    continue;
                }
                if row.status != ProvenanceBatchStatus::Ready {
                    continue;
                }
                let Some(b64) = row.atomic_beef_b64.as_deref() else {
                    continue;
                };
                let Ok(mut seed_bytes) = BASE64.decode(b64.trim()) else {
                    continue;
                };
                if seed_bytes.is_empty() {
                    continue;
                }
                if let Some(origin_txid) = row.origin_txid.as_deref() {
                    if let Some(origin_bytes) =
                        shared_origin_bytes.get(&origin_txid.to_ascii_lowercase())
                    {
                        if let Ok(mut beef) = Beef::from_bytes(&seed_bytes) {
                            let merged = if let Ok(origin_beef) = Beef::from_bytes(origin_bytes) {
                                beef.merge_beef(origin_beef);
                                true
                            } else {
                                beef.merge_raw_tx(origin_bytes).is_ok()
                            };
                            if merged {
                                if let Ok(combined) = beef.to_bytes() {
                                    if !combined.is_empty() {
                                        seed_bytes = combined;
                                    }
                                }
                            }
                        }
                    }
                }
                overlay_seeds.insert(row.outpoint.replace('_', "."), seed_bytes);
            }
        }
    }

    // Share hydrated transactions across all items in this pass and advance every pending item
    // together in bulk raw-tx frontier waves (WoC /txs/hex 20-tx batches + 6-way parallel Bitails)
    // instead of serial item-by-item WoC /beef round-trips.
    let mut shared_beef = Beef::default();

    struct PendingBrc150Item {
        outpoint: String,
        expected_origin: Option<String>,
        net_fetches: usize,
        local_hydrated: usize,
    }

    let mut pending: Vec<PendingBrc150Item> = Vec::with_capacity(items.len());
    for item in items {
        if let Some(seed_bytes) = overlay_seeds.get(&item.outpoint) {
            if let Ok(mut seed) = Beef::from_bytes(seed_bytes) {
                let subject_ok = match (&seed.atomic_txid, parse_outpoint(&item.outpoint)) {
                    (Some(atomic), Some((tip_txid, _))) => {
                        atomic.trim().eq_ignore_ascii_case(&tip_txid)
                    }
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                if subject_ok {
                    seed.atomic_txid = None;
                    shared_beef.merge_beef(seed);
                }
            }
        }
        let expected_origin =
            (item.origin_outpoint != item.outpoint).then_some(item.origin_outpoint);
        pending.push(PendingBrc150Item {
            outpoint: item.outpoint,
            expected_origin,
            net_fetches: 0,
            local_hydrated: 0,
        });
    }
    shared_beef.link_matching_bumps();

    let mut attempted_net: HashSet<String> = HashSet::new();
    let mut waves_run: usize = 0;
    let mut total_net_fetches: usize = 0;
    let mut unflushed_proven: u64 = 0;
    let mut last_dirty_emit = Instant::now();

    for _wave in 0..MAX_BRC150_PASS_WAVES {
        if pending.is_empty() {
            break;
        }
        if ctx.scheduler.is_spend_active() {
            yielded_for_spend = true;
            break;
        }
        if waves_run > 0 {
            tokio::time::sleep(Duration::from_millis(BRC150_WAVE_YIELD_MS)).await;
            if ctx.scheduler.is_spend_active() {
                yielded_for_spend = true;
                break;
            }
        }
        let shared_beef_est_bytes: usize = shared_beef
            .txs
            .values()
<<<<<<< HEAD
            .map(|tx| {
                tx.inputs.iter().map(|i| i.unlocking_script.len() + 48).sum::<usize>()
                    + tx.outputs.iter().map(|o| o.locking_script.len() + 16).sum::<usize>()
=======
            .map(|btx| {
                btx.tx.as_ref().map_or(32, |tx| {
                    tx.inputs
                        .iter()
                        .map(|i| i.unlocking_script.len() + 48)
                        .sum::<usize>()
                        + tx.outputs
                            .iter()
                            .map(|o| o.locking_script.len() + 16)
                            .sum::<usize>()
                })
>>>>>>> 0844c290 (Fix Collect stuck pending scan)
            })
            .sum();
        if shared_beef.txs.len() > 256 || shared_beef_est_bytes > MAX_SHARED_BEEF_BYTES {
            shared_beef.txs.clear();
            shared_beef.bumps.clear();
        }
        waves_run += 1;

        let ctx_bg = ctx.clone();
        let wave_pending = std::mem::take(&mut pending);
        let wave_beef = std::mem::take(&mut shared_beef);
        let Ok((next_beef, wave_proven, wave_unproven, wave_yielded, waiting_net)) =
            tokio::task::spawn_blocking(move || {
                let mut shared_beef = wave_beef;
                let mut wave_proven = 0u64;
                let mut wave_unproven = 0u64;
                let mut wave_yielded = false;
                let mut waiting_net: Vec<(PendingBrc150Item, Vec<String>, String)> = Vec::new();

                for mut entry in wave_pending {
                    if ctx_bg.scheduler.is_spend_active() {
                        wave_yielded = true;
                        break;
                    }
                    for _local_step in 0..64 {
                        let verdict = verify_lineage(
                            &entry.outpoint,
                            entry.expected_origin.as_deref(),
                            &shared_beef,
                            DEFAULT_MAX_HOPS,
                        );
                        match verdict {
                            Brc150Verdict::Proven {
                                origin_outpoint,
                                content_type,
                                name,
                                issuer,
                                body_bytes,
                                ..
                            } => {
                                if ctx_bg
                                    .store
                                    .mark_item_proven_brc150(
                                        &entry.outpoint,
                                        &origin_outpoint,
                                        &content_type,
                                        name.as_deref(),
                                        issuer.as_deref(),
                                        Some(&body_bytes),
                                        now_ms(),
                                    )
                                    .is_ok()
                                {
                                    wave_proven += 1;
                                }
                                break;
                            }
                            Brc150Verdict::Unproven {
                                reason,
                                missing_txid: None,
                            } => {
                                wave_unproven += 1;
                                let _ = ctx_bg.store.mark_item_brc150_attempted(
                                    &entry.outpoint,
                                    &reason,
                                    now_ms(),
                                );
                                break;
                            }
                            Brc150Verdict::Unproven {
                                reason,
                                missing_txid: Some(first_missing),
                            } => {
                                let mut needed = missing_txids_for_current_hop(
                                    &entry.outpoint,
                                    &shared_beef,
                                    DEFAULT_MAX_HOPS,
                                    MAX_BRC150_HOP_PREFETCH_BATCH,
                                );
                                if needed.is_empty() {
                                    needed.push(first_missing);
                                }
                                let mut local_progress = false;
                                for id in &needed {
                                    if entry.local_hydrated >= MAX_LOCAL_CLOSURE_TXS {
                                        break;
                                    }
                                    if shared_beef.find_tx(id).is_none()
                                        && hydrate_tx_from_local_store(
                                            &ctx_bg,
                                            &mut shared_beef,
                                            id,
                                        )
                                        && shared_beef.find_tx(id).is_some()
                                    {
                                        entry.local_hydrated += 1;
                                        local_progress = true;
                                    }
                                }
                                if local_progress {
                                    continue;
                                }
                                waiting_net.push((entry, needed, reason));
                                break;
                            }
                        }
                    }
                }
                (
                    shared_beef,
                    wave_proven,
                    wave_unproven,
                    wave_yielded,
                    waiting_net,
                )
            })
            .await
        else {
            break;
        };
        shared_beef = next_beef;
        proven_count += wave_proven;
        unflushed_proven += wave_proven;
        unproven_count += wave_unproven;
        if wave_yielded {
            yielded_for_spend = true;
        }

        if unflushed_proven > 0
            && last_dirty_emit.elapsed() >= Duration::from_secs(BRC150_DIRTY_EMIT_SECS)
        {
            unflushed_proven = 0;
            last_dirty_emit = Instant::now();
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

        if yielded_for_spend || waiting_net.is_empty() {
            break;
        }

        let mut frontier: Vec<String> = Vec::new();
        let mut frontier_set: HashSet<String> = HashSet::new();
        let mut next_pending: Vec<PendingBrc150Item> = Vec::with_capacity(waiting_net.len());

        for (mut entry, needed, reason) in waiting_net {
            let unattempted: Vec<String> = needed
                .into_iter()
                .filter(|id| shared_beef.find_tx(id).is_none() && !attempted_net.contains(id))
                .collect();
            if unattempted.is_empty() {
                unproven_count += 1;
                let _ = ctx
                    .store
                    .mark_item_brc150_attempted(&entry.outpoint, &reason, now_ms());
                continue;
            }
            if entry.net_fetches >= MAX_BRC150_PHASE1_NET_FETCHES {
                unproven_count += 1;
                let cap_reason =
                    format!("exceeded {MAX_BRC150_PHASE1_NET_FETCHES} hydration fetches");
                let _ = ctx
                    .store
                    .mark_item_brc150_attempted(&entry.outpoint, &cap_reason, now_ms());
                continue;
            }
            for id in unattempted {
                if frontier_set.contains(&id) {
                    continue;
                }
                if frontier.len() >= MAX_BRC150_WAVE_FRONTIER_TXS
                    || entry.net_fetches >= MAX_BRC150_PHASE1_NET_FETCHES
                {
                    break;
                }
                frontier_set.insert(id.clone());
                frontier.push(id);
                entry.net_fetches += 1;
            }
            next_pending.push(entry);
        }

        pending = next_pending;
        if pending.is_empty() || frontier.is_empty() {
            break;
        }
        if ctx.scheduler.is_spend_active() {
            yielded_for_spend = true;
            break;
        }

        for id in &frontier {
            attempted_net.insert(id.clone());
        }
        total_net_fetches += frontier.len();
        let (found, _missing) = ctx.fetcher.fetch_raw_tx_batch(&frontier).await;
        merge_fetched_sources(ctx, &mut shared_beef, found);
    }

    if !yielded_for_spend && !pending.is_empty() {
        let reason = format!("exceeded {MAX_BRC150_PASS_WAVES} hydration waves");
        for entry in pending {
            unproven_count += 1;
            let _ = ctx
                .store
                .mark_item_brc150_attempted(&entry.outpoint, &reason, now_ms());
        }
    }

    if unflushed_proven > 0 || (had_unattempted && unproven_count > 0) {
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

    if checked > 0 {
        eprintln!(
            "[brc150] pass: checked={checked} proven={proven_count} unproven={unproven_count} hydrating={hydrating_count} waves={waves_run} net_txs={total_net_fetches} yielded={yielded_for_spend}"
        );
    }

    (proven_count, checked, had_unattempted, yielded_for_spend)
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
    if let Ok(Some((kind, bytes))) = ctx.store.get_tx_source_bytes_capped(txid, MAX_BG_BEEF_BYTES) {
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
        for id in unproven.into_iter().chain(missing) {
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
    // When BEEF/BUMP is not required (`!prefer_beef && allow_raw`), fetch raw tx directly
    // (Bitails -> WoC /hex) so lineage walking never stalls behind WoC `/beef` 429s.
    let net_allow_raw = allow_raw && local_raw_fallback.is_none() && beef.find_tx(txid).is_none();
    let fetched = if !prefer_beef && net_allow_raw {
        ctx.fetcher.fetch_raw_tx_direct(txid).await
    } else {
        ctx.fetcher.fetch_tx_source(txid, net_allow_raw).await
    };
    if let Ok(src) = fetched {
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
    verify_brc150_inner_with_cache(
        ctx,
        tip_outpoint,
        expected_origin,
        seed_beef_bytes,
        require_structural_beef,
        None,
    )
    .await
}

async fn verify_brc150_inner_with_cache(
    ctx: &BackgroundContext,
    tip_outpoint: &str,
    expected_origin: Option<&str>,
    seed_beef_bytes: Option<&[u8]>,
    require_structural_beef: bool,
    shared_cache: Option<&mut Beef>,
) -> (Brc150Verdict, Vec<u8>) {
    let mut local_beef = Beef::default();
    let beef: &mut Beef = if let Some(cache) = shared_cache {
        if cache.txs.len() > MAX_LOCAL_CLOSURE_TXS {
            cache.txs.clear();
            cache.bumps.clear();
        }
        cache.atomic_txid = None;
        if let Some(bytes) = seed_beef_bytes.filter(|b| !b.is_empty()) {
            match Beef::from_bytes(bytes) {
                Ok(mut seed) => {
                    // Enforce AtomicBEEF subject binding (`HC-S04-04`) before merging into shared cache.
                    if let Some(ref atomic) = seed.atomic_txid {
                        let Some((tip_txid, _)) = parse_outpoint(tip_outpoint) else {
                            return (
                                Brc150Verdict::Unproven {
                                    reason: "invalid tip outpoint".into(),
                                    missing_txid: None,
                                },
                                Vec::new(),
                            );
                        };
                        if !atomic.trim().eq_ignore_ascii_case(&tip_txid) {
                            return (
                                Brc150Verdict::Unproven {
                                    reason: format!(
                                        "AtomicBEEF subject {atomic} does not match tip txid {tip_txid}"
                                    ),
                                    missing_txid: None,
                                },
                                Vec::new(),
                            );
                        }
                    }
                    seed.atomic_txid = None;
                    cache.merge_beef(seed);
                    cache.link_matching_bumps();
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
            }
        }
        cache
    } else {
        if let Some(bytes) = seed_beef_bytes.filter(|b| !b.is_empty()) {
            match Beef::from_bytes(bytes) {
                Ok(mut b) => {
                    b.link_matching_bumps();
                    local_beef = b;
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
            }
        }
        &mut local_beef
    };

    let mut proven_verdict: Option<Brc150Verdict> = None;
    let mut local_hydrated: usize = 0;
    let mut net_fetched: usize = 0;
    let mut attempted_net: HashSet<String> = HashSet::new();
    let max_phase1_steps = DEFAULT_MAX_HOPS.saturating_mul(4);

    for _step in 0..max_phase1_steps {
        if !require_structural_beef && ctx.scheduler.is_spend_active() {
            return (
                Brc150Verdict::Unproven {
                    reason: "yielded_for_spend".into(),
                    missing_txid: None,
                },
                Vec::new(),
            );
        }
        let verdict = verify_lineage(tip_outpoint, expected_origin, beef, DEFAULT_MAX_HOPS);
        let first_missing = match &verdict {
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

        let mut needed = missing_txids_for_current_hop(
            tip_outpoint,
            beef,
            DEFAULT_MAX_HOPS,
            MAX_BRC150_HOP_PREFETCH_BATCH,
        );
        if needed.is_empty() {
            needed.push(first_missing);
        }

        // Step A: Drain any locally cached SQLite blobs first (microseconds, free of net budget).
        let mut local_progress = false;
        for id in &needed {
            if local_hydrated >= MAX_LOCAL_CLOSURE_TXS {
                break;
            }
            if beef.find_tx(id).is_none()
                && hydrate_tx_from_local_store(ctx, beef, id)
                && beef.find_tx(id).is_some()
            {
                local_hydrated += 1;
                local_progress = true;
            }
        }
        if local_progress {
            continue;
        }

        // Step B: Hydrate remaining missing txids for this hop from network (concurrently when batched).
        let budget_left = MAX_BRC150_PHASE1_NET_FETCHES.saturating_sub(net_fetched);
        if budget_left == 0 {
            return (
                Brc150Verdict::Unproven {
                    reason: format!("exceeded {MAX_BRC150_PHASE1_NET_FETCHES} hydration fetches"),
                    missing_txid: None,
                },
                Vec::new(),
            );
        }
        let batch: Vec<String> = needed
            .into_iter()
            .filter(|id| beef.find_tx(id).is_none() && attempted_net.insert(id.clone()))
            .take(budget_left)
            .collect();
        if batch.is_empty() {
            return (verdict, Vec::new());
        }
        net_fetched += batch.len();

        if batch.len() == 1 {
            if !hydrate_tx_into_beef(ctx, beef, &batch[0], false, true).await {
                return (verdict, Vec::new());
            }
        } else {
            let (found, _) = ctx.fetcher.fetch_raw_tx_batch(&batch).await;
            if found.is_empty() {
                return (verdict, Vec::new());
            }
            merge_fetched_sources(ctx, beef, found);
        }
    }

    let Some(verdict) = proven_verdict else {
        return (
            Brc150Verdict::Unproven {
                reason: format!("exceeded {max_phase1_steps} hydration steps"),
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
    let required = required_lineage_txids(tip_outpoint, beef, DEFAULT_MAX_HOPS);
    let mut attempted_beef: HashSet<String> = HashSet::new();
    let mut attempted_any: HashSet<String> = HashSet::new();
    let mut local_checked: HashSet<String> = HashSet::new();
    let mut net_fetches: usize = 0;
    let net_deadline = Instant::now() + Duration::from_secs(MAX_BRC150_CLOSURE_NET_SECS);
    loop {
        drain_closure_from_local_store(ctx, beef, &required, &mut local_checked);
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
                Ok((found, _)) => merge_fetched_sources(ctx, beef, found),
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
            Ok((found, _)) => merge_fetched_sources(ctx, beef, found),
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
    async fn verify_brc150_proves_tail_output_of_45_input_batch_transfer_locally() {
        let db_path = std::env::temp_dir().join(format!(
            "handcash-brc150-wide-batch-{}-{}.sqlite",
            std::process::id(),
            now_ms()
        ));
        let store = Arc::new(AccountStore::open(&db_path, 2).unwrap());
        let ctx = test_ctx(Arc::clone(&store));
        let ts = now_ms();

        let mut batch_inputs = Vec::new();
        let mut batch_outputs = Vec::new();
        let mut origin_ids = Vec::new();
        for i in 0u8..45 {
            let origin = Transaction {
                version: 1,
                inputs: vec![TxInput {
                    prev_txid: format!("{:02x}", i + 1).repeat(32),
                    prev_vout: 0,
                    unlocking_script: vec![i],
                    sequence: 0xffff_ffff,
                }],
                outputs: vec![TxOutput {
                    satoshis: 1,
                    locking_script: make_ord_script(),
                }],
                lock_time: 0,
            };
            let oid = origin.txid_hex().unwrap();
            store
                .upsert_tx_blob(&oid, "raw_tx", &origin.to_bytes().unwrap(), ts)
                .unwrap();
            batch_inputs.push(TxInput {
                prev_txid: oid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x30, i],
                sequence: 0xffff_ffff,
            });
            batch_outputs.push(TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            });
            origin_ids.push(oid);
        }
        let batch_tx = Transaction {
            version: 1,
            inputs: batch_inputs,
            outputs: batch_outputs,
            lock_time: 0,
        };
        let batch_txid = batch_tx.txid_hex().unwrap();
        store
            .upsert_tx_blob(&batch_txid, "raw_tx", &batch_tx.to_bytes().unwrap(), ts)
            .unwrap();

        let mut shared = Beef::default();
        // Tail output #44 needs all 45 preceding input txs (> old 32-hop limit).
        let (verdict44, _) = verify_brc150_inner_with_cache(
            &ctx,
            &format!("{batch_txid}.44"),
            None,
            None,
            false,
            Some(&mut shared),
        )
        .await;
        assert!(
            matches!(&verdict44, Brc150Verdict::Proven { origin_outpoint, .. } if origin_outpoint == &format!("{}.0", origin_ids[44])),
            "expected vout 44 Proven, got {verdict44:?}"
        );
        // Subsequent item #10 reuses the shared pass cache immediately.
        let (verdict10, _) = verify_brc150_inner_with_cache(
            &ctx,
            &format!("{batch_txid}.10"),
            None,
            None,
            false,
            Some(&mut shared),
        )
        .await;
        assert!(
            matches!(&verdict10, Brc150Verdict::Proven { origin_outpoint, .. } if origin_outpoint == &format!("{}.0", origin_ids[10])),
            "expected vout 10 Proven, got {verdict10:?}"
        );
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

    #[test]
    fn ingest_discovered_address_output_verifies_persists_and_never_resurrects_spent() {
        let tmp = std::env::temp_dir().join(format!("hc-addr-ingest-test-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = AccountStore::open(tmp.join("wallet.sqlite3"), 2).unwrap();
        let sk = handcash_primitives::keys::SecretKeyBytes::from_bytes([0x42u8; 32]).unwrap();
        let addr = sk.p2pkh_address(false).unwrap();
        let expected_script = handcash_bitcoin::signer::address_to_locking_script(&addr).unwrap();
        let wrong_script = vec![0x76, 0xa9, 0x14, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 0x88, 0xac];

        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "11".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput {
                    satoshis: 12_345,
                    locking_script: expected_script.clone(),
                },
                TxOutput {
                    satoshis: 1,
                    locking_script: expected_script.clone(),
                },
                TxOutput {
                    satoshis: 9_999,
                    locking_script: wrong_script,
                },
            ],
            lock_time: 0,
        };
        let raw = tx.to_bytes().unwrap();
        let txid = tx.txid_hex().unwrap();

        // 1. Valid funding output (>1 sat, matching script & value) ingests cleanly.
        assert!(ingest_discovered_address_output(
            &store,
            &addr,
            &expected_script,
            &txid,
            0,
            12_345,
            true,
            TxSourceKind::RawTx,
            &raw,
            1_000,
        )
        .unwrap());
        let bal = store.balance_summary().unwrap();
        assert_eq!(bal.spendable_sats, 12_345);
        assert_eq!(bal.displayed_sats, 12_345);
        let act = store.read_activity_page(None, 10).unwrap();
        assert_eq!(act.rows.len(), 1);
        assert_eq!(act.rows[0].direction, "in");
        assert_eq!(act.rows[0].satoshis, 12_345);
        // Security (HC-S13-04): raw tx with indexer-asserted confirmed=true MUST remain unconfirmed
        // until a verified BUMP is settled.
        assert_eq!(act.rows[0].status, "unconfirmed");
        let due_proofs = store.list_due_proof_requests(10_000, 10).unwrap();
        assert!(due_proofs.iter().any(|p| p.txid == txid));

        // 2. Duplicate scan is a no-op.
        assert!(!ingest_discovered_address_output(
            &store,
            &addr,
            &expected_script,
            &txid,
            0,
            12_345,
            true,
            TxSourceKind::RawTx,
            &raw,
            2_000,
        )
        .unwrap());

        // 3. 1-sat output is skipped (not funding).
        assert!(!ingest_discovered_address_output(
            &store,
            &addr,
            &expected_script,
            &txid,
            1,
            1,
            true,
            TxSourceKind::RawTx,
            &raw,
            2_000,
        )
        .unwrap());

        // 4. Mismatched locking script fails closed.
        assert!(ingest_discovered_address_output(
            &store,
            &addr,
            &expected_script,
            &txid,
            2,
            9_999,
            true,
            TxSourceKind::RawTx,
            &raw,
            2_000,
        )
        .is_err());

        // 5. Spent outpoint is NEVER resurrected by stale indexer data.
        let op = format!("{txid}.0");
        assert!(store.mark_outpoint_spent(&op, Some(&"22".repeat(32)), 3_000).unwrap());
        assert_eq!(store.balance_summary().unwrap().displayed_sats, 0);
        assert!(!ingest_discovered_address_output(
            &store,
            &addr,
            &expected_script,
            &txid,
            0,
            12_345,
            true,
            TxSourceKind::RawTx,
            &raw,
            4_000,
        )
        .unwrap());
        assert_eq!(store.balance_summary().unwrap().displayed_sats, 0);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn recover_legacy_self_peerpay_utxos_recovers_and_signs_pre_fix_self_send() {
        use base64::Engine as _;
        use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use handcash_primitives::keys::{Counterparty, KeyDeriver, SecretKeyBytes};
        use sha2::{Digest, Sha256};

        let tmp = std::env::temp_dir().join(format!(
            "hc-bg-self-peerpay-{}",
            now_ms()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let store = AccountStore::open(tmp.join("w.sqlite3"), 2).unwrap();
        let sk = SecretKeyBytes::from_bytes([0x42u8; 32]).unwrap();
        let deriver = KeyDeriver::new(sk);
        let own_ik = deriver.root_key().public_key_hex().unwrap().to_ascii_lowercase();

        // Simulate the pre-fix `resolve_send_recipient` BRC-29 derivation 1,234 ms before tx_signed.
        let anchor_ts: i64 = 1_796_611_926_748;
        let nonce_ts = anchor_ts - 1_234;
        let nonce = Sha256::digest(format!("handcash-peerpay:{own_ik}:{nonce_ts}").as_bytes());
        let prefix = base64::engine::general_purpose::STANDARD.encode(&nonce[..12]);
        let suffix = base64::engine::general_purpose::STANDARD.encode(&nonce[12..24]);
        let key_id = format!("{prefix} {suffix}");
        let derived_pk = deriver
            .derive_public_key(
                crate::send::BRC29_PROTOCOL,
                &key_id,
                Counterparty::PublicKeyHex(own_ik.clone()),
                false,
            )
            .unwrap();
        let self_script = p2pkh_locking_script_from_pubkey(&derived_pk);
        let change_pk = deriver.root_key().public_key_compressed().unwrap();
        let change_script = p2pkh_locking_script_from_pubkey(&change_pk);

        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "11".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput {
                    satoshis: 5_000,
                    locking_script: change_script.clone(),
                },
                TxOutput {
                    satoshis: 1_000_000,
                    locking_script: self_script.clone(),
                },
            ],
            lock_time: 0,
        };
        let raw = tx.to_bytes().unwrap();
        let txid = tx.txid_hex().unwrap();

        // Commit as an outgoing send where only vout 0 (change) was recorded in utxos.
        store
            .commit_signed_tx(&handcash_storage::CommitSignedTx {
                intent_id: "test-self-peerpay".into(),
                txid: txid.clone(),
                description: "Send 1000000 sats".into(),
                kind: "send".into(),
                net_satoshis: -1_000_106,
                fee_sats: 106,
                counterparty: Some(own_ik.clone()),
                app_origin: None,
                spent_outpoints: vec![],
                new_outputs: vec![handcash_storage::NewOutputSpec {
                    vout: 0,
                    satoshis: 5_000,
                    basket: "default".into(),
                    is_change: true,
                    derivation_json: None,
                    script_bytes: Some(change_script),
                }],
                raw_tx: raw.clone(),
                atomic_beef: raw,
                now_ms: anchor_ts,
            })
            .unwrap();
        assert_eq!(store.balance_summary().unwrap().displayed_sats, 5_000);

        // Recover the missing vout 1 output.
        let rec = recover_legacy_self_peerpay_utxos(&store, &deriver, None, anchor_ts + 5_000, 5_000);
        assert_eq!(rec.imported, 1);
        assert_eq!(rec.imported_sats, 1_000_000);
        assert_eq!(store.balance_summary().unwrap().displayed_sats, 1_005_000);

        // Both the send (out) and receive (in) activity rows must exist for the self-send.
        let act = store.read_activity_page(None, 10).unwrap();
        let tx_rows: Vec<_> = act
            .rows
            .iter()
            .filter(|r| r.txid.as_deref() == Some(txid.as_str()))
            .collect();
        assert_eq!(tx_rows.len(), 2, "self-send must have send + receive rows");
        assert!(tx_rows.iter().any(|r| r.direction == "out" && r.satoshis == -1_000_106));
        assert!(tx_rows.iter().any(|r| r.direction == "in" && r.satoshis == 1_000_000));

        // Verify the recovered UTXO's derivation_json derives the exact signing key for self_script.
        let op = format!("{txid}.1");
        let utxo = store.get_utxos_by_outpoints(std::slice::from_ref(&op)).unwrap().remove(0);
        let signing_sk = crate::send::derive_utxo_signing_key_with_bill_root(&deriver, None, &utxo).unwrap();
        let signing_pk = signing_sk.public_key_compressed().unwrap();
        assert_eq!(p2pkh_locking_script_from_pubkey(&signing_pk), self_script);

        // Second pass is a no-op.
        let rec2 = recover_legacy_self_peerpay_utxos(&store, &deriver, None, anchor_ts + 6_000, 5_000);
        assert_eq!(rec2.imported, 0);

        // Spending the recovered UTXO prevents resurrection.
        assert!(store.mark_outpoint_spent(&op, Some(&"22".repeat(32)), anchor_ts + 7_000).unwrap());
        let rec3 = recover_legacy_self_peerpay_utxos(&store, &deriver, None, anchor_ts + 8_000, 5_000);
        assert_eq!(rec3.imported, 0);
        assert_eq!(store.balance_summary().unwrap().displayed_sats, 5_000);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rejects_unanchored_header_overwrites_forged_reorgs_and_spoofed_address_scan_bumps() {
        use handcash_bitcoin::header::target_from_bits;
        use handcash_primitives::encoding::{double_sha256, encode_hex};

        fn mine_hdr(height: u64, prev: &str, mr: &str, time: u32, bits: u32) -> BlockHeader {
            let target = target_from_bits(bits).unwrap();
            let mut h = BlockHeader {
                height,
                hash: String::new(),
                version: 1,
                previous_hash: prev.to_string(),
                merkle_root: mr.to_string(),
                time,
                bits,
                nonce: 0,
            };
            for nonce in 0..u32::MAX {
                h.nonce = nonce;
                let b = h.serialize_80().unwrap();
                let mut hash_be = double_sha256(&b);
                hash_be.reverse();
                if hash_be <= target {
                    h.hash = encode_hex(&hash_be);
                    return h;
                }
            }
            panic!("failed to mine");
        }

        let tmp = std::env::temp_dir().join(format!("hc-reorg-guard-test-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = AccountStore::open(tmp.join("w.sqlite3"), 2).unwrap();
        let base_t = 1_700_000_000u32;
        let test_limit = [0xffu8; 32];

        let h100 = mine_hdr(100, &"00".repeat(32), &"11".repeat(32), base_t, 0x207f_ffff);
        let h101 = mine_hdr(101, &h100.hash, &"22".repeat(32), base_t + 600, 0x207f_ffff);
        store.put_verified_header(&header_to_row(&h100), 1_000).unwrap();
        store.put_verified_header(&header_to_row(&h101), 1_000).unwrap();

        // 1. Unanchored overwrite at height 101 MUST be refused (no INSERT OR REPLACE).
        let alt_101 = mine_hdr(101, &h100.hash, &"33".repeat(32), base_t + 601, 0x207f_ffff);
        assert!(store.put_verified_header(&header_to_row(&alt_101), 2_000).is_err());
        assert_eq!(store.get_header(101).unwrap().unwrap().hash, h101.hash);

        // 2. Broken previous_hash link at height 102 MUST be refused.
        let unlinked_102 = mine_hdr(102, &"ff".repeat(32), &"44".repeat(32), base_t + 1200, 0x207f_ffff);
        assert!(store.put_verified_header(&header_to_row(&unlinked_102), 2_000).is_err());

        // 3. Equal-work competing branch (1 block at 101) MUST be rejected by apply_verified_reorg_branch.
        assert!(apply_verified_reorg_branch_with_limit(
            &store,
            Network::Mainnet,
            100,
            std::slice::from_ref(&alt_101),
            test_limit,
            Some(base_t as u64 + 3600),
            2_000,
        )
        .is_err());

        // 4. Strictly heavier contiguous anchored branch (101' + 102') succeeds atomically.
        let alt_102 = mine_hdr(102, &alt_101.hash, &"55".repeat(32), base_t + 1200, 0x207f_ffff);
        apply_verified_reorg_branch_with_limit(
            &store,
            Network::Mainnet,
            100,
            &[alt_101.clone(), alt_102.clone()],
            test_limit,
            Some(base_t as u64 + 3600),
            3_000,
        )
        .unwrap();
        assert_eq!(store.get_header(101).unwrap().unwrap().hash, alt_101.hash);
        assert_eq!(store.get_header(102).unwrap().unwrap().hash, alt_102.hash);

        // 5. Spoofed BEEF BUMP on address-scan ingest MUST fail closed (HC-S13-04).
        let sk = handcash_primitives::keys::SecretKeyBytes::from_bytes([0x42u8; 32]).unwrap();
        let addr = sk.p2pkh_address(false).unwrap();
        let expected_script = handcash_bitcoin::signer::address_to_locking_script(&addr).unwrap();
        let forged_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 99_999,
                locking_script: expected_script.clone(),
            }],
            lock_time: 0,
        };
        let forged_txid = forged_tx.txid_hex().unwrap();
        let forged_beef = make_single_tx_beef(&forged_tx, 0); // Spoofs height 0 (genesis)!
        assert!(ingest_discovered_address_output(
            &store,
            &addr,
            &expected_script,
            &forged_txid,
            0,
            99_999,
            true,
            TxSourceKind::Beef,
            &forged_beef,
            4_000,
        )
        .is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bsv_receive_derivation_persists_on_ingested_address_output() {
        let tmp = std::env::temp_dir().join(format!("hc_bsv_recv_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = AccountStore::open(tmp.join("wallet.sqlite"), 3).unwrap();

        let root_sk = handcash_primitives::keys::SecretKeyBytes::from_bytes([0x33u8; 32]).unwrap();
        let deriver = handcash_primitives::keys::KeyDeriver::new(root_sk);
        let child = deriver
            .derive_private_key(
                BSV_RECEIVE_PROTOCOL,
                "2",
                handcash_primitives::keys::Counterparty::SelfParty,
            )
            .unwrap();
        let addr = child.p2pkh_address(false).unwrap();
        let script = handcash_bitcoin::signer::address_to_locking_script(&addr).unwrap();
        let deriv = bsv_receive_derivation_json(2);
        let parsed: serde_json::Value = serde_json::from_str(&deriv).unwrap();
        assert_eq!(parsed["protocolID"], serde_json::json!([2, "bsv receive address"]));
        assert_eq!(parsed["keyID"], serde_json::json!("2"));
        assert_eq!(parsed["counterparty"], serde_json::json!("self"));

        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "bb".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 12_345,
                locking_script: script.clone(),
            }],
            lock_time: 0,
        };
        let txid = tx.txid_hex().unwrap();
        let raw = tx.to_bytes().unwrap();

        let inserted = ingest_discovered_address_output_with_derivation(
            &store,
            &addr,
            &script,
            &txid,
            0,
            12_345,
            false,
            TxSourceKind::RawTx,
            &raw,
            Some(deriv.clone()),
            5_000,
        )
        .unwrap();
        assert!(inserted);

        let utxos = store.list_spendable_funding_utxos().unwrap();
        assert_eq!(utxos.len(), 1);
        assert_eq!(utxos[0].satoshis, 12_345);
        assert_eq!(utxos[0].derivation_json.as_deref(), Some(deriv.as_str()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn beef_ingest_failure_falls_back_to_unconfirmed_raw_tx_and_enqueues_proof() {
        let tmp = std::env::temp_dir().join(format!(
            "hc-bg-beef-fallback-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let store = AccountStore::open(&tmp.join("w.sqlite3"), 2).unwrap();
        let root = handcash_primitives::keys::SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
        let addr = root.p2pkh_address(false).unwrap();
        let script = handcash_bitcoin::signer::address_to_locking_script(&addr).unwrap();

        // Build a BEEF with an unverified parent (no BUMP / no parent body), which fails strict
        // verify_beef_spv_in_store. Fallback must still verify txid/script/sats and record as
        // unconfirmed with a queued proof request (never mined).
        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "cc".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 213_068,
                locking_script: script.clone(),
            }],
            lock_time: 0,
        };
        let txid = tx.txid_hex().unwrap();
        let mut beef = Beef::default();
        beef.merge_raw_tx(&tx.to_bytes().unwrap()).unwrap();
        let beef_bytes = beef.to_bytes().unwrap();

        let inserted = ingest_discovered_address_output_with_fallback(
            &store,
            &addr,
            &script,
            &txid,
            0,
            213_068,
            TxSourceKind::Beef,
            &beef_bytes,
            None,
            9_000,
        )
        .unwrap();
        assert!(inserted);

        let utxos = store.list_spendable_funding_utxos().unwrap();
        assert_eq!(utxos.len(), 1);
        assert_eq!(utxos[0].txid, txid);
        assert_eq!(utxos[0].satoshis, 213_068);
        // Proof request queued; tx is NOT falsely marked mined (`HC-S13-04`).
        let pending = store.list_due_proof_requests(9_001, 10).unwrap();
        assert!(pending.iter().any(|p| p.txid == txid));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rejection_terminal_stops_permanent_and_exhausted_policy_retries() {
        let tmp = std::env::temp_dir().join(format!(
            "hc-bg-reject-terminal-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let store = AccountStore::open(&tmp.join("w.sqlite3"), 2).unwrap();
        let txid = "aa".repeat(32);

        // Definite consensus/script rejection is terminal immediately.
        assert!(should_mark_rejection_terminal(
            &store,
            &txid,
            "TX_INVALID (31): Script failed an OP_EQUALVERIFY operation",
            None,
            &[],
            Some(0),
        ));
        // Policy/fee rejection never terminates into a split-brain state; it slows to capped backoff.
        assert!(!should_mark_rejection_terminal(
            &store,
            &txid,
            "mempool min fee not met",
            None,
            &[],
            Some(0),
        ));
        assert!(!should_mark_rejection_terminal(
            &store,
            &txid,
            "mempool min fee not met",
            None,
            &[],
            Some(MAX_POLICY_REJECTION_RETRIES),
        ));
        assert!(policy_rejection_backoff_ms(0) < POLICY_RETRY_CAP_MS);
        assert_eq!(policy_rejection_backoff_ms(MAX_POLICY_REJECTION_RETRIES), POLICY_RETRY_CAP_MS);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn find_local_mined_double_spend_catches_legacy_raw_tx_against_mined_spender() {
        use base64::Engine;
        let tmp = std::env::temp_dir().join(format!(
            "hc-bg-local-ds-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let store = AccountStore::open(&tmp.join("w.sqlite3"), 2).unwrap();

        let parent_txid = "11".repeat(32);
        let mined_spender = "22".repeat(32);
        let legacy_tx = Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: parent_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1_000,
                locking_script: vec![0x6a],
            }],
            lock_time: 0,
        };
        let legacy_raw = legacy_tx.to_bytes().unwrap();
        let legacy_txid = legacy_tx.txid_hex().unwrap();
        let raw_b64 = base64::engine::general_purpose::STANDARD.encode(&legacy_raw);

        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "provenTxs": [{ "provenTxId": 1, "txid": mined_spender, "height": 961905 }],
                "transactions": [
                    { "transactionId": 1, "txid": parent_txid, "status": "completed", "satoshis": 1100, "provenTxId": 1 },
                    { "transactionId": 2, "txid": mined_spender, "status": "completed", "isOutgoing": true, "satoshis": -100, "provenTxId": 1 },
                    { "transactionId": 3, "txid": legacy_txid, "status": "unproven", "isOutgoing": true, "satoshis": -100, "rawTx": raw_b64 }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 1100, "basketId": 1, "spendable": false, "spentBy": 2 }
                ]
            }
        });
        handcash_storage::import_brc38_json(&store, &doc.to_string(), 1_000).unwrap();

        let conflict = find_local_mined_double_spend(&store, &legacy_txid);
        assert_eq!(conflict, Some((format!("{parent_txid}.0"), mined_spender)));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn detect_and_void_double_spent_ancestors_voids_child_and_restores_live_input() {
        let tmp = std::env::temp_dir().join(format!(
            "hc-bg-anc-ds-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let store = Arc::new(AccountStore::open(&tmp.join("w.sqlite3"), 2).unwrap());
        let now = 10_000i64;

        // Build a dead unproven ancestor spending mined_parent.0 (already spent by mined_winner),
        // plus a child sweep combining dead_anc.0 with a live confirmed UTXO (live_parent.0).
        let mined_parent = "11".repeat(32);
        let mined_winner = "22".repeat(32);
        let live_parent = "33".repeat(32);

        let dead_anc = Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: mined_parent.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                handcash_bitcoin::tx::TxOutput { satoshis: 500, locking_script: vec![0x51] },
                handcash_bitcoin::tx::TxOutput { satoshis: 60_000, locking_script: vec![0x51] },
            ],
            lock_time: 0,
        };
        let dead_anc_txid = dead_anc.txid_hex().unwrap();
        let dead_anc_raw = dead_anc.to_bytes().unwrap();

        let child = Transaction {
            version: 1,
            inputs: vec![
                handcash_bitcoin::tx::TxInput {
                    prev_txid: dead_anc_txid.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x51],
                    sequence: 0xffff_ffff,
                },
                handcash_bitcoin::tx::TxInput {
                    prev_txid: live_parent.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x51],
                    sequence: 0xffff_ffff,
                },
            ],
            outputs: vec![handcash_bitcoin::tx::TxOutput { satoshis: 100_000, locking_script: vec![0x51] }],
            lock_time: 0,
        };
        let child_txid = child.txid_hex().unwrap();
        let child_raw = child.to_bytes().unwrap();

        let mut beef = Beef::default();
        beef.atomic_txid = Some(child_txid.clone());
        beef.merge_raw_tx(&dead_anc_raw).unwrap();
        beef.merge_raw_tx(&child_raw).unwrap();
        let beef_bytes = beef.to_atomic_bytes(&child_txid).unwrap();

        // Seed DB: mined_winner spends mined_parent.0; dead_anc.1 sits spendable; child spends dead_anc.0 + live_parent.0.
        let dead_anc_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &dead_anc_raw);
        let child_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &child_raw);
        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "provenTxs": [{ "provenTxId": 1, "txid": mined_winner, "height": 961026 }],
                "transactions": [
                    { "transactionId": 1, "txid": mined_parent, "status": "completed", "satoshis": 61000, "provenTxId": 1 },
                    { "transactionId": 2, "txid": mined_winner, "status": "completed", "isOutgoing": true, "satoshis": -100, "provenTxId": 1 },
                    { "transactionId": 3, "txid": live_parent, "status": "completed", "satoshis": 100000, "provenTxId": 1 },
                    { "transactionId": 4, "txid": dead_anc_txid, "status": "unproven", "isOutgoing": true, "satoshis": 60500, "rawTx": dead_anc_b64 },
                    { "transactionId": 5, "txid": child_txid, "status": "sending", "isOutgoing": true, "satoshis": -500, "rawTx": child_b64 }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 61000, "basketId": 1, "spendable": false, "spentBy": 2 },
                    { "outputId": 2, "transactionId": 3, "vout": 0, "satoshis": 100000, "basketId": 1, "spendable": false, "spentBy": 5, "change": true },
                    { "outputId": 3, "transactionId": 4, "vout": 0, "satoshis": 500, "basketId": 1, "spendable": false, "spentBy": 5, "change": true },
                    { "outputId": 4, "transactionId": 4, "vout": 1, "satoshis": 60000, "basketId": 1, "spendable": true, "change": true },
                    { "outputId": 5, "transactionId": 5, "vout": 0, "satoshis": 100000, "basketId": 1, "spendable": true, "change": true }
                ]
            }
        });
        handcash_storage::import_brc38_json(&store, &doc.to_string(), now).unwrap();

        let ctx = test_ctx(store.clone());

        let res = detect_and_void_double_spent_ancestors(&ctx, &child_txid, &beef_bytes, false, now + 10).await;
        assert!(res.is_some(), "expected child to be voided due to double-spent ancestor");

        let statuses = store
            .list_tx_statuses_and_reasons(&[dead_anc_txid.clone(), child_txid.clone()])
            .unwrap();
        assert_eq!(statuses[&dead_anc_txid].0, "invalidated");
        assert_eq!(statuses[&child_txid].0, "invalidated");

        // Live input restored to spendable; dead_anc.1 quarantined so it cannot be spent.
        let spendable = store.list_spendable_funding_utxos().unwrap();
        assert_eq!(spendable.len(), 1);
        assert_eq!(spendable[0].outpoint, format!("{live_parent}.0"));
        assert_eq!(spendable[0].satoshis, 100_000);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn load_outbox_payload_capped_falls_back_to_raw_or_marks_oversized() {
        let tmp = std::env::temp_dir().join(format!("hc-outbox-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = Arc::new(AccountStore::open(&tmp.join("acc.sqlite"), 2).unwrap());
        let now = now_ms();

        let tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 5_000,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let txid = tx.txid_hex().unwrap();
        let raw_bytes = tx.to_bytes().unwrap();
        let raw_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &raw_bytes);
        let big_beef = vec![0x42u8; 2048];
        let big_beef_hash = store.put_blob("beef", &big_beef, now).unwrap();
        let unknown_txid = "ee".repeat(32);

        // 1. Under cap -> returns Beef directly.
        assert_eq!(
            load_outbox_payload_capped(&store, &big_beef_hash, Some(&txid), 4096),
            OutboxPayload::Beef(big_beef.clone())
        );

        // 2. Over cap with no raw tx row -> returns Oversized(len).
        assert_eq!(
            load_outbox_payload_capped(&store, &big_beef_hash, Some(&unknown_txid), 512),
            OutboxPayload::Oversized(2048)
        );

        // 3. Over cap with raw_blob_hash present -> returns RawFallbackBeef wrapping the subject tx.
        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "transactions": [
                    { "transactionId": 1, "txid": txid, "status": "sending", "isOutgoing": true, "satoshis": -5000, "rawTx": raw_b64 }
                ]
            }
        });
        handcash_storage::import_brc38_json(&store, &doc.to_string(), now).unwrap();
        match load_outbox_payload_capped(&store, &big_beef_hash, Some(&txid), 512) {
            OutboxPayload::RawFallbackBeef(atomic) => {
                let parsed = Beef::from_bytes(&atomic).unwrap();
                assert!(parsed.find_tx(&txid).is_some());
            }
            other => panic!("expected RawFallbackBeef, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn run_landing_status_pass_marks_activity_dirty_immediately_on_seen_descendant() {
        let tmp = std::env::temp_dir().join(format!("hc-landing-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = Arc::new(AccountStore::open(&tmp.join("acc.sqlite"), 2).unwrap());
        let now = now_ms();

        let parent = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "ab".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1_000,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let parent_txid = parent.txid_hex().unwrap();
        let parent_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            &parent.to_bytes().unwrap(),
        );
        let child = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: parent_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 500,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let child_txid = child.txid_hex().unwrap();
        let child_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            &child.to_bytes().unwrap(),
        );

        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": parent_txid, "status": "sending", "isOutgoing": true, "satoshis": -1000, "rawTx": parent_b64 },
                    { "transactionId": 2, "txid": child_txid, "status": "unproven", "isOutgoing": true, "satoshis": -500, "rawTx": child_b64 }
                ],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 1000, "basketId": 1, "spendable": false, "spentBy": 2, "change": true }
                ]
            }
        });
        handcash_storage::import_brc38_json(&store, &doc.to_string(), now).unwrap();
        store
            .update_tx_status_with_arc(&parent_txid, "accepted", Some("STORED"), now)
            .unwrap();
        store
            .update_tx_status_with_arc(&child_txid, "mined", None, now)
            .unwrap();

        let ctx = test_ctx(store.clone());
        let patches = Arc::new(Mutex::new(Vec::new()));
        let patches_clone = Arc::clone(&patches);
        ctx.projector.set_push_handler(move |patch| {
            patches_clone.lock().unwrap().push(patch);
        });
        ctx.projector.spawn_flusher(&tokio::runtime::Handle::current());

        let summary = run_landing_status_pass(&ctx).await;
        assert_eq!(summary.txs_seen, 1);

        let statuses = store
            .list_tx_statuses_and_reasons(&[parent_txid.clone()])
            .unwrap();
        assert_eq!(statuses[&parent_txid].0, "seen");

        tokio::time::sleep(Duration::from_millis(80)).await;
        let captured = patches.lock().unwrap();
        assert!(!captured.is_empty(), "expected immediate DirtySlices push on landing transition");
        assert!(captured[0].dirty.activity);
        assert!(captured[0].dirty.sync);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
