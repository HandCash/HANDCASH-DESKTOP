// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Compile-time-safe spend pipeline eliminating the `missing sourceTransaction`
//! and `abort-after-sign` failure classes by construction.
//!
//! State transitions:
//!   `DraftPlan` (UTXO reservation held, auto-released on failure/drop)
//!     -> `HydratedPlan` (100% of input txids resolved to validated source bytes)
//!     -> `VerifiedPlan` (holding freshness + certainty verified)
//!     -> `SignedTx` (committed atomically in SQLite; NO `.abort()` method exists)

use crate::layers::HoldingFreshness;
use handcash_bitcoin::beef::{verify_beef_spv, Beef, VerifiedBeef};
use handcash_bitcoin::bump::Bump;
use handcash_bitcoin::header::{
    checkpoints_for_network, verify_checkpoint_consistency, BlockHeader, HeaderChainView, Network,
};
use handcash_net::{ChainFetcher, TxSourceKind};
use handcash_storage::{AccountStore, CommitSignedTx, NewOutputSpec, StorageError, UtxoRecord};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

const MAX_LOCAL_BEEF_UPGRADE_STEPS: usize = 128;
const MAX_LOCAL_BEEF_UPGRADE_TXS: usize = 128;
const MAX_LOCAL_BEEF_UPGRADE_BYTES: usize = 4 * 1024 * 1024;
const MAX_HYDRATE_BEEF_BYTES: usize = 16 * 1024 * 1024;
const NETWORK_UPGRADE_BUDGET: Duration = Duration::from_millis(3_000);
const FRESH_TX_SKIP_MS: i64 = 15_000;
const BLOAT_UPGRADE_THRESHOLD_BYTES: usize = 32 * 1024;
const MAX_NETWORK_UPGRADE_PROBES: usize = 8;
const NETWORK_UPGRADE_WAVE: usize = 4;

/// Attach any locally stored BUMPs or proven BEEFs from SQLite onto `beef` for `roots`
/// and their unproven ancestors, so subsequent `to_atomic_bytes` prunes mined subtrees
/// with zero network calls.
pub fn upgrade_beef_from_local_store(
    store: &AccountStore,
    beef: &mut Beef,
    roots: &[String],
) -> bool {
    beef.link_matching_bumps();
    let mut checked: HashSet<String> = HashSet::new();
    let mut any_upgraded = false;
    let mut merged_missing_txs = 0usize;
    let mut merged_missing_bytes = 0usize;

    for _ in 0..MAX_LOCAL_BEEF_UPGRADE_STEPS {
        let (unproven, missing) = beef.closure_unproven_and_missing(roots);
        let mut changed = false;

        for id in unproven {
            if !checked.insert(id.clone()) {
                continue;
            }
            if let Ok(Some(bump_bytes)) = store.get_tx_bump_bytes(&id) {
                if let Ok(bump) = Bump::from_bytes(&bump_bytes) {
                    beef.bumps.push(bump);
                    beef.link_matching_bumps();
                    if beef.has_matching_bump(&id) {
                        any_upgraded = true;
                        changed = true;
                        break;
                    }
                }
            }
            if let Ok(Some((kind, bytes))) =
                store.get_tx_source_bytes_capped(&id, MAX_HYDRATE_BEEF_BYTES)
            {
                if kind == "beef" {
                    if let Ok(mut parsed) = Beef::from_bytes(&bytes) {
                        parsed.link_matching_bumps();
                        if parsed.has_matching_bump(&id) {
                            if let Ok(compact) = parsed.to_atomic_bytes(&id) {
                                if let Ok(slim) = Beef::from_bytes(&compact) {
                                    beef.merge_beef(slim);
                                } else {
                                    beef.merge_beef(parsed);
                                }
                            } else {
                                beef.merge_beef(parsed);
                            }
                            if beef.has_matching_bump(&id) {
                                any_upgraded = true;
                                changed = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
        if changed {
            continue;
        }

        for id in missing {
            if beef.txs.len() >= MAX_LOCAL_BEEF_UPGRADE_TXS
                || merged_missing_txs >= MAX_LOCAL_BEEF_UPGRADE_TXS
                || merged_missing_bytes >= MAX_LOCAL_BEEF_UPGRADE_BYTES
            {
                break;
            }
            if !checked.insert(id.clone()) {
                continue;
            }
            let remaining_bytes = MAX_LOCAL_BEEF_UPGRADE_BYTES.saturating_sub(merged_missing_bytes);
            let mut added = false;
            if let Ok(Some((kind, bytes))) =
                store.get_tx_source_bytes_capped(&id, remaining_bytes)
            {
                if kind == "beef" {
                    if let Ok(mut parsed) = Beef::from_bytes(&bytes) {
                        parsed.link_matching_bumps();
                        if parsed.find_tx(&id).is_some() {
                            let candidate = if parsed.has_matching_bump(&id) {
                                parsed
                                    .to_atomic_bytes(&id)
                                    .ok()
                                    .and_then(|compact| Beef::from_bytes(&compact).ok())
                                    .unwrap_or(parsed)
                            } else {
                                parsed
                            };
                            if candidate.has_matching_bump(&id)
                                || beef.txs.len().saturating_add(candidate.txs.len())
                                    <= MAX_LOCAL_BEEF_UPGRADE_TXS
                            {
                                merged_missing_txs = merged_missing_txs.saturating_add(candidate.txs.len().max(1));
                                merged_missing_bytes = merged_missing_bytes.saturating_add(bytes.len());
                                beef.merge_beef(candidate);
                                added = true;
                            }
                        }
                    }
                } else if beef.merge_raw_tx(&bytes).is_ok() {
                    merged_missing_txs = merged_missing_txs.saturating_add(1);
                    merged_missing_bytes = merged_missing_bytes.saturating_add(bytes.len());
                    added = true;
                }
            }
            if !added {
                if let Ok(Some(raw)) = store.get_tx_raw_bytes(&id) {
                    if raw.len() <= remaining_bytes && beef.merge_raw_tx(&raw).is_ok() {
                        merged_missing_txs = merged_missing_txs.saturating_add(1);
                        merged_missing_bytes = merged_missing_bytes.saturating_add(raw.len());
                        added = true;
                    }
                }
            }
            if let Ok(Some(bump_bytes)) = store.get_tx_bump_bytes(&id) {
                if let Ok(bump) = Bump::from_bytes(&bump_bytes) {
                    beef.bumps.push(bump);
                    beef.link_matching_bumps();
                    added = true;
                }
            }
            if added {
                any_upgraded = true;
                changed = true;
            }
        }

        if !changed {
            break;
        }
    }

    any_upgraded
}

fn bfs_unproven_txids(beef: &Beef, roots: &[String]) -> Vec<String> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = roots
        .iter()
        .map(|r| r.trim().to_ascii_lowercase())
        .filter(|r| !r.is_empty())
        .collect();
    let mut out = Vec::new();
    while let Some(cur) = queue.pop_front() {
        if !visited.insert(cur.clone()) {
            continue;
        }
        if beef.has_matching_bump(&cur) {
            continue;
        }
        let Some(entry) = beef.txs.get(&cur) else {
            continue;
        };
        if entry.is_txid_only {
            continue;
        }
        out.push(cur.clone());
        if let Some(tx) = entry.tx.as_ref() {
            for inp in &tx.inputs {
                let prev = inp.prev_txid.trim().to_ascii_lowercase();
                if !visited.contains(&prev) {
                    queue.push_back(prev);
                }
            }
        }
    }
    out
}

/// Bounded, top-down BEEF-only network upgrade pass: probes unproven ancestors
/// (shallowest first so proving a mined parent prunes its entire subtree in one fetch)
/// and persists compact proven BEEFs back to SQLite.
pub async fn upgrade_unproven_beef_from_network(
    store: &AccountStore,
    fetcher: &ChainFetcher,
    beef: &mut Beef,
    roots: &[String],
    now_ms: i64,
) -> bool {
    let initial_unproven = bfs_unproven_txids(beef, roots);
    if initial_unproven.is_empty() {
        return false;
    }
    let is_bloated = initial_unproven.len() > 2
        || if roots.len() == 1 {
            beef.to_atomic_bytes(&roots[0]).map(|b| b.len()).unwrap_or(0)
        } else {
            beef.to_bytes().map(|b| b.len()).unwrap_or(0)
        } > BLOAT_UPGRADE_THRESHOLD_BYTES;
    let meta_map = store
        .list_tx_funding_meta(&initial_unproven)
        .unwrap_or_default();

    let mut probed: HashSet<String> = HashSet::new();
    let mut total_probes = 0usize;
    let mut any_upgraded = false;

    let _ = tokio::time::timeout(NETWORK_UPGRADE_BUDGET, async {
        while total_probes < MAX_NETWORK_UPGRADE_PROBES {
            let unproven = bfs_unproven_txids(beef, roots);
            if unproven.is_empty() {
                break;
            }
            let mut wave: Vec<String> = Vec::with_capacity(NETWORK_UPGRADE_WAVE);
            for id in unproven {
                if wave.len() >= NETWORK_UPGRADE_WAVE
                    || total_probes + wave.len() >= MAX_NETWORK_UPGRADE_PROBES
                {
                    break;
                }
                if probed.contains(&id) {
                    continue;
                }
                let eligible = is_bloated
                    || meta_map
                        .get(&id)
                        .is_none_or(|m| now_ms.saturating_sub(m.created_at_ms) >= FRESH_TX_SKIP_MS);
                if !eligible {
                    continue;
                }
                probed.insert(id.clone());
                wave.push(id);
            }
            if wave.is_empty() {
                break;
            }
            total_probes += wave.len();
            let (fetched, _missing) = fetcher.fetch_batch(&wave, false).await;
            for (id, src) in fetched {
                if src.kind != TxSourceKind::Beef {
                    continue;
                }
                if let Ok(mut parsed) = Beef::from_bytes(&src.bytes) {
                    parsed.link_matching_bumps();
                    if parsed.has_matching_bump(&id) {
                        if let Ok(compact) = parsed.to_atomic_bytes(&id) {
                            let _ = store.upsert_tx_blob(&id, "beef", &compact, now_ms);
                            if let Ok(slim) = Beef::from_bytes(&compact) {
                                beef.merge_beef(slim);
                            } else {
                                beef.merge_beef(parsed);
                            }
                        } else {
                            beef.merge_beef(parsed);
                        }
                        any_upgraded = true;
                    }
                }
            }
        }
    })
    .await;

    any_upgraded
}

/// Result of locally validating a transaction's unproven ancestry against SQLite status,
/// structural rules, and P2PKH signature verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeefValidationError {
    RejectedAncestor {
        txid: String,
        status: String,
        reason: String,
    },
    InvalidTransaction {
        txid: String,
        reason: String,
    },
}

impl fmt::Display for BeefValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RejectedAncestor { txid, status, reason } => {
                let short = &txid[..txid.len().min(12)];
                write!(f, "Rejected/invalidated ancestor {short} ({status}): {reason}")
            }
            Self::InvalidTransaction { txid, reason } => {
                let short = &txid[..txid.len().min(12)];
                write!(f, "Invalid unproven transaction {short}: {reason}")
            }
        }
    }
}

impl std::error::Error for BeefValidationError {}

fn is_standard_p2pkh_script(script: &[u8]) -> bool {
    script.len() == 25
        && script[0] == 0x76
        && script[1] == 0xa9
        && script[2] == 0x14
        && script[23] == 0x88
        && script[24] == 0xac
}

/// True when a network rejection verdict represents a confirmed double-spend rather than
/// a policy/node rejection or transient error (HC-S12-01: explicit codes/proofs only).
pub fn is_confirmed_double_spend_rejection(
    reason: &str,
    conflict_txid: Option<&str>,
    conflict_outpoints: &[String],
) -> bool {
    let has_conflict_tx = conflict_txid
        .map(str::trim)
        .is_some_and(|c| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit()));
    if has_conflict_tx || !conflict_outpoints.is_empty() {
        return true;
    }
    handcash_net::is_explicit_double_spend_reason(reason)
}

