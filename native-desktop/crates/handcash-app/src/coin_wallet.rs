// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Live native multi-coin UTXO wallet engine (LTC, BCH, BTC, DOGE), BRC-213 §7
//! `coin-payment` inbox, BRC-213 §9 + legacy LTC bridge methods, BRC-214 asset
//! profiles, one-time `wltc` -> `ltc` migration, cross-coin USD budget, and
//! rotating non-identity BSV receive addresses (`[2, "bsv receive address"]`).
//!
//! Mirrors TS:
//! - `src/wallet/coins/coinWallet.ts`, `coinPaymentBox.ts`, `budget.ts`
//! - `src/wallet/ltc/ltcWallet.ts`
//! - `src/wallet/coinMethods.ts`
//! - `src/wallet/assetProfiles.ts`
//! - `src/wallet/bsvReceiveAddress.ts`

use crate::coin_tx::{
    address_to_coin_locking_script, build_and_sign_coin_tx_with_input_keys,
    build_and_sign_sweep_coin_tx, CoinChainClient, CoinUtxo,
};
use crate::machines::MarketCoin;
use crate::messagebox::{acknowledge_messages, default_messagebox_base, list_messages, send_message};
use crate::multicoin::{
    coin_confirmations, derive_coin_private_key, derive_coin_stealth_address,
    derive_coin_stealth_keys, derive_legacy_brc42_coin_address,
    derive_legacy_brc42_coin_private_key, derive_native_coin_address, format_coin_units,
    recover_coin_stealth_key, validate_coin_address,
};
use crate::native_services::{open_peer_message, seal_peer_message};
use crate::state::{now_ms, AppServices, LabFeature, SessionSummary};
use handcash_primitives::encoding::{decode_hex, encode_hex};
use handcash_primitives::keys::{Counterparty, KeyDeriver, SecretKeyBytes};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const COIN_PAYMENT_BOX: &str = "coin-payment";
pub const BSV_RECEIVE_PROTOCOL: (u8, &str) = (2, "bsv receive address");
pub const BSV_RECEIVE_STORAGE_BASE: &str = "handcash.bsvReceiveAddresses.v1";
pub const BSV_RECEIVE_LOOKAHEAD: u32 = 5;

/// Supported BRC-213 UTXO coin chains.
pub const BRC213_CHAINS: [MarketCoin; 4] = [
    MarketCoin::Ltc,
    MarketCoin::Bch,
    MarketCoin::Btc,
    MarketCoin::Doge,
];

pub fn parse_brc213_chain(raw: Option<&str>) -> Result<MarketCoin, String> {
    match raw.map(str::trim).unwrap_or("") {
        "ltc" => Ok(MarketCoin::Ltc),
        "bch" => Ok(MarketCoin::Bch),
        "btc" => Ok(MarketCoin::Btc),
        "doge" => Ok(MarketCoin::Doge),
        "" => Err("COIN_UNSUPPORTED_CHAIN: chain is required. Supported: ltc, bch, btc, doge.".into()),
        other => Err(format!(
            "COIN_UNSUPPORTED_CHAIN: This wallet holds no coins on chain \"{other}\". Supported: ltc, bch, btc, doge."
        )),
    }
}

pub fn coin_storage_base(coin: MarketCoin) -> Option<&'static str> {
    match coin {
        MarketCoin::Ltc => Some("handcash.ltc.v1"),
        MarketCoin::Bch => Some("handcash.bch.v1"),
        MarketCoin::Btc => Some("handcash.btc.v1"),
        MarketCoin::Doge => Some("handcash.doge.v1"),
        _ => None,
    }
}

fn coin_scoped_key(base: &str, summary: &SessionSummary) -> String {
    format!(
        "{base}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.trim().to_ascii_lowercase()
    )
}

// ---------------------------------------------------------------------------
// Durable CoinState (100% compatible with TS `src/wallet/coins/coinWallet.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredCoinPhase {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmations: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredCoin {
    pub litoshi: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default = "default_received")]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proven: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<StoredCoinPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// Optional 33-byte compressed ephemeral pubkey `R = r*G` (hex) for 2013/2014 Ephemeral
    /// Stealth Address outputs so the receiver can derive `b + H(s*R)` when spending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral_pub: Option<String>,
    /// True when this UTXO lives on the read-only pre-migration legacy BRC-42 address
    /// (change from spending it always moves to the standard BIP-44/84 address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_brc42: Option<bool>,
}

