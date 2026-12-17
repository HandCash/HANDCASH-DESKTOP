// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-264 / BRC-265 Automatic BRC-29 Inbox Sweep & Exposed-Key Isolation Engine.
//!
//! Treats incoming counterparty-derived BRC-29/42 payments (`unexposed_counterparty`)
//! and public-Identity-Key-rooted outputs (`identity_rooted`) as an inbox (`TIER_1`),
//! automatically sweeping them into fresh `UNUSED` `TIER_0_SELF_HASH_LOCKED` denominated
//! `vault_bills` under `R_unexposed` while enforcing:
//! - Self-funded fees ONLY (zero `TIER_0` fee subsidy)
//! - Strict privacy-context isolation (never co-spending distinct counterparties)
//! - All-or-nothing key-group inclusion (BRC-264 §4.1)
//! - Isolated sweep / `EXPOSED_DUST` quarantine for re-funded retired keys (BRC-264 §4.3)
//! - Policy-driven batching, thresholds, and UTXO bloat caps (BRC-265 §4 & §5)

use crate::bills::{
    build_brc265_bill_output, classify_utxo_hygiene, decompose_into_bills, shuffle_with_csprng,
    BillDecomposition, BillPolicy, DenominationInventory, HygieneTier,
};
use crate::engine::{EngineError, WalletEngine};
use crate::layers::HoldingFreshness;
use crate::projector::{DirtySlices, ViewProjector};
use crate::scheduler::WorkScheduler;
use crate::send::{derive_utxo_signing_key_with_bill_root, DEFAULT_SAT_PER_KB};
use crate::spend_pipeline::{validate_beef_unproven_txs, DraftPlan, SpendPipelineError};
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::signer::{
    estimate_p2pkh_fee, p2pkh_locking_script_from_pubkey, sign_p2pkh_input, verify_p2pkh_input,
    SIGHASH_ALL_FORKID,
};
use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
use handcash_net::{Broadcaster, ChainFetcher, TxSourceKind};
use handcash_primitives::keys::{BillRole, KeyDeriver, UnexposedBillRoot};
use handcash_storage::{AccountStore, NewOutputSpec, SpendingKeyRecord, UtxoRecord};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const P2PKH_SCRIPT_LEN: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepKind {
    /// Automatic BRC-29 / counterparty / identity-rooted inbox sweep (`TIER_1` -> `TIER_0`).
    InboxVaultSweep,
    /// Mandatory isolated sweep of an exposed/retired key or bare P2PK (`TIER_2`/`TIER_3` -> `TIER_0`).
    ExposedKeyIsolatedSweep,
}

/// A single planned, isolated, self-funded sweep transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSweep {
    pub kind: SweepKind,
    pub privacy_context: String,
    pub inputs: Vec<UtxoRecord>,
    pub gross_sats: u64,
    pub estimated_fee_sats: u64,
    pub decomposition: BillDecomposition,
}

/// A sub-economic `TIER_1` UTXO deferred rather than subsidized by `TIER_0` bills.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeferredDustEntry {
    pub outpoint: String,
    pub satoshis: u64,
    pub privacy_context: String,
    pub tag: String,
}

/// Pure planning output of [`plan_inbox_sweeps`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepPlan {
    pub sweeps: Vec<PlannedSweep>,
    pub deferred_dust: Vec<DeferredDustEntry>,
    pub exposed_dust_to_quarantine: Vec<String>,
}

/// Execution result of [`WalletEngine::run_inbox_sweep_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepPassSummary {
    pub swept_txids: Vec<String>,
    pub swept_input_count: usize,
    pub created_bill_count: usize,
    pub total_fee_sats: u64,
    pub deferred_dust_count: usize,
    pub quarantined_exposed_dust_count: usize,
}

fn dummy_p2pkh_outputs(count: usize) -> Vec<TxOutput> {
    (0..count.max(1))
        .map(|_| TxOutput {
            satoshis: 0,
            locking_script: vec![0u8; P2PKH_SCRIPT_LEN],
        })
        .collect()
}

