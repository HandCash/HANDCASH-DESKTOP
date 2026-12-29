// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Native BSV send orchestration over `spend_pipeline`, `handcash-bitcoin`
//! P2PKH/BRC-42 signing, AtomicBEEF assembly, atomic SQLite `commit_signed`,
//! and `Broadcaster::post_beef` (Arcade -> Bitails fallback).

use crate::bills::{
    build_brc265_bill_output, classify_utxo_hygiene, decompose_into_bills, extract_p2pkh_hash,
    shuffle_with_csprng, BillPolicy, DenominationInventory, HygieneTier,
};
use crate::engine::{EngineError, WalletEngine};
use crate::projector::DirtySlices;
use crate::spend_pipeline::{
    is_confirmed_double_spend_rejection, upgrade_beef_from_local_store, validate_beef_unproven_txs,
    DraftPlan, SpendPipelineError,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::reverse_32;
use handcash_bitcoin::signer::{
    estimate_p2pkh_fee, estimate_tx_fee_with_input_sizes, p2pkh_locking_script_from_pubkey,
    sign_p2pkh_input, sign_p2pkh_input_cached, sign_p2pkh_input_cached_with_pubkey,
    verify_p2pkh_input_cached, Bip143DigestCache, DEFAULT_BSV_DUST_THRESHOLD_SATS,
    SIGHASH_ALL_FORKID,
};
#[cfg(test)]
use handcash_bitcoin::signer::verify_p2pkh_input;
use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
use handcash_net::{BroadcastVerdict, TxSourceKind};
use handcash_primitives::encoding::{double_sha256, encode_hex, sha256};
use handcash_primitives::keys::{
    BillRole, Counterparty, KeyDeriver, SecretKeyBytes, UnexposedBillRoot,
};
use handcash_storage::{AccountStore, NewOutputSpec, SpendingKeyRecord, UtxoRecord, UtxoState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Canonical BRC-29 payment protocol (`[2, "3241645161d8"]`).
pub const BRC29_PROTOCOL: (u8, &str) = (2, "3241645161d8");
/// Default BSV fee rate: 100 sat/kB (0.1 sat/byte, minimum 1 sat).
pub const DEFAULT_SAT_PER_KB: u64 = 100;
/// Standard P2PKH locking script length (25 bytes).
const P2PKH_SCRIPT_LEN: usize = 25;
/// Conservative compressed P2PKH unlocking script byte length (push + 73 DER+sighash + push + 33 pubkey).
const P2PKH_UNLOCK_EST_BYTES: usize = 107;

/// Estimate unlocking script byte length for a `CustomInputAuth` variant so fee
/// calculation never underestimates multisig, IPT countersigned, or release unlocks.
fn custom_input_unlock_estimate(auth: &CustomInputAuth) -> usize {
    match auth {
        CustomInputAuth::PreSigned(script) => script.len().max(1),
        CustomInputAuth::ChecksigAllForkid(_) => 74,
        CustomInputAuth::CountersignedIpt { issuer_keys, is_multisig, .. } => {
            let dummy = usize::from(*is_multisig);
            dummy + issuer_keys.len() * 74 + 1 + 74
        }
        CustomInputAuth::IptReleaseSecret { release_secret, .. } => {
            release_secret.len() + 3 + 1 + 74
        }
        CustomInputAuth::IptReleaseKeys { release_keys, .. } => {
            1 + release_keys.len() * 74 + 1 + 74
        }
        CustomInputAuth::IptBeaconIssuer(_) => 75,
        CustomInputAuth::IptBeaconMultisig(keys) => 2 + keys.len() * 74,
        CustomInputAuth::IptBeaconReleaseSecret(secret) => secret.len() + 4,
        CustomInputAuth::IptBeaconReleaseKeys(keys) => 2 + keys.len() * 74,
        CustomInputAuth::PreSignedHolderIptIssuer { holder_unlock_script, issuer_keys, is_multisig } => {
            usize::from(*is_multisig) + issuer_keys.len() * 74 + 1 + holder_unlock_script.len()
        }
        CustomInputAuth::PreSignedHolderIptReleaseSecret { holder_unlock_script, release_secret } => {
            release_secret.len() + 3 + 1 + holder_unlock_script.len()
        }
        CustomInputAuth::PreSignedHolderIptReleaseKeys { holder_unlock_script, release_keys } => {
            1 + release_keys.len() * 74 + 1 + holder_unlock_script.len()
        }
    }
}

/// Single-source-of-truth dust-safe change settlement: returns `Some((fee_sats, change_sats))`
/// when `total_in` covers `fixed_out + fee_no_change`. Sub-dust remainders (`< dust_floor`)
/// are absorbed into the miner fee so no builder can emit a stranded 1-sat change output.
fn settle_change_against_dust(
    total_in: u64,
    fixed_out: u64,
    fee_no_change: u64,
    fee_with_change: u64,
    dust_floor: u64,
) -> Option<(u64, Option<u64>)> {
    if total_in < fixed_out.saturating_add(fee_no_change) {
        return None;
    }
    let needed_with_chg = fixed_out
        .saturating_add(fee_with_change)
        .saturating_add(dust_floor.max(1));
    if total_in >= needed_with_chg {
        Some((fee_with_change, Some(total_in - fixed_out - fee_with_change)))
    } else {
        Some((total_in - fixed_out, None))
    }
}

pub const MAX_SPEND_BEEF_BYTES: usize = 16 * 1024 * 1024;

fn annotate_insufficient_with_reserved(store: &AccountStore, err: EngineError) -> EngineError {
    match err {
        EngineError::InvalidParam(msg) if msg.starts_with("Insufficient funds:") => {
            let reserved_sats = store
                .balance_summary()
                .map(|b| {
                    b.displayed_sats
                        .saturating_sub(b.spendable_sats)
                        .saturating_sub(b.pending_change_sats)
                })
                .unwrap_or(0);
            if reserved_sats > 0 {
                EngineError::InvalidParam(format!(
                    "{msg} ({reserved_sats} sats currently reserved by an in-flight transaction; retry shortly.)"
                ))
            } else {
                EngineError::InvalidParam(msg)
            }
        }
        other => other,
    }
}

pub(crate) fn tx_is_locally_valid_in_store(store: &AccountStore, txid: &str) -> bool {
    let needle = txid.trim().to_ascii_lowercase();
    let Ok(Some((kind, bytes))) = store.get_tx_source_bytes_capped(&needle, MAX_SPEND_BEEF_BYTES) else {
        return true;
    };
    let mut beef = if kind == "beef" {
        match Beef::from_bytes(&bytes) {
            Ok(b) => b,
            Err(_) => return false,
        }
    } else {
        let mut b = Beef::default();
        if b.merge_raw_tx(&bytes).is_err() {
            return false;
        }
        b
    };
    beef.link_matching_bumps();
    upgrade_beef_from_local_store(store, &mut beef, std::slice::from_ref(&needle));
    validate_beef_unproven_txs(store, &beef, std::slice::from_ref(&needle)).is_ok()
}

/// Explicit post-commit broadcast delivery outcome returned to callers (HC-S30-02, HC-S33-01).
///
/// Signed transactions whose initial broadcast hit a retryable outage or non-double-spend
/// policy delay remain durably committed and queued in the outbox (`QueuedForRetry`) rather
/// than returning a plain `Err` or releasing signed inputs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SendDeliveryState {
    #[default]
    NotBroadcast,
    Accepted {
        provider: String,
        status_code: u16,
    },
    QueuedForRetry {
        reason: String,
    },
    Rejected {
        reason: String,
        conflict_txid: Option<String>,
        confirmed_double_spend: bool,
    },
}

pub(crate) fn apply_immediate_broadcast_verdict(
    store: &AccountStore,
    txid: &str,
    verdict: &BroadcastVerdict,
    drain_ts: i64,
) -> (BroadcastVerdict, SendDeliveryState) {
    let due = store.list_due_outbox(drain_ts + 60_000, 32).unwrap_or_default();
    let matching: Vec<_> = due
        .into_iter()
        .filter(|e| e.txid.as_deref() == Some(txid))
        .collect();
    match verdict {
        BroadcastVerdict::Accepted {
            provider,
            status_code,
        } => {
            for entry in matching {
                let _ = store.mark_outbox_delivered(&entry.id, drain_ts);
            }
            let _ = store.update_tx_status_with_arc(txid, "accepted", Some("STORED"), drain_ts);
            (
                verdict.clone(),
                SendDeliveryState::Accepted {
                    provider: provider.clone(),
                    status_code: *status_code,
                },
            )
        }
        BroadcastVerdict::ProvenRejected {
            reason,
            conflict_txid,
            conflict_outpoints,
            ..
        } => {
            // Validly signed transactions are accepted as legitimate and only invalidated on
            // confirmed double-spend or definite permanent consensus/script invalidity;
            // non-double-spend policy rejections on a locally valid tx stay QueuedForRetry
            // so the user's change/balance is never hidden and callers never see a plain Err.
            let confirmed_double_spend = is_confirmed_double_spend_rejection(
                reason,
                conflict_txid.as_deref(),
                conflict_outpoints,
            );
            let permanent_invalid = !confirmed_double_spend
                && (handcash_net::is_definite_permanent_consensus_rejection(reason)
                    || !tx_is_locally_valid_in_store(store, txid));
            if confirmed_double_spend || permanent_invalid {
                let _ = store.mark_tx_rejected_with_conflicts(
                    txid,
                    "proven_rejected",
                    reason,
                    conflict_txid.as_deref(),
                    conflict_outpoints,
                    drain_ts,
                );
                (
                    verdict.clone(),
                    SendDeliveryState::Rejected {
                        reason: reason.clone(),
                        conflict_txid: conflict_txid.clone(),
                        confirmed_double_spend,
                    },
                )
            } else {
                let _ = store.update_tx_status_with_arc(txid, "queued", Some("PENDING_RETRY"), drain_ts);
                for entry in matching {
                    let _ = store.bump_outbox_retry_with_error(
                        &entry.id,
                        drain_ts + 15_000,
                        reason,
                        drain_ts,
                    );
                }
                (
                    BroadcastVerdict::Retryable {
                        reason: reason.clone(),
                    },
                    SendDeliveryState::QueuedForRetry {
                        reason: reason.clone(),
                    },
                )
            }
        }
        BroadcastVerdict::Retryable { reason } => {
            let _ = store.update_tx_status_with_arc(txid, "queued", Some("PENDING_RETRY"), drain_ts);
            for entry in matching {
                let _ = store.bump_outbox_retry_with_error(
                    &entry.id,
                    drain_ts + 15_000,
                    reason,
                    drain_ts,
                );
            }
            (
                verdict.clone(),
                SendDeliveryState::QueuedForRetry {
                    reason: reason.clone(),
                },
            )
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendOutputSpec {
    pub locking_script: Vec<u8>,
    pub satoshis: u64,
}

#[derive(Debug, Clone)]
pub struct SendBsvRequest {
    pub account_id: String,
    pub generation: u64,
    pub outputs: Vec<SendOutputSpec>,
    pub description: String,
    pub counterparty: Option<String>,
    pub app_origin: Option<String>,
    pub sat_per_kb: u64,
    /// When `true`, immediately submits the committed AtomicBEEF through
    /// `Broadcaster::post_beef` (Arcade -> Bitails fallback) and updates outbox status.
    pub broadcast: bool,
    /// Optional mandatory pre-selected inputs placed before funding UTXOs
    /// (e.g. 1-sat collectable tip UTXOs for transfer or burn).
    pub extra_inputs: Vec<UtxoRecord>,
    /// Optional wallet-owned output specs among `outputs` (e.g. burn recovery output)
    /// that must be persisted into `utxos` upon commit.
    pub extra_new_outputs: Vec<NewOutputSpec>,
    /// Optional transaction type label for local activity (`"send"`, `"transfer"`, `"burn"`, `"action"`).
    pub tx_type: Option<String>,
    /// Mark the `items` view projection slice dirty after commit.
    pub mark_items_dirty: bool,
}

#[derive(Debug, Clone)]
pub struct TransferCollectablesRequest {
    pub account_id: String,
    pub generation: u64,
    pub outpoints: Vec<String>,
    pub recipient_locking_script: Vec<u8>,
    pub description: String,
    pub counterparty: Option<String>,
    pub app_origin: Option<String>,
    pub sat_per_kb: u64,
    pub broadcast: bool,
}

#[derive(Debug, Clone)]
pub struct BurnCollectablesRequest {
    pub account_id: String,
    pub generation: u64,
    pub outpoints: Vec<String>,
    pub description: String,
    pub sat_per_kb: u64,
    pub broadcast: bool,
}

#[derive(Debug, Clone)]
pub struct PurchaseMarketListingRequest {
    pub account_id: String,
    pub generation: u64,
    pub item_txid: String,
    pub item_vout: u32,
    pub offer_txid: String,
    pub offer_vout: u32,
    pub item_unlocking_script: Vec<u8>,
    pub offer_unlocking_script: Vec<u8>,
    pub listing_beef: Vec<u8>,
    pub price_sats: u64,
    pub seller_sats: u64,
    pub fee_sats: u64,
    pub seller_locking_script: Vec<u8>,
    pub fee_locking_script: Vec<u8>,
    pub item_origin: String,
    pub item_name: String,
    pub description: String,
    pub app_origin: Option<String>,
    pub sat_per_kb: u64,
    pub broadcast: bool,
}

#[derive(Debug, Clone)]
pub struct PurchaseTokenMarketListingRequest {
    pub account_id: String,
    pub generation: u64,
    pub item_txid: String,
    pub item_vout: u32,
    pub offer_txid: String,
    pub offer_vout: u32,
    pub item_unlocking_script: Vec<u8>,
    pub offer_unlocking_script: Vec<u8>,
    pub listing_beef: Vec<u8>,
    pub price_sats: u64,
    pub seller_sats: u64,
    pub fee_sats: u64,
    pub seller_locking_script: Vec<u8>,
    pub fee_locking_script: Vec<u8>,
    pub buyer_token_locking_script: Vec<u8>,
    pub buyer_token_output_spec: NewOutputSpec,
    pub description: String,
    pub app_origin: Option<String>,
    pub sat_per_kb: u64,
    pub broadcast: bool,
    /// Optional BRC-253 IPT countersignature / release authorization for vin 0 (`iptft`/`iptnft`).
    pub ipt_item_auth: Option<CustomInputAuth>,
}

#[derive(Debug, Clone)]
pub enum CustomInputAuth {
    /// Already-signed unlocking script (e.g. a seller's pre-signed 0xC3 direct offer unlock).
    PreSigned(Vec<u8>),
    /// Checksig-only unlock signed with `SIGHASH_ALL | SIGHASH_FORKID` (e.g. open BNT held/deploy input).
    ChecksigAllForkid(SecretKeyBytes),
    /// BRC-253 countersigned IPT unlock (`<issuerSig(s)> OP_1 <holderSig>`) signed with `SIGHASH_ALL | SIGHASH_FORKID`.
    CountersignedIpt {
        holder_key: SecretKeyBytes,
        issuer_keys: Vec<SecretKeyBytes>,
        is_multisig: bool,
    },
    /// BRC-253 IPT release-secret unlock (`<releaseSecret> OP_0 <holderSig>`).
    IptReleaseSecret {
        holder_key: SecretKeyBytes,
        release_secret: Vec<u8>,
    },
    /// BRC-253 IPT key-set release unlock (`OP_0 <k release sigs> OP_0 <holderSig>`).
    IptReleaseKeys {
        holder_key: SecretKeyBytes,
        release_keys: Vec<SecretKeyBytes>,
    },
    /// BRC-253 §9 singleton IPT beacon refresh/retirement unlock (`<issuerSig(0x41)> OP_1`).
    IptBeaconIssuer(SecretKeyBytes),
    /// BRC-253 §9 shared m-of-n IPT beacon refresh/retirement unlock (`OP_0 <m issuerSigs(0x41)> OP_1`).
    IptBeaconMultisig(Vec<SecretKeyBytes>),
    /// BRC-253 §9 hash-release beacon spend (`<releaseSecret> OP_0`).
    IptBeaconReleaseSecret(Vec<u8>),
    /// BRC-253 §9 key-set release beacon spend (`OP_0 <k releaseSigs(0x41)> OP_0`).
    IptBeaconReleaseKeys(Vec<SecretKeyBytes>),
    /// BRC-253 countersigned IPT unlock preserving a seller's pre-signed 0xC3 holder unlock.
    PreSignedHolderIptIssuer {
        holder_unlock_script: Vec<u8>,
        issuer_keys: Vec<SecretKeyBytes>,
        is_multisig: bool,
    },
    /// BRC-253 hash-release IPT unlock preserving a seller's pre-signed 0xC3 holder unlock.
    PreSignedHolderIptReleaseSecret {
        holder_unlock_script: Vec<u8>,
        release_secret: Vec<u8>,
    },
    /// BRC-253 key-set release IPT unlock preserving a seller's pre-signed 0xC3 holder unlock.
    PreSignedHolderIptReleaseKeys {
        holder_unlock_script: Vec<u8>,
        release_keys: Vec<SecretKeyBytes>,
    },
}

fn build_presigned_holder_ipt_unlock(
    tx: &Transaction,
    vin: usize,
    prev_locking_script: &[u8],
    prev_satoshis: u64,
    auth: &CustomInputAuth,
) -> Result<Vec<u8>, EngineError> {
    match auth {
        CustomInputAuth::PreSigned(script) => Ok(script.clone()),
        CustomInputAuth::PreSignedHolderIptIssuer {
            holder_unlock_script,
            issuer_keys,
            is_multisig,
        } => {
            if holder_unlock_script.is_empty() || issuer_keys.is_empty() {
                return Err(EngineError::InvalidParam("IPT issuer unlock requires holder script and issuer keys".into()));
            }
            let digest = handcash_bitcoin::signer::bip143_sighash(
                tx,
                vin,
                prev_locking_script,
                prev_satoshis,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| EngineError::InvalidParam(format!("IPT issuer sighash failed: {e}")))?;
            let mut unlock = Vec::new();
            if *is_multisig {
                unlock.push(0x00); // OP_0 dummy for OP_CHECKMULTISIG
            }
            for ik in issuer_keys {
                let mut isig = handcash_primitives::keys::sign_ecdsa_der(ik, &digest)
                    .map_err(|e| EngineError::InvalidParam(format!("IPT issuer sign failed: {e}")))?;
                isig.push(SIGHASH_ALL_FORKID as u8);
                handcash_bitcoin::signer::push_script_data(&mut unlock, &isig);
            }
            unlock.push(0x51); // OP_1 selects issuer OP_IF branch
            unlock.extend_from_slice(holder_unlock_script);
            Ok(unlock)
        }
        CustomInputAuth::PreSignedHolderIptReleaseSecret {
            holder_unlock_script,
            release_secret,
        } => {
            if holder_unlock_script.is_empty() || release_secret.len() != 32 {
                return Err(EngineError::InvalidParam("IPT hash-release unlock requires holder script and 32-byte secret".into()));
            }
            let mut unlock = Vec::with_capacity(release_secret.len() + holder_unlock_script.len() + 4);
            handcash_bitcoin::signer::push_script_data(&mut unlock, release_secret);
            unlock.push(0x00); // OP_0 selects release OP_ELSE branch
            unlock.extend_from_slice(holder_unlock_script);
            Ok(unlock)
        }
        CustomInputAuth::PreSignedHolderIptReleaseKeys {
            holder_unlock_script,
            release_keys,
        } => {
            if holder_unlock_script.is_empty() || release_keys.is_empty() {
                return Err(EngineError::InvalidParam("IPT key-set release unlock requires holder script and release keys".into()));
            }
            let digest = handcash_bitcoin::signer::bip143_sighash(
                tx,
                vin,
                prev_locking_script,
                prev_satoshis,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| EngineError::InvalidParam(format!("IPT release keys sighash failed: {e}")))?;
            let mut unlock = Vec::new();
            unlock.push(0x00); // OP_0 dummy for OP_CHECKMULTISIG
            for rk in release_keys {
                let mut rsig = handcash_primitives::keys::sign_ecdsa_der(rk, &digest)
                    .map_err(|e| EngineError::InvalidParam(format!("IPT release key sign failed: {e}")))?;
                rsig.push(SIGHASH_ALL_FORKID as u8);
                handcash_bitcoin::signer::push_script_data(&mut unlock, &rsig);
            }
            unlock.push(0x00); // OP_0 selects release OP_ELSE branch
            unlock.extend_from_slice(holder_unlock_script);
            Ok(unlock)
        }
        _ => Err(EngineError::InvalidParam("Unsupported IPT pre-signed holder auth variant".into())),
    }
}

#[derive(Debug, Clone)]
pub struct CustomTxInput {
    pub txid: String,
    pub vout: u32,
    pub satoshis: u64,
    pub auth: CustomInputAuth,
    /// Optional BEEF or raw tx bytes providing `txid` and its ancestry.
    pub source_beef: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct ExecuteCustomInputsTxRequest {
    pub account_id: String,
    pub generation: u64,
    pub custom_inputs: Vec<CustomTxInput>,
    pub outputs: Vec<SendOutputSpec>,
    pub new_outputs: Vec<NewOutputSpec>,
    pub description: String,
    pub tx_type: String,
    pub app_origin: Option<String>,
    pub sat_per_kb: u64,
    pub broadcast: bool,
    pub net_satoshis_override: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct CancelMarketListingRequest {
    pub account_id: String,
    pub generation: u64,
    pub item_txid: String,
    pub item_vout: u32,
    pub offer_txid: String,
    pub offer_vout: u32,
    pub item_signing_key: SecretKeyBytes,
    pub item_is_p2pkh: bool,
    pub offer_signing_key: SecretKeyBytes,
    pub listing_beef: Vec<u8>,
    pub return_locking_script: Vec<u8>,
    pub return_output_spec: NewOutputSpec,
    pub description: String,
    pub app_origin: Option<String>,
    pub sat_per_kb: u64,
    pub broadcast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendBsvResult {
    pub txid: String,
    pub fee_sats: u64,
    pub change_sats: Option<u64>,
    pub atomic_beef: Vec<u8>,
    pub broadcast_verdict: Option<BroadcastVerdict>,
    #[serde(default)]
    pub delivery_state: SendDeliveryState,
}

impl SendBsvResult {
    pub fn is_queued_for_retry(&self) -> bool {
        matches!(self.delivery_state, SendDeliveryState::QueuedForRetry { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoinSelection {
    pub selected: Vec<UtxoRecord>,
    pub total_in: u64,
    pub total_out: u64,
    pub fee_sats: u64,
    pub change_sats: Option<u64>,
}

/// Preview the fee and total a send will actually cost by running the same coin
/// selection that transaction building uses (#43).
pub fn preview_fee_for_outputs(
    candidates: &[UtxoRecord],
    outputs: &[SendOutputSpec],
    sat_per_kb: u64,
) -> Result<(u64, u64), EngineError> {
    let sel = select_coins_for_outputs(candidates, outputs, sat_per_kb)?;
    Ok((sel.total_out.saturating_add(sel.fee_sats), sel.fee_sats))
}

/// Deterministically select funding UTXOs (largest-first input order) to cover
/// `outputs` plus BIP-143 P2PKH network fee at `sat_per_kb`.
pub fn select_coins_for_outputs(
    candidates: &[UtxoRecord],
    outputs: &[SendOutputSpec],
    sat_per_kb: u64,
) -> Result<CoinSelection, EngineError> {
    select_coins_with_extra_inputs(&[], candidates, outputs, sat_per_kb)
}

/// Deterministically select funding UTXOs on top of mandatory `extra_inputs`
/// (e.g. 1-sat collectable tip UTXOs) to cover `outputs` plus BIP-143 P2PKH fee.
pub fn select_coins_with_extra_inputs(
    extra_inputs: &[UtxoRecord],
    candidates: &[UtxoRecord],
    outputs: &[SendOutputSpec],
    sat_per_kb: u64,
) -> Result<CoinSelection, EngineError> {
    if outputs.is_empty() {
        return Err(EngineError::InvalidParam(
            "send requires at least one output".into(),
        ));
    }
    let total_out: u64 = outputs
        .iter()
        .try_fold(0u64, |acc, o| acc.checked_add(o.satoshis))
        .ok_or_else(|| EngineError::InvalidParam("output satoshis overflow".into()))?;
    if total_out == 0 {
        return Err(EngineError::InvalidParam(
            "total output satoshis must be greater than 0".into(),
        ));
    }
    let rate = if sat_per_kb == 0 {
        DEFAULT_SAT_PER_KB
    } else {
        sat_per_kb
    };
    let tx_outs: Vec<TxOutput> = outputs
        .iter()
        .map(|o| TxOutput {
            satoshis: o.satoshis,
            locking_script: o.locking_script.clone(),
        })
        .collect();
    let mut tx_outs_with_change = tx_outs.clone();
    tx_outs_with_change.push(TxOutput {
        satoshis: 0,
        locking_script: vec![0u8; P2PKH_SCRIPT_LEN],
    });

    let mut selected: Vec<UtxoRecord> = Vec::with_capacity(extra_inputs.len() + 2);
    let mut seen_outpoints: HashSet<String> = HashSet::with_capacity(extra_inputs.len());
    let mut total_in: u64 = 0;
    for utxo in extra_inputs {
        if seen_outpoints.insert(utxo.outpoint.clone()) {
            total_in = total_in.saturating_add(utxo.satoshis);
            selected.push(utxo.clone());
        }
    }

    let check_ready = |selected: &[UtxoRecord], total_in: u64| -> Option<CoinSelection> {
        if selected.is_empty() {
            return None;
        }
        let fee_no_change = estimate_p2pkh_fee(selected.len(), &tx_outs, rate);
        if total_in < total_out.saturating_add(fee_no_change) {
            return None;
        }
        let fee_with_change = estimate_p2pkh_fee(selected.len(), &tx_outs_with_change, rate);
        if total_in > total_out.saturating_add(fee_with_change) {
            let change = total_in - total_out - fee_with_change;
            return Some(CoinSelection {
                selected: selected.to_vec(),
                total_in,
                total_out,
                fee_sats: fee_with_change,
                change_sats: Some(change),
            });
        }
        Some(CoinSelection {
            selected: selected.to_vec(),
            total_in,
            total_out,
            fee_sats: total_in - total_out,
            change_sats: None,
        })
    };

    if let Some(sel) = check_ready(&selected, total_in) {
        return Ok(sel);
    }

    for utxo in candidates {
        // Defense-in-depth 1-sat/ordinal quarantine: never spend 1-sat or non-default basket UTXOs as funding.
        if utxo.satoshis <= 1 || utxo.basket != "default" || !seen_outpoints.insert(utxo.outpoint.clone()) {
            continue;
        }
        selected.push(utxo.clone());
        total_in = total_in.saturating_add(utxo.satoshis);
        if let Some(sel) = check_ready(&selected, total_in) {
            return Ok(sel);
        }
    }

    let needed = total_out.saturating_add(estimate_p2pkh_fee(selected.len().max(1), &tx_outs, rate));
    Err(EngineError::InvalidParam(format!(
        "Insufficient funds: have {total_in} sats, need {needed} sats."
    )))
}

/// BRC-264 §4.1 & BRC-265 §5.2 coin selection:
/// - Treats all spendable UTXOs sharing a `pubKeyHash` as an indivisible all-or-nothing spend group.
/// - Excludes `TIER_2_EXPOSED_P2PKH` / `TIER_3_BARE_PUBKEY` outputs from normal spends (swept in isolation).
/// - Prefers `TIER_0_SELF_HASH_LOCKED` bills with exact-fit (changeless) 1-group or 2-group match first,
///   then minimal-change `TIER_0` selection, falling back to `TIER_1` only if `TIER_0` is insufficient.
pub fn select_coins_brc265(
    extra_inputs: &[(UtxoRecord, Option<Vec<u8>>)],
    candidates: &[(UtxoRecord, Option<Vec<u8>>)],
    key_records: &HashMap<String, SpendingKeyRecord>,
    identity_pubkey_hex: Option<&str>,
    outputs: &[SendOutputSpec],
    sat_per_kb: u64,
) -> Result<CoinSelection, EngineError> {
    select_coins_brc265_with_tx_meta(
        extra_inputs,
        candidates,
        key_records,
        &HashMap::new(),
        identity_pubkey_hex,
        outputs,
        sat_per_kb,
    )
}

/// Same as [`select_coins_brc265`], using per-tx confirmation and cached BEEF size metadata
/// to prefer mined UTXOs (and smaller unconfirmed ancestry) over extending deep unmined chains.
pub fn select_coins_brc265_with_tx_meta(
    extra_inputs: &[(UtxoRecord, Option<Vec<u8>>)],
    candidates: &[(UtxoRecord, Option<Vec<u8>>)],
    key_records: &HashMap<String, SpendingKeyRecord>,
    tx_meta: &HashMap<String, handcash_storage::TxFundingMeta>,
    identity_pubkey_hex: Option<&str>,
    outputs: &[SendOutputSpec],
    sat_per_kb: u64,
) -> Result<CoinSelection, EngineError> {
    if outputs.is_empty() {
        return Err(EngineError::InvalidParam("send requires at least one output".into()));
    }
    let total_out: u64 = outputs
        .iter()
        .try_fold(0u64, |acc, o| acc.checked_add(o.satoshis))
        .ok_or_else(|| EngineError::InvalidParam("output satoshis overflow".into()))?;
    if total_out == 0 {
        return Err(EngineError::InvalidParam(
            "total output satoshis must be greater than 0".into(),
        ));
    }
    let rate = if sat_per_kb == 0 {
        DEFAULT_SAT_PER_KB
    } else {
        sat_per_kb
    };
    let tx_outs: Vec<TxOutput> = outputs
        .iter()
        .map(|o| TxOutput {
            satoshis: o.satoshis,
            locking_script: o.locking_script.clone(),
        })
        .collect();
    let mut tx_outs_with_change = tx_outs.clone();
    tx_outs_with_change.push(TxOutput {
        satoshis: 0,
        locking_script: vec![0u8; P2PKH_SCRIPT_LEN],
    });

    let key_group_of = |utxo: &UtxoRecord, script: Option<&[u8]>| -> String {
        if let Some(pkh) = script.and_then(extract_p2pkh_hash) {
            return format!("pkh:{}", encode_hex(&pkh));
        }
        if let Some(h) = utxo.script_blob_hash.as_deref().filter(|s| !s.is_empty()) {
            return format!("sbh:{h}");
        }
        format!("op:{}", utxo.outpoint)
    };

    #[derive(Clone)]
    struct KeyGroup {
        group_id: String,
        tier: HygieneTier,
        privacy_context: String,
        utxos: Vec<UtxoRecord>,
        total_sats: u64,
        confirmed: bool,
        queued: bool,
        estimated_beef_bytes: usize,
        seen_txids: HashSet<String>,
    }

    let mut groups_map: BTreeMap<String, KeyGroup> = BTreeMap::new();
    for (u, script) in candidates {
        // Defense-in-depth 1-sat/ordinal quarantine: never spend 1-sat or non-default basket UTXOs as funding.
        if u.satoshis <= 1 || u.basket != "default" {
            continue;
        }
        let txid_low = u.txid.trim().to_ascii_lowercase();
        let meta = tx_meta.get(&txid_low);
        // Never fund a new spend from rejected/orphaned unconfirmed change or over-cap BEEF chains.
        if meta.is_some_and(|m| {
            !m.is_mined && (m.is_rejected || m.beef_byte_len > MAX_SPEND_BEEF_BYTES)
        }) {
            continue;
        }
        let pkh_hex = script.as_deref().and_then(extract_p2pkh_hash).map(|h| encode_hex(&h));
        let key_rec = pkh_hex.as_deref().and_then(|k| key_records.get(k));
        let hyg = classify_utxo_hygiene(u, script.as_deref(), key_rec, identity_pubkey_hex);
        let gid = key_group_of(u, script.as_deref());
        let utxo_confirmed = u.state == handcash_storage::UtxoState::Spendable
            && meta.is_none_or(|m| m.is_mined);
        let utxo_queued = meta.is_some_and(|m| !m.is_mined && m.is_queued);
        let utxo_beef_bytes = meta.map_or(0, |m| if m.is_mined { 0 } else { m.beef_byte_len });
        let entry = groups_map.entry(gid.clone()).or_insert_with(|| KeyGroup {
            group_id: gid,
            tier: hyg.tier,
            privacy_context: hyg.privacy_context,
            utxos: Vec::new(),
            total_sats: 0,
            confirmed: true,
            queued: false,
            estimated_beef_bytes: 0,
            seen_txids: HashSet::new(),
        });
        if matches!(hyg.tier, HygieneTier::Tier2ExposedP2pkh | HygieneTier::Tier3BarePubkey) {
            entry.tier = hyg.tier;
        }
        entry.confirmed &= utxo_confirmed;
        entry.queued |= utxo_queued;
        if entry.seen_txids.insert(txid_low) {
            entry.estimated_beef_bytes = entry.estimated_beef_bytes.saturating_add(utxo_beef_bytes);
        }
        entry.total_sats = entry.total_sats.saturating_add(u.satoshis);
        entry.utxos.push(u.clone());
    }

    // Seed mandatory extra_inputs AND pull in any co-keyed candidate UTXOs (BRC-264 §4.1).
    let mut selected: Vec<UtxoRecord> = Vec::with_capacity(extra_inputs.len() + 2);
    let mut seen_outpoints: HashSet<String> = HashSet::with_capacity(extra_inputs.len());
    let mut mandatory_group_ids: HashSet<String> = HashSet::new();
    let mut total_in: u64 = 0;
    for (u, script) in extra_inputs {
        let gid = key_group_of(u, script.as_deref());
        mandatory_group_ids.insert(gid);
        if seen_outpoints.insert(u.outpoint.clone()) {
            total_in = total_in.saturating_add(u.satoshis);
            selected.push(u.clone());
        }
    }
    for gid in &mandatory_group_ids {
        if let Some(kg) = groups_map.remove(gid) {
            for u in kg.utxos {
                if seen_outpoints.insert(u.outpoint.clone()) {
                    total_in = total_in.saturating_add(u.satoshis);
                    selected.push(u);
                }
            }
        }
    }

    let check_ready = |sel: &[UtxoRecord], tin: u64| -> Option<CoinSelection> {
        if sel.is_empty() {
            return None;
        }
        let fee_no_change = estimate_p2pkh_fee(sel.len(), &tx_outs, rate);
        if tin < total_out.saturating_add(fee_no_change) {
            return None;
        }
        let fee_with_change = estimate_p2pkh_fee(sel.len(), &tx_outs_with_change, rate);
        if tin > total_out.saturating_add(fee_with_change) {
            let change = tin - total_out - fee_with_change;
            return Some(CoinSelection {
                selected: sel.to_vec(),
                total_in: tin,
                total_out,
                fee_sats: fee_with_change,
                change_sats: Some(change),
            });
        }
        Some(CoinSelection {
            selected: sel.to_vec(),
            total_in: tin,
            total_out,
            fee_sats: tin - total_out,
            change_sats: None,
        })
    };

    if let Some(sel) = check_ready(&selected, total_in) {
        return Ok(sel);
    }

    // Partition remaining eligible key-groups (exclude TIER_2 / TIER_3 exposed keys from routine spends).
    let mut tier0_groups: Vec<KeyGroup> = Vec::new();
    let mut tier1_groups: Vec<KeyGroup> = Vec::new();
    for kg in groups_map.into_values() {
        match kg.tier {
            HygieneTier::Tier0SelfHashLocked => tier0_groups.push(kg),
            HygieneTier::Tier1CounterpartyHashLocked => tier1_groups.push(kg),
            HygieneTier::Tier2ExposedP2pkh | HygieneTier::Tier3BarePubkey => {}
        }
    }

    // BRC-265 §5.2: Prefer exact-fit (changeless) selection over TIER_0 bills.
    // Try confirmed (mined) TIER_0 bills first so routine spends/bounces do not
    // keep extending deep unmined change chains when a mined bill is available.
    let try_tier0_pool = |pool: &[&KeyGroup]| -> Option<CoinSelection> {
        if pool.is_empty() {
            return None;
        }
        let mut best_exact: Option<(usize, CoinSelection)> = None;
        for kg in pool {
            let mut trial = selected.clone();
            let mut trial_in = total_in;
            for u in &kg.utxos {
                if !seen_outpoints.contains(&u.outpoint) {
                    trial_in = trial_in.saturating_add(u.satoshis);
                    trial.push(u.clone());
                }
            }
            if let Some(sel) = check_ready(&trial, trial_in) {
                if sel.change_sats.is_none()
                    && best_exact.as_ref().is_none_or(|(b_bytes, b_sel)| {
                        (kg.estimated_beef_bytes, sel.fee_sats) < (*b_bytes, b_sel.fee_sats)
                    })
                {
                    best_exact = Some((kg.estimated_beef_bytes, sel));
                }
            }
        }
        if let Some((_, exact)) = best_exact {
            return Some(exact);
        }

        let pair_limit = pool.len().min(32);
        let mut best_pair: Option<(usize, CoinSelection)> = None;
        for i in 0..pair_limit {
            for j in (i + 1)..pair_limit {
                let mut trial = selected.clone();
                let mut trial_in = total_in;
                for u in pool[i].utxos.iter().chain(pool[j].utxos.iter()) {
                    if !seen_outpoints.contains(&u.outpoint) {
                        trial_in = trial_in.saturating_add(u.satoshis);
                        trial.push(u.clone());
                    }
                }
                if let Some(sel) = check_ready(&trial, trial_in) {
                    if sel.change_sats.is_none() {
                        let pair_bytes = pool[i]
                            .estimated_beef_bytes
                            .saturating_add(pool[j].estimated_beef_bytes);
                        if best_pair
                            .as_ref()
                            .is_none_or(|(b_bytes, b_sel)| (pair_bytes, sel.fee_sats) < (*b_bytes, b_sel.fee_sats))
                        {
                            best_pair = Some((pair_bytes, sel));
                        }
                    }
                }
            }
        }
        if let Some((_, pair)) = best_pair {
            return Some(pair);
        }

        let mut best_single: Option<(usize, u64, CoinSelection)> = None;
        for kg in pool {
            let mut trial = selected.clone();
            let mut trial_in = total_in;
            for u in &kg.utxos {
                if !seen_outpoints.contains(&u.outpoint) {
                    trial_in = trial_in.saturating_add(u.satoshis);
                    trial.push(u.clone());
                }
            }
            if let Some(sel) = check_ready(&trial, trial_in) {
                let chg = sel.change_sats.unwrap_or(0);
                if best_single
                    .as_ref()
                    .is_none_or(|(b_bytes, b_chg, _)| (kg.estimated_beef_bytes, chg) < (*b_bytes, *b_chg))
                {
                    best_single = Some((kg.estimated_beef_bytes, chg, sel));
                }
            }
        }
        best_single.map(|(_, _, sel)| sel)
    };

    if !tier0_groups.is_empty() {
        let confirmed_tier0: Vec<&KeyGroup> = tier0_groups.iter().filter(|kg| kg.confirmed).collect();
        if let Some(sel) = try_tier0_pool(&confirmed_tier0) {
            return Ok(sel);
        }
        let has_confirmed_tier1 = tier1_groups.iter().any(|kg| kg.confirmed);
        if confirmed_tier0.is_empty() && !has_confirmed_tier1 {
            let unconf_ready_tier0: Vec<&KeyGroup> = tier0_groups
                .iter()
                .filter(|kg| !kg.confirmed && !kg.queued)
                .collect();
            if let Some(sel) = try_tier0_pool(&unconf_ready_tier0) {
                return Ok(sel);
            }
            let queued_tier0: Vec<&KeyGroup> = tier0_groups
                .iter()
                .filter(|kg| !kg.confirmed && kg.queued)
                .collect();
            if let Some(sel) = try_tier0_pool(&queued_tier0) {
                return Ok(sel);
            }
        }
    }

    let sort_tier0 = |a: &KeyGroup, b: &KeyGroup| {
        b.confirmed
            .cmp(&a.confirmed)
            .then_with(|| a.queued.cmp(&b.queued))
            .then_with(|| a.estimated_beef_bytes.cmp(&b.estimated_beef_bytes))
            .then_with(|| b.total_sats.cmp(&a.total_sats))
            .then_with(|| a.group_id.cmp(&b.group_id))
    };
    let sort_tier1 = |a: &KeyGroup, b: &KeyGroup| {
        b.confirmed
            .cmp(&a.confirmed)
            .then_with(|| a.queued.cmp(&b.queued))
            .then_with(|| a.privacy_context.cmp(&b.privacy_context))
            .then_with(|| a.estimated_beef_bytes.cmp(&b.estimated_beef_bytes))
            .then_with(|| b.total_sats.cmp(&a.total_sats))
            .then_with(|| a.group_id.cmp(&b.group_id))
    };
    tier0_groups.sort_by(sort_tier0);
    tier1_groups.sort_by(sort_tier1);

    // Drain confirmed UTXOs (tier0 then tier1) before touching unconfirmed chains,
    // and non-queued unconfirmed before queued unbroadcast change.
    let (conf_t0, unconf_all_t0): (Vec<KeyGroup>, Vec<KeyGroup>) =
        tier0_groups.into_iter().partition(|kg| kg.confirmed);
    let (unconf_t0, queued_t0): (Vec<KeyGroup>, Vec<KeyGroup>) =
        unconf_all_t0.into_iter().partition(|kg| !kg.queued);
    let (conf_t1, unconf_all_t1): (Vec<KeyGroup>, Vec<KeyGroup>) =
        tier1_groups.into_iter().partition(|kg| kg.confirmed);
    let (unconf_t1, queued_t1): (Vec<KeyGroup>, Vec<KeyGroup>) =
        unconf_all_t1.into_iter().partition(|kg| !kg.queued);

    for kg in conf_t0
        .into_iter()
        .chain(conf_t1)
        .chain(unconf_t0)
        .chain(unconf_t1)
        .chain(queued_t0)
        .chain(queued_t1)
    {
        for u in kg.utxos {
            if seen_outpoints.insert(u.outpoint.clone()) {
                total_in = total_in.saturating_add(u.satoshis);
                selected.push(u);
            }
        }
        if let Some(sel) = check_ready(&selected, total_in) {
            return Ok(sel);
        }
    }

    let needed = total_out.saturating_add(estimate_p2pkh_fee(selected.len().max(1), &tx_outs, rate));
    Err(EngineError::InvalidParam(format!(
        "Insufficient funds: have {total_in} sats, need {needed} sats."
    )))
}

/// Derive the signing key for `utxo`, supporting BRC-265 `brc265_bill` (`R_unexposed`),
/// BRC-29 (`derivationPrefix`/`derivationSuffix`), and explicit BRC-42 derivations.
pub fn derive_utxo_signing_key_with_bill_root(
    deriver: &KeyDeriver,
    bill_root: Option<&UnexposedBillRoot>,
    utxo: &UtxoRecord,
) -> Result<SecretKeyBytes, EngineError> {
    let Some(raw) = utxo
        .derivation_json
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(deriver.root_key().clone());
    };
    let v: Value = serde_json::from_str(raw)
        .map_err(|e| EngineError::InvalidParam(format!("Invalid UTXO derivation_json: {e}")))?;

    // 0. BRC-265 Unexposed Hardened Root bill (`type: "brc265_bill"`, `role`, `index`).
    if v.get("type").and_then(Value::as_str) == Some("brc265_bill") {
        let role_str = v
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError::InvalidParam("brc265_bill missing role".into()))?;
        let role = BillRole::parse(role_str).ok_or_else(|| {
            EngineError::InvalidParam(format!("Invalid brc265_bill role: {role_str}"))
        })?;
        let index = v
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|i| u32::try_from(i).ok())
            .ok_or_else(|| EngineError::InvalidParam("brc265_bill missing valid index".into()))?;
        if let Some(root) = bill_root {
            return root
                .derive_bill_private_key(role, index)
                .map_err(|e| EngineError::InvalidParam(format!("BRC-265 bill signing key derivation failed: {e}")));
        }
        // HC-S11-02: Never silently fabricate a fallback BRC-265 bill root from the exposed
        // account key; fail closed if the unexposed hardened root is not initialized.
        return Err(EngineError::InvalidParam(
            "BRC-265 bill root is not initialized (silent account-key fallback disabled)".into(),
        ));
    }

    // 1. BRC-29 derivation (`derivationPrefix` + `derivationSuffix` + optional `senderIdentityKey`/`counterparty`),
    //    checked at top-level, inside nested `customInstructions` JSON, or in a `brc29:<prefixHex>.<suffixHex>.<sender>` tag.
    let extract_brc29 = |obj: &Value| -> Option<(String, String, Option<String>)> {
        let prefix = obj
            .get("derivationPrefix")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let suffix = obj
            .get("derivationSuffix")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let sender = obj
            .get("senderIdentityKey")
            .or_else(|| obj.get("counterparty"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        Some((prefix.to_string(), suffix.to_string(), sender))
    };
    let extract_brc29_from_tags = |obj: &Value| -> Option<(String, String, Option<String>)> {
        let tags = obj.get("tags").and_then(Value::as_array)?;
        for tag in tags.iter().filter_map(Value::as_str) {
            let Some(rest) = tag.strip_prefix("brc29:") else {
                continue;
            };
            let mut parts = rest.split('.');
            let (Some(p_hex), Some(s_hex), sender_opt) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if parts.next().is_some() || p_hex.is_empty() || s_hex.is_empty() {
                continue;
            }
            let (Ok(p_bytes), Ok(s_bytes)) = (
                handcash_primitives::encoding::decode_hex(p_hex),
                handcash_primitives::encoding::decode_hex(s_hex),
            ) else {
                continue;
            };
            let (Ok(prefix), Ok(suffix)) = (String::from_utf8(p_bytes), String::from_utf8(s_bytes)) else {
                continue;
            };
            if prefix.trim().is_empty() || suffix.trim().is_empty() {
                continue;
            }
            let sender = sender_opt
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            return Some((prefix, suffix, sender));
        }
        None
    };
    let brc29_parts = extract_brc29(&v)
        .or_else(|| {
            v.get("customInstructions")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|nested| extract_brc29(&nested))
        })
        .or_else(|| extract_brc29_from_tags(&v));
    if let Some((prefix, suffix, sender)) = brc29_parts {
        let key_id = format!("{prefix} {suffix}");
        let counterparty = match sender.as_deref().map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("self") | None => Counterparty::SelfParty,
            Some("anyone") => Counterparty::Anyone,
            Some(hex) => Counterparty::PublicKeyHex(hex.to_string()),
        };
        return deriver
            .derive_private_key(BRC29_PROTOCOL, &key_id, counterparty)
            .map_err(|e| EngineError::InvalidParam(format!("BRC-29 key derivation failed: {e}")));
    }

    // 2. Explicit BRC-42 (`protocolID: [level, name]`, `keyID`, `counterparty`)
    if let (Some(proto), Some(key_id)) = (
        v.get("protocolID").and_then(Value::as_array),
        v.get("keyID").and_then(Value::as_str),
    ) {
        if proto.len() == 2 {
            let level = proto[0].as_u64().unwrap_or(2) as u8;
            let name = proto[1].as_str().unwrap_or("3241645161d8");
            let counterparty = match v
                .get("counterparty")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some("self") | None => Counterparty::SelfParty,
                Some("anyone") => Counterparty::Anyone,
                Some(hex) => Counterparty::PublicKeyHex(hex.to_string()),
            };
            return deriver
                .derive_private_key((level, name), key_id, counterparty)
                .map_err(|e| EngineError::InvalidParam(format!("BRC-42 key derivation failed: {e}")));
        }
    }

    Ok(deriver.root_key().clone())
}

/// Derive the BRC-265 / BRC-42 / BRC-29 private signing key for `utxo` from its `derivation_json`.
/// Falls back to the account's root key when no derivation instructions are stored.
#[deprecated(
    note = "Use derive_utxo_signing_key_with_bill_root so BRC-265 bill UTXOs are not silently rejected"
)]
pub fn derive_utxo_signing_key(
    deriver: &KeyDeriver,
    utxo: &UtxoRecord,
) -> Result<SecretKeyBytes, EngineError> {
    derive_utxo_signing_key_with_bill_root(deriver, None, utxo)
}

/// Derive a fresh self-owned BRC-29 change output (`Counterparty::SelfParty`)
/// and its persisted `NewOutputSpec` metadata.
pub fn build_brc29_change_output(
    deriver: &KeyDeriver,
    intent_id: &str,
    vout: u32,
    change_sats: u64,
) -> Result<(TxOutput, NewOutputSpec), EngineError> {
    let digest = sha256(format!("handcash-change:{intent_id}:{vout}").as_bytes());
    let prefix = BASE64.encode(&digest[..12]);
    let suffix = BASE64.encode(&digest[12..24]);
    let key_id = format!("{prefix} {suffix}");
    let pubkey = deriver
        .derive_public_key(BRC29_PROTOCOL, &key_id, Counterparty::SelfParty, true)
        .map_err(|e| EngineError::InvalidParam(format!("change key derivation failed: {e}")))?;
    let script = p2pkh_locking_script_from_pubkey(&pubkey);
    let derivation_json = serde_json::json!({
        "type": "brc29",
        "derivationPrefix": prefix,
        "derivationSuffix": suffix,
    })
    .to_string();
    let tx_out = TxOutput {
        satoshis: change_sats,
        locking_script: script.clone(),
    };
    let spec = NewOutputSpec {
        vout,
        satoshis: change_sats,
        basket: "default".to_string(),
        is_change: true,
        derivation_json: Some(derivation_json),
        script_bytes: Some(script),
    };
    Ok((tx_out, spec))
}

/// Derive a fresh self-owned BRC-29 1-sat collectable output (`1sat` basket)
/// for a purchased market item.
pub fn build_brc29_item_output(
    deriver: &KeyDeriver,
    intent_id: &str,
    vout: u32,
    origin: &str,
    name: &str,
) -> Result<(TxOutput, NewOutputSpec), EngineError> {
    let digest = sha256(format!("handcash-market-item:{intent_id}:{vout}").as_bytes());
    let prefix = BASE64.encode(&digest[..12]);
    let suffix = BASE64.encode(&digest[12..24]);
    let key_id = format!("{prefix} {suffix}");
    let pubkey = deriver
        .derive_public_key(BRC29_PROTOCOL, &key_id, Counterparty::SelfParty, true)
        .map_err(|e| EngineError::InvalidParam(format!("item key derivation failed: {e}")))?;
    let script = p2pkh_locking_script_from_pubkey(&pubkey);
    let derivation_json = serde_json::json!({
        "type": "brc29",
        "derivationPrefix": prefix,
        "derivationSuffix": suffix,
        "origin": origin,
        "name": name,
    })
    .to_string();
    let tx_out = TxOutput {
        satoshis: 1,
        locking_script: script.clone(),
    };
    let spec = NewOutputSpec {
        vout,
        satoshis: 1,
        basket: "1sat".to_string(),
        is_change: false,
        derivation_json: Some(derivation_json),
        script_bytes: Some(script),
    };
    Ok((tx_out, spec))
}

/// Check whether `utxo`'s derived signing key matches `locking_script`.
fn check_utxo_signing_key_matches_script(
    deriver: &KeyDeriver,
    bill_root: Option<&UnexposedBillRoot>,
    utxo: &UtxoRecord,
    locking_script: &[u8],
) -> Result<(), String> {
    let privkey = derive_utxo_signing_key_with_bill_root(deriver, bill_root, utxo)
        .map_err(|e| e.to_string())?;
    let pubkey = privkey
        .public_key_compressed()
        .map_err(|e| format!("pubkey derivation failed: {e}"))?;
    let expected_lock = p2pkh_locking_script_from_pubkey(&pubkey);
    if !handcash_bitcoin::recover::script_pays_lock(locking_script, &expected_lock) {
        return Err(format!(
            "Derived signing key for input {} does not match its locking script (missing or mismatched derivation metadata)",
            utxo.outpoint
        ));
    }
    Ok(())
}

/// Filter funding candidates to those not excluded and whose stored script matches their derived key
/// (including BRC-265 `UnexposedBillRoot` when active).
fn filter_keyed_funding_candidates(
    store: &AccountStore,
    deriver: &KeyDeriver,
    bill_root: Option<&UnexposedBillRoot>,
    all_candidates: &[UtxoRecord],
    excluded_txids: &HashSet<String>,
    excluded_outpoints: &mut HashSet<String>,
    last_key_mismatch_err: &mut Option<EngineError>,
) -> Vec<UtxoRecord> {
    let mut candidates: Vec<UtxoRecord> = Vec::with_capacity(all_candidates.len());
    for u in all_candidates {
        if excluded_txids.contains(&u.txid.trim().to_ascii_lowercase())
            || excluded_outpoints.contains(&u.outpoint)
        {
            continue;
        }
        if let Some(hash) = u.script_blob_hash.as_deref() {
            if let Ok(Some(script)) = store.get_blob(hash) {
                if let Err(reason) =
                    check_utxo_signing_key_matches_script(deriver, bill_root, u, &script)
                {
                    excluded_outpoints.insert(u.outpoint.clone());
                    if last_key_mismatch_err.is_none() {
                        *last_key_mismatch_err = Some(EngineError::InvalidParam(reason));
                    }
                    continue;
                }
            }
        }
        candidates.push(u.clone());
    }
    candidates
}

/// Sign and locally self-verify every wallet funding input in `tx` using `beef` and the active
/// `(KeyDeriver, Option<&UnexposedBillRoot>)`.
fn sign_and_verify_funding_inputs(
    tx: &mut Transaction,
    beef: &Beef,
    deriver: &KeyDeriver,
    bill_root: Option<&UnexposedBillRoot>,
    funding_utxos: &[UtxoRecord],
    vin_for_idx: impl Fn(usize) -> usize,
    label: &str,
) -> Result<(), EngineError> {
    let digest_cache = Bip143DigestCache::new(tx)
        .map_err(|e| EngineError::InvalidParam(format!("BIP-143 digest cache failed: {e}")))?;
    for (idx, utxo) in funding_utxos.iter().enumerate() {
        let vin = vin_for_idx(idx);
        let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
            EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
        })?;
        let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
            EngineError::InvalidParam(format!("Parent output {}:{} out of range", utxo.txid, utxo.vout))
        })?;
        let privkey = derive_utxo_signing_key_with_bill_root(deriver, bill_root, utxo)?;
        sign_p2pkh_input_cached(
            tx,
            &digest_cache,
            vin,
            &privkey,
            &prev_out.locking_script,
            prev_out.satoshis,
            SIGHASH_ALL_FORKID,
        )
        .map_err(|e| EngineError::InvalidParam(format!("sign_p2pkh_input failed: {e}")))?;
        let valid = verify_p2pkh_input_cached(
            tx,
            &digest_cache,
            vin,
            &prev_out.locking_script,
            prev_out.satoshis,
        )
        .map_err(|e| EngineError::InvalidParam(format!("verify_p2pkh_input failed: {e}")))?;
        if !valid {
            return Err(EngineError::InvalidParam(format!(
                "Signed {label} {vin} failed verification"
            )));
        }
    }
    Ok(())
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
    /// Orchestrate a complete native BSV send using the active account's `UnexposedBillRoot`
    /// (if registered via `set_active_keys`, otherwise a deterministic fallback).
    /// Atomically select and reserve funding UTXOs for an unsigned two-step BRC-100 action
    /// (`createAction` with `signAndProcess: false`).
    #[allow(clippy::too_many_arguments)]
    pub fn reserve_action_utxos(
        &self,
        account_id: &str,
        generation: u64,
        intent_id: &str,
        outputs: &[SendOutputSpec],
        sat_per_kb: u64,
        ttl_ms: i64,
        deriver: &KeyDeriver,
    ) -> Result<Vec<UtxoRecord>, EngineError> {
        let store = {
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
            Arc::clone(&active.store)
        };
        let all_candidates = store.list_spendable_funding_utxos_with_scripts()?;
        let active_bill_root = self.active_bill_root(account_id, generation);
        // HC-S11-02: Never silently derive a fallback BRC-265 bill root from the account key.
        let bill_root_ref = active_bill_root.as_ref();
        let candidates: Vec<(UtxoRecord, Option<Vec<u8>>)> = all_candidates
            .into_iter()
            .filter(|(u, script, _)| {
                if let Some(sc) = script.as_deref() {
                    let key_ok = derive_utxo_signing_key_with_bill_root(deriver, bill_root_ref, u)
                        .ok()
                        .and_then(|pk| pk.public_key_compressed().ok())
                        .map(|pubk| {
                            let expected = p2pkh_locking_script_from_pubkey(&pubk);
                            handcash_bitcoin::recover::script_pays_lock(sc, &expected)
                        })
                        .unwrap_or(false);
                    if !key_ok {
                        return false;
                    }
                }
                tx_is_locally_valid_in_store(&store, &u.txid)
            })
            .map(|(u, s, _)| (u, s))
            .collect();
        let key_records: HashMap<String, SpendingKeyRecord> = store
            .list_spending_keys()?
            .into_iter()
            .map(|r| (r.pub_key_hash.clone(), r))
            .collect();
        let candidate_txids: Vec<String> = candidates.iter().map(|(u, _)| u.txid.clone()).collect();
        let tx_meta = store.list_tx_funding_meta(&candidate_txids).unwrap_or_default();
        let identity_hex = deriver.root_key().public_key_hex().ok();
        let selection = select_coins_brc265_with_tx_meta(
            &[],
            &candidates,
            &key_records,
            &tx_meta,
            identity_hex.as_deref(),
            outputs,
            sat_per_kb,
        )
        .map_err(|e| annotate_insufficient_with_reserved(&store, e))?;
        let outpoints: Vec<String> = selection
            .selected
            .iter()
            .map(|u| u.outpoint.clone())
            .collect();
        let ts = now_ms();
        let reserved = store.reserve_utxos(intent_id, &outpoints, ts, ttl_ms)?;
        Ok(reserved)
    }

    /// Release a previously reserved two-step BRC-100 action's UTXOs (`abortAction` or error).
    pub fn release_action_reservation(
        &self,
        account_id: &str,
        generation: u64,
        intent_id: &str,
    ) -> Result<usize, EngineError> {
        let store = {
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
            Arc::clone(&active.store)
        };
        Ok(store.release_reservation(intent_id, now_ms())?)
    }

    pub async fn send_bsv(
        &self,
        req: SendBsvRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        let bill_root = self.active_bill_root(&req.account_id, req.generation);
        self.send_bsv_with_bill_root_and_reservation(req, deriver, bill_root.as_ref(), None)
            .await
    }

    /// Orchestrate a native BSV send consuming an existing SQLite UTXO reservation (e.g. `signAction`).
    pub async fn send_bsv_with_reservation(
        &self,
        req: SendBsvRequest,
        deriver: &KeyDeriver,
        existing_reservation: Option<(String, Vec<UtxoRecord>)>,
    ) -> Result<SendBsvResult, EngineError> {
        let bill_root = self.active_bill_root(&req.account_id, req.generation);
        self.send_bsv_with_bill_root_and_reservation(
            req,
            deriver,
            bill_root.as_ref(),
            existing_reservation,
        )
        .await
    }

    /// Orchestrate a complete native BSV send with an explicit BRC-264/265 `UnexposedBillRoot`.
    pub async fn send_bsv_with_bill_root(
        &self,
        req: SendBsvRequest,
        deriver: &KeyDeriver,
        explicit_bill_root: Option<&UnexposedBillRoot>,
    ) -> Result<SendBsvResult, EngineError> {
        self.send_bsv_with_bill_root_and_reservation(req, deriver, explicit_bill_root, None)
            .await
    }

    async fn send_bsv_with_bill_root_and_reservation(
        &self,
        req: SendBsvRequest,
        deriver: &KeyDeriver,
        explicit_bill_root: Option<&UnexposedBillRoot>,
        existing_reservation: Option<(String, Vec<UtxoRecord>)>,
    ) -> Result<SendBsvResult, EngineError> {
        // Serialize all production BSV spends on Lane 0 so background lanes pause (HC-S12-06, HC-S13-05).
        self.scheduler()
            .run_spend(|| async {
                self.send_bsv_with_bill_root_and_reservation_inner(
                    req,
                    deriver,
                    explicit_bill_root,
                    existing_reservation,
                )
                .await
            })
            .await
    }

    async fn send_bsv_with_bill_root_and_reservation_inner(
        &self,
        req: SendBsvRequest,
        deriver: &KeyDeriver,
        explicit_bill_root: Option<&UnexposedBillRoot>,
        existing_reservation: Option<(String, Vec<UtxoRecord>)>,
    ) -> Result<SendBsvResult, EngineError> {
        // HC-S11-02: Never silently fabricate a BRC-265 UnexposedBillRoot from the account
        // root key; use explicit_bill_root only when initialized, otherwise fail closed on
        // brc265_bill inputs and emit standard BRC-29 change outputs.
        let bill_root: Option<&UnexposedBillRoot> = explicit_bill_root;
        let (store, holding) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != req.account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != req.generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: req.generation,
                });
            }
            (Arc::clone(&active.store), Arc::clone(&active.holding))
        };

        let all_candidates_with_scripts = store.list_spendable_funding_utxos_with_scripts()?;
        let candidate_txids: Vec<String> = all_candidates_with_scripts
            .iter()
            .map(|(u, _, _)| u.txid.clone())
            .collect();
        let tx_meta = store.list_tx_funding_meta(&candidate_txids).unwrap_or_default();
        let key_records: HashMap<String, SpendingKeyRecord> = store
            .list_spending_keys()?
            .into_iter()
            .map(|r| (r.pub_key_hash.clone(), r))
            .collect();
        let identity_hex = deriver.root_key().public_key_hex().ok();
        let extra_script_hashes: Vec<String> = req
            .extra_inputs
            .iter()
            .filter_map(|u| u.script_blob_hash.clone())
            .collect();
        let extra_blobs = store
            .get_blobs_batch(&extra_script_hashes)
            .unwrap_or_default();
        let extra_with_scripts: Vec<(UtxoRecord, Option<Vec<u8>>)> = req
            .extra_inputs
            .iter()
            .map(|u| {
                let s = u
                    .script_blob_hash
                    .as_deref()
                    .and_then(|h| extra_blobs.get(h).cloned());
                (u.clone(), s)
            })
            .collect();
        let is_standard_bsv_payment = req.extra_inputs.is_empty()
            && req.extra_new_outputs.is_empty()
            && req.tx_type.as_deref().is_none_or(|t| t == "send");
        let bill_policy = BillPolicy::default();
        let tier0_inventory = if is_standard_bsv_payment {
            let classified: Vec<(&UtxoRecord, crate::bills::UtxoHygiene)> = all_candidates_with_scripts
                .iter()
                .map(|(u, script, _)| {
                    let pkh = script.as_deref().and_then(extract_p2pkh_hash).map(|h| encode_hex(&h));
                    let kr = pkh.as_deref().and_then(|k| key_records.get(k));
                    (u, classify_utxo_hygiene(u, script.as_deref(), kr, identity_hex.as_deref()))
                })
                .collect();
            DenominationInventory::from_utxos(classified.iter().map(|(u, h)| (*u, h)))
        } else {
            DenominationInventory::default()
        };
        let is_testnet = req.account_id.starts_with("test:") || self.broadcaster.is_testnet();
        let fetcher = self.fetcher.with_testnet(is_testnet);
        let broadcaster = self.broadcaster.with_testnet(is_testnet);
        let extra_txids: HashSet<String> = req
            .extra_inputs
            .iter()
            .map(|u| u.txid.trim().to_ascii_lowercase())
            .collect();
        let extra_outpoints: HashSet<String> = req
            .extra_inputs
            .iter()
            .map(|u| u.outpoint.clone())
            .collect();
        let mut excluded_funding_txids: HashSet<String> = HashSet::new();
        let mut excluded_funding_outpoints: HashSet<String> = HashSet::new();
        let mut last_missing_err: Option<SpendPipelineError> = None;
        let mut last_key_mismatch_err: Option<EngineError> = None;
        const MAX_HYDRATE_RETRIES: usize = 8;

        let (selection, ts, intent_id, verified, mut beef, derived_keys) = {
            let mut attempt = 0usize;
            let mut existing_res = existing_reservation;
            loop {
                let (selection, intent_id, ts, draft, is_existing_res) =
                    if let Some((reserved_intent_id, reserved_utxos)) = existing_res.take() {
                        let selection = select_coins_with_extra_inputs(
                            &reserved_utxos,
                            &[],
                            &req.outputs,
                            req.sat_per_kb,
                        )?;
                        let ts = now_ms();
                        let draft = DraftPlan::from_existing_reservation(
                            Arc::clone(&store),
                            &reserved_intent_id,
                            &reserved_utxos,
                        );
                        (selection, reserved_intent_id, ts, draft, true)
                    } else {
                        let candidates: Vec<(UtxoRecord, Option<Vec<u8>>)> =
                            if excluded_funding_txids.is_empty() && excluded_funding_outpoints.is_empty() {
                                all_candidates_with_scripts
                                    .iter()
                                    .map(|(u, s, _)| (u.clone(), s.clone()))
                                    .collect()
                            } else {
                                all_candidates_with_scripts
                                    .iter()
                                    .filter(|(u, _, _)| {
                                        !excluded_funding_txids.contains(&u.txid.trim().to_ascii_lowercase())
                                            && !excluded_funding_outpoints.contains(&u.outpoint)
                                    })
                                    .map(|(u, s, _)| (u.clone(), s.clone()))
                                    .collect()
                            };
                        let selection = match select_coins_brc265_with_tx_meta(
                            &extra_with_scripts,
                            &candidates,
                            &key_records,
                            &tx_meta,
                            identity_hex.as_deref(),
                            &req.outputs,
                            req.sat_per_kb,
                        ) {
                            Ok(sel) => sel,
                            Err(sel_err) => {
                                if let Some(key_err) = last_key_mismatch_err {
                                    return Err(key_err);
                                }
                                if let Some(missing_err) = last_missing_err {
                                    return Err(map_spend_err(missing_err));
                                }
                                return Err(annotate_insufficient_with_reserved(&store, sel_err));
                            }
                        };
                        let outpoints: Vec<String> = selection
                            .selected
                            .iter()
                            .map(|u| u.outpoint.clone())
                            .collect();
                        let ts = now_ms();
                        let intent_id = format!("send-{ts}-{}-{attempt}", outpoints.len());

                        // 1. Reserve selected UTXOs atomically (auto-released on Drop if anything fails pre-commit).
                        let draft = DraftPlan::reserve(Arc::clone(&store), &intent_id, &outpoints, ts, 60_000)
                            .map_err(map_spend_err)?;
                        (selection, intent_id, ts, draft, false)
                    };

                // 2. Hydrate 100% of input source transactions (local blobs first, then ChainFetcher).
                let hydrated = match draft.hydrate(Some(&fetcher), true, ts).await {
                    Ok(hydrated) => hydrated,
                    Err(SpendPipelineError::MissingInputTransactions { txids }) => {
                        let mandatory_missing = is_existing_res
                            || txids
                                .iter()
                                .any(|t| extra_txids.contains(&t.trim().to_ascii_lowercase()));
                        if mandatory_missing || attempt + 1 >= MAX_HYDRATE_RETRIES {
                            return Err(map_spend_err(
                                SpendPipelineError::MissingInputTransactions { txids },
                            ));
                        }
                        for t in &txids {
                            excluded_funding_txids.insert(t.trim().to_ascii_lowercase());
                        }
                        last_missing_err =
                            Some(SpendPipelineError::MissingInputTransactions { txids });
                        attempt += 1;
                        continue;
                    }
                    Err(err) => return Err(map_spend_err(err)),
                };

                // 3. Enforce BRC-249 holding freshness before signing.
                let verified = {
                    let freshness = holding.lock().unwrap_or_else(|e| e.into_inner());
                    hydrated.verify_holding(&freshness).map_err(map_spend_err)?
                };

                // 4. Merge hydrated parent sources into a BEEF bundle (linking BUMPs once after all merges)
                //    and verify every selected input's derived signing key matches its parent locking script BEFORE signing.
                let mut beef = Beef::default();
                for (kind, bytes) in verified.sources().values() {
                    match kind {
                        TxSourceKind::Beef => {
                            let parsed = Beef::from_bytes(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source BEEF: {e}")))?;
                            beef.merge_beef_deferred(parsed);
                        }
                        TxSourceKind::RawTx => {
                            beef.merge_raw_tx(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source raw tx: {e}")))?;
                        }
                    }
                }
                beef.link_matching_bumps();

                // 4b. Validate every selected input's unproven ancestry (no rejected/invalidated
                //     ancestors, valid unproven P2PKH signatures & value conservation) BEFORE signing.
                //     Fast path: validate all unique input txids in a single DAG pass; only on error,
                //     fall back to per-UTXO checks to pinpoint/quarantine bad funding UTXOs.
                let mut unique_root_txids: Vec<String> = Vec::with_capacity(selection.selected.len());
                let mut seen_root_txids: HashSet<String> = HashSet::with_capacity(selection.selected.len());
                for utxo in &selection.selected {
                    let tid_norm = utxo.txid.trim().to_ascii_lowercase();
                    if seen_root_txids.insert(tid_norm.clone()) {
                        unique_root_txids.push(tid_norm);
                    }
                }
                if validate_beef_unproven_txs(&store, &beef, &unique_root_txids).is_err() {
                    let mut invalid_ancestor_funding: Vec<(String, String)> = Vec::new();
                    let mut invalid_ancestor_reason: Option<String> = None;
                    for utxo in &selection.selected {
                        let tid_norm = utxo.txid.trim().to_ascii_lowercase();
                        if let Err(verr) =
                            validate_beef_unproven_txs(&store, &beef, std::slice::from_ref(&tid_norm))
                        {
                            let reason = format!("Input {} failed pre-sign ancestry validation: {verr}", utxo.outpoint);
                            if extra_outpoints.contains(&utxo.outpoint) {
                                return Err(EngineError::InvalidParam(reason));
                            }
                            invalid_ancestor_funding.push((tid_norm, reason.clone()));
                            if invalid_ancestor_reason.is_none() {
                                invalid_ancestor_reason = Some(reason);
                            }
                        }
                    }
                    if !invalid_ancestor_funding.is_empty() {
                        for (bad_tid, bad_reason) in invalid_ancestor_funding {
                            let _ = store.quarantine_invalid_cached_tx(&bad_tid, &bad_reason, ts);
                            excluded_funding_txids.insert(bad_tid);
                        }
                        let err = EngineError::InvalidParam(
                            invalid_ancestor_reason.unwrap_or_else(|| "Invalid unproven ancestor".into()),
                        );
                        if is_existing_res || attempt + 1 >= MAX_HYDRATE_RETRIES {
                            return Err(err);
                        }
                        last_key_mismatch_err = Some(err);
                        attempt += 1;
                        continue;
                    }
                }

                let mut mismatched_funding: Vec<String> = Vec::new();
                let mut mismatch_reason: Option<String> = None;
                let mut derived_keys: Vec<(SecretKeyBytes, [u8; 33])> =
                    Vec::with_capacity(selection.selected.len());
                for utxo in &selection.selected {
                    let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
                    })?;
                    let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!(
                            "Parent output {}:{} out of range",
                            utxo.txid, utxo.vout
                        ))
                    })?;
                    // HC-S11-05: Verify hydrated parent satoshis match cached coin-selection value.
                    if prev_out.satoshis != utxo.satoshis {
                        let reason = format!(
                            "Input {} satoshis mismatch: cached {}, hydrated parent has {}",
                            utxo.outpoint, utxo.satoshis, prev_out.satoshis
                        );
                        if is_existing_res || extra_outpoints.contains(&utxo.outpoint) {
                            return Err(EngineError::InvalidParam(reason));
                        }
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(reason);
                        }
                        continue;
                    }
                    let privkey = derive_utxo_signing_key_with_bill_root(deriver, bill_root, utxo)?;
                    let pubkey = privkey
                        .public_key_compressed()
                        .map_err(|e| EngineError::InvalidParam(format!("pubkey derivation failed: {e}")))?;
                    let expected_lock = p2pkh_locking_script_from_pubkey(&pubkey);
                    if !handcash_bitcoin::recover::script_pays_lock(&prev_out.locking_script, &expected_lock) {
                        let reason = format!(
                            "Derived signing key for input {} does not match its locking script (missing or mismatched derivation metadata)",
                            utxo.outpoint
                        );
                        if extra_outpoints.contains(&utxo.outpoint) {
                            return Err(EngineError::InvalidParam(reason));
                        }
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(reason);
                        }
                    } else {
                        derived_keys.push((privkey, pubkey));
                    }
                }
                if !mismatched_funding.is_empty() {
                    let err = EngineError::InvalidParam(
                        mismatch_reason.unwrap_or_else(|| "Derived signing key mismatch".into()),
                    );
                    if attempt + 1 >= MAX_HYDRATE_RETRIES {
                        return Err(err);
                    }
                    for op in mismatched_funding {
                        excluded_funding_outpoints.insert(op);
                    }
                    last_key_mismatch_err = Some(err);
                    attempt += 1;
                    continue;
                }

                break (selection, ts, intent_id, verified, beef, derived_keys);
            }
        };

        // 5. Build unsigned transaction + BRC-265 `R_unexposed / change_bills` change output(s).
        let mut extra_spec_by_vout: HashMap<u32, NewOutputSpec> = req
            .extra_new_outputs
            .iter()
            .map(|s| (s.vout, s.clone()))
            .collect();
        let mut paired_outputs: Vec<(TxOutput, Option<NewOutputSpec>)> = req
            .outputs
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let spec = extra_spec_by_vout.remove(&(i as u32));
                (
                    TxOutput {
                        satoshis: o.satoshis,
                        locking_script: o.locking_script.clone(),
                    },
                    spec,
                )
            })
            .collect();

        let mut actual_fee_sats = selection.fee_sats;
        let mut actual_change_sats = selection.change_sats;
        if let Some(change_sats) = selection.change_sats {
            let rate = if req.sat_per_kb == 0 {
                DEFAULT_SAT_PER_KB
            } else {
                req.sat_per_kb
            };
            let should_split_change = bill_root.is_some()
                && is_standard_bsv_payment
                && (change_sats >= bill_policy.single_change_split_threshold_sats
                    || (change_sats >= 20_000 && change_sats >= selection.total_out.saturating_mul(2)));
            let change_amounts: Vec<u64> = if should_split_change {
                let decomp = decompose_into_bills(change_sats, &tier0_inventory, &bill_policy);
                let mut outs = decomp.all_outputs();
                if outs.len() > 1 {
                    let mut trial_tx_outs: Vec<TxOutput> = paired_outputs.iter().map(|(o, _)| o.clone()).collect();
                    for _ in 0..outs.len() {
                        trial_tx_outs.push(TxOutput {
                            satoshis: 0,
                            locking_script: vec![0u8; P2PKH_SCRIPT_LEN],
                        });
                    }
                    let split_fee = estimate_p2pkh_fee(selection.selected.len(), &trial_tx_outs, rate);
                    let extra_fee = split_fee.saturating_sub(selection.fee_sats);
                    if change_sats > extra_fee.saturating_add(bill_policy.dust_threshold_sats) {
                        let adjusted_change = change_sats - extra_fee;
                        let decomp2 = decompose_into_bills(adjusted_change, &tier0_inventory, &bill_policy);
                        let outs2 = decomp2.all_outputs();
                        if !outs2.is_empty() {
                            actual_fee_sats = split_fee.saturating_add(decomp2.absorbed_to_fee);
                            actual_change_sats = Some(decomp2.total_emitted());
                            outs = outs2;
                        } else {
                            outs = vec![change_sats];
                        }
                    } else {
                        outs = vec![change_sats];
                    }
                } else {
                    outs = vec![change_sats];
                }
                outs
            } else if change_sats >= bill_policy.dust_threshold_sats {
                vec![change_sats]
            } else {
                actual_fee_sats = selection.fee_sats.saturating_add(change_sats);
                actual_change_sats = None;
                Vec::new()
            };

            for amt in change_amounts {
                let vout = paired_outputs.len() as u32;
                if let Some(root) = bill_root {
                    let (change_out, change_spec, _key_rec) = build_brc265_bill_output(
                        root,
                        &store,
                        BillRole::ChangeBills,
                        vout,
                        amt,
                        true,
                        ts,
                    )?;
                    paired_outputs.push((change_out, Some(change_spec)));
                } else {
                    let (change_out, change_spec) =
                        build_brc29_change_output(deriver, &intent_id, vout, amt)?;
                    paired_outputs.push((change_out, Some(change_spec)));
                }
            }
        }

        // BRC-265 §2.3 & §5.3: CSPRNG-shuffle output order for standard BSV payments.
        if is_standard_bsv_payment && paired_outputs.len() >= 2 {
            shuffle_with_csprng(&mut paired_outputs);
        }

        let mut tx_outputs: Vec<TxOutput> = Vec::with_capacity(paired_outputs.len());
        let mut new_outputs: Vec<NewOutputSpec> = Vec::new();
        for (vout, (tx_out, spec_opt)) in paired_outputs.into_iter().enumerate() {
            tx_outputs.push(tx_out);
            if let Some(mut spec) = spec_opt {
                spec.vout = vout as u32;
                new_outputs.push(spec);
            }
        }
        for (_, leftover) in extra_spec_by_vout {
            new_outputs.push(leftover);
        }

        let tx_inputs: Vec<TxInput> = selection
            .selected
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

        // 6. Sign + self-verify each input with precomputed BIP-143 digests and already-derived keys.
        let digest_cache = Bip143DigestCache::new(&tx)
            .map_err(|e| EngineError::InvalidParam(format!("BIP-143 digest cache failed: {e}")))?;
        for (idx, (utxo, (privkey, pubkey))) in selection
            .selected
            .iter()
            .zip(derived_keys.iter())
            .enumerate()
        {
            let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
            })?;
            let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                EngineError::InvalidParam(format!(
                    "Parent output {}:{} out of range",
                    utxo.txid, utxo.vout
                ))
            })?;
            sign_p2pkh_input_cached_with_pubkey(
                &mut tx,
                &digest_cache,
                idx,
                privkey,
                pubkey,
                &prev_out.locking_script,
                prev_out.satoshis,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| EngineError::InvalidParam(format!("sign_p2pkh_input failed: {e}")))?;
            let valid = verify_p2pkh_input_cached(
                &tx,
                &digest_cache,
                idx,
                &prev_out.locking_script,
                prev_out.satoshis,
            )
            .map_err(|e| EngineError::InvalidParam(format!("verify_p2pkh_input failed: {e}")))?;
            if !valid {
                return Err(EngineError::InvalidParam(format!(
                    "Signed input {idx} failed local signature verification"
                )));
            }
        }
        drop(derived_keys);

        // 7. Serialize raw tx + AtomicBEEF (avoid re-parsing raw_tx and double-serializing txid).
        let raw_tx = tx
            .to_bytes()
            .map_err(|e| EngineError::InvalidParam(format!("tx serialization failed: {e}")))?;
        let txid = encode_hex(&reverse_32(double_sha256(&raw_tx)));
        beef.merge_tx(tx, txid.clone());
        let atomic_beef = beef
            .to_atomic_bytes(&txid)
            .map_err(|e| EngineError::InvalidParam(format!("AtomicBEEF build failed: {e}")))?;

        // 8. Commit atomically to SQLite (point of no return; outbox row enqueued).
        let owned_out_sats: u64 = req.extra_new_outputs.iter().map(|o| o.satoshis).sum();
        let tx_type = req.tx_type.unwrap_or_else(|| "send".to_string());
        let is_self_send = tx_type == "send" && owned_out_sats > 0;
        let is_self_transfer = tx_type == "transfer" && owned_out_sats > 0;
        let net_satoshis = if is_self_send {
            -((selection.total_out.saturating_add(actual_fee_sats)) as i64)
        } else {
            -((selection
                .total_out
                .saturating_sub(owned_out_sats)
                .saturating_add(actual_fee_sats)) as i64)
        };
        let recv_counterparty = req.counterparty.clone();
        let recv_desc = req.description.clone();
        let signed = verified
            .commit_signed_with_options(
                txid.clone(),
                req.description,
                tx_type,
                net_satoshis,
                actual_fee_sats,
                req.counterparty,
                req.app_origin,
                new_outputs,
                raw_tx,
                atomic_beef.clone(),
                ts,
                req.broadcast,
                Vec::new(),
            )
            .map_err(map_spend_err)?;
        if is_self_send {
            let recv_title = format!("Received {} sats", owned_out_sats);
            let _ = store.record_received_activity_if_missing(
                &signed.txid,
                owned_out_sats,
                &recv_title,
                recv_counterparty.as_deref(),
                false,
                ts.saturating_add(1),
            );
        } else if is_self_transfer {
            let item_label = recv_desc
                .strip_prefix("Send ")
                .or_else(|| recv_desc.strip_prefix("Transfer "))
                .unwrap_or(&recv_desc);
            let recv_title = format!("Received {item_label}");
            let _ = store.record_received_activity_if_missing(
                &signed.txid,
                owned_out_sats,
                &recv_title,
                recv_counterparty.as_deref(),
                false,
                ts.saturating_add(1),
            );
        }

        // 9. Optionally drain immediately through Broadcaster::post_beef (Arcade -> Bitails).
        let (broadcast_verdict, delivery_state) = if req.broadcast {
            let verdict = broadcaster.post_beef(&atomic_beef).await;
            let (effective, delivery) =
                apply_immediate_broadcast_verdict(&store, &signed.txid, &verdict, now_ms());
            (Some(effective), delivery)
        } else {
            (None, SendDeliveryState::NotBroadcast)
        };

        self.projector.mark_dirty(
            &req.account_id,
            req.generation,
            DirtySlices {
                balance: true,
                items: req.mark_items_dirty || !req.extra_inputs.is_empty(),
                activity: true,
                sync: false,
            },
            store.balance_summary().ok(),
        );

        Ok(SendBsvResult {
            txid: signed.txid,
            fee_sats: actual_fee_sats,
            change_sats: actual_change_sats,
            atomic_beef,
            broadcast_verdict,
            delivery_state,
        })
    }

    /// Transfer one or more held 1Sat collectables to `recipient_locking_script` via `send_bsv`.
    /// Reads exact held tip rows by indexed outpoint (never scans the whole `1sat` basket)
    /// and refuses tips missing BRC-29 custody metadata (never guesses the root key).
    pub async fn transfer_collectables(
        &self,
        req: TransferCollectablesRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        self.transfer_collectables_with_outputs(req, Vec::new(), Vec::new(), deriver)
            .await
    }

    /// Transfer one or more held 1Sat collectables to per-item locking scripts (e.g. distinct
    /// BRC-29 derived outputs for peers or self-owned `1sat` outputs) via `send_bsv`.
    pub async fn transfer_collectables_with_outputs(
        &self,
        req: TransferCollectablesRequest,
        per_item_locking_scripts: Vec<Vec<u8>>,
        extra_new_outputs: Vec<NewOutputSpec>,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        let store = self.active_store_for(&req.account_id, req.generation)?;
        let tips = load_and_validate_collectable_tips(&store, &req.outpoints)?;
        let outputs: Vec<SendOutputSpec> = if per_item_locking_scripts.is_empty() {
            if req.recipient_locking_script.is_empty() {
                return Err(EngineError::InvalidParam(
                    "Invalid recipient locking script.".into(),
                ));
            }
            tips.iter()
                .map(|_| SendOutputSpec {
                    locking_script: req.recipient_locking_script.clone(),
                    satoshis: 1,
                })
                .collect()
        } else {
            if per_item_locking_scripts.len() != tips.len()
                || per_item_locking_scripts.iter().any(|s| s.is_empty())
            {
                return Err(EngineError::InvalidParam(
                    "Recipient locking script count must match selected collectables.".into(),
                ));
            }
            per_item_locking_scripts
                .into_iter()
                .map(|locking_script| SendOutputSpec {
                    locking_script,
                    satoshis: 1,
                })
                .collect()
        };
        self.send_bsv(
            SendBsvRequest {
                account_id: req.account_id,
                generation: req.generation,
                outputs,
                description: req.description,
                counterparty: req.counterparty,
                app_origin: req.app_origin,
                sat_per_kb: req.sat_per_kb,
                broadcast: req.broadcast,
                extra_inputs: tips,
                extra_new_outputs,
                tx_type: Some("transfer".into()),
                mark_items_dirty: true,
            },
            deriver,
        )
        .await
    }

    /// Burn one or more held 1Sat collectables via `send_bsv`, packing the recovered
    /// physical satoshis into a single self-owned BRC-29 output (`max(2, count)` sats)
    /// so ordinal identity is terminated while preserving value.
    pub async fn burn_collectables(
        &self,
        req: BurnCollectablesRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        let store = self.active_store_for(&req.account_id, req.generation)?;
        let tips = load_and_validate_collectable_tips(&store, &req.outpoints)?;
        let recover_sats = (tips.len() as u64).max(2);
        let tag = format!("burn-{}-{}", now_ms(), tips.len());
        let (recovery_out, recovery_spec) =
            build_brc29_change_output(deriver, &tag, 0, recover_sats)?;
        self.send_bsv(
            SendBsvRequest {
                account_id: req.account_id,
                generation: req.generation,
                outputs: vec![SendOutputSpec {
                    locking_script: recovery_out.locking_script,
                    satoshis: recover_sats,
                }],
                description: req.description,
                counterparty: None,
                app_origin: None,
                sat_per_kb: req.sat_per_kb,
                broadcast: req.broadcast,
                extra_inputs: tips,
                extra_new_outputs: vec![recovery_spec],
                tx_type: Some("burn".into()),
                mark_items_dirty: true,
            },
            deriver,
        )
        .await
    }

    /// Settle a v2 `ordinal-v2` market listing purchase atomically:
    /// - `vin 0..=1`: buyer pad UTXOs (sum returned in `vout 0` so the ordinal satoshi lands at `vout 1`)
    /// - `vin 2`: listed item (pre-signed `SIGHASH_SINGLE|ANYONECANPAY` binding `vout 2`)
    /// - `vin 3`: BRC-48 offer token (pre-signed `SIGHASH_SINGLE|ANYONECANPAY` binding `vout 3`)
    /// - `vin 4..`: buyer funding UTXOs covering `price_sats + network_fee`
    pub async fn purchase_market_listing(
        &self,
        req: PurchaseMarketListingRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        // Serialize market settlement spends on Lane 0 (HC-S12-06, HC-S13-05).
        self.scheduler()
            .run_spend(|| async { self.purchase_market_listing_inner(req, deriver).await })
            .await
    }

    async fn purchase_market_listing_inner(
        &self,
        req: PurchaseMarketListingRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        let (store, holding) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != req.account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != req.generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: req.generation,
                });
            }
            (Arc::clone(&active.store), Arc::clone(&active.holding))
        };

        let is_testnet = req.account_id.starts_with("test:") || self.broadcaster.is_testnet();
        let fetcher = self.fetcher.with_testnet(is_testnet);
        let broadcaster = self.broadcaster.with_testnet(is_testnet);
        let active_bill_root = self.active_bill_root(&req.account_id, req.generation);
        let bill_root_ref = active_bill_root.as_ref();

        let mut all_candidates = store.list_spendable_funding_utxos_including_market_pads()?;
        let mut excluded_funding_txids: HashSet<String> = HashSet::new();
        let mut excluded_funding_outpoints: HashSet<String> = HashSet::new();
        excluded_funding_outpoints.insert(format!("{}.{}", req.item_txid, req.item_vout));
        excluded_funding_outpoints.insert(format!("{}.{}", req.offer_txid, req.offer_vout));
        let mut last_missing_err: Option<SpendPipelineError> = None;
        let mut last_key_mismatch_err: Option<EngineError> = None;
        let mut prepared_pads = false;
        const MAX_HYDRATE_RETRIES: usize = 8;
        const MAX_MISMATCH_RETRIES: usize = 64;

        let (buyer_utxos, pad_sats, fee_sats, change_sats, ts, intent_id, verified, mut beef) = {
            let mut hydrate_attempts = 0usize;
            let mut mismatch_attempts = 0usize;
            loop {
                let mut candidates = filter_keyed_funding_candidates(
                    &store,
                    deriver,
                    bill_root_ref,
                    &all_candidates,
                    &excluded_funding_txids,
                    &mut excluded_funding_outpoints,
                    &mut last_key_mismatch_err,
                );

                // Ensure at least 3 usable funding UTXOs (2 small ordinal pads + >=1 funding input).
                if candidates.len() < 3 {
                    if !prepared_pads {
                        prepared_pads = true;
                        let pad_tag = format!("market-pads-{}", now_ms());
                        let (pad_out_0, pad_spec_0) =
                            build_brc29_change_output(deriver, &pad_tag, 0, 1)?;
                        let (pad_out_1, pad_spec_1) =
                            build_brc29_change_output(deriver, &pad_tag, 1, 1)?;
                        let bill_root = self.active_bill_root(&req.account_id, req.generation);
                        let _ = self
                            .send_bsv_with_bill_root_and_reservation_inner(
                                SendBsvRequest {
                                    account_id: req.account_id.clone(),
                                    generation: req.generation,
                                    outputs: vec![
                                        SendOutputSpec {
                                            locking_script: pad_out_0.locking_script,
                                            satoshis: pad_out_0.satoshis,
                                        },
                                        SendOutputSpec {
                                            locking_script: pad_out_1.locking_script,
                                            satoshis: pad_out_1.satoshis,
                                        },
                                    ],
                                    description: "Prepare market ordinal pads".into(),
                                    counterparty: None,
                                    app_origin: req.app_origin.clone(),
                                    sat_per_kb: req.sat_per_kb,
                                    broadcast: req.broadcast,
                                    extra_inputs: Vec::new(),
                                    extra_new_outputs: vec![pad_spec_0, pad_spec_1],
                                    tx_type: Some("action".into()),
                                    mark_items_dirty: false,
                                },
                                deriver,
                                bill_root.as_ref(),
                                None,
                            )
                            .await?;
                        all_candidates = store.list_spendable_funding_utxos_including_market_pads()?;
                        continue;
                    }
                    if let Some(key_err) = last_key_mismatch_err {
                        return Err(key_err);
                    }
                    if let Some(missing_err) = last_missing_err {
                        return Err(map_spend_err(missing_err));
                    }
                    let avail: u64 = candidates.iter().map(|u| u.satoshis).sum();
                    return Err(EngineError::InvalidParam(format!(
                        "Insufficient funds: need at least {} sats, have {} sats",
                        req.price_sats.saturating_add(10),
                        avail
                    )));
                }

                // Pick 2 smallest spendable UTXOs as ordinal pads (`vin 0`, `vin 1`).
                candidates.sort_by(|a, b| {
                    a.satoshis
                        .cmp(&b.satoshis)
                        .then_with(|| a.outpoint.cmp(&b.outpoint))
                });
                let pad0 = candidates.remove(0);
                let pad1 = candidates.remove(0);
                let pad_sats = pad0.satoshis.saturating_add(pad1.satoshis);

                // Sort remaining candidates largest-first to fund `price_sats + network_fee`.
                candidates.sort_by(|a, b| {
                    b.satoshis
                        .cmp(&a.satoshis)
                        .then_with(|| a.outpoint.cmp(&b.outpoint))
                });
                let mut funding_inputs: Vec<UtxoRecord> = Vec::new();
                let mut funding_in: u64 = 0;
                let mut fee_sats: u64 = 0;
                let mut change_sats: Option<u64> = None;
                let fixed_dummy_outs = vec![
                    TxOutput { satoshis: pad_sats, locking_script: vec![0u8; P2PKH_SCRIPT_LEN] },
                    TxOutput { satoshis: 1, locking_script: vec![0u8; P2PKH_SCRIPT_LEN] },
                    TxOutput { satoshis: req.seller_sats, locking_script: req.seller_locking_script.clone() },
                    TxOutput { satoshis: req.fee_sats, locking_script: req.fee_locking_script.clone() },
                ];
                for utxo in candidates {
                    funding_in = funding_in.saturating_add(utxo.satoshis);
                    funding_inputs.push(utxo);
                    let mut unlock_sizes = vec![P2PKH_UNLOCK_EST_BYTES; 2 + funding_inputs.len()];
                    unlock_sizes.push(req.item_unlocking_script.len().max(1));
                    unlock_sizes.push(req.offer_unlocking_script.len().max(1));
                    let fee_no_change = estimate_tx_fee_with_input_sizes(&unlock_sizes, &fixed_dummy_outs, req.sat_per_kb);
                    let mut with_change = fixed_dummy_outs.clone();
                    with_change.push(TxOutput { satoshis: 0, locking_script: vec![0u8; P2PKH_SCRIPT_LEN] });
                    let fee_with_change = estimate_tx_fee_with_input_sizes(&unlock_sizes, &with_change, req.sat_per_kb);
                    if let Some((f, chg)) = settle_change_against_dust(
                        funding_in,
                        req.price_sats,
                        fee_no_change,
                        fee_with_change,
                        DEFAULT_BSV_DUST_THRESHOLD_SATS,
                    ) {
                        fee_sats = f;
                        change_sats = chg;
                        break;
                    }
                }
                if fee_sats == 0 {
                    if let Some(key_err) = last_key_mismatch_err {
                        return Err(key_err);
                    }
                    if let Some(missing_err) = last_missing_err {
                        return Err(map_spend_err(missing_err));
                    }
                    return Err(EngineError::InvalidParam(format!(
                        "Insufficient funds: need at least {} sats, have {} sats",
                        req.price_sats.saturating_add(10),
                        funding_in
                    )));
                }

                let mut buyer_utxos: Vec<UtxoRecord> = Vec::with_capacity(2 + funding_inputs.len());
                buyer_utxos.push(pad0);
                buyer_utxos.push(pad1);
                buyer_utxos.extend(funding_inputs);
                let outpoints: Vec<String> = buyer_utxos.iter().map(|u| u.outpoint.clone()).collect();
                let ts = now_ms();
                let intent_id = format!(
                    "market-buy-{ts}-{}-{}-{}",
                    outpoints.len(),
                    hydrate_attempts,
                    mismatch_attempts
                );

                let draft = DraftPlan::reserve(Arc::clone(&store), &intent_id, &outpoints, ts, 60_000)
                    .map_err(map_spend_err)?;
                let hydrated = match draft.hydrate(Some(&fetcher), true, ts).await {
                    Ok(hydrated) => hydrated,
                    Err(SpendPipelineError::MissingInputTransactions { txids }) => {
                        if hydrate_attempts + 1 >= MAX_HYDRATE_RETRIES {
                            return Err(map_spend_err(
                                SpendPipelineError::MissingInputTransactions { txids },
                            ));
                        }
                        for t in &txids {
                            excluded_funding_txids.insert(t.trim().to_ascii_lowercase());
                        }
                        last_missing_err =
                            Some(SpendPipelineError::MissingInputTransactions { txids });
                        hydrate_attempts += 1;
                        continue;
                    }
                    Err(err) => return Err(map_spend_err(err)),
                };
                let verified = {
                    let freshness = holding.lock().unwrap_or_else(|e| e.into_inner());
                    hydrated.verify_holding(&freshness).map_err(map_spend_err)?
                };

                // Merge listing BEEF + all hydrated buyer input sources and verify every selected
                // buyer input's derived signing key matches its parent locking script BEFORE signing.
                let mut beef = Beef::from_bytes(&req.listing_beef)
                    .map_err(|e| EngineError::InvalidParam(format!("Invalid listing BEEF: {e}")))?;
                for (kind, bytes) in verified.sources().values() {
                    match kind {
                        TxSourceKind::Beef => {
                            let parsed = Beef::from_bytes(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source BEEF: {e}")))?;
                            beef.merge_beef(parsed);
                        }
                        TxSourceKind::RawTx => {
                            beef.merge_raw_tx(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source raw tx: {e}")))?;
                        }
                    }
                }

                let mut mismatched_funding: Vec<String> = Vec::new();
                let mut mismatch_reason: Option<String> = None;
                for utxo in &buyer_utxos {
                    let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
                    })?;
                    let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Parent output {}:{} out of range", utxo.txid, utxo.vout))
                    })?;
                    if prev_out.satoshis != utxo.satoshis {
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(format!(
                                "Input {} satoshis mismatch: cached {}, hydrated parent has {}",
                                utxo.outpoint, utxo.satoshis, prev_out.satoshis
                            ));
                        }
                        continue;
                    }
                    if let Err(reason) =
                        check_utxo_signing_key_matches_script(deriver, bill_root_ref, utxo, &prev_out.locking_script)
                    {
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(reason);
                        }
                    }
                }
                if !mismatched_funding.is_empty() {
                    let err = EngineError::InvalidParam(
                        mismatch_reason.unwrap_or_else(|| "Derived signing key mismatch".into()),
                    );
                    if mismatch_attempts + 1 >= MAX_MISMATCH_RETRIES {
                        return Err(err);
                    }
                    for op in mismatched_funding {
                        excluded_funding_outpoints.insert(op);
                    }
                    last_key_mismatch_err = Some(err);
                    mismatch_attempts += 1;
                    continue;
                }

                break (
                    buyer_utxos,
                    pad_sats,
                    fee_sats,
                    change_sats,
                    ts,
                    intent_id,
                    verified,
                    beef,
                );
            }
        };

        // Build ordinal-v2 outputs: [0]=padReturn, [1]=buyerItem(1sat), [2]=seller, [3]=fee, [4?]=change.
        let (pad_ret_out, pad_ret_spec) =
            build_brc29_change_output(deriver, &intent_id, 0, pad_sats)?;
        let (buyer_item_out, buyer_item_spec) =
            build_brc29_item_output(deriver, &intent_id, 1, &req.item_origin, &req.item_name)?;
        let mut tx_outputs = vec![
            pad_ret_out,
            buyer_item_out,
            TxOutput {
                satoshis: req.seller_sats,
                locking_script: req.seller_locking_script.clone(),
            },
            TxOutput {
                satoshis: req.fee_sats,
                locking_script: req.fee_locking_script.clone(),
            },
        ];
        let mut new_outputs = vec![pad_ret_spec, buyer_item_spec];
        if let Some(chg) = change_sats {
            let (chg_out, chg_spec) = build_brc29_change_output(deriver, &intent_id, 4, chg)?;
            tx_outputs.push(chg_out);
            new_outputs.push(chg_spec);
        }

        // Build ordinal-v2 inputs: [0]=pad0, [1]=pad1, [2]=item, [3]=offer, [4..]=funding.
        let mut tx_inputs: Vec<TxInput> = Vec::with_capacity(buyer_utxos.len() + 2);
        tx_inputs.push(TxInput {
            prev_txid: buyer_utxos[0].txid.clone(),
            prev_vout: buyer_utxos[0].vout,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        });
        tx_inputs.push(TxInput {
            prev_txid: buyer_utxos[1].txid.clone(),
            prev_vout: buyer_utxos[1].vout,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        });
        tx_inputs.push(TxInput {
            prev_txid: req.item_txid.clone(),
            prev_vout: req.item_vout,
            unlocking_script: req.item_unlocking_script.clone(),
            sequence: 0xffff_ffff,
        });
        tx_inputs.push(TxInput {
            prev_txid: req.offer_txid.clone(),
            prev_vout: req.offer_vout,
            unlocking_script: req.offer_unlocking_script.clone(),
            sequence: 0xffff_ffff,
        });
        for u in buyer_utxos.iter().skip(2) {
            tx_inputs.push(TxInput {
                prev_txid: u.txid.clone(),
                prev_vout: u.vout,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            });
        }
        let mut tx = Transaction {
            version: 1,
            inputs: tx_inputs,
            outputs: tx_outputs,
            lock_time: 0,
        };

        // Sign and self-verify every buyer input (vin 0, vin 1, vin 4..).
        sign_and_verify_funding_inputs(
            &mut tx,
            &beef,
            deriver,
            bill_root_ref,
            &buyer_utxos,
            |buyer_idx| if buyer_idx < 2 { buyer_idx } else { buyer_idx + 2 },
            "market buyer input",
        )?;

        let raw_tx = tx
            .to_bytes()
            .map_err(|e| EngineError::InvalidParam(format!("tx serialization failed: {e}")))?;
        let txid = beef
            .merge_raw_tx(&raw_tx)
            .map_err(|e| EngineError::InvalidParam(format!("BEEF merge failed: {e}")))?;
        let atomic_beef = beef
            .to_atomic_bytes(&txid)
            .map_err(|e| EngineError::InvalidParam(format!("AtomicBEEF build failed: {e}")))?;

        let net_satoshis = -((req.price_sats.saturating_add(fee_sats)) as i64);
        let extra_spent = vec![
            format!("{}.{}", req.item_txid.trim().to_ascii_lowercase(), req.item_vout),
            format!("{}.{}", req.offer_txid.trim().to_ascii_lowercase(), req.offer_vout),
        ];
        let signed = verified
            .commit_signed_with_options(
                txid.clone(),
                req.description,
                "market-purchase".into(),
                net_satoshis,
                fee_sats,
                None,
                req.app_origin,
                new_outputs,
                raw_tx,
                atomic_beef.clone(),
                ts,
                req.broadcast,
                extra_spent,
            )
            .map_err(map_spend_err)?;

        let (broadcast_verdict, delivery_state) = if req.broadcast {
            let verdict = broadcaster.post_beef(&atomic_beef).await;
            let (effective, delivery) =
                apply_immediate_broadcast_verdict(&store, &signed.txid, &verdict, now_ms());
            (Some(effective), delivery)
        } else {
            (None, SendDeliveryState::NotBroadcast)
        };

        self.projector.mark_dirty(
            &req.account_id,
            req.generation,
            DirtySlices {
                balance: true,
                items: true,
                activity: true,
                sync: false,
            },
            store.balance_summary().ok(),
        );

        Ok(SendBsvResult {
            txid: signed.txid,
            fee_sats,
            change_sats,
            atomic_beef,
            broadcast_verdict,
            delivery_state,
        })
    }

    /// Settle a BRC-254 `token-v2` (BNT/IPT) market listing purchase atomically:
    /// - `vin 0`: listed token lot (pre-signed `SIGHASH_SINGLE|ANYONECANPAY` binding `vout 0`)
    /// - `vin 1`: BRC-48 offer token (pre-signed `SIGHASH_SINGLE|ANYONECANPAY` binding `vout 1`)
    /// - `vin 2..`: buyer funding UTXOs covering `price_sats + network_fee`
    /// - `vout 0`: seller payout, `vout 1`: market fee, `vout 2`: buyer token lot (1 sat), `vout 3?`: change
    pub async fn purchase_token_market_listing(
        &self,
        req: PurchaseTokenMarketListingRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        // Serialize token market settlement spends on Lane 0 (HC-S12-06, HC-S13-05).
        self.scheduler()
            .run_spend(|| async { self.purchase_token_market_listing_inner(req, deriver).await })
            .await
    }

    async fn purchase_token_market_listing_inner(
        &self,
        req: PurchaseTokenMarketListingRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        let (store, holding) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != req.account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != req.generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: req.generation,
                });
            }
            (Arc::clone(&active.store), Arc::clone(&active.holding))
        };

        let is_testnet = req.account_id.starts_with("test:") || self.broadcaster.is_testnet();
        let fetcher = self.fetcher.with_testnet(is_testnet);
        let broadcaster = self.broadcaster.with_testnet(is_testnet);
        let active_bill_root = self.active_bill_root(&req.account_id, req.generation);
        let bill_root_ref = active_bill_root.as_ref();

        let all_candidates = store.list_spendable_funding_utxos()?;
        let mut excluded_funding_txids: HashSet<String> = HashSet::new();
        let mut excluded_funding_outpoints: HashSet<String> = HashSet::new();
        excluded_funding_outpoints.insert(format!("{}.{}", req.item_txid, req.item_vout));
        excluded_funding_outpoints.insert(format!("{}.{}", req.offer_txid, req.offer_vout));
        let mut last_missing_err: Option<SpendPipelineError> = None;
        let mut last_key_mismatch_err: Option<EngineError> = None;
        const MAX_HYDRATE_RETRIES: usize = 8;
        const MAX_MISMATCH_RETRIES: usize = 64;

        let (buyer_utxos, fee_sats, change_sats, ts, intent_id, verified, mut beef) = {
            let mut hydrate_attempts = 0usize;
            let mut mismatch_attempts = 0usize;
            loop {
                let mut candidates = filter_keyed_funding_candidates(
                    &store,
                    deriver,
                    bill_root_ref,
                    &all_candidates,
                    &excluded_funding_txids,
                    &mut excluded_funding_outpoints,
                    &mut last_key_mismatch_err,
                );

                if candidates.is_empty() {
                    if let Some(err) = last_missing_err {
                        return Err(map_spend_err(err));
                    }
                    if let Some(err) = last_key_mismatch_err {
                        return Err(err);
                    }
                    return Err(EngineError::InvalidParam(format!(
                        "Insufficient funds: need {} sats, have 0 sats",
                        req.price_sats.saturating_add(50)
                    )));
                }

                // Select buyer funding UTXOs covering price_sats + network fee.
                // Seller inputs contribute 2 sats (1 sat lot + 1 sat offer), which cover
                // the 1-sat buyer token output + 1-sat deposit return inside seller_sats.
                let mut selected: Vec<UtxoRecord> = Vec::new();
                let mut total_in: u64 = 0;
                let mut final_fee: u64 = 0;
                let mut final_change: Option<u64> = None;
                candidates.sort_by(|a, b| b.satoshis.cmp(&a.satoshis).then_with(|| a.outpoint.cmp(&b.outpoint)));
                let fixed_token_outs = vec![
                    TxOutput { satoshis: 1, locking_script: req.buyer_token_locking_script.clone() },
                    TxOutput { satoshis: req.seller_sats, locking_script: req.seller_locking_script.clone() },
                    TxOutput { satoshis: req.fee_sats, locking_script: req.fee_locking_script.clone() },
                ];
                let mut token_outs_with_chg = fixed_token_outs.clone();
                token_outs_with_chg.push(TxOutput { satoshis: 0, locking_script: vec![0u8; P2PKH_SCRIPT_LEN] });
                let item_unlock_est = match req.ipt_item_auth.as_ref() {
                    Some(auth) => custom_input_unlock_estimate(auth).max(req.item_unlocking_script.len()),
                    None => req.item_unlocking_script.len().max(1),
                };
                for u in &candidates {
                    selected.push(u.clone());
                    total_in = total_in.saturating_add(u.satoshis);
                    let mut unlock_sizes = vec![item_unlock_est, req.offer_unlocking_script.len().max(1)];
                    unlock_sizes.resize(2 + selected.len(), P2PKH_UNLOCK_EST_BYTES);
                    let fee_no_chg = estimate_tx_fee_with_input_sizes(&unlock_sizes, &fixed_token_outs, req.sat_per_kb);
                    let fee_with_chg = estimate_tx_fee_with_input_sizes(&unlock_sizes, &token_outs_with_chg, req.sat_per_kb);
                    if let Some((f, chg)) = settle_change_against_dust(
                        total_in,
                        req.price_sats,
                        fee_no_chg,
                        fee_with_chg,
                        DEFAULT_BSV_DUST_THRESHOLD_SATS,
                    ) {
                        final_fee = f;
                        final_change = chg;
                        break;
                    }
                }
                if final_fee == 0 {
                    return Err(EngineError::InvalidParam(format!(
                        "Insufficient funds: need {} sats, have {total_in} sats",
                        req.price_sats.saturating_add(50)
                    )));
                }

                let outpoints: Vec<String> = selected.iter().map(|u| u.outpoint.clone()).collect();
                let ts = now_ms();
                let intent_id = format!("market-token-buy-{ts}-{}-{}-{}", outpoints.len(), hydrate_attempts, mismatch_attempts);
                let draft = DraftPlan::reserve(Arc::clone(&store), &intent_id, &outpoints, ts, 60_000)
                    .map_err(map_spend_err)?;
                let hydrated = match draft.hydrate(Some(&fetcher), true, ts).await {
                    Ok(h) => h,
                    Err(SpendPipelineError::MissingInputTransactions { txids }) => {
                        if hydrate_attempts + 1 >= MAX_HYDRATE_RETRIES {
                            return Err(map_spend_err(SpendPipelineError::MissingInputTransactions { txids }));
                        }
                        for t in &txids {
                            excluded_funding_txids.insert(t.trim().to_ascii_lowercase());
                        }
                        last_missing_err = Some(SpendPipelineError::MissingInputTransactions { txids });
                        hydrate_attempts += 1;
                        continue;
                    }
                    Err(err) => return Err(map_spend_err(err)),
                };
                let verified = {
                    let freshness = holding.lock().unwrap_or_else(|e| e.into_inner());
                    hydrated.verify_holding(&freshness).map_err(map_spend_err)?
                };

                let mut beef = Beef::from_bytes(&req.listing_beef)
                    .map_err(|e| EngineError::InvalidParam(format!("Invalid listing BEEF: {e}")))?;
                for (kind, bytes) in verified.sources().values() {
                    match kind {
                        TxSourceKind::Beef => {
                            let parsed = Beef::from_bytes(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source BEEF: {e}")))?;
                            beef.merge_beef(parsed);
                        }
                        TxSourceKind::RawTx => {
                            beef.merge_raw_tx(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source raw tx: {e}")))?;
                        }
                    }
                }

                let mut mismatched_funding: Vec<String> = Vec::new();
                let mut mismatch_reason: Option<String> = None;
                for utxo in &selected {
                    let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
                    })?;
                    let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Parent output {}:{} out of range", utxo.txid, utxo.vout))
                    })?;
                    if prev_out.satoshis != utxo.satoshis {
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(format!(
                                "Input {} satoshis mismatch: cached {}, hydrated parent has {}",
                                utxo.outpoint, utxo.satoshis, prev_out.satoshis
                            ));
                        }
                        continue;
                    }
                    if let Err(reason) = check_utxo_signing_key_matches_script(deriver, bill_root_ref, utxo, &prev_out.locking_script) {
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(reason);
                        }
                    }
                }
                if !mismatched_funding.is_empty() {
                    let err = EngineError::InvalidParam(mismatch_reason.unwrap_or_else(|| "Derived signing key mismatch".into()));
                    if mismatch_attempts + 1 >= MAX_MISMATCH_RETRIES {
                        return Err(err);
                    }
                    for op in mismatched_funding {
                        excluded_funding_outpoints.insert(op);
                    }
                    last_key_mismatch_err = Some(err);
                    mismatch_attempts += 1;
                    continue;
                }

                break (selected, final_fee, final_change, ts, intent_id, verified, beef);
            }
        };

        // Build token-v2 outputs: [0]=seller, [1]=fee, [2]=buyerToken(1sat), [3?]=change.
        let mut tx_outputs = vec![
            TxOutput {
                satoshis: req.seller_sats,
                locking_script: req.seller_locking_script.clone(),
            },
            TxOutput {
                satoshis: req.fee_sats,
                locking_script: req.fee_locking_script.clone(),
            },
            TxOutput {
                satoshis: 1,
                locking_script: req.buyer_token_locking_script.clone(),
            },
        ];
        let mut buyer_spec = req.buyer_token_output_spec.clone();
        buyer_spec.vout = 2;
        let mut new_outputs = vec![buyer_spec];
        if let Some(chg) = change_sats {
            let (chg_out, chg_spec) = build_brc29_change_output(deriver, &intent_id, 3, chg)?;
            tx_outputs.push(chg_out);
            new_outputs.push(chg_spec);
        }

        // Build token-v2 inputs: [0]=lot, [1]=offer, [2..]=buyer funding.
        let mut tx_inputs: Vec<TxInput> = Vec::with_capacity(buyer_utxos.len() + 2);
        tx_inputs.push(TxInput {
            prev_txid: req.item_txid.clone(),
            prev_vout: req.item_vout,
            unlocking_script: req.item_unlocking_script.clone(),
            sequence: 0xffff_ffff,
        });
        tx_inputs.push(TxInput {
            prev_txid: req.offer_txid.clone(),
            prev_vout: req.offer_vout,
            unlocking_script: req.offer_unlocking_script.clone(),
            sequence: 0xffff_ffff,
        });
        for u in &buyer_utxos {
            tx_inputs.push(TxInput {
                prev_txid: u.txid.clone(),
                prev_vout: u.vout,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            });
        }
        let mut tx = Transaction {
            version: 1,
            inputs: tx_inputs,
            outputs: tx_outputs,
            lock_time: 0,
        };

        // Sign and verify buyer funding inputs (vin 2..).
        sign_and_verify_funding_inputs(
            &mut tx,
            &beef,
            deriver,
            bill_root_ref,
            &buyer_utxos,
            |idx| idx + 2,
            "token market buyer input",
        )?;

        if let Some(ref ipt_auth) = req.ipt_item_auth {
            let item_tid = req.item_txid.trim().to_ascii_lowercase();
            let parent = beef.find_tx(&item_tid).ok_or_else(|| {
                EngineError::InvalidParam(format!("IPT listing parent tx {item_tid} missing from BEEF"))
            })?;
            let prev_out = parent.outputs.get(req.item_vout as usize).ok_or_else(|| {
                EngineError::InvalidParam(format!("IPT listing output {item_tid}:{} out of range", req.item_vout))
            })?;
            tx.inputs[0].unlocking_script = build_presigned_holder_ipt_unlock(
                &tx,
                0,
                &prev_out.locking_script,
                prev_out.satoshis,
                ipt_auth,
            )?;
        }

        let raw_tx = tx.to_bytes().map_err(|e| EngineError::InvalidParam(format!("tx serialization failed: {e}")))?;
        let txid = beef.merge_raw_tx(&raw_tx).map_err(|e| EngineError::InvalidParam(format!("BEEF merge failed: {e}")))?;
        let atomic_beef = beef.to_atomic_bytes(&txid).map_err(|e| EngineError::InvalidParam(format!("AtomicBEEF build failed: {e}")))?;

        let net_satoshis = -((req.price_sats.saturating_add(fee_sats)) as i64);
        let extra_spent = vec![
            format!("{}.{}", req.item_txid.trim().to_ascii_lowercase(), req.item_vout),
            format!("{}.{}", req.offer_txid.trim().to_ascii_lowercase(), req.offer_vout),
        ];
        let signed = verified
            .commit_signed_with_options(
                txid.clone(),
                req.description,
                "market-purchase".into(),
                net_satoshis,
                fee_sats,
                None,
                req.app_origin,
                new_outputs,
                raw_tx,
                atomic_beef.clone(),
                ts,
                req.broadcast,
                extra_spent,
            )
            .map_err(map_spend_err)?;

        let (broadcast_verdict, delivery_state) = if req.broadcast {
            let verdict = broadcaster.post_beef(&atomic_beef).await;
            let (effective, delivery) =
                apply_immediate_broadcast_verdict(&store, &signed.txid, &verdict, now_ms());
            (Some(effective), delivery)
        } else {
            (None, SendDeliveryState::NotBroadcast)
        };

        self.projector.mark_dirty(
            &req.account_id,
            req.generation,
            DirtySlices { balance: true, items: true, activity: true, sync: false },
            store.balance_summary().ok(),
        );

        Ok(SendBsvResult {
            txid: signed.txid,
            fee_sats,
            change_sats,
            atomic_beef,
            broadcast_verdict,
            delivery_state,
        })
    }

    /// Cancel a BRC-48 market listing by spending both the listed item/token (`vin 0`)
    /// and the offer token (`vin 1`) with `SIGHASH_ALL|FORKID`, returning the asset at `vout 0`.
    pub async fn cancel_market_listing(
        &self,
        req: CancelMarketListingRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        // Serialize market cancel spends on Lane 0 (HC-S12-06, HC-S13-05).
        self.scheduler()
            .run_spend(|| async { self.cancel_market_listing_inner(req, deriver).await })
            .await
    }

    async fn cancel_market_listing_inner(
        &self,
        req: CancelMarketListingRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        let (store, holding) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != req.account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != req.generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: req.generation,
                });
            }
            (Arc::clone(&active.store), Arc::clone(&active.holding))
        };

        let is_testnet = req.account_id.starts_with("test:") || self.broadcaster.is_testnet();
        let fetcher = self.fetcher.with_testnet(is_testnet);
        let broadcaster = self.broadcaster.with_testnet(is_testnet);

        let all_candidates = store.list_spendable_funding_utxos()?;
        let mut excluded_funding_txids: HashSet<String> = HashSet::new();
        let mut excluded_funding_outpoints: HashSet<String> = HashSet::new();
        excluded_funding_outpoints.insert(format!("{}.{}", req.item_txid, req.item_vout));
        excluded_funding_outpoints.insert(format!("{}.{}", req.offer_txid, req.offer_vout));
        let mut last_missing_err: Option<SpendPipelineError> = None;
        let mut last_key_mismatch_err: Option<EngineError> = None;
        let active_bill_root = self.active_bill_root(&req.account_id, req.generation);
        let bill_root_ref = active_bill_root.as_ref();
        const MAX_HYDRATE_RETRIES: usize = 8;
        const MAX_MISMATCH_RETRIES: usize = 64;

        let (funding_utxos, fee_sats, change_sats, ts, intent_id, verified, mut beef) = {
            let mut hydrate_attempts = 0usize;
            let mut mismatch_attempts = 0usize;
            loop {
                let mut candidates = filter_keyed_funding_candidates(
                    &store,
                    deriver,
                    bill_root_ref,
                    &all_candidates,
                    &excluded_funding_txids,
                    &mut excluded_funding_outpoints,
                    &mut last_key_mismatch_err,
                );

                // Select >=1 funding UTXO to pay the network fee (the 2 input sats cover the 1-sat return + 1 sat).
                let mut selected: Vec<UtxoRecord> = Vec::new();
                let mut total_in: u64 = 1; // 1 sat surplus from offer deposit (2 in - 1 return out)
                let mut final_fee: u64 = 0;
                let mut final_change: Option<u64> = None;
                candidates.sort_by(|a, b| b.satoshis.cmp(&a.satoshis).then_with(|| a.outpoint.cmp(&b.outpoint)));
                let cancel_fixed_outs = vec![TxOutput {
                    satoshis: 1,
                    locking_script: req.return_locking_script.clone(),
                }];
                let mut cancel_outs_with_chg = cancel_fixed_outs.clone();
                cancel_outs_with_chg.push(TxOutput { satoshis: 0, locking_script: vec![0u8; P2PKH_SCRIPT_LEN] });
                for u in &candidates {
                    selected.push(u.clone());
                    total_in = total_in.saturating_add(u.satoshis);
                    let mut unlock_sizes = vec![P2PKH_UNLOCK_EST_BYTES; 2 + selected.len()];
                    if !req.item_is_p2pkh {
                        unlock_sizes[0] = 200;
                    }
                    let fee_no_chg = estimate_tx_fee_with_input_sizes(&unlock_sizes, &cancel_fixed_outs, req.sat_per_kb);
                    let fee_with_chg = estimate_tx_fee_with_input_sizes(&unlock_sizes, &cancel_outs_with_chg, req.sat_per_kb);
                    if let Some((f, chg)) = settle_change_against_dust(
                        total_in,
                        0,
                        fee_no_chg,
                        fee_with_chg,
                        DEFAULT_BSV_DUST_THRESHOLD_SATS,
                    ) {
                        final_fee = f;
                        final_change = chg;
                        break;
                    }
                }
                if final_fee == 0 {
                    if let Some(err) = last_missing_err {
                        return Err(map_spend_err(err));
                    }
                    if let Some(err) = last_key_mismatch_err {
                        return Err(err);
                    }
                    return Err(EngineError::InvalidParam(format!("Insufficient funds: need 50 sats, have {total_in} sats")));
                }

                let outpoints: Vec<String> = selected.iter().map(|u| u.outpoint.clone()).collect();
                let ts = now_ms();
                let intent_id = format!("market-cancel-{ts}-{}-{}-{}", outpoints.len(), hydrate_attempts, mismatch_attempts);
                let draft = DraftPlan::reserve(Arc::clone(&store), &intent_id, &outpoints, ts, 60_000)
                    .map_err(map_spend_err)?;
                let hydrated = match draft.hydrate(Some(&fetcher), true, ts).await {
                    Ok(h) => h,
                    Err(SpendPipelineError::MissingInputTransactions { txids }) => {
                        if hydrate_attempts + 1 >= MAX_HYDRATE_RETRIES {
                            return Err(map_spend_err(SpendPipelineError::MissingInputTransactions { txids }));
                        }
                        for t in &txids {
                            excluded_funding_txids.insert(t.trim().to_ascii_lowercase());
                        }
                        last_missing_err = Some(SpendPipelineError::MissingInputTransactions { txids });
                        hydrate_attempts += 1;
                        continue;
                    }
                    Err(err) => return Err(map_spend_err(err)),
                };
                let verified = {
                    let freshness = holding.lock().unwrap_or_else(|e| e.into_inner());
                    hydrated.verify_holding(&freshness).map_err(map_spend_err)?
                };

                let mut beef = Beef::from_bytes(&req.listing_beef)
                    .map_err(|e| EngineError::InvalidParam(format!("Invalid listing BEEF: {e}")))?;
                for (kind, bytes) in verified.sources().values() {
                    match kind {
                        TxSourceKind::Beef => {
                            let parsed = Beef::from_bytes(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source BEEF: {e}")))?;
                            beef.merge_beef(parsed);
                        }
                        TxSourceKind::RawTx => {
                            beef.merge_raw_tx(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source raw tx: {e}")))?;
                        }
                    }
                }

                let mut mismatched_funding: Vec<String> = Vec::new();
                let mut mismatch_reason: Option<String> = None;
                for utxo in &selected {
                    let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
                    })?;
                    let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Parent output {}:{} out of range", utxo.txid, utxo.vout))
                    })?;
                    if prev_out.satoshis != utxo.satoshis {
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(format!(
                                "Input {} satoshis mismatch: cached {}, hydrated parent has {}",
                                utxo.outpoint, utxo.satoshis, prev_out.satoshis
                            ));
                        }
                        continue;
                    }
                    if let Err(reason) = check_utxo_signing_key_matches_script(deriver, bill_root_ref, utxo, &prev_out.locking_script) {
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(reason);
                        }
                    }
                }
                if !mismatched_funding.is_empty() {
                    let err = EngineError::InvalidParam(mismatch_reason.unwrap_or_else(|| "Derived signing key mismatch".into()));
                    if mismatch_attempts + 1 >= MAX_MISMATCH_RETRIES {
                        return Err(err);
                    }
                    for op in mismatched_funding {
                        excluded_funding_outpoints.insert(op);
                    }
                    last_key_mismatch_err = Some(err);
                    mismatch_attempts += 1;
                    continue;
                }

                break (selected, final_fee, final_change, ts, intent_id, verified, beef);
            }
        };

        let listing_tx = beef
            .find_tx(&req.item_txid)
            .ok_or_else(|| EngineError::InvalidParam(format!("Listing tx {} missing from BEEF", req.item_txid)))?
            .clone();
        let item_prev_out = listing_tx
            .outputs
            .get(req.item_vout as usize)
            .ok_or_else(|| EngineError::InvalidParam("Listed item vout out of range".into()))?;
        let offer_prev_out = listing_tx
            .outputs
            .get(req.offer_vout as usize)
            .ok_or_else(|| EngineError::InvalidParam("Listed offer vout out of range".into()))?;

        let mut tx_outputs = vec![TxOutput {
            satoshis: 1,
            locking_script: req.return_locking_script.clone(),
        }];
        let mut return_spec = req.return_output_spec.clone();
        return_spec.vout = 0;
        let mut new_outputs = vec![return_spec];
        if let Some(chg) = change_sats {
            let (chg_out, chg_spec) = build_brc29_change_output(deriver, &intent_id, 1, chg)?;
            tx_outputs.push(chg_out);
            new_outputs.push(chg_spec);
        }

        let mut tx_inputs: Vec<TxInput> = Vec::with_capacity(funding_utxos.len() + 2);
        tx_inputs.push(TxInput {
            prev_txid: req.item_txid.clone(),
            prev_vout: req.item_vout,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        });
        tx_inputs.push(TxInput {
            prev_txid: req.offer_txid.clone(),
            prev_vout: req.offer_vout,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        });
        for u in &funding_utxos {
            tx_inputs.push(TxInput {
                prev_txid: u.txid.clone(),
                prev_vout: u.vout,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            });
        }
        let mut tx = Transaction {
            version: 1,
            inputs: tx_inputs,
            outputs: tx_outputs,
            lock_time: 0,
        };

        // Sign vin 0 (listed item/token) with SIGHASH_ALL|FORKID.
        if req.item_is_p2pkh {
            sign_p2pkh_input(
                &mut tx,
                0,
                &req.item_signing_key,
                &item_prev_out.locking_script,
                item_prev_out.satoshis,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| EngineError::InvalidParam(format!("Cancel item sign failed: {e}")))?;
        } else {
            let digest = handcash_bitcoin::signer::bip143_sighash(
                &tx,
                0,
                &item_prev_out.locking_script,
                item_prev_out.satoshis,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| EngineError::InvalidParam(format!("Cancel token lot sighash failed: {e}")))?;
            let mut sig = handcash_primitives::keys::sign_ecdsa_der(&req.item_signing_key, &digest)
                .map_err(|e| EngineError::InvalidParam(format!("Cancel token lot sign failed: {e}")))?;
            sig.push(SIGHASH_ALL_FORKID as u8);
            let mut unlock = Vec::with_capacity(sig.len() + 2);
            handcash_bitcoin::signer::push_script_data(&mut unlock, &sig);
            tx.inputs[0].unlocking_script = unlock;
        }

        // Sign vin 1 (BRC-48 offer token) checksig-only with SIGHASH_ALL|FORKID.
        {
            let digest = handcash_bitcoin::signer::bip143_sighash(
                &tx,
                1,
                &offer_prev_out.locking_script,
                offer_prev_out.satoshis,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| EngineError::InvalidParam(format!("Cancel offer sighash failed: {e}")))?;
            let mut sig = handcash_primitives::keys::sign_ecdsa_der(&req.offer_signing_key, &digest)
                .map_err(|e| EngineError::InvalidParam(format!("Cancel offer sign failed: {e}")))?;
            sig.push(SIGHASH_ALL_FORKID as u8);
            let mut unlock = Vec::with_capacity(sig.len() + 2);
            handcash_bitcoin::signer::push_script_data(&mut unlock, &sig);
            tx.inputs[1].unlocking_script = unlock;
        }

        // Sign funding inputs (vin 2..).
        sign_and_verify_funding_inputs(
            &mut tx,
            &beef,
            deriver,
            bill_root_ref,
            &funding_utxos,
            |idx| idx + 2,
            "cancel funding input",
        )?;

        let raw_tx = tx.to_bytes().map_err(|e| EngineError::InvalidParam(format!("tx serialization failed: {e}")))?;
        let txid = beef.merge_raw_tx(&raw_tx).map_err(|e| EngineError::InvalidParam(format!("BEEF merge failed: {e}")))?;
        let atomic_beef = beef.to_atomic_bytes(&txid).map_err(|e| EngineError::InvalidParam(format!("AtomicBEEF build failed: {e}")))?;

        let net_satoshis = -(fee_sats as i64);
        let extra_spent = vec![
            format!("{}.{}", req.item_txid.trim().to_ascii_lowercase(), req.item_vout),
            format!("{}.{}", req.offer_txid.trim().to_ascii_lowercase(), req.offer_vout),
        ];
        let signed = verified
            .commit_signed_with_options(
                txid.clone(),
                req.description,
                "market-cancel".into(),
                net_satoshis,
                fee_sats,
                None,
                req.app_origin,
                new_outputs,
                raw_tx,
                atomic_beef.clone(),
                ts,
                req.broadcast,
                extra_spent,
            )
            .map_err(map_spend_err)?;

        let (broadcast_verdict, delivery_state) = if req.broadcast {
            let verdict = broadcaster.post_beef(&atomic_beef).await;
            let (effective, delivery) =
                apply_immediate_broadcast_verdict(&store, &signed.txid, &verdict, now_ms());
            (Some(effective), delivery)
        } else {
            (None, SendDeliveryState::NotBroadcast)
        };

        self.projector.mark_dirty(
            &req.account_id,
            req.generation,
            DirtySlices { balance: true, items: true, activity: true, sync: false },
            store.balance_summary().ok(),
        );

        Ok(SendBsvResult {
            txid: signed.txid,
            fee_sats,
            change_sats,
            atomic_beef,
            broadcast_verdict,
            delivery_state,
        })
    }

    /// Build, sign, commit, and optionally broadcast a transaction combining caller-supplied
    /// custom inputs (pre-signed 0xC3 or checksig-only 0x41 BNT lots) with wallet BSV funding
    /// inputs and BRC-29 change.
    pub async fn execute_custom_inputs_tx(
        &self,
        req: ExecuteCustomInputsTxRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        // Serialize custom-input spends on Lane 0 (HC-S12-06, HC-S13-05).
        self.scheduler()
            .run_spend(|| async { self.execute_custom_inputs_tx_inner(req, deriver).await })
            .await
    }

    async fn execute_custom_inputs_tx_inner(
        &self,
        req: ExecuteCustomInputsTxRequest,
        deriver: &KeyDeriver,
    ) -> Result<SendBsvResult, EngineError> {
        if req.custom_inputs.is_empty() {
            return Err(EngineError::InvalidParam(
                "execute_custom_inputs_tx requires at least one custom input".into(),
            ));
        }
        if req.outputs.is_empty() {
            return Err(EngineError::InvalidParam(
                "execute_custom_inputs_tx requires at least one output".into(),
            ));
        }

        let (store, holding) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != req.account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != req.generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: req.generation,
                });
            }
            (Arc::clone(&active.store), Arc::clone(&active.holding))
        };

        let is_testnet = req.account_id.starts_with("test:") || self.broadcaster.is_testnet();
        let fetcher = self.fetcher.with_testnet(is_testnet);
        let broadcaster = self.broadcaster.with_testnet(is_testnet);
        let sat_per_kb = if req.sat_per_kb == 0 { DEFAULT_SAT_PER_KB } else { req.sat_per_kb };

        // Assemble ancestry BEEF for every custom input (caller-provided BEEF, local store, or network).
        let mut base_beef = Beef::default();
        let mut custom_parent_txids: Vec<String> = Vec::with_capacity(req.custom_inputs.len());
        let mut custom_outpoints: Vec<String> = Vec::with_capacity(req.custom_inputs.len());
        let mut seen_custom_outpoints: HashSet<String> = HashSet::with_capacity(req.custom_inputs.len());
        for ci in &req.custom_inputs {
            let tid = ci.txid.trim().to_ascii_lowercase();
            let op = format!("{tid}.{}", ci.vout);
            if !seen_custom_outpoints.insert(op.clone()) {
                return Err(EngineError::InvalidParam(format!(
                    "Duplicate custom input outpoint: {op}"
                )));
            }
            custom_outpoints.push(op);
            custom_parent_txids.push(tid.clone());
            if let Some(ref bytes) = ci.source_beef {
                if let Ok(parsed) = Beef::from_bytes(bytes) {
                    base_beef.merge_beef(parsed);
                } else {
                    base_beef.merge_raw_tx(bytes).map_err(|e| {
                        EngineError::InvalidParam(format!("Invalid custom input source for {tid}: {e}"))
                    })?;
                }
            }
            if base_beef.find_tx(&tid).is_none() {
                if let Ok(Some((kind, bytes))) =
                    store.get_tx_source_bytes_capped(&tid, MAX_SPEND_BEEF_BYTES)
                {
                    if kind == "beef" {
                        if let Ok(parsed) = Beef::from_bytes(&bytes) {
                            base_beef.merge_beef(parsed);
                        }
                    } else {
                        let _ = base_beef.merge_raw_tx(&bytes);
                    }
                }
            }
            if base_beef.find_tx(&tid).is_none() {
                if let Ok(src) = fetcher.fetch_tx_source(&tid, true).await {
                    if src.bytes.len() <= MAX_SPEND_BEEF_BYTES {
                        let kind_str = match src.kind {
                            TxSourceKind::Beef => "beef",
                            TxSourceKind::RawTx => "raw_tx",
                        };
                        let _ = store.upsert_tx_blob(&tid, kind_str, &src.bytes, now_ms());
                        match src.kind {
                            TxSourceKind::Beef => {
                                if let Ok(parsed) = Beef::from_bytes(&src.bytes) {
                                    base_beef.merge_beef(parsed);
                                }
                            }
                            TxSourceKind::RawTx => {
                                let _ = base_beef.merge_raw_tx(&src.bytes);
                            }
                        }
                    }
                }
            }
            let parent = base_beef.find_tx(&tid).ok_or_else(|| {
                EngineError::InvalidParam(format!(
                    "Custom input parent transaction {tid} missing from local store and offer BEEF"
                ))
            })?;
            let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                EngineError::InvalidParam(format!(
                    "Custom input output {tid}:{} out of range",
                    ci.vout
                ))
            })?;
            // HC-S11-04: Validate hydrated parent satoshis against caller-supplied ci.satoshis.
            if prev_out.satoshis != ci.satoshis {
                return Err(EngineError::InvalidParam(format!(
                    "Custom input {tid}:{} satoshis mismatch: claimed {}, hydrated parent has {}",
                    ci.vout, ci.satoshis, prev_out.satoshis
                )));
            }
        }
        base_beef.link_matching_bumps();
        upgrade_beef_from_local_store(&store, &mut base_beef, &custom_parent_txids);

        // HC-S11-06: Fail closed early if any locally tracked custom input is not spendable.
        for rec in store.get_utxos_by_outpoints(&custom_outpoints)? {
            if !matches!(rec.state, UtxoState::Spendable | UtxoState::UnconfirmedChange) {
                return Err(EngineError::InvalidParam(format!(
                    "Custom input {} is not spendable (state={})",
                    rec.outpoint,
                    rec.state.as_str()
                )));
            }
        }

        let custom_in_sats: u64 = req
            .custom_inputs
            .iter()
            .try_fold(0u64, |acc, ci| acc.checked_add(ci.satoshis))
            .ok_or_else(|| EngineError::InvalidParam("Custom input satoshis overflow".into()))?;
        let fixed_out_sats: u64 = req
            .outputs
            .iter()
            .try_fold(0u64, |acc, o| acc.checked_add(o.satoshis))
            .ok_or_else(|| EngineError::InvalidParam("Output satoshis overflow".into()))?;


        let all_candidates = store.list_spendable_funding_utxos()?;
        let mut excluded_funding_txids: HashSet<String> = HashSet::new();
        let mut excluded_funding_outpoints: HashSet<String> = HashSet::new();
        for ci in &req.custom_inputs {
            excluded_funding_outpoints.insert(format!("{}.{}", ci.txid.trim().to_ascii_lowercase(), ci.vout));
        }
        let active_bill_root = self.active_bill_root(&req.account_id, req.generation);
        let bill_root_ref = active_bill_root.as_ref();
        let mut last_missing_err: Option<SpendPipelineError> = None;
        let mut last_key_mismatch_err: Option<EngineError> = None;
        const MAX_HYDRATE_RETRIES: usize = 8;
        const MAX_MISMATCH_RETRIES: usize = 64;

        let (funding_utxos, fee_sats, change_sats, ts, intent_id, verified, mut beef) = {
            let mut hydrate_attempts = 0usize;
            let mut mismatch_attempts = 0usize;
            loop {
                let mut candidates = filter_keyed_funding_candidates(
                    &store,
                    deriver,
                    bill_root_ref,
                    &all_candidates,
                    &excluded_funding_txids,
                    &mut excluded_funding_outpoints,
                    &mut last_key_mismatch_err,
                );

                if candidates.is_empty() {
                    if let Some(err) = last_missing_err {
                        return Err(map_spend_err(err));
                    }
                    if let Some(err) = last_key_mismatch_err {
                        return Err(err);
                    }
                    return Err(EngineError::InvalidParam(format!(
                        "Insufficient funds: need {} sats, have 0 sats",
                        fixed_out_sats.saturating_sub(custom_in_sats).saturating_add(50)
                    )));
                }

                let mut selected: Vec<UtxoRecord> = Vec::new();
                let mut total_in: u64 = custom_in_sats;
                let mut final_fee: u64 = 0;
                let mut final_change: Option<u64> = None;
                candidates.sort_by(|a, b| {
                    b.satoshis
                        .cmp(&a.satoshis)
                        .then_with(|| a.outpoint.cmp(&b.outpoint))
                });
                let custom_fixed_outs: Vec<TxOutput> = req
                    .outputs
                    .iter()
                    .map(|o| TxOutput { satoshis: o.satoshis, locking_script: o.locking_script.clone() })
                    .collect();
                let mut custom_outs_with_chg = custom_fixed_outs.clone();
                custom_outs_with_chg.push(TxOutput { satoshis: 0, locking_script: vec![0u8; P2PKH_SCRIPT_LEN] });
                let custom_unlock_sizes: Vec<usize> = req
                    .custom_inputs
                    .iter()
                    .map(|ci| custom_input_unlock_estimate(&ci.auth))
                    .collect();
                for u in &candidates {
                    selected.push(u.clone());
                    total_in = total_in.saturating_add(u.satoshis);
                    let mut unlock_sizes = custom_unlock_sizes.clone();
                    unlock_sizes.resize(custom_unlock_sizes.len() + selected.len(), P2PKH_UNLOCK_EST_BYTES);
                    let fee_no_chg = estimate_tx_fee_with_input_sizes(&unlock_sizes, &custom_fixed_outs, sat_per_kb);
                    let fee_with_chg = estimate_tx_fee_with_input_sizes(&unlock_sizes, &custom_outs_with_chg, sat_per_kb);
                    if let Some((f, chg)) = settle_change_against_dust(
                        total_in,
                        fixed_out_sats,
                        fee_no_chg,
                        fee_with_chg,
                        DEFAULT_BSV_DUST_THRESHOLD_SATS,
                    ) {
                        final_fee = f;
                        final_change = chg;
                        break;
                    }
                }
                if final_fee == 0 {
                    return Err(EngineError::InvalidParam(format!(
                        "Insufficient funds: need {} sats, have {} sats",
                        fixed_out_sats.saturating_sub(custom_in_sats).saturating_add(50),
                        total_in.saturating_sub(custom_in_sats)
                    )));
                }

                let outpoints: Vec<String> = selected.iter().map(|u| u.outpoint.clone()).collect();
                let ts = now_ms();
                let intent_id = format!(
                    "custom-tx-{ts}-{}-{}-{}",
                    outpoints.len(),
                    hydrate_attempts,
                    mismatch_attempts
                );
                let draft = DraftPlan::reserve(Arc::clone(&store), &intent_id, &outpoints, ts, 60_000)
                    .map_err(map_spend_err)?;
                let hydrated = match draft.hydrate(Some(&fetcher), true, ts).await {
                    Ok(h) => h,
                    Err(SpendPipelineError::MissingInputTransactions { txids }) => {
                        if hydrate_attempts + 1 >= MAX_HYDRATE_RETRIES {
                            return Err(map_spend_err(SpendPipelineError::MissingInputTransactions { txids }));
                        }
                        for t in &txids {
                            excluded_funding_txids.insert(t.trim().to_ascii_lowercase());
                        }
                        last_missing_err = Some(SpendPipelineError::MissingInputTransactions { txids });
                        hydrate_attempts += 1;
                        continue;
                    }
                    Err(err) => return Err(map_spend_err(err)),
                };
                let verified = {
                    let freshness = holding.lock().unwrap_or_else(|e| e.into_inner());
                    hydrated.verify_holding(&freshness).map_err(map_spend_err)?
                };

                let mut beef = base_beef.clone();
                for (kind, bytes) in verified.sources().values() {
                    match kind {
                        TxSourceKind::Beef => {
                            let parsed = Beef::from_bytes(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source BEEF: {e}")))?;
                            beef.merge_beef(parsed);
                        }
                        TxSourceKind::RawTx => {
                            beef.merge_raw_tx(bytes)
                                .map_err(|e| EngineError::InvalidParam(format!("Invalid source raw tx: {e}")))?;
                        }
                    }
                }

                let mut mismatched_funding: Vec<String> = Vec::new();
                let mut mismatch_reason: Option<String> = None;
                for utxo in &selected {
                    let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
                    })?;
                    let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Parent output {}:{} out of range", utxo.txid, utxo.vout))
                    })?;
                    if prev_out.satoshis != utxo.satoshis {
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(format!(
                                "Input {} satoshis mismatch: cached {}, hydrated parent has {}",
                                utxo.outpoint, utxo.satoshis, prev_out.satoshis
                            ));
                        }
                        continue;
                    }
                    if let Err(reason) = check_utxo_signing_key_matches_script(deriver, bill_root_ref, utxo, &prev_out.locking_script) {
                        mismatched_funding.push(utxo.outpoint.clone());
                        if mismatch_reason.is_none() {
                            mismatch_reason = Some(reason);
                        }
                    }
                }
                if !mismatched_funding.is_empty() {
                    let err = EngineError::InvalidParam(mismatch_reason.unwrap_or_else(|| "Derived signing key mismatch".into()));
                    if mismatch_attempts + 1 >= MAX_MISMATCH_RETRIES {
                        return Err(err);
                    }
                    for op in mismatched_funding {
                        excluded_funding_outpoints.insert(op);
                    }
                    last_key_mismatch_err = Some(err);
                    mismatch_attempts += 1;
                    continue;
                }

                break (selected, final_fee, final_change, ts, intent_id, verified, beef);
            }
        };

        let mut tx_outputs: Vec<TxOutput> = req
            .outputs
            .iter()
            .map(|o| TxOutput {
                satoshis: o.satoshis,
                locking_script: o.locking_script.clone(),
            })
            .collect();
        let mut new_outputs = req.new_outputs;
        if let Some(chg) = change_sats {
            let chg_vout = tx_outputs.len() as u32;
            let (chg_out, chg_spec) = build_brc29_change_output(deriver, &intent_id, chg_vout, chg)?;
            tx_outputs.push(chg_out);
            new_outputs.push(chg_spec);
        }

        let mut tx_inputs: Vec<TxInput> = Vec::with_capacity(req.custom_inputs.len() + funding_utxos.len());
        for ci in &req.custom_inputs {
            let unlock = match &ci.auth {
                CustomInputAuth::PreSigned(script) => script.clone(),
                CustomInputAuth::ChecksigAllForkid(_)
                | CustomInputAuth::CountersignedIpt { .. }
                | CustomInputAuth::IptReleaseSecret { .. }
                | CustomInputAuth::IptReleaseKeys { .. }
                | CustomInputAuth::IptBeaconIssuer(_)
                | CustomInputAuth::IptBeaconMultisig(_)
                | CustomInputAuth::IptBeaconReleaseSecret(_)
                | CustomInputAuth::IptBeaconReleaseKeys(_)
                | CustomInputAuth::PreSignedHolderIptIssuer { .. }
                | CustomInputAuth::PreSignedHolderIptReleaseSecret { .. }
                | CustomInputAuth::PreSignedHolderIptReleaseKeys { .. } => Vec::new(),
            };
            tx_inputs.push(TxInput {
                prev_txid: ci.txid.trim().to_ascii_lowercase(),
                prev_vout: ci.vout,
                unlocking_script: unlock,
                sequence: 0xffff_ffff,
            });
        }
        for u in &funding_utxos {
            tx_inputs.push(TxInput {
                prev_txid: u.txid.clone(),
                prev_vout: u.vout,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            });
        }
        let mut tx = Transaction {
            version: 1,
            inputs: tx_inputs,
            outputs: tx_outputs,
            lock_time: 0,
        };

        // Sign custom inputs (open BNT checksig, BRC-253 countersigned IPT, IPT release, or IPT beacon).
        for (vin, ci) in req.custom_inputs.iter().enumerate() {
            match &ci.auth {
                CustomInputAuth::PreSigned(_) => {} // already populated
                CustomInputAuth::ChecksigAllForkid(privkey) => {
                    let tid = ci.txid.trim().to_ascii_lowercase();
                    let parent = beef.find_tx(&tid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Custom input parent tx {tid} missing from BEEF"))
                    })?;
                    let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Custom input output {tid}:{} out of range", ci.vout))
                    })?;
                    let digest = handcash_bitcoin::signer::bip143_sighash(
                        &tx,
                        vin,
                        &prev_out.locking_script,
                        prev_out.satoshis,
                        SIGHASH_ALL_FORKID,
                    )
                    .map_err(|e| EngineError::InvalidParam(format!("Custom input sighash failed: {e}")))?;
                    let mut sig = handcash_primitives::keys::sign_ecdsa_der(privkey, &digest)
                        .map_err(|e| EngineError::InvalidParam(format!("Custom input sign failed: {e}")))?;
                    sig.push(SIGHASH_ALL_FORKID as u8);
                    let mut unlock = Vec::with_capacity(sig.len() + 2);
                    handcash_bitcoin::signer::push_script_data(&mut unlock, &sig);
                    tx.inputs[vin].unlocking_script = unlock;
                }
                CustomInputAuth::CountersignedIpt { holder_key, issuer_keys, is_multisig } => {
                    let tid = ci.txid.trim().to_ascii_lowercase();
                    let parent = beef.find_tx(&tid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("IPT input parent tx {tid} missing from BEEF"))
                    })?;
                    let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("IPT input output {tid}:{} out of range", ci.vout))
                    })?;
                    let digest = handcash_bitcoin::signer::bip143_sighash(
                        &tx,
                        vin,
                        &prev_out.locking_script,
                        prev_out.satoshis,
                        SIGHASH_ALL_FORKID,
                    )
                    .map_err(|e| EngineError::InvalidParam(format!("IPT sighash failed: {e}")))?;
                    let mut unlock = Vec::new();
                    if *is_multisig {
                        unlock.push(0x00); // OP_0 dummy for OP_CHECKMULTISIG
                    }
                    for ik in issuer_keys {
                        let mut isig = handcash_primitives::keys::sign_ecdsa_der(ik, &digest)
                            .map_err(|e| EngineError::InvalidParam(format!("IPT issuer sign failed: {e}")))?;
                        isig.push(SIGHASH_ALL_FORKID as u8);
                        handcash_bitcoin::signer::push_script_data(&mut unlock, &isig);
                    }
                    unlock.push(0x51); // OP_1 selects issuer OP_IF branch
                    let mut hsig = handcash_primitives::keys::sign_ecdsa_der(holder_key, &digest)
                        .map_err(|e| EngineError::InvalidParam(format!("IPT holder sign failed: {e}")))?;
                    hsig.push(SIGHASH_ALL_FORKID as u8);
                    handcash_bitcoin::signer::push_script_data(&mut unlock, &hsig);
                    tx.inputs[vin].unlocking_script = unlock;
                }
                CustomInputAuth::IptReleaseSecret { holder_key, release_secret } => {
                    let tid = ci.txid.trim().to_ascii_lowercase();
                    let parent = beef.find_tx(&tid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("IPT input parent tx {tid} missing from BEEF"))
                    })?;
                    let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("IPT input output {tid}:{} out of range", ci.vout))
                    })?;
                    let digest = handcash_bitcoin::signer::bip143_sighash(
                        &tx,
                        vin,
                        &prev_out.locking_script,
                        prev_out.satoshis,
                        SIGHASH_ALL_FORKID,
                    )
                    .map_err(|e| EngineError::InvalidParam(format!("IPT release sighash failed: {e}")))?;
                    let mut unlock = Vec::new();
                    handcash_bitcoin::signer::push_script_data(&mut unlock, release_secret);
                    unlock.push(0x00); // OP_0 selects release OP_ELSE branch
                    let mut hsig = handcash_primitives::keys::sign_ecdsa_der(holder_key, &digest)
                        .map_err(|e| EngineError::InvalidParam(format!("IPT holder sign failed: {e}")))?;
                    hsig.push(SIGHASH_ALL_FORKID as u8);
                    handcash_bitcoin::signer::push_script_data(&mut unlock, &hsig);
                    tx.inputs[vin].unlocking_script = unlock;
                }
                CustomInputAuth::IptReleaseKeys { holder_key, release_keys } => {
                    let tid = ci.txid.trim().to_ascii_lowercase();
                    let parent = beef.find_tx(&tid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("IPT input parent tx {tid} missing from BEEF"))
                    })?;
                    let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("IPT input output {tid}:{} out of range", ci.vout))
                    })?;
                    let digest = handcash_bitcoin::signer::bip143_sighash(
                        &tx,
                        vin,
                        &prev_out.locking_script,
                        prev_out.satoshis,
                        SIGHASH_ALL_FORKID,
                    )
                    .map_err(|e| EngineError::InvalidParam(format!("IPT release keys sighash failed: {e}")))?;
                    let mut unlock = Vec::new();
                    unlock.push(0x00); // OP_0 dummy for OP_CHECKMULTISIG
                    for rk in release_keys {
                        let mut rsig = handcash_primitives::keys::sign_ecdsa_der(rk, &digest)
                            .map_err(|e| EngineError::InvalidParam(format!("IPT release key sign failed: {e}")))?;
                        rsig.push(SIGHASH_ALL_FORKID as u8);
                        handcash_bitcoin::signer::push_script_data(&mut unlock, &rsig);
                    }
                    unlock.push(0x00); // OP_0 selects release OP_ELSE branch
                    let mut hsig = handcash_primitives::keys::sign_ecdsa_der(holder_key, &digest)
                        .map_err(|e| EngineError::InvalidParam(format!("IPT holder sign failed: {e}")))?;
                    hsig.push(SIGHASH_ALL_FORKID as u8);
                    handcash_bitcoin::signer::push_script_data(&mut unlock, &hsig);
                    tx.inputs[vin].unlocking_script = unlock;
                }
                CustomInputAuth::PreSignedHolderIptIssuer { .. }
                | CustomInputAuth::PreSignedHolderIptReleaseSecret { .. }
                | CustomInputAuth::PreSignedHolderIptReleaseKeys { .. } => {
                    let tid = ci.txid.trim().to_ascii_lowercase();
                    let parent = beef.find_tx(&tid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("IPT input parent tx {tid} missing from BEEF"))
                    })?;
                    let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("IPT input output {tid}:{} out of range", ci.vout))
                    })?;
                    tx.inputs[vin].unlocking_script = build_presigned_holder_ipt_unlock(
                        &tx,
                        vin,
                        &prev_out.locking_script,
                        prev_out.satoshis,
                        &ci.auth,
                    )?;
                }
                CustomInputAuth::IptBeaconIssuer(issuer_key) => {
                    let tid = ci.txid.trim().to_ascii_lowercase();
                    let parent = beef.find_tx(&tid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Beacon input parent tx {tid} missing from BEEF"))
                    })?;
                    let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Beacon input output {tid}:{} out of range", ci.vout))
                    })?;
                    let digest = handcash_bitcoin::signer::bip143_sighash(
                        &tx,
                        vin,
                        &prev_out.locking_script,
                        prev_out.satoshis,
                        SIGHASH_ALL_FORKID,
                    )
                    .map_err(|e| EngineError::InvalidParam(format!("Beacon sighash failed: {e}")))?;
                    let mut isig = handcash_primitives::keys::sign_ecdsa_der(issuer_key, &digest)
                        .map_err(|e| EngineError::InvalidParam(format!("Beacon issuer sign failed: {e}")))?;
                    isig.push(SIGHASH_ALL_FORKID as u8);
                    let mut unlock = Vec::with_capacity(isig.len() + 3);
                    handcash_bitcoin::signer::push_script_data(&mut unlock, &isig);
                    unlock.push(0x51); // OP_1
                    tx.inputs[vin].unlocking_script = unlock;
                }
                CustomInputAuth::IptBeaconMultisig(issuer_keys) => {
                    let tid = ci.txid.trim().to_ascii_lowercase();
                    let parent = beef.find_tx(&tid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Beacon input parent tx {tid} missing from BEEF"))
                    })?;
                    let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Beacon input output {tid}:{} out of range", ci.vout))
                    })?;
                    let digest = handcash_bitcoin::signer::bip143_sighash(
                        &tx,
                        vin,
                        &prev_out.locking_script,
                        prev_out.satoshis,
                        SIGHASH_ALL_FORKID,
                    )
                    .map_err(|e| EngineError::InvalidParam(format!("Beacon multisig sighash failed: {e}")))?;
                    let mut unlock = Vec::new();
                    unlock.push(0x00); // OP_0 dummy for OP_CHECKMULTISIG
                    for ik in issuer_keys {
                        let mut isig = handcash_primitives::keys::sign_ecdsa_der(ik, &digest)
                            .map_err(|e| EngineError::InvalidParam(format!("Beacon issuer sign failed: {e}")))?;
                        isig.push(SIGHASH_ALL_FORKID as u8);
                        handcash_bitcoin::signer::push_script_data(&mut unlock, &isig);
                    }
                    unlock.push(0x51); // OP_1
                    tx.inputs[vin].unlocking_script = unlock;
                }
                CustomInputAuth::IptBeaconReleaseSecret(secret) => {
                    let mut unlock = Vec::with_capacity(secret.len() + 4);
                    handcash_bitcoin::signer::push_script_data(&mut unlock, secret);
                    unlock.push(0x00); // OP_0 selects release OP_ELSE branch
                    tx.inputs[vin].unlocking_script = unlock;
                }
                CustomInputAuth::IptBeaconReleaseKeys(release_keys) => {
                    let tid = ci.txid.trim().to_ascii_lowercase();
                    let parent = beef.find_tx(&tid).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Beacon input parent tx {tid} missing from BEEF"))
                    })?;
                    let prev_out = parent.outputs.get(ci.vout as usize).ok_or_else(|| {
                        EngineError::InvalidParam(format!("Beacon input output {tid}:{} out of range", ci.vout))
                    })?;
                    let digest = handcash_bitcoin::signer::bip143_sighash(
                        &tx,
                        vin,
                        &prev_out.locking_script,
                        prev_out.satoshis,
                        SIGHASH_ALL_FORKID,
                    )
                    .map_err(|e| EngineError::InvalidParam(format!("Beacon release sighash failed: {e}")))?;
                    let mut unlock = Vec::new();
                    unlock.push(0x00); // OP_0 dummy for OP_CHECKMULTISIG
                    for rk in release_keys {
                        let mut rsig = handcash_primitives::keys::sign_ecdsa_der(rk, &digest)
                            .map_err(|e| EngineError::InvalidParam(format!("Beacon release key sign failed: {e}")))?;
                        rsig.push(SIGHASH_ALL_FORKID as u8);
                        handcash_bitcoin::signer::push_script_data(&mut unlock, &rsig);
                    }
                    unlock.push(0x00); // OP_0 selects release OP_ELSE branch
                    tx.inputs[vin].unlocking_script = unlock;
                }
            }
        }

        // Sign and verify wallet funding inputs.
        let funding_offset = req.custom_inputs.len();
        sign_and_verify_funding_inputs(
            &mut tx,
            &beef,
            deriver,
            bill_root_ref,
            &funding_utxos,
            |idx| funding_offset + idx,
            "funding input",
        )?;

        let raw_tx = tx.to_bytes().map_err(|e| EngineError::InvalidParam(format!("tx serialization failed: {e}")))?;
        let txid = beef.merge_raw_tx(&raw_tx).map_err(|e| EngineError::InvalidParam(format!("BEEF merge failed: {e}")))?;
        beef.link_matching_bumps();
        let atomic_beef = beef.to_atomic_bytes(&txid).map_err(|e| EngineError::InvalidParam(format!("AtomicBEEF build failed: {e}")))?;

        let net_satoshis = req.net_satoshis_override.unwrap_or_else(|| {
            -((fixed_out_sats.saturating_sub(custom_in_sats).saturating_add(fee_sats)) as i64)
        });
        // HC-S11-01 & HC-S11-06: Seal both funding inputs AND locally tracked custom inputs
        // atomically in SQLite before broadcast, and never enqueue outbox on noSend.
        let signed = verified
            .commit_signed_with_options(
                txid.clone(),
                req.description,
                req.tx_type,
                net_satoshis,
                fee_sats,
                None,
                req.app_origin,
                new_outputs,
                raw_tx,
                atomic_beef.clone(),
                ts,
                req.broadcast,
                custom_outpoints,
            )
            .map_err(map_spend_err)?;

        let (broadcast_verdict, delivery_state) = if req.broadcast {
            let verdict = broadcaster.post_beef(&atomic_beef).await;
            let (effective, delivery) =
                apply_immediate_broadcast_verdict(&store, &signed.txid, &verdict, now_ms());
            (Some(effective), delivery)
        } else {
            (None, SendDeliveryState::NotBroadcast)
        };

        self.projector.mark_dirty(
            &req.account_id,
            req.generation,
            DirtySlices { balance: true, items: true, activity: true, sync: false },
            store.balance_summary().ok(),
        );

        Ok(SendBsvResult {
            txid: signed.txid,
            fee_sats,
            change_sats,
            atomic_beef,
            broadcast_verdict,
            delivery_state,
        })
    }

    fn active_store_for(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<Arc<AccountStore>, EngineError> {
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
        Ok(Arc::clone(&active.store))
    }
}

