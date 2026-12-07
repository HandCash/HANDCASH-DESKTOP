// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-264 / BRC-265 Quantum-Resistant Hygiene, Denominated Output Bills,
//! Inventory-Aware Decomposition, CSPRNG Output Ordering, and Hash-Only Receive Templates.

use crate::engine::EngineError;
use handcash_bitcoin::tx::TxOutput;
use handcash_primitives::encoding::encode_hex;
use handcash_primitives::keys::{BillRole, UnexposedBillRoot};
use handcash_storage::{AccountStore, NewOutputSpec, SpendingKeyRecord, UtxoRecord};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Recommended BRC-265 §2.1 Decimal 1-2-5 denomination ladder (satoshis).
pub const DEFAULT_BILL_LADDER: &[u64] = &[
    1_000,
    2_000,
    5_000,
    10_000,
    20_000,
    50_000,
    100_000,
    200_000,
    500_000,
    1_000_000,
    2_000_000,
    5_000_000,
    10_000_000,
    20_000_000,
    50_000_000,
    100_000_000,
    200_000_000,
    500_000_000,
    1_000_000_000,
];

/// BRC-264 §7.2 quantum-at-rest hygiene tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HygieneTier {
    /// Single-use `P2PKH` derived from `R_unexposed` (independent of public Identity Key).
    Tier0SelfHashLocked,
    /// Unspent `P2PKH` whose public key `Q` is known to a counterparty (BRC-29/42) or
    /// rooted in the public Identity Key (`counterparty = self`). Eligible for vault sweep.
    Tier1CounterpartyHashLocked,
    /// `P2PKH` whose `Q` has already been revealed on-chain (`EXPOSED` / `RETIRED` re-funding).
    Tier2ExposedP2pkh,
    /// Locking script embeds a raw spending public key (`P2PK`).
    Tier3BarePubkey,
}

impl HygieneTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier0SelfHashLocked => "tier0_self_hash_locked",
            Self::Tier1CounterpartyHashLocked => "tier1_counterparty_hash_locked",
            Self::Tier2ExposedP2pkh => "tier2_exposed_p2pkh",
            Self::Tier3BarePubkey => "tier3_bare_pubkey",
        }
    }

    pub const fn brc100_tag(self) -> &'static str {
        match self {
            Self::Tier0SelfHashLocked => "hygiene:tier0",
            Self::Tier1CounterpartyHashLocked => "hygiene:tier1",
            Self::Tier2ExposedP2pkh => "hygiene:tier2",
            Self::Tier3BarePubkey => "hygiene:tier3",
        }
    }
}

/// Origin / exposure provenance of a spending key (BRC-264 §8, BRC-265 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyProvenance {
    UnexposedSelf,
    UnexposedCounterparty,
    IdentityRooted,
    ExposedOnchain,
}

impl KeyProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnexposedSelf => "unexposed_self",
            Self::UnexposedCounterparty => "unexposed_counterparty",
            Self::IdentityRooted => "identity_rooted",
            Self::ExposedOnchain => "exposed_onchain",
        }
    }

    pub const fn brc100_tag(self) -> &'static str {
        match self {
            Self::UnexposedSelf => "provenance:unexposed_self",
            Self::UnexposedCounterparty => "provenance:counterparty",
            Self::IdentityRooted => "provenance:identity_rooted",
            Self::ExposedOnchain => "provenance:exposed_onchain",
        }
    }
}

/// Classification of a single UTXO for coin selection, inbox sweeping, and telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UtxoHygiene {
    pub pub_key_hash: Option<String>,
    pub tier: HygieneTier,
    pub provenance: KeyProvenance,
    pub privacy_context: String,
    pub denomination_sats: Option<u64>,
    pub is_retired_or_exposed_key: bool,
}