/// Iteratively compute self-funded sweep fee and bill decomposition so that
/// `decomposition.total_emitted() + final_fee == gross_sats` (never subsidizing from `TIER_0`).
fn solve_self_funded_sweep(
    input_count: usize,
    gross_sats: u64,
    inventory: &DenominationInventory,
    policy: &BillPolicy,
    sat_per_kb: u64,
    allow_below_min_bill_for_exposed: bool,
) -> Option<(u64, BillDecomposition)> {
    let rate = if sat_per_kb == 0 {
        DEFAULT_SAT_PER_KB
    } else {
        sat_per_kb
    };
    let floor = if allow_below_min_bill_for_exposed {
        policy.dust_threshold_sats
    } else {
        policy.min_bill_sats
    };

    // Check minimum 1-output economic viability first.
    let min_fee = estimate_p2pkh_fee(input_count, &dummy_p2pkh_outputs(1), rate);
    if gross_sats < min_fee.saturating_add(floor) {
        return None;
    }

    // Fixed-point iteration (converges in 1-2 steps).
    let mut est_outputs = 1usize;
    let mut last_decomp = None;
    let mut last_fee = min_fee;
    for _ in 0..4 {
        let fee = estimate_p2pkh_fee(input_count, &dummy_p2pkh_outputs(est_outputs), rate);
        if gross_sats < fee.saturating_add(floor) {
            // Too small for multi-output split; fall back to 1-output sweep.
            let net = gross_sats.saturating_sub(min_fee);
            if net < floor {
                return None;
            }
            let single = BillDecomposition {
                bills: if policy.ladder.contains(&net) && net >= policy.min_bill_sats {
                    vec![net]
                } else {
                    Vec::new()
                },
                remainder: if policy.ladder.contains(&net) && net >= policy.min_bill_sats {
                    None
                } else {
                    Some(net)
                },
                absorbed_to_fee: 0,
            };
            return Some((min_fee, single));
        }
        let net = gross_sats - fee;
        let decomp = decompose_into_bills(net, inventory, policy);
        let out_count = decomp.all_outputs().len();
        if out_count == 0 {
            return None;
        }
        let final_fee = fee.saturating_add(decomp.absorbed_to_fee);
        last_fee = final_fee;
        last_decomp = Some(decomp);
        if out_count == est_outputs {
            break;
        }
        est_outputs = out_count;
    }
    let decomp = last_decomp?;
    // Ensure actual serialized output count fee is covered.
    let actual_out_count = decomp.all_outputs().len();
    let required_fee = estimate_p2pkh_fee(input_count, &dummy_p2pkh_outputs(actual_out_count), rate);
    if last_fee < required_fee {
        // Re-decompose conservatively with the required fee.
        if gross_sats < required_fee.saturating_add(floor) {
            return None;
        }
        let net = gross_sats - required_fee;
        let decomp2 = decompose_into_bills(net, inventory, policy);
        if decomp2.all_outputs().is_empty() {
            return None;
        }
        let final_fee = required_fee.saturating_add(decomp2.absorbed_to_fee);
        return Some((final_fee, decomp2));
    }
    Some((last_fee, decomp))
}