fn default_received() -> String {
    "received".into()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredCoinChange {
    pub vout: u32,
    pub litoshi: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredCoinPaymentTo {
    pub identity_key: String,
    #[serde(default)]
    pub key_id: String,
    #[serde(default)]
    pub vout: u32,
    #[serde(default)]
    pub notified: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredCoinPayment {
    pub address: String,
    pub litoshi: String,
    pub fee: String,
    #[serde(default)]
    pub hex: String,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<StoredCoinChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<StoredCoinPaymentTo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(default = "default_sent")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<bool>,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<i64>,
}

fn default_sent() -> String {
    "sent".into()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredCoinState {
    #[serde(default)]
    pub coins: BTreeMap<String, StoredCoin>,
    #[serde(default)]
    pub payments: BTreeMap<String, StoredCoinPayment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrated: Option<bool>,
}

/// Pure helper applying legacy `handcash.wltc.v1` JSON into `state` without touching `DurableStore`.
fn apply_wltc_migration_from_raw(legacy_raw: Option<&str>, state: &mut StoredCoinState) -> bool {
    if state.migrated == Some(true) {
        return false;
    }
    if let Some(raw) = legacy_raw {
        if let Ok(legacy) = serde_json::from_str::<Value>(raw) {
            if let Some(deps) = legacy.get("deposits").and_then(Value::as_object) {
                for (outpoint, d) in deps {
                    if d.get("status").and_then(Value::as_str) != Some("credited")
                        || state.coins.contains_key(outpoint)
                    {
                        continue;
                    }
                    let litoshi = d
                        .get("litoshi")
                        .and_then(Value::as_str)
                        .unwrap_or("0")
                        .to_string();
                    let at = d.get("at").and_then(Value::as_i64).unwrap_or_else(now_ms);
                    let proven = d.get("proven").and_then(Value::as_bool) != Some(false);
                    state.coins.insert(
                        outpoint.clone(),
                        StoredCoin {
                            litoshi,
                            at,
                            source: "received".into(),
                            proven: if proven { Some(true) } else { None },
                            phase: Some(StoredCoinPhase {
                                kind: if proven { "movable" } else { "confirming" }.into(),
                                height: None,
                                confirmations: None,
                            }),
                            gone_at: d.get("goneAt").and_then(Value::as_i64),
                            reference: None,
                            ephemeral_pub: None,
                            legacy_brc42: Some(true),
                        },
                    );
                }
            }
            if let Some(wds) = legacy.get("withdrawals").and_then(Value::as_object) {
                for (txid, w) in wds {
                    let st = w.get("status").and_then(Value::as_str).unwrap_or("");
                    if st == "signed" || state.payments.contains_key(txid) {
                        continue;
                    }
                    let payment = StoredCoinPayment {
                        address: w.get("address").and_then(Value::as_str).unwrap_or_default().into(),
                        litoshi: w.get("litoshi").and_then(Value::as_str).unwrap_or("0").into(),
                        fee: w.get("fee").and_then(Value::as_str).unwrap_or("0").into(),
                        hex: w.get("hex").and_then(Value::as_str).unwrap_or_default().into(),
                        inputs: w
                            .get("inputs")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
                            .unwrap_or_default(),
                        change: w.get("change").and_then(|c| {
                            Some(StoredCoinChange {
                                vout: c.get("vout")?.as_u64()? as u32,
                                litoshi: c.get("litoshi")?.as_str()?.to_string(),
                            })
                        }),
                        to: None,
                        reference: None,
                        status: if st == "sent" { "sent" } else { "signed" }.into(),
                        confirmed: w.get("confirmed").and_then(Value::as_bool),
                        at: w.get("at").and_then(Value::as_i64).unwrap_or_else(now_ms),
                        attempts: w.get("attempts").and_then(Value::as_u64).unwrap_or(0) as u32,
                        last_error: w.get("lastError").and_then(Value::as_str).map(ToString::to_string),
                        next_retry_at_ms: None,
                    };
                    if let Some(ref ch) = payment.change {
                        let ck = format!("{txid}:{}", ch.vout);
                        state.coins.entry(ck).or_insert_with(|| StoredCoin {
                            litoshi: ch.litoshi.clone(),
                            at: payment.at,
                            source: "change".into(),
                            proven: Some(true),
                            phase: Some(StoredCoinPhase {
                                kind: "movable".into(),
                                height: None,
                                confirmations: None,
                            }),
                            gone_at: None,
                            reference: None,
                            ephemeral_pub: None,
                            legacy_brc42: Some(true),
                        });
                    }
                    state.payments.insert(txid.clone(), payment);
                }
            }
        }
    }
    state.migrated = Some(true);
    true
}

/// One-time `handcash.wltc.v1` -> `handcash.ltc.v1` durable migration (`ltcWallet.ts:81-118`).
pub fn migrate_wltc_if_needed(services: &AppServices, summary: &SessionSummary, state: &mut StoredCoinState) -> bool {
    if state.migrated == Some(true) {
        return false;
    }
    let legacy_key = coin_scoped_key("handcash.wltc.v1", summary);
    let legacy_raw = services.durable.get(&legacy_key);
    if apply_wltc_migration_from_raw(legacy_raw.as_deref(), state) {
        write_coin_state(services, summary, MarketCoin::Ltc, state);
        true
    } else {
        false
    }
}

pub fn read_coin_state(
    services: &AppServices,
    summary: &SessionSummary,
    coin: MarketCoin,
) -> StoredCoinState {
    let Some(base) = coin_storage_base(coin) else {
        return StoredCoinState::default();
    };
    let key = coin_scoped_key(base, summary);
    let mut state = services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<StoredCoinState>(&raw).ok())
        .unwrap_or_default();
    if coin == MarketCoin::Ltc && state.migrated != Some(true) {
        migrate_wltc_if_needed(services, summary, &mut state);
    }
    state
}

pub fn write_coin_state(
    services: &AppServices,
    summary: &SessionSummary,
    coin: MarketCoin,
    state: &StoredCoinState,
) {
    let Some(base) = coin_storage_base(coin) else {
        return;
    };
    let key = coin_scoped_key(base, summary);
    if let Ok(raw) = serde_json::to_string(state) {
        let _ = services.durable.try_set(&key, &raw, false);
    }
}

/// Atomically read-modify-write `StoredCoinState` under the key lock (`HC-S26-03`).
pub fn update_coin_state<F, R>(
    services: &AppServices,
    summary: &SessionSummary,
    coin: MarketCoin,
    f: F,
) -> Result<R, String>
where
    F: FnOnce(&mut StoredCoinState) -> Result<R, String>,
{
    let Some(base) = coin_storage_base(coin) else {
        return Err(format!("unsupported coin store: {:?}", coin));
    };
    let key = coin_scoped_key(base, summary);
    // Pre-read legacy wLTC outside `update_json` so we never re-enter the durable store mutex.
    let legacy_raw = if coin == MarketCoin::Ltc {
        services
            .durable
            .get(&coin_scoped_key("handcash.wltc.v1", summary))
    } else {
        None
    };
    services
        .durable
        .update_json::<StoredCoinState, _, _>(&key, StoredCoinState::default, |state| {
            if coin == MarketCoin::Ltc && state.migrated != Some(true) {
                apply_wltc_migration_from_raw(legacy_raw.as_deref(), state);
            }
            f(state)
        })
}

/// Filter out non-BSV UTXOs already reserved or spent by an active/broadcasting payment (`HC-S23-08`).
pub fn filter_unreserved_coin_utxos(
    services: &AppServices,
    summary: &SessionSummary,
    coin: MarketCoin,
    utxos: Vec<CoinUtxo>,
) -> Vec<CoinUtxo> {
    let state = read_coin_state(services, summary, coin);
    let mut reserved = std::collections::HashSet::<String>::new();
    for p in state.payments.values() {
        if matches!(p.status.as_str(), "failed" | "rejected" | "void") {
            continue;
        }
        for inp in &p.inputs {
            reserved.insert(inp.to_ascii_lowercase());
        }
    }
    utxos
        .into_iter()
        .filter(|u| !reserved.contains(&format!("{}:{}", u.txid.to_ascii_lowercase(), u.vout)))
        .collect()
}

/// Atomically reserve non-BSV UTXOs in `StoredCoinState` BEFORE broadcasting (`HC-S23-08`, `HC-S23-03`).
/// Fails closed if any input was concurrently reserved by another spend or swap.
#[allow(clippy::too_many_arguments)]
pub fn reserve_coin_utxos_pre_broadcast(
    services: &AppServices,
    summary: &SessionSummary,
    coin: MarketCoin,
    tx: &crate::coin_tx::CoinTx,
    local_txid: &str,
    raw_hex: &str,
    recipient: &str,
    amount_units: u64,
    fee: u64,
    change_vout: Option<(u32, u64)>,
    reference: Option<String>,
) -> Result<(), String> {
    let spent_inputs: Vec<String> = tx
        .inputs
        .iter()
        .map(|i| format!("{}:{}", i.txid.to_ascii_lowercase(), i.vout))
        .collect();
    let local_txid = local_txid.to_ascii_lowercase();
    update_coin_state(services, summary, coin, |state| {
        for (existing_txid, p) in &state.payments {
            if existing_txid.eq_ignore_ascii_case(&local_txid)
                || matches!(p.status.as_str(), "failed" | "rejected" | "void")
            {
                continue;
            }
            for inp in &p.inputs {
                let low = inp.to_ascii_lowercase();
                if spent_inputs.iter().any(|s| s == &low) {
                    return Err(format!(
                        "COIN_UTXO_RESERVED: input {low} is already reserved by pending {} transaction {existing_txid}",
                        coin.code()
                    ));
                }
            }
        }
        let change = change_vout.map(|(vout, val)| {
            let ck = format!("{local_txid}:{vout}");
            state.coins.insert(
                ck,
                StoredCoin {
                    litoshi: val.to_string(),
                    at: now_ms(),
                    source: "change".into(),
                    proven: Some(true),
                    phase: Some(StoredCoinPhase {
                        kind: "movable".into(),
                        height: None,
                        confirmations: Some(0),
                    }),
                    gone_at: None,
                    reference: None,
                    ephemeral_pub: None,
                    legacy_brc42: None,
                },
            );
            StoredCoinChange {
                vout,
                litoshi: val.to_string(),
            }
        });
        state.payments.insert(
            local_txid.clone(),
            StoredCoinPayment {
                address: recipient.to_string(),
                litoshi: amount_units.to_string(),
                fee: fee.to_string(),
                hex: raw_hex.to_string(),
                inputs: spent_inputs,
                change,
                to: None,
                reference,
                status: "broadcasting".into(),
                confirmed: None,
                at: now_ms(),
                attempts: 1,
                last_error: None,
                next_retry_at_ms: None,
            },
        );
        Ok(())
    })
}

/// Update a reserved coin payment status after broadcast completes or fails.
pub fn mark_coin_payment_status(
    services: &AppServices,
    summary: &SessionSummary,
    coin: MarketCoin,
    txid: &str,
    status: &str,
    last_error: Option<String>,
) {
    let key_txid = txid.to_ascii_lowercase();
    let _ = update_coin_state(services, summary, coin, |state| {
        if let Some(p) = state.payments.get_mut(&key_txid) {
            p.status = status.to_string();
            p.last_error = last_error;
            if matches!(status, "failed" | "rejected" | "void") {
                if let Some(ref ch) = p.change {
                    state.coins.remove(&format!("{key_txid}:{}", ch.vout));
                }
            }
        }
        Ok(())
    });
}

/// Compute `(spendable, confirming)` units from a `StoredCoinState`.
pub fn compute_coin_balance(state: &StoredCoinState) -> (u64, u64) {
    let mut spent = std::collections::HashSet::<&str>::new();
    for p in state.payments.values() {
        if matches!(p.status.as_str(), "failed" | "rejected" | "void") {
            continue;
        }
        for inp in &p.inputs {
            spent.insert(inp.as_str());
        }
    }
    let mut spendable = 0u64;
    let mut confirming = 0u64;
    for (key, c) in &state.coins {
        if spent.contains(key.as_str()) || c.gone_at.is_some() {
            continue;
        }
        let amt = c.litoshi.parse::<u64>().unwrap_or(0);
        if c.source == "change" || c.source == "claim" || c.proven == Some(true) {
            spendable = spendable.saturating_add(amt);
        } else {
            confirming = confirming.saturating_add(amt);
        }
    }
    (spendable, confirming)
}

// ---------------------------------------------------------------------------
// Live UTXO/balance/history watcher (`src/wallet/coins/coinWallet.ts`)
// ---------------------------------------------------------------------------

/// Sync a single native UTXO coin (`LTC`, `BCH`, `BTC`, `DOGE`) from chain explorers
/// into durable `StoredCoinState` with burial confirmation depth tracking.
pub async fn refresh_coin_wallet(
    services: &AppServices,
    coin: MarketCoin,
    explorer_base: Option<&str>,
) -> Result<StoredCoinState, String> {
    if coin_storage_base(coin).is_none() {
        return Err(format!("Unsupported UTXO coin {:?}", coin));
    }
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let testnet = summary.chain.eq_ignore_ascii_case("test");
    let own_addr = derive_native_coin_address(&root, coin, testnet)?;
    let legacy_addr = derive_legacy_brc42_coin_address(&root, coin, testnet)
        .ok()
        .filter(|addr| !addr.eq_ignore_ascii_case(&own_addr));
    let client = match explorer_base {
        Some(b) => CoinChainClient::with_base_url(b)?,
        None => CoinChainClient::new()?,
    };
    let own_utxos = client.address_utxos(coin, &own_addr).await?;
    let (legacy_utxos, legacy_query_ok) = if let Some(ref laddr) = legacy_addr {
        match client.address_utxos(coin, laddr).await {
            Ok(u) => (u, true),
            Err(_) => (Vec::new(), false),
        }
    } else {
        (Vec::new(), true)
    };
    let tip_height = client.tip_height(coin).await.unwrap_or(0);
    let needed = coin_confirmations(coin);
    // Refresh unconfirmed payment confirmation statuses without holding the store lock across .await.
    const MAX_COIN_REBROADCAST_ATTEMPTS: u32 = 8;
    let now_before_rebroadcast = now_ms();
    let unconfirmed_payments: Vec<(String, String, String, u32, Option<i64>)> =
        read_coin_state(services, &summary, coin)
            .payments
            .iter()
            .filter(|(_, p)| p.confirmed != Some(true))
            .map(|(k, p)| (k.clone(), p.status.clone(), p.hex.clone(), p.attempts, p.next_retry_at_ms))
            .collect();
    let mut confirmed_txids = Vec::<String>::new();
    let mut sent_txids = Vec::<String>::new();
    let mut rebroadcast_errors = Vec::<(String, String)>::new();
    for (txid, status, raw_hex, attempts, next_retry_at_ms) in unconfirmed_payments {
        let retry_due = attempts < MAX_COIN_REBROADCAST_ATTEMPTS
            && next_retry_at_ms.is_none_or(|due| now_before_rebroadcast >= due);
        match client.tx_status(coin, &txid).await {
            Ok(st) if st.confirmed => confirmed_txids.push(txid),
            Ok(_) if status == "broadcasting" => sent_txids.push(txid),
            Ok(_) => {}
            Err(_) if status == "broadcasting" && !raw_hex.is_empty() && retry_due => {
                match client.broadcast(coin, &raw_hex).await {
                    Ok(_) => sent_txids.push(txid),
                    Err(e) => rebroadcast_errors.push((txid, e)),
                }
            }
            Err(_) => {}
        }
    }

    // Abort if the active account changed while awaiting network calls, so we never
    // write stale UTXOs or record events under a mismatched session.
    let still_same_account = services.current_session_summary().is_some_and(|cur| {
        cur.account_index == summary.account_index
            && cur.chain.eq_ignore_ascii_case(&summary.chain)
            && cur.identity_key.eq_ignore_ascii_case(&summary.identity_key)
    });
    if !still_same_account {
        return Err("Active account changed during coin refresh.".into());
    }

    let now = now_ms();
    let mut newly_received = Vec::<(String, u64)>::new();
    let state = update_coin_state(services, &summary, coin, |state| {
        if state.discovered_at.is_none() {
            state.discovered_at = Some(now);
        }
        let mut live_outpoints = std::collections::HashSet::<String>::new();
        let mut combined: Vec<(&CoinUtxo, bool)> = own_utxos.iter().map(|u| (u, false)).collect();
        for u in &legacy_utxos {
            let k = format!("{}:{}", u.txid, u.vout);
            if !own_utxos.iter().any(|o| o.txid == u.txid && o.vout == u.vout) {
                combined.push((u, true));
            } else {
                live_outpoints.insert(k);
            }
        }
        for (u, is_legacy) in combined {
            let key = format!("{}:{}", u.txid, u.vout);
            live_outpoints.insert(key.clone());
            let confs = match u.block_height {
                Some(h) if tip_height >= h && h > 0 => (tip_height - h + 1) as u32,
                _ => 0,
            };
            let buried = confs >= needed;
            let is_new = !state.coins.contains_key(&key);
            let entry = state.coins.entry(key.clone()).or_insert_with(|| StoredCoin {
                litoshi: u.value.to_string(),
                at: now,
                source: "received".into(),
                proven: None,
                phase: None,
                gone_at: None,
                reference: None,
                ephemeral_pub: None,
                legacy_brc42: is_legacy.then_some(true),
            });
            entry.litoshi = u.value.to_string();
            entry.gone_at = None;
            if is_legacy {
                entry.legacy_brc42 = Some(true);
            }
            if entry.source == "change" || entry.source == "claim" || buried {
                entry.proven = Some(true);
                entry.phase = Some(StoredCoinPhase {
                    kind: "movable".into(),
                    height: u.block_height,
                    confirmations: Some(confs),
                });
            } else if confs == 0 {
                entry.phase = Some(StoredCoinPhase {
                    kind: "unconfirmed".into(),
                    height: None,
                    confirmations: Some(0),
                });
            } else {
                entry.phase = Some(StoredCoinPhase {
                    kind: "confirming".into(),
                    height: u.block_height,
                    confirmations: Some(confs),
                });
            }
            if is_new && entry.source == "received" {
                newly_received.push((u.txid.clone(), u.value));
            }
        }

        // Mark coins absent from live UTXO set as gone (skipping stealth coins and unchecked legacy coins).
        let mut spent_by_payment = std::collections::HashSet::<String>::new();
        for p in state.payments.values() {
            for inp in &p.inputs {
                spent_by_payment.insert(inp.clone());
            }
        }
        for (key, c) in state.coins.iter_mut() {
            if c.ephemeral_pub.is_some() {
                continue;
            }
            if c.legacy_brc42 == Some(true) && !legacy_query_ok {
                continue;
            }
            if !live_outpoints.contains(key) && !spent_by_payment.contains(key) {
                if c.gone_at.is_none() && (now - c.at > 60_000 || c.proven == Some(true)) {
                    c.gone_at = Some(now);
                }
            }
        }
        for txid in &confirmed_txids {
            if let Some(p) = state.payments.get_mut(txid) {
                p.confirmed = Some(true);
                p.status = "sent".into();
                p.last_error = None;
                p.next_retry_at_ms = None;
            }
        }
        for txid in &sent_txids {
            if let Some(p) = state.payments.get_mut(txid) {
                p.status = "sent".into();
                p.last_error = None;
                p.next_retry_at_ms = None;
            }
        }
        let rebroadcast_backoff = handcash_net::ExponentialBackoff::new(
            std::time::Duration::from_secs(30),
            std::time::Duration::from_secs(1_800),
            6,
        );
        for (txid, err) in &rebroadcast_errors {
            if let Some(p) = state.payments.get_mut(txid) {
                let prev_attempt = p.attempts;
                p.attempts = p.attempts.saturating_add(1);
                p.last_error = Some(err.clone());
                let delay_ms = rebroadcast_backoff
                    .delay_for_attempt(prev_attempt)
                    .as_millis()
                    .min(i64::MAX as u128) as i64;
                p.next_retry_at_ms = Some(now.saturating_add(delay_ms));
            }
        }
        Ok(state.clone())
    })?;
    for (txid, value) in newly_received {
        let short_tx = if txid.len() > 12 {
            format!("{}…{}", &txid[..6], &txid[txid.len() - 4..])
        } else {
            txid.clone()
        };
        services.record_wallet_event(
            &summary,
            None,
            &format!("{}-receive", coin.as_str()),
            &format!(
                "Received {} {} · On-chain deposit · {}",
                format_coin_units(coin, value as u128),
                coin.code(),
                short_tx
            ),
            None,
        );
    }
    services.bump_patch();
    Ok(state)
}

/// Refresh all held/supported non-BSV coins (LTC, BCH, BTC, DOGE, Arc USD).
pub async fn refresh_all_coin_wallets(services: &AppServices) {
    if services.is_network_disabled() || services.current_session_summary().is_none() {
        return;
    }
    for coin in BRC213_CHAINS {
        let _ = refresh_coin_wallet(services, coin, None).await;
    }
    let _ = crate::arc_usd::refresh_arc_usd_balance(services, None).await;
    let _ = poll_coin_payment_box(services, None).await;
}

// ---------------------------------------------------------------------------
// Real multi-coin send + BRC-213 §7 coin-payment notices
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendCoinOutcome {
    pub chain: String,
    pub txid: String,
    pub amount: String,
    pub fee: String,
    pub status: String,
    pub raw_tx: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// Send a native UTXO coin (`LTC`, `BCH`, `BTC`, `DOGE`) using `CoinChainClient`
/// and `coin_tx::build_and_sign_coin_tx`, persisting the payment and change output
/// in durable `StoredCoinState` and optionally notifying a BRC-213 §7 identity recipient.
pub async fn send_coin_payment_async(
    services: &AppServices,
    coin: MarketCoin,
    recipient_address: &str,
    amount_units: u64,
    recipient_identity_key: Option<&str>,
    reference: Option<&str>,
    origin: Option<&str>,
    explorer_base: Option<&str>,
) -> Result<SendCoinOutcome, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    if coin_storage_base(coin).is_none() {
        return Err(format!("COIN_UNSUPPORTED_CHAIN: Unsupported coin {:?}", coin));
    }
    if amount_units == 0 {
        return Err(format!("INVALID_PARAM: Amount must be greater than 0 {}.", coin.code()));
    }
    let normalized_addr = validate_coin_address(coin, recipient_address)?;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let testnet = summary.chain.eq_ignore_ascii_case("test");
    let own_addr = derive_native_coin_address(&root, coin, testnet)?;
    if normalized_addr.eq_ignore_ascii_case(&own_addr) {
        return Err("COIN_OWN_ADDRESS: That is this wallet's own coin address.".into());
    }
    let client = match explorer_base {
        Some(b) => CoinChainClient::with_base_url(b)?,
        None => CoinChainClient::new()?,
    };
    let raw_utxos: Vec<CoinUtxo> = client.address_utxos(coin, &own_addr).await?;
    let unreserved = filter_unreserved_coin_utxos(services, &summary, coin, raw_utxos);
    let own_script = address_to_coin_locking_script(coin, &own_addr)?;
    let std_utxos = client
        .verify_utxos_from_prev_txs(coin, &own_script, &unreserved)
        .await?;
    let std_key = derive_coin_private_key(&root, coin)?;
    let mut keyed_utxos: Vec<(CoinUtxo, SecretKeyBytes)> = std_utxos
        .into_iter()
        .map(|u| (u, std_key.clone()))
        .collect();
    // Include read-only pre-migration legacy BRC-42 UTXOs so pre-migration funds remain seamlessly spendable.
    if let Ok(legacy_addr) = derive_legacy_brc42_coin_address(&root, coin, testnet) {
        if !legacy_addr.eq_ignore_ascii_case(&own_addr) {
            if let Ok(raw_legacy) = client.address_utxos(coin, &legacy_addr).await {
                let unreserved_legacy =
                    filter_unreserved_coin_utxos(services, &summary, coin, raw_legacy);
                if !unreserved_legacy.is_empty() {
                    if let (Ok(legacy_script), Ok(legacy_key)) = (
                        address_to_coin_locking_script(coin, &legacy_addr),
                        derive_legacy_brc42_coin_private_key(&root, coin),
                    ) {
                        if let Ok(verified_legacy) = client
                            .verify_utxos_from_prev_txs(coin, &legacy_script, &unreserved_legacy)
                            .await
                        {
                            for u in verified_legacy {
                                if !keyed_utxos
                                    .iter()
                                    .any(|(existing, _)| existing.txid == u.txid && existing.vout == u.vout)
                                {
                                    keyed_utxos.push((u, legacy_key.clone()));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let dest_script = address_to_coin_locking_script(coin, &normalized_addr)?;
    let fee_rate = client.fee_rate(coin).await;
    let (tx, raw_hex, local_txid, fee) = build_and_sign_coin_tx_with_input_keys(
        coin,
        &keyed_utxos,
        &own_script,
        &[(dest_script, amount_units)],
        fee_rate,
    )?;
    let change_vout = (tx.outputs.len() > 1).then(|| (1u32, tx.outputs[1].value));
    reserve_coin_utxos_pre_broadcast(
        services,
        &summary,
        coin,
        &tx,
        &local_txid,
        &raw_hex,
        &normalized_addr,
        amount_units,
        fee,
        change_vout,
        reference.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
    )?;
    if let Err(err) = client.broadcast(coin, &raw_hex).await {
        mark_coin_payment_status(services, &summary, coin, &local_txid, "failed", Some(err.clone()));
        return Err(err);
    }
    // Always record locally computed txid rather than explorer-returned txid (`HC-S26-02`).
    let final_txid = local_txid;

    // Persist payment and change output to durable CoinState.
    let mut state = read_coin_state(services, &summary, coin);
    let spent_inputs: Vec<String> = tx
        .inputs
        .iter()
        .map(|i| format!("{}:{}", i.txid, i.vout))
        .collect();
    let change = if tx.outputs.len() > 1 {
        let ch_val = tx.outputs[1].value;
        let ch_key = format!("{final_txid}:1");
        state.coins.insert(
            ch_key,
            StoredCoin {
                litoshi: ch_val.to_string(),
                at: now_ms(),
                source: "change".into(),
                proven: Some(true),
                phase: Some(StoredCoinPhase {
                    kind: "movable".into(),
                    height: None,
                    confirmations: Some(0),
                }),
                gone_at: None,
                reference: None,
                ephemeral_pub: None,
                legacy_brc42: None,
            },
        );
        Some(StoredCoinChange {
            vout: 1,
            litoshi: ch_val.to_string(),
        })
    } else {
        None
    };
    let clean_ref = reference
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(ToString::to_string);
    let mut to_meta = None;
    if let Some(peer_ik) = recipient_identity_key.map(str::trim).filter(|s| s.len() == 66) {
        let notice_body = json!({
            "v": 1,
            "type": "coin-payment",
            "chain": coin.as_str(),
            "txid": final_txid,
            "vout": 0,
            "amount": amount_units.to_string(),
            "reference": clean_ref,
            "rawTx": raw_hex,
        })
        .to_string();
        crate::messagebox::upsert_asset_notice(
            services,
            &summary.chain,
            &summary.identity_key,
            crate::messagebox::StoredAssetNotice {
                txid: final_txid.to_ascii_lowercase(),
                kind: "coin".into(),
                box_name: COIN_PAYMENT_BOX.into(),
                recipient_identity_key: peer_ik.to_ascii_lowercase(),
                messagebox: None,
                label: format!("{} {}", format_coin_units(coin, amount_units as u128), coin.code()),
                status: "pending".into(),
                created_at_ms: now_ms(),
                delivered_at_ms: None,
                recipient_acked_at_ms: None,
                attempts: 0,
                next_retry_at_ms: None,
                last_error: None,
                auto_resent_after_delivery: false,
                wire_body: Some(notice_body.clone()),
            },
        );
        let notified = if let Ok(sealed) = seal_peer_message(&root, peer_ik, &notice_body) {
            let base = default_messagebox_base(services);
            if let Ok(http) = crate::native_services::shared_http_client() {
                send_message(http, &base, &root, peer_ik, COIN_PAYMENT_BOX, &sealed).await
            } else {
                false
            }
        } else {
            false
        };
        if notified {
            crate::messagebox::record_asset_notice_delivered(
                services,
                &summary.chain,
                &summary.identity_key,
                &final_txid,
                false,
            );
        } else {
            let _ = crate::messagebox::record_asset_notice_failure(
                services,
                &summary.chain,
                &summary.identity_key,
                &final_txid,
                "messagebox delivery failed",
                now_ms(),
            );
        }
        to_meta = Some(StoredCoinPaymentTo {
            identity_key: peer_ik.to_ascii_lowercase(),
            key_id: "1".into(),
            vout: 0,
            notified,
        });
    }
    let payment_rec = StoredCoinPayment {
        address: normalized_addr.clone(),
        litoshi: amount_units.to_string(),
        fee: fee.to_string(),
        hex: raw_hex.clone(),
        inputs: spent_inputs,
        change: change.clone(),
        to: to_meta,
        reference: clean_ref.clone(),
        status: "sent".into(),
        confirmed: None,
        at: now_ms(),
        attempts: 1,
        last_error: None,
        next_retry_at_ms: None,
    };
    let change_coin = change.as_ref().map(|ch| {
        (
            format!("{final_txid}:{}", ch.vout),
            StoredCoin {
                litoshi: ch.litoshi.clone(),
                at: now_ms(),
                source: "change".into(),
                proven: Some(true),
                phase: Some(StoredCoinPhase {
                    kind: "movable".into(),
                    height: None,
                    confirmations: Some(0),
                }),
                gone_at: None,
                reference: None,
                ephemeral_pub: None,
                legacy_brc42: None,
            },
        )
    });
    let _ = update_coin_state(services, &summary, coin, |latest| {
        if let Some((ck, cv)) = change_coin {
            latest.coins.insert(ck, cv);
        }
        latest.payments.insert(final_txid.clone(), payment_rec);
        Ok(())
    });
    services.record_wallet_event(
        &summary,
        origin,
        &format!("{}-send", coin.as_str()),
        &format!(
            "{} {} to {normalized_addr} · {} {} network fee",
            format_coin_units(coin, amount_units as u128),
            coin.code(),
            format_coin_units(coin, fee as u128),
            coin.code()
        ),
        Some(&final_txid),
    );
    services.bump_patch();
    Ok(SendCoinOutcome {
        chain: coin.as_str().into(),
        txid: final_txid,
        amount: amount_units.to_string(),
        fee: fee.to_string(),
        status: "sent".into(),
        raw_tx: raw_hex,
        reference: clean_ref,
    })
}

/// Poll BRC-213 §7 `coin-payment` messagebox notices, record any reference metadata
/// on received coin outputs, and acknowledge processed notices.
pub async fn poll_coin_payment_box(
    services: &AppServices,
    messagebox_base_override: Option<&str>,
) -> Result<usize, String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Wallet is locked.".to_string())?;
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let base = messagebox_base_override
        .map(ToString::to_string)
        .unwrap_or_else(|| default_messagebox_base(services));
    let http = crate::native_services::shared_http_client()?;
    let msgs = list_messages(http, &base, &root, COIN_PAYMENT_BOX)
        .await
        .ok_or_else(|| "Failed to list coin-payment inbox".to_string())?;
    if msgs.is_empty() {
        return Ok(0);
    }
    let mut ack_ids = Vec::new();
    let mut processed = 0usize;
    for m in msgs {
        let Some(body_str) = m.get("body").and_then(Value::as_str) else {
            continue;
        };
        let msg_id = m
            .get("messageId")
            .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
            .unwrap_or_default();
        let plain = open_peer_message(&root, body_str, None).unwrap_or_else(|| body_str.to_string());
        let Ok(v) = serde_json::from_str::<Value>(&plain) else {
            continue;
        };
        let Ok(coin) = parse_brc213_chain(v.get("chain").and_then(Value::as_str)) else {
            continue;
        };
        let Some(txid) = v.get("txid").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let vout = v.get("vout").and_then(Value::as_u64).unwrap_or(0) as u32;
        let amount = v
            .get("amount")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string();
        let reference = v
            .get("reference")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.len() <= 128);
        let ephemeral_pub = v
            .get("ephemeralPub")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| {
                decode_hex(s)
                    .ok()
                    .and_then(|b| <[u8; 33]>::try_from(b).ok())
                    .is_some_and(|arr| recover_coin_stealth_key(&root, coin, &arr, None).is_ok())
            });
        let key = format!("{}:{vout}", txid.to_ascii_lowercase());
        let _ = update_coin_state(services, &summary, coin, |state| {
            let entry = state.coins.entry(key).or_insert_with(|| StoredCoin {
                litoshi: amount,
                at: now_ms(),
                source: "received".into(),
                proven: None,
                phase: Some(StoredCoinPhase {
                    kind: "unconfirmed".into(),
                    height: None,
                    confirmations: Some(0),
                }),
                gone_at: None,
                reference: None,
                ephemeral_pub: None,
                legacy_brc42: None,
            });
            if reference.is_some() {
                entry.reference = reference;
            }
            if ephemeral_pub.is_some() {
                entry.ephemeral_pub = ephemeral_pub;
            }
            Ok(())
        });
        let sender_opt = m
            .get("sender")
            .and_then(Value::as_str)
            .or_else(|| m.get("identityKey").and_then(Value::as_str))
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 66);
        if let Some(ref sender_ik) = sender_opt {
            let _ = crate::messagebox::send_delivery_receipt(services, &root, sender_ik, txid, "coin").await;
        }
        if !msg_id.is_empty() {
            ack_ids.push(msg_id);
        }
        processed += 1;
    }
    if !ack_ids.is_empty() {
        acknowledge_messages(&http, &base, &root, COIN_PAYMENT_BOX, &ack_ids).await;
        services.bump_patch();
    }
    Ok(processed)
}

// ---------------------------------------------------------------------------
// BRC-213 §9 bridge response shapes + legacy LTC aliases (`coinMethods.ts`)
// ---------------------------------------------------------------------------

pub fn get_coin_address_payload(services: &AppServices, coin: MarketCoin) -> Result<Value, String> {
    let address = services.derive_account_coin_address(coin)?;
    Ok(json!({
        "chain": coin.as_str(),
        "address": address,
        "decimals": coin.decimals(),
        "minConfirmations": coin_confirmations(coin),
    }))
}

pub fn get_ltc_deposit_address_payload(services: &AppServices) -> Result<Value, String> {
    let address = services.derive_account_coin_address(MarketCoin::Ltc)?;
    Ok(json!({
        "address": address,
        "decimals": MarketCoin::Ltc.decimals(),
        "minConfirmations": coin_confirmations(MarketCoin::Ltc),
    }))
}

pub fn list_coins_payload(
    services: &AppServices,
    _summary: &SessionSummary,
    coin: MarketCoin,
    state: &StoredCoinState,
) -> Result<Value, String> {
    let address = services.derive_account_coin_address(coin)?;
    let needed = coin_confirmations(coin);
    let (spendable, confirming) = compute_coin_balance(state);
    let mut spent_keys = std::collections::HashSet::<&str>::new();
    for p in state.payments.values() {
        if matches!(p.status.as_str(), "failed" | "rejected" | "void") {
            continue;
        }
        for inp in &p.inputs {
            spent_keys.insert(inp.as_str());
        }
    }
    let coins: Vec<Value> = state
        .coins
        .iter()
        .filter_map(|(key, c)| {
            let (txid, vout_s) = key.split_once(':')?;
            let vout: u32 = vout_s.parse().ok()?;
            let phase_kind = c.phase.as_ref().map(|p| p.kind.as_str()).unwrap_or_else(|| {
                if c.proven == Some(true) || c.source == "change" || c.source == "claim" {
                    "movable"
                } else {
                    "unconfirmed"
                }
            });
            let state_str = if phase_kind == "movable" { "spendable" } else { phase_kind };
            let source_str = if c.source == "claim" { "change" } else { c.source.as_str() };
            let mut obj = json!({
                "txid": txid,
                "vout": vout,
                "amount": c.litoshi,
                "source": source_str,
                "state": state_str,
                "needed": needed,
                "spent": spent_keys.contains(key.as_str()) || c.gone_at.is_some(),
            });
            if state_str != "spendable" && source_str == "received" {
                obj["confirmations"] = json!(c.phase.as_ref().and_then(|p| p.confirmations).unwrap_or(0));
            }
            if let Some(ref r) = c.reference {
                obj["reference"] = json!(r);
            }
            Some(obj)
        })
        .collect();
    let payments: Vec<Value> = state
        .payments
        .iter()
        .map(|(txid, p)| {
            let mut obj = json!({
                "txid": txid,
                "address": p.address,
                "amount": p.litoshi,
                "fee": p.fee,
                "status": p.status,
                "confirmed": p.confirmed == Some(true),
            });
            if let Some(ref err) = p.last_error {
                obj["lastError"] = json!(err);
            }
            if let Some(ref to) = p.to {
                obj["to"] = json!({
                    "identityKey": to.identity_key,
                    "notified": to.notified,
                });
            }
            if let Some(ref r) = p.reference {
                obj["reference"] = json!(r);
            }
            obj
        })
        .collect();
    Ok(json!({
        "chain": coin.as_str(),
        "address": address,
        "spendable": spendable.to_string(),
        "confirming": confirming.to_string(),
        "coins": coins,
        "payments": payments,
    }))
}

/// Legacy `listLtcDeposits` response shape (`src/wallet/ltc/ltcWallet.ts::listLtcForApp`).
pub fn list_ltc_deposits_payload(
    services: &AppServices,
    summary: &SessionSummary,
    state: &StoredCoinState,
) -> Result<Value, String> {
    let list = list_coins_payload(services, summary, MarketCoin::Ltc, state)?;
    let deposits: Vec<Value> = list["coins"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut c| {
            let amt = c["amount"].clone();
            c["litoshi"] = amt;
            c
        })
        .collect();
    let withdrawals: Vec<Value> = list["payments"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut p| {
            let txid = p["txid"].clone();
            let amt = p["amount"].clone();
            p["ltcTxid"] = txid;
            p["litoshi"] = amt;
            p
        })
        .collect();
    Ok(json!({
        "address": list["address"],
        "spendable": list["spendable"],
        "confirming": list["confirming"],
        "deposits": deposits,
        "withdrawals": withdrawals,
    }))
}

// ---------------------------------------------------------------------------
// BRC-214 `listAssetProfiles` (`src/wallet/assetProfiles.ts`)
// ---------------------------------------------------------------------------

pub fn list_asset_profiles_payload(services: &AppServices) -> Value {
    let arc_lab = services.lab_enabled(LabFeature::ArcUsdc);
    let mut profiles = vec![json!({
        "id": "bsv",
        "scope": "payment",
        "spec": ["BRC-100"],
    })];
    for coin in BRC213_CHAINS {
        profiles.push(json!({
            "id": format!("coin:{}", coin.as_str()),
            "scope": "payment",
            "spec": ["BRC-213"],
            "chain": coin.as_str(),
            "decimals": coin.decimals(),
            "minConfirmations": coin_confirmations(coin),
            "methods": ["getCoinAddress", "listCoins", "sendCoins"],
        }));
    }
    let mut arc_methods = vec!["getArcUsdAddress", "listArcUsd", "sendArcUsd"];
    let mut arc_spec = vec!["arc-usd"];
    let mut arc_profile = json!({
        "id": "arc-usd",
        "scope": "payment",
        "spec": arc_spec,
        "chain": "arc",
        "decimals": crate::arc_usd::ARC_USDC_DECIMALS,
        "minConfirmations": 1,
        "methods": arc_methods,
        "spendLabel": "USDC",
    });
    if arc_lab {
        arc_methods.extend_from_slice(&[
            "planArcUsdcFractionalize",
            "planArcUsdcRedeem",
            "executeArcUsdcFractionalize",
            "executeArcUsdcRedeem",
            "listArcUsdcWrapClaims",
            "getArcUsdcWrapSpendable",
        ]);
        arc_spec.push("lab:arcUsdc");
        arc_profile["methods"] = json!(arc_methods);
        arc_profile["spec"] = json!(arc_spec);
        arc_profile["experimental"] = json!(true);
        arc_profile["spendLabel"] = json!("USDC (wrap lab on)");
    }
    profiles.push(arc_profile);
    profiles.push(json!({
        "id": "1sat",
        "scope": "per-action",
        "spec": ["BRC-147", "BRC-150", "BRC-165"],
        "basket": "p 1sat",
        "spendLabel": "p 1sat input id",
    }));
    profiles.push(json!({
        "id": "bntft",
        "scope": "per-action",
        "spec": ["BRC-251", "BRC-255"],
        "basket": "p bntft",
        "bnt": true,
    }));
    profiles.push(json!({
        "id": "bntnft",
        "scope": "per-action",
        "spec": ["BRC-255"],
        "basket": "p bntnft",
        "bnt": true,
    }));
    profiles.push(json!({
        "id": "iptft",
        "scope": "per-action",
        "spec": ["BRC-253"],
        "basket": "p iptft",
        "bnt": false,
    }));
    profiles.push(json!({
        "id": "iptnft",
        "scope": "per-action",
        "spec": ["BRC-253"],
        "basket": "p iptnft",
        "bnt": false,
    }));
    json!({ "profiles": profiles })
}

/// Cross-coin USD spend estimate in cents (or BSV satoshis equivalent) for shared
/// app spending budgets (`src/wallet/coins/budget.ts`).
pub fn coin_spend_sats_equivalent(services: &AppServices, coin: MarketCoin, units: u128) -> Option<u64> {
    if coin == MarketCoin::Bsv {
        return Some(units.min(u64::MAX as u128) as u64);
    }
    let board = services.current_market_board();
    let bsv_usd = board.price_usd(MarketCoin::Bsv).filter(|p| *p > 0.0)?;
    let coin_usd = if coin == MarketCoin::ArcUsd {
        1.0
    } else {
        board.price_usd(coin).filter(|p| *p > 0.0)?
    };
    let whole = (units as f64) / 10f64.powi(coin.decimals() as i32);
    let usd_value = whole * coin_usd;
    let bsv_equiv = usd_value / bsv_usd;
    Some((bsv_equiv * 100_000_000.0).ceil().max(1.0) as u64)
}

// ---------------------------------------------------------------------------
// Rotating non-identity BSV receive addresses (`src/wallet/bsvReceiveAddress.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BsvReceiveState {
    next_index: u32,
    issued_count: u32,
}

fn bsv_receive_state_key(summary: &SessionSummary) -> String {
    format!(
        "{BSV_RECEIVE_STORAGE_BASE}:{}:{}",
        summary.chain,
        summary.identity_key.trim().to_ascii_lowercase()
    )
}

fn read_bsv_receive_state(services: &AppServices, summary: &SessionSummary) -> BsvReceiveState {
    let key = bsv_receive_state_key(summary);
    let parsed = services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<BsvReceiveState>(&raw).ok());
    match parsed {
        Some(st) => BsvReceiveState {
            next_index: st.next_index,
            issued_count: st.issued_count.max(st.next_index + 1),
        },
        None => BsvReceiveState {
            next_index: 0,
            issued_count: 1,
        },
    }
}

pub fn derive_bsv_receive_key(root: &SecretKeyBytes, index: u32) -> Result<SecretKeyBytes, String> {
    let deriver = KeyDeriver::new(root.clone());
    deriver
        .derive_private_key(
            BSV_RECEIVE_PROTOCOL,
            &index.to_string(),
            Counterparty::parse(Some("self"), true),
        )
        .map_err(|e| format!("BSV receive key derivation failed: {e}"))
}

pub fn derive_bsv_receive_address(root: &SecretKeyBytes, index: u32, testnet: bool) -> Result<String, String> {
    let child = derive_bsv_receive_key(root, index)?;
    let addr = child
        .p2pkh_address(testnet)
        .map_err(|e| format!("BSV receive address failed: {e}"))?;
    let root_addr = root
        .p2pkh_address(testnet)
        .map_err(|e| format!("BSV root address failed: {e}"))?;
    if addr == root_addr {
        return Err("Derived BSV receive address unexpectedly matched root identity address".into());
    }
    Ok(addr)
}

/// Return the current rotating non-identity BSV receive address (`index`, `address`).
pub fn current_bsv_receive_address(services: &AppServices) -> Result<(String, u32), String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let key = bsv_receive_state_key(&summary);
    let st = services
        .durable
        .update_json::<BsvReceiveState, _, _>(&key, || BsvReceiveState {
            next_index: 0,
            issued_count: 1,
        }, |st| {
            let needed_count = st.issued_count.max(st.next_index + 1);
            if needed_count != st.issued_count {
                st.issued_count = needed_count;
            }
            Ok(st.clone())
        })?;
    let testnet = summary.chain.eq_ignore_ascii_case("test");
    let addr = derive_bsv_receive_address(&root, st.next_index, testnet)?;
    Ok((addr, st.next_index))
}

/// Advance to the next fresh non-identity BSV receive address.
pub fn rotate_bsv_receive_address(services: &AppServices) -> Result<(String, u32), String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let key = bsv_receive_state_key(&summary);
    let st = services
        .durable
        .update_json::<BsvReceiveState, _, _>(&key, || BsvReceiveState {
            next_index: 0,
            issued_count: 1,
        }, |st| {
            st.next_index = st.next_index.saturating_add(1);
            st.issued_count = st.issued_count.max(st.next_index + 1);
            Ok(st.clone())
        })?;
    let testnet = summary.chain.eq_ignore_ascii_case("test");
    let addr = derive_bsv_receive_address(&root, st.next_index, testnet)?;
    services.bump_patch();
    Ok((addr, st.next_index))
}

/// List all issued rotating BSV receive addresses (plus optional gap lookahead) for sweeping.
pub fn list_issued_bsv_receive_addresses(
    services: &AppServices,
    lookahead: u32,
) -> Result<Vec<(u32, String, SecretKeyBytes)>, String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let st = read_bsv_receive_state(services, &summary);
    let total = st.issued_count.max(1).saturating_add(lookahead);
    let testnet = summary.chain.eq_ignore_ascii_case("test");
    let mut out = Vec::with_capacity(total as usize);
    for idx in 0..total {
        let key = derive_bsv_receive_key(&root, idx)?;
        let addr = key
            .p2pkh_address(testnet)
            .map_err(|e| format!("BSV receive address failed: {e}"))?;
        out.push((idx, addr, key));
    }
    Ok(out)
}

/// Unused helper reference so encode_hex stays cleanly imported for future SPV proofs.
#[allow(dead_code)]
fn _spv_hex(bytes: &[u8]) -> String {
    encode_hex(bytes)
}

/// Summary of a pre-migration legacy BRC-42 coin address (read-only sweep recovery).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyCoinSweepSummary {
    pub coin: String,
    pub legacy_address: String,
    pub standard_address: String,
    pub total_units: u64,
    pub utxo_count: usize,
}

/// Inspect read-only balance sitting on the pre-migration legacy BRC-42 address for a UTXO coin.
pub async fn inspect_legacy_brc42_coin_balance_async(
    services: &AppServices,
    coin: MarketCoin,
    explorer_base: Option<&str>,
) -> Result<LegacyCoinSweepSummary, String> {
    if services.is_network_disabled() && explorer_base.is_none() {
        return Err("Network access is disabled.".into());
    }
    if coin_storage_base(coin).is_none() {
        return Err(format!("COIN_UNSUPPORTED_CHAIN: Unsupported coin {:?}", coin));
    }
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let testnet = summary.chain.eq_ignore_ascii_case("test");
    let legacy_address = derive_legacy_brc42_coin_address(&root, coin, testnet)?;
    let standard_address = derive_native_coin_address(&root, coin, testnet)?;
    let client = match explorer_base {
        Some(b) => CoinChainClient::with_base_url(b)?,
        None => CoinChainClient::new()?,
    };
    let utxos = client.address_utxos(coin, &legacy_address).await?;
    let total_units = utxos.iter().fold(0u64, |a, u| a.saturating_add(u.value));
    Ok(LegacyCoinSweepSummary {
        coin: coin.as_str().into(),
        legacy_address,
        standard_address,
        total_units,
        utxo_count: utxos.len(),
    })
}

/// Sweep every UTXO from the pre-migration legacy BRC-42 address into the wallet's standard
/// BIP-44/84 address so pre-migration funds remain 100% recoverable.
pub async fn sweep_legacy_brc42_coin_async(
    services: &AppServices,
    coin: MarketCoin,
    explorer_base: Option<&str>,
) -> Result<SendCoinOutcome, String> {
    if services.is_network_disabled() && explorer_base.is_none() {
        return Err("Network access is disabled.".into());
    }
    if coin_storage_base(coin).is_none() {
        return Err(format!("COIN_UNSUPPORTED_CHAIN: Unsupported coin {:?}", coin));
    }
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let testnet = summary.chain.eq_ignore_ascii_case("test");
    let legacy_address = derive_legacy_brc42_coin_address(&root, coin, testnet)?;
    let standard_address = derive_native_coin_address(&root, coin, testnet)?;
    let legacy_key = derive_legacy_brc42_coin_private_key(&root, coin)?;
    let dest_script = address_to_coin_locking_script(coin, &standard_address)?;
    let client = match explorer_base {
        Some(b) => CoinChainClient::with_base_url(b)?,
        None => CoinChainClient::new()?,
    };
    let raw_utxos = client.address_utxos(coin, &legacy_address).await?;
    let legacy_script = address_to_coin_locking_script(coin, &legacy_address)?;
    let utxos = client
        .verify_utxos_from_prev_txs(coin, &legacy_script, &raw_utxos)
        .await?;
    let fee_rate = client.fee_rate(coin).await;
    let (_tx, raw_hex, local_txid, swept_units, fee) =
        build_and_sign_sweep_coin_tx(coin, &legacy_key, &utxos, &dest_script, fee_rate)?;
    let _ = client.broadcast(coin, &raw_hex).await?;
    // Always record locally computed txid rather than explorer-returned txid (`HC-S26-02`).
    let final_txid = local_txid;
    Ok(SendCoinOutcome {
        chain: coin.as_str().into(),
        txid: final_txid,
        amount: swept_units.to_string(),
        fee: fee.to_string(),
        status: "sent".into(),
        raw_tx: raw_hex,
        reference: Some(format!("legacy-brc42-sweep:{standard_address}")),
    })
}

/// Return the current account's 2013/2014 Ephemeral Stealth meta-address `(scanPub, spendPub)`
/// for a UTXO coin (`BTC`, `LTC`, `BCH`, `DOGE`) to advertise on a `$handle` (zero BRC-42).
pub fn own_coin_stealth_meta_payload(
    services: &AppServices,
    coin: MarketCoin,
) -> Result<Value, String> {
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let meta = derive_coin_stealth_keys(&root, coin)?.meta_address().map_err(|e| e.to_string())?;
    Ok(json!({
        "chain": coin.as_str(),
        "scanPub": meta.scan_pub_hex,
        "spendPub": meta.spend_pub_hex,
    }))
}

/// Sender helper: derive an unlinkable one-time native coin address + `ephemeralPub` from a
/// receiver's published stealth meta-address (zero BRC-42).
pub fn derive_coin_stealth_send_target(
    coin: MarketCoin,
    scan_pub_hex: &str,
    spend_pub_hex: &str,
    testnet: bool,
) -> Result<(String, String), String> {
    let scan: [u8; 33] = decode_hex(scan_pub_hex.trim())
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "invalid scanPub length".to_string())?;
    let spend: [u8; 33] = decode_hex(spend_pub_hex.trim())
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "invalid spendPub length".to_string())?;
    let meta = handcash_primitives::standard_hd::StealthMetaAddress::from_bytes(scan, spend)
        .map_err(|e| e.to_string())?;
    let (addr, out) = derive_coin_stealth_address(&meta, coin, testnet)?;
    Ok((addr, out.ephemeral_pub_hex()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_svc(tag: &str) -> (std::sync::Arc<AppServices>, SessionSummary) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-coin-wallet-{tag}-{nanos}"));
        let svc = AppServices::open_in(dir, false).unwrap();
        let (summary, _) = svc.create_vault("alice", "supersecret123", "main").unwrap();
        (svc, summary)
    }

    #[test]
    fn migrates_legacy_wltc_record_once_to_native_ltc() {
        let (svc, summary) = temp_svc("wltc");
        let wltc_key = coin_scoped_key("handcash.wltc.v1", &summary);
        let legacy = json!({
            "deposits": {
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:0": {
                    "litoshi": "250000",
                    "status": "credited",
                    "at": 1700000000000i64,
                    "proven": true
                }
            },
            "withdrawals": {}
        });
        assert!(svc.durable.set(&wltc_key, &legacy.to_string(), false));
        let st = read_coin_state(&svc, &summary, MarketCoin::Ltc);
        assert_eq!(st.migrated, Some(true));
        assert_eq!(compute_coin_balance(&st), (250_000, 0));
        let payload = list_ltc_deposits_payload(&svc, &summary, &st).unwrap();
        assert_eq!(payload["spendable"].as_str(), Some("250000"));
        assert_eq!(payload["deposits"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn rotating_bsv_receive_addresses_never_match_root_and_advance() {
        let (svc, summary) = temp_svc("bsvrot");
        let (addr0, idx0) = current_bsv_receive_address(&svc).unwrap();
        assert_eq!(idx0, 0);
        assert_ne!(addr0, summary.address);
        let (addr1, idx1) = rotate_bsv_receive_address(&svc).unwrap();
        assert_eq!(idx1, 1);
        assert_ne!(addr1, addr0);
        assert_ne!(addr1, summary.address);
        let issued = list_issued_bsv_receive_addresses(&svc, 2).unwrap();
        assert_eq!(issued.len(), 4);
        assert_eq!(issued[0].1, addr0);
        assert_eq!(issued[1].1, addr1);
    }

    #[test]
    fn asset_profiles_toggle_arc_usdc_lab_methods() {
        let (svc, _) = temp_svc("profiles");
        let p0 = list_asset_profiles_payload(&svc);
        let arc0 = p0["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "arc-usd")
            .unwrap();
        assert_eq!(arc0["methods"].as_array().unwrap().len(), 3);
        svc.set_lab_enabled(LabFeature::ArcUsdc, true);
        let p1 = list_asset_profiles_payload(&svc);
        let arc1 = p1["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "arc-usd")
            .unwrap();
        assert_eq!(arc1["methods"].as_array().unwrap().len(), 9);
        assert_eq!(arc1["experimental"], json!(true));
    }

    #[test]
    fn legacy_brc42_sweep_and_ephemeral_stealth_work_across_utxo_coins() {
        let (svc, _) = temp_svc("stealthsweep");
        let root = svc.active_root_secret().unwrap();
        for coin in BRC213_CHAINS {
            // 1. Legacy BRC-42 address differs from standard BIP-44/84 address and builds a valid sweep tx.
            let legacy_addr = derive_legacy_brc42_coin_address(&root, coin, false).unwrap();
            let std_addr = derive_native_coin_address(&root, coin, false).unwrap();
            assert_ne!(legacy_addr, std_addr);
            let legacy_key = derive_legacy_brc42_coin_private_key(&root, coin).unwrap();
            let dest_script = address_to_coin_locking_script(coin, &std_addr).unwrap();
            let utxos = vec![CoinUtxo {
                txid: "22".repeat(32),
                vout: 0,
                value: 10_000_000,
                confirmed: true,
                block_height: Some(100),
            }];
            let (tx, raw_hex, txid, swept, fee) =
                build_and_sign_sweep_coin_tx(coin, &legacy_key, &utxos, &dest_script, 2.0).unwrap();
            assert_eq!(tx.outputs.len(), 1);
            assert_eq!(tx.outputs[0].script_pub_key, dest_script);
            assert_eq!(swept + fee, 10_000_000);
            assert_eq!(txid.len(), 64);
            assert!(!raw_hex.is_empty());

            // 2. 2013/2014 Ephemeral Stealth address roundtrips sender -> receiver spending key.
            let meta = own_coin_stealth_meta_payload(&svc, coin).unwrap();
            let (one_time_addr, eph_hex) = derive_coin_stealth_send_target(
                coin,
                meta["scanPub"].as_str().unwrap(),
                meta["spendPub"].as_str().unwrap(),
                false,
            )
            .unwrap();
            assert_ne!(one_time_addr, std_addr);
            let eph_arr: [u8; 33] = decode_hex(&eph_hex).unwrap().try_into().unwrap();
            let spend_key = recover_coin_stealth_key(&root, coin, &eph_arr, None).unwrap();
            let spend_script = address_to_coin_locking_script(coin, &one_time_addr).unwrap();
            let (_stx, _shex, _stxid, _sswept, _sfee) =
                build_and_sign_sweep_coin_tx(coin, &spend_key, &utxos, &dest_script, 2.0).unwrap();
            assert!(!spend_script.is_empty());
        }
    }

    #[test]
    fn refresh_coin_wallet_discovers_and_preserves_legacy_brc42_ltc_alongside_bip84() {
        let (svc, summary) = temp_svc("legacyltc");
        let root = svc.active_root_secret().unwrap();
        let legacy_addr = derive_legacy_brc42_coin_address(&root, MarketCoin::Ltc, false).unwrap();
        let std_addr = derive_native_coin_address(&root, MarketCoin::Ltc, false).unwrap();
        assert_ne!(legacy_addr, std_addr);

        let legacy_txid = "42".repeat(32);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let legacy_addr_srv = legacy_addr.clone();
        let legacy_txid_srv = legacy_txid.clone();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("");
                let body = if path == "/blocks/tip/height" {
                    "3000010".to_string()
                } else if path == format!("/address/{legacy_addr_srv}/utxo") {
                    format!(
                        r#"[{{"txid":"{legacy_txid_srv}","vout":0,"value":50000000,"status":{{"confirmed":true,"block_height":3000000}}}}]"#
                    )
                } else {
                    "[]".to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://127.0.0.1:{port}");
        let st1 = svc
            .engine
            .runtime_handle()
            .block_on(refresh_coin_wallet(&svc, MarketCoin::Ltc, Some(&base)))
            .unwrap();
        assert_eq!(compute_coin_balance(&st1), (50_000_000, 0));
        let coin_row = st1.coins.get(&format!("{legacy_txid}:0")).unwrap();
        assert_eq!(coin_row.legacy_brc42, Some(true));
        assert_eq!(coin_row.gone_at, None);
        assert_eq!(svc.read_held_coins(&summary).ltc, 50_000_000);

        // Second refresh must keep the legacy coin intact rather than marking it gone.
        let st2 = svc
            .engine
            .runtime_handle()
            .block_on(refresh_coin_wallet(&svc, MarketCoin::Ltc, Some(&base)))
            .unwrap();
        assert_eq!(compute_coin_balance(&st2), (50_000_000, 0));
        assert_eq!(st2.coins.get(&format!("{legacy_txid}:0")).unwrap().gone_at, None);
        drop(server);
    }

    #[test]
    fn mixed_standard_and_legacy_brc42_ltc_signs_each_input_with_own_key_and_changes_to_bip84() {
        let (svc, _) = temp_svc("mixedltc");
        let root = svc.active_root_secret().unwrap();
        let std_key = derive_coin_private_key(&root, MarketCoin::Ltc).unwrap();
        let legacy_key = derive_legacy_brc42_coin_private_key(&root, MarketCoin::Ltc).unwrap();
        let std_addr = derive_native_coin_address(&root, MarketCoin::Ltc, false).unwrap();
        let change_script = address_to_coin_locking_script(MarketCoin::Ltc, &std_addr).unwrap();
        let dest_script = address_to_coin_locking_script(
            MarketCoin::Ltc,
            "ltc1q6r9l4272gn3ee99lecsdgqyd6ykwxavyttj3ft",
        )
        .unwrap();
        let keyed = vec![
            (
                CoinUtxo {
                    txid: "11".repeat(32),
                    vout: 0,
                    value: 600_000,
                    confirmed: true,
                    block_height: Some(100),
                },
                legacy_key.clone(),
            ),
            (
                CoinUtxo {
                    txid: "22".repeat(32),
                    vout: 0,
                    value: 400_000,
                    confirmed: true,
                    block_height: Some(101),
                },
                std_key.clone(),
            ),
        ];
        let (tx, _hex, _txid, _fee) = build_and_sign_coin_tx_with_input_keys(
            MarketCoin::Ltc,
            &keyed,
            &change_script,
            &[(dest_script, 800_000)],
            2.0,
        )
        .unwrap();
        assert_eq!(tx.inputs.len(), 2);
        assert_eq!(tx.outputs.len(), 2);
        assert_eq!(tx.outputs[1].script_pub_key, change_script);
        assert_eq!(tx.inputs[0].witness[1], legacy_key.public_key_compressed().unwrap().to_vec());
        assert_eq!(tx.inputs[1].witness[1], std_key.public_key_compressed().unwrap().to_vec());
    }
}