fn status_is_rejected_ancestor(status: &str, reason: Option<&str>) -> bool {
    let st = status.trim().to_ascii_lowercase();
    if matches!(st.as_str(), "invalidated" | "abandoned") {
        return true;
    }
    if matches!(st.as_str(), "proven_rejected" | "rejected") {
        return !reason.is_some_and(|r| {
            handcash_net::is_transient_arcade_reason(r)
                || handcash_net::is_insufficient_fee_reason(r)
        });
    }
    false
}

/// Anchored header view combining hardcoded network checkpoints, optional freshly fetched
/// cross-source verified headers, and local SQLite `block_headers` (verifying `BSV_POW_LIMIT`,
/// timestamp bounds, checkpoint consistency, and stored `previous_hash` linkage on read).
pub struct StoreHeaderChain<'a> {
    store: &'a AccountStore,
    network: Network,
    overlay: HashMap<u64, BlockHeader>,
}

impl<'a> StoreHeaderChain<'a> {
    pub fn new(store: &'a AccountStore, network: Network) -> Self {
        Self {
            store,
            network,
            overlay: HashMap::new(),
        }
    }

    pub fn with_overlay(
        store: &'a AccountStore,
        network: Network,
        overlay: HashMap<u64, BlockHeader>,
    ) -> Self {
        Self {
            store,
            network,
            overlay,
        }
    }

    fn check_header(&self, header: BlockHeader) -> Option<BlockHeader> {
        if !header.self_proving() {
            return None;
        }
        if verify_checkpoint_consistency(&header, self.network).is_err() {
            return None;
        }
        // If the parent height is stored locally, enforce previous_hash linkage.
        if header.height > 0 {
            if let Ok(Some(parent)) = self.store.get_header(header.height - 1) {
                if !parent.hash.eq_ignore_ascii_case(&header.previous_hash) {
                    return None;
                }
            }
        }
        Some(header)
    }
}

impl HeaderChainView for StoreHeaderChain<'_> {
    fn verified_header(&self, height: u64) -> Option<BlockHeader> {
        for cp in checkpoints_for_network(self.network) {
            if cp.height == height {
                return Some(cp);
            }
        }
        if let Some(h) = self.overlay.get(&height) {
            if let Some(verified) = self.check_header(h.clone()) {
                return Some(verified);
            }
        }
        let row = self.store.get_header(height).ok()??;
        let header = BlockHeader {
            height: row.height,
            hash: row.hash,
            version: row.version,
            previous_hash: row.previous_hash,
            merkle_root: row.merkle_root,
            time: row.time,
            bits: row.bits,
            nonce: row.nonce,
        };
        self.check_header(header)
    }
}