/// Pure, deterministic planner for BRC-264/265 automatic inbox sweeps and exposed-key isolation.
///
/// Invariants enforced:
/// 1. `TIER_0_SELF_HASH_LOCKED` outputs are NEVER included as sweep inputs or fee subsidies.
/// 2. `TIER_1` UTXOs from distinct counterparties / privacy contexts are NEVER co-spent.
/// 3. All UTXOs sharing a `pubKeyHash` are treated as an indivisible all-or-nothing key-group.
/// 4. `TIER_2`/`TIER_3` exposed keys are swept strictly in isolation (never co-spent with other keys),
///    and sub-economic `TIER_2` re-funding is quarantined as `EXPOSED_DUST`.
/// 5. Sub-economic `TIER_1` UTXOs are tagged `SWEEP_DEFERRED_DUST` and never subsidized.
pub fn plan_inbox_sweeps(
    utxos: &[(UtxoRecord, Option<Vec<u8>>, i64)],
    key_records: &HashMap<String, SpendingKeyRecord>,
    identity_pubkey_hex: Option<&str>,
    policy: &BillPolicy,
    sat_per_kb: u64,
    now_ms: i64,
) -> SweepPlan {
    let mut plan = SweepPlan::default();

    // Classify every UTXO once.
    let classified: Vec<(&UtxoRecord, crate::bills::UtxoHygiene, i64)> = utxos
        .iter()
        .map(|(u, script, created_at_ms)| {
            let pkh = script
                .as_deref()
                .and_then(crate::bills::extract_p2pkh_hash)
                .map(|h| handcash_primitives::encoding::encode_hex(&h));
            let key_rec = pkh.as_deref().and_then(|k| key_records.get(k));
            let hyg = classify_utxo_hygiene(u, script.as_deref(), key_rec, identity_pubkey_hex);
            (u, hyg, *created_at_ms)
        })
        .collect();

    // Build mutable projected TIER_0 denomination inventory so multiple sweeps in one pass
    // stay balanced and respect `max_bills_per_denom` / `max_total_bills`.
    let mut inventory = DenominationInventory::from_utxos(
        classified.iter().map(|(u, h, _)| (*u, h)),
    );

    // Partition exposed keys (isolated per key) and TIER_1 inbox (grouped by privacy_context -> pubKeyHash).
    let mut exposed_groups: BTreeMap<String, Vec<&UtxoRecord>> = BTreeMap::new();
    type Tier1ContextBuckets<'a> = BTreeMap<String, BTreeMap<String, Vec<(&'a UtxoRecord, i64)>>>;
    let mut tier1_by_context: Tier1ContextBuckets<'_> = BTreeMap::new();

    for (utxo, hyg, created_at_ms) in &classified {
        match hyg.tier {
            HygieneTier::Tier0SelfHashLocked => {
                // Clean TIER_0 vault bill: never touched by inbox sweeps.
            }
            HygieneTier::Tier2ExposedP2pkh | HygieneTier::Tier3BarePubkey => {
                exposed_groups
                    .entry(hyg.privacy_context.clone())
                    .or_default()
                    .push(*utxo);
            }
            HygieneTier::Tier1CounterpartyHashLocked => {
                let key_group_id = hyg
                    .pub_key_hash
                    .clone()
                    .unwrap_or_else(|| format!("op:{}", utxo.outpoint));
                tier1_by_context
                    .entry(hyg.privacy_context.clone())
                    .or_default()
                    .entry(key_group_id)
                    .or_default()
                    .push((*utxo, *created_at_ms));
            }
        }
    }

    // 1. Mandatory isolated sweeps for EXPOSED / RETIRED re-funded keys & bare P2PK (highest priority).
    for (ctx, group) in exposed_groups {
        if plan.sweeps.len() >= policy.max_sweeps_per_pass {
            break;
        }
        let gross_sats: u64 = group.iter().map(|u| u.satoshis).sum();
        if let Some((fee, decomp)) =
            solve_self_funded_sweep(group.len(), gross_sats, &inventory, policy, sat_per_kb, true)
        {
            for &b in &decomp.bills {
                *inventory.counts.entry(b).or_insert(0) += 1;
                inventory.total_bills += 1;
            }
            if decomp.remainder.is_some() {
                inventory.total_bills += 1;
            }
            plan.sweeps.push(PlannedSweep {
                kind: SweepKind::ExposedKeyIsolatedSweep,
                privacy_context: ctx,
                inputs: group.into_iter().cloned().collect(),
                gross_sats,
                estimated_fee_sats: fee,
                decomposition: decomp,
            });
        } else {
            // BRC-264 §4.3: sub-economic re-funding to a retired/exposed key -> quarantine as EXPOSED_DUST.
            for u in group {
                plan.exposed_dust_to_quarantine.push(u.outpoint.clone());
            }
        }
    }

    // 2. Policy-driven, privacy-context-isolated TIER_1 inbox sweeps.
    let max_inputs = policy.max_inputs_per_sweep.max(1);
    let max_age_ms = (policy.max_tier1_age_secs as i64).saturating_mul(1_000);

    for (ctx, key_groups_map) in tier1_by_context {
        if plan.sweeps.len() >= policy.max_sweeps_per_pass {
            break;
        }

        // Flatten key-groups while preserving indivisibility: each key-group is added whole or not at all.
        let mut key_groups: Vec<Vec<(&UtxoRecord, i64)>> = key_groups_map.into_values().collect();
        // Largest key-groups first for clean batching.
        key_groups.sort_by(|a, b| {
            let sa: u64 = a.iter().map(|(u, _)| u.satoshis).sum();
            let sb: u64 = b.iter().map(|(u, _)| u.satoshis).sum();
            sb.cmp(&sa)
        });

        let mut batch: Vec<UtxoRecord> = Vec::new();
        let mut oldest_ms: i64 = i64::MAX;
        let mut batch_gross: u64 = 0;

        for kg in key_groups {
            if !batch.is_empty() && batch.len() + kg.len() > max_inputs {
                // Do not split a key-group across batches; leave remaining key-groups for next pass.
                break;
            }
            for (u, created_ms) in kg {
                oldest_ms = oldest_ms.min(created_ms);
                batch_gross = batch_gross.saturating_add(u.satoshis);
                batch.push(u.clone());
            }
        }

        if batch.is_empty() {
            continue;
        }

        // Check BRC-265 §4.1 triggers: post-receipt value, aggregate exposure, or age threshold.
        let age_ms = now_ms.saturating_sub(oldest_ms);
        let trigger_fired = batch_gross >= policy.min_sweep_value_sats
            || batch_gross >= policy.max_tier1_exposure_sats
            || (max_age_ms > 0 && age_ms >= max_age_ms);

        if !trigger_fired {
            // Sub-threshold TIER_1 UTXOs: check if economically sweepable at all, otherwise tag SWEEP_DEFERRED_DUST.
            let min_fee = estimate_p2pkh_fee(
                batch.len(),
                &dummy_p2pkh_outputs(1),
                if sat_per_kb == 0 { DEFAULT_SAT_PER_KB } else { sat_per_kb },
            );
            if batch_gross < min_fee.saturating_add(policy.min_bill_sats) {
                for u in batch {
                    plan.deferred_dust.push(DeferredDustEntry {
                        outpoint: u.outpoint,
                        satoshis: u.satoshis,
                        privacy_context: ctx.clone(),
                        tag: "sweep:deferred_dust".to_string(),
                    });
                }
            }
            continue;
        }

        if let Some((fee, decomp)) =
            solve_self_funded_sweep(batch.len(), batch_gross, &inventory, policy, sat_per_kb, false)
        {
            for &b in &decomp.bills {
                *inventory.counts.entry(b).or_insert(0) += 1;
                inventory.total_bills += 1;
            }
            if decomp.remainder.is_some() {
                inventory.total_bills += 1;
            }
            plan.sweeps.push(PlannedSweep {
                kind: SweepKind::InboxVaultSweep,
                privacy_context: ctx,
                inputs: batch,
                gross_sats: batch_gross,
                estimated_fee_sats: fee,
                decomposition: decomp,
            });
        } else {
            for u in batch {
                plan.deferred_dust.push(DeferredDustEntry {
                    outpoint: u.outpoint,
                    satoshis: u.satoshis,
                    privacy_context: ctx.clone(),
                    tag: "sweep:deferred_dust".to_string(),
                });
            }
        }
    }

    plan
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn map_spend_err(e: SpendPipelineError) -> EngineError {
    match e {
        SpendPipelineError::Storage(s) => EngineError::Storage(s),
        other => EngineError::InvalidParam(other.to_string()),
    }
}