/// Policy-driven parameters governing denominated bill splitting, inventory targets,
/// UTXO bloat caps, and automatic BRC-29 inbox sweeping (BRC-264 / BRC-265).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BillPolicy {
    /// Ordered strictly-increasing denomination ladder (satoshis).
    pub ladder: Vec<u64>,
    /// Minimum bill value (MUST be strictly above dust & >= 10x single-input P2PKH spend fee).
    pub min_bill_sats: u64,
    /// Consensus/economic dust floor for non-denomination remainders.
    pub dust_threshold_sats: u64,
    /// Maximum bill outputs emitted in a single sweep or change transaction.
    pub max_outputs_per_tx: usize,
    /// Target bill count per denomination tier (preferentially replenished).
    pub target_bills_per_denom: usize,
    /// Maximum bill count per denomination tier to prevent UTXO bloat.
    pub max_bills_per_denom: usize,
    /// Global soft cap on total `TIER_0` bills; above this, prefer larger consolidated bills.
    pub max_total_bills: usize,
    /// Minimum change value before splitting outbound change into multiple denominated bills.
    pub single_change_split_threshold_sats: u64,
    /// Minimum `TIER_1` value to trigger an automatic post-receipt sweep (must exceed fee + min_bill_sats).
    pub min_sweep_value_sats: u64,
    /// Aggregate `TIER_1` exposure within one privacy context that forces a sweep.
    pub max_tier1_exposure_sats: u64,
    /// Maximum age (seconds) an eligible `TIER_1` UTXO may remain unswept.
    pub max_tier1_age_secs: u64,
    /// Maximum inputs batched into a single same-context inbox sweep transaction.
    pub max_inputs_per_sweep: usize,
    /// Maximum sweep transactions executed in a single background pass (sustainability cap).
    pub max_sweeps_per_pass: usize,
}

impl Default for BillPolicy {
    fn default() -> Self {
        Self {
            ladder: DEFAULT_BILL_LADDER.to_vec(),
            min_bill_sats: 1_000,
            dust_threshold_sats: 546,
            max_outputs_per_tx: 16,
            target_bills_per_denom: 3,
            max_bills_per_denom: 6,
            max_total_bills: 64,
            single_change_split_threshold_sats: 100_000,
            min_sweep_value_sats: 1_200,
            max_tier1_exposure_sats: 50_000,
            max_tier1_age_secs: 86_400,
            max_inputs_per_sweep: 24,
            max_sweeps_per_pass: 4,
        }
    }
}

/// Current count of spendable `TIER_0` bills per denomination.
#[derive(Debug, Clone, Default)]
pub struct DenominationInventory {
    pub counts: HashMap<u64, usize>,
    pub total_bills: usize,
}

impl DenominationInventory {
    pub fn from_utxos<'a>(items: impl IntoIterator<Item = (&'a UtxoRecord, &'a UtxoHygiene)>) -> Self {
        let mut inv = Self::default();
        for (utxo, hyg) in items {
            if hyg.tier == HygieneTier::Tier0SelfHashLocked {
                inv.total_bills += 1;
                if let Some(d) = hyg.denomination_sats {
                    *inv.counts.entry(d).or_insert(0) += 1;
                } else {
                    *inv.counts.entry(utxo.satoshis).or_insert(0) += 1;
                }
            }
        }
        inv
    }

    pub fn count(&self, denom: u64) -> usize {
        self.counts.get(&denom).copied().unwrap_or(0)
    }
}

/// Result of decomposing a net satoshi value into denominated bills + optional remainder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BillDecomposition {
    /// Standardized bill values (each in `policy.ladder` and `>= policy.min_bill_sats`).
    pub bills: Vec<u64>,
    /// Optional sub-denomination remainder (`>= policy.dust_threshold_sats`).
    pub remainder: Option<u64>,
    /// Sub-dust residue absorbed into the transaction fee (`0 <= absorbed < dust_threshold_sats`).
    pub absorbed_to_fee: u64,
}

impl BillDecomposition {
    /// All emitted output amounts (`bills` plus `remainder` if present).
    pub fn all_outputs(&self) -> Vec<u64> {
        let mut out = self.bills.clone();
        if let Some(r) = self.remainder {
            out.push(r);
        }
        out
    }

    pub fn total_emitted(&self) -> u64 {
        self.bills.iter().copied().sum::<u64>() + self.remainder.unwrap_or(0)
    }
}

/// Extract 20-byte P2PKH hash from standard 25-byte locking script.
pub fn extract_p2pkh_hash(script: &[u8]) -> Option<[u8; 20]> {
    if script.len() == 25
        && script[0] == 0x76
        && script[1] == 0xa9
        && script[2] == 0x14
        && script[23] == 0x88
        && script[24] == 0xac
    {
        let mut out = [0u8; 20];
        out.copy_from_slice(&script[3..23]);
        Some(out)
    } else {
        None
    }
}