fn load_and_validate_collectable_tips(
    store: &AccountStore,
    raw_outpoints: &[String],
) -> Result<Vec<UtxoRecord>, EngineError> {
    let normalized = crate::collectable_send_run::normalize_outpoints(raw_outpoints);
    if normalized.is_empty() {
        return Err(EngineError::InvalidParam(
            "Select at least one collectable first.".into(),
        ));
    }
    // Release any expired reservations before validating collectable states so a crashed
    // or timed-out prior burn/transfer does not leave items falsely reported as spent.
    let _ = store.release_expired_reservations(now_ms());
    let rows = store.get_utxos_by_outpoints(&normalized)?;
    let by_op: HashMap<String, UtxoRecord> = rows
        .into_iter()
        .map(|r| (r.outpoint.clone(), r))
        .collect();
    let mut tips = Vec::with_capacity(normalized.len());
    for op in &normalized {
        let Some(rec) = by_op.get(op) else {
            return Err(EngineError::InvalidParam(format!(
                "Collectable is no longer in this wallet: {op}"
            )));
        };
        if rec.state == UtxoState::Reserved {
            return Err(EngineError::InvalidParam(format!(
                "Collectable is currently reserved by an in-progress transaction. Wait a moment and try again: {op}"
            )));
        }
        if rec.state != UtxoState::Spendable {
            return Err(EngineError::InvalidParam(format!(
                "Collectable is no longer unspent: {op}"
            )));
        }
        if rec.basket != "1sat" || rec.satoshis != 1 {
            return Err(EngineError::InvalidParam(format!(
                "Collectable UTXO is not a 1-sat ordinal: {op}"
            )));
        }
        let has_custody = rec
            .derivation_json
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !has_custody {
            return Err(EngineError::InvalidParam(format!(
                "Collectable missing BRC-29 custody metadata: {op}"
            )));
        }
        tips.push(rec.clone());
    }
    Ok(tips)
}