impl WalletEngine {
    /// Execute one policy-driven BRC-29 inbox sweep & exposed-key isolation pass for the active account.
    ///
    /// Runs through the compile-time-safe `DraftPlan -> HydratedPlan -> VerifiedPlan -> commit_signed`
    /// pipeline, producing fresh `UNUSED` `TIER_0_SELF_HASH_LOCKED` denominated `vault_bills` under
    /// `R_unexposed` with CSPRNG-shuffled output ordering and atomic key retirement BEFORE broadcast.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_inbox_sweep_pass(
        &self,
        account_id: &str,
        generation: u64,
        deriver: &KeyDeriver,
        bill_root: &UnexposedBillRoot,
        policy: &BillPolicy,
        sat_per_kb: u64,
        broadcast: bool,
    ) -> Result<SweepPassSummary, EngineError> {
        let (store, holding) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: generation,
                });
            }
            (Arc::clone(&active.store), Arc::clone(&active.holding))
        };

        let expected_account = account_id.to_string();
        let fence = || -> Result<(), EngineError> {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != expected_account {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: generation,
                });
            }
            let freshness = active.holding.lock().unwrap_or_else(|e| e.into_inner());
            if freshness.needs_check() {
                return Err(EngineError::InvalidParam(
                    "holding freshness requires re-check before sweep".into(),
                ));
            }
            Ok(())
        };

        run_inbox_sweep_with_context(
            account_id,
            generation,
            &store,
            &holding,
            self.scheduler(),
            &self.fetcher,
            &self.broadcaster,
            &self.projector,
            deriver,
            bill_root,
            policy,
            sat_per_kb,
            broadcast,
            &fence,
        )
        .await
    }
}

