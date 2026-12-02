// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Native BSV send orchestration over `spend_pipeline`, `handcash-bitcoin`
//! P2PKH/BRC-42 signing, AtomicBEEF assembly, atomic SQLite `commit_signed`,
//! and `Broadcaster::post_beef` (Arcade -> Bitails fallback).

use crate::engine::{EngineError, WalletEngine};
use crate::projector::DirtySlices;
use crate::spend_pipeline::{DraftPlan, SpendPipelineError};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::signer::{
    estimate_p2pkh_fee, p2pkh_locking_script_from_pubkey, sign_p2pkh_input, verify_p2pkh_input,
    SIGHASH_ALL_FORKID,
};
use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
use handcash_net::{BroadcastVerdict, TxSourceKind};
use handcash_primitives::encoding::sha256;
use handcash_primitives::keys::{Counterparty, KeyDeriver, SecretKeyBytes};
use handcash_storage::{AccountStore, NewOutputSpec, UtxoRecord, UtxoState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Canonical BRC-29 payment protocol (`[2, "3241645161d8"]`).
pub const BRC29_PROTOCOL: (u8, &str) = (2, "3241645161d8");
/// Default BSV fee rate: 100 sat/kB (0.1 sat/byte, minimum 1 sat).
pub const DEFAULT_SAT_PER_KB: u64 = 100;
/// Standard P2PKH locking script length (25 bytes).
const P2PKH_SCRIPT_LEN: usize = 25;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendBsvResult {
    pub txid: String,
    pub fee_sats: u64,
    pub change_sats: Option<u64>,
    pub atomic_beef: Vec<u8>,
    pub broadcast_verdict: Option<BroadcastVerdict>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoinSelection {
    pub selected: Vec<UtxoRecord>,
    pub total_in: u64,
    pub total_out: u64,
    pub fee_sats: u64,
    pub change_sats: Option<u64>,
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
        if utxo.satoshis == 0 || !seen_outpoints.insert(utxo.outpoint.clone()) {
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

/// Derive the BRC-42 / BRC-29 private signing key for `utxo` from its `derivation_json`.
/// Falls back to the account's root key when no derivation instructions are stored.
pub fn derive_utxo_signing_key(
    deriver: &KeyDeriver,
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

    // 1. BRC-29 derivation (`derivationPrefix` + `derivationSuffix` + optional `senderIdentityKey`)
    if let (Some(prefix), Some(suffix)) = (
        v.get("derivationPrefix").and_then(Value::as_str),
        v.get("derivationSuffix").and_then(Value::as_str),
    ) {
        let key_id = format!("{prefix} {suffix}");
        let counterparty = match v
            .get("senderIdentityKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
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
    /// Orchestrate a complete native BSV send:
    /// select coins -> reserve -> hydrate -> verify holding -> build outputs + BRC-29 change ->
    /// derive BRC-42 keys -> sign with `sign_p2pkh_input` (self-verified) -> build AtomicBEEF ->
    /// atomic SQLite `commit_signed` -> optional immediate `Broadcaster::post_beef` drain.
    pub async fn send_bsv(
        &self,
        req: SendBsvRequest,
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

        let all_candidates = store.list_spendable_funding_utxos()?;
        let is_testnet = req.account_id.starts_with("test:") || self.broadcaster.is_testnet();
        let fetcher = self.fetcher.with_testnet(is_testnet);
        let broadcaster = self.broadcaster.with_testnet(is_testnet);
        let extra_txids: HashSet<String> = req
            .extra_inputs
            .iter()
            .map(|u| u.txid.trim().to_ascii_lowercase())
            .collect();
        let mut excluded_funding_txids: HashSet<String> = HashSet::new();
        let mut last_missing_err: Option<SpendPipelineError> = None;
        const MAX_HYDRATE_RETRIES: usize = 8;

        let (selection, ts, intent_id, hydrated) = {
            let mut attempt = 0usize;
            loop {
                let candidates: Vec<UtxoRecord> = if excluded_funding_txids.is_empty() {
                    all_candidates.clone()
                } else {
                    all_candidates
                        .iter()
                        .filter(|u| !excluded_funding_txids.contains(&u.txid.trim().to_ascii_lowercase()))
                        .cloned()
                        .collect()
                };
                let selection = match select_coins_with_extra_inputs(
                    &req.extra_inputs,
                    &candidates,
                    &req.outputs,
                    req.sat_per_kb,
                ) {
                    Ok(sel) => sel,
                    Err(sel_err) => {
                        if let Some(missing_err) = last_missing_err {
                            return Err(map_spend_err(missing_err));
                        }
                        return Err(sel_err);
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

                // 2. Hydrate 100% of input source transactions (local blobs first, then ChainFetcher).
                match draft.hydrate(Some(&fetcher), true, ts).await {
                    Ok(hydrated) => break (selection, ts, intent_id, hydrated),
                    Err(SpendPipelineError::MissingInputTransactions { txids }) => {
                        let mandatory_missing = txids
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
                    }
                    Err(err) => return Err(map_spend_err(err)),
                }
            }
        };

        // 3. Enforce BRC-249 holding freshness before signing.
        let verified = {
            let freshness = holding.lock().unwrap_or_else(|e| e.into_inner());
            hydrated.verify_holding(&freshness).map_err(map_spend_err)?
        };

        // 4. Build unsigned transaction + change output.
        let mut tx_outputs: Vec<TxOutput> = req
            .outputs
            .iter()
            .map(|o| TxOutput {
                satoshis: o.satoshis,
                locking_script: o.locking_script.clone(),
            })
            .collect();
        let mut new_outputs: Vec<NewOutputSpec> = req.extra_new_outputs.clone();
        if let Some(change_sats) = selection.change_sats {
            let change_vout = tx_outputs.len() as u32;
            let (change_out, change_spec) =
                build_brc29_change_output(deriver, &intent_id, change_vout, change_sats)?;
            tx_outputs.push(change_out);
            new_outputs.push(change_spec);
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

        // 5. Merge hydrated parent sources into a BEEF bundle and locate exact prevouts.
        let mut beef = Beef::default();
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

        // 6. Derive each input's BRC-42/BRC-29 signing key and sign + self-verify with BIP-143.
        for (idx, utxo) in selection.selected.iter().enumerate() {
            let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
            })?;
            let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                EngineError::InvalidParam(format!(
                    "Parent output {}:{} out of range",
                    utxo.txid, utxo.vout
                ))
            })?;
            let privkey = derive_utxo_signing_key(deriver, utxo)?;
            sign_p2pkh_input(
                &mut tx,
                idx,
                &privkey,
                &prev_out.locking_script,
                prev_out.satoshis,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| EngineError::InvalidParam(format!("sign_p2pkh_input failed: {e}")))?;
            let valid = verify_p2pkh_input(
                &tx,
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

        // 7. Serialize raw tx + AtomicBEEF.
        let raw_tx = tx
            .to_bytes()
            .map_err(|e| EngineError::InvalidParam(format!("tx serialization failed: {e}")))?;
        let txid = beef
            .merge_raw_tx(&raw_tx)
            .map_err(|e| EngineError::InvalidParam(format!("BEEF merge failed: {e}")))?;
        let atomic_beef = beef
            .to_atomic_bytes(&txid)
            .map_err(|e| EngineError::InvalidParam(format!("AtomicBEEF build failed: {e}")))?;

        // 8. Commit atomically to SQLite (point of no return; outbox row enqueued).
        let owned_out_sats: u64 = req.extra_new_outputs.iter().map(|o| o.satoshis).sum();
        let net_satoshis = -((selection
            .total_out
            .saturating_sub(owned_out_sats)
            .saturating_add(selection.fee_sats)) as i64);
        let tx_type = req.tx_type.unwrap_or_else(|| "send".to_string());
        let signed = verified
            .commit_signed(
                txid.clone(),
                req.description,
                tx_type,
                net_satoshis,
                selection.fee_sats,
                req.counterparty,
                req.app_origin,
                new_outputs,
                raw_tx,
                atomic_beef.clone(),
                ts,
            )
            .map_err(map_spend_err)?;

        // 9. Optionally drain immediately through Broadcaster::post_beef (Arcade -> Bitails).
        let broadcast_verdict = if req.broadcast {
            let verdict = broadcaster.post_beef(&atomic_beef).await;
            let drain_ts = now_ms();
            if let Ok(due) = store.list_due_outbox(drain_ts + 60_000, 32) {
                for entry in due
                    .into_iter()
                    .filter(|e| e.txid.as_deref() == Some(signed.txid.as_str()))
                {
                    match &verdict {
                        BroadcastVerdict::Accepted { .. } => {
                            let _ = store.mark_outbox_delivered(&entry.id, drain_ts);
                            let _ = store.update_tx_status(&signed.txid, "broadcast", drain_ts);
                        }
                        BroadcastVerdict::ProvenRejected { reason, .. } => {
                            let _ = store.mark_outbox_delivered(&entry.id, drain_ts);
                            let _ = store.update_tx_status(&signed.txid, "rejected", drain_ts);
                            let _ = reason;
                        }
                        BroadcastVerdict::Retryable { .. } => {
                            let _ = store.bump_outbox_retry(&entry.id, drain_ts + 15_000, drain_ts);
                        }
                    }
                }
            }
            Some(verdict)
        } else {
            None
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
            fee_sats: selection.fee_sats,
            change_sats: selection.change_sats,
            atomic_beef,
            broadcast_verdict,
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
        if req.recipient_locking_script.is_empty() {
            return Err(EngineError::InvalidParam(
                "Invalid recipient locking script.".into(),
            ));
        }
        let store = self.active_store_for(&req.account_id, req.generation)?;
        let tips = load_and_validate_collectable_tips(&store, &req.outpoints)?;
        let outputs: Vec<SendOutputSpec> = tips
            .iter()
            .map(|_| SendOutputSpec {
                locking_script: req.recipient_locking_script.clone(),
                satoshis: 1,
            })
            .collect();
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
                extra_new_outputs: Vec::new(),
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

        let mut all_candidates = store.list_spendable_funding_utxos()?;
        // Ensure at least 3 funding UTXOs (2 small ordinal pads + >=1 funding input).
        if all_candidates.len() < 3 {
            let pad_tag = format!("market-pads-{}", now_ms());
            let (pad_out_0, pad_spec_0) = build_brc29_change_output(deriver, &pad_tag, 0, 1)?;
            let (pad_out_1, pad_spec_1) = build_brc29_change_output(deriver, &pad_tag, 1, 1)?;
            let _ = self
                .send_bsv(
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
                )
                .await?;
            all_candidates = store.list_spendable_funding_utxos()?;
        }

        if all_candidates.len() < 3 {
            let avail: u64 = all_candidates.iter().map(|u| u.satoshis).sum();
            return Err(EngineError::InvalidParam(format!(
                "Insufficient funds: need at least {} sats, have {} sats",
                req.price_sats.saturating_add(10),
                avail
            )));
        }

        // Pick 2 smallest spendable UTXOs as ordinal pads (`vin 0`, `vin 1`).
        all_candidates.sort_by(|a, b| a.satoshis.cmp(&b.satoshis).then_with(|| a.outpoint.cmp(&b.outpoint)));
        let pad0 = all_candidates.remove(0);
        let pad1 = all_candidates.remove(0);
        let pad_sats = pad0.satoshis.saturating_add(pad1.satoshis);

        // Sort remaining candidates largest-first to fund `price_sats + network_fee`.
        all_candidates.sort_by(|a, b| b.satoshis.cmp(&a.satoshis).then_with(|| a.outpoint.cmp(&b.outpoint)));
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
        for utxo in all_candidates {
            funding_in = funding_in.saturating_add(utxo.satoshis);
            funding_inputs.push(utxo);
            let input_count = 4 + funding_inputs.len();
            let fee_no_change = estimate_p2pkh_fee(input_count, &fixed_dummy_outs, req.sat_per_kb);
            if funding_in < req.price_sats.saturating_add(fee_no_change) {
                continue;
            }
            let mut with_change = fixed_dummy_outs.clone();
            with_change.push(TxOutput { satoshis: 1, locking_script: vec![0u8; P2PKH_SCRIPT_LEN] });
            let fee_with_change = estimate_p2pkh_fee(input_count, &with_change, req.sat_per_kb);
            if funding_in > req.price_sats.saturating_add(fee_with_change) {
                fee_sats = fee_with_change;
                change_sats = Some(funding_in - req.price_sats - fee_with_change);
            } else {
                fee_sats = funding_in - req.price_sats;
                change_sats = None;
            }
            break;
        }
        if fee_sats == 0 && funding_in < req.price_sats.saturating_add(1) {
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
        let intent_id = format!("market-buy-{ts}-{}", outpoints.len());

        let draft = DraftPlan::reserve(Arc::clone(&store), &intent_id, &outpoints, ts, 60_000)
            .map_err(map_spend_err)?;
        let hydrated = draft
            .hydrate(Some(&fetcher), true, ts)
            .await
            .map_err(map_spend_err)?;
        let verified = {
            let freshness = holding.lock().unwrap_or_else(|e| e.into_inner());
            hydrated.verify_holding(&freshness).map_err(map_spend_err)?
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

        // Merge listing BEEF + all hydrated buyer input sources.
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

        // Sign and self-verify every buyer input (vin 0, vin 1, vin 4..).
        for (buyer_idx, utxo) in buyer_utxos.iter().enumerate() {
            let vin = if buyer_idx < 2 { buyer_idx } else { buyer_idx + 2 };
            let parent = beef.find_tx(&utxo.txid).ok_or_else(|| {
                EngineError::InvalidParam(format!("Hydrated parent tx {} missing from BEEF", utxo.txid))
            })?;
            let prev_out = parent.outputs.get(utxo.vout as usize).ok_or_else(|| {
                EngineError::InvalidParam(format!("Parent output {}:{} out of range", utxo.txid, utxo.vout))
            })?;
            let privkey = derive_utxo_signing_key(deriver, utxo)?;
            sign_p2pkh_input(
                &mut tx,
                vin,
                &privkey,
                &prev_out.locking_script,
                prev_out.satoshis,
                SIGHASH_ALL_FORKID,
            )
            .map_err(|e| EngineError::InvalidParam(format!("sign_p2pkh_input failed: {e}")))?;
            let valid = verify_p2pkh_input(
                &tx,
                vin,
                &prev_out.locking_script,
                prev_out.satoshis,
            )
            .map_err(|e| EngineError::InvalidParam(format!("verify_p2pkh_input failed: {e}")))?;
            if !valid {
                return Err(EngineError::InvalidParam(format!(
                    "Signed market buyer input {vin} failed local signature verification"
                )));
            }
        }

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
        let signed = verified
            .commit_signed(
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
            )
            .map_err(map_spend_err)?;

        let broadcast_verdict = if req.broadcast {
            let verdict = broadcaster.post_beef(&atomic_beef).await;
            let drain_ts = now_ms();
            if let Ok(due) = store.list_due_outbox(drain_ts + 60_000, 32) {
                for entry in due
                    .into_iter()
                    .filter(|e| e.txid.as_deref() == Some(signed.txid.as_str()))
                {
                    match &verdict {
                        BroadcastVerdict::Accepted { .. } => {
                            let _ = store.mark_outbox_delivered(&entry.id, drain_ts);
                            let _ = store.update_tx_status(&signed.txid, "broadcast", drain_ts);
                        }
                        BroadcastVerdict::ProvenRejected { .. } => {
                            let _ = store.mark_outbox_delivered(&entry.id, drain_ts);
                            let _ = store.update_tx_status(&signed.txid, "rejected", drain_ts);
                        }
                        BroadcastVerdict::Retryable { .. } => {
                            let _ = store.bump_outbox_retry(&entry.id, drain_ts + 15_000, drain_ts);
                        }
                    }
                }
            }
            Some(verdict)
        } else {
            None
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
        let sk = derive_utxo_signing_key(&deriver, &utxo).unwrap();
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
}