/// Result of a user-initiated Child Pays For Parent (CPFP) fee-bump attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CpfpResult {
    Broadcasted {
        parent_txid: String,
        child_txid: String,
        child_fee_sats: u64,
        package_sat_per_kb: u64,
        delivery: SendDeliveryState,
    },
    Unavailable {
        parent_txid: String,
        reason: String,
    },
}

/// Compute the child transaction fee rate (sat/kB) required so that `(parent + child)`
/// meets `target_sat_per_kb` (floored at 150 sat/kB to stay safely above 100 sat/kB relay policy).
pub fn compute_cpfp_child_sat_per_kb(
    parent_bytes: u64,
    parent_fee_sats: u64,
    target_sat_per_kb: u64,
) -> u64 {
    let effective_target = target_sat_per_kb.max(150);
    let parent_target_fee = parent_bytes
        .max(1)
        .saturating_mul(effective_target)
        .div_ceil(1_000);
    let parent_shortfall = parent_target_fee.saturating_sub(parent_fee_sats);
    let extra_rate = parent_shortfall.saturating_mul(1_000).div_ceil(190);
    effective_target
        .saturating_add(extra_rate)
        .max(effective_target.saturating_add(50))
}

fn inspect_parent_size_and_fee(store: &AccountStore, parent_txid: &str) -> (u64, u64) {
    let Some((kind, bytes)) = store
        .get_tx_source_bytes_capped(parent_txid, MAX_SPEND_BEEF_BYTES)
        .ok()
        .flatten()
    else {
        return (500, 0);
    };
    let (parent_tx, beef_opt) = if kind == "beef" {
        match Beef::from_bytes(&bytes) {
            Ok(b) => {
                let tx = b.find_tx(parent_txid).cloned();
                (tx, Some(b))
            }
            Err(_) => (None, None),
        }
    } else {
        (Transaction::from_bytes(&bytes).ok(), None)
    };
    let Some(tx) = parent_tx else {
        return (500, 0);
    };
    let parent_bytes = tx.to_bytes().map(|b| b.len()).unwrap_or(500).max(1) as u64;
    let total_out: u64 = tx.outputs.iter().fold(0u64, |acc, o| acc.saturating_add(o.satoshis));
    let mut total_in: u64 = 0;
    let mut all_inputs_known = !tx.inputs.is_empty();
    for inp in &tx.inputs {
        let prev_id = inp.prev_txid.to_ascii_lowercase();
        let prev_out_sats = beef_opt
            .as_ref()
            .and_then(|b| b.find_tx(&prev_id))
            .and_then(|ptx| ptx.outputs.get(inp.prev_vout as usize))
            .map(|o| o.satoshis)
            .or_else(|| {
                let raw = store.get_tx_raw_bytes(&prev_id).ok().flatten()?;
                let ptx = Transaction::from_bytes(&raw).ok()?;
                ptx.outputs.get(inp.prev_vout as usize).map(|o| o.satoshis)
            });
        if let Some(s) = prev_out_sats {
            total_in = total_in.saturating_add(s);
        } else {
            all_inputs_known = false;
            break;
        }
    }
    let parent_fee = if all_inputs_known {
        total_in.saturating_sub(total_out)
    } else {
        0
    };
    (parent_bytes, parent_fee)
}