/// Shared inbox sweep executor used by both `WalletEngine::run_inbox_sweep_pass`
/// and the unified Lane 3 background runtime.
///
/// Enforces `check_fence` (account/generation/cancellation/holding) before every
/// reserve, sign, commit, and broadcast step (`HC-S13-03`) and serializes the
/// critical spend/sign/commit/broadcast section through `WorkScheduler::run_spend`
/// (`HC-S12-06`, `HC-S13-05`).
#[allow(clippy::too_many_arguments)]
pub async fn run_inbox_sweep_with_context<F>(
    account_id: &str,
    generation: u64,
    store: &Arc<AccountStore>,
    holding: &Arc<Mutex<HoldingFreshness>>,
    scheduler: &WorkScheduler,
    base_fetcher: &ChainFetcher,
    base_broadcaster: &Broadcaster,
    projector: &ViewProjector,
    deriver: &KeyDeriver,
    bill_root: &UnexposedBillRoot,
    policy: &BillPolicy,
    sat_per_kb: u64,
    broadcast: bool,
    check_fence: &F,
) -> Result<SweepPassSummary, EngineError>
where
    F: Fn() -> Result<(), EngineError> + Sync,
{
        check_fence()?;

        let ts = now_ms();
        let released_expired = store.release_expired_reservations(ts).unwrap_or(0);
        let utxos = store.list_spendable_funding_utxos_with_scripts()?;
        let script_by_outpoint: HashMap<String, Vec<u8>> = utxos
            .iter()
            .filter_map(|(u, s, _)| s.as_ref().map(|bytes| (u.outpoint.clone(), bytes.clone())))
            .collect();
        let key_map: HashMap<String, SpendingKeyRecord> = store
            .list_spending_keys()?
            .into_iter()
            .map(|r| (r.pub_key_hash.clone(), r))
            .collect();
        let identity_hex = deriver.root_key().public_key_hex().ok();

        let plan = plan_inbox_sweeps(
            &utxos,
            &key_map,
            identity_hex.as_deref(),
            policy,
            sat_per_kb,
            ts,
        );

        let mut summary = SweepPassSummary {
            deferred_dust_count: plan.deferred_dust.len(),
            ..Default::default()
        };

        // Quarantine sub-economic EXPOSED_DUST on retired keys (BRC-264 §4.3).
        for op in &plan.exposed_dust_to_quarantine {
            if store.quarantine_utxo(op, ts).is_ok() {
                summary.quarantined_exposed_dust_count += 1;
            }
        }

        if plan.sweeps.is_empty() {
            if released_expired > 0 {
                projector.mark_dirty(
                    account_id,
                    generation,
                    DirtySlices {
                        balance: true,
                        activity: false,
                        items: false,
                        sync: false,
                    },
                    store.balance_summary().ok(),
                );
            }
            return Ok(summary);
        }

        let is_testnet = account_id.starts_with("test:") || base_broadcaster.is_testnet();
        let fetcher = base_fetcher.with_testnet(is_testnet);
        let broadcaster = base_broadcaster.with_testnet(is_testnet);

        for (sweep_idx, planned) in plan.sweeps.into_iter().enumerate() {
            check_fence()?;
            if scheduler.is_spend_active() {
                break;
            }
            // Pre-verify local signing keys against cached scripts BEFORE reserving UTXOs,
            // so unsignable/unkeyed outputs never get locked in `reserved` or stall in hydration.
            let precheck_ok = planned.inputs.iter().all(|utxo| {
                let Ok(privkey) = derive_utxo_signing_key_with_bill_root(deriver, Some(bill_root), utxo) else {
                    return false;
                };
                let Ok(pubkey) = privkey.public_key_compressed() else {
                    return false;
                };
                let expected_lock = p2pkh_locking_script_from_pubkey(&pubkey);
                match script_by_outpoint.get(&utxo.outpoint) {
                    Some(cached_script) => {
                        handcash_bitcoin::recover::script_pays_lock(cached_script, &expected_lock)
                    }
                    None => true,
                }
            });
            if !precheck_ok {
                continue;
            }
            let outpoints: Vec<String> = planned.inputs.iter().map(|u| u.outpoint.clone()).collect();
            let sweep_ts = now_ms();
            let intent_id = format!("sweep-{sweep_ts}-{sweep_idx}-{}", outpoints.len());

            let draft = match DraftPlan::reserve(Arc::clone(store), &intent_id, &outpoints, sweep_ts, 60_000) {
                Ok(d) => d,
                Err(_) => continue,
            };
            let hydrated = match draft.hydrate(Some(&fetcher), true, sweep_ts).await {
                Ok(h) => h,
                Err(_) => continue,
            };
            // Re-check account/generation/cancellation fence after network hydration (`HC-S13-03`).
            check_fence()?;
            if scheduler.is_spend_active() {
                drop(hydrated);
                break;
            }

            // Serialize the sign -> commit -> broadcast critical section on Lane 0 (`HC-S12-06`, `HC-S13-05`).
            let step_outcome: Result<Option<(String, usize, usize, u64)>, EngineError> = scheduler
                .run_spend(|| async {
                    check_fence()?;
                    let verified = {
                        let freshness = holding.lock().unwrap_or_else(|e| e.into_inner());
                        match hydrated.verify_holding(&freshness) {
                            Ok(v) => v,
                            Err(e) => return Err(map_spend_err(e)),
                        }
                    };

                    let mut beef = Beef::default();
                    let mut merge_ok = true;
                    for (kind, bytes) in verified.sources().values() {
                        let res = match kind {
                            TxSourceKind::Beef => Beef::from_bytes(bytes).map(|p| beef.merge_beef(p)),
                            TxSourceKind::RawTx => beef.merge_raw_tx(bytes).map(|_| ()),
                        };
                        if res.is_err() {
                            merge_ok = false;
                            break;
                        }
                    }
                    if !merge_ok {
                        return Ok(None);
                    }

                    // Verify every input's unproven ancestry (no rejected/invalidated ancestors and
                    // valid unproven P2PKH signatures) BEFORE allocating vault bills or signing.
                    let mut ancestry_ok = true;
                    for utxo in &planned.inputs {
                        let tid_norm = utxo.txid.trim().to_ascii_lowercase();
                        if let Err(verr) =
                            validate_beef_unproven_txs(store, &beef, std::slice::from_ref(&tid_norm))
                        {
                            let _ = store.quarantine_invalid_cached_tx(&tid_norm, &verr.to_string(), sweep_ts);
                            ancestry_ok = false;
                        }
                    }
                    if !ancestry_ok {
                        return Ok(None);
                    }

                    // Verify every input key matches its locking script before allocating vault bills.
                    let mut keys_ok = true;
                    for utxo in &planned.inputs {
                        let Some(parent) = beef.find_tx(&utxo.txid) else {
                            keys_ok = false;
                            break;
                        };
                        let Some(prev_out) = parent.outputs.get(utxo.vout as usize) else {
                            keys_ok = false;
                            break;
                        };
                        let Ok(privkey) = derive_utxo_signing_key_with_bill_root(deriver, Some(bill_root), utxo) else {
                            keys_ok = false;
                            break;
                        };
                        let Ok(pubkey) = privkey.public_key_compressed() else {
                            keys_ok = false;
                            break;
                        };
                        let expected_lock = p2pkh_locking_script_from_pubkey(&pubkey);
                        if !handcash_bitcoin::recover::script_pays_lock(&prev_out.locking_script, &expected_lock) {
                            keys_ok = false;
                            break;
                        }
                    }
                    if !keys_ok {
                        return Ok(None);
                    }

                    // Enforce fence immediately before bill allocation & signing (`HC-S13-03`).
                    check_fence()?;

                    // Allocate fresh UNUSED R_unexposed / vault_bills outputs and shuffle with CSPRNG.
                    let amounts = planned.decomposition.all_outputs();
                    let mut paired_outputs: Vec<(TxOutput, NewOutputSpec)> = Vec::with_capacity(amounts.len());
                    for (i, sats) in amounts.into_iter().enumerate() {
                        let (tx_out, spec, _key_rec) = build_brc265_bill_output(
                            bill_root,
                            store,
                            BillRole::VaultBills,
                            i as u32,
                            sats,
                            true,
                            sweep_ts,
                        )?;
                        paired_outputs.push((tx_out, spec));
                    }
                    shuffle_with_csprng(&mut paired_outputs);

                    let mut tx_outputs: Vec<TxOutput> = Vec::with_capacity(paired_outputs.len());
                    let mut new_outputs: Vec<NewOutputSpec> = Vec::with_capacity(paired_outputs.len());
                    for (vout, (tx_out, mut spec)) in paired_outputs.into_iter().enumerate() {
                        spec.vout = vout as u32;
                        tx_outputs.push(tx_out);
                        new_outputs.push(spec);
                    }

                    let tx_inputs: Vec<TxInput> = planned
                        .inputs
                        .iter()
                        .map(|u| TxInput {
                            prev_txid: u.txid.clone(),
                            prev_vout: u.vout,
                            unlocking_script: Vec::new(),
                            sequence: 0xffff_ffff,
                        })
                        .collect();
                    let mut tx = Transaction {
                        version: 1,
                        inputs: tx_inputs,
                        outputs: tx_outputs,
                        lock_time: 0,
                    };

                    // Sign every input with RFC 6979 deterministic ECDSA and self-verify.
                    for (idx, utxo) in planned.inputs.iter().enumerate() {
                        check_fence()?;
                        let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                            EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
                        })?;
                        let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                            EngineError::InvalidParam(format!("Parent output {}:{} out of range", utxo.txid, utxo.vout))
                        })?;
                        let privkey = derive_utxo_signing_key_with_bill_root(deriver, Some(bill_root), utxo)?;
                        sign_p2pkh_input(
                            &mut tx,
                            idx,
                            &privkey,
                            &prev_out.locking_script,
                            prev_out.satoshis,
                            SIGHASH_ALL_FORKID,
                        )
                        .map_err(|e| EngineError::InvalidParam(format!("sweep sign_p2pkh_input failed: {e}")))?;
                        let valid = verify_p2pkh_input(&tx, idx, &prev_out.locking_script, prev_out.satoshis)
                            .map_err(|e| EngineError::InvalidParam(format!("sweep verify_p2pkh_input failed: {e}")))?;
                        if !valid {
                            return Err(EngineError::InvalidParam(format!(
                                "Sweep input {idx} failed local signature verification"
                            )));
                        }
                    }

                    let raw_tx = tx
                        .to_bytes()
                        .map_err(|e| EngineError::InvalidParam(format!("sweep tx serialization failed: {e}")))?;
                    let txid = beef
                        .merge_raw_tx(&raw_tx)
                        .map_err(|e| EngineError::InvalidParam(format!("sweep BEEF merge failed: {e}")))?;
                    let atomic_beef = beef
                        .to_atomic_bytes(&txid)
                        .map_err(|e| EngineError::InvalidParam(format!("sweep AtomicBEEF build failed: {e}")))?;

                    // Enforce fence immediately before point-of-no-return SQLite commit (`HC-S13-03`).
                    check_fence()?;

                    let description = match planned.kind {
                        SweepKind::InboxVaultSweep => "Vault sweep to denominated bills".to_string(),
                        SweepKind::ExposedKeyIsolatedSweep => "Isolated sweep of exposed key".to_string(),
                    };
                    let bill_count = new_outputs.len();
                    let signed = verified
                        .commit_signed(
                            txid.clone(),
                            description,
                            "sweep".to_string(),
                            -(planned.estimated_fee_sats as i64),
                            planned.estimated_fee_sats,
                            None,
                            None,
                            new_outputs,
                            raw_tx,
                            atomic_beef.clone(),
                            sweep_ts,
                        )
                        .map_err(map_spend_err)?;

                    // Enforce fence immediately before network broadcast (`HC-S13-03`).
                    if broadcast {
                        check_fence()?;
                        let verdict = broadcaster.post_beef(&atomic_beef).await;
                        let drain_ts = now_ms();
                        crate::send::apply_immediate_broadcast_verdict(store, &signed.txid, &verdict, drain_ts);
                    }

                    Ok(Some((txid, planned.inputs.len(), bill_count, planned.estimated_fee_sats)))
                })
                .await;

            if let Some((txid, input_count, bill_count, fee_sats)) = step_outcome? {
                summary.swept_txids.push(txid);
                summary.swept_input_count += input_count;
                summary.created_bill_count += bill_count;
                summary.total_fee_sats = summary.total_fee_sats.saturating_add(fee_sats);
            }
        }

        if released_expired > 0
            || !summary.swept_txids.is_empty()
            || summary.quarantined_exposed_dust_count > 0
        {
            projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: true,
                    activity: true,
                    items: false,
                    sync: false,
                },
                store.balance_summary().ok(),
            );
        }

        Ok(summary)
}