fn check_rejected_ancestors_in_store(
    store: &AccountStore,
    beef: &Beef,
    root_txids: &[String],
) -> Result<(), BeefValidationError> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = root_txids
        .iter()
        .map(|r| r.trim().to_ascii_lowercase())
        .filter(|r| !r.is_empty())
        .collect();
    let mut status_check_ids: BTreeSet<String> = BTreeSet::new();

    while let Some(cur) = queue.pop_front() {
        if !visited.insert(cur.clone()) {
            continue;
        }
        status_check_ids.insert(cur.clone());
        if let Some(tx) = beef.find_tx(&cur) {
            for inp in &tx.inputs {
                let prev = inp.prev_txid.trim().to_ascii_lowercase();
                if !prev.is_empty() {
                    status_check_ids.insert(prev.clone());
                    if !visited.contains(&prev) {
                        queue.push_back(prev);
                    }
                }
            }
        }
    }

    if !status_check_ids.is_empty() {
        let id_vec: Vec<String> = status_check_ids.into_iter().collect();
        if let Ok(statuses) = store.list_tx_statuses_and_reasons(&id_vec) {
            for tid in &id_vec {
                if let Some((st, reason)) = statuses.get(tid) {
                    if status_is_rejected_ancestor(st, reason.as_deref()) {
                        return Err(BeefValidationError::RejectedAncestor {
                            txid: tid.clone(),
                            status: st.clone(),
                            reason: reason
                                .clone()
                                .filter(|r| !r.trim().is_empty())
                                .unwrap_or_else(|| "rejected or invalidated transaction".into()),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

/// Unified engine-level SPV verification gate routing through [`handcash_bitcoin::verify_beef_spv`]
/// plus SQLite rejected-ancestor checks.
///
/// Enforces AtomicBEEF subject binding (never `HashMap` iteration order), complete ancestry
/// (zero missing bodies or `txid_only` stubs), full BUMP Merkle-root recomputation against
/// verified best-chain headers, BRC-67 finality, value conservation, and strict BIP-143
/// `SIGHASH_FORKID` P2PKH verification.
pub fn verify_beef_spv_in_store(
    store: &AccountStore,
    beef: &Beef,
    subject_txid: Option<&str>,
    network: Network,
    extra_headers: HashMap<u64, BlockHeader>,
) -> Result<VerifiedBeef, BeefValidationError> {
    let header_chain = StoreHeaderChain::with_overlay(store, network, extra_headers);
    let verified = verify_beef_spv(beef, subject_txid, &header_chain).map_err(|e| {
        BeefValidationError::InvalidTransaction {
            txid: subject_txid
                .map(|s| s.trim().to_ascii_lowercase())
                .or_else(|| beef.atomic_txid.clone())
                .unwrap_or_default(),
            reason: e.to_string(),
        }
    })?;
    check_rejected_ancestors_in_store(store, beef, std::slice::from_ref(&verified.subject_txid))?;
    Ok(verified)
}

/// Validate unproven transactions reachable from `root_txids` inside `beef` for local pre-sign
/// / quarantine checks:
/// 1. No tx or direct parent in the closure may be `invalidated`/`proven_rejected`/`rejected`/`abandoned` in `store`.
/// 2. No root or reachable entry may be a missing body or `txid_only` stub (`HC-S12-04`).
/// 3. Any entry claiming a `bump_index` must have a structurally valid BUMP, and whenever a
///    verified header exists in `store`/checkpoints at `bump.block_height`, must pass full
///    `bump.verify_against_header` Merkle-root verification.
/// 4. Every unproven tx must be BRC-67 final, have non-empty inputs/outputs, no duplicate inputs,
///    strict BIP-143 `SIGHASH_FORKID` P2PKH verification, and `sum(inputs) >= sum(outputs)`.
///
/// Note: For untrusted inbound BEEF/AtomicBEEF, always use [`verify_beef_spv_in_store`], which
/// additionally mandates verified best-chain headers for every BUMP and complete parent bodies.
pub fn validate_beef_unproven_txs(
    store: &AccountStore,
    beef: &Beef,
    root_txids: &[String],
) -> Result<(), BeefValidationError> {
    if root_txids.is_empty() {
        return Err(BeefValidationError::InvalidTransaction {
            txid: String::new(),
            reason: "no root txids provided".into(),
        });
    }
    check_rejected_ancestors_in_store(store, beef, root_txids)?;

    let header_chain = StoreHeaderChain::new(store, Network::Mainnet);
    let testnet_chain = StoreHeaderChain::new(store, Network::Testnet);

    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = root_txids
        .iter()
        .map(|r| r.trim().to_ascii_lowercase())
        .filter(|r| !r.is_empty())
        .collect();
    let mut unproven_txids: Vec<String> = Vec::new();

    while let Some(cur) = queue.pop_front() {
        if !visited.insert(cur.clone()) {
            continue;
        }
        let entry = beef.txs.get(&cur).ok_or_else(|| {
            BeefValidationError::InvalidTransaction {
                txid: cur.clone(),
                reason: "missing transaction body in BEEF".into(),
            }
        })?;
        let Some(tx) = entry.tx.as_ref().filter(|_| !entry.is_txid_only) else {
            return Err(BeefValidationError::InvalidTransaction {
                txid: cur,
                reason: "txid-only stub without transaction body is not allowed".into(),
            });
        };
        if let Ok(actual_id) = tx.txid_hex() {
            if !actual_id.eq_ignore_ascii_case(&cur) {
                return Err(BeefValidationError::InvalidTransaction {
                    txid: cur,
                    reason: format!("transaction body hash {actual_id} mismatches BEEF key"),
                });
            }
        }
        if let Some(bump_idx) = entry.bump_index {
            let bump = beef.bumps.get(bump_idx).ok_or_else(|| {
                BeefValidationError::InvalidTransaction {
                    txid: cur.clone(),
                    reason: format!("bump_index {bump_idx} out of range"),
                }
            })?;
            bump.compute_merkle_root(&cur).map_err(|e| {
                BeefValidationError::InvalidTransaction {
                    txid: cur.clone(),
                    reason: format!("invalid BUMP: {e}"),
                }
            })?;
            if let Some(hdr) = header_chain
                .verified_header(bump.block_height)
                .or_else(|| testnet_chain.verified_header(bump.block_height))
            {
                bump.verify_against_header(&cur, &hdr).map_err(|e| {
                    BeefValidationError::InvalidTransaction {
                        txid: cur.clone(),
                        reason: format!("BUMP failed header verification: {e}"),
                    }
                })?;
            }
            continue;
        }
        unproven_txids.push(cur.clone());
        for inp in &tx.inputs {
            let prev = inp.prev_txid.trim().to_ascii_lowercase();
            if beef.txs.contains_key(&prev) && !visited.contains(&prev) {
                queue.push_back(prev);
            }
        }
    }

    for tid in unproven_txids {
        let tx = beef.find_tx(&tid).ok_or_else(|| {
            BeefValidationError::InvalidTransaction {
                txid: tid.clone(),
                reason: "missing transaction body".into(),
            }
        })?;
        if !tx.is_final() {
            return Err(BeefValidationError::InvalidTransaction {
                txid: tid,
                reason: "unconfirmed transaction is not final (BRC-67)".into(),
            });
        }
        if tx.inputs.is_empty() {
            return Err(BeefValidationError::InvalidTransaction {
                txid: tid,
                reason: "transaction has no inputs".into(),
            });
        }
        if tx.outputs.is_empty() {
            return Err(BeefValidationError::InvalidTransaction {
                txid: tid,
                reason: "transaction has no outputs".into(),
            });
        }
        let mut seen_inputs: HashSet<(String, u32)> = HashSet::with_capacity(tx.inputs.len());
        let mut all_parents_present = true;
        let mut total_in: u64 = 0;
        let digest_cache = handcash_bitcoin::signer::Bip143DigestCache::new(tx).ok();
        for (vin, inp) in tx.inputs.iter().enumerate() {
            let prev_id = inp.prev_txid.trim().to_ascii_lowercase();
            if !seen_inputs.insert((prev_id.clone(), inp.prev_vout)) {
                return Err(BeefValidationError::InvalidTransaction {
                    txid: tid,
                    reason: format!("duplicate input {}:{} at vin {vin}", prev_id, inp.prev_vout),
                });
            }
            if let Some(parent_entry) = beef.txs.get(&prev_id) {
                let Some(parent) = parent_entry.tx.as_ref().filter(|_| !parent_entry.is_txid_only) else {
                    return Err(BeefValidationError::InvalidTransaction {
                        txid: tid,
                        reason: format!("input {vin} references txid-only parent {prev_id}"),
                    });
                };
                let Some(prev_out) = parent.outputs.get(inp.prev_vout as usize) else {
                    return Err(BeefValidationError::InvalidTransaction {
                        txid: tid,
                        reason: format!("input {vin} references out-of-range vout {} on {}", inp.prev_vout, prev_id),
                    });
                };
                total_in = total_in.checked_add(prev_out.satoshis).ok_or_else(|| {
                    BeefValidationError::InvalidTransaction {
                        txid: tid.clone(),
                        reason: "input satoshis overflow".into(),
                    }
                })?;
                if is_standard_p2pkh_script(&prev_out.locking_script) {
                    let verify_res = if let Some(ref cache) = digest_cache {
                        handcash_bitcoin::signer::verify_p2pkh_input_cached(
                            tx,
                            cache,
                            vin,
                            &prev_out.locking_script,
                            prev_out.satoshis,
                        )
                    } else {
                        handcash_bitcoin::signer::verify_p2pkh_input(
                            tx,
                            vin,
                            &prev_out.locking_script,
                            prev_out.satoshis,
                        )
                    };
                    match verify_res {
                        Ok(true) => {}
                        Ok(false) => {
                            return Err(BeefValidationError::InvalidTransaction {
                                txid: tid,
                                reason: format!("input {vin} failed local P2PKH signature verification"),
                            });
                        }
                        Err(e) => {
                            return Err(BeefValidationError::InvalidTransaction {
                                txid: tid,
                                reason: format!("input {vin} P2PKH verification error: {e}"),
                            });
                        }
                    }
                }
            } else {
                all_parents_present = false;
            }
        }
        if all_parents_present {
            let mut total_out: u64 = 0;
            for out in &tx.outputs {
                total_out = total_out.checked_add(out.satoshis).ok_or_else(|| {
                    BeefValidationError::InvalidTransaction {
                        txid: tid.clone(),
                        reason: "output satoshis overflow".into(),
                    }
                })?;
            }
            if total_out > total_in {
                return Err(BeefValidationError::InvalidTransaction {
                    txid: tid,
                    reason: format!("outputs ({total_out} sats) exceed inputs ({total_in} sats)"),
                });
            }
        }
    }

    Ok(())
}

/// Validate an incoming raw transaction against local SQLite storage (`HC-S12-03`).
///
/// Fail-closed: requires EVERY direct parent transaction to be present locally (never skips
/// missing parent bodies), verifies P2PKH signatures with strict `SIGHASH_FORKID`, value
/// conservation, and rejected ancestors, AND requires either verified SPV ancestry in `store`
/// or prior accepted/seen/mined broadcast status in `store`.
pub fn validate_raw_tx_against_store(
    store: &AccountStore,
    raw_bytes: &[u8],
) -> Result<String, BeefValidationError> {
    let tx = handcash_bitcoin::tx::Transaction::from_bytes(raw_bytes).map_err(|e| {
        BeefValidationError::InvalidTransaction {
            txid: String::new(),
            reason: format!("invalid raw transaction bytes: {e}"),
        }
    })?;
    let tid = tx.txid_hex().map_err(|e| BeefValidationError::InvalidTransaction {
        txid: String::new(),
        reason: format!("txid calculation failed: {e}"),
    })?;
    if tx.inputs.is_empty() || tx.outputs.is_empty() {
        return Err(BeefValidationError::InvalidTransaction {
            txid: tid,
            reason: "raw transaction must have non-empty inputs and outputs".into(),
        });
    }
    let mut beef = Beef::default();
    let _ = beef.merge_raw_tx(raw_bytes);
    // Attach locally cached parent raw_tx/BEEF/BUMP blobs so direct inputs and SPV can be verified.
    upgrade_beef_from_local_store(store, &mut beef, std::slice::from_ref(&tid));
    check_rejected_ancestors_in_store(store, &beef, std::slice::from_ref(&tid))?;

    // Require EVERY direct parent body to be present unless the tx itself has a verified BUMP.
    let has_verified_spv = verify_beef_spv_in_store(
        store,
        &beef,
        Some(&tid),
        Network::Mainnet,
        HashMap::new(),
    )
    .or_else(|_| {
        verify_beef_spv_in_store(store, &beef, Some(&tid), Network::Testnet, HashMap::new())
    })
    .is_ok();

    if !has_verified_spv {
        // Must at minimum have all direct parent bodies locally to verify inputs & value conservation.
        for (vin, inp) in tx.inputs.iter().enumerate() {
            let prev_id = inp.prev_txid.trim().to_ascii_lowercase();
            if beef.find_tx(&prev_id).is_none() {
                return Err(BeefValidationError::InvalidTransaction {
                    txid: tid,
                    reason: format!(
                        "raw transaction input {vin} missing parent body {prev_id} (cannot verify without parents)"
                    ),
                });
            }
        }
        validate_beef_unproven_txs(store, &beef, std::slice::from_ref(&tid))?;
        // Without full SPV proof, raw tx MUST already have confirmed broadcast/network acceptance.
        let status_ok = store
            .list_tx_statuses_and_reasons(std::slice::from_ref(&tid))
            .ok()
            .and_then(|m| m.get(&tid).map(|(s, _)| s.to_ascii_lowercase()))
            .is_some_and(|s| matches!(s.as_str(), "accepted" | "seen" | "mined"));
        if !status_ok {
            return Err(BeefValidationError::InvalidTransaction {
                txid: tid,
                reason: "raw transaction lacks verified SPV proof and has not been accepted by broadcast".into(),
            });
        }
    }

    Ok(tid)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpendInput {
    pub outpoint: String,
    pub txid: String,
    pub vout: u32,
    pub satoshis: u64,
}

impl From<&UtxoRecord> for SpendInput {
    fn from(r: &UtxoRecord) -> Self {
        Self {
            outpoint: r.outpoint.clone(),
            txid: r.txid.clone(),
            vout: r.vout,
            satoshis: r.satoshis,
        }
    }
}

#[derive(Debug)]
pub enum SpendPipelineError {
    Storage(StorageError),
    MissingInputTransactions { txids: Vec<String> },
    HoldingFreshnessRequired,
    SigningFailed(String),
}

impl fmt::Display for SpendPipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(e) => write!(f, "{e}"),
            Self::MissingInputTransactions { txids } => write!(
                f,
                "Could not load {} required input transaction(s) ({}). Refresh, then try again.",
                txids.len(),
                txids
                    .iter()
                    .take(3)
                    .map(|t| &t[..t.len().min(8)])
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::HoldingFreshnessRequired => {
                write!(f, "Account holding freshness check required after gap")
            }
            Self::SigningFailed(msg) => write!(f, "Signing failed: {msg}"),
        }
    }
}

impl std::error::Error for SpendPipelineError {}

impl From<StorageError> for SpendPipelineError {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}

/// Guard releasing a SQLite UTXO reservation unless explicitly disarmed upon signing.
struct ReservationLease {
    store: Arc<AccountStore>,
    intent_id: String,
    armed: bool,
}

impl ReservationLease {
    fn disarm(&mut self) {
        self.armed = false;
    }

    fn release_now(mut self, now_ms: i64) {
        if self.armed {
            self.armed = false;
            let _ = self.store.release_reservation(&self.intent_id, now_ms);
        }
    }
}

impl Drop for ReservationLease {
    fn drop(&mut self) {
        if self.armed {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let _ = self.store.release_reservation(&self.intent_id, now_ms);
        }
    }
}

/// Phase 1: Planned spend with an active SQLite UTXO reservation.
pub struct DraftPlan {
    intent_id: String,
    inputs: Vec<SpendInput>,
    lease: ReservationLease,
}

impl DraftPlan {
    /// Atomically reserve `outpoints` in `store` and create a `DraftPlan`.
    pub fn reserve(
        store: Arc<AccountStore>,
        intent_id: impl Into<String>,
        outpoints: &[String],
        now_ms: i64,
        ttl_ms: i64,
    ) -> Result<Self, SpendPipelineError> {
        let intent_id = intent_id.into();
        let reserved = store.reserve_utxos(&intent_id, outpoints, now_ms, ttl_ms)?;
        let inputs = reserved.iter().map(SpendInput::from).collect();
        Ok(Self {
            lease: ReservationLease {
                store,
                intent_id: intent_id.clone(),
                armed: true,
            },
            intent_id,
            inputs,
        })
    }

    /// Wrap an already-held SQLite UTXO reservation (e.g. from two-step `createAction` -> `signAction`)
    /// without releasing and re-reserving. Releases on Drop if signing fails before commit.
    pub fn from_existing_reservation(
        store: Arc<AccountStore>,
        intent_id: impl Into<String>,
        reserved: &[UtxoRecord],
    ) -> Self {
        let intent_id = intent_id.into();
        let inputs = reserved.iter().map(SpendInput::from).collect();
        Self {
            lease: ReservationLease {
                store,
                intent_id: intent_id.clone(),
                armed: true,
            },
            intent_id,
            inputs,
        }
    }

    pub fn intent_id(&self) -> &str {
        &self.intent_id
    }

    pub fn required_source_txids(&self) -> Vec<String> {
        let set: BTreeSet<String> = self
            .inputs
            .iter()
            .map(|i| i.txid.trim().to_ascii_lowercase())
            .collect();
        set.into_iter().collect()
    }

    /// Explicitly abort the unsigned draft and release all reserved UTXOs.
    pub fn abort(self, now_ms: i64) {
        self.lease.release_now(now_ms);
    }

    /// Phase 2: Resolve 100% of required input source transactions from local cold blobs
    /// first, then via the rate-limited `ChainFetcher`.
    ///
    /// Fails closed (and releases the reservation automatically via `Drop`) if even one
    /// source txid cannot be loaded — making `missing sourceTransaction` impossible.
    pub async fn hydrate(
        self,
        fetcher: Option<&ChainFetcher>,
        allow_raw: bool,
        now_ms: i64,
    ) -> Result<HydratedPlan, SpendPipelineError> {
        let required = self.required_source_txids();
        let mut sources: HashMap<String, (TxSourceKind, Vec<u8>)> = HashMap::with_capacity(required.len());
        let mut missing = Vec::new();
        let mut blobs_to_persist: Vec<(String, &str, Vec<u8>)> = Vec::new();

        let upgrade_raw_with_local_bump = |txid: &str, raw_bytes: Vec<u8>| -> (TxSourceKind, Vec<u8>) {
            if let Ok(Some(bump_bytes)) = self.lease.store.get_tx_bump_bytes(txid) {
                if let Ok(bump) = handcash_bitcoin::bump::Bump::from_bytes(&bump_bytes) {
                    let mut beef = handcash_bitcoin::beef::Beef::default();
                    if beef.merge_raw_tx(&raw_bytes).is_ok() {
                        beef.bumps.push(bump);
                        beef.link_matching_bumps();
                        if beef.has_matching_bump(txid) {
                            if let Ok(beef_bytes) = beef.to_bytes() {
                                return (TxSourceKind::Beef, beef_bytes);
                            }
                        }
                    }
                }
            }
            (TxSourceKind::RawTx, raw_bytes)
        };

        for txid in &required {
            if let Some((kind_str, bytes)) = self
                .lease
                .store
                .get_tx_source_bytes_capped(txid, MAX_HYDRATE_BEEF_BYTES)?
            {
                if kind_str == "beef" {
                    let parsed_opt = Beef::from_bytes(&bytes)
                        .ok()
                        .filter(|b| b.find_tx(txid).is_some());
                    if let Some(mut beef) = parsed_opt {
                        upgrade_beef_from_local_store(&self.lease.store, &mut beef, std::slice::from_ref(txid));
                        if !beef.has_matching_bump(txid) {
                            if let Some(net) = fetcher {
                                upgrade_unproven_beef_from_network(
                                    &self.lease.store,
                                    net,
                                    &mut beef,
                                    std::slice::from_ref(txid),
                                    now_ms,
                                )
                                .await;
                            }
                        }
                        let compact = beef.to_atomic_bytes(txid).unwrap_or_else(|_| bytes.clone());
                        if compact.len() < bytes.len() {
                            blobs_to_persist.push((txid.clone(), "beef", compact.clone()));
                        }
                        sources.insert(txid.clone(), (TxSourceKind::Beef, compact));
                    } else if let Some(raw_bytes) = self.lease.store.get_tx_raw_bytes(txid)? {
                        let upgraded = upgrade_raw_with_local_bump(txid, raw_bytes);
                        if upgraded.0 == TxSourceKind::RawTx {
                            let mut beef = Beef::default();
                            if beef.merge_raw_tx(&upgraded.1).is_ok() {
                                upgrade_beef_from_local_store(&self.lease.store, &mut beef, std::slice::from_ref(txid));
                                if !beef.has_matching_bump(txid) {
                                    if let Some(net) = fetcher {
                                        upgrade_unproven_beef_from_network(
                                            &self.lease.store,
                                            net,
                                            &mut beef,
                                            std::slice::from_ref(txid),
                                            now_ms,
                                        )
                                        .await;
                                    }
                                }
                                if beef.has_matching_bump(txid) || beef.txs.len() > 1 {
                                    if let Ok(compact) = beef.to_atomic_bytes(txid) {
                                        if beef.has_matching_bump(txid) {
                                            blobs_to_persist.push((txid.clone(), "beef", compact.clone()));
                                        }
                                        sources.insert(txid.clone(), (TxSourceKind::Beef, compact));
                                        continue;
                                    }
                                }
                            }
                        }
                        sources.insert(txid.clone(), upgraded);
                    } else {
                        missing.push(txid.clone());
                    }
                } else {
                    let upgraded = upgrade_raw_with_local_bump(txid, bytes);
                    if upgraded.0 == TxSourceKind::RawTx {
                        let mut beef = Beef::default();
                        if beef.merge_raw_tx(&upgraded.1).is_ok() {
                            upgrade_beef_from_local_store(&self.lease.store, &mut beef, std::slice::from_ref(txid));
                            if !beef.has_matching_bump(txid) {
                                if let Some(net) = fetcher {
                                    upgrade_unproven_beef_from_network(
                                        &self.lease.store,
                                        net,
                                        &mut beef,
                                        std::slice::from_ref(txid),
                                        now_ms,
                                    )
                                    .await;
                                }
                            }
                            if beef.has_matching_bump(txid) || beef.txs.len() > 1 {
                                if let Ok(compact) = beef.to_atomic_bytes(txid) {
                                    if beef.has_matching_bump(txid) {
                                        blobs_to_persist.push((txid.clone(), "beef", compact.clone()));
                                    }
                                    sources.insert(txid.clone(), (TxSourceKind::Beef, compact));
                                    continue;
                                }
                            }
                        }
                    }
                    sources.insert(txid.clone(), upgraded);
                }
            } else {
                missing.push(txid.clone());
            }
        }

        if !missing.is_empty() {
            if let Some(net) = fetcher {
                let (fetched, still_missing) = net.fetch_batch(&missing, allow_raw).await;
                for (txid, src) in fetched {
                    // Cache fetched blob locally (pruned to AtomicBEEF when BEEF) so future spends hit SQLite instantly.
                    let (kind_label, store_bytes) = match src.kind {
                        TxSourceKind::Beef => {
                            let compact = Beef::from_bytes(&src.bytes)
                                .ok()
                                .and_then(|mut b| {
                                    b.link_matching_bumps();
                                    b.to_atomic_bytes(&txid).ok()
                                })
                                .unwrap_or(src.bytes);
                            ("beef", compact)
                        }
                        TxSourceKind::RawTx => ("raw_tx", src.bytes),
                    };
                    blobs_to_persist.push((txid.clone(), kind_label, store_bytes.clone()));
                    sources.insert(txid, (src.kind, store_bytes));
                }
                missing = still_missing;
            }
        }

        if !blobs_to_persist.is_empty() {
            let _ = self
                .lease
                .store
                .upsert_tx_blobs_batch(&blobs_to_persist, now_ms);
        }

        if !missing.is_empty() {
            // Drop releases reservation automatically.
            return Err(SpendPipelineError::MissingInputTransactions { txids: missing });
        }

        Ok(HydratedPlan {
            intent_id: self.intent_id,
            inputs: self.inputs,
            sources,
            lease: self.lease,
        })
    }
}

/// Phase 2 output: Guaranteed by construction to carry source bytes for EVERY input txid.
pub struct HydratedPlan {
    intent_id: String,
    inputs: Vec<SpendInput>,
    sources: HashMap<String, (TxSourceKind, Vec<u8>)>,
    lease: ReservationLease,
}

impl HydratedPlan {
    pub fn inputs(&self) -> &[SpendInput] {
        &self.inputs
    }

    pub fn source_for(&self, txid: &str) -> &(TxSourceKind, Vec<u8>) {
        self.sources
            .get(&txid.trim().to_ascii_lowercase())
            .expect("HydratedPlan invariant guarantees every input txid is present")
    }

    pub fn abort(self, now_ms: i64) {
        self.lease.release_now(now_ms);
    }

    /// Phase 3: Enforce BRC-249 holding freshness before signing is permitted.
    pub fn verify_holding(
        self,
        freshness: &HoldingFreshness,
    ) -> Result<VerifiedPlan, SpendPipelineError> {
        if freshness.needs_check() {
            return Err(SpendPipelineError::HoldingFreshnessRequired);
        }
        Ok(VerifiedPlan {
            intent_id: self.intent_id,
            inputs: self.inputs,
            sources: self.sources,
            lease: self.lease,
        })
    }
}

/// Phase 3 output: Hydrated + holding-verified plan ready for atomic sign & seal.
pub struct VerifiedPlan {
    intent_id: String,
    inputs: Vec<SpendInput>,
    sources: HashMap<String, (TxSourceKind, Vec<u8>)>,
    lease: ReservationLease,
}

impl VerifiedPlan {
    pub fn inputs(&self) -> &[SpendInput] {
        &self.inputs
    }

    pub fn sources(&self) -> &HashMap<String, (TxSourceKind, Vec<u8>)> {
        &self.sources
    }

    /// Phase 4: Atomically commit the signed transaction to SQLite and disarm reservation release.
    /// Returns `SignedTx`, which intentionally exposes NO abort/release method.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_signed(
        self,
        txid: String,
        description: String,
        kind: String,
        net_satoshis: i64,
        fee_sats: u64,
        counterparty: Option<String>,
        app_origin: Option<String>,
        new_outputs: Vec<NewOutputSpec>,
        raw_tx: Vec<u8>,
        atomic_beef: Vec<u8>,
        now_ms: i64,
    ) -> Result<SignedTx, SpendPipelineError> {
        self.commit_signed_with_options(
            txid,
            description,
            kind,
            net_satoshis,
            fee_sats,
            counterparty,
            app_origin,
            new_outputs,
            raw_tx,
            atomic_beef,
            now_ms,
            true,
            Vec::new(),
        )
    }

    /// Phase 4 with explicit broadcast-outbox control (`noSend` isolation, HC-S11-01)
    /// and atomic custom-input sealing (`extra_spent_outpoints`, HC-S11-06).
    #[allow(clippy::too_many_arguments)]
    pub fn commit_signed_with_options(
        mut self,
        txid: String,
        description: String,
        kind: String,
        net_satoshis: i64,
        fee_sats: u64,
        counterparty: Option<String>,
        app_origin: Option<String>,
        new_outputs: Vec<NewOutputSpec>,
        raw_tx: Vec<u8>,
        atomic_beef: Vec<u8>,
        now_ms: i64,
        enqueue_broadcast: bool,
        extra_spent_outpoints: Vec<String>,
    ) -> Result<SignedTx, SpendPipelineError> {
        let spent_outpoints: Vec<String> =
            self.inputs.iter().map(|i| i.outpoint.clone()).collect();
        let fact_id = self.lease.store.commit_signed_tx_with_options(
            &CommitSignedTx {
                intent_id: self.intent_id.clone(),
                txid: txid.clone(),
                description,
                kind,
                net_satoshis,
                fee_sats,
                counterparty,
                app_origin,
                spent_outpoints,
                new_outputs,
                raw_tx,
                atomic_beef,
                now_ms,
            },
            enqueue_broadcast,
            &extra_spent_outpoints,
        )?;
        self.lease.disarm();
        Ok(SignedTx { txid, fact_id })
    }
}

/// Phase 4 output: Point of no return. Cannot be aborted or have inputs released.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedTx {
    pub txid: String,
    pub fact_id: String,
}

/// Lossless port of `src/wallet/spendVerdict/classify.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendArcadeKind {
    Accepted,
    AncestryIncomplete,
    GhostMissingInputs,
    AlreadySpent,
    Unknown,
}

fn contains_with_optional_sep(lower: &str, left: &str, right: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = lower[start..].find(left) {
        let after = start + pos + left.len();
        let tail = &lower[after..];
        if tail.starts_with(right) {
            return true;
        }
        if let Some(ch) = tail.chars().next() {
            if tail[ch.len_utf8()..].starts_with(right) {
                return true;
            }
        }
        start = after;
    }
    false
}

pub fn classify_spend_failure_message(reason: &str) -> SpendArcadeKind {
    let text = reason.trim();
    if text.is_empty() {
        return SpendArcadeKind::Unknown;
    }
    let lower = text.to_ascii_lowercase();
    if contains_with_optional_sep(&lower, "ancestry", "incomplete")
        || lower.contains("beef_ancestry_incomplete")
        || lower.contains("beef ancestry incomplete")
    {
        return SpendArcadeKind::AncestryIncomplete;
    }
    let already_spent = contains_with_optional_sep(&lower, "already", "spent")
        || contains_with_optional_sep(&lower, "double", "spend")
        || lower.contains("doublespend");
    let missing_inputs = contains_with_optional_sep(&lower, "missing", "inputs")
        || lower.contains("missingorspent")
        || lower.contains("mempool-conflict");
    if already_spent {
        return SpendArcadeKind::AlreadySpent;
    }
    if missing_inputs {
        return SpendArcadeKind::GhostMissingInputs;
    }
    SpendArcadeKind::Unknown
}

/// Listing / market: MissingInputs-only is not already-spent.
pub fn is_already_spent_listing_failure(reason: &str) -> bool {
    classify_spend_failure_message(reason) == SpendArcadeKind::AlreadySpent
}

pub fn is_ghost_missing_inputs_message(reason: &str) -> bool {
    classify_spend_failure_message(reason) == SpendArcadeKind::GhostMissingInputs
}

/// createAction hide-inputs: missing inputs *or* already spent.
pub fn is_already_spent_input_error(message: &str) -> bool {
    matches!(
        classify_spend_failure_message(message),
        SpendArcadeKind::AlreadySpent | SpendArcadeKind::GhostMissingInputs
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported 1:1 from `src/wallet/spendVerdict/classify.test.ts`
    #[test]
    fn classify_spend_failure_message_matches_ts_matrix() {
        for (reason, expected) in [
            ("Already spent", SpendArcadeKind::AlreadySpent),
            ("ARCADE_HARD_REJECT: Already spent", SpendArcadeKind::AlreadySpent),
            ("double spend detected", SpendArcadeKind::AlreadySpent),
            ("doubleSpend", SpendArcadeKind::AlreadySpent),
            ("missing inputs on vin 2", SpendArcadeKind::GhostMissingInputs),
            ("ARCADE_HARD_REJECT: MissingInputs", SpendArcadeKind::GhostMissingInputs),
            ("bad-txns-inputs-missingorspent", SpendArcadeKind::GhostMissingInputs),
            ("txn-mempool-conflict", SpendArcadeKind::GhostMissingInputs),
            ("BEEF_ANCESTRY_INCOMPLETE: MissingInputs", SpendArcadeKind::AncestryIncomplete),
            ("ARCADE_HARD_REJECT: Not sent", SpendArcadeKind::Unknown),
            ("ITEM_ORIGIN_UNPROVEN", SpendArcadeKind::Unknown),
            ("ACTION_DENIED", SpendArcadeKind::Unknown),
        ] {
            assert_eq!(classify_spend_failure_message(reason), expected, "reason={reason}");
        }
    }

    #[test]
    fn already_spent_listing_and_input_error_helpers_match_ts() {
        assert!(!is_already_spent_listing_failure("missing inputs on vin 2"));
        assert!(is_already_spent_listing_failure("Already spent"));
        assert!(is_already_spent_input_error("Missing inputs"));
        assert!(is_already_spent_input_error("input already spent"));
        assert!(!is_already_spent_input_error("Insufficient funds"));
        assert!(is_ghost_missing_inputs_message("MissingInputs"));
        assert!(!is_ghost_missing_inputs_message("Already spent"));
    }
    use handcash_storage::{UtxoRecord, UtxoState};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_store(tag: &str) -> Arc<AccountStore> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-pipeline-{tag}-{nanos}.sqlite3"));
        Arc::new(AccountStore::open(path, 2).unwrap())
    }

    #[tokio::test]
    async fn missing_source_tx_fails_closed_and_releases_utxo_reservation() {
        let store = temp_store("missing-src");
        let txid = "aa".repeat(32);
        let op = format!("{txid}.0");
        store
            .upsert_utxo(
                &UtxoRecord {
                    outpoint: op.clone(),
                    txid: txid.clone(),
                    vout: 0,
                    satoshis: 1,
                    basket: "1sat".into(),
                    state: UtxoState::Spendable,
                    is_change: false,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                1_000,
            )
            .unwrap();

        let draft = DraftPlan::reserve(Arc::clone(&store), "burn-1", std::slice::from_ref(&op), 2_000, 30_000).unwrap();
        let res = draft.hydrate(None, false, 2_000).await;
        assert!(matches!(
            res,
            Err(SpendPipelineError::MissingInputTransactions { txids }) if txids == vec![txid]
        ));

        // Reservation MUST have been released automatically so the user can retry immediately.
        let retry = DraftPlan::reserve(Arc::clone(&store), "burn-2", std::slice::from_ref(&op), 2_100, 30_000);
        assert!(retry.is_ok());
        let _ = std::fs::remove_file(store.path());
    }

    #[tokio::test]
    async fn full_pipeline_requires_holding_freshness_and_commits_atomically() {
        let store = temp_store("full-ok");
        let parent_txid = "bb".repeat(32);
        let op = format!("{parent_txid}.0");
        // Seed parent tx with local BEEF via BRC-38 style insert or commit.
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": parent_txid, "status": "completed", "isOutgoing": false, "satoshis": 10000, "rawTx": "AQIDBA==" }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 10000, "basketId": 1, "spendable": true, "change": true }]
            }
        });
        handcash_storage::import_brc38_json(&store, &doc.to_string(), 1_000).unwrap();

        let draft = DraftPlan::reserve(Arc::clone(&store), "pay-1", std::slice::from_ref(&op), 2_000, 30_000).unwrap();
        let hydrated = draft.hydrate(None, false, 2_000).await.unwrap();
        assert_eq!(hydrated.source_for(&parent_txid).1, vec![1, 2, 3, 4]);

        // Unchecked holding freshness blocks signing.
        let mut freshness = HoldingFreshness::default();
        assert!(matches!(
            hydrated.verify_holding(&freshness),
            Err(SpendPipelineError::HoldingFreshnessRequired)
        ));

        // After holding check, re-reserve -> hydrate -> verify -> commit_signed succeeds.
        freshness.mark_checked(2_500);
        let draft2 = DraftPlan::reserve(Arc::clone(&store), "pay-2", std::slice::from_ref(&op), 2_600, 30_000).unwrap();
        let hydrated2 = draft2.hydrate(None, false, 2_600).await.unwrap();
        let verified = hydrated2.verify_holding(&freshness).unwrap();
        let signed = verified
            .commit_signed(
                "cc".repeat(32),
                "Burn 1sat".into(),
                "burn".into(),
                -100,
                100,
                None,
                None,
                vec![NewOutputSpec {
                    vout: 0,
                    satoshis: 9_900,
                    basket: "default".into(),
                    is_change: true,
                    derivation_json: None,
                    script_bytes: None,
                }],
                vec![9, 9],
                vec![8, 8],
                3_000,
            )
            .unwrap();
        assert_eq!(signed.txid, "cc".repeat(32));
        assert_eq!(store.balance_summary().unwrap().displayed_sats, 9_900);
        let _ = std::fs::remove_file(store.path());
    }

    #[tokio::test]
    async fn hydrate_falls_back_to_raw_blob_when_beef_blob_omits_subject_tx() {
        let store = temp_store("beef-fallback");
        let parent_txid = "dd".repeat(32);
        let op = format!("{parent_txid}.0");
        // Seed both an inputBEEF (not containing parent_txid) and a rawTx on the same tx.
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": parent_txid, "status": "completed", "isOutgoing": false, "satoshis": 5000, "inputBEEF": "AQID", "rawTx": "BAUGBw==" }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 5000, "basketId": 1, "spendable": true, "change": true }]
            }
        });
        handcash_storage::import_brc38_json(&store, &doc.to_string(), 1_000).unwrap();

        let draft = DraftPlan::reserve(Arc::clone(&store), "pay-beef-fb", std::slice::from_ref(&op), 2_000, 30_000).unwrap();
        let hydrated = draft.hydrate(None, false, 2_000).await.unwrap();
        assert_eq!(hydrated.source_for(&parent_txid), &(TxSourceKind::RawTx, vec![4, 5, 6, 7]));
        let _ = std::fs::remove_file(store.path());
    }

    fn make_test_tx(prev_txid: &str, payload_len: usize, sats: u64) -> (String, Vec<u8>) {
        let mut script = vec![0x00, 0x6a]; // OP_FALSE OP_RETURN
        if payload_len > 0 {
            script.push(0x4d); // OP_PUSHDATA2
            script.extend_from_slice(&(payload_len as u16).to_le_bytes());
            script.extend(std::iter::repeat_n(0xab, payload_len));
        }
        let tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: prev_txid.to_string(),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                handcash_bitcoin::tx::TxOutput {
                    satoshis: sats,
                    locking_script: vec![0x51],
                },
                handcash_bitcoin::tx::TxOutput {
                    satoshis: 0,
                    locking_script: script,
                },
            ],
            lock_time: 0,
        };
        let raw = tx.to_bytes().unwrap();
        let txid = tx.txid_hex().unwrap();
        (txid, raw)
    }

    fn make_single_tx_bump(txid_hex: &str, block_height: u64) -> Bump {
        let raw = handcash_primitives::encoding::decode_hex(txid_hex).unwrap();
        let mut le = [0u8; 32];
        for i in 0..32 {
            le[i] = raw[31 - i];
        }
        Bump {
            block_height,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(le),
                txid: true,
                duplicate: false,
            }]],
        }
    }

    #[tokio::test]
    async fn hydrate_prunes_mined_ancestor_from_cached_beef_and_compacts_blob() {
        let store = temp_store("prune-mined-ancestor");
        // Build grandparent (60 KB bloat) -> parent -> child.
        let (gp_txid, gp_raw) = make_test_tx(&"11".repeat(32), 60_000, 50_000);
        let (p_txid, p_raw) = make_test_tx(&gp_txid, 0, 40_000);
        let (c_txid, c_raw) = make_test_tx(&p_txid, 0, 30_000);

        // Seed child's cached BEEF with all three unproven txs (>60 KB).
        let mut bloated = Beef::default();
        bloated.merge_raw_tx(&gp_raw).unwrap();
        bloated.merge_raw_tx(&p_raw).unwrap();
        bloated.merge_raw_tx(&c_raw).unwrap();
        let bloated_bytes = bloated.to_atomic_bytes(&c_txid).unwrap();
        assert!(bloated_bytes.len() > 60_000);

        store.upsert_tx_blob(&p_txid, "raw_tx", &p_raw, 1_000).unwrap();
        store.upsert_tx_blob(&c_txid, "beef", &bloated_bytes, 1_000).unwrap();
        store.upsert_tx_blob(&c_txid, "raw_tx", &c_raw, 1_000).unwrap();
        let op = format!("{c_txid}.0");
        store
            .upsert_utxo(
                &UtxoRecord {
                    outpoint: op.clone(),
                    txid: c_txid.clone(),
                    vout: 0,
                    satoshis: 30_000,
                    basket: "default".into(),
                    state: UtxoState::UnconfirmedChange,
                    is_change: true,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                1_000,
            )
            .unwrap();

        // Later, parent is mined and its BUMP is stored via mark_tx_mined.
        let p_bump = make_single_tx_bump(&p_txid, 850_001);
        let p_root = p_bump.compute_merkle_root(&p_txid).unwrap();
        store
            .mark_tx_mined(&p_txid, 850_001, &p_root, &p_bump.to_bytes(), 2_000)
            .unwrap();

        let draft = DraftPlan::reserve(Arc::clone(&store), "spend-child", std::slice::from_ref(&op), 3_000, 30_000).unwrap();
        let hydrated = draft.hydrate(None, false, 3_000).await.unwrap();
        let (kind, slim_bytes) = hydrated.source_for(&c_txid);
        assert_eq!(*kind, TxSourceKind::Beef);
        assert!(slim_bytes.len() < 2_000, "expected pruned BEEF < 2KB, got {}", slim_bytes.len());

        let parsed = Beef::from_bytes(slim_bytes).unwrap();
        assert!(parsed.find_tx(&c_txid).is_some());
        assert!(parsed.find_tx(&p_txid).is_some());
        assert!(parsed.has_matching_bump(&p_txid));
        assert!(parsed.find_tx(&gp_txid).is_none(), "mined parent's 60KB grandparent must be pruned");

        // Stored SQLite BEEF blob for child must also have been compacted.
        let (_, persisted) = store.get_tx_source_bytes(&c_txid).unwrap().unwrap();
        assert!(persisted.len() < 2_000);
        let _ = std::fs::remove_file(store.path());
    }

    #[tokio::test]
    async fn hydrate_attaches_local_bump_to_cached_beef_of_mined_subject_tx() {
        let store = temp_store("prune-mined-subject");
        let (p_txid, p_raw) = make_test_tx(&"22".repeat(32), 60_000, 50_000);
        let (c_txid, c_raw) = make_test_tx(&p_txid, 0, 40_000);

        let mut bloated = Beef::default();
        bloated.merge_raw_tx(&p_raw).unwrap();
        bloated.merge_raw_tx(&c_raw).unwrap();
        let bloated_bytes = bloated.to_atomic_bytes(&c_txid).unwrap();
        assert!(bloated_bytes.len() > 60_000);

        store.upsert_tx_blob(&c_txid, "beef", &bloated_bytes, 1_000).unwrap();
        store.upsert_tx_blob(&c_txid, "raw_tx", &c_raw, 1_000).unwrap();
        let op = format!("{c_txid}.0");
        store
            .upsert_utxo(
                &UtxoRecord {
                    outpoint: op.clone(),
                    txid: c_txid.clone(),
                    vout: 0,
                    satoshis: 40_000,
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

        // Child itself gets mined (bump_blob_hash populated without rewriting beef_blob_hash).
        let c_bump = make_single_tx_bump(&c_txid, 850_002);
        let c_root = c_bump.compute_merkle_root(&c_txid).unwrap();
        store
            .mark_tx_mined(&c_txid, 850_002, &c_root, &c_bump.to_bytes(), 2_000)
            .unwrap();

        let draft = DraftPlan::reserve(Arc::clone(&store), "spend-mined-child", std::slice::from_ref(&op), 3_000, 30_000).unwrap();
        let hydrated = draft.hydrate(None, false, 3_000).await.unwrap();
        let (kind, slim_bytes) = hydrated.source_for(&c_txid);
        assert_eq!(*kind, TxSourceKind::Beef);
        assert!(slim_bytes.len() < 1_000, "expected single proven tx BEEF < 1KB, got {}", slim_bytes.len());

        let parsed = Beef::from_bytes(slim_bytes).unwrap();
        assert!(parsed.has_matching_bump(&c_txid));
        assert!(parsed.find_tx(&p_txid).is_none(), "60KB parent must be pruned once subject has a BUMP");
        let _ = std::fs::remove_file(store.path());
    }

    #[test]
    fn validate_beef_unproven_txs_accepts_valid_and_rejects_bad_sig_or_rejected_ancestor() {
        use handcash_bitcoin::signer::{
            p2pkh_locking_script_from_pubkey, sign_p2pkh_input, SIGHASH_ALL_FORKID,
        };
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use handcash_primitives::keys::SecretKeyBytes;

        let store = temp_store("validate-beef-unproven");
        let right_key = SecretKeyBytes::from_bytes([0x11; 32]).unwrap();
        let wrong_key = SecretKeyBytes::from_bytes([0x22; 32]).unwrap();
        let right_lock = p2pkh_locking_script_from_pubkey(&right_key.public_key_compressed().unwrap());

        // Mined parent tx paying right_lock (10_000 sats).
        let parent = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 10_000,
                locking_script: right_lock.clone(),
            }],
            lock_time: 0,
        };
        let parent_raw = parent.to_bytes().unwrap();
        let parent_txid = parent.txid_hex().unwrap();
        let parent_bump = make_single_tx_bump(&parent_txid, 900_000);

        // 1. Validly signed child passes.
        let mut valid_child = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: parent_txid.clone(),
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 9_800,
                locking_script: right_lock.clone(),
            }],
            lock_time: 0,
        };
        sign_p2pkh_input(&mut valid_child, 0, &right_key, &right_lock, 10_000, SIGHASH_ALL_FORKID).unwrap();
        let valid_child_txid = valid_child.txid_hex().unwrap();
        let mut valid_beef = Beef::default();
        valid_beef.merge_raw_tx(&parent_raw).unwrap();
        valid_beef.bumps.push(parent_bump.clone());
        valid_beef.merge_raw_tx(&valid_child.to_bytes().unwrap()).unwrap();
        valid_beef.link_matching_bumps();
        assert!(validate_beef_unproven_txs(&store, &valid_beef, std::slice::from_ref(&valid_child_txid)).is_ok());

        // 2. Wrong-key signed child (OP_EQUALVERIFY failure) is caught immediately.
        let mut bad_child = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: parent_txid.clone(),
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 9_800,
                locking_script: right_lock.clone(),
            }],
            lock_time: 0,
        };
        sign_p2pkh_input(&mut bad_child, 0, &wrong_key, &right_lock, 10_000, SIGHASH_ALL_FORKID).unwrap();
        let bad_child_txid = bad_child.txid_hex().unwrap();
        let mut bad_beef = Beef::default();
        bad_beef.merge_raw_tx(&parent_raw).unwrap();
        bad_beef.bumps.push(parent_bump);
        bad_beef.merge_raw_tx(&bad_child.to_bytes().unwrap()).unwrap();
        bad_beef.link_matching_bumps();
        assert!(matches!(
            validate_beef_unproven_txs(&store, &bad_beef, std::slice::from_ref(&bad_child_txid)),
            Err(BeefValidationError::InvalidTransaction { ref txid, .. }) if txid == &bad_child_txid
        ));

        // 3. Grandchild spending a proven_rejected parent in store is caught immediately.
        store.upsert_tx_blob(&valid_child_txid, "raw_tx", &valid_child.to_bytes().unwrap(), 1_000).unwrap();
        store.mark_tx_rejected(
            &valid_child_txid,
            "proven_rejected",
            "TX_INVALID (31): Script failed an OP_EQUALVERIFY operation",
            None,
            2_000,
        ).unwrap();
        let mut grandchild = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: valid_child_txid.clone(),
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 9_000,
                locking_script: right_lock.clone(),
            }],
            lock_time: 0,
        };
        sign_p2pkh_input(&mut grandchild, 0, &right_key, &right_lock, 9_800, SIGHASH_ALL_FORKID).unwrap();
        let gc_txid = grandchild.txid_hex().unwrap();
        valid_beef.merge_raw_tx(&grandchild.to_bytes().unwrap()).unwrap();
        assert!(matches!(
            validate_beef_unproven_txs(&store, &valid_beef, std::slice::from_ref(&gc_txid)),
            Err(BeefValidationError::RejectedAncestor { ref txid, .. }) if txid == &valid_child_txid
        ));

        let _ = std::fs::remove_file(store.path());
    }

    #[test]
    fn verify_beef_spv_in_store_and_raw_tx_gate_reject_spoofed_bumps_missing_bodies_and_unbroadcast_raw() {
        use handcash_bitcoin::header::Network;
        use handcash_bitcoin::signer::{
            p2pkh_locking_script_from_pubkey, sign_p2pkh_input, SIGHASH_ALL_FORKID,
        };
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use handcash_primitives::keys::SecretKeyBytes;

        let store = temp_store("spv-gate-adversarial");
        let key = SecretKeyBytes::from_bytes([0x33; 32]).unwrap();
        let lock = p2pkh_locking_script_from_pubkey(&key.public_key_compressed().unwrap());

        // 1. Standalone raw tx with missing parent MUST be rejected by validate_raw_tx_against_store.
        let orphan_raw = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 5_000,
                locking_script: lock.clone(),
            }],
            lock_time: 0,
        };
        let err = validate_raw_tx_against_store(&store, &orphan_raw.to_bytes().unwrap()).unwrap_err();
        assert!(err.to_string().contains("missing parent"), "unexpected: {err}");

        // 2. Raw tx whose parent IS in store locally, validly signed, but has NEVER been broadcast
        //    nor has SPV proof MUST still be rejected by validate_raw_tx_against_store (HC-S12-03).
        let parent_txid = orphan_raw.txid_hex().unwrap();
        store
            .upsert_tx_blob(&parent_txid, "raw_tx", &orphan_raw.to_bytes().unwrap(), 1_000)
            .unwrap();
        let mut child = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: parent_txid.clone(),
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 4_500,
                locking_script: lock.clone(),
            }],
            lock_time: 0,
        };
        sign_p2pkh_input(&mut child, 0, &key, &lock, 5_000, SIGHASH_ALL_FORKID).unwrap();
        let child_raw = child.to_bytes().unwrap();
        let child_txid = child.txid_hex().unwrap();
        let err = validate_raw_tx_against_store(&store, &child_raw).unwrap_err();
        assert!(err.to_string().contains("broadcast"), "unexpected: {err}");

        // 3. Spoofed BUMP claiming height 0 for a non-genesis tx MUST fail verify_beef_spv_in_store.
        let mut spoofed = Beef::default();
        spoofed.merge_raw_tx(&child_raw).unwrap();
        spoofed.bumps.push(make_single_tx_bump(&child_txid, 0));
        spoofed.link_matching_bumps();
        assert!(verify_beef_spv_in_store(
            &store,
            &spoofed,
            Some(&child_txid),
            Network::Mainnet,
            HashMap::new(),
        )
        .is_err());

        // 4. txid-only stub in BEEF MUST fail both verify_beef_spv_in_store and validate_beef_unproven_txs.
        let mut stub_beef = Beef::default();
        stub_beef.merge_raw_tx(&child_raw).unwrap();
        stub_beef.fill_missing_inputs_as_txid_only(&child_txid);
        assert!(validate_beef_unproven_txs(&store, &stub_beef, std::slice::from_ref(&child_txid)).is_err());
        assert!(verify_beef_spv_in_store(
            &store,
            &stub_beef,
            Some(&child_txid),
            Network::Mainnet,
            HashMap::new(),
        )
        .is_err());

        let _ = std::fs::remove_file(store.path());
    }

    #[test]
    fn confirmed_double_spend_classifier_rejects_loose_conflict_substrings() {
        assert!(!is_confirmed_double_spend_rejection("HTTP 409 Conflict", None, &[]));
        assert!(!is_confirmed_double_spend_rejection("storage lock conflict", None, &[]));
        assert!(!is_confirmed_double_spend_rejection("double check fee", None, &[]));
        assert!(is_confirmed_double_spend_rejection(
            "UTXO_SPENT (70): already spent",
            None,
            &[]
        ));
        assert!(is_confirmed_double_spend_rejection(
            "txn-mempool-conflict",
            None,
            &[]
        ));
        assert!(is_confirmed_double_spend_rejection(
            "generic reason",
            Some(&"aa".repeat(32)),
            &[]
        ));
        assert!(is_confirmed_double_spend_rejection(
            "generic reason",
            None,
            &[format!("{}_0", "bb".repeat(32))]
        ));
    }

    #[tokio::test]
    async fn commit_signed_with_options_nosend_never_enqueues_outbox() {
        let store = temp_store("nosend-pipeline");
        let parent_txid = "e1".repeat(32);
        let op = format!("{parent_txid}.0");
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": parent_txid, "status": "completed", "isOutgoing": false, "satoshis": 10000, "rawTx": "AQIDBA==" }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 10000, "basketId": 1, "spendable": true, "change": true }]
            }
        });
        handcash_storage::import_brc38_json(&store, &doc.to_string(), 1_000).unwrap();

        let mut freshness = HoldingFreshness::default();
        freshness.mark_checked(1_500);
        let draft = DraftPlan::reserve(Arc::clone(&store), "nosend-pipe-1", std::slice::from_ref(&op), 2_000, 30_000).unwrap();
        let hydrated = draft.hydrate(None, false, 2_000).await.unwrap();
        let verified = hydrated.verify_holding(&freshness).unwrap();
        let signed = verified
            .commit_signed_with_options(
                "e2".repeat(32),
                "noSend tx".into(),
                "action".into(),
                -100,
                100,
                None,
                None,
                Vec::new(),
                vec![9, 9],
                vec![8, 8],
                3_000,
                false,
                Vec::new(),
            )
            .unwrap();
        assert_eq!(signed.txid, "e2".repeat(32));
        assert!(
            store.list_due_outbox(9_999_999, 32).unwrap().is_empty(),
            "HC-S11-01: noSend commit must never enqueue durable broadcast outbox"
        );
        let _ = std::fs::remove_file(store.path());
    }

    #[test]
    fn upgrade_beef_from_local_store_respects_tx_and_byte_caps() {
        let store = temp_store("local-upgrade-cap");
        let mut prev_txid = "11".repeat(32);
        let mut tip_raw = Vec::new();
        let mut tip_txid = String::new();
        for i in 0..(MAX_LOCAL_BEEF_UPGRADE_TXS + 30) {
            let (txid, raw) = make_test_tx(&prev_txid, 0, 1_000 + i as u64);
            store.upsert_tx_blob(&txid, "raw_tx", &raw, 1_000).unwrap();
            prev_txid = txid.clone();
            tip_txid = txid;
            tip_raw = raw;
        }
        let mut beef = Beef::default();
        beef.merge_raw_tx(&tip_raw).unwrap();
        upgrade_beef_from_local_store(&store, &mut beef, std::slice::from_ref(&tip_txid));
        assert!(
            beef.txs.len() <= MAX_LOCAL_BEEF_UPGRADE_TXS,
            "local BEEF upgrade must cap merged unproven ancestors (got {})",
            beef.txs.len()
        );
        let _ = std::fs::remove_file(store.path());
    }
}