impl WalletEngine {
    /// Check whether the active account holds a spendable wallet output on `parent_txid`
    /// (or an unconfirmed descendant) that `WalletEngine::cpfp_tx` can anchor directly
    /// (`default`-basket BSV change or a `1sat` ordinal self-transfer).
    pub fn has_cpfp_candidate_for_tx(
        &self,
        account_id: &str,
        generation: u64,
        parent_txid: &str,
    ) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        if !store.list_cpfp_candidate_utxos_for_tx(parent_txid)?.is_empty() {
            return Ok(true);
        }
        let items = store.list_cpfp_item_or_token_candidates_for_tx(parent_txid)?;
        Ok(items.iter().any(|u| u.basket == "1sat"))
    }

    /// List `bntnft` / `bntft` UTXOs on `parent_txid` (or an unconfirmed descendant)
    /// that can anchor a lossless BNT self-transfer CPFP.
    pub fn list_cpfp_bnt_candidates_for_tx(
        &self,
        account_id: &str,
        generation: u64,
        parent_txid: &str,
    ) -> Result<Vec<UtxoRecord>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let items = store.list_cpfp_item_or_token_candidates_for_tx(parent_txid)?;
        Ok(items
            .into_iter()
            .filter(|u| u.basket == "bntnft" || u.basket == "bntft")
            .collect())
    }

    /// Thaw a quarantined UTXO for a user-initiated CPFP fee-bump.
    pub fn thaw_quarantined_utxo_for_cpfp(
        &self,
        account_id: &str,
        generation: u64,
        outpoint: &str,
    ) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store
            .thaw_quarantined_utxo_for_cpfp(outpoint, now_ms())
            .map_err(EngineError::Storage)
    }

    /// Estimate `(ancestor_bytes, ancestor_fee_sats, child_sat_per_kb)` for a CPFP child
    /// anchoring on `anchor_txid` to accelerate `parent_txid`.
    pub fn estimate_cpfp_package_and_rate(
        &self,
        account_id: &str,
        generation: u64,
        parent_txid: &str,
        anchor_txid: &str,
        target_sat_per_kb: u64,
    ) -> Result<(u64, u64, u64), EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let (mut pkg_bytes, mut pkg_fee) = inspect_parent_size_and_fee(&store, parent_txid);
        if !anchor_txid.eq_ignore_ascii_case(parent_txid) {
            let (a_bytes, a_fee) = inspect_parent_size_and_fee(&store, anchor_txid);
            pkg_bytes = pkg_bytes.saturating_add(a_bytes);
            pkg_fee = pkg_fee.saturating_add(a_fee);
        }
        let child_rate = compute_cpfp_child_sat_per_kb(pkg_bytes, pkg_fee, target_sat_per_kb);
        Ok((pkg_bytes, pkg_fee, child_rate))
    }

    /// Build, sign, commit, and broadcast a Child Pays For Parent (CPFP) self-spend
    /// that spends a wallet-owned output of `parent_txid` (or an unconfirmed descendant,
    /// including lossless `1sat` ordinal self-transfers) with a high enough fee to
    /// bring the `(parent + child)` package above `target_sat_per_kb` (default 150 sat/kB).
    pub async fn cpfp_tx(
        &self,
        account_id: &str,
        generation: u64,
        parent_txid: &str,
        target_sat_per_kb: u64,
        deriver: &KeyDeriver,
    ) -> Result<CpfpResult, EngineError> {
        let needle = parent_txid.trim().to_ascii_lowercase();
        if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(CpfpResult::Unavailable {
                parent_txid: needle,
                reason: "Invalid transaction ID.".into(),
            });
        }
        let store = self.fenced_store(account_id, generation)?;
        let status_map = store
            .list_tx_statuses_and_reasons(std::slice::from_ref(&needle))
            .map_err(EngineError::Storage)?;
        if let Some((status, reason_opt)) = status_map.get(&needle) {
            let st = status.trim().to_ascii_lowercase();
            if st == "mined" {
                return Ok(CpfpResult::Unavailable {
                    parent_txid: needle,
                    reason: "This transaction is already confirmed on-chain.".into(),
                });
            }
            let reason_str = reason_opt.as_deref().unwrap_or("");
            if matches!(st.as_str(), "invalidated" | "abandoned")
                || handcash_net::is_explicit_double_spend_reason(reason_str)
                || handcash_net::is_definite_permanent_consensus_rejection(reason_str)
            {
                return Ok(CpfpResult::Unavailable {
                    parent_txid: needle,
                    reason: "This transaction was permanently rejected or double-spent and cannot be accelerated with CPFP.".into(),
                });
            }
        }

        let default_candidate = store
            .list_cpfp_candidate_utxos_for_tx(&needle)
            .map_err(EngineError::Storage)?
            .into_iter()
            .next();
        let one_sat_candidate = if default_candidate.is_none() {
            store
                .list_cpfp_item_or_token_candidates_for_tx(&needle)
                .map_err(EngineError::Storage)?
                .into_iter()
                .find(|u| u.basket == "1sat")
        } else {
            None
        };

        let (mut anchor_utxo, is_one_sat_item) = match (default_candidate, one_sat_candidate) {
            (Some(u), _) => (u, false),
            (None, Some(u)) => (u, true),
            (None, None) => {
                return Ok(CpfpResult::Unavailable {
                    parent_txid: needle,
                    reason: "No spendable wallet output was found on this transaction to anchor a CPFP child.".into(),
                });
            }
        };
        if anchor_utxo.state == UtxoState::Quarantined {
            let thawed = store
                .thaw_quarantined_utxo_for_cpfp(&anchor_utxo.outpoint, now_ms())
                .map_err(EngineError::Storage)?;
            if !thawed {
                return Ok(CpfpResult::Unavailable {
                    parent_txid: needle,
                    reason: "The output on this transaction is quarantined and cannot be spent for CPFP.".into(),
                });
            }
            anchor_utxo.state = UtxoState::UnconfirmedChange;
        }

        let (mut parent_bytes, mut parent_fee_sats) = inspect_parent_size_and_fee(&store, &needle);
        if !anchor_utxo.txid.eq_ignore_ascii_case(&needle) {
            let (a_bytes, a_fee) = inspect_parent_size_and_fee(&store, &anchor_utxo.txid);
            parent_bytes = parent_bytes.saturating_add(a_bytes);
            parent_fee_sats = parent_fee_sats.saturating_add(a_fee);
        }
        let child_sat_per_kb =
            compute_cpfp_child_sat_per_kb(parent_bytes, parent_fee_sats, target_sat_per_kb);
        let cp_intent = format!("cpfp-{}-{}", &needle[..12], now_ms());

        let (self_tx_out, self_spec, mark_items_dirty) = if is_one_sat_item {
            let meta_val = anchor_utxo
                .derivation_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
            let origin = meta_val
                .as_ref()
                .and_then(|v| v.get("origin").and_then(|s| s.as_str()))
                .unwrap_or(&anchor_utxo.outpoint);
            let name = meta_val
                .as_ref()
                .and_then(|v| v.get("name").and_then(|s| s.as_str()))
                .unwrap_or("Item");
            let (item_out, item_spec) =
                build_brc29_item_output(deriver, &cp_intent, 0, origin, name)?;
            (item_out, item_spec, true)
        } else {
            let dummy_out = [TxOutput {
                satoshis: 0,
                locking_script: vec![0u8; P2PKH_SCRIPT_LEN],
            }];
            let est_1in_fee = estimate_p2pkh_fee(1, &dummy_out, child_sat_per_kb);
            let dust_floor = DEFAULT_BSV_DUST_THRESHOLD_SATS.max(1);
            let self_out_sats = if anchor_utxo.satoshis >= est_1in_fee.saturating_add(dust_floor) {
                anchor_utxo.satoshis - est_1in_fee
            } else {
                dust_floor.max(100)
            };
            let (chg_out, chg_spec) =
                build_brc29_change_output(deriver, &cp_intent, 0, self_out_sats)?;
            (chg_out, chg_spec, false)
        };

        let req = SendBsvRequest {
            account_id: account_id.to_string(),
            generation,
            outputs: vec![SendOutputSpec {
                locking_script: self_tx_out.locking_script,
                satoshis: self_tx_out.satoshis,
            }],
            description: format!("CPFP fee bump for {}…", &needle[..12]),
            counterparty: None,
            app_origin: Some("wallet".into()),
            sat_per_kb: child_sat_per_kb,
            broadcast: true,
            extra_inputs: vec![anchor_utxo],
            extra_new_outputs: vec![self_spec],
            tx_type: Some("cpfp".into()),
            mark_items_dirty,
        };

        let sent = self.send_bsv(req, deriver).await?;
        let child_bytes = store
            .get_tx_raw_bytes(&sent.txid)
            .ok()
            .flatten()
            .map(|b| b.len() as u64)
            .unwrap_or(192);
        let package_bytes = parent_bytes.saturating_add(child_bytes).max(1);
        let package_fee = parent_fee_sats.saturating_add(sent.fee_sats);
        let package_sat_per_kb = package_fee.saturating_mul(1_000) / package_bytes;

        Ok(CpfpResult::Broadcasted {
            parent_txid: needle,
            child_txid: sent.txid,
            child_fee_sats: sent.fee_sats,
            package_sat_per_kb,
            delivery: sent.delivery_state,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_bitcoin::beef::ATOMIC_BEEF_PREFIX;
    use handcash_bitcoin::signer::address_to_locking_script;
    use handcash_storage::UtxoState;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-engine-send-{tag}-{nanos}"))
    }

    fn make_utxo(txid: &str, vout: u32, satoshis: u64, derivation_json: Option<String>) -> UtxoRecord {
        UtxoRecord {
            outpoint: format!("{txid}.{vout}"),
            txid: txid.to_string(),
            vout,
            satoshis,
            basket: "default".into(),
            state: UtxoState::Spendable,
            is_change: true,
            derivation_json,
            script_blob_hash: None,
            spent_by_txid: None,
        }
    }

    #[test]
    fn coin_selection_fee_and_change_cover_single_multi_dust_and_insufficient() {
        let dest_script = p2pkh_locking_script_from_pubkey(&[2u8; 33]);
        let out = vec![SendOutputSpec {
            locking_script: dest_script.clone(),
            satoshis: 10_000,
        }];
        // Single UTXO with change
        let u1 = make_utxo(&"11".repeat(32), 0, 50_000, None);
        let sel = select_coins_for_outputs(std::slice::from_ref(&u1), &out, 100).unwrap();
        assert_eq!(sel.selected.len(), 1);
        assert_eq!(sel.fee_sats, 23); // (10 + 148 + 34 + 34) = 226 bytes @ 100 sat/kB -> ceil(22.6) = 23
        assert_eq!(sel.change_sats, Some(50_000 - 10_000 - 23));

        // Multi-UTXO selection
        let u2 = make_utxo(&"22".repeat(32), 0, 6_000, None);
        let u3 = make_utxo(&"33".repeat(32), 0, 6_000, None);
        let sel2 = select_coins_for_outputs(&[u2, u3], &out, 100).unwrap();
        assert_eq!(sel2.selected.len(), 2);
        assert!(sel2.change_sats.unwrap() > 1_900);

        // Exact/dust remainder absorbed into fee (no change output)
        let u_exact = make_utxo(&"44".repeat(32), 0, 10_020, None);
        let sel3 = select_coins_for_outputs(&[u_exact], &out, 100).unwrap();
        assert_eq!(sel3.change_sats, None);
        assert_eq!(sel3.fee_sats, 20);

        // Insufficient funds fails cleanly
        let u_small = make_utxo(&"55".repeat(32), 0, 5_000, None);
        assert!(select_coins_for_outputs(&[u_small], &out, 100).is_err());
    }

    #[test]
    fn coin_selection_quarantines_one_sat_and_non_default_basket_utxos() {
        let dest_script = p2pkh_locking_script_from_pubkey(&[2u8; 33]);
        let out = vec![SendOutputSpec {
            locking_script: dest_script.clone(),
            satoshis: 1_000,
        }];

        // 1-sat UTXO in default basket (accidental ordinal) and multi-sat UTXO in 1sat/bntft baskets.
        let mut one_sat_default = make_utxo(&"a1".repeat(32), 0, 1, None);
        one_sat_default.basket = "default".into();
        let mut ordinal_1sat = make_utxo(&"a2".repeat(32), 0, 1, None);
        ordinal_1sat.basket = "1sat".into();
        let mut token_bnt = make_utxo(&"a3".repeat(32), 0, 50_000, None);
        token_bnt.basket = "bntft".into();
        let valid_funding = make_utxo(&"a4".repeat(32), 0, 5_000, None);

        // Without valid funding, coin selection must refuse rather than touch 1-sat or token baskets.
        let quarantined_only = vec![one_sat_default.clone(), ordinal_1sat.clone(), token_bnt.clone()];
        assert!(select_coins_for_outputs(&quarantined_only, &out, 100).is_err());

        // With valid funding present, only the valid default-basket >1-sat UTXO is chosen.
        let mixed = vec![one_sat_default.clone(), ordinal_1sat.clone(), token_bnt.clone(), valid_funding.clone()];
        let sel = select_coins_for_outputs(&mixed, &out, 100).unwrap();
        assert_eq!(sel.selected.len(), 1);
        assert_eq!(sel.selected[0].outpoint, valid_funding.outpoint);

        // BRC-265 selector must enforce the same quarantine.
        let mixed_with_scripts: Vec<_> = mixed.iter().cloned().map(|u| (u, None)).collect();
        let sel_265 = select_coins_brc265(&[], &mixed_with_scripts, &HashMap::new(), None, &out, 100).unwrap();
        assert_eq!(sel_265.selected.len(), 1);
        assert_eq!(sel_265.selected[0].outpoint, valid_funding.outpoint);

        // Explicit extra_inputs (intentional 1-sat item transfer) remain allowed.
        let sel_with_item = select_coins_with_extra_inputs(&[ordinal_1sat.clone()], &mixed, &out, 100).unwrap();
        assert_eq!(sel_with_item.selected.len(), 2);
        assert_eq!(sel_with_item.selected[0].outpoint, ordinal_1sat.outpoint);
        assert_eq!(sel_with_item.selected[1].outpoint, valid_funding.outpoint);
    }

    #[test]
    fn brc42_and_brc29_derivation_vectors_sign_and_verify() {
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root);
        let deriv = serde_json::json!({
            "type": "brc29",
            "derivationPrefix": "cHJlZml4",
            "derivationSuffix": "c3VmZml4",
        })
        .to_string();
        let utxo = make_utxo(&"aa".repeat(32), 0, 25_000, Some(deriv));
        let sk = derive_utxo_signing_key_with_bill_root(&deriver, None, &utxo).unwrap();
        let pk_expected = deriver
            .derive_public_key(BRC29_PROTOCOL, "cHJlZml4 c3VmZml4", Counterparty::SelfParty, true)
            .unwrap();
        assert_eq!(sk.public_key_compressed().unwrap(), pk_expected);
        let prev_script = p2pkh_locking_script_from_pubkey(&pk_expected);
        let dest_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let mut tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: utxo.txid.clone(),
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 20_000,
                locking_script: dest_script,
            }],
            lock_time: 0,
        };
        sign_p2pkh_input(&mut tx, 0, &sk, &prev_script, 25_000, SIGHASH_ALL_FORKID).unwrap();
        assert!(verify_p2pkh_input(&tx, 0, &prev_script, 25_000).unwrap());
    }

    #[test]
    fn engine_send_bsv_end_to_end_pipeline_commits_atomic_beef_and_change() {
        let dir = temp_dir("e2e");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root);
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());

        let act = engine.activate_account(&account_id).unwrap();

        // Seed a BRC-29 funding parent tx + UTXO into the active store.
        let deriv = serde_json::json!({
            "type": "brc29",
            "derivationPrefix": "ZnVuZA==",
            "derivationSuffix": "b3V0MA==",
        })
        .to_string();
        let fund_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "ZnVuZA== b3V0MA==", Counterparty::SelfParty, true)
            .unwrap();
        let fund_script = p2pkh_locking_script_from_pubkey(&fund_pk);
        let parent_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 100_000,
                locking_script: fund_script.clone(),
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();
        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            rt.store
                .upsert_tx_blob(&parent_txid, "raw_tx", &parent_raw, 1_000)
                .unwrap();
            rt.store
                .upsert_utxo(&make_utxo(&parent_txid, 0, 100_000, Some(deriv)), 1_000)
                .unwrap();
            rt.holding.lock().unwrap().mark_checked(1_000);
        }

        let dest_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let res = engine
            .runtime_handle()
            .block_on(engine.send_bsv(
                SendBsvRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outputs: vec![SendOutputSpec {
                        locking_script: dest_script,
                        satoshis: 40_000,
                    }],
                    description: "Testnet BSV send".into(),
                    counterparty: Some("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".into()),
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: None,
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .unwrap();

        assert_eq!(res.txid.len(), 64);
        assert_eq!(res.fee_sats, 23);
        assert_eq!(res.change_sats, Some(100_000 - 40_000 - 23));
        assert!(res.atomic_beef.starts_with(&ATOMIC_BEEF_PREFIX));

        // Parse AtomicBEEF back, verify Arcade EF extraction succeeds, and verify signed input.
        let parsed_beef = Beef::from_bytes(&res.atomic_beef).unwrap();
        assert_eq!(parsed_beef.atomic_txid.as_deref(), Some(res.txid.as_str()));
        let ef = parsed_beef.ef_bytes_for(&res.txid).unwrap();
        assert!(!ef.is_empty());
        let signed_tx = parsed_beef.find_tx(&res.txid).unwrap();
        assert!(verify_p2pkh_input(signed_tx, 0, &fund_script, 100_000).unwrap());

        // Balance reflects spent funding UTXO + new change UTXO.
        let bal = engine
            .runtime_handle()
            .block_on(engine.read_balance(&account_id, act.generation))
            .unwrap();
        assert_eq!(bal.displayed_sats, 100_000 - 40_000 - 23);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn seed_funding_and_1sat_items(
        engine: &WalletEngine,
        deriver: &KeyDeriver,
        item_count: usize,
        with_custody: bool,
    ) -> (Vec<String>, Vec<Vec<u8>>, Vec<u8>) {
        let fund_deriv = serde_json::json!({
            "type": "brc29",
            "derivationPrefix": "ZnVuZA==",
            "derivationSuffix": "b3V0MA==",
        })
        .to_string();
        let fund_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "ZnVuZA== b3V0MA==", Counterparty::SelfParty, true)
            .unwrap();
        let fund_script = p2pkh_locking_script_from_pubkey(&fund_pk);
        let fund_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 50_000,
                locking_script: fund_script.clone(),
            }],
            lock_time: 0,
        };
        let fund_raw = fund_tx.to_bytes().unwrap();
        let fund_txid = fund_tx.txid_hex().unwrap();

        let mut item_outpoints = Vec::new();
        let mut item_scripts = Vec::new();
        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            rt.store
                .upsert_tx_blob(&fund_txid, "raw_tx", &fund_raw, 1_000)
                .unwrap();
            rt.store
                .upsert_utxo(&make_utxo(&fund_txid, 0, 50_000, Some(fund_deriv)), 1_000)
                .unwrap();
            for i in 0..item_count {
                let prefix = BASE64.encode(format!("item-p-{i}"));
                let suffix = BASE64.encode(format!("item-s-{i}"));
                let key_id = format!("{prefix} {suffix}");
                let item_pk = deriver
                    .derive_public_key(BRC29_PROTOCOL, &key_id, Counterparty::SelfParty, true)
                    .unwrap();
                let item_script = p2pkh_locking_script_from_pubkey(&item_pk);
                let item_tx = Transaction {
                    version: 1,
                    inputs: vec![TxInput {
                        prev_txid: format!("{:02x}", i + 1).repeat(32),
                        prev_vout: 0,
                        unlocking_script: vec![0x01, 0x02],
                        sequence: 0xffff_ffff,
                    }],
                    outputs: vec![TxOutput {
                        satoshis: 1,
                        locking_script: item_script.clone(),
                    }],
                    lock_time: 0,
                };
                let item_raw = item_tx.to_bytes().unwrap();
                let item_txid = item_tx.txid_hex().unwrap();
                let deriv_json = with_custody.then(|| {
                    serde_json::json!({
                        "type": "brc29",
                        "derivationPrefix": prefix,
                        "derivationSuffix": suffix,
                    })
                    .to_string()
                });
                let outpoint = format!("{item_txid}.0");
                rt.store
                    .upsert_tx_blob(&item_txid, "raw_tx", &item_raw, 1_000)
                    .unwrap();
                rt.store
                    .upsert_utxo(
                        &UtxoRecord {
                            outpoint: outpoint.clone(),
                            txid: item_txid,
                            vout: 0,
                            satoshis: 1,
                            basket: "1sat".into(),
                            state: UtxoState::Spendable,
                            is_change: false,
                            derivation_json: deriv_json,
                            script_blob_hash: None,
                            spent_by_txid: None,
                        },
                        1_000,
                    )
                    .unwrap();
                item_outpoints.push(outpoint);
                item_scripts.push(item_script);
            }
            rt.holding.lock().unwrap().mark_checked(1_000);
        }
        (item_outpoints, item_scripts, fund_script)
    }

    #[test]
    fn transfer_collectables_transfers_1sat_items_and_refuses_missing_custody() {
        let dir = temp_dir("xfer");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root);
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();

        let (ops, item_scripts, fund_script) = seed_funding_and_1sat_items(&engine, &deriver, 2, true);
        let dest_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        // Pass underscore-formatted outpoint for the second item to verify normalization.
        let input_ops = vec![ops[0].clone(), ops[1].replace('.', "_")];
        let res = engine
            .runtime_handle()
            .block_on(engine.transfer_collectables(
                TransferCollectablesRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outpoints: input_ops,
                    recipient_locking_script: dest_script.clone(),
                    description: "Transfer 2 items".into(),
                    counterparty: Some("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".into()),
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                },
                &deriver,
            ))
            .unwrap();

        let parsed = Beef::from_bytes(&res.atomic_beef).unwrap();
        assert!(parsed.ef_bytes_for(&res.txid).is_ok());
        let tx = parsed.find_tx(&res.txid).unwrap();
        assert_eq!(tx.inputs.len(), 3); // 2 items + 1 funding
        assert_eq!(tx.outputs.len(), 3); // 2x 1-sat recipient + 1 change
        assert_eq!(tx.outputs[0].satoshis, 1);
        assert_eq!(tx.outputs[0].locking_script, dest_script);
        assert_eq!(tx.outputs[1].satoshis, 1);
        assert_eq!(tx.outputs[1].locking_script, dest_script);
        assert!(verify_p2pkh_input(tx, 0, &item_scripts[0], 1).unwrap());
        assert!(verify_p2pkh_input(tx, 1, &item_scripts[1], 1).unwrap());
        assert!(verify_p2pkh_input(tx, 2, &fund_script, 50_000).unwrap());

        // Refuses missing BRC-29 custody metadata (never guesses root key).
        let dir2 = temp_dir("xfer-nocustody");
        let engine2 = WalletEngine::open(&dir2, true).unwrap();
        let act2 = engine2.activate_account(&account_id).unwrap();
        let (ops2, _, _) = seed_funding_and_1sat_items(&engine2, &deriver, 1, false);
        let err = engine2
            .runtime_handle()
            .block_on(engine2.transfer_collectables(
                TransferCollectablesRequest {
                    account_id: account_id.clone(),
                    generation: act2.generation,
                    outpoints: ops2,
                    recipient_locking_script: dest_script,
                    description: "Transfer".into(),
                    counterparty: None,
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                },
                &deriver,
            ))
            .unwrap_err();
        assert!(err.to_string().contains("custody metadata"));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn burn_collectables_destroys_1sat_identity_and_recovers_sats() {
        let dir = temp_dir("burn");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root);
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();

        let (ops, item_scripts, fund_script) = seed_funding_and_1sat_items(&engine, &deriver, 1, true);
        let res = engine
            .runtime_handle()
            .block_on(engine.burn_collectables(
                BurnCollectablesRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outpoints: ops.clone(),
                    description: "Burn 1 item".into(),
                    sat_per_kb: 100,
                    broadcast: false,
                },
                &deriver,
            ))
            .unwrap();

        let parsed = Beef::from_bytes(&res.atomic_beef).unwrap();
        assert!(parsed.ef_bytes_for(&res.txid).is_ok());
        let tx = parsed.find_tx(&res.txid).unwrap();
        assert_eq!(tx.inputs.len(), 2); // 1 item + 1 funding
        assert_eq!(tx.outputs[0].satoshis, 2); // max(2, 1) recovery output terminates 1-sat identity
        assert!(verify_p2pkh_input(tx, 0, &item_scripts[0], 1).unwrap());
        assert!(verify_p2pkh_input(tx, 1, &fund_script, 50_000).unwrap());

        // Spendable balance = 50_000 (funding) + 1 (burned item) - fee.
        let bal = engine
            .runtime_handle()
            .block_on(engine.read_balance(&account_id, act.generation))
            .unwrap();
        assert_eq!(bal.displayed_sats, 50_000 + 1 - res.fee_sats);

        // Re-burning the same outpoint fails as no longer unspent.
        let err = engine
            .runtime_handle()
            .block_on(engine.burn_collectables(
                BurnCollectablesRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outpoints: ops,
                    description: "Burn again".into(),
                    sat_per_kb: 100,
                    broadcast: false,
                },
                &deriver,
            ))
            .unwrap_err();
        assert!(err.to_string().contains("no longer unspent"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_collectable_tips_releases_expired_and_reports_active_reservation() {
        let dir = temp_dir("burn-reserved");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"45".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root);
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();
        let (ops, _, _) = seed_funding_and_1sat_items(&engine, &deriver, 1, true);
        let store = engine.active_store_for(&account_id, act.generation).unwrap();

        // Active (unexpired) reservation reports a clear in-progress message, not 'no longer unspent'.
        let now = now_ms();
        store.reserve_utxos("active-burn", &ops, now, 60_000).unwrap();
        let err = load_and_validate_collectable_tips(&store, &ops).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("currently reserved"), "unexpected error: {msg}");
        assert!(!msg.contains("no longer unspent"));
        store.release_reservation("active-burn", now).unwrap();

        // Expired reservation is automatically released and validation succeeds.
        store.reserve_utxos("expired-burn", &ops, now - 120_000, 1_000).unwrap();
        let tips = load_and_validate_collectable_tips(&store, &ops).unwrap();
        assert_eq!(tips.len(), 1);
        assert_eq!(tips[0].outpoint, ops[0]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn send_bsv_prefers_hydrated_utxo_and_skips_unhydratable_funding_utxo() {
        let dir = temp_dir("skip-unhydratable");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root);
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();

        // Seed a valid hydrated 20_000 sat funding UTXO AND a larger 55_319 sat unhydrated UTXO.
        let deriv = serde_json::json!({
            "type": "brc29",
            "derivationPrefix": "ZnVuZA==",
            "derivationSuffix": "b3V0MA==",
        })
        .to_string();
        let fund_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "ZnVuZA== b3V0MA==", Counterparty::SelfParty, true)
            .unwrap();
        let fund_script = p2pkh_locking_script_from_pubkey(&fund_pk);
        let parent_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 20_000,
                locking_script: fund_script,
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();
        let ghost_txid = "90".repeat(32);
        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            rt.store
                .upsert_tx_blob(&parent_txid, "raw_tx", &parent_raw, 1_000)
                .unwrap();
            rt.store
                .upsert_utxo(&make_utxo(&parent_txid, 0, 20_000, Some(deriv.clone())), 1_000)
                .unwrap();
            rt.store
                .upsert_utxo(&make_utxo(&ghost_txid, 2, 55_319, Some(deriv)), 1_000)
                .unwrap();
            rt.holding.lock().unwrap().mark_checked(1_000);
        }

        let dest_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let res = engine
            .runtime_handle()
            .block_on(engine.send_bsv(
                SendBsvRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outputs: vec![SendOutputSpec {
                        locking_script: dest_script,
                        satoshis: 1_000,
                    }],
                    description: "Bounce BRC-29".into(),
                    counterparty: None,
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: Some("action".into()),
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .unwrap();
        assert_eq!(res.txid.len(), 64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn send_bsv_chains_change_utxo_and_skips_unkeyed_mismatched_funding_utxo() {
        let dir = temp_dir("chain-change-skip-unkeyed");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"66".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root.clone());
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();

        // UTXO 1: valid root-key funding UTXO (10_000 sats, derivation_json = None).
        let root_pk = root.public_key_compressed().unwrap();
        let root_script = p2pkh_locking_script_from_pubkey(&root_pk);
        let root_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "01".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 10_000,
                locking_script: root_script.clone(),
            }],
            lock_time: 0,
        };
        let root_raw = root_tx.to_bytes().unwrap();
        let root_txid = root_tx.txid_hex().unwrap();

        // UTXO 2: larger (50_000 sats) BRC-29 derived UTXO whose derivation_json was dropped (None).
        let derived_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "cHJl c3Vm", Counterparty::SelfParty, true)
            .unwrap();
        let derived_script = p2pkh_locking_script_from_pubkey(&derived_pk);
        let unkeyed_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "02".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x02],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 50_000,
                locking_script: derived_script,
            }],
            lock_time: 0,
        };
        let unkeyed_raw = unkeyed_tx.to_bytes().unwrap();
        let unkeyed_txid = unkeyed_tx.txid_hex().unwrap();

        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            rt.store.upsert_tx_blob(&root_txid, "raw_tx", &root_raw, 1_000).unwrap();
            rt.store.upsert_tx_blob(&unkeyed_txid, "raw_tx", &unkeyed_raw, 1_000).unwrap();
            rt.store.upsert_utxo(&make_utxo(&root_txid, 0, 10_000, None), 1_000).unwrap();
            rt.store.upsert_utxo(&make_utxo(&unkeyed_txid, 0, 50_000, None), 1_000).unwrap();
            rt.holding.lock().unwrap().mark_checked(1_000);
        }

        let dest_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();

        // Action #1 (e.g. BNT issue): skips unkeyed UTXO 2, spends root UTXO 1, creates BRC-29 change.
        let res1 = engine
            .runtime_handle()
            .block_on(engine.send_bsv(
                SendBsvRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outputs: vec![SendOutputSpec {
                        locking_script: dest_script.clone(),
                        satoshis: 1,
                    }],
                    description: "Issue BNT".into(),
                    counterparty: None,
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: Some("action".into()),
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .unwrap();
        assert!(res1.change_sats.unwrap_or(0) > 9_000);
        let beef1 = Beef::from_bytes(&res1.atomic_beef).unwrap();
        let tx1 = beef1.find_tx(&res1.txid).unwrap();
        assert_eq!(tx1.inputs[0].prev_txid, root_txid);
        assert!(verify_p2pkh_input(tx1, 0, &root_script, 10_000).unwrap());

        // Action #2 (e.g. IPT issue right after BNT): skips unkeyed UTXO 2, spends Action #1's
        // unconfirmed BRC-29 change UTXO, and passes full P2PKH + pubkey-hash verification.
        let res2 = engine
            .runtime_handle()
            .block_on(engine.send_bsv(
                SendBsvRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outputs: vec![SendOutputSpec {
                        locking_script: dest_script,
                        satoshis: 1,
                    }],
                    description: "Issue IPT".into(),
                    counterparty: None,
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: Some("action".into()),
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .unwrap();
        let beef2 = Beef::from_bytes(&res2.atomic_beef).unwrap();
        let tx2 = beef2.find_tx(&res2.txid).unwrap();
        assert_eq!(tx2.inputs[0].prev_txid, res1.txid);
        assert_eq!(tx2.inputs[0].prev_vout, 1);
        let change_out = &tx1.outputs[1];
        assert!(verify_p2pkh_input(tx2, 0, &change_out.locking_script, change_out.satoshis).unwrap());
        assert!(beef2.ef_bytes_for(&res2.txid).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purchase_market_listing_skips_unkeyed_pad_input_1_and_prepares_valid_pads() {
        let dir = temp_dir("market-buy-pad-skip");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_bytes([0x63u8; 32]).unwrap();
        let deriver = KeyDeriver::new(root);
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();

        let root_pk = deriver.root_key().public_key_compressed().unwrap();
        let root_script = p2pkh_locking_script_from_pubkey(&root_pk);

        // Valid 1-sat pad UTXO (root key) + valid 20_000-sat funding UTXO (root key).
        let valid_pad_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "01".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: root_script.clone(),
            }],
            lock_time: 0,
        };
        let valid_pad_raw = valid_pad_tx.to_bytes().unwrap();
        let valid_pad_txid = valid_pad_tx.txid_hex().unwrap();

        let funding_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "02".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x02],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 20_000,
                locking_script: root_script.clone(),
            }],
            lock_time: 0,
        };
        let funding_raw = funding_tx.to_bytes().unwrap();
        let funding_txid = funding_tx.txid_hex().unwrap();

        // Unkeyed/mismatched 2-sat UTXO (derived key script, missing derivation_json).
        // Sorts second by satoshis (1, 2, 20_000), so without pre-sign key checks it gets
        // picked as pad1 (buyer input 1) and fails `verify_p2pkh_input`.
        let bad_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "missing-pad-prefix missing-pad-suffix", Counterparty::SelfParty, true)
            .unwrap();
        let bad_script = p2pkh_locking_script_from_pubkey(&bad_pk);
        let bad_pad_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "03".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x03],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 2,
                locking_script: bad_script,
            }],
            lock_time: 0,
        };
        let bad_pad_raw = bad_pad_tx.to_bytes().unwrap();
        let bad_pad_txid = bad_pad_tx.txid_hex().unwrap();

        // Minimal listing BEEF containing item & offer parent transactions.
        let seller_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let fee_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let listing_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "04".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x04],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput { satoshis: 1, locking_script: seller_script.clone() },
                TxOutput { satoshis: 1, locking_script: seller_script.clone() },
            ],
            lock_time: 0,
        };
        let listing_raw = listing_tx.to_bytes().unwrap();
        let mut listing_beef = Beef::default();
        let listing_txid = listing_beef.merge_raw_tx(&listing_raw).unwrap();
        let listing_beef_bytes = listing_beef.to_bytes().unwrap();

        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            rt.store.upsert_tx_blob(&valid_pad_txid, "raw_tx", &valid_pad_raw, 1_000).unwrap();
            rt.store.upsert_tx_blob(&bad_pad_txid, "raw_tx", &bad_pad_raw, 1_000).unwrap();
            rt.store.upsert_tx_blob(&funding_txid, "raw_tx", &funding_raw, 1_000).unwrap();
            rt.store.upsert_utxo(&make_utxo(&valid_pad_txid, 0, 1, None), 1_000).unwrap();
            rt.store.upsert_utxo(&make_utxo(&bad_pad_txid, 0, 2, None), 1_000).unwrap();
            rt.store.upsert_utxo(&make_utxo(&funding_txid, 0, 20_000, None), 1_000).unwrap();
            rt.holding.lock().unwrap().mark_checked(1_000);
        }

        let res = engine
            .runtime_handle()
            .block_on(engine.purchase_market_listing(
                PurchaseMarketListingRequest {
                    account_id,
                    generation: act.generation,
                    item_txid: listing_txid.clone(),
                    item_vout: 0,
                    offer_txid: listing_txid.clone(),
                    offer_vout: 1,
                    item_unlocking_script: vec![0x01, 0xaa],
                    offer_unlocking_script: vec![0x01, 0xbb],
                    listing_beef: listing_beef_bytes,
                    price_sats: 1_000,
                    seller_sats: 900,
                    fee_sats: 100,
                    seller_locking_script: seller_script,
                    fee_locking_script: fee_script,
                    item_origin: format!("{listing_txid}_0"),
                    item_name: "Test Item".into(),
                    description: "Buy Test Item".into(),
                    app_origin: Some("https://market.handcash.io".into()),
                    sat_per_kb: 100,
                    broadcast: false,
                },
                &deriver,
            ))
            .unwrap();

        let beef = Beef::from_bytes(&res.atomic_beef).unwrap();
        let tx = beef.find_tx(&res.txid).unwrap();
        assert_eq!(tx.inputs.len(), 5);
        // None of the buyer inputs may be the unkeyed/mismatched UTXO.
        for vin in [0usize, 1, 4] {
            assert_ne!(tx.inputs[vin].prev_txid, bad_pad_txid);
            let parent = beef.find_tx(&tx.inputs[vin].prev_txid).unwrap();
            let prev_out = &parent.outputs[tx.inputs[vin].prev_vout as usize];
            assert!(verify_p2pkh_input(tx, vin, &prev_out.locking_script, prev_out.satoshis).unwrap());
        }
        assert_eq!(tx.outputs[1].satoshis, 1);
        assert_eq!(tx.outputs[2].satoshis, 900);
        assert_eq!(tx.outputs[3].satoshis, 100);
        assert!(beef.ef_bytes_for(&res.txid).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Live funded BSV testnet send verification for task-1795507936533.
    /// Run with:
    ///   cargo test --manifest-path native-desktop/Cargo.toml -p handcash-engine live_funded_testnet_bsv_send -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_funded_testnet_bsv_send() {
        let key_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/live-testnet-wallet.json");
        let sk = if let Ok(hex_key) = std::env::var("HANDCASH_TESTNET_KEY_HEX") {
            SecretKeyBytes::from_hex(hex_key.trim()).expect("invalid HANDCASH_TESTNET_KEY_HEX")
        } else if key_path.exists() {
            let raw = std::fs::read_to_string(&key_path).expect("read live-testnet-wallet.json");
            let v: Value = serde_json::from_str(&raw).expect("parse live-testnet-wallet.json");
            let hex_key = v["rootKeyHex"]
                .as_str()
                .expect("rootKeyHex missing in live-testnet-wallet.json");
            SecretKeyBytes::from_hex(hex_key).expect("invalid rootKeyHex")
        } else {
            let fresh = SecretKeyBytes::random();
            let addr = fresh.p2pkh_address(true).expect("testnet address");
            if let Some(parent) = key_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let body = serde_json::json!({
                "chain": "test",
                "address": addr,
                "rootKeyHex": fresh.to_hex().as_str(),
            });
            std::fs::write(&key_path, serde_json::to_string_pretty(&body).unwrap())
                .expect("write live-testnet-wallet.json");
            fresh
        };

        let testnet_addr = sk.p2pkh_address(true).expect("testnet address");
        let identity_hex = sk.public_key_hex().expect("identity key");
        let deriver = KeyDeriver::new(sk);
        println!("TESTNET_FUNDING_ADDRESS={testnet_addr}");
        println!("TESTNET_IDENTITY_KEY={identity_hex}");

        let dir = temp_dir("live-testnet-send");
        let engine = WalletEngine::open(&dir, true).expect("open testnet engine");
        let account_id = format!("test:{identity_hex}");
        let act = engine.activate_account(&account_id).expect("activate testnet account");

        let unspent_url = format!(
            "https://api.whatsonchain.com/v1/bsv/test/address/{testnet_addr}/unspent"
        );
        let utxos: Vec<Value> = engine.runtime_handle().block_on(async {
            let resp = engine
                .fetcher
                .client()
                .get(&unspent_url)
                .send()
                .await
                .expect("query WhatsOnChain testnet unspent");
            assert!(
                resp.status().is_success(),
                "WhatsOnChain testnet unspent HTTP {}",
                resp.status()
            );
            resp.json::<Vec<Value>>()
                .await
                .expect("parse WhatsOnChain testnet unspent JSON")
        });

        let total_sats: u64 = utxos
            .iter()
            .filter_map(|u| u.get("value").and_then(Value::as_u64))
            .sum();
        if utxos.is_empty() || total_sats < 1_000 {
            let _ = std::fs::remove_dir_all(&dir);
            panic!(
                "Testnet address {testnet_addr} has {total_sats} sats (< 1,000 sats required). Fund it with >= 2,000 testnet sats (or set HANDCASH_TESTNET_KEY_HEX) and re-run."
            );
        }

        let ts = now_ms();
        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            for u in &utxos {
                let txid = u["tx_hash"].as_str().expect("tx_hash");
                let vout = u["tx_pos"].as_u64().expect("tx_pos") as u32;
                let sats = u["value"].as_u64().expect("value");
                rt.store
                    .upsert_utxo(&make_utxo(txid, vout, sats, None), ts)
                    .expect("seed testnet utxo");
            }
            rt.holding.lock().unwrap().mark_checked(ts as u64);
        }

        let dest_script = address_to_locking_script(&testnet_addr).expect("self P2PKH script");
        let res = engine
            .runtime_handle()
            .block_on(engine.send_bsv(
                SendBsvRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outputs: vec![SendOutputSpec {
                        locking_script: dest_script,
                        satoshis: 546,
                    }],
                    description: "Live testnet BSV send verification (task-1795507936533)".into(),
                    counterparty: Some(testnet_addr.clone()),
                    app_origin: None,
                    sat_per_kb: DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: None,
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .expect("live testnet send_bsv failed");

        println!("VERIFIED_TESTNET_TXID={}", res.txid);
        println!("BROADCAST_VERDICT={:?}", res.broadcast_verdict);
        assert_eq!(res.txid.len(), 64);
        assert!(
            matches!(
                res.broadcast_verdict,
                Some(handcash_net::BroadcastVerdict::Accepted { .. })
            ),
            "Expected Accepted broadcast verdict on testnet Arcade v2, got: {:?}",
            res.broadcast_verdict
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Live funded BSV mainnet send verification for task-1795507936533.
    /// Run with:
    ///   cargo test --manifest-path native-desktop/Cargo.toml -p handcash-engine live_funded_mainnet_bsv_send -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_funded_mainnet_bsv_send() {
        let key_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/live-mainnet-wallet.json");
        let sk = if let Ok(hex_key) = std::env::var("HANDCASH_MAINNET_KEY_HEX") {
            SecretKeyBytes::from_hex(hex_key.trim()).expect("invalid HANDCASH_MAINNET_KEY_HEX")
        } else if key_path.exists() {
            let raw = std::fs::read_to_string(&key_path).expect("read live-mainnet-wallet.json");
            let v: Value = serde_json::from_str(&raw).expect("parse live-mainnet-wallet.json");
            let hex_key = v["rootKeyHex"]
                .as_str()
                .expect("rootKeyHex missing in live-mainnet-wallet.json");
            SecretKeyBytes::from_hex(hex_key).expect("invalid rootKeyHex")
        } else {
            let fresh = SecretKeyBytes::random();
            let addr = fresh.p2pkh_address(false).expect("mainnet address");
            if let Some(parent) = key_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let body = serde_json::json!({
                "chain": "main",
                "address": addr,
                "rootKeyHex": fresh.to_hex().as_str(),
            });
            std::fs::write(&key_path, serde_json::to_string_pretty(&body).unwrap())
                .expect("write live-mainnet-wallet.json");
            fresh
        };

        let mainnet_addr = sk.p2pkh_address(false).expect("mainnet address");
        let identity_hex = sk.public_key_hex().expect("identity key");
        let deriver = KeyDeriver::new(sk);
        println!("MAINNET_FUNDING_ADDRESS={mainnet_addr}");
        println!("MAINNET_IDENTITY_KEY={identity_hex}");

        let dir = temp_dir("live-mainnet-send");
        let engine = WalletEngine::open(&dir, false).expect("open mainnet engine");
        let account_id = format!("main:{identity_hex}");
        let act = engine.activate_account(&account_id).expect("activate mainnet account");

        let unspent_url = format!(
            "https://api.whatsonchain.com/v1/bsv/main/address/{mainnet_addr}/unspent"
        );
        let utxos: Vec<Value> = engine.runtime_handle().block_on(async {
            let resp = engine
                .fetcher
                .client()
                .get(&unspent_url)
                .send()
                .await
                .expect("query WhatsOnChain mainnet unspent");
            assert!(
                resp.status().is_success(),
                "WhatsOnChain mainnet unspent HTTP {}",
                resp.status()
            );
            resp.json::<Vec<Value>>()
                .await
                .expect("parse WhatsOnChain mainnet unspent JSON")
        });

        let total_sats: u64 = utxos
            .iter()
            .filter_map(|u| u.get("value").and_then(Value::as_u64))
            .sum();
        if utxos.is_empty() || total_sats < 1_000 {
            let _ = std::fs::remove_dir_all(&dir);
            panic!(
                "Mainnet address {mainnet_addr} has {total_sats} sats (< 1,000 sats required). Fund it with >= 2,000 sats (or set HANDCASH_MAINNET_KEY_HEX) and re-run."
            );
        }

        let ts = now_ms();
        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            for u in &utxos {
                let txid = u["tx_hash"].as_str().expect("tx_hash");
                let vout = u["tx_pos"].as_u64().expect("tx_pos") as u32;
                let sats = u["value"].as_u64().expect("value");
                rt.store
                    .upsert_utxo(&make_utxo(txid, vout, sats, None), ts)
                    .expect("seed mainnet utxo");
            }
            rt.holding.lock().unwrap().mark_checked(ts as u64);
        }

        let dest_script = address_to_locking_script(&mainnet_addr).expect("self P2PKH script");
        let res = engine
            .runtime_handle()
            .block_on(engine.send_bsv(
                SendBsvRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outputs: vec![SendOutputSpec {
                        locking_script: dest_script,
                        satoshis: 546,
                    }],
                    description: "Live mainnet BSV send verification (task-1795507936533)".into(),
                    counterparty: Some(mainnet_addr.clone()),
                    app_origin: None,
                    sat_per_kb: DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: None,
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .expect("live mainnet send_bsv failed");

        println!("VERIFIED_MAINNET_TXID={}", res.txid);
        println!("BROADCAST_VERDICT={:?}", res.broadcast_verdict);
        assert_eq!(res.txid.len(), 64);
        assert!(
            matches!(
                res.broadcast_verdict,
                Some(handcash_net::BroadcastVerdict::Accepted { .. })
            ),
            "Expected Accepted broadcast verdict on mainnet Arcade v2, got: {:?}",
            res.broadcast_verdict
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn derive_brc29_anyone_generator_counterparty_nested_and_tag() {
        const GENERATOR_HEX: &str =
            "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let root = SecretKeyBytes::from_hex(
            "0000000000000000000000000000000000000000000000000000000000000007",
        )
        .unwrap();
        let deriver = KeyDeriver::new(root);
        let recipient_pub = deriver.identity_key_hex().unwrap();

        // Simulate Worker-side `new KeyDeriver('anyone').derivePublicKey([2,'3241645161d8'], 'wallet-demo abcd1234', recipient)`
        let anyone_sk = SecretKeyBytes::from_hex(
            "0000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();
        let anyone_deriver = KeyDeriver::new(anyone_sk);
        let expected_pub = anyone_deriver
            .derive_public_key(
                BRC29_PROTOCOL,
                "wallet-demo abcd1234",
                Counterparty::PublicKeyHex(recipient_pub),
                false,
            )
            .unwrap();
        let p2pkh = p2pkh_locking_script_from_pubkey(&expected_pub);
        // Wrap in a minimal 1Sat ord inscription envelope + P2PKH suffix
        let mut ord_script = vec![0x00, 0x63, 0x03, b'o', b'r', b'd', 0x68];
        ord_script.extend_from_slice(&p2pkh);

        let mk_utxo = |deriv: String| UtxoRecord {
            outpoint: "aa".repeat(32) + ".0",
            txid: "aa".repeat(32),
            vout: 0,
            satoshis: 1,
            basket: "1sat".into(),
            state: handcash_storage::UtxoState::Spendable,
            is_change: false,
            derivation_json: Some(deriv),
            script_blob_hash: None,
            spent_by_txid: None,
        };

        // 1. senderIdentityKey = canonical generator pubkey (as returned by /v1/wallet-demo/p2pkh)
        let u_gen = mk_utxo(serde_json::json!({
            "derivationPrefix": "wallet-demo",
            "derivationSuffix": "abcd1234",
            "senderIdentityKey": GENERATOR_HEX,
        }).to_string());
        check_utxo_signing_key_matches_script(&deriver, None, &u_gen, &ord_script).unwrap();

        // 2. senderIdentityKey = "anyone"
        let u_anyone = mk_utxo(serde_json::json!({
            "derivationPrefix": "wallet-demo",
            "derivationSuffix": "abcd1234",
            "senderIdentityKey": "anyone",
        }).to_string());
        check_utxo_signing_key_matches_script(&deriver, None, &u_anyone, &ord_script).unwrap();

        // 3. counterparty = "anyone"
        let u_cp = mk_utxo(serde_json::json!({
            "derivationPrefix": "wallet-demo",
            "derivationSuffix": "abcd1234",
            "counterparty": "anyone",
        }).to_string());
        check_utxo_signing_key_matches_script(&deriver, None, &u_cp, &ord_script).unwrap();

        // 4. Nested inside customInstructions JSON string
        let nested_ci = serde_json::json!({
            "derivationPrefix": "wallet-demo",
            "derivationSuffix": "abcd1234",
            "senderIdentityKey": GENERATOR_HEX,
        })
        .to_string();
        let u_nested = mk_utxo(serde_json::json!({
            "customInstructions": nested_ci,
        }).to_string());
        check_utxo_signing_key_matches_script(&deriver, None, &u_nested, &ord_script).unwrap();

        // 5. Encoded only as a `brc29:<prefixHex>.<suffixHex>.<sender>` tag
        let brc29_tag = format!(
            "brc29:{}.{}.{}",
            encode_hex(b"wallet-demo"),
            encode_hex(b"abcd1234"),
            GENERATOR_HEX,
        );
        let u_tag = mk_utxo(serde_json::json!({
            "tags": ["ordinal", brc29_tag],
        }).to_string());
        check_utxo_signing_key_matches_script(&deriver, None, &u_tag, &ord_script).unwrap();

        // 6. BRC-265 bill UTXO matches when bill_root is supplied and fails closed without it.
        let bill_root = UnexposedBillRoot::from_seed(&[0x55u8; 64], 0).unwrap();
        let (bill_script, _) = bill_root.derive_bill_p2pkh_script(BillRole::VaultBills, 7).unwrap();
        let u_bill = mk_utxo(serde_json::json!({
            "type": "brc265_bill",
            "role": "vault_bills",
            "index": 7,
        }).to_string());
        check_utxo_signing_key_matches_script(&deriver, Some(&bill_root), &u_bill, &bill_script).unwrap();
        let err = check_utxo_signing_key_matches_script(&deriver, None, &u_bill, &bill_script).unwrap_err();
        assert!(err.contains("BRC-265 bill root is not initialized"), "unexpected error: {err}");
    }

    #[test]
    fn nosend_send_bsv_never_enqueues_broadcast_outbox_and_reports_not_broadcast() {
        let dir = temp_dir("nosend-send-bsv");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"2a".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root.clone());
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();

        let pk = root.public_key_compressed().unwrap();
        let script = p2pkh_locking_script_from_pubkey(&pk);
        let parent_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "01".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 50_000,
                locking_script: script,
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();
        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            rt.store.upsert_tx_blob(&parent_txid, "raw_tx", &parent_raw, 1_000).unwrap();
            rt.store.upsert_utxo(&make_utxo(&parent_txid, 0, 50_000, None), 1_000).unwrap();
            rt.holding.lock().unwrap().mark_checked(1_000);
        }

        let dest = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let res = engine
            .runtime_handle()
            .block_on(engine.send_bsv(
                SendBsvRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outputs: vec![SendOutputSpec { locking_script: dest, satoshis: 10_000 }],
                    description: "noSend BRC-100 action".into(),
                    counterparty: None,
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: Some("action".into()),
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .unwrap();

        assert_eq!(res.broadcast_verdict, None);
        assert_eq!(res.delivery_state, SendDeliveryState::NotBroadcast);
        let guard = engine.active.lock().unwrap();
        let rt = guard.as_ref().unwrap();
        assert!(
            rt.store.list_due_outbox(9_999_999_999_999, 32).unwrap().is_empty(),
            "HC-S11-01: noSend send_bsv must never enqueue a durable broadcast outbox entry"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brc265_bill_derivation_refuses_silent_account_key_fallback() {
        let root = SecretKeyBytes::from_hex(&"3b".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root);
        let bill_utxo = make_utxo(
            &"4c".repeat(32),
            0,
            10_000,
            Some(serde_json::json!({
                "type": "brc265_bill",
                "role": "change_bills",
                "index": 0,
                "accountIndex": 1,
            }).to_string()),
        );
        let err = derive_utxo_signing_key_with_bill_root(&deriver, None, &bill_utxo).unwrap_err();
        assert!(
            err.to_string().contains("bill root"),
            "HC-S11-02: missing bill_root must fail closed, got: {err}"
        );
    }

    #[test]
    fn send_bsv_rejects_mismatched_hydrated_parent_satoshis() {
        let dir = temp_dir("parent-sats-mismatch");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"5d".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root.clone());
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();

        let pk = root.public_key_compressed().unwrap();
        let script = p2pkh_locking_script_from_pubkey(&pk);
        // Actual parent output has 10_000 sats, but SQLite UTXO row claims 100_000 sats.
        let parent_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "02".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x02],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 10_000,
                locking_script: script,
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();
        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            rt.store.upsert_tx_blob(&parent_txid, "raw_tx", &parent_raw, 1_000).unwrap();
            rt.store.upsert_utxo(&make_utxo(&parent_txid, 0, 100_000, None), 1_000).unwrap();
            rt.holding.lock().unwrap().mark_checked(1_000);
        }

        let dest = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let err = engine
            .runtime_handle()
            .block_on(engine.send_bsv(
                SendBsvRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    outputs: vec![SendOutputSpec { locking_script: dest, satoshis: 5_000 }],
                    description: "Spoofed cached sats".into(),
                    counterparty: None,
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: Some("send".into()),
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .unwrap_err();
        assert!(
            err.to_string().contains("satoshis mismatch"),
            "HC-S11-05: expected satoshis mismatch error, got: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_custom_inputs_tx_validates_parent_satoshis_and_seals_custom_inputs_atomically() {
        let dir = temp_dir("custom-inputs-seal");
        let engine = WalletEngine::open(&dir, true).unwrap();
        let root = SecretKeyBytes::from_hex(&"6e".repeat(32)).unwrap();
        let deriver = KeyDeriver::new(root.clone());
        let account_id = format!("test:{}", deriver.identity_key_hex().unwrap());
        let act = engine.activate_account(&account_id).unwrap();

        let pk = root.public_key_compressed().unwrap();
        let script = p2pkh_locking_script_from_pubkey(&pk);

        // Custom parent tx with 500 sats on vout 0 (OP_TRUE locking script).
        let custom_parent = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "03".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 500,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let custom_raw = custom_parent.to_bytes().unwrap();
        let custom_txid = custom_parent.txid_hex().unwrap();
        let custom_op = format!("{custom_txid}.0");

        // Funding parent tx with 50_000 sats on vout 0.
        let fund_parent = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "04".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x04],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 50_000,
                locking_script: script.clone(),
            }],
            lock_time: 0,
        };
        let fund_raw = fund_parent.to_bytes().unwrap();
        let fund_txid = fund_parent.txid_hex().unwrap();

        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            rt.store.upsert_tx_blob(&custom_txid, "raw_tx", &custom_raw, 1_000).unwrap();
            rt.store.upsert_tx_blob(&fund_txid, "raw_tx", &fund_raw, 1_000).unwrap();
            rt.store
                .upsert_utxo(
                    &UtxoRecord {
                        outpoint: custom_op.clone(),
                        txid: custom_txid.clone(),
                        vout: 0,
                        satoshis: 500,
                        basket: "bnt".into(),
                        state: UtxoState::Spendable,
                        is_change: false,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    1_000,
                )
                .unwrap();
            rt.store.upsert_utxo(&make_utxo(&fund_txid, 0, 50_000, None), 1_000).unwrap();
            rt.holding.lock().unwrap().mark_checked(1_000);
        }

        // 1. HC-S11-04: Inflated custom input satoshis (5000 vs actual 500) must fail closed.
        let mismatch = engine
            .runtime_handle()
            .block_on(engine.execute_custom_inputs_tx(
                ExecuteCustomInputsTxRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    custom_inputs: vec![CustomTxInput {
                        txid: custom_txid.clone(),
                        vout: 0,
                        satoshis: 5_000,
                        auth: CustomInputAuth::PreSigned(vec![0x51]),
                        source_beef: Some(custom_raw.clone()),
                    }],
                    outputs: vec![SendOutputSpec { locking_script: script.clone(), satoshis: 1_000 }],
                    new_outputs: Vec::new(),
                    description: "Mismatched custom sats".into(),
                    tx_type: "action".into(),
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    net_satoshis_override: None,
                },
                &deriver,
            ))
            .unwrap_err();
        assert!(
            mismatch.to_string().contains("satoshis mismatch"),
            "HC-S11-04: expected custom input satoshis mismatch, got: {mismatch}"
        );

        // 2. HC-S11-06: Exact custom satoshis succeeds, seals custom input atomically, and
        // blocks a second spend of the same custom input.
        let ok = engine
            .runtime_handle()
            .block_on(engine.execute_custom_inputs_tx(
                ExecuteCustomInputsTxRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    custom_inputs: vec![CustomTxInput {
                        txid: custom_txid.clone(),
                        vout: 0,
                        satoshis: 500,
                        auth: CustomInputAuth::PreSigned(vec![0x51]),
                        source_beef: Some(custom_raw.clone()),
                    }],
                    outputs: vec![SendOutputSpec { locking_script: script.clone(), satoshis: 1_000 }],
                    new_outputs: Vec::new(),
                    description: "Valid custom tx".into(),
                    tx_type: "action".into(),
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    net_satoshis_override: None,
                },
                &deriver,
            ))
            .unwrap();
        assert_eq!(ok.delivery_state, SendDeliveryState::NotBroadcast);
        {
            let guard = engine.active.lock().unwrap();
            let rt = guard.as_ref().unwrap();
            let row = rt.store.get_utxos_by_outpoints(std::slice::from_ref(&custom_op)).unwrap();
            assert_eq!(row[0].state, UtxoState::Spent);
            assert_eq!(row[0].spent_by_txid.as_deref(), Some(ok.txid.as_str()));
        }
        let reuse = engine
            .runtime_handle()
            .block_on(engine.execute_custom_inputs_tx(
                ExecuteCustomInputsTxRequest {
                    account_id: account_id.clone(),
                    generation: act.generation,
                    custom_inputs: vec![CustomTxInput {
                        txid: custom_txid,
                        vout: 0,
                        satoshis: 500,
                        auth: CustomInputAuth::PreSigned(vec![0x51]),
                        source_beef: Some(custom_raw),
                    }],
                    outputs: vec![SendOutputSpec { locking_script: script, satoshis: 1_000 }],
                    new_outputs: Vec::new(),
                    description: "Reuse spent custom".into(),
                    tx_type: "action".into(),
                    app_origin: None,
                    sat_per_kb: 100,
                    broadcast: false,
                    net_satoshis_override: None,
                },
                &deriver,
            ))
            .unwrap_err();
        assert!(reuse.to_string().contains("not spendable"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn immediate_broadcast_verdict_queues_retryable_and_restores_permanent_consensus_reject() {
        let dir = temp_dir("verdict-retry-restore");
        let store = AccountStore::open(dir.join("wallet.sqlite3"), 2).unwrap();
        let p1 = "7a".repeat(32);
        let p2 = "7b".repeat(32);
        let op1 = format!("{p1}.0");
        let op2 = format!("{p2}.0");
        for (op, tid, sats) in [(&op1, &p1, 20_000u64), (&op2, &p2, 30_000u64)] {
            store.upsert_utxo(&make_utxo(tid, 0, sats, None), 1_000).unwrap();
            let _ = op;
        }
        let tx_retry = "8a".repeat(32);
        store
            .commit_signed_tx(&handcash_storage::CommitSignedTx {
                intent_id: "v-retry".into(),
                txid: tx_retry.clone(),
                description: "Retryable send".into(),
                kind: "send".into(),
                net_satoshis: -10_000,
                fee_sats: 100,
                counterparty: None,
                app_origin: None,
                spent_outpoints: vec![op1.clone()],
                new_outputs: vec![NewOutputSpec {
                    vout: 0,
                    satoshis: 9_900,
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
        let (eff, delivery) = apply_immediate_broadcast_verdict(
            &store,
            &tx_retry,
            &BroadcastVerdict::Retryable {
                reason: "arcade unreachable".into(),
            },
            2_500,
        );
        assert!(matches!(eff, BroadcastVerdict::Retryable { .. }));
        assert!(matches!(delivery, SendDeliveryState::QueuedForRetry { .. }));
        // Signed input stays spent on retryable outage (no reclaim of signed tx).
        assert_eq!(store.get_utxos_by_outpoints(&[op1]).unwrap()[0].state, UtxoState::Spent);

        // Definite permanent non-double-spend consensus rejection restores sealed input.
        let tx_bad = "8b".repeat(32);
        store
            .commit_signed_tx(&handcash_storage::CommitSignedTx {
                intent_id: "v-bad".into(),
                txid: tx_bad.clone(),
                description: "Bad script".into(),
                kind: "send".into(),
                net_satoshis: -10_000,
                fee_sats: 100,
                counterparty: None,
                app_origin: None,
                spent_outpoints: vec![op2.clone()],
                new_outputs: Vec::new(),
                raw_tx: vec![7, 8],
                atomic_beef: vec![9, 10],
                now_ms: 3_000,
            })
            .unwrap();
        let (_eff2, delivery2) = apply_immediate_broadcast_verdict(
            &store,
            &tx_bad,
            &BroadcastVerdict::ProvenRejected {
                provider: "arcade".into(),
                status_code: 460,
                reason: "TX_INVALID (31): Script failed an OP_EQUALVERIFY operation".into(),
                conflict_txid: None,
                conflict_outpoints: Vec::new(),
            },
            3_500,
        );
        assert!(matches!(
            delivery2,
            SendDeliveryState::Rejected {
                confirmed_double_spend: false,
                ..
            }
        ));
        assert_eq!(store.get_utxos_by_outpoints(&[op2]).unwrap()[0].state, UtxoState::Spendable);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