#[cfg(test)]
mod fence_tests {
    use super::*;
    use crate::layers::FreshnessGap;
    use handcash_primitives::keys::SecretKeyBytes;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn inbox_sweep_aborts_cleanly_when_cancellation_fence_trips() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-sweep-fence-{nanos}.sqlite3"));
        let store = Arc::new(AccountStore::open(&path, 1).unwrap());
        let holding = Arc::new(Mutex::new(HoldingFreshness::default()));
        holding.lock().unwrap().mark_checked(1_000);
        let scheduler = WorkScheduler::new();
        let fetcher = ChainFetcher::new(true).unwrap();
        let broadcaster = Broadcaster::new(fetcher.client().clone(), fetcher.limiter().clone(), true);
        let projector = ViewProjector::default();
        let deriver = KeyDeriver::new(SecretKeyBytes::random());
        let bill_root = UnexposedBillRoot::from_account_key_fallback(deriver.root_key(), 0).unwrap();
        let policy = BillPolicy::default();

        // 1. Pre-cancelled fence must fail closed immediately.
        let cancelled = AtomicBool::new(true);
        let fence = || -> Result<(), EngineError> {
            if cancelled.load(Ordering::Acquire) {
                return Err(EngineError::InvalidParam("sweep cancelled".into()));
            }
            Ok(())
        };
        let err = run_inbox_sweep_with_context(
            "main:acct-test",
            1,
            &store,
            &holding,
            &scheduler,
            &fetcher,
            &broadcaster,
            &projector,
            &deriver,
            &bill_root,
            &policy,
            DEFAULT_SAT_PER_KB,
            false,
            &fence,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));

        // 2. Holding freshness gap (displaced/lock) must also trip the fence.
        holding.lock().unwrap().record_gap(FreshnessGap::Lock);
        let holding_check = Arc::clone(&holding);
        let gap_fence = move || -> Result<(), EngineError> {
            if holding_check.lock().unwrap().needs_check() {
                return Err(EngineError::InvalidParam("holding gap".into()));
            }
            Ok(())
        };
        let err2 = run_inbox_sweep_with_context(
            "main:acct-test",
            1,
            &store,
            &holding,
            &scheduler,
            &fetcher,
            &broadcaster,
            &projector,
            &deriver,
            &bill_root,
            &policy,
            DEFAULT_SAT_PER_KB,
            false,
            &gap_fence,
        )
        .await
        .unwrap_err();
        assert!(err2.to_string().contains("holding gap"));

        let _ = std::fs::remove_file(&path);
    }
}