/// Detect bare `P2PK` locking scripts (`<33-byte pubkey> OP_CHECKSIG` or `<65-byte pubkey> OP_CHECKSIG`).
pub fn is_bare_p2pk_script(script: &[u8]) -> bool {
    (script.len() == 35 && script[0] == 33 && (script[1] == 0x02 || script[1] == 0x03) && script[34] == 0xac)
        || (script.len() == 67 && script[0] == 65 && script[1] == 0x04 && script[66] == 0xac)
}

/// Classify a UTXO into its BRC-264 hygiene tier, provenance, privacy context, and denomination.
pub fn classify_utxo_hygiene(
    utxo: &UtxoRecord,
    script: Option<&[u8]>,
    key_record: Option<&SpendingKeyRecord>,
    identity_pubkey_hex: Option<&str>,
) -> UtxoHygiene {
    let pkh = script.and_then(extract_p2pkh_hash).map(|h| encode_hex(&h));

    // 1. Bare P2PK script is always TIER_3_BARE_PUBKEY.
    if script.is_some_and(is_bare_p2pk_script) {
        return UtxoHygiene {
            pub_key_hash: pkh,
            tier: HygieneTier::Tier3BarePubkey,
            provenance: KeyProvenance::ExposedOnchain,
            privacy_context: format!("bare_p2pk:{}", utxo.outpoint),
            denomination_sats: None,
            is_retired_or_exposed_key: true,
        };
    }

    // 2. If spending_keys records this pubKeyHash as exposed/retired/spending, it is TIER_2_EXPOSED_P2PKH.
    if let Some(rec) = key_record {
        if matches!(rec.lifecycle_state.as_str(), "exposed" | "retired" | "spending") {
            return UtxoHygiene {
                pub_key_hash: pkh.clone().or_else(|| Some(rec.pub_key_hash.clone())),
                tier: HygieneTier::Tier2ExposedP2pkh,
                provenance: KeyProvenance::ExposedOnchain,
                privacy_context: format!("exposed:{}", rec.pub_key_hash),
                denomination_sats: None,
                is_retired_or_exposed_key: true,
            };
        }
    }

    let parsed = utxo
        .derivation_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());

    let is_brc265_bill = parsed
        .as_ref()
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        == Some("brc265_bill");

    // 3. Explicit R_unexposed bill (or assigned TIER_0 receive_bills key).
    let is_assigned_tier0 = key_record.is_some_and(|r| {
        r.hygiene_tier == HygieneTier::Tier0SelfHashLocked.as_str()
            && r.provenance == KeyProvenance::UnexposedSelf.as_str()
    });
    if is_brc265_bill || is_assigned_tier0 {
        let denom = parsed
            .as_ref()
            .and_then(|v| v.get("denominationSats"))
            .and_then(Value::as_u64)
            .or_else(|| {
                DEFAULT_BILL_LADDER
                    .binary_search(&utxo.satoshis)
                    .ok()
                    .map(|_| utxo.satoshis)
            });
        return UtxoHygiene {
            pub_key_hash: pkh,
            tier: HygieneTier::Tier0SelfHashLocked,
            provenance: KeyProvenance::UnexposedSelf,
            privacy_context: "tier0_vault".to_string(),
            denomination_sats: denom,
            is_retired_or_exposed_key: false,
        };
    }

    // 4. Counterparty-derived BRC-29/BRC-42 vs public-Identity-Key-rooted self derivation.
    // Per BRC-264 §2.2 & BRC-265 §1.1, BOTH classify as TIER_1_COUNTERPARTY_HASH_LOCKED
    // (public-Identity-Key-rooted BRC-42 counterparty=self MUST NOT be TIER_0).
    let sender_raw = parsed
        .as_ref()
        .and_then(|v| {
            v.get("senderIdentityKey")
                .or_else(|| v.get("counterparty"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let id_norm = identity_pubkey_hex.map(|s| s.trim().to_ascii_lowercase());
    let (provenance, privacy_context) = match sender_raw {
        Some(s) if s.eq_ignore_ascii_case("self") => (
            KeyProvenance::IdentityRooted,
            "identity_self".to_string(),
        ),
        Some(s) if id_norm.as_deref() == Some(s.to_ascii_lowercase().as_str()) => (
            KeyProvenance::IdentityRooted,
            "identity_self".to_string(),
        ),
        Some(s) => (
            KeyProvenance::UnexposedCounterparty,
            format!("counterparty:{}", s.to_ascii_lowercase()),
        ),
        None => (
            KeyProvenance::IdentityRooted,
            "identity_self".to_string(),
        ),
    };

    UtxoHygiene {
        pub_key_hash: pkh,
        tier: HygieneTier::Tier1CounterpartyHashLocked,
        provenance,
        privacy_context,
        denomination_sats: None,
        is_retired_or_exposed_key: false,
    }
}

/// Decompose a net satoshi value `net_sats` into standardized denominated bills while
/// replenishing depleted inventory tiers and respecting bloat caps (`max_outputs_per_tx`,
/// `max_bills_per_denom`, `max_total_bills`).
pub fn decompose_into_bills(
    net_sats: u64,
    inventory: &DenominationInventory,
    policy: &BillPolicy,
) -> BillDecomposition {
    if net_sats == 0 {
        return BillDecomposition {
            bills: Vec::new(),
            remainder: None,
            absorbed_to_fee: 0,
        };
    }
    if net_sats < policy.dust_threshold_sats {
        return BillDecomposition {
            bills: Vec::new(),
            remainder: None,
            absorbed_to_fee: net_sats,
        };
    }

    let mut valid_ladder: Vec<u64> = policy
        .ladder
        .iter()
        .copied()
        .filter(|&d| d >= policy.min_bill_sats)
        .collect();
    valid_ladder.sort_unstable();
    valid_ladder.dedup();

    if valid_ladder.is_empty() || net_sats < valid_ladder[0] {
        return BillDecomposition {
            bills: Vec::new(),
            remainder: Some(net_sats),
            absorbed_to_fee: 0,
        };
    }

    // Reserve 1 output slot for potential remainder so total outputs <= max_outputs_per_tx.
    let cap_outputs = policy.max_outputs_per_tx.max(1);
    let headroom = policy.max_total_bills.saturating_sub(inventory.total_bills);
    // When pool is near/at max_total_bills, stay compact (prefer 1-2 larger bills instead of bloating).
    let max_bills_budget = if headroom == 0 {
        cap_outputs.min(2)
    } else {
        cap_outputs.min(headroom.max(2))
    };

    let mut remaining = net_sats;
    let mut bills: Vec<u64> = Vec::new();
    let mut projected_counts = inventory.counts.clone();

    // Phase A: Opportunistically replenish depleted tiers (largest-first among depleted denominations
    // that fit) without exceeding `target_bills_per_denom` or `max_bills_budget - 1`.
    if headroom > 0 && max_bills_budget > 1 {
        for &denom in valid_ladder.iter().rev() {
            if remaining < denom || bills.len() + 1 >= max_bills_budget {
                break;
            }
            let cur = projected_counts.get(&denom).copied().unwrap_or(0);
            if cur < policy.target_bills_per_denom {
                // Only take 1 replenishment bill per depleted tier in Phase A to keep distribution balanced
                // and leave room for larger bills.
                if remaining >= denom {
                    // Avoid splitting a large amount into dozens of tiny bills: only replenish tiers
                    // within 2 orders of magnitude of remaining (or if remaining <= 10 * denom).
                    if remaining <= denom.saturating_mul(100) {
                        bills.push(denom);
                        remaining -= denom;
                        *projected_counts.entry(denom).or_insert(0) += 1;
                    }
                }
            }
        }
    }

    // Phase B: Greedy largest-first fill respecting `max_bills_per_denom` when larger denominations
    // are available, then relaxing `max_bills_per_denom` only if needed to avoid leaving huge remainders.
    let min_denom = valid_ladder[0];
    while remaining >= min_denom && bills.len() < max_bills_budget {
        // If we are on the last allowed output slot and remaining doesn't match a ladder bill exactly,
        // leave it as a single remainder output (or emit the largest fitting bill if remainder < dust).
        if bills.len() + 1 == max_bills_budget && !valid_ladder.contains(&remaining) {
            break;
        }
        let mut picked: Option<u64> = None;
        for &denom in valid_ladder.iter().rev() {
            if denom <= remaining {
                let cur = projected_counts.get(&denom).copied().unwrap_or(0);
                if cur < policy.max_bills_per_denom {
                    picked = Some(denom);
                    break;
                }
            }
        }
        // Fallback: if all fitting denominations hit max_bills_per_denom, pick the largest fitting denom
        // so we minimize output count rather than bloating.
        if picked.is_none() {
            picked = valid_ladder.iter().rev().copied().find(|&d| d <= remaining);
        }
        let Some(denom) = picked else {
            break;
        };
        bills.push(denom);
        remaining -= denom;
        *projected_counts.entry(denom).or_insert(0) += 1;
    }

    // Phase C: Sub-denomination remainder handling (BRC-265 §2.2).
    let (remainder, absorbed_to_fee) = if remaining == 0 {
        (None, 0)
    } else if remaining >= policy.dust_threshold_sats {
        (Some(remaining), 0)
    } else {
        // 0 < remaining < dust_threshold_sats: try stepping down the smallest emitted bill by one
        // ladder step so remainder >= dust_threshold_sats (if net_sats >= d_1 + dust_threshold_sats).
        let mut stepped = false;
        if !bills.is_empty() && net_sats >= min_denom.saturating_add(policy.dust_threshold_sats) {
            // Find the smallest bill that has a strictly smaller ladder step.
            if let Some((pos, &bill_val)) = bills
                .iter()
                .enumerate()
                .filter(|(_, &b)| b > min_denom)
                .min_by_key(|(_, &b)| b)
            {
                if let Some(&prev_step) = valid_ladder.iter().rev().find(|&&d| d < bill_val) {
                    let new_rem = remaining + (bill_val - prev_step);
                    if new_rem >= policy.dust_threshold_sats {
                        bills[pos] = prev_step;
                        remaining = new_rem;
                        stepped = true;
                    }
                }
            }
        }
        if stepped {
            (Some(remaining), 0)
        } else {
            (None, remaining)
        }
    };

    BillDecomposition {
        bills,
        remainder,
        absorbed_to_fee,
    }
}

/// Cryptographically secure Fisher-Yates shuffle using `OsRng` (BRC-265 §2.3).
pub fn shuffle_with_csprng<T>(slice: &mut [T]) {
    if slice.len() < 2 {
        return;
    }
    let mut rng = rand::rngs::OsRng;
    for i in (1..slice.len()).rev() {
        // Rejection-sampled uniform index in 0..=i
        let bound = (i + 1) as u64;
        let threshold = u64::MAX - (u64::MAX % bound);
        let j = loop {
            let v = rng.next_u64();
            if v < threshold {
                break (v % bound) as usize;
            }
        };
        slice.swap(i, j);
    }
}

/// Allocate a fresh `UNUSED` `TIER_0_SELF_HASH_LOCKED` bill output under `R_unexposed / role`,
/// durably advance the role's monotonic index, and register the key as `assigned` in `spending_keys`.
pub fn build_brc265_bill_output(
    bill_root: &UnexposedBillRoot,
    store: &AccountStore,
    role: BillRole,
    vout: u32,
    satoshis: u64,
    is_change: bool,
    now_ms: i64,
) -> Result<(TxOutput, NewOutputSpec, SpendingKeyRecord), EngineError> {
    let index = store.allocate_bill_index(role.as_str(), now_ms)?;
    let (script, pkh_bytes) = bill_root
        .derive_bill_p2pkh_script(role, index)
        .map_err(|e| EngineError::InvalidParam(format!("BRC-265 bill key derivation failed: {e}")))?;
    let pkh_hex = encode_hex(&pkh_bytes);

    let denom_opt = DEFAULT_BILL_LADDER
        .binary_search(&satoshis)
        .ok()
        .map(|_| satoshis);

    let key_record = SpendingKeyRecord {
        pub_key_hash: pkh_hex.clone(),
        lifecycle_state: "assigned".to_string(),
        hygiene_tier: HygieneTier::Tier0SelfHashLocked.as_str().to_string(),
        provenance: KeyProvenance::UnexposedSelf.as_str().to_string(),
        role: Some(role.as_str().to_string()),
        derivation_index: Some(index),
        privacy_context: Some("tier0_vault".to_string()),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        retired_at_ms: None,
    };
    store.register_spending_key(&key_record, now_ms)?;

    let mut meta = serde_json::json!({
        "type": "brc265_bill",
        "role": role.as_str(),
        "accountIndex": bill_root.account_index(),
        "index": index,
        "hygieneTier": HygieneTier::Tier0SelfHashLocked.as_str(),
        "provenance": KeyProvenance::UnexposedSelf.as_str(),
    });
    if let Some(d) = denom_opt {
        meta["denominationSats"] = Value::from(d);
    }

    let tx_out = TxOutput {
        satoshis,
        locking_script: script.clone(),
    };
    let spec = NewOutputSpec {
        vout,
        satoshis,
        basket: "default".to_string(),
        is_change,
        derivation_json: Some(meta.to_string()),
        script_bytes: Some(script),
    };
    Ok((tx_out, spec, key_record))
}

/// Single hash-only output entry in a BRC-265 §3 receive template.
/// Contains ONLY `pubKeyHash` / `P2PKH` locking script and satoshis — zero raw public keys or xpubs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiveBillOutput {
    pub pub_key_hash: String,
    pub locking_script: Vec<u8>,
    pub satoshis: u64,
}

/// BRC-265 §3 hash-only denominated receive template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DenominatedReceiveTemplate {
    pub total_satoshis: u64,
    pub outputs: Vec<ReceiveBillOutput>,
}

/// Generate a BRC-265 §3 hash-only denominated receive template for `amount_sats`.
/// Durably transitions every allocated `receive_bills` key from `UNUSED` -> `ASSIGNED`
/// before returning, and shuffles outputs with CSPRNG.
pub fn issue_denominated_receive_template(
    bill_root: &UnexposedBillRoot,
    store: &AccountStore,
    amount_sats: u64,
    inventory: &DenominationInventory,
    policy: &BillPolicy,
    now_ms: i64,
) -> Result<DenominatedReceiveTemplate, EngineError> {
    if amount_sats < policy.dust_threshold_sats {
        return Err(EngineError::InvalidParam(format!(
            "receive amount {amount_sats} sats is below dust threshold {}",
            policy.dust_threshold_sats
        )));
    }
    let mut decomp = decompose_into_bills(amount_sats, inventory, policy);
    // For a receive template, total MUST equal `amount_sats` exactly (never drop residue to fee).
    let mut amounts = decomp.all_outputs();
    if decomp.absorbed_to_fee > 0 {
        if let Some(last) = amounts.last_mut() {
            *last = last.saturating_add(decomp.absorbed_to_fee);
        } else {
            amounts.push(amount_sats);
        }
        decomp.absorbed_to_fee = 0;
    }

    let mut outputs = Vec::with_capacity(amounts.len());
    for sats in amounts {
        let index = store.allocate_bill_index(BillRole::ReceiveBills.as_str(), now_ms)?;
        let (script, pkh_bytes) = bill_root
            .derive_bill_p2pkh_script(BillRole::ReceiveBills, index)
            .map_err(|e| EngineError::InvalidParam(format!("receive bill derivation failed: {e}")))?;
        let pkh_hex = encode_hex(&pkh_bytes);
        let key_record = SpendingKeyRecord {
            pub_key_hash: pkh_hex.clone(),
            lifecycle_state: "assigned".to_string(),
            hygiene_tier: HygieneTier::Tier0SelfHashLocked.as_str().to_string(),
            provenance: KeyProvenance::UnexposedSelf.as_str().to_string(),
            role: Some(BillRole::ReceiveBills.as_str().to_string()),
            derivation_index: Some(index),
            privacy_context: Some("tier0_receive".to_string()),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            retired_at_ms: None,
        };
        store.register_spending_key(&key_record, now_ms)?;
        outputs.push(ReceiveBillOutput {
            pub_key_hash: pkh_hex,
            locking_script: script,
            satoshis: sats,
        });
    }

    shuffle_with_csprng(&mut outputs);
    Ok(DenominatedReceiveTemplate {
        total_satoshis: amount_sats,
        outputs,
    })
}

/// Build BRC-264 / BRC-265 hygiene and denomination tags for BRC-100 `listOutputs`.
pub fn brc100_output_hygiene_tags(
    utxo: &UtxoRecord,
    hygiene: &UtxoHygiene,
    policy: &BillPolicy,
) -> Vec<String> {
    let mut tags = vec![
        hygiene.tier.brc100_tag().to_string(),
        hygiene.provenance.brc100_tag().to_string(),
    ];
    if let Some(d) = hygiene.denomination_sats {
        tags.push(format!("bill:denom:{d}"));
    }
    if hygiene.tier == HygieneTier::Tier1CounterpartyHashLocked {
        if utxo.satoshis < policy.min_sweep_value_sats {
            tags.push("sweep:deferred_dust".to_string());
        } else {
            tags.push("sweep:pending".to_string());
        }
    }
    tags
}
