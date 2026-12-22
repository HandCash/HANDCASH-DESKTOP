// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust P2P HTLC swap settlement engine with 1:1 parity to TypeScript
//! (`src/wallet/swap/{settle,settleStore,settlePorts,settleFacts,settleIntake,
//! settleSteps,settleRunner,claimTower,feeClaim,swapView,settleView,settleReplay}.ts`).

use crate::coin_tx::{
    address_to_coin_locking_script, bsv_cosign_valid, bsv_refund_value, build_and_sign_coin_tx,
    coin_confirmations, cosign_bsv_refund, fill_claim, htlc_output, htlc_script, presign_claim,
    read_secret, sign_htlc_spend, ClaimTemplate, CoinChainClient, CoinTx, HtlcCoin,
    HtlcSpendPath, HtlcTerms, BSV_FEE_PER_BYTE,
};
use crate::health::PUBLIC_BRC_CLOUD_ORIGIN;
use crate::machines::MarketCoin;
use crate::messagebox::{
    acknowledge_messages, default_messagebox_base, ingest_inbound_brc29_payment, iso_utc_from_ms,
    list_messages, listed_sender, open_peer_message, seal_peer_message, send_message_status,
    InboundBrc29Payment,
};
use crate::multicoin::derive_native_coin_address;
use crate::state::{now_ms, AppServices, SessionSummary};
use crate::swap_service::{
    cancel_swap_offer, direct_claim_cost, exolix_status_text, fill_offer, parse_swap_asset,
    publish_swap_offer, refresh_exolix_swap_records, report_swap_offer_filled, swap_fee,
    taker_totals, units_to_decimal, verify_swap_offer, SignedSwapOffer, SwapLegId, SwapRecord,
    HANDCASH_SWAP_FEE_PUB,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
use handcash_engine::SendOutputSpec;
use handcash_machines::swap_settle::{
    SettleOutcome as MachineOutcome, SwapSettleEvent, SwapSettleMachine, SwapSettleState,
};
use handcash_machines::{HandCashChart, Statechart};
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{Counterparty, KeyDeriver, SecretKeyBytes};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex;

pub const SWAP_SETTLE_BOX: &str = "swap-settle";
pub const SWAP_SETTLE_PROTOCOL: (u8, &str) = (2, "swap settle");
pub const SWAP_SECRET_PROTOCOL: (u8, &str) = (2, "swap secret");
pub const CLAIM_TOWER_PATH: &str = "/v1/swap-tower";
pub const SWAP_FEES_PATH: &str = "/v1/swap-fees";
pub const SWAP_SETTLE_STORE_KEY_BASE: &str = "handcash.swap.settle.v1";
pub const SWAP_CUSTODY_JOURNAL_KEY_BASE: &str = "handcash.swap.custody.v1";

pub const TAKER_FUND_WITHIN_S: i64 = 3600;
pub const BLOCK_TIME_LEEWAY_S: i64 = 2 * 3600;
pub const TAKE_SKEW_MS: i64 = 5 * 60_000;
pub const ACCEPT_WAIT_MS: i64 = 10 * 60_000;
pub const PRESIGN_RETRY_MS: i64 = 2 * 60_000;
pub const TOWER_RETRY_MS: i64 = 10 * 60_000;
pub const FUNDED_RETRY_MS: i64 = 10 * 60_000;
pub const BOX_POLL_MS: i64 = 20_000;
pub const TICK_MS: i64 = 30_000;
const FINISHED_RECENT_MS: i64 = 24 * 3600_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapWindows {
    pub maker_lock: i64,
    pub taker_lock: i64,
    pub maker_fund_before_t2: i64,
    pub taker_claim_before_t2: i64,
}

pub const fn swap_windows(v: u8) -> SwapWindows {
    if v == 1 {
        SwapWindows {
            maker_lock: 12 * 3600,
            taker_lock: 36 * 3600,
            maker_fund_before_t2: 8 * 3600,
            taker_claim_before_t2: 3 * 3600,
        }
    } else {
        SwapWindows {
            maker_lock: 48 * 3600,
            taker_lock: 72 * 3600,
            maker_fund_before_t2: 20 * 3600,
            taker_claim_before_t2: 3 * 3600,
        }
    }
}

// ---------------------------------------------------------------------------
// Canonical Terms, Legs & Wire Protocol (`src/wallet/swap/settle.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwapRole {
    Taker,
    Maker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettleOutcome {
    Swapped,
    Refunded,
    Declined,
    Expired,
    Missed,
    Unsent,
}

impl SettleOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Swapped => "swapped",
            Self::Refunded => "refunded",
            Self::Declined => "declined",
            Self::Expired => "expired",
            Self::Missed => "missed",
            Self::Unsent => "unsent",
        }
    }

    pub fn to_machine(self) -> MachineOutcome {
        match self {
            Self::Swapped => MachineOutcome::Swapped,
            Self::Refunded => MachineOutcome::Refunded,
            Self::Declined => MachineOutcome::Declined,
            Self::Expired => MachineOutcome::Expired,
            Self::Missed => MachineOutcome::Missed,
            Self::Unsent => MachineOutcome::Unsent,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SettleWait {
    Accept,
    Presign,
    PeerFunding,
    PeerBurial,
    ChainTime,
    Secret,
    Locktime,
}

impl SettleWait {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Presign => "presign",
            Self::PeerFunding => "peer-funding",
            Self::PeerBurial => "peer-burial",
            Self::ChainTime => "chain-time",
            Self::Secret => "secret",
            Self::Locktime => "locktime",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapFeeWire {
    pub leg: String, // "taker" | "maker"
    pub amount: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapTerms {
    pub v: u8,
    pub swap_id: String,
    pub offer: SignedSwapOffer,
    pub taker: String,
    pub pay: String,
    pub receive: String,
    pub fee: Option<SwapFeeWire>,
    pub hash: String,
    pub taker_pub: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maker_pub: Option<String>,
    pub taken_at: i64,
    pub t1: i64,
    pub t2: i64,
}

#[derive(Clone, Debug)]
pub struct AgreedTerms {
    pub terms: SwapTerms,
    pub maker_pub: String,
}

#[derive(Clone, Debug)]
pub struct SwapLeg {
    pub id: SwapLegId,
    pub chain: MarketCoin,
    pub payer: SwapRole,
    pub amount: u128,
    pub fee: u128,
    pub locktime: u32,
}

#[derive(Clone, Debug)]
pub struct LegScript {
    pub script: Vec<u8>,
    pub script_pub_key: Vec<u8>,
    pub address: Option<String>,
    pub amount: u128,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresignRefundReq {
    pub vout: u32,
    pub to: String,
    pub value: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum SettleMessage {
    Take {
        terms: SwapTerms,
    },
    Accept {
        #[serde(rename = "swapId")]
        swap_id: String,
        #[serde(rename = "makerPub")]
        maker_pub: String,
    },
    Decline {
        #[serde(rename = "swapId")]
        swap_id: String,
        reason: String,
    },
    Abort {
        #[serde(rename = "swapId")]
        swap_id: String,
        reason: String,
    },
    Presign {
        #[serde(rename = "swapId")]
        swap_id: String,
        leg: String,
        txid: String,
        refunds: Vec<PresignRefundReq>,
    },
    Presigned {
        #[serde(rename = "swapId")]
        swap_id: String,
        leg: String,
        cosigs: Vec<String>,
    },
    Funded {
        #[serde(rename = "swapId")]
        swap_id: String,
        leg: String,
        txid: String,
        main: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        fee: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        beef: Option<String>,
    },
    Secret {
        #[serde(rename = "swapId")]
        swap_id: String,
        secret: String,
    },
}

// ---------------------------------------------------------------------------
// Keys, Secret, Terms Proposal & Validation
// ---------------------------------------------------------------------------

const SWAP_SETTLE_HKDF_INFO: &[u8] = b"handcash-swap-settle-key-v2";
const SWAP_SETTLE_V2_MAKER_HKDF_INFO: &[u8] = b"handcash-swap-settle-maker-v2";
const SWAP_SECRET_HKDF_INFO: &[u8] = b"handcash-swap-secret-v2";

/// Derive this wallet's per-swap HTLC key using standard RFC 5869 HKDF-SHA-256 (zero BRC-42).
pub fn swap_settle_key(root: &SecretKeyBytes, swap_id: &str) -> Result<SecretKeyBytes, String> {
    let mut attempt: u8 = 0;
    loop {
        let mut info = Vec::with_capacity(SWAP_SETTLE_HKDF_INFO.len() + 1);
        info.extend_from_slice(SWAP_SETTLE_HKDF_INFO);
        if attempt > 0 {
            info.push(attempt);
        }
        let candidate = handcash_primitives::encoding::hkdf_sha256_32(
            Some(swap_id.as_bytes()),
            root.as_bytes(),
            &info,
        );
        if let Ok(sk) = SecretKeyBytes::from_bytes(candidate) {
            return Ok(sk);
        }
        attempt = attempt
            .checked_add(1)
            .ok_or_else(|| "swap settle key derivation failed".to_string())?;
    }
}

pub fn swap_settle_pub(root: &SecretKeyBytes, swap_id: &str) -> Result<String, String> {
    swap_settle_key(root, swap_id)?
        .public_key_hex()
        .map_err(|e| e.to_string())
}

/// Derive this wallet's per-swap claim/refund key (v2 maker uses standard single-DH
/// secp256k1 ECDH + RFC 5869 HKDF-SHA-256 stealth, zero BRC-42).
pub fn settle_key_of(
    root: &SecretKeyBytes,
    terms: &SwapTerms,
    role: SwapRole,
) -> Result<SecretKeyBytes, String> {
    if role == SwapRole::Maker && terms.v == 2 {
        return handcash_primitives::standard_hd::derive_dh_stealth_private_key(
            root,
            &terms.taker,
            terms.swap_id.as_bytes(),
            SWAP_SETTLE_V2_MAKER_HKDF_INFO,
        )
        .map_err(|e| format!("v2 maker settle key derivation failed: {e}"));
    }
    swap_settle_key(root, &terms.swap_id)
}

/// Derive the v2 maker's per-swap public key using standard single-DH secp256k1 ECDH
/// + RFC 5869 HKDF-SHA-256 stealth (zero BRC-42).
pub fn maker_settle_pub_for(
    taker_root: &SecretKeyBytes,
    swap_id: &str,
    maker_ik: &str,
) -> Result<String, String> {
    let bytes = handcash_primitives::standard_hd::derive_dh_stealth_public_key(
        taker_root,
        maker_ik,
        swap_id.as_bytes(),
        SWAP_SETTLE_V2_MAKER_HKDF_INFO,
    )
    .map_err(|e| format!("maker settle pub derivation failed: {e}"))?;
    Ok(encode_hex(&bytes))
}

/// Derive this wallet's per-swap HTLC preimage secret using standard RFC 5869 HKDF-SHA-256 (zero BRC-42).
pub fn swap_secret(root: &SecretKeyBytes, swap_id: &str) -> Result<[u8; 32], String> {
    Ok(handcash_primitives::encoding::hkdf_sha256_32(
        Some(swap_id.as_bytes()),
        root.as_bytes(),
        SWAP_SECRET_HKDF_INFO,
    ))
}

pub fn secret_hash_hex(secret: &[u8; 32]) -> String {
    encode_hex(&sha256(secret))
}

pub fn agreed_terms(terms: &SwapTerms, accepted_maker_pub: Option<&str>) -> Option<AgreedTerms> {
    let maker_pub = if terms.v == 2 {
        terms.maker_pub.clone()
    } else {
        accepted_maker_pub.map(ToString::to_string)
    }?;
    Some(AgreedTerms {
        terms: terms.clone(),
        maker_pub,
    })
}

pub fn swap_legs(terms: &SwapTerms) -> Result<(SwapLeg, SwapLeg), String> {
    let give = parse_swap_asset(&terms.offer.offer.give)
        .ok_or_else(|| "invalid offer give coin".to_string())?;
    let get = parse_swap_asset(&terms.offer.offer.get)
        .ok_or_else(|| "invalid offer get coin".to_string())?;
    let pay = terms
        .pay
        .parse::<u128>()
        .map_err(|_| "invalid terms pay".to_string())?;
    let receive = terms
        .receive
        .parse::<u128>()
        .map_err(|_| "invalid terms receive".to_string())?;
    let fee_amt = terms
        .fee
        .as_ref()
        .and_then(|f| f.amount.parse::<u128>().ok())
        .unwrap_or(0);
    let on_taker = terms
        .fee
        .as_ref()
        .is_some_and(|f| f.leg.eq_ignore_ascii_case("taker"));
    let taker = SwapLeg {
        id: SwapLegId::Taker,
        chain: get,
        payer: SwapRole::Taker,
        amount: pay,
        fee: if on_taker { fee_amt } else { 0 },
        locktime: terms.t1.max(0) as u32,
    };
    let maker = SwapLeg {
        id: SwapLegId::Maker,
        chain: give,
        payer: SwapRole::Maker,
        amount: receive.saturating_sub(if on_taker { 0 } else { fee_amt }),
        fee: if on_taker { 0 } else { fee_amt },
        locktime: terms.t2.max(0) as u32,
    };
    Ok((taker, maker))
}

pub fn leg_outputs(
    agreed: &AgreedTerms,
    leg_id: SwapLegId,
) -> Result<(LegScript, Option<LegScript>), String> {
    let (taker_leg, maker_leg) = swap_legs(&agreed.terms)?;
    let leg = match leg_id {
        SwapLegId::Taker => taker_leg,
        SwapLegId::Maker => maker_leg,
    };
    let decode_pub33 = |h: &str| -> Result<[u8; 33], String> {
        let b = decode_hex(h).map_err(|e| e.to_string())?;
        b.try_into().map_err(|_| "pubkey must be 33 bytes".to_string())
    };
    let hash_vec = decode_hex(&agreed.terms.hash).map_err(|e| e.to_string())?;
    let hash: [u8; 32] = hash_vec
        .try_into()
        .map_err(|_| "swap hash must be 32 bytes".to_string())?;
    let taker_pub = decode_pub33(&agreed.terms.taker_pub)?;
    let maker_pub = decode_pub33(&agreed.maker_pub)?;
    let (payer_pub, payee_pub) = match leg.payer {
        SwapRole::Taker => (taker_pub, maker_pub),
        SwapRole::Maker => (maker_pub, taker_pub),
    };
    let cosign_pub = if leg.chain == MarketCoin::Bsv && agreed.terms.v == 1 {
        Some(payee_pub)
    } else {
        None
    };
    let build = |claim_pub: [u8; 33], amount: u128| -> Result<LegScript, String> {
        let script = htlc_script(
            leg.chain,
            &HtlcTerms {
                hash,
                claim_pub,
                refund_pub: payer_pub,
                locktime: leg.locktime,
                cosign_pub,
            },
        )?;
        let (script_pub_key, address) = htlc_output(leg.chain, &script)?;
        Ok(LegScript {
            script,
            script_pub_key,
            address,
            amount,
        })
    };
    let main = build(payee_pub, leg.amount)?;
    let fee = if leg.fee > 0 {
        let fee_pub = decode_pub33(HANDCASH_SWAP_FEE_PUB)?;
        Some(build(fee_pub, leg.fee)?)
    } else {
        None
    };
    Ok((main, fee))
}

pub fn propose_terms(
    offer: &SignedSwapOffer,
    pay: u128,
    taker_ik: &str,
    taker_root: &SecretKeyBytes,
    now_ms_val: i64,
    explicit_swap_id: Option<String>,
) -> Result<SwapTerms, &'static str> {
    if verify_swap_offer(offer, now_ms_val).is_err() {
        return Err("offer");
    }
    if offer.offer.maker.eq_ignore_ascii_case(taker_ik) {
        return Err("own-offer");
    }
    let give = parse_swap_asset(&offer.offer.give).ok_or("offer")?;
    let get = parse_swap_asset(&offer.offer.get).ok_or("offer")?;
    let receive = fill_offer(&offer.offer, pay, 0).ok_or("out-of-bounds")?;
    let fee = swap_fee(give, get, pay, receive);
    let (_, net_receive, _) = taker_totals(pay, receive, fee);
    if net_receive <= direct_claim_cost(give) {
        return Err("nothing-left");
    }
    let swap_id = explicit_swap_id
        .unwrap_or_else(|| encode_hex(&SecretKeyBytes::random().as_bytes()[..16]));
    let secret = swap_secret(taker_root, &swap_id).map_err(|_| "malformed")?;
    let taker_pub = swap_settle_pub(taker_root, &swap_id).map_err(|_| "malformed")?;
    let maker_pub = maker_settle_pub_for(taker_root, &swap_id, &offer.offer.maker)
        .map_err(|_| "malformed")?;
    let w = swap_windows(2);
    let now_s = now_ms_val / 1000;
    Ok(SwapTerms {
        v: 2,
        swap_id,
        offer: offer.clone(),
        taker: taker_ik.to_ascii_lowercase(),
        pay: pay.to_string(),
        receive: receive.to_string(),
        fee: fee.map(|f| SwapFeeWire {
            leg: match f.leg {
                SwapLegId::Taker => "taker".into(),
                SwapLegId::Maker => "maker".into(),
            },
            amount: f.amount.to_string(),
        }),
        hash: secret_hash_hex(&secret),
        taker_pub,
        maker_pub: Some(maker_pub),
        taken_at: now_ms_val,
        t1: now_s + w.taker_lock,
        t2: now_s + w.maker_lock,
    })
}

fn is_hex_n(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_pub33_hex(s: &str) -> bool {
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn check_take(
    terms: &SwapTerms,
    maker_ik: &str,
    now_ms_val: i64,
    maker_root: &SecretKeyBytes,
) -> Result<(), &'static str> {
    if (terms.v != 1 && terms.v != 2)
        || !is_hex_n(&terms.swap_id, 32)
        || !is_pub33_hex(&terms.taker)
        || !is_hex_n(&terms.hash, 64)
        || !is_pub33_hex(&terms.taker_pub)
    {
        return Err("malformed");
    }
    if terms.v == 2 {
        let Some(ref mp) = terms.maker_pub else {
            return Err("malformed");
        };
        if !is_pub33_hex(mp) {
            return Err("malformed");
        }
        let expected = settle_key_of(maker_root, terms, SwapRole::Maker)
            .and_then(|k| k.public_key_hex().map_err(|e| e.to_string()))
            .map_err(|_| "wrong-key")?;
        if !mp.eq_ignore_ascii_case(&expected) {
            return Err("wrong-key");
        }
    }
    if !terms.offer.offer.maker.eq_ignore_ascii_case(maker_ik) {
        return Err("offer");
    }
    if terms.taker.eq_ignore_ascii_case(maker_ik) {
        return Err("own-offer");
    }
    if terms.taken_at > now_ms_val + TAKE_SKEW_MS {
        return Err("stale");
    }
    if terms.v == 1 && now_ms_val - terms.taken_at > TAKE_SKEW_MS {
        return Err("stale");
    }
    let check_at = if terms.v == 2 {
        terms.taken_at
    } else {
        now_ms_val
    };
    if verify_swap_offer(&terms.offer, check_at).is_err() {
        return Err("offer");
    }
    let pay = terms.pay.parse::<u128>().map_err(|_| "malformed")?;
    let receive = terms.receive.parse::<u128>().map_err(|_| "malformed")?;
    let expected_recv = fill_offer(&terms.offer.offer, pay, 0).ok_or("out-of-bounds")?;
    if receive != expected_recv {
        return Err("wrong-receive");
    }
    let give = parse_swap_asset(&terms.offer.offer.give).ok_or("offer")?;
    let get = parse_swap_asset(&terms.offer.offer.get).ok_or("offer")?;
    let expected_fee = swap_fee(give, get, pay, receive);
    let fee_matches = match (&terms.fee, expected_fee) {
        (None, None) => true,
        (Some(f), Some(ef)) => {
            let leg_str = match ef.leg {
                SwapLegId::Taker => "taker",
                SwapLegId::Maker => "maker",
            };
            f.leg == leg_str && f.amount == ef.amount.to_string()
        }
        _ => false,
    };
    if !fee_matches {
        return Err("wrong-fee");
    }
    let w = swap_windows(terms.v);
    let taken_s = terms.taken_at / 1000;
    if (terms.t1 - (taken_s + w.taker_lock)).abs() > 60
        || (terms.t2 - (taken_s + w.maker_lock)).abs() > 60
    {
        return Err("wrong-times");
    }
    if taker_totals(pay, receive, expected_fee).1 <= direct_claim_cost(give) {
        return Err("nothing-left");
    }
    Ok(())
}

pub fn taker_lock_seen_by(terms: &SwapTerms) -> i64 {
    (terms.taken_at / 1000) + TAKER_FUND_WITHIN_S + BLOCK_TIME_LEEWAY_S
}

pub fn taker_lock_too_late(terms: &SwapTerms, block_time_s: Option<u64>) -> bool {
    match block_time_s {
        Some(bt) => (bt as i64) > taker_lock_seen_by(terms),
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Partial Fills & Offer Room (`offerRemaining` / `judgeTakeRoom`)
// ---------------------------------------------------------------------------

pub fn offer_remaining(offer: &SignedSwapOffer, swaps: &[&SettleRecord]) -> u128 {
    let max_g = offer.offer.max_get.parse::<u128>().unwrap_or(0);
    let used: u128 = swaps
        .iter()
        .filter(|s| {
            s.terms.offer.offer.nonce == offer.offer.nonce
                && !matches!(
                    s.outcome,
                    Some(SettleOutcome::Declined | SettleOutcome::Expired)
                )
        })
        .filter_map(|s| s.terms.pay.parse::<u128>().ok())
        .sum();
    max_g.saturating_sub(used)
}

pub fn take_fits(offer: &SignedSwapOffer, remaining: u128, pay: u128) -> bool {
    let min_g = offer.offer.min_get.parse::<u128>().unwrap_or(u128::MAX);
    pay >= min_g && pay <= remaining
}

pub fn judge_take_room(
    own: Option<&PublishedOffer>,
    swaps: &[&SettleRecord],
    terms: &SwapTerms,
) -> Result<(u128, bool), &'static str> {
    let Some(own) = own else {
        return Err("offer-unknown");
    };
    if terms.v == 1 && own.state != "open" {
        return Err("offer-closed");
    }
    if terms.v == 2 {
        if let Some(ca) = own.cancelled_at {
            if ca <= terms.taken_at {
                return Err("offer-cancelled");
            }
        }
    }
    let pay = terms.pay.parse::<u128>().map_err(|_| "malformed")?;
    let remaining = offer_remaining(&own.offer, swaps);
    if !take_fits(&own.offer, remaining, pay) {
        return Err("offer-filled");
    }
    let left = remaining - pay;
    let min_g = own.offer.offer.min_get.parse::<u128>().unwrap_or(0);
    let used_up = terms.v == 1 || left < min_g;
    Ok((left, used_up))
}

// ---------------------------------------------------------------------------
// Pure Step Planner (`nextSettleStep` in `settle.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct LegFacts {
    pub funded: bool,
    pub buried: bool,
    pub claimed: bool,
    pub refunded: bool,
    pub presigned: bool,
    pub fee_unspent: bool,
    pub unsent: bool,
    pub started: bool,
}

#[derive(Clone, Debug)]
pub struct SettleFacts {
    pub role: SwapRole,
    pub now_ms: i64,
    pub accepted: bool,
    pub declined: bool,
    pub secret_known: bool,
    pub own: LegFacts,
    pub peer: LegFacts,
    pub own_on_bsv: bool,
    pub peer_chain_time: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettleStep {
    Wait {
        for_what: SettleWait,
        until: Option<i64>,
    },
    RequestPresign,
    Fund,
    Claim,
    Refund,
    RefundFee,
    Done {
        outcome: SettleOutcome,
    },
}

pub fn next_settle_step(terms: &SwapTerms, f: &SettleFacts) -> SettleStep {
    let now = f.now_ms;
    let now_s = now / 1000;
    let w = swap_windows(terms.v);
    let own_lock = if f.role == SwapRole::Taker {
        terms.t1
    } else {
        terms.t2
    };
    let refund_or_wait = || {
        if f.own.refunded {
            SettleStep::Done {
                outcome: SettleOutcome::Refunded,
            }
        } else if now_s >= own_lock {
            SettleStep::Refund
        } else {
            SettleStep::Wait {
                for_what: SettleWait::Locktime,
                until: Some(own_lock * 1000),
            }
        }
    };

    if f.peer.claimed {
        if !f.own.fee_unspent {
            return SettleStep::Done {
                outcome: SettleOutcome::Swapped,
            };
        }
        return if now_s >= own_lock {
            SettleStep::RefundFee
        } else {
            SettleStep::Wait {
                for_what: SettleWait::Locktime,
                until: Some(own_lock * 1000),
            }
        };
    }
    if f.own.funded && f.own.unsent {
        return SettleStep::Done {
            outcome: SettleOutcome::Unsent,
        };
    }
    // Enforce decline and funding deadlines regardless of `f.own.started` (`HC-S23-06`).
    if f.declined && !f.own.funded {
        return SettleStep::Done {
            outcome: SettleOutcome::Declined,
        };
    }

    let presigns = terms.v == 1 && f.own_on_bsv;
    if f.role == SwapRole::Taker {
        if terms.v == 1 && !f.accepted {
            return if now - terms.taken_at > ACCEPT_WAIT_MS {
                SettleStep::Done {
                    outcome: SettleOutcome::Expired,
                }
            } else {
                SettleStep::Wait {
                    for_what: SettleWait::Accept,
                    until: Some(terms.taken_at + ACCEPT_WAIT_MS),
                }
            };
        }
        if !f.own.funded {
            if now_s > (terms.taken_at / 1000) + TAKER_FUND_WITHIN_S {
                return SettleStep::Done {
                    outcome: SettleOutcome::Expired,
                };
            }
            if presigns && !f.own.presigned {
                return SettleStep::RequestPresign;
            }
            return SettleStep::Fund;
        }
        let claim_by = terms.t2 - w.taker_claim_before_t2;
        if now_s >= claim_by || f.peer_chain_time.unwrap_or(0) >= claim_by {
            return refund_or_wait();
        }
        if !f.peer.funded && f.declined {
            return refund_or_wait();
        }
        if !f.peer.funded {
            return SettleStep::Wait {
                for_what: SettleWait::PeerFunding,
                until: Some((terms.t2 - w.maker_fund_before_t2) * 1000),
            };
        }
        if !f.peer.buried {
            return SettleStep::Wait {
                for_what: SettleWait::PeerBurial,
                until: Some(claim_by * 1000),
            };
        }
        if f.peer_chain_time.is_none() {
            return SettleStep::Wait {
                for_what: SettleWait::ChainTime,
                until: Some(claim_by * 1000),
            };
        }
        return SettleStep::Claim;
    }

    // Maker.
    if !f.own.funded {
        let fund_by = terms.t2 - w.maker_fund_before_t2;
        if now_s >= fund_by {
            return SettleStep::Done {
                outcome: SettleOutcome::Expired,
            };
        }
        if !f.peer.funded {
            let seen_by = taker_lock_seen_by(terms);
            return if now_s > seen_by {
                SettleStep::Done {
                    outcome: SettleOutcome::Expired,
                }
            } else {
                SettleStep::Wait {
                    for_what: SettleWait::PeerFunding,
                    until: Some(seen_by * 1000),
                }
            };
        }
        if !f.peer.buried {
            return SettleStep::Wait {
                for_what: SettleWait::PeerBurial,
                until: Some(fund_by * 1000),
            };
        }
        if presigns && !f.own.presigned {
            return SettleStep::RequestPresign;
        }
        return SettleStep::Fund;
    }
    if f.secret_known {
        return if f.peer.refunded {
            SettleStep::Done {
                outcome: SettleOutcome::Missed,
            }
        } else {
            SettleStep::Claim
        };
    }
    if f.own.refunded {
        return SettleStep::Done {
            outcome: SettleOutcome::Refunded,
        };
    }
    if now_s >= own_lock {
        SettleStep::Refund
    } else {
        SettleStep::Wait {
            for_what: SettleWait::Secret,
            until: Some(own_lock * 1000),
        }
    }
}

// ---------------------------------------------------------------------------
// Durable SettleStore (`src/wallet/swap/settleStore.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfRemittance {
    pub derivation_prefix: String,
    pub derivation_suffix: String,
    pub sender_identity_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BsvRefundRecord {
    pub vout: u32,
    pub to: String,
    pub value: String,
    pub remittance: SelfRemittance,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cosig: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedBsvLock {
    pub txid: String,
    pub beef: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FundingRef {
    pub txid: String,
    pub main: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beef: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmCount {
    pub have: u32,
    pub need: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TxHexRef {
    pub txid: String,
    pub hex: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredClaimTemplate {
    pub chain: String,
    pub hex: String,
    pub secret_at: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remittance: Option<SelfRemittance>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TowerState {
    pub tried_at: i64,
    pub held: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnLeg {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepared: Option<PreparedBsvLock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refunds: Option<Vec<BsvRefundRecord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presign_asked_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funding: Option<FundingRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_raw_tx: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_broadcast: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funding_started_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funded_sent_at: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub buried: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_block_time: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_block_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmations: Option<ConfirmCount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refund: Option<TxHexRef>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refunded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_refund: Option<TxHexRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_settled: Option<String>, // "claimed" | "refunded"
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLeg {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funding: Option<FundingRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub buried: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_block_time: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_block_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmations: Option<ConfirmCount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim: Option<TxHexRef>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claimed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refunded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_template: Option<StoredClaimTemplate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tower: Option<TowerState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cosigned_txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cosigned_refunds: Option<Vec<PresignRefundReq>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingInfo {
    #[serde(rename = "for")]
    pub for_what: SettleWait,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettleRecord {
    pub v: u8,
    pub role: SwapRole,
    pub counterparty: String,
    pub terms: SwapTerms,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maker_pub: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declined: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    pub own: OwnLeg,
    pub peer: PeerLeg,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<WaitingInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<SettleOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_reported_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishedOffer {
    pub offer: SignedSwapOffer,
    pub state: String, // "open" | "taken" | "cancelled"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filled_reported: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettleState {
    #[serde(default)]
    pub swaps: HashMap<String, SettleRecord>,
    #[serde(default)]
    pub offers: HashMap<String, PublishedOffer>,
}

fn settle_storage_key(summary: &SessionSummary) -> String {
    format!(
        "{SWAP_SETTLE_STORE_KEY_BASE}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.to_ascii_lowercase()
    )
}

pub fn read_settle_state(services: &AppServices) -> SettleState {
    let Some(summary) = services.current_session_summary() else {
        return SettleState::default();
    };
    let key = settle_storage_key(&summary);
    let Some(raw) = services.durable.get(&key) else {
        return SettleState::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Atomically read-modify-write the active account's `SettleState` via `DurableStore::update_json` (`HC-S23-05`).
fn update_settle_state<F, R>(services: &AppServices, f: F) -> Result<R, String>
where
    F: FnOnce(&mut SettleState) -> Result<R, String>,
{
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Wallet locked".to_string())?;
    let key = settle_storage_key(&summary);
    let out = services
        .durable
        .update_json::<SettleState, _, _>(&key, SettleState::default, f)?;
    services.bump_patch();
    Ok(out)
}

pub fn write_settle_state(services: &AppServices, state: &SettleState) -> Result<(), String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Wallet locked".to_string())?;
    let key = settle_storage_key(&summary);
    let json = serde_json::to_string(state).map_err(|e| e.to_string())?;
    services.durable.try_set(&key, &json, false)?;
    services.bump_patch();
    Ok(())
}

pub fn put_swap(services: &AppServices, record: SettleRecord) -> Result<(), String> {
    update_settle_state(services, |state| {
        state.swaps.insert(record.terms.swap_id.clone(), record);
        Ok(())
    })
}

pub fn update_swap<F>(services: &AppServices, swap_id: &str, edit: F) -> Option<SettleRecord>
where
    F: FnOnce(&mut SettleRecord) -> bool,
{
    let summary = services.current_session_summary()?;
    let key = settle_storage_key(&summary);
    let res = services
        .durable
        .update_json::<SettleState, _, _>(&key, SettleState::default, |state| {
            let Some(cur) = state.swaps.get_mut(swap_id) else {
                return Ok((None, false));
            };
            if !edit(cur) {
                return Ok((Some(cur.clone()), false));
            }
            cur.updated_at = now_ms();
            Ok((Some(cur.clone()), true))
        })
        .ok()?;
    if res.1 {
        services.bump_patch();
    }
    res.0
}

pub fn remember_published_offer(
    services: &AppServices,
    offer: SignedSwapOffer,
) -> Result<(), String> {
    update_settle_state(services, |state| {
        state.offers.insert(
            offer.offer.nonce.clone(),
            PublishedOffer {
                offer,
                state: "open".into(),
                swap_id: None,
                cancelled_at: None,
                filled_reported: None,
            },
        );
        Ok(())
    })
}

pub fn mark_offer_cancelled(services: &AppServices, nonce: &str) -> Result<(), String> {
    update_settle_state(services, |state| {
        if let Some(held) = state.offers.get_mut(nonce) {
            held.state = "cancelled".into();
            if held.cancelled_at.is_none() {
                held.cancelled_at = Some(now_ms());
            }
        }
        Ok(())
    })
}

pub fn own_taken_of(services: &AppServices) -> HashMap<String, u128> {
    let mut out = HashMap::new();
    for s in read_settle_state(services).swaps.values() {
        if s.role != SwapRole::Taker
            || matches!(
                s.outcome,
                Some(SettleOutcome::Declined | SettleOutcome::Expired)
            )
        {
            continue;
        }
        if let Ok(pay) = s.terms.pay.parse::<u128>() {
            *out.entry(s.terms.offer.offer.nonce.clone()).or_insert(0) += pay;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Claim Watchtower & Fee Lock Reporting (`claimTower.ts`, `feeClaim.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimTicketWatch {
    pub chain: String,
    pub txid: String,
    pub vout: u32,
    pub script: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimTicketClaim {
    pub chain: String,
    pub hex: String,
    pub secret_at: usize,
    pub script: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimTicket {
    pub v: u8,
    pub watch: ClaimTicketWatch,
    pub hash: String,
    pub claim: ClaimTicketClaim,
    pub until: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeeLockReport {
    pub v: u8,
    pub chain: String,
    pub txid: String,
    pub vout: u32,
    pub main_vout: u32,
    pub amount: String,
    pub hash: String,
    pub payer_pub: String,
    pub payee_pub: String,
    pub locktime: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SettleEndpoints {
    pub messagebox_base: Option<String>,
    pub coin_explorer_base: Option<String>,
    pub tower_origins: Option<Vec<String>>,
    pub fee_origin: Option<String>,
    pub bsv_woc_base: Option<String>,
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client failed: {e}"))
}

fn phase_from_str(s: Option<&str>) -> SwapSettleState {
    match s.unwrap_or("negotiating") {
        "presigning" => SwapSettleState::Presigning,
        "locking" => SwapSettleState::Locking,
        "locked" => SwapSettleState::Locked,
        "claiming" => SwapSettleState::Claiming,
        "refunding" => SwapSettleState::Refunding,
        "settled" => SwapSettleState::Settled,
        "refunded" => SwapSettleState::Refunded,
        "ended" => SwapSettleState::Ended,
        "missed" => SwapSettleState::Missed,
        _ => SwapSettleState::Negotiating,
    }
}

fn phase_to_str(s: SwapSettleState) -> &'static str {
    match s {
        SwapSettleState::Negotiating => "negotiating",
        SwapSettleState::Presigning => "presigning",
        SwapSettleState::Locking => "locking",
        SwapSettleState::Locked => "locked",
        SwapSettleState::Claiming => "claiming",
        SwapSettleState::Refunding => "refunding",
        SwapSettleState::Settled => "settled",
        SwapSettleState::Refunded => "refunded",
        SwapSettleState::Ended => "ended",
        SwapSettleState::Missed => "missed",
    }
}

fn step_to_machine_event(step: &SettleStep) -> Option<SwapSettleEvent> {
    match step {
        SettleStep::Wait { .. } => None,
        SettleStep::RequestPresign => Some(SwapSettleEvent::Presign),
        SettleStep::Fund => Some(SwapSettleEvent::Fund),
        SettleStep::Claim => Some(SwapSettleEvent::Claim),
        SettleStep::Refund => Some(SwapSettleEvent::Refund),
        SettleStep::RefundFee => Some(SwapSettleEvent::RefundFee),
        SettleStep::Done { outcome } => Some(SwapSettleEvent::Done {
            outcome: outcome.to_machine(),
        }),
    }
}

fn own_leg_id(role: SwapRole) -> SwapLegId {
    match role {
        SwapRole::Taker => SwapLegId::Taker,
        SwapRole::Maker => SwapLegId::Maker,
    }
}

fn peer_leg_id(role: SwapRole) -> SwapLegId {
    match role {
        SwapRole::Taker => SwapLegId::Maker,
        SwapRole::Maker => SwapLegId::Taker,
    }
}

// ---------------------------------------------------------------------------
// BRC-33 `swap-settle` Box Send / List / Ack
// ---------------------------------------------------------------------------

pub async fn send_settle_message(
    services: &AppServices,
    root: &SecretKeyBytes,
    to_ik: &str,
    msg: &SettleMessage,
    endpoints: &SettleEndpoints,
) -> Result<(), String> {
    let base_url = endpoints
        .messagebox_base
        .clone()
        .unwrap_or_else(|| default_messagebox_base(services));
    let client = http_client()?;
    let plaintext = serde_json::to_string(msg).map_err(|e| e.to_string())?;
    let sealed = seal_peer_message(root, to_ik, &plaintext, &iso_utc_from_ms(now_ms()))?;
    let status = send_message_status(&client, &base_url, root, to_ik, SWAP_SETTLE_BOX, &sealed).await;
    if status.is_some_and(|c| (200..300).contains(&c)) {
        Ok(())
    } else {
        Err(format!(
            "swap-settle send failed (HTTP {})",
            status.unwrap_or(0)
        ))
    }
}

// ---------------------------------------------------------------------------
// Balance Check & Public Entry Points (`takeSwapOffer`, `publishOwnSwapOffer`)
// ---------------------------------------------------------------------------

pub async fn can_lock(
    services: &AppServices,
    role: SwapRole,
    terms: &SwapTerms,
    endpoints: &SettleEndpoints,
) -> Result<(), String> {
    let (taker_leg, maker_leg) = swap_legs(terms)?;
    let leg = if role == SwapRole::Taker {
        taker_leg
    } else {
        maker_leg
    };
    let state = read_settle_state(services);
    let promised: u128 = state
        .swaps
        .values()
        .filter(|r| {
            r.terms.swap_id != terms.swap_id
                && r.own.funding.is_none()
                && r.outcome.is_none()
                && r.declined.is_none()
        })
        .filter_map(|r| {
            let (tl, ml) = swap_legs(&r.terms).ok()?;
            let l = if r.role == SwapRole::Taker { tl } else { ml };
            if l.chain == leg.chain {
                Some(l.amount + l.fee)
            } else {
                None
            }
        })
        .sum();
    let need = leg.amount + leg.fee + promised;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Wallet locked".to_string())?;
    if leg.chain == MarketCoin::Bsv {
        let bal = services
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
            .map_err(|e| e.to_string())?;
        let available = (bal.spendable_sats as u128).saturating_add(bal.pending_change_sats as u128);
        if available < need {
            let reserved_sats = bal
                .displayed_sats
                .saturating_sub(bal.spendable_sats)
                .saturating_sub(bal.pending_change_sats);
            return Err(format!(
                "insufficient (spendable {} sats, pending_change {} sats, reserved {} sats, displayed {} sats; need {} = {} + {} fee + {} promised)",
                bal.spendable_sats,
                bal.pending_change_sats,
                reserved_sats,
                bal.displayed_sats,
                need,
                leg.amount,
                leg.fee,
                promised
            ));
        }
        return Ok(());
    }
    // For UTXO coin chains, check live UTXOs first if explorer is reachable, else durable balance.
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Wallet locked".to_string())?;
    if matches!(
        leg.chain,
        MarketCoin::Ltc | MarketCoin::Btc | MarketCoin::Bch | MarketCoin::Doge
    ) {
        if let Ok(addr) = derive_native_coin_address(&root, leg.chain, false) {
            let client = match endpoints.coin_explorer_base {
                Some(ref b) => CoinChainClient::with_base_url(b.clone()),
                None => CoinChainClient::new(),
            };
            if let Ok(c) = client {
                if let Ok(utxos) = c.address_utxos(leg.chain, &addr).await {
                    let spendable: u128 = utxos.iter().map(|u| u.value as u128).sum();
                    if spendable >= need {
                        return Ok(());
                    }
                    return Err("insufficient".into());
                }
            }
        }
    }
    let held = services
        .read_held_coins(&summary)
        .units(leg.chain)
        .unwrap_or(0) as u128;
    if held >= need {
        Ok(())
    } else {
        Err("insufficient".into())
    }
}

/// Take a verified direct swap offer: propose v2 terms, send sealed `take`, persist durable
/// `SettleRecord`, and kick off immediate settlement.
pub async fn take_swap_offer(
    services: &Arc<AppServices>,
    offer: SignedSwapOffer,
    pay_units: u128,
    endpoints: Option<SettleEndpoints>,
) -> Result<SettleRecord, String> {
    let ep = endpoints.unwrap_or_default();
    // Fail fast on malformed or dust offers before triggering a cross-device account move.
    {
        let give = parse_swap_asset(&offer.offer.give)
            .ok_or_else(|| "This offer cannot be taken (offer).".to_string())?;
        let get = parse_swap_asset(&offer.offer.get)
            .ok_or_else(|| "This offer cannot be taken (offer).".to_string())?;
        let receive = fill_offer(&offer.offer, pay_units, 0)
            .ok_or_else(|| "This offer cannot be taken (out-of-bounds).".to_string())?;
        let fee = swap_fee(give, get, pay_units, receive);
        let (_, net_receive, _) = taker_totals(pay_units, receive, fee);
        if net_receive <= direct_claim_cost(give) {
            return Err("This offer cannot be taken (nothing-left).".into());
        }
    }
    if let Some(viewed_idx) = services.persisted_viewed_account_index() {
        services.take_viewed_account_for_spend(viewed_idx).await?;
    }
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let state = read_settle_state(services);
    let mine: Vec<&SettleRecord> = state
        .swaps
        .values()
        .filter(|s| s.role == SwapRole::Taker && s.terms.offer.offer.nonce == offer.offer.nonce)
        .collect();
    let left = offer_remaining(&offer, &mine);
    if !take_fits(&offer, left, pay_units) {
        return Err("You already took this offer (or requested more than remains).".into());
    }
    let now = now_ms();
    let terms = propose_terms(
        &offer,
        pay_units,
        &summary.identity_key.to_ascii_lowercase(),
        &root,
        now,
        None,
    )
    .map_err(|r| format!("This offer cannot be taken ({r})."))?;
    can_lock(services, SwapRole::Taker, &terms, &ep)
        .await
        .map_err(|reason| {
            let coin = parse_swap_asset(&offer.offer.get)
                .map(|c| c.code())
                .unwrap_or("coin");
            if reason == "insufficient" {
                format!("Not enough {coin} to lock for this swap.")
            } else {
                format!("Not enough {coin} to lock for this swap: {reason}")
            }
        })?;

    let record = SettleRecord {
        v: 1,
        role: SwapRole::Taker,
        counterparty: offer.offer.maker.to_ascii_lowercase(),
        terms: terms.clone(),
        maker_pub: terms.maker_pub.clone(),
        accepted: false,
        declined: None,
        secret: None,
        own: OwnLeg::default(),
        peer: PeerLeg::default(),
        phase: Some("negotiating".into()),
        waiting: Some(WaitingInfo {
            for_what: SettleWait::PeerFunding,
            until: Some((terms.t2 - swap_windows(terms.v).maker_fund_before_t2) * 1000),
        }),
        outcome: None,
        settled_at: None,
        fee_reported_at: None,
        last_error: None,
        created_at: now,
        updated_at: now,
    };
    put_swap(services, record.clone())?;
    let pair_label = match (
        parse_swap_asset(&offer.offer.get),
        parse_swap_asset(&offer.offer.give),
    ) {
        (Some(from), Some(to)) => format!(
            "Swap {} {} → {} {} · Waiting for maker",
            crate::multicoin::format_coin_units(from, pay_units),
            from.code(),
            crate::multicoin::format_coin_units(to, fill_offer(&offer.offer, pay_units, 0).unwrap_or(0)),
            to.code()
        ),
        _ => "Swap in progress · Waiting for maker".to_string(),
    };
    services.record_wallet_event(
        &summary,
        None,
        "swap-negotiating",
        &pair_label,
        None,
    );
    if let Err(err) = send_settle_message(
        services,
        &root,
        &offer.offer.maker,
        &SettleMessage::Take {
            terms: terms.clone(),
        },
        &ep,
    )
    .await
    {
        let _ = update_settle_state(services, |st| {
            st.swaps.remove(&terms.swap_id);
            Ok(())
        });
        return Err(err);
    }
    // Kick off immediate settlement pass (taker v2 locks immediately).
    let svc_bg = Arc::clone(services);
    let ep_bg = ep.clone();
    services.engine.runtime_handle().spawn(async move {
        let _ = serve_swap_settle_with(&svc_bg, true, &ep_bg).await;
    });
    Ok(record)
}

/// Publish a standing swap offer as the open account and persist it in `SettleState.offers`
/// so incoming takes are answered automatically.
pub async fn publish_own_swap_offer(
    services: &Arc<AppServices>,
    draft: &handcash_machines::swap::SwapOfferDraft,
) -> Result<SignedSwapOffer, String> {
    if let Some(viewed_idx) = services.persisted_viewed_account_index() {
        services.take_viewed_account_for_spend(viewed_idx).await?;
    }
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Unlock the wallet to sign an offer.".to_string())?;
    let mb = Some(default_messagebox_base(services));
    let signed = publish_swap_offer(draft, &root, mb, now_ms()).await?;
    remember_published_offer(services, signed.clone())?;
    Ok(signed)
}

/// Cancel one of the open account's offers in `SettleState.offers` and withdraw it from BRC-CLOUD.
pub async fn cancel_own_swap_offer(
    services: &Arc<AppServices>,
    nonce: &str,
) -> Result<(), String> {
    if let Some(viewed_idx) = services.persisted_viewed_account_index() {
        services.take_viewed_account_for_spend(viewed_idx).await?;
    }
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Unlock the wallet to cancel an offer.".to_string())?;
    mark_offer_cancelled(services, nonce)?;
    cancel_swap_offer(nonce, &root).await
}

// ---------------------------------------------------------------------------
// Chain Sighting, Lock Funding, Claim, Refund & Watchtower Execution
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum LockSighting {
    Unconfirmed,
    Confirming { have: u32, need: u32 },
    Buried { block_time: Option<u64>, block_height: Option<u32> },
    Refused { reason: String },
    Unchecked,
}

#[derive(Clone, Debug)]
enum LegSpend {
    Unspent,
    Claimed { txid: String, secret: [u8; 32] },
    Refunded {
        #[allow(dead_code)]
        txid: String,
    },
    Unknown,
}

fn judge_spend(coin: MarketCoin, spender: Option<&CoinTx>, txid: &str, vout: u32, hash: &[u8; 32]) -> LegSpend {
    let Some(tx) = spender else {
        return LegSpend::Unspent;
    };
    let Some(vin) = tx
        .inputs
        .iter()
        .position(|i| i.txid.eq_ignore_ascii_case(txid) && i.vout == vout)
    else {
        return LegSpend::Unknown;
    };
    let Ok(sp_txid) = tx.txid() else {
        return LegSpend::Unknown;
    };
    if let Some(secret) = read_secret(coin, tx, vin, hash) {
        LegSpend::Claimed {
            txid: sp_txid,
            secret,
        }
    } else {
        LegSpend::Refunded { txid: sp_txid }
    }
}

fn coin_client(endpoints: &SettleEndpoints) -> Result<CoinChainClient, String> {
    match endpoints.coin_explorer_base {
        Some(ref b) => CoinChainClient::with_base_url(b.clone()),
        None => CoinChainClient::new(),
    }
}

/// Pure anchored SPV verifier for BSV HTLC lock proofs (`HC-S23-01`).
///
/// Enforces output script + satoshi match AND full cryptographic [`handcash_bitcoin::verify_beef_spv`]
/// verification against `header_chain`. Never trusts unverified BUMPs or raw BEEF claims.
fn verify_bsv_lock_beef_with_chain<H: handcash_bitcoin::header::HeaderChainView + ?Sized>(
    txid: &str,
    vout: u32,
    lock: &LegScript,
    raw_beef: &[u8],
    header_chain: &H,
) -> LockSighting {
    let Ok(mut beef) = Beef::from_bytes(raw_beef) else {
        return LockSighting::Refused {
            reason: "malformed: invalid BEEF".into(),
        };
    };
    beef.link_matching_bumps();
    let Some(tx) = beef.find_tx(txid) else {
        return LockSighting::Refused {
            reason: "malformed: txid missing from BEEF".into(),
        };
    };
    let Some(out) = tx.outputs.get(vout as usize) else {
        return LockSighting::Refused {
            reason: "wrong-script: missing vout".into(),
        };
    };
    if out.locking_script != lock.script_pub_key {
        return LockSighting::Refused {
            reason: "wrong-script: output does not match agreed HTLC".into(),
        };
    }
    if (out.satoshis as u128) != lock.amount {
        return LockSighting::Refused {
            reason: format!("under-backed: {} vs {}", out.satoshis, lock.amount),
        };
    }
    match handcash_bitcoin::verify_beef_spv(&beef, Some(txid), header_chain) {
        Ok(verified) => {
            if let Some(height) = verified.mined_block_height {
                let block_time = header_chain
                    .verified_header(height)
                    .map(|h| h.time as u64);
                LockSighting::Buried {
                    block_time,
                    block_height: u32::try_from(height).ok(),
                }
            } else {
                LockSighting::Unconfirmed
            }
        }
        Err(e) => LockSighting::Refused {
            reason: format!("spv: {e}"),
        },
    }
}

async fn bsv_prove_lock(
    services: &AppServices,
    txid: &str,
    vout: u32,
    lock: &LegScript,
    beef_b64: Option<&str>,
    _endpoints: &SettleEndpoints,
) -> LockSighting {
    let Some(b64) = beef_b64 else {
        return LockSighting::Unchecked;
    };
    let Ok(raw) = BASE64.decode(b64) else {
        return LockSighting::Refused {
            reason: "malformed: invalid base64 BEEF".into(),
        };
    };
    let Ok(mut beef) = Beef::from_bytes(&raw) else {
        return LockSighting::Refused {
            reason: "malformed: invalid BEEF".into(),
        };
    };
    beef.link_matching_bumps();
    let Some(tx) = beef.find_tx(txid) else {
        return LockSighting::Refused {
            reason: "malformed: txid missing from BEEF".into(),
        };
    };
    let Some(out) = tx.outputs.get(vout as usize) else {
        return LockSighting::Refused {
            reason: "wrong-script: missing vout".into(),
        };
    };
    if out.locking_script != lock.script_pub_key {
        return LockSighting::Refused {
            reason: "wrong-script: output does not match agreed HTLC".into(),
        };
    }
    if (out.satoshis as u128) != lock.amount {
        return LockSighting::Refused {
            reason: format!("under-backed: {} vs {}", out.satoshis, lock.amount),
        };
    }
    // HC-S23-01: Never trust unverified BUMPs or unauthenticated REST confirmation counts.
    // Every BSV HTLC lock proof must pass full anchored W1.1 verify_beef_spv verification.
    let allow_upgrade = !services.is_network_disabled();
    match services
        .engine
        .verify_beef_spv_for_active(raw.clone(), txid, allow_upgrade)
        .await
    {
        Ok((verified, block_time)) => {
            if let Some(height) = verified.mined_block_height {
                LockSighting::Buried {
                    block_time,
                    block_height: u32::try_from(height).ok(),
                }
            } else {
                LockSighting::Unconfirmed
            }
        }
        Err(handcash_engine::EngineError::NoActiveAccount) => {
            let net = services
                .current_session_summary()
                .map(|s| {
                    if s.chain == "test" {
                        handcash_bitcoin::header::Network::Testnet
                    } else {
                        handcash_bitcoin::header::Network::Mainnet
                    }
                })
                .unwrap_or(handcash_bitcoin::header::Network::Mainnet);
            let chain = handcash_bitcoin::header::HeaderChain::for_network(net);
            verify_bsv_lock_beef_with_chain(txid, vout, lock, &raw, &chain)
        }
        Err(e) => LockSighting::Refused {
            reason: format!("spv: {e}"),
        },
    }
}

async fn prove_lock(
    services: &AppServices,
    coin: MarketCoin,
    txid: &str,
    vout: u32,
    lock: &LegScript,
    beef_b64: Option<&str>,
    endpoints: &SettleEndpoints,
) -> LockSighting {
    if coin == MarketCoin::Bsv {
        return bsv_prove_lock(services, txid, vout, lock, beef_b64, endpoints).await;
    }
    let Ok(client) = coin_client(endpoints) else {
        return LockSighting::Unchecked;
    };
    let Ok(Some(hex)) = client.tx_hex(coin, txid).await else {
        return LockSighting::Unchecked;
    };
    let Ok(tx) = CoinTx::from_hex(&hex) else {
        return LockSighting::Refused {
            reason: "malformed: unparseable tx".into(),
        };
    };
    let Some(out) = tx.outputs.get(vout as usize) else {
        return LockSighting::Refused {
            reason: "wrong-script: missing vout".into(),
        };
    };
    if out.script_pub_key != lock.script_pub_key {
        return LockSighting::Refused {
            reason: "wrong-script: output does not match agreed HTLC".into(),
        };
    }
    if (out.value as u128) != lock.amount {
        return LockSighting::Refused {
            reason: format!("under-backed: {} vs {}", out.value, lock.amount),
        };
    }
    let Ok(st) = client.tx_status(coin, txid).await else {
        return LockSighting::Unchecked;
    };
    if !st.confirmed {
        return LockSighting::Unconfirmed;
    }
    let need = coin_confirmations(coin);
    let tip = client.tip_height(coin).await.unwrap_or(0);
    let have = st
        .block_height
        .map(|h| tip.saturating_sub(h).saturating_add(1) as u32)
        .unwrap_or(1);
    if have >= need {
        LockSighting::Buried {
            block_time: st.block_time,
            block_height: st.block_height.and_then(|h| u32::try_from(h).ok()),
        }
    } else {
        LockSighting::Confirming { have, need }
    }
}

async fn spend_of(
    services: &AppServices,
    coin: MarketCoin,
    txid: &str,
    vout: u32,
    hash: &[u8; 32],
    endpoints: &SettleEndpoints,
) -> LegSpend {
    if coin == MarketCoin::Bsv {
        let net = services
            .current_session_summary()
            .map(|s| if s.chain == "test" { "test" } else { "main" })
            .unwrap_or("main");
        let base = endpoints
            .bsv_woc_base
            .clone()
            .unwrap_or_else(|| format!("https://api.whatsonchain.com/v1/bsv/{net}"));
        let Ok(client) = http_client() else {
            return LegSpend::Unknown;
        };
        let url = format!("{base}/tx/{txid}/{vout}/spent");
        let Ok(res) = client.get(&url).send().await else {
            return LegSpend::Unknown;
        };
        if res.status().as_u16() == 404 {
            return LegSpend::Unspent;
        }
        if !res.status().is_success() {
            return LegSpend::Unknown;
        }
        let Ok(body) = res.json::<Value>().await else {
            return LegSpend::Unknown;
        };
        let Some(spender_id) = body.get("txid").and_then(Value::as_str) else {
            return LegSpend::Unspent;
        };
        let raw_url = format!("{base}/tx/{spender_id}/hex");
        let Ok(raw_res) = client.get(&raw_url).send().await else {
            return LegSpend::Unknown;
        };
        if !raw_res.status().is_success() {
            return LegSpend::Unknown;
        }
        let Ok(hex) = raw_res.text().await else {
            return LegSpend::Unknown;
        };
        let Ok(parsed) = CoinTx::from_hex(hex.trim()) else {
            return LegSpend::Unknown;
        };
        if parsed.txid().ok().as_deref() != Some(spender_id.to_ascii_lowercase().as_str()) {
            return LegSpend::Unknown;
        }
        return judge_spend(MarketCoin::Bsv, Some(&parsed), txid, vout, hash);
    }
    let Ok(client) = coin_client(endpoints) else {
        return LegSpend::Unknown;
    };
    match client.outspend_tx(coin, txid, vout).await {
        Ok(Some(tx)) => judge_spend(coin, Some(&tx), txid, vout, hash),
        Ok(None) => LegSpend::Unspent,
        Err(_) => LegSpend::Unknown,
    }
}

async fn chain_time_for(
    services: &AppServices,
    coin: MarketCoin,
    endpoints: &SettleEndpoints,
) -> Option<i64> {
    if coin == MarketCoin::Bsv {
        let net = services
            .current_session_summary()
            .map(|s| if s.chain == "test" { "test" } else { "main" })
            .unwrap_or("main");
        let base = endpoints
            .bsv_woc_base
            .clone()
            .unwrap_or_else(|| format!("https://api.whatsonchain.com/v1/bsv/{net}"));
        let client = http_client().ok()?;
        let res = client.get(format!("{base}/chain/info")).send().await.ok()?;
        if !res.status().is_success() {
            return None;
        }
        let body: Value = res.json().await.ok()?;
        let t = body
            .get("mediantime")
            .or_else(|| body.get("time"))
            .and_then(Value::as_i64);
        return t;
    }
    let client = coin_client(endpoints).ok()?;
    client.chain_time(coin).await.ok().map(|t| t as i64)
}

async fn find_peer_lock_on_chain(
    coin: MarketCoin,
    main: &LegScript,
    fee: Option<&LegScript>,
    endpoints: &SettleEndpoints,
) -> Option<FundingRef> {
    if coin == MarketCoin::Bsv {
        return None;
    }
    let addr = main.address.as_deref()?;
    let client = coin_client(endpoints).ok()?;
    let txids = client.address_txids(coin, addr).await.ok()?;
    for id in txids {
        let Ok(Some(hex)) = client.tx_hex(coin, &id).await else {
            continue;
        };
        let Ok(tx) = CoinTx::from_hex(&hex) else {
            continue;
        };
        let Some(main_vout) = tx.outputs.iter().position(|o| {
            o.script_pub_key == main.script_pub_key && (o.value as u128) == main.amount
        }) else {
            continue;
        };
        let fee_vout = if let Some(fl) = fee {
            let Some(fv) = tx.outputs.iter().position(|o| {
                o.script_pub_key == fl.script_pub_key && (o.value as u128) == fl.amount
            }) else {
                continue;
            };
            Some(fv as u32)
        } else {
            None
        };
        return Some(FundingRef {
            txid: id,
            main: main_vout as u32,
            fee: fee_vout,
            beef: None,
        });
    }
    None
}

fn derive_bsv_self_output(
    summary: &SessionSummary,
    root: &SecretKeyBytes,
) -> Result<(Vec<u8>, SelfRemittance), String> {
    let prefix = BASE64.encode(&SecretKeyBytes::random().as_bytes()[..12]);
    let suffix = BASE64.encode(&SecretKeyBytes::random().as_bytes()[..12]);
    let key_id = format!("{prefix} {suffix}");
    let own_ik = summary.identity_key.to_ascii_lowercase();
    let deriver = KeyDeriver::new(root.clone());
    let derived_pub = deriver
        .derive_public_key(
            handcash_engine::send::BRC29_PROTOCOL,
            &key_id,
            Counterparty::PublicKeyHex(own_ik.clone()),
            true,
        )
        .map_err(|e| format!("BRC-29 self output derivation failed: {e}"))?;
    let script = p2pkh_locking_script_from_pubkey(&derived_pub);
    Ok((
        script,
        SelfRemittance {
            derivation_prefix: prefix,
            derivation_suffix: suffix,
            sender_identity_key: own_ik,
        },
    ))
}

async fn commit_bsv_htlc_spend(
    services: &AppServices,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    spend_txid: &str,
    spend_hex: &str,
    source_beef_b64: Option<&str>,
    remittance: &SelfRemittance,
    label: &str,
) -> Result<(), String> {
    let raw_bytes = decode_hex(spend_hex).map_err(|e| e.to_string())?;
    let atomic_beef = if let Some(src_b64) = source_beef_b64 {
        let src_bytes = BASE64.decode(src_b64).map_err(|e| e.to_string())?;
        let mut beef = Beef::from_bytes(&src_bytes).map_err(|e| e.to_string())?;
        beef.merge_raw_tx(&raw_bytes).map_err(|e| e.to_string())?;
        Some(beef.to_atomic_bytes(spend_txid).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let deriver = KeyDeriver::new(root.clone());
    let payment = InboundBrc29Payment {
        txid: spend_txid.to_string(),
        satoshis: None,
        output_index: 0,
        derivation_prefix: remittance.derivation_prefix.clone(),
        derivation_suffix: remittance.derivation_suffix.clone(),
        beef_bytes: atomic_beef.or(Some(raw_bytes)),
        memo: Some(format!("Swap {label}")),
    };
    let _ = ingest_inbound_brc29_payment(
        services,
        summary,
        &deriver,
        &remittance.sender_identity_key,
        &payment,
        true,
    )
    .await?;
    Ok(())
}

async fn fund_own_leg(
    services: &Arc<AppServices>,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    r: &SettleRecord,
    endpoints: &SettleEndpoints,
) -> Result<(), String> {
    let agreed = agreed_terms(&r.terms, r.maker_pub.as_deref())
        .ok_or_else(|| "terms missing maker pubkey".to_string())?;
    let leg_id = own_leg_id(r.role);
    let (tl, ml) = swap_legs(&agreed.terms)?;
    let leg = if leg_id == SwapLegId::Taker { tl } else { ml };
    let (main_out, fee_out) = leg_outputs(&agreed, leg_id)?;

    let (funding, beef_b64) = if leg.chain == MarketCoin::Bsv {
        let prep = if let Some(existing) = r.own.prepared.clone() {
            existing
        } else if r.terms.v == 1 {
            return Err("v1 BSV lock missing prepared presigned transaction".into());
        } else {
            let mut outputs = vec![SendOutputSpec {
                locking_script: main_out.script_pub_key.clone(),
                satoshis: main_out.amount as u64,
            }];
            if let Some(ref f) = fee_out {
                outputs.push(SendOutputSpec {
                    locking_script: f.script_pub_key.clone(),
                    satoshis: f.amount as u64,
                });
            }
            // Build nosend first so funding outpoint + custody journal are persisted BEFORE broadcast (`HC-S23-03`).
            let res = services
                .create_brc100_action_with_outputs_async(
                    outputs,
                    Vec::new(),
                    format!("Swap lock {}", &r.terms.swap_id[..8]),
                    None,
                    false,
                    false,
                    true,
                )
                .await?;
            let created = PreparedBsvLock {
                txid: res.txid,
                beef: BASE64.encode(&res.atomic_beef),
            };
            update_swap(services, &r.terms.swap_id, |x| {
                x.own.prepared = Some(created.clone());
                true
            });
            created
        };
        let main_refund_rec = r.own.refunds.as_ref().and_then(|v| v.first().cloned());
        let fee_refund_rec = r.own.refunds.as_ref().and_then(|v| v.get(1).cloned());
        if r.terms.v == 1 {
            let expected_count = if fee_out.is_some() { 2 } else { 1 };
            let all_cosigned = r
                .own
                .refunds
                .as_ref()
                .is_some_and(|v| v.len() == expected_count && v.iter().all(|rf| rf.cosig.is_some()));
            if !all_cosigned {
                return Err("v1 BSV lock cannot broadcast until all refund co-signatures are verified".into());
            }
        }
        let f_ref = FundingRef {
            txid: prep.txid.clone(),
            main: 0,
            fee: fee_out.as_ref().map(|_| 1),
            beef: None,
        };
        // Persist custody journal & funding outpoint BEFORE broadcasting (`HC-S23-03`, `HC-S23-04`).
        journal_swap_lock(
            services,
            summary,
            &agreed,
            r.role,
            "own",
            &f_ref.txid,
            f_ref.main,
            main_out.amount,
            None,
            main_refund_rec,
        );
        if let (Some(ref fo), Some(fv)) = (&fee_out, f_ref.fee) {
            journal_swap_lock(
                services,
                summary,
                &agreed,
                r.role,
                "fee",
                &f_ref.txid,
                fv,
                fo.amount,
                None,
                fee_refund_rec,
            );
        }
        update_swap(services, &r.terms.swap_id, |x| {
            x.own.funding = Some(f_ref.clone());
            x.own.pending_broadcast = true;
            x.own.funding_started_at = Some(now_ms());
            true
        });
        match services
            .engine
            .rebroadcast_tx_now(&summary.account_id, summary.generation, &prep.txid)
            .await
            .map_err(|e| e.to_string())?
        {
            handcash_engine::RebroadcastResult::Accepted { .. }
            | handcash_engine::RebroadcastResult::Queued { .. } => {
                update_swap(services, &r.terms.swap_id, |x| {
                    x.own.pending_broadcast = false;
                    true
                });
            }
            handcash_engine::RebroadcastResult::Rejected { reason, .. }
            | handcash_engine::RebroadcastResult::Unavailable { reason, .. } => {
                return Err(format!("Prepared BSV swap lock failed to broadcast: {reason}"));
            }
        }
        (f_ref, Some(prep.beef))
    } else if leg.chain == MarketCoin::ArcUsd {
        // HC-S23-02: Hard-refuse keyless Arc USDC HTLC funding until a real
        // keyed/contract EVM HTLC escrow is built — never send real USDC to a
        // keyless keccak-derived address.
        return Err(
            "ARC_USDC_HTLC_UNSUPPORTED: Direct Arc USDC HTLC funding is disabled until a smart-contract escrow is deployed; refusing to send USDC to a keyless address."
                .to_string(),
        );
    } else {
        let client = coin_client(endpoints)?;
        let (f_ref, raw_hex) = if let (Some(existing_f), Some(existing_raw)) =
            (r.own.funding.clone(), r.own.pending_raw_tx.clone())
        {
            // Crash-recovery path: rebroadcast the already-persisted signed lock tx without double-spending (`HC-S23-03`).
            (existing_f, existing_raw)
        } else {
            let own_addr = derive_native_coin_address(root, leg.chain, false)?;
            let raw_utxos = client.address_utxos(leg.chain, &own_addr).await?;
            let unreserved =
                crate::coin_wallet::filter_unreserved_coin_utxos(services, summary, leg.chain, raw_utxos);
            let own_script = address_to_coin_locking_script(leg.chain, &own_addr)?;
            // Verify DOGE raw parent transactions before legacy SIGHASH_ALL signing (`HC-S26-01`).
            let utxos = client
                .verify_utxos_from_prev_txs(leg.chain, &own_script, &unreserved)
                .await?;
            let fee_rate = client.fee_rate(leg.chain).await;
            let mut outs = vec![(main_out.script_pub_key.clone(), main_out.amount as u64)];
            if let Some(ref f) = fee_out {
                outs.push((f.script_pub_key.clone(), f.amount as u64));
            }
            let (tx, raw_hex, local_txid, fee) =
                build_and_sign_coin_tx(leg.chain, root, &utxos, &outs, fee_rate)?;
            let change_vout = (tx.outputs.len() > outs.len()).then(|| {
                let idx = outs.len() as u32;
                (idx, tx.outputs[idx as usize].value)
            });
            let total_locked: u64 = outs.iter().map(|(_, v)| *v).sum();
            // Atomically reserve non-BSV UTXOs BEFORE broadcast (`HC-S23-08`).
            crate::coin_wallet::reserve_coin_utxos_pre_broadcast(
                services,
                summary,
                leg.chain,
                &tx,
                &local_txid,
                &raw_hex,
                main_out.address.as_deref().unwrap_or("swap-htlc"),
                total_locked,
                fee,
                change_vout,
                Some(format!("swap-lock:{}", r.terms.swap_id)),
            )?;
            // Always record locally computed txid and persist BEFORE broadcast (`HC-S23-03`, `HC-S26-02`).
            let f_ref = FundingRef {
                txid: local_txid,
                main: 0,
                fee: fee_out.as_ref().map(|_| 1),
                beef: None,
            };
            journal_swap_lock(
                services,
                summary,
                &agreed,
                r.role,
                "own",
                &f_ref.txid,
                f_ref.main,
                main_out.amount,
                None,
                None,
            );
            if let (Some(ref fo), Some(fv)) = (&fee_out, f_ref.fee) {
                journal_swap_lock(
                    services,
                    summary,
                    &agreed,
                    r.role,
                    "fee",
                    &f_ref.txid,
                    fv,
                    fo.amount,
                    None,
                    None,
                );
            }
            update_swap(services, &r.terms.swap_id, |x| {
                x.own.funding = Some(f_ref.clone());
                x.own.pending_raw_tx = Some(raw_hex.clone());
                x.own.pending_broadcast = true;
                x.own.funding_started_at = Some(now_ms());
                true
            });
            (f_ref, raw_hex)
        };
        let _ = client.broadcast(leg.chain, &raw_hex).await?;
        crate::coin_wallet::mark_coin_payment_status(
            services,
            summary,
            leg.chain,
            &f_ref.txid,
            "sent",
            None,
        );
        update_swap(services, &r.terms.swap_id, |x| {
            x.own.pending_raw_tx = None;
            x.own.pending_broadcast = false;
            true
        });
        (f_ref, None)
    };
    let _ = announce_funded(services, root, r, &funding, beef_b64.as_deref(), endpoints).await;
    let _ = summary;
    Ok(())
}

/// Build a lean single-tx Atomic BEEF containing only `txid` when full ancestry exceeds the BRC-33 body limit.
pub fn lean_bsv_lock_beef(full_beef_b64: &str, txid: &str) -> Option<String> {
    let raw = BASE64.decode(full_beef_b64).ok()?;
    let beef = Beef::from_bytes(&raw).ok()?;
    let tx = beef.find_tx(txid)?;
    let tx_bytes = tx.to_bytes().ok()?;
    let mut lean = Beef::default();
    lean.merge_raw_tx(&tx_bytes).ok()?;
    let out = lean.to_atomic_bytes(txid).ok()?;
    Some(BASE64.encode(out))
}

async fn announce_funded(
    services: &AppServices,
    root: &SecretKeyBytes,
    r: &SettleRecord,
    funding: &FundingRef,
    beef: Option<&str>,
    endpoints: &SettleEndpoints,
) -> Result<(), String> {
    let leg = match own_leg_id(r.role) {
        SwapLegId::Taker => "taker",
        SwapLegId::Maker => "maker",
    };
    let msg = SettleMessage::Funded {
        swap_id: r.terms.swap_id.clone(),
        leg: leg.into(),
        txid: funding.txid.clone(),
        main: funding.main,
        fee: funding.fee,
        beef: beef.map(ToString::to_string),
    };
    if let Err(err) = send_settle_message(services, root, &r.counterparty, &msg, endpoints).await {
        if err.contains("413") {
            if let Some(lean) = beef.and_then(|b| lean_bsv_lock_beef(b, &funding.txid)) {
                let lean_msg = SettleMessage::Funded {
                    swap_id: r.terms.swap_id.clone(),
                    leg: leg.into(),
                    txid: funding.txid.clone(),
                    main: funding.main,
                    fee: funding.fee,
                    beef: Some(lean),
                };
                send_settle_message(services, root, &r.counterparty, &lean_msg, endpoints).await?;
            } else {
                return Err(err);
            }
        } else {
            return Err(err);
        }
    }
    update_swap(services, &r.terms.swap_id, |x| {
        x.own.funded_sent_at = Some(now_ms());
        true
    });
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwapCustodyEntry {
    outpoint: String,
    swap_id: String,
    role: SwapRole,
    side: String, // "own" | "fee" | "peer"
    amount: String,
    terms: SwapTerms,
    maker_pub: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    spent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_template: Option<StoredClaimTemplate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refund: Option<BsvRefundRecord>,
}

fn custody_journal_key(summary: &SessionSummary) -> String {
    format!(
        "{SWAP_CUSTODY_JOURNAL_KEY_BASE}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.to_ascii_lowercase()
    )
}

#[allow(clippy::too_many_arguments)]
fn journal_swap_lock(
    services: &AppServices,
    summary: &SessionSummary,
    agreed: &AgreedTerms,
    role: SwapRole,
    side: &str,
    txid: &str,
    vout: u32,
    amount: u128,
    claim_template: Option<StoredClaimTemplate>,
    refund: Option<BsvRefundRecord>,
) {
    let key = custody_journal_key(summary);
    let outpoint = format!("{txid}.{vout}");
    let _ = services.durable.update_json::<Vec<SwapCustodyEntry>, _, _>(
        &key,
        Vec::new,
        |entries| {
            if let Some(existing) = entries.iter_mut().find(|e| e.outpoint == outpoint) {
                if claim_template.is_some() {
                    existing.claim_template = claim_template;
                }
                if refund.is_some() {
                    existing.refund = refund;
                }
            } else {
                entries.push(SwapCustodyEntry {
                    outpoint,
                    swap_id: agreed.terms.swap_id.clone(),
                    role,
                    side: side.into(),
                    amount: amount.to_string(),
                    terms: agreed.terms.clone(),
                    maker_pub: agreed.maker_pub.clone(),
                    spent: false,
                    claim_template,
                    refund,
                });
            }
            Ok(())
        },
    );
}

fn mark_custody_lock_spent(services: &AppServices, summary: &SessionSummary, txid: &str, vout: u32) {
    let key = custody_journal_key(summary);
    let outpoint = format!("{txid}.{vout}");
    let _ = services.durable.update_json::<Vec<SwapCustodyEntry>, _, _>(
        &key,
        Vec::new,
        |entries| {
            for e in entries.iter_mut() {
                if e.outpoint == outpoint && !e.spent {
                    e.spent = true;
                }
            }
            Ok(())
        },
    );
}

/// Rebuild any missing swap records from the durable swap custody journal (`replaySwapCustody`).
pub fn replay_swap_custody(services: &AppServices) -> usize {
    let Some(summary) = services.current_session_summary() else {
        return 0;
    };
    let key = custody_journal_key(&summary);
    let entries: Vec<SwapCustodyEntry> = services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if entries.is_empty() {
        return 0;
    }
    let now = now_ms();
    update_settle_state(services, |state| {
        let kept: HashSet<String> = state.swaps.keys().cloned().collect();
        let mut rebuilt = 0usize;
        for e in entries {
            if e.spent || kept.contains(&e.swap_id) {
                continue;
            }
            let Some((txid, vout_s)) = e.outpoint.split_once('.') else {
                continue;
            };
            let Ok(vout) = vout_s.parse::<u32>() else {
                continue;
            };
            let counterparty = match e.role {
                SwapRole::Taker => e.terms.offer.offer.maker.to_ascii_lowercase(),
                SwapRole::Maker => e.terms.taker.to_ascii_lowercase(),
            };
            let rec = state.swaps.entry(e.swap_id.clone()).or_insert_with(|| {
                rebuilt += 1;
                SettleRecord {
                    v: 1,
                    role: e.role,
                    counterparty,
                    terms: e.terms.clone(),
                    maker_pub: Some(e.maker_pub.clone()),
                    accepted: true,
                    declined: None,
                    secret: None,
                    own: OwnLeg::default(),
                    peer: PeerLeg::default(),
                    phase: Some("locked".into()),
                    waiting: None,
                    outcome: None,
                    settled_at: None,
                    fee_reported_at: None,
                    last_error: None,
                    created_at: now,
                    updated_at: now,
                }
            });
            match e.side.as_str() {
                "own" => {
                    let cur_fee = rec.own.funding.as_ref().and_then(|f| f.fee);
                    rec.own.funding = Some(FundingRef {
                        txid: txid.to_string(),
                        main: vout,
                        fee: cur_fee,
                        beef: None,
                    });
                    if let Some(rf) = e.refund {
                        let list = rec.own.refunds.get_or_insert_with(Vec::new);
                        if !list.iter().any(|x| x.vout == rf.vout) {
                            list.push(rf);
                            list.sort_by_key(|x| x.vout);
                        }
                    }
                }
                "fee" => {
                    if let Some(ref mut f) = rec.own.funding {
                        f.fee = Some(vout);
                    }
                    if let Some(rf) = e.refund {
                        let list = rec.own.refunds.get_or_insert_with(Vec::new);
                        if !list.iter().any(|x| x.vout == rf.vout) {
                            list.push(rf);
                            list.sort_by_key(|x| x.vout);
                        }
                    }
                }
                "peer" => {
                    rec.peer.funding = Some(FundingRef {
                        txid: txid.to_string(),
                        main: vout,
                        fee: None,
                        beef: None,
                    });
                    if let Some(tpl) = e.claim_template {
                        rec.peer.claim_template = Some(tpl);
                    }
                }
                _ => {}
            }
        }
        Ok(rebuilt)
    })
    .unwrap_or(0)
}

async fn arm_claim_tower(
    services: &AppServices,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    r: &SettleRecord,
    endpoints: &SettleEndpoints,
) -> Result<(), String> {
    if r.role != SwapRole::Maker
        || r.secret.is_some()
        || r.outcome.is_some()
        || r.own.funding.is_none()
        || r.peer.funding.is_none()
        || !r.peer.buried
        || r.peer.refused.is_some()
        || r.peer.claimed
    {
        return Ok(());
    }
    let now = now_ms();
    if let Some(ref t) = r.peer.tower {
        if t.done || now - t.tried_at < TOWER_RETRY_MS {
            return Ok(());
        }
    }
    let agreed = agreed_terms(&r.terms, r.maker_pub.as_deref())
        .ok_or_else(|| "missing maker pub".to_string())?;
    let (tl, ml) = swap_legs(&agreed.terms)?;
    let peer_leg = tl; // Maker's peer is Taker
    let own_leg = ml;
    let (peer_main, _) = leg_outputs(&agreed, SwapLegId::Taker)?;
    let (own_main, _) = leg_outputs(&agreed, SwapLegId::Maker)?;
    let Some(peer_funding) = r.peer.funding.as_ref() else {
        return Err("missing peer funding".into());
    };
    let Some(own_funding) = r.own.funding.as_ref() else {
        return Err("missing own funding".into());
    };
    let held = r.peer.tower.as_ref().map(|t| t.held.clone()).unwrap_or_default();

    let template = if let Some(ref tpl) = r.peer.claim_template {
        tpl.clone()
    } else {
        let key = settle_key_of(root, &r.terms, r.role)?;
        let coin_utxo = HtlcCoin {
            txid: peer_funding.txid.clone(),
            vout: peer_funding.main,
            amount: peer_main.amount as u64,
            script: peer_main.script.clone(),
        };
        let (to_script, remittance, fee_rate) = if peer_leg.chain == MarketCoin::Bsv {
            let (sc, rem) = derive_bsv_self_output(summary, root)?;
            (sc, Some(rem), BSV_FEE_PER_BYTE)
        } else {
            let own_addr = derive_native_coin_address(root, peer_leg.chain, false)?;
            let sc = address_to_coin_locking_script(peer_leg.chain, &own_addr)?;
            let fr = match coin_client(endpoints) {
                Ok(c) => c.fee_rate(peer_leg.chain).await,
                Err(_) => match peer_leg.chain {
                    MarketCoin::Doge => 1_000.0,
                    MarketCoin::Btc => 5.0,
                    MarketCoin::Bch => 1.0,
                    _ => 2.0,
                },
            };
            (sc, None, fr)
        };
        let tpl = presign_claim(peer_leg.chain, &coin_utxo, &to_script, &key, fee_rate)?;
        let stored = StoredClaimTemplate {
            chain: tpl.chain,
            hex: tpl.hex,
            secret_at: tpl.secret_at,
            remittance,
        };
        journal_swap_lock(
            services,
            summary,
            &agreed,
            r.role,
            "peer",
            &peer_funding.txid,
            peer_funding.main,
            peer_main.amount,
            Some(stored.clone()),
            None,
        );
        update_swap(services, &r.terms.swap_id, |x| {
            x.peer.claim_template = Some(stored.clone());
            true
        });
        stored
    };

    let ticket = ClaimTicket {
        v: 1,
        watch: ClaimTicketWatch {
            chain: own_leg.chain.as_str().into(),
            txid: own_funding.txid.clone(),
            vout: own_funding.main,
            script: encode_hex(&own_main.script),
        },
        hash: r.terms.hash.clone(),
        claim: ClaimTicketClaim {
            chain: template.chain.clone(),
            hex: template.hex.clone(),
            secret_at: template.secret_at,
            script: encode_hex(&peer_main.script),
        },
        until: peer_leg.locktime,
    };
    let origins: Vec<String> = endpoints.tower_origins.clone().unwrap_or_else(|| {
        let mut set = HashSet::new();
        let mut list = Vec::new();
        for o in [
            default_messagebox_base(services).trim_end_matches('/').to_string(),
            PUBLIC_BRC_CLOUD_ORIGIN.trim_end_matches('/').to_string(),
        ] {
            if set.insert(o.clone()) {
                list.push(o);
            }
        }
        list
    });
    let client = http_client()?;
    let mut now_held = held;
    let mut all_done = true;
    for origin in origins {
        if now_held.contains(&origin) {
            continue;
        }
        let url = format!("{}{CLAIM_TOWER_PATH}", origin.trim_end_matches('/'));
        match client.post(&url).json(&ticket).send().await {
            Ok(res) if res.status().is_success() => now_held.push(origin),
            Ok(res) if matches!(res.status().as_u16(), 400 | 404 | 405) => {} // permanent
            _ => all_done = false,
        }
    }
    update_swap(services, &r.terms.swap_id, |x| {
        x.peer.tower = Some(TowerState {
            tried_at: now,
            held: now_held.clone(),
            done: all_done,
            skipped: None,
        });
        true
    });
    Ok(())
}

async fn report_fee_if_ready(
    services: &AppServices,
    r: &SettleRecord,
    endpoints: &SettleEndpoints,
) {
    if r.fee_reported_at.is_some() || r.outcome.is_some() {
        return;
    }
    let Some(ref fee_w) = r.terms.fee else {
        return;
    };
    let Some(agreed) = agreed_terms(&r.terms, r.maker_pub.as_deref()) else {
        return;
    };
    let fee_leg_id = if fee_w.leg == "taker" {
        SwapLegId::Taker
    } else {
        SwapLegId::Maker
    };
    let funding = if fee_leg_id == own_leg_id(r.role) {
        r.own.funding.as_ref()
    } else if r.peer.buried && r.peer.refused.is_none() {
        r.peer.funding.as_ref()
    } else {
        None
    };
    let (Some(funding), Some(fee_vout)) = (funding, funding.and_then(|f| f.fee)) else {
        return;
    };
    let Ok((tl, ml)) = swap_legs(&agreed.terms) else {
        return;
    };
    let leg = if fee_leg_id == SwapLegId::Taker { tl } else { ml };
    let (payer_pub, payee_pub) = match leg.payer {
        SwapRole::Taker => (agreed.terms.taker_pub.clone(), agreed.maker_pub.clone()),
        SwapRole::Maker => (agreed.maker_pub.clone(), agreed.terms.taker_pub.clone()),
    };
    let report = FeeLockReport {
        v: agreed.terms.v,
        chain: leg.chain.as_str().into(),
        txid: funding.txid.clone(),
        vout: fee_vout,
        main_vout: funding.main,
        amount: leg.fee.to_string(),
        hash: r.terms.hash.clone(),
        payer_pub,
        payee_pub,
        locktime: leg.locktime,
    };
    let origin = endpoints
        .fee_origin
        .clone()
        .unwrap_or_else(|| PUBLIC_BRC_CLOUD_ORIGIN.trim_end_matches('/').to_string());
    if let Ok(client) = http_client() {
        let url = format!("{origin}{SWAP_FEES_PATH}");
        if let Ok(res) = client.post(&url).json(&report).send().await {
            if res.status().is_success() || res.status().as_u16() == 400 {
                update_swap(services, &r.terms.swap_id, |x| {
                    x.fee_reported_at = Some(now_ms());
                    true
                });
            }
        }
    }
}

async fn execute_claim(
    services: &AppServices,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    r: &SettleRecord,
    endpoints: &SettleEndpoints,
) -> Result<(), String> {
    let agreed = agreed_terms(&r.terms, r.maker_pub.as_deref())
        .ok_or_else(|| "missing maker pub".to_string())?;
    let leg_id = peer_leg_id(r.role);
    let (tl, ml) = swap_legs(&agreed.terms)?;
    let leg = if leg_id == SwapLegId::Taker { tl } else { ml };
    let (main_out, _) = leg_outputs(&agreed, leg_id)?;
    let funding = r
        .peer
        .funding
        .as_ref()
        .ok_or_else(|| "missing peer funding".to_string())?;
    let secret: [u8; 32] = if r.role == SwapRole::Taker {
        swap_secret(root, &r.terms.swap_id)?
    } else {
        let s_hex = r
            .secret
            .as_deref()
            .ok_or_else(|| "maker missing secret".to_string())?;
        let raw = decode_hex(s_hex).map_err(|e| e.to_string())?;
        raw.try_into()
            .map_err(|_| "secret must be 32 bytes".to_string())?
    };
    if secret_hash_hex(&secret) != r.terms.hash {
        return Err("secret does not open this swap".into());
    }

    let (txid, hex) = if let (SwapRole::Maker, Some(tpl)) = (r.role, r.peer.claim_template.as_ref()) {
        let (filled_hex, filled_txid, _val) = fill_claim(
            &ClaimTemplate {
                chain: tpl.chain.clone(),
                hex: tpl.hex.clone(),
                secret_at: tpl.secret_at,
            },
            &secret,
            &r.terms.hash,
        )?;
        update_swap(services, &r.terms.swap_id, |x| {
            x.peer.claim = Some(TxHexRef {
                txid: filled_txid.clone(),
                hex: filled_hex.clone(),
            });
            true
        });
        if leg.chain == MarketCoin::Bsv {
            let rem = tpl
                .remittance
                .as_ref()
                .ok_or_else(|| "presigned BSV claim missing remittance".to_string())?;
            commit_bsv_htlc_spend(
                services,
                summary,
                root,
                &filled_txid,
                &filled_hex,
                funding.beef.as_deref(),
                rem,
                "claim",
            )
            .await?;
        } else {
            let client = coin_client(endpoints)?;
            let _ = client.broadcast(leg.chain, &filled_hex).await?;
        }
        (filled_txid, filled_hex)
    } else {
        let key = settle_key_of(root, &r.terms, r.role)?;
        let coin_utxo = HtlcCoin {
            txid: funding.txid.clone(),
            vout: funding.main,
            amount: main_out.amount as u64,
            script: main_out.script.clone(),
        };
        if leg.chain == MarketCoin::Bsv {
            let (to_script, rem) = derive_bsv_self_output(summary, root)?;
            let signed = sign_htlc_spend(
                MarketCoin::Bsv,
                &[coin_utxo],
                &to_script,
                &key,
                &HtlcSpendPath::Claim { preimage: secret },
                None,
                BSV_FEE_PER_BYTE,
            )?;
            update_swap(services, &r.terms.swap_id, |x| {
                x.peer.claim = Some(TxHexRef {
                    txid: signed.txid.clone(),
                    hex: signed.hex.clone(),
                });
                true
            });
            commit_bsv_htlc_spend(
                services,
                summary,
                root,
                &signed.txid,
                &signed.hex,
                funding.beef.as_deref(),
                &rem,
                "claim",
            )
            .await?;
            (signed.txid, signed.hex)
        } else {
            let client = coin_client(endpoints)?;
            let own_addr = derive_native_coin_address(root, leg.chain, false)?;
            let to_script = address_to_coin_locking_script(leg.chain, &own_addr)?;
            let fee_rate = client.fee_rate(leg.chain).await;
            let signed = sign_htlc_spend(
                leg.chain,
                &[coin_utxo],
                &to_script,
                &key,
                &HtlcSpendPath::Claim { preimage: secret },
                None,
                fee_rate,
            )?;
            update_swap(services, &r.terms.swap_id, |x| {
                x.peer.claim = Some(TxHexRef {
                    txid: signed.txid.clone(),
                    hex: signed.hex.clone(),
                });
                true
            });
            let _ = client.broadcast(leg.chain, &signed.hex).await?;
            (signed.txid, signed.hex)
        }
    };

    let _ = (txid, hex);
    mark_custody_lock_spent(services, summary, &funding.txid, funding.main);
    update_swap(services, &r.terms.swap_id, |x| {
        x.peer.claimed = true;
        true
    });
    if r.role == SwapRole::Taker {
        let _ = send_settle_message(
            services,
            root,
            &r.counterparty,
            &SettleMessage::Secret {
                swap_id: r.terms.swap_id.clone(),
                secret: encode_hex(&secret),
            },
            endpoints,
        )
        .await;
    }
    Ok(())
}

async fn execute_refund(
    services: &AppServices,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    r: &SettleRecord,
    fee_only: bool,
    endpoints: &SettleEndpoints,
) -> Result<(), String> {
    let agreed = agreed_terms(&r.terms, r.maker_pub.as_deref())
        .ok_or_else(|| "missing maker pub".to_string())?;
    let leg_id = own_leg_id(r.role);
    let (tl, ml) = swap_legs(&agreed.terms)?;
    let leg = if leg_id == SwapLegId::Taker { tl } else { ml };
    let (main_out, fee_out) = leg_outputs(&agreed, leg_id)?;
    let funding = r
        .own
        .funding
        .as_ref()
        .ok_or_else(|| "missing own funding".to_string())?;
    let key = settle_key_of(root, &r.terms, r.role)?;

    let mut coins = Vec::new();
    let mut includes_main = false;
    let mut includes_fee = false;
    if !fee_only && !r.own.refunded {
        coins.push(HtlcCoin {
            txid: funding.txid.clone(),
            vout: funding.main,
            amount: main_out.amount as u64,
            script: main_out.script.clone(),
        });
        includes_main = true;
    }
    if let (Some(ref fo), Some(fv)) = (&fee_out, funding.fee) {
        if r.own.fee_settled.is_none() {
            coins.push(HtlcCoin {
                txid: funding.txid.clone(),
                vout: fv,
                amount: fo.amount as u64,
                script: fo.script.clone(),
            });
            includes_fee = true;
        }
    }
    if coins.is_empty() {
        return Ok(());
    }

    let label = if fee_only { "fee refund" } else { "refund" };
    if leg.chain == MarketCoin::Bsv {
        let source_beef = r
            .own
            .prepared
            .as_ref()
            .map(|p| p.beef.as_str())
            .or(funding.beef.as_deref());
        if r.terms.v == 1 {
            let presigned = r
                .own
                .refunds
                .as_ref()
                .ok_or_else(|| "v1 BSV refund missing presigned cosignatures".to_string())?;
            for coin in &coins {
                let rf = presigned
                    .iter()
                    .find(|p| p.vout == coin.vout)
                    .ok_or_else(|| format!("v1 BSV refund missing cosig record for vout {}", coin.vout))?;
                let cosig_hex = rf
                    .cosig
                    .as_deref()
                    .ok_or_else(|| format!("v1 BSV refund cosig not received for vout {}", coin.vout))?;
                let cosig = decode_hex(cosig_hex).map_err(|e| e.to_string())?;
                let to_script = decode_hex(&rf.to).map_err(|e| e.to_string())?;
                let fixed_val = rf
                    .value
                    .parse::<u64>()
                    .map_err(|e| format!("invalid presigned refund value: {e}"))?;
                // Re-verify counterparty co-signature binding against actual funded outpoint (`HC-S23-04`).
                let cosign_pub_hex = if r.role == SwapRole::Taker {
                    &agreed.maker_pub
                } else {
                    &agreed.terms.taker_pub
                };
                let cp33: [u8; 33] = decode_hex(cosign_pub_hex)
                    .map_err(|e| e.to_string())?
                    .try_into()
                    .map_err(|_| "invalid v1 cosigner pubkey length".to_string())?;
                if !bsv_cosign_valid(coin, &to_script, fixed_val, leg.locktime, &cp33, cosig_hex) {
                    return Err(format!(
                        "v1 BSV refund co-signature does not verify for funded outpoint {}:{}",
                        coin.txid, coin.vout
                    ));
                }
                let signed = sign_htlc_spend(
                    MarketCoin::Bsv,
                    std::slice::from_ref(coin),
                    &to_script,
                    &key,
                    &HtlcSpendPath::Refund {
                        locktime: leg.locktime,
                        cosigs: Some(vec![cosig]),
                    },
                    Some(fixed_val),
                    BSV_FEE_PER_BYTE,
                )?;
                let is_fee_vout = funding.fee == Some(coin.vout);
                update_swap(services, &r.terms.swap_id, |x| {
                    let tref = TxHexRef {
                        txid: signed.txid.clone(),
                        hex: signed.hex.clone(),
                    };
                    if is_fee_vout {
                        x.own.fee_refund = Some(tref);
                    } else {
                        x.own.refund = Some(tref);
                    }
                    true
                });
                commit_bsv_htlc_spend(
                    services,
                    summary,
                    root,
                    &signed.txid,
                    &signed.hex,
                    source_beef,
                    &rf.remittance,
                    if is_fee_vout { "fee refund" } else { "refund" },
                )
                .await?;
            }
        } else {
            let (to_script, rem) = derive_bsv_self_output(summary, root)?;
            let signed = sign_htlc_spend(
                MarketCoin::Bsv,
                &coins,
                &to_script,
                &key,
                &HtlcSpendPath::Refund {
                    locktime: leg.locktime,
                    cosigs: None,
                },
                None,
                BSV_FEE_PER_BYTE,
            )?;
            update_swap(services, &r.terms.swap_id, |x| {
                let tref = TxHexRef {
                    txid: signed.txid.clone(),
                    hex: signed.hex.clone(),
                };
                if fee_only {
                    x.own.fee_refund = Some(tref);
                } else {
                    x.own.refund = Some(tref);
                }
                true
            });
            commit_bsv_htlc_spend(
                services,
                summary,
                root,
                &signed.txid,
                &signed.hex,
                source_beef,
                &rem,
                label,
            )
            .await?;
        }
    } else {
        let client = coin_client(endpoints)?;
        let own_addr = derive_native_coin_address(root, leg.chain, false)?;
        let to_script = address_to_coin_locking_script(leg.chain, &own_addr)?;
        let fee_rate = client.fee_rate(leg.chain).await;
        let signed = sign_htlc_spend(
            leg.chain,
            &coins,
            &to_script,
            &key,
            &HtlcSpendPath::Refund {
                locktime: leg.locktime,
                cosigs: None,
            },
            None,
            fee_rate,
        )?;
        update_swap(services, &r.terms.swap_id, |x| {
            let tref = TxHexRef {
                txid: signed.txid.clone(),
                hex: signed.hex.clone(),
            };
            if fee_only {
                x.own.fee_refund = Some(tref);
            } else {
                x.own.refund = Some(tref);
            }
            true
        });
        let _ = client.broadcast(leg.chain, &signed.hex).await?;
    }
    if includes_main {
        mark_custody_lock_spent(services, summary, &funding.txid, funding.main);
    }
    if includes_fee {
        if let Some(fv) = funding.fee {
            mark_custody_lock_spent(services, summary, &funding.txid, fv);
        }
    }
    update_swap(services, &r.terms.swap_id, |x| {
        if includes_main {
            x.own.refunded = true;
        }
        if includes_fee {
            x.own.fee_settled = Some("refunded".into());
        }
        true
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// Box Intake (`settleIntake.ts`)
// ---------------------------------------------------------------------------

async fn intake_take(
    services: &AppServices,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    sender: &str,
    terms: SwapTerms,
    endpoints: &SettleEndpoints,
) {
    let self_ik = summary.identity_key.to_ascii_lowercase();
    let swap_id = terms.swap_id.clone();
    if let Err(reason) = check_take(&terms, &self_ik, now_ms(), root) {
        let _ = send_settle_message(
            services,
            root,
            sender,
            &SettleMessage::Decline {
                swap_id,
                reason: reason.into(),
            },
            endpoints,
        )
        .await;
        return;
    }
    if !terms.taker.eq_ignore_ascii_case(sender) {
        let _ = send_settle_message(
            services,
            root,
            sender,
            &SettleMessage::Decline {
                swap_id,
                reason: "sender".into(),
            },
            endpoints,
        )
        .await;
        return;
    }
    let state = read_settle_state(services);
    if state.swaps.contains_key(&swap_id) {
        return;
    }
    let published = state.offers.get(&terms.offer.offer.nonce).cloned();
    let all_swaps: Vec<&SettleRecord> = state.swaps.values().collect();
    let (left, used_up) = match judge_take_room(published.as_ref(), &all_swaps, &terms) {
        Ok(v) => v,
        Err(reason) => {
            let _ = send_settle_message(
                services,
                root,
                sender,
                &SettleMessage::Decline {
                    swap_id,
                    reason: reason.into(),
                },
                endpoints,
            )
            .await;
            return;
        }
    };
    if can_lock(services, SwapRole::Maker, &terms, endpoints).await.is_err() {
        let _ = send_settle_message(
            services,
            root,
            sender,
            &SettleMessage::Decline {
                swap_id,
                reason: "insufficient".into(),
            },
            endpoints,
        )
        .await;
        return;
    }
    let maker_pub = if terms.v == 2 {
        terms.maker_pub.clone().unwrap_or_default()
    } else {
        match swap_settle_pub(root, &swap_id) {
            Ok(p) => p,
            Err(_) => return,
        }
    };
    let now = now_ms();
    let rec = SettleRecord {
        v: 1,
        role: SwapRole::Maker,
        counterparty: sender.to_ascii_lowercase(),
        terms: terms.clone(),
        maker_pub: Some(maker_pub.clone()),
        accepted: true,
        declined: None,
        secret: None,
        own: OwnLeg::default(),
        peer: PeerLeg::default(),
        phase: Some("negotiating".into()),
        waiting: Some(WaitingInfo {
            for_what: SettleWait::PeerFunding,
            until: Some(taker_lock_seen_by(&terms) * 1000),
        }),
        outcome: None,
        settled_at: None,
        fee_reported_at: None,
        last_error: None,
        created_at: now,
        updated_at: now,
    };
    let inserted = update_settle_state(services, |st| {
        if st.swaps.contains_key(&swap_id) {
            return Ok(false);
        }
        st.swaps.insert(swap_id.clone(), rec);
        if used_up {
            if let Some(held) = st.offers.get_mut(&terms.offer.offer.nonce) {
                if held.state == "open" {
                    held.state = "taken".into();
                    held.swap_id = Some(swap_id.clone());
                }
            }
        }
        Ok(true)
    })
    .unwrap_or(false);
    if !inserted {
        return;
    }
    let _ = send_settle_message(
        services,
        root,
        sender,
        &SettleMessage::Accept { swap_id, maker_pub },
        endpoints,
    )
    .await;

    // Update offer book listing (cancel if used up, else report filled amount).
    if let Some(pub_off) = published {
        let max_g = pub_off.offer.offer.max_get.parse::<u128>().unwrap_or(0);
        let filled = max_g.saturating_sub(left);
        if used_up {
            let _ = cancel_swap_offer(&pub_off.offer.offer.nonce, root).await;
        } else {
            let prev = pub_off
                .filled_reported
                .as_deref()
                .and_then(|s| s.parse::<u128>().ok())
                .unwrap_or(0);
            if filled > prev {
                if report_swap_offer_filled(&pub_off.offer.offer.nonce, filled, root)
                    .await
                    .is_ok()
                {
                    let _ = update_settle_state(services, |st| {
                        if let Some(h) = st.offers.get_mut(&pub_off.offer.offer.nonce) {
                            h.filled_reported = Some(filled.to_string());
                        }
                        Ok(())
                    });
                }
            }
        }
    }
}

async fn intake_message(
    services: &AppServices,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    sender: &str,
    msg: SettleMessage,
    endpoints: &SettleEndpoints,
) {
    match msg {
        SettleMessage::Take { terms } => {
            intake_take(services, summary, root, sender, terms, endpoints).await;
        }
        SettleMessage::Accept { swap_id, maker_pub } => {
            update_swap(services, &swap_id, |r| {
                if r.role != SwapRole::Taker || r.accepted || r.declined.is_some() {
                    return false;
                }
                if !r.counterparty.eq_ignore_ascii_case(sender) {
                    return false;
                }
                if r.terms.v == 2 && r.terms.maker_pub.as_deref() != Some(maker_pub.as_str()) {
                    return false;
                }
                r.accepted = true;
                if r.terms.v == 1 {
                    r.maker_pub = Some(maker_pub);
                }
                true
            });
        }
        SettleMessage::Decline { swap_id, reason } | SettleMessage::Abort { swap_id, reason } => {
            update_swap(services, &swap_id, |r| {
                if !r.counterparty.eq_ignore_ascii_case(sender) || r.declined.is_some() {
                    return false;
                }
                if r.own.funding.is_some() || r.own.prepared.is_some() {
                    if r.terms.v == 2 && r.role == SwapRole::Taker {
                        r.declined = Some(reason);
                        return true;
                    }
                    return false;
                }
                r.declined = Some(reason);
                true
            });
        }
        SettleMessage::Presign {
            swap_id,
            leg,
            txid,
            refunds,
        } => {
            let state = read_settle_state(services);
            let Some(r) = state.swaps.get(&swap_id) else {
                return;
            };
            if !r.counterparty.eq_ignore_ascii_case(sender) {
                return;
            }
            let Some(agreed) = agreed_terms(&r.terms, r.maker_pub.as_deref()) else {
                return;
            };
            if agreed.terms.v != 1 {
                return;
            }
            let peer_id = peer_leg_id(r.role);
            let expected_leg = match peer_id {
                SwapLegId::Taker => "taker",
                SwapLegId::Maker => "maker",
            };
            if leg != expected_leg {
                return;
            }
            let Ok((tl, ml)) = swap_legs(&agreed.terms) else {
                return;
            };
            let leg_info = if peer_id == SwapLegId::Taker { tl } else { ml };
            if leg_info.chain != MarketCoin::Bsv {
                return;
            }
            let Ok((main_out, fee_out)) = leg_outputs(&agreed, peer_id) else {
                return;
            };
            let mut locks = vec![main_out];
            if let Some(f) = fee_out {
                locks.push(f);
            }
            if r.declined.is_some() || r.outcome.is_some() || refunds.len() != locks.len() {
                return;
            }
            let norm_txid = txid.trim().to_ascii_lowercase();
            if norm_txid.len() != 64 || !norm_txid.bytes().all(|b| b.is_ascii_hexdigit()) {
                return;
            }
            // Bind co-signing strictly to the first (txid, refunds) tuple per swap (`HC-S23-04`).
            if let Some(ref prev_txid) = r.peer.cosigned_txid {
                if prev_txid != &norm_txid || r.peer.cosigned_refunds.as_ref() != Some(&refunds) {
                    return;
                }
            }
            let Ok(key) = swap_settle_key(root, &agreed.terms.swap_id) else {
                return;
            };
            let mut cosigs = Vec::with_capacity(locks.len());
            for (idx, (req, lock)) in refunds.iter().zip(locks.iter()).enumerate() {
                if req.vout != idx as u32 {
                    return;
                }
                let Ok(to_bytes) = decode_hex(&req.to) else {
                    return;
                };
                if to_bytes.is_empty() || to_bytes.len() > 100 {
                    return;
                }
                let Ok(val) = req.value.parse::<u64>() else {
                    return;
                };
                let expected_val = bsv_refund_value(lock.amount as u64);
                if expected_val == 0 || val != expected_val || val >= lock.amount as u64 {
                    return;
                }
                let coin = HtlcCoin {
                    txid: norm_txid.clone(),
                    vout: req.vout,
                    amount: lock.amount as u64,
                    script: lock.script.clone(),
                };
                let Ok(cs) = cosign_bsv_refund(&coin, &to_bytes, val, leg_info.locktime, &key)
                else {
                    return;
                };
                cosigs.push(cs);
            }
            update_swap(services, &swap_id, |x| {
                if x.peer.cosigned_txid.is_none() {
                    x.peer.cosigned_txid = Some(norm_txid.clone());
                    x.peer.cosigned_refunds = Some(refunds.clone());
                    true
                } else {
                    false
                }
            });
            let _ = send_settle_message(
                services,
                root,
                sender,
                &SettleMessage::Presigned {
                    swap_id,
                    leg,
                    cosigs,
                },
                endpoints,
            )
            .await;
        }
        SettleMessage::Presigned {
            swap_id,
            leg,
            cosigs,
        } => {
            update_swap(services, &swap_id, |r| {
                if !r.counterparty.eq_ignore_ascii_case(sender) {
                    return false;
                }
                let own_id = own_leg_id(r.role);
                let expected_leg = match own_id {
                    SwapLegId::Taker => "taker",
                    SwapLegId::Maker => "maker",
                };
                if leg != expected_leg {
                    return false;
                }
                let (Some(agreed), Some(prepared), Some(refunds)) = (
                    agreed_terms(&r.terms, r.maker_pub.as_deref()),
                    r.own.prepared.as_ref(),
                    r.own.refunds.as_ref(),
                ) else {
                    return false;
                };
                if cosigs.len() != refunds.len() {
                    return false;
                }
                let Ok((tl, ml)) = swap_legs(&agreed.terms) else {
                    return false;
                };
                let leg_info = if own_id == SwapLegId::Taker { tl } else { ml };
                let Ok((main_out, fee_out)) = leg_outputs(&agreed, own_id) else {
                    return false;
                };
                let mut locks = vec![main_out];
                if let Some(f) = fee_out {
                    locks.push(f);
                }
                let cosign_pub_hex = if r.role == SwapRole::Taker {
                    &agreed.maker_pub
                } else {
                    &agreed.terms.taker_pub
                };
                let Ok(cp_vec) = decode_hex(cosign_pub_hex) else {
                    return false;
                };
                let Ok(cp33): Result<[u8; 33], _> = cp_vec.try_into() else {
                    return false;
                };
                let valid = refunds.iter().enumerate().all(|(i, rf)| {
                    let (Ok(to_b), Ok(val)) = (decode_hex(&rf.to), rf.value.parse::<u64>()) else {
                        return false;
                    };
                    bsv_cosign_valid(
                        &HtlcCoin {
                            txid: prepared.txid.clone(),
                            vout: rf.vout,
                            amount: locks[i].amount as u64,
                            script: locks[i].script.clone(),
                        },
                        &to_b,
                        val,
                        leg_info.locktime,
                        &cp33,
                        &cosigs[i],
                    )
                });
                if !valid {
                    return false;
                }
                if let Some(ref mut rfs) = r.own.refunds {
                    for (rf, cs) in rfs.iter_mut().zip(cosigs.into_iter()) {
                        rf.cosig = Some(cs);
                    }
                }
                true
            });
        }
        SettleMessage::Funded {
            swap_id,
            leg,
            txid,
            main,
            fee,
            beef,
        } => {
            update_swap(services, &swap_id, |r| {
                if !r.counterparty.eq_ignore_ascii_case(sender) || r.peer.funding.is_some() {
                    return false;
                }
                let expected_leg = match peer_leg_id(r.role) {
                    SwapLegId::Taker => "taker",
                    SwapLegId::Maker => "maker",
                };
                if leg != expected_leg {
                    return false;
                }
                r.peer.funding = Some(FundingRef {
                    txid,
                    main,
                    fee,
                    beef,
                });
                if r.peer.seen_at.is_none() {
                    r.peer.seen_at = Some(now_ms());
                }
                true
            });
        }
        SettleMessage::Secret { swap_id, secret } => {
            update_swap(services, &swap_id, |r| {
                if !r.counterparty.eq_ignore_ascii_case(sender) || r.secret.is_some() {
                    return false;
                }
                let Ok(raw) = decode_hex(&secret) else {
                    return false;
                };
                let Ok(arr): Result<[u8; 32], _> = raw.try_into() else {
                    return false;
                };
                if secret_hash_hex(&arr) != r.terms.hash {
                    return false;
                }
                r.secret = Some(secret.to_ascii_lowercase());
                true
            });
        }
    }
}

async fn serve_settle_box(
    services: &AppServices,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    endpoints: &SettleEndpoints,
) {
    let base_url = endpoints
        .messagebox_base
        .clone()
        .unwrap_or_else(|| default_messagebox_base(services));
    let Ok(client) = http_client() else {
        return;
    };
    let Some(messages) = list_messages(&client, &base_url, root, SWAP_SETTLE_BOX).await else {
        return;
    };
    let mut ack_ids = Vec::new();
    let mut takes: Vec<(String, SwapTerms)> = Vec::new();
    let mut others: Vec<(String, SettleMessage)> = Vec::new();
    for m in messages {
        let msg_id = m.get("messageId").and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        });
        let (Some(body), Some(sender)) = (m.get("body").and_then(Value::as_str), listed_sender(&m))
        else {
            if let Some(id) = msg_id {
                ack_ids.push(id);
            }
            continue;
        };
        if let Some((inner, _)) = open_peer_message(root, body, Some(&sender)) {
            if let Ok(parsed) = serde_json::from_str::<SettleMessage>(&inner) {
                match parsed {
                    SettleMessage::Take { terms } => takes.push((sender, terms)),
                    other => others.push((sender, other)),
                }
            }
        }
        if let Some(id) = msg_id {
            ack_ids.push(id);
        }
    }
    // Process takes in chronological order (oldest takenAt first, matching TS settleIntake.ts).
    takes.sort_by_key(|(_, t)| t.taken_at);
    for (sender, terms) in takes {
        intake_take(services, summary, root, &sender, terms, endpoints).await;
    }
    for (sender, msg) in others {
        intake_message(services, summary, root, &sender, msg, endpoints).await;
    }
    if !ack_ids.is_empty() {
        acknowledge_messages(&client, &base_url, root, SWAP_SETTLE_BOX, &ack_ids).await;
    }
}

// ---------------------------------------------------------------------------
// Advance One Swap & Background Service Runner (`settleRunner.ts`)
// ---------------------------------------------------------------------------

/// True only once the pre-persisted own lock tx has actually been broadcast (`HC-S23-03`).
/// While `pending_raw_tx` is present or `pending_broadcast` is true, the swap remains unfunded so
/// `next_settle_step` retries `SettleStep::Fund` using the persisted tx without double-spending.
pub fn own_funding_broadcast(own: &OwnLeg) -> bool {
    own.funding.is_some() && own.pending_raw_tx.is_none() && !own.pending_broadcast
}

async fn advance_one_swap(
    services: &Arc<AppServices>,
    summary: &SessionSummary,
    root: &SecretKeyBytes,
    mut record: SettleRecord,
    endpoints: &SettleEndpoints,
) {
    let swap_id = record.terms.swap_id.clone();
    let own_funded = own_funding_broadcast(&record.own);
    let mut snap = SwapSettleMachine::resolve_state(phase_from_str(record.phase.as_deref()));
    if snap.value == SwapSettleState::Locking && own_funded {
        snap = SwapSettleMachine::transition(&snap, SwapSettleEvent::Ok);
    }
    if matches!(
        snap.value,
        SwapSettleState::Claiming | SwapSettleState::Refunding
    ) {
        snap = SwapSettleMachine::transition(
            &snap,
            SwapSettleEvent::Fail {
                error: "interrupted".into(),
            },
        );
    }

    let agreed = agreed_terms(&record.terms, record.maker_pub.as_deref());
    let Ok((tl, ml)) = swap_legs(&record.terms) else {
        return;
    };
    let (own_leg, peer_leg) = if record.role == SwapRole::Taker {
        (tl, ml)
    } else {
        (ml, tl)
    };

    // Find peer lock on chain if `funded` message hasn't arrived yet.
    if let Some(ref ag) = agreed {
        if record.peer.funding.is_none()
            && record.declined.is_none()
            && (record.role == SwapRole::Maker || own_funded)
        {
            if let Ok((pm, pf)) = leg_outputs(ag, peer_leg_id(record.role)) {
                if let Some(found) =
                    find_peer_lock_on_chain(peer_leg.chain, &pm, pf.as_ref(), endpoints).await
                {
                    if let Some(upd) = update_swap(services, &swap_id, |x| {
                        if x.peer.funding.is_some() {
                            return false;
                        }
                        x.peer.funding = Some(found.clone());
                        if x.peer.seen_at.is_none() {
                            x.peer.seen_at = Some(now_ms());
                        }
                        true
                    }) {
                        record = upd;
                    }
                }
            }
        }
    }

    let hash_bytes: [u8; 32] = match decode_hex(&record.terms.hash)
        .ok()
        .and_then(|v| v.try_into().ok())
    {
        Some(h) => h,
        None => return,
    };
    let now = now_ms();
    let now_s = now / 1000;

    // Gather chain facts.
    let mut own_spend = LegSpend::Unspent;
    let mut fee_spend: Option<LegSpend> = None;
    let mut peer_spend = LegSpend::Unspent;
    let mut peer_sighting: Option<LockSighting> = None;
    let mut own_sighting: Option<LockSighting> = None;

    if let (Some(ref ag), Some(ref of)) = (&agreed, own_funded.then_some(record.own.funding.as_ref()).flatten()) {
        if let Ok((om, ofee)) = leg_outputs(ag, own_leg_id(record.role)) {
            if !record.own.buried && !record.own.refunded {
                own_sighting = Some(
                    prove_lock(
                        services,
                        own_leg.chain,
                        &of.txid,
                        of.main,
                        &om,
                        record.own.prepared.as_ref().map(|p| p.beef.as_str()),
                        endpoints,
                    )
                    .await,
                );
            }
            let may_refund = now_s >= own_leg.locktime as i64;
            if !record.own.refunded
                && (if record.role == SwapRole::Maker {
                    record.secret.is_none() || may_refund
                } else {
                    may_refund
                })
            {
                own_spend =
                    spend_of(services, own_leg.chain, &of.txid, of.main, &hash_bytes, endpoints)
                        .await;
            }
            if let (Some(_), Some(fee_vout)) = (ofee, of.fee) {
                if record.own.fee_settled.is_none() && (record.peer.claimed || may_refund) {
                    fee_spend = Some(
                        spend_of(
                            services,
                            own_leg.chain,
                            &of.txid,
                            fee_vout,
                            &hash_bytes,
                            endpoints,
                        )
                        .await,
                    );
                }
            }
        }
    }

    if let (Some(ref ag), Some(ref pf)) = (&agreed, &record.peer.funding) {
        if record.peer.refused.is_none() {
            if let Ok((pm, pfee)) = leg_outputs(ag, peer_leg_id(record.role)) {
                if !record.peer.buried {
                    let mut s = prove_lock(
                        services,
                        peer_leg.chain,
                        &pf.txid,
                        pf.main,
                        &pm,
                        pf.beef.as_deref(),
                        endpoints,
                    )
                    .await;
                    if let LockSighting::Buried { block_time, .. } = s {
                        if record.role == SwapRole::Maker
                            && record.own.funding.is_none()
                            && taker_lock_too_late(&record.terms, block_time)
                        {
                            s = LockSighting::Refused {
                                reason: "late: taker lock landed too late".into(),
                            };
                        }
                    }
                    if let Some(ref fl) = pfee {
                        if let Some(fv) = pf.fee {
                            if let LockSighting::Refused { reason } = prove_lock(
                                services,
                                peer_leg.chain,
                                &pf.txid,
                                fv,
                                fl,
                                pf.beef.as_deref(),
                                endpoints,
                            )
                            .await
                            {
                                s = LockSighting::Refused { reason };
                            }
                        } else {
                            s = LockSighting::Refused {
                                reason: "no-fee: peer lock carries no fee output".into(),
                            };
                        }
                    }
                    peer_sighting = Some(s);
                }
                if record.role == SwapRole::Maker
                    && record.secret.is_some()
                    && !record.peer.claimed
                    && now_s >= peer_leg.locktime as i64
                {
                    peer_spend = spend_of(
                        services,
                        peer_leg.chain,
                        &pf.txid,
                        pf.main,
                        &hash_bytes,
                        endpoints,
                    )
                    .await;
                }
            }
        }
    }

    // Record gathered facts durably before acting.
    if let Some(upd) = update_swap(services, &swap_id, |rec| {
        let mut changed = false;
        if let Some(ref s) = peer_sighting {
            match s {
                LockSighting::Refused { reason } => {
                    rec.peer.refused = Some(reason.clone());
                    changed = true;
                }
                LockSighting::Buried { block_time, block_height } => {
                    if !rec.peer.buried {
                        rec.peer.buried = true;
                        rec.peer.buried_block_time = *block_time;
                        rec.peer.buried_block_height = *block_height;
                        rec.peer.buried_at = Some(now_ms());
                        rec.peer.confirmations = None;
                        changed = true;
                    }
                }
                LockSighting::Confirming { have, need } => {
                    rec.peer.confirmations = Some(ConfirmCount {
                        have: *have,
                        need: *need,
                    });
                    changed = true;
                }
                _ => {}
            }
        }
        if let Some(ref o) = own_sighting {
            match o {
                LockSighting::Buried { block_time, block_height } => {
                    if !rec.own.buried {
                        rec.own.buried = true;
                        rec.own.buried_block_time = *block_time;
                        rec.own.buried_block_height = *block_height;
                        rec.own.buried_at = Some(now_ms());
                        rec.own.confirmations = None;
                        changed = true;
                    }
                }
                LockSighting::Confirming { have, need } => {
                    rec.own.confirmations = Some(ConfirmCount {
                        have: *have,
                        need: *need,
                    });
                    changed = true;
                }
                _ => {}
            }
        }
        if let LegSpend::Claimed { secret, .. } = own_spend {
            if rec.secret.is_none() {
                rec.secret = Some(encode_hex(&secret));
                changed = true;
            }
        }
        if matches!(own_spend, LegSpend::Refunded { .. }) && !rec.own.refunded {
            rec.own.refunded = true;
            changed = true;
        }
        if matches!(peer_spend, LegSpend::Refunded { .. }) && !rec.peer.refunded {
            rec.peer.refunded = true;
            changed = true;
        }
        if let LegSpend::Claimed { ref txid, .. } = peer_spend {
            if rec.peer.claim.as_ref().map(|c| c.txid.as_str()) == Some(txid.as_str())
                && !rec.peer.claimed
            {
                rec.peer.claimed = true;
                changed = true;
            }
        }
        if let Some(ref fs) = fee_spend {
            match fs {
                LegSpend::Claimed { .. } => {
                    rec.own.fee_settled = Some("claimed".into());
                    changed = true;
                }
                LegSpend::Refunded { .. } => {
                    rec.own.fee_settled = Some("refunded".into());
                    changed = true;
                }
                _ => {}
            }
        }
        changed
    }) {
        record = upd;
    }

    report_fee_if_ready(services, &record, endpoints).await;

    let claim_next = record.role == SwapRole::Taker
        && record.peer.funding.is_some()
        && record.peer.refused.is_none()
        && !record.peer.claimed
        && record.outcome.is_none()
        && record.peer.buried;
    let peer_chain_time = if claim_next {
        chain_time_for(services, peer_leg.chain, endpoints).await
    } else {
        None
    };

    let facts = SettleFacts {
        role: record.role,
        now_ms: now_ms(),
        accepted: record.accepted,
        declined: record.declined.is_some(),
        secret_known: record.role == SwapRole::Taker || record.secret.is_some(),
        own_on_bsv: own_leg.chain == MarketCoin::Bsv,
        peer_chain_time,
        own: LegFacts {
            funded: own_funded,
            buried: record.own.buried,
            claimed: false,
            refunded: record.own.refunded,
            presigned: record
                .own
                .refunds
                .as_ref()
                .is_some_and(|rfs| !rfs.is_empty() && rfs.iter().all(|x| x.cosig.is_some())),
            fee_unspent: matches!(fee_spend, Some(LegSpend::Unspent)),
            unsent: false,
            started: !own_funded && record.own.funding_started_at.is_some(),
        },
        peer: LegFacts {
            funded: record.peer.funding.is_some() && record.peer.refused.is_none(),
            buried: record.peer.buried,
            claimed: record.peer.claimed,
            refunded: record.peer.refunded,
            ..LegFacts::default()
        },
    };

    let step = next_settle_step(&record.terms, &facts);
    if let SettleStep::Wait { for_what, until } = step {
        update_swap(services, &swap_id, |x| {
            x.phase = Some(phase_to_str(snap.value).into());
            x.waiting = Some(WaitingInfo { for_what, until });
            x.last_error = None;
            true
        });
        if for_what == SettleWait::PeerFunding && own_funded {
            if let Some(ref f) = record.own.funding {
                let stale = record
                    .own
                    .funded_sent_at
                    .is_none_or(|t| now_ms() - t > FUNDED_RETRY_MS);
                if stale {
                    let _ = announce_funded(
                        services,
                        root,
                        &record,
                        f,
                        record.own.prepared.as_ref().map(|p| p.beef.as_str()),
                        endpoints,
                    )
                    .await;
                }
            }
        }
        if for_what == SettleWait::Secret {
            let _ = arm_claim_tower(services, summary, root, &record, endpoints).await;
        }
        return;
    }

    let Some(ev) = step_to_machine_event(&step) else {
        return;
    };
    if !SwapSettleMachine::can(&snap, &ev) {
        return;
    }
    snap = SwapSettleMachine::transition(&snap, ev);
    update_swap(services, &swap_id, |x| {
        x.phase = Some(phase_to_str(snap.value).into());
        true
    });

    let step_res: Result<(), String> = match step {
        SettleStep::RequestPresign => {
            // v1 BSV presign request
            let Some(ref ag) = agreed else { return };
            let Ok((om, ofee)) = leg_outputs(ag, own_leg_id(record.role)) else { return };
            let mut outs = vec![SendOutputSpec {
                locking_script: om.script_pub_key.clone(),
                satoshis: om.amount as u64,
            }];
            let mut locks = vec![om];
            if let Some(f) = ofee {
                outs.push(SendOutputSpec {
                    locking_script: f.script_pub_key.clone(),
                    satoshis: f.amount as u64,
                });
                locks.push(f);
            }
            if record.own.prepared.is_none() {
                match services
                    .create_brc100_action_with_outputs_async(
                        outs,
                        Vec::new(),
                        "Swap lock (presign)".into(),
                        None,
                        false,
                        false,
                        false,
                    )
                    .await
                {
                    Ok(created) => {
                        let mut refunds = Vec::with_capacity(locks.len());
                        for (vout, lock) in locks.iter().enumerate() {
                            let refund_val = bsv_refund_value(lock.amount as u64);
                            if refund_val == 0 {
                                update_swap(services, &swap_id, |x| {
                                    x.last_error = Some("v1 BSV lock amount too small for presigned refund fee".into());
                                    true
                                });
                                return;
                            }
                            match derive_bsv_self_output(summary, root) {
                                Ok((to_sc, rem)) => {
                                    refunds.push(BsvRefundRecord {
                                        vout: vout as u32,
                                        to: encode_hex(&to_sc),
                                        value: refund_val.to_string(),
                                        remittance: rem,
                                        cosig: None,
                                    });
                                }
                                Err(e) => {
                                    update_swap(services, &swap_id, |x| {
                                        x.last_error = Some(e.clone());
                                        true
                                    });
                                    return;
                                }
                            }
                        }
                        let prep = PreparedBsvLock {
                            txid: created.txid,
                            beef: BASE64.encode(&created.atomic_beef),
                        };
                        if let Some(upd) = update_swap(services, &swap_id, |x| {
                            x.own.prepared = Some(prep.clone());
                            x.own.refunds = Some(refunds.clone());
                            true
                        }) {
                            record = upd;
                        }
                    }
                    Err(e) => {
                        update_swap(services, &swap_id, |x| {
                            x.last_error = Some(e.clone());
                            true
                        });
                        return;
                    }
                }
            }
            let should_send = record
                .own
                .presign_asked_at
                .is_none_or(|t| now_ms() - t >= PRESIGN_RETRY_MS);
            if should_send {
                if let (Some(ref prep), Some(ref rfs)) = (&record.own.prepared, &record.own.refunds) {
                    let leg_str = match own_leg_id(record.role) {
                        SwapLegId::Taker => "taker",
                        SwapLegId::Maker => "maker",
                    };
                    let res = send_settle_message(
                        services,
                        root,
                        &record.counterparty,
                        &SettleMessage::Presign {
                            swap_id: swap_id.clone(),
                            leg: leg_str.into(),
                            txid: prep.txid.clone(),
                            refunds: rfs
                                .iter()
                                .map(|rf| PresignRefundReq {
                                    vout: rf.vout,
                                    to: rf.to.clone(),
                                    value: rf.value.clone(),
                                })
                                .collect(),
                        },
                        endpoints,
                    )
                    .await;
                    if res.is_ok() {
                        update_swap(services, &swap_id, |x| {
                            x.own.presign_asked_at = Some(now_ms());
                            true
                        });
                    }
                    res
                } else {
                    Ok(())
                }
            } else {
                Ok(())
            }
        }
        SettleStep::Fund => fund_own_leg(services, summary, root, &record, endpoints).await,
        SettleStep::Claim => execute_claim(services, summary, root, &record, endpoints).await,
        SettleStep::Refund => {
            execute_refund(services, summary, root, &record, false, endpoints).await
        }
        SettleStep::RefundFee => {
            execute_refund(services, summary, root, &record, true, endpoints).await
        }
        SettleStep::Done { outcome } => {
            update_swap(services, &swap_id, |x| {
                x.outcome = Some(outcome);
                if x.settled_at.is_none() {
                    x.settled_at = Some(now_ms());
                }
                x.waiting = None;
                x.last_error = None;
                true
            });
            Ok(())
        }
        SettleStep::Wait { .. } => Ok(()),
    };

    match step_res {
        Ok(()) => {
            let done_snap = SwapSettleMachine::transition(&snap, SwapSettleEvent::Ok);
            update_swap(services, &swap_id, |x| {
                x.phase = Some(phase_to_str(done_snap.value).into());
                x.last_error = None;
                true
            });
        }
        Err(err) => {
            let fail_snap =
                SwapSettleMachine::transition(&snap, SwapSettleEvent::Fail { error: err.clone() });
            update_swap(services, &swap_id, |x| {
                x.phase = Some(phase_to_str(fail_snap.value).into());
                x.last_error = Some(err.chars().take(300).collect());
                true
            });
        }
    }
}

struct RunnerThrottle {
    box_polled_at: i64,
    ticked_at: i64,
}

fn settle_lock_for(identity_key: &str) -> Arc<Mutex<RunnerThrottle>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<Mutex<RunnerThrottle>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        guard
            .entry(identity_key.to_ascii_lowercase())
            .or_insert_with(|| {
                Arc::new(Mutex::new(RunnerThrottle {
                    box_polled_at: 0,
                    ticked_at: 0,
                }))
            }),
    )
}

/// One settlement pass: polls `swap-settle` (every 20 s), advances every moving direct swap,
/// and refreshes open Exolix exchanges (every 30 s). Never runs when locked or held elsewhere.
pub async fn serve_swap_settle(services: &Arc<AppServices>, force: bool) {
    let _ = serve_swap_settle_with(services, force, &SettleEndpoints::default()).await;
}

pub async fn serve_swap_settle_with(
    services: &Arc<AppServices>,
    force: bool,
    endpoints: &SettleEndpoints,
) -> usize {
    if services.is_network_disabled() && endpoints.messagebox_base.is_none() {
        return 0;
    }
    let (Some(summary), Some(root)) = (
        services.current_session_summary(),
        services.active_root_secret(),
    ) else {
        return 0;
    };
    // Never act on an account held by another device.
    let held_here = services
        .list_vault_accounts()
        .into_iter()
        .find(|a| a.index == summary.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !held_here {
        return 0;
    }

    let _ = replay_swap_custody(services);
    let lock = settle_lock_for(&summary.identity_key);
    let mut guard = match lock.try_lock() {
        Ok(g) => g,
        Err(_) => return 0,
    };
    let now = now_ms();
    let do_box = force || now - guard.box_polled_at >= BOX_POLL_MS;
    let do_tick = force || now - guard.ticked_at >= TICK_MS;
    if !do_box && !do_tick {
        return 0;
    }
    if do_box {
        guard.box_polled_at = now;
        serve_settle_box(services, &summary, &root, endpoints).await;
    }
    let mut advanced = 0usize;
    if do_tick {
        guard.ticked_at = now;
        let state = read_settle_state(services);
        let mut active: Vec<SettleRecord> = state
            .swaps
            .into_values()
            .filter(|r| r.outcome.is_none())
            .collect();
        active.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        for rec in active {
            let swap_id = rec.terms.swap_id.clone();
            let prev_phase = rec.phase.clone();
            let prev_outcome = rec.outcome.clone();
            let pair_summary = match swap_legs(&rec.terms) {
                Ok((tl, ml)) => {
                    let (own, peer) = if rec.role == SwapRole::Taker {
                        (tl, ml)
                    } else {
                        (ml, tl)
                    };
                    format!(
                        "{} {} → {} {}",
                        crate::multicoin::format_coin_units(own.chain, own.amount),
                        own.chain.code(),
                        crate::multicoin::format_coin_units(peer.chain, peer.amount),
                        peer.chain.code()
                    )
                }
                Err(_) => "swap".to_string(),
            };
            advance_one_swap(services, &summary, &root, rec, endpoints).await;
            let same_session = services.current_session_summary().is_some_and(|cur| {
                cur.account_id == summary.account_id
                    && cur.generation == summary.generation
                    && cur.identity_key.eq_ignore_ascii_case(&summary.identity_key)
            });
            if same_session {
                if let Some(after) = read_settle_state(services).swaps.get(&swap_id) {
                    if after.phase != prev_phase || after.outcome != prev_outcome {
                        let status_label = if let Some(outcome) = after.outcome {
                            format!("Swap {pair_summary} · {}", outcome.as_str())
                        } else {
                            let phase_str = after.phase.as_deref().unwrap_or("in progress");
                            format!("Swap {pair_summary} · {phase_str}")
                        };
                        let kind = format!(
                            "swap-{}",
                            after
                                .outcome
                                .map(|o| o.as_str())
                                .or(after.phase.as_deref())
                                .unwrap_or("update")
                        );
                        services.record_wallet_event(&summary, None, &kind, &status_label, None);
                    }
                }
            }
            advanced += 1;
        }
        if endpoints.messagebox_base.is_none() {
            let _ = refresh_exolix_swap_records(services).await;
        }
    }
    advanced
}

// ---------------------------------------------------------------------------
// Unified SwapView & Standing Description (`swapView.ts`, `settleView.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapLegView {
    pub role: &'static str,
    pub label: &'static str,
    pub asset: MarketCoin,
    pub txid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapView {
    pub id: String,
    pub route: &'static str, // "direct" | "exolix"
    pub role: Option<SwapRole>,
    pub from: MarketCoin,
    pub to: MarketCoin,
    pub pay: u128,
    pub receive: u128,
    pub state: String,
    pub tone: &'static str, // "done" | "moving" | "returned" | "stopped"
    pub title: String,
    pub status: String,
    pub confirming: Option<(MarketCoin, u32, u32)>,
    pub deposit_address: Option<String>,
    pub payout_address: Option<String>,
    pub legs: Vec<SwapLegView>,
    pub created_at: i64,
    pub updated_at: i64,
}

pub fn swap_tone(state: &str) -> &'static str {
    match state {
        "success" | "swapped" => "done",
        "refunded" => "returned",
        "created" | "pay-failed" | "overdue" | "failed" | "declined" | "expired" | "missed" | "unsent"
        | "refused" => "stopped",
        _ => "moving",
    }
}

pub fn describe_direct_swap(r: &SettleRecord) -> (String, String, Option<(MarketCoin, u32, u32)>) {
    let peer = if r.role == SwapRole::Taker {
        "the maker"
    } else {
        "the taker"
    };
    let peer_cap = if r.role == SwapRole::Taker {
        "The maker"
    } else {
        "The taker"
    };
    let append_err = |base: String| -> String {
        if r.outcome.is_none() {
            if let Some(ref e) = r.last_error {
                return format!("{base} · last try: {e}");
            }
        }
        base
    };
    if let Some(outcome) = r.outcome {
        let status = match outcome {
            SettleOutcome::Swapped => "Swapped".into(),
            SettleOutcome::Refunded => "Refunded".into(),
            SettleOutcome::Declined => format!("Declined by {peer} · nothing locked"),
            SettleOutcome::Expired => "Expired · nothing locked".into(),
            SettleOutcome::Missed => "Missed: the taker refunded first".into(),
            SettleOutcome::Unsent => "Your lock never went out · nothing locked".into(),
        };
        return (outcome.as_str().into(), status, None);
    }
    if r.peer.claimed {
        let s = if matches!(r.waiting.as_ref().map(|w| w.for_what), Some(SettleWait::Locktime)) {
            "Swapped · unclaimed fee returns after locktime".into()
        } else {
            "Swapped".into()
        };
        return ("swapped".into(), append_err(s), None);
    }
    if r.declined.is_some() && r.own.funding.is_some() {
        return (
            "declined".into(),
            append_err(format!("Declined by {peer} · waiting for refund locktime")),
            None,
        );
    }
    if r.peer.refused.is_some() {
        return (
            "refused".into(),
            append_err(format!("{peer_cap}'s lock is wrong · waiting for refund locktime")),
            None,
        );
    }
    match r.phase.as_deref() {
        Some("locking") => return ("locking".into(), append_err("Locking".into()), None),
        Some("claiming") => return ("claiming".into(), append_err("Claiming".into()), None),
        Some("refunding") => return ("refunding".into(), append_err("Refunding".into()), None),
        _ => {}
    }
    let (own_chain, peer_chain) = swap_legs(&r.terms)
        .map(|(tl, ml)| {
            if r.role == SwapRole::Taker {
                (tl.chain, ml.chain)
            } else {
                (ml.chain, tl.chain)
            }
        })
        .unwrap_or((MarketCoin::Bsv, MarketCoin::Ltc));
    let own_unburied = r.own.funding.is_some() && !r.own.buried;
    if let Some(ref w) = r.waiting {
        let (st, text, conf) = match w.for_what {
            SettleWait::Accept => ("accept", format!("Waiting for {peer} to accept"), None),
            SettleWait::Presign => ("presign", "Exchanging refund signatures".into(), None),
            SettleWait::PeerFunding if own_unburied => {
                let c = r.own.confirmations.as_ref().map(|x| (x.have, x.need)).unwrap_or((0, coin_confirmations(own_chain)));
                ("peer-funding", "Confirming your lock".into(), Some((own_chain, c.0, c.1)))
            }
            SettleWait::PeerFunding => ("peer-funding", format!("Waiting for {peer} to lock"), None),
            SettleWait::PeerBurial => {
                let c = r.peer.confirmations.as_ref().map(|x| (x.have, x.need)).unwrap_or((0, coin_confirmations(peer_chain)));
                ("peer-burial", format!("Confirming {peer}'s lock"), Some((peer_chain, c.0, c.1)))
            }
            SettleWait::ChainTime => ("chain-time", "Preparing your claim".into(), None),
            SettleWait::Secret if own_unburied => {
                let c = r.own.confirmations.as_ref().map(|x| (x.have, x.need)).unwrap_or((0, coin_confirmations(own_chain)));
                ("secret", "Confirming your lock".into(), Some((own_chain, c.0, c.1)))
            }
            SettleWait::Secret => ("secret", format!("Waiting for {peer} to claim"), None),
            SettleWait::Locktime => ("locktime", "Waiting for refund locktime".into(), None),
        };
        return (st.into(), append_err(text), conf);
    }
    (
        r.phase.clone().unwrap_or_else(|| "negotiating".into()),
        append_err("Starting".into()),
        None,
    )
}

pub fn exolix_swap_view(rec: &SwapRecord) -> SwapView {
    let from = parse_swap_asset(&rec.from).unwrap_or(MarketCoin::Bsv);
    let to = parse_swap_asset(&rec.to).unwrap_or(MarketCoin::Ltc);
    let pay = rec.pay.parse::<u128>().unwrap_or(0);
    let receive = rec.receive.parse::<u128>().unwrap_or(0);
    let state = if rec.stage == "paid" {
        rec.status.clone()
    } else {
        rec.stage.clone()
    };
    let route = if rec.via == "changenow" {
        "changenow"
    } else {
        "exolix"
    };
    let (deposit_label, payout_label) = if route == "changenow" {
        ("Deposit to ChangeNOW", "Payout from ChangeNOW")
    } else {
        ("Deposit to Exolix", "Payout from Exolix")
    };
    let mut legs = Vec::new();
    if let Some(ref txid) = rec.txid {
        legs.push(SwapLegView {
            role: "deposit",
            label: deposit_label,
            asset: from,
            txid: txid.clone(),
        });
    }
    if let Some(ref txid) = rec.payout_txid {
        legs.push(SwapLegView {
            role: "payout",
            label: payout_label,
            asset: to,
            txid: txid.clone(),
        });
    }
    SwapView {
        id: format!("{route}:{}", rec.id),
        route,
        role: None,
        from,
        to,
        pay,
        receive,
        tone: swap_tone(&state),
        state,
        title: format!(
            "{} {} → {} {}",
            units_to_decimal(from, pay),
            from.code(),
            units_to_decimal(to, receive),
            to.code()
        ),
        status: exolix_status_text(rec),
        confirming: None,
        deposit_address: Some(rec.deposit_address.clone()),
        payout_address: Some(rec.payout.clone()),
        legs,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    }
}

pub fn direct_swap_view(rec: &SettleRecord) -> SwapView {
    let (state, status, confirming) = describe_direct_swap(rec);
    let give = parse_swap_asset(&rec.terms.offer.offer.give).unwrap_or(MarketCoin::Ltc);
    let get = parse_swap_asset(&rec.terms.offer.offer.get).unwrap_or(MarketCoin::Bsv);
    let raw_pay = rec.terms.pay.parse::<u128>().unwrap_or(0);
    let raw_recv = rec.terms.receive.parse::<u128>().unwrap_or(0);
    let fee = rec.terms.fee.as_ref().and_then(|f| {
        let amt = f.amount.parse::<u128>().ok()?;
        let leg = if f.leg == "taker" {
            SwapLegId::Taker
        } else {
            SwapLegId::Maker
        };
        Some(crate::swap_service::SwapFee { leg, amount: amt })
    });
    let (t_pays, t_recvs, _) = taker_totals(raw_pay, raw_recv, fee);
    let (from, to, pay, receive) = if rec.role == SwapRole::Taker {
        (get, give, t_pays, t_recvs)
    } else {
        (give, get, raw_recv, raw_pay)
    };
    let mut legs = Vec::new();
    if rec.outcome != Some(SettleOutcome::Unsent) {
        if let Some(txid) = rec
            .own
            .funding
            .as_ref()
            .map(|f| &f.txid)
            .or_else(|| rec.own.prepared.as_ref().map(|p| &p.txid))
        {
            legs.push(SwapLegView {
                role: "lock",
                label: "Your lock",
                asset: from,
                txid: txid.clone(),
            });
        }
    }
    if let Some(ref f) = rec.peer.funding {
        legs.push(SwapLegView {
            role: "peer-lock",
            label: "Their lock",
            asset: to,
            txid: f.txid.clone(),
        });
    }
    if let Some(ref c) = rec.peer.claim {
        legs.push(SwapLegView {
            role: "claim",
            label: "Your claim",
            asset: to,
            txid: c.txid.clone(),
        });
    }
    if let Some(ref rf) = rec.own.refund {
        legs.push(SwapLegView {
            role: "refund",
            label: "Your refund",
            asset: from,
            txid: rf.txid.clone(),
        });
    }
    if let Some(ref fr) = rec.own.fee_refund {
        legs.push(SwapLegView {
            role: "fee-refund",
            label: "Fee refund",
            asset: from,
            txid: fr.txid.clone(),
        });
    }
    SwapView {
        id: format!("direct:{}", rec.terms.swap_id),
        route: "direct",
        role: Some(rec.role),
        from,
        to,
        pay,
        receive,
        tone: swap_tone(&state),
        state,
        title: format!(
            "{} {} → {} {}",
            units_to_decimal(from, pay),
            from.code(),
            units_to_decimal(to, receive),
            to.code()
        ),
        status,
        confirming,
        deposit_address: None,
        payout_address: None,
        legs,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    }
}

/// Every swap of the active account (both direct HTLC and Exolix), moving first then newest.
pub fn list_all_swap_views(services: &AppServices) -> Vec<SwapView> {
    let settle = read_settle_state(services);
    let exolix = services.list_swap_records();
    let mut views: Vec<SwapView> = settle
        .swaps
        .values()
        .map(direct_swap_view)
        .chain(exolix.iter().map(exolix_swap_view))
        .collect();
    views.sort_by(|a, b| {
        (a.tone != "moving")
            .cmp(&(b.tone != "moving"))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    views
}

pub fn list_recent_swap_views(services: &AppServices) -> Vec<SwapView> {
    let now = now_ms();
    list_all_swap_views(services)
        .into_iter()
        .filter(|v| v.tone == "moving" || now - v.updated_at < FINISHED_RECENT_MS)
        .collect()
}

pub fn find_swap_view(services: &AppServices, id: &str) -> Option<SwapView> {
    let all = list_all_swap_views(services);
    all.into_iter().find(|v| {
        v.id == id
            || v.id.strip_prefix("exolix:") == Some(id)
            || v.id.strip_prefix("changenow:") == Some(id)
            || v.id.strip_prefix("direct:") == Some(id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swap_service::{sign_swap_offer, OfferPrice, SwapOffer};

    #[test]
    fn v2_propose_check_take_and_next_settle_step_lifecycle() {
        let maker_root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let taker_root = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let maker_ik = maker_root.public_key_hex().unwrap();
        let taker_ik = taker_root.public_key_hex().unwrap();
        let now = 1_750_000_000_000i64;

        let offer = sign_swap_offer(
            SwapOffer {
                v: 1,
                maker: maker_ik.clone(),
                give: "ltc".into(),
                get: "bsv".into(),
                price: OfferPrice {
                    give: "50000000".into(),
                    get: "100000000".into(),
                },
                min_get: "10000000".into(),
                max_get: "200000000".into(),
                created_at: now - 10_000,
                expires_at: now + 3_600_000,
                nonce: "ab".repeat(32),
                messagebox: None,
            },
            &maker_root,
        )
        .unwrap();

        let terms = propose_terms(&offer, 100_000_000, &taker_ik, &taker_root, now, None).unwrap();
        assert_eq!(terms.v, 2);
        assert!(check_take(&terms, &maker_ik, now + 30_000, &maker_root).is_ok());

        // Taker v2 locks immediately without waiting for accept
        let mut f = SettleFacts {
            role: SwapRole::Taker,
            now_ms: now + 1000,
            accepted: false,
            declined: false,
            secret_known: true,
            own: LegFacts::default(),
            peer: LegFacts::default(),
            own_on_bsv: true,
            peer_chain_time: None,
        };
        assert_eq!(next_settle_step(&terms, &f), SettleStep::Fund);

        // After taker locks, waits on peer funding -> peer burial -> chain time -> claim
        f.own.funded = true;
        assert!(matches!(
            next_settle_step(&terms, &f),
            SettleStep::Wait { for_what: SettleWait::PeerFunding, .. }
        ));
        f.peer.funded = true;
        assert!(matches!(
            next_settle_step(&terms, &f),
            SettleStep::Wait { for_what: SettleWait::PeerBurial, .. }
        ));
        f.peer.buried = true;
        assert!(matches!(
            next_settle_step(&terms, &f),
            SettleStep::Wait { for_what: SettleWait::ChainTime, .. }
        ));
        f.peer_chain_time = Some(now / 1000 + 60);
        assert_eq!(next_settle_step(&terms, &f), SettleStep::Claim);

        // Once claimed (and no fee unspent), done = Swapped
        f.peer.claimed = true;
        assert_eq!(
            next_settle_step(&terms, &f),
            SettleStep::Done {
                outcome: SettleOutcome::Swapped
            }
        );
    }

    #[test]
    fn refuses_keyless_arc_usdc_htlc_funding_hc_s23_02() {
        let dir = std::env::temp_dir().join(format!(
            "hc-swap-arc-htlc-refusal-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _wrap) = svc
            .restore_vault_root_key_onboard("arc-swap-test", &"33".repeat(32), "main")
            .unwrap();
        let taker_root = svc.active_root_secret().unwrap();
        let taker_ik = taker_root.public_key_hex().unwrap();

        let maker_root = SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap();
        let maker_ik = maker_root.public_key_hex().unwrap();
        let now = 1_750_000_000_000i64;

        let offer = sign_swap_offer(
            SwapOffer {
                v: 1,
                maker: maker_ik.clone(),
                give: "bsv".into(),
                get: "arc-usd".into(),
                price: OfferPrice {
                    give: "10000000".into(),
                    get: "5000000".into(),
                },
                min_get: "1000000".into(),
                max_get: "10000000".into(),
                created_at: now - 10_000,
                expires_at: now + 3_600_000,
                nonce: "cd".repeat(32),
                messagebox: None,
            },
            &maker_root,
        )
        .unwrap();

        let terms = propose_terms(&offer, 5_000_000, &taker_ik, &taker_root, now, None).unwrap();
        let record = SettleRecord {
            v: 2,
            role: SwapRole::Taker,
            counterparty: maker_ik,
            terms: terms.clone(),
            maker_pub: terms.maker_pub.clone(),
            accepted: true,
            declined: None,
            secret: None,
            own: OwnLeg::default(),
            peer: PeerLeg::default(),
            phase: None,
            waiting: None,
            outcome: None,
            settled_at: None,
            fee_reported_at: None,
            last_error: None,
            created_at: now,
            updated_at: now,
        };

        let rt = svc.engine.runtime_handle();
        let res = rt.block_on(fund_own_leg(
            &svc,
            &summary,
            &taker_root,
            &record,
            &SettleEndpoints::default(),
        ));
        let err = res.expect_err("Arc USDC keyless HTLC funding must be refused");
        assert!(
            err.contains("ARC_USDC_HTLC_UNSUPPORTED") && err.contains("keyless"),
            "unexpected error: {err}"
        );
        let stored = read_settle_state(&svc);
        assert!(!stored.swaps.contains_key(&terms.swap_id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bsv_prove_lock_rejects_forged_bumps_missing_ancestry_and_fake_pow() {
        use handcash_bitcoin::bump::{Bump, BumpLeaf};
        use handcash_bitcoin::header::{BlockHeader, HeaderChain, HeaderChainView, Network};
        use handcash_bitcoin::signer::{sign_p2pkh_input, SIGHASH_ALL_FORKID};
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};

        struct MapHeaderChain(HashMap<u64, BlockHeader>);
        impl HeaderChainView for MapHeaderChain {
            fn verified_header(&self, height: u64) -> Option<BlockHeader> {
                self.0.get(&height).cloned()
            }
        }

        let make_single_bump = |txid_hex: &str, height: u64| -> Bump {
            let raw = decode_hex(txid_hex).unwrap();
            let mut le = [0u8; 32];
            for i in 0..32 {
                le[i] = raw[31 - i];
            }
            Bump {
                block_height: height,
                path: vec![vec![BumpLeaf {
                    offset: 0,
                    hash: Some(le),
                    txid: true,
                    duplicate: false,
                }]],
            }
        };

        let funder_key = SecretKeyBytes::from_hex(&"19".repeat(32)).unwrap();
        let funder_pub = funder_key.public_key_compressed().unwrap();
        let funder_lock = p2pkh_locking_script_from_pubkey(&funder_pub);

        let htlc_lock_script = vec![0x51, 0x52, 0x53, 0x87];
        let lock = LegScript {
            script: htlc_lock_script.clone(),
            script_pub_key: htlc_lock_script.clone(),
            address: None,
            amount: 100_000,
        };

        let parent_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "01".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 150_000,
                locking_script: funder_lock.clone(),
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();

        let mut lock_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: parent_txid.clone(),
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 100_000,
                locking_script: htlc_lock_script,
            }],
            lock_time: 0,
        };
        sign_p2pkh_input(
            &mut lock_tx,
            0,
            &funder_key,
            &funder_lock,
            150_000,
            SIGHASH_ALL_FORKID,
        )
        .unwrap();
        let lock_raw = lock_tx.to_bytes().unwrap();
        let lock_txid = lock_tx.txid_hex().unwrap();

        // 1. Forged BUMP claiming height 0 (mainnet genesis) MUST be Refused, NEVER Buried.
        let mut forged_beef = Beef::default();
        forged_beef.merge_raw_tx(&lock_raw).unwrap();
        forged_beef.bumps.push(make_single_bump(&lock_txid, 0));
        forged_beef.link_matching_bumps();
        assert!(forged_beef.has_matching_bump(&lock_txid));
        let forged_bytes = forged_beef.to_atomic_bytes(&lock_txid).unwrap();
        let mainnet_chain = HeaderChain::for_network(Network::Mainnet);
        let forged_sighting =
            verify_bsv_lock_beef_with_chain(&lock_txid, 0, &lock, &forged_bytes, &mainnet_chain);
        assert!(
            matches!(forged_sighting, LockSighting::Refused { ref reason } if reason.starts_with("spv:")),
            "HC-S23-01: forged BUMP must be Refused by SPV, got {forged_sighting:?}"
        );

        // 2. Unconfirmed HTLC lock tx missing its parent body MUST be Refused.
        let mut orphan_beef = Beef::default();
        orphan_beef.merge_raw_tx(&lock_raw).unwrap();
        let orphan_bytes = orphan_beef.to_atomic_bytes(&lock_txid).unwrap();
        let orphan_sighting =
            verify_bsv_lock_beef_with_chain(&lock_txid, 0, &lock, &orphan_bytes, &mainnet_chain);
        assert!(
            matches!(orphan_sighting, LockSighting::Refused { ref reason } if reason.starts_with("spv:")),
            "HC-S23-01: missing parent ancestry must be Refused, got {orphan_sighting:?}"
        );

        // 3. AtomicBEEF whose atomic_txid points to parent instead of lock_tx MUST be Refused.
        let mut wrong_subj_beef = Beef::default();
        wrong_subj_beef.merge_raw_tx(&parent_raw).unwrap();
        wrong_subj_beef.merge_raw_tx(&lock_raw).unwrap();
        let mut parent_le = decode_hex(&parent_txid).unwrap();
        parent_le.reverse();
        let mut wrong_subj_bytes = Vec::new();
        wrong_subj_bytes.extend_from_slice(&handcash_bitcoin::beef::ATOMIC_BEEF_PREFIX);
        wrong_subj_bytes.extend_from_slice(&parent_le);
        wrong_subj_bytes.extend_from_slice(&wrong_subj_beef.to_bytes().unwrap());
        let wrong_subj_sighting = verify_bsv_lock_beef_with_chain(
            &lock_txid,
            0,
            &lock,
            &wrong_subj_bytes,
            &mainnet_chain,
        );
        assert!(
            matches!(wrong_subj_sighting, LockSighting::Refused { ref reason } if reason.starts_with("spv:")),
            "HC-S23-01: mismatched AtomicBEEF subject must be Refused, got {wrong_subj_sighting:?}"
        );

        // 4. Forged header exceeding BSV_POW_LIMIT (0x207fffff) MUST be Refused.
        let mut bad_pow_hdr = BlockHeader {
            height: 850_000,
            hash: String::new(),
            version: 1,
            previous_hash: "00".repeat(32),
            merkle_root: lock_txid.clone(),
            time: 1_700_000_000,
            bits: 0x207fffff,
            nonce: 0,
        };
        bad_pow_hdr.hash = bad_pow_hdr.computed_hash().unwrap();
        let mut bad_map = HashMap::new();
        bad_map.insert(850_000u64, bad_pow_hdr);
        let mut fake_pow_beef = Beef::default();
        fake_pow_beef.merge_raw_tx(&lock_raw).unwrap();
        fake_pow_beef.bumps.push(make_single_bump(&lock_txid, 850_000));
        fake_pow_beef.link_matching_bumps();
        let fake_pow_bytes = fake_pow_beef.to_atomic_bytes(&lock_txid).unwrap();
        let fake_pow_sighting = verify_bsv_lock_beef_with_chain(
            &lock_txid,
            0,
            &lock,
            &fake_pow_bytes,
            &MapHeaderChain(bad_map),
        );
        assert!(
            matches!(fake_pow_sighting, LockSighting::Refused { ref reason } if reason.starts_with("spv:")),
            "HC-S23-01: forged >BSV_POW_LIMIT header must be Refused, got {fake_pow_sighting:?}"
        );

        // 5. Async bsv_prove_lock with real AppServices MUST refuse forged BUMP.
        let dir = std::env::temp_dir().join(format!(
            "hc-bsv-prove-lock-spv-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let rt = svc.engine.runtime_handle();
        let b64_forged = BASE64.encode(&forged_bytes);
        let live_sighting = rt.block_on(bsv_prove_lock(
            &svc,
            &lock_txid,
            0,
            &lock,
            Some(&b64_forged),
            &SettleEndpoints::default(),
        ));
        assert!(
            matches!(live_sighting, LockSighting::Refused { ref reason } if reason.starts_with("spv:")),
            "HC-S23-01: async bsv_prove_lock must refuse forged BUMP, got {live_sighting:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn own_started_never_bypasses_taker_or_maker_funding_deadlines_and_v1_journal_replays() {
        let taker_root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let maker_root = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let maker_ik = maker_root.public_key_hex().unwrap();
        let taker_ik = taker_root.public_key_hex().unwrap();
        let now = 1_750_000_000_000i64;
        let offer = crate::swap_service::sign_swap_offer(
            crate::swap_service::SwapOffer {
                v: 1,
                maker: maker_ik.clone(),
                give: "ltc".into(),
                get: "bsv".into(),
                price: crate::swap_service::OfferPrice {
                    give: "500000".into(),
                    get: "100000".into(),
                },
                min_get: "100000".into(),
                max_get: "100000".into(),
                created_at: now - 10_000,
                expires_at: now + 3_600_000,
                nonce: "11".repeat(32),
                messagebox: None,
            },
            &maker_root,
        )
        .unwrap();
        let mut terms = propose_terms(&offer, 100_000, &taker_ik, &taker_root, now, None).unwrap();
        terms.v = 1;
        let maker_pub = swap_settle_pub(&maker_root, &terms.swap_id).unwrap();

        // 1. Taker past TAKER_FUND_WITHIN_S with own.started = true MUST expire, never Fund (`HC-S23-06`).
        let late_taker_facts = SettleFacts {
            role: SwapRole::Taker,
            own_on_bsv: true,
            accepted: true,
            declined: false,
            secret_known: true,
            own: LegFacts {
                funded: false,
                started: true,
                presigned: true,
                ..LegFacts::default()
            },
            peer: LegFacts::default(),
            peer_chain_time: None,
            now_ms: now + (TAKER_FUND_WITHIN_S + 60) * 1000,
        };
        assert_eq!(
            next_settle_step(&terms, &late_taker_facts),
            SettleStep::Done { outcome: SettleOutcome::Expired }
        );

        // 2. Maker past fund_by with own.started = true MUST expire, never Fund (`HC-S23-06`).
        let late_maker_facts = SettleFacts {
            role: SwapRole::Maker,
            own_on_bsv: false,
            accepted: true,
            declined: false,
            secret_known: false,
            own: LegFacts {
                funded: false,
                started: true,
                ..LegFacts::default()
            },
            peer: LegFacts {
                funded: true,
                buried: true,
                ..LegFacts::default()
            },
            peer_chain_time: None,
            now_ms: terms.t2 * 1000,
        };
        assert_eq!(
            next_settle_step(&terms, &late_maker_facts),
            SettleStep::Done { outcome: SettleOutcome::Expired }
        );

        // 3. Custody journal persists v1 BSV refund cosig pre-broadcast and replay_swap_custody restores it (`HC-S23-03`, `HC-S23-04`).
        let dir = std::env::temp_dir().join(format!(
            "hc-swap-w41-replay-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (phrase, _) = handcash_primitives::keys::generate_mnemonic_24().unwrap();
        let sum = svc
            .restore_vault(
                "swapper",
                &phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let agreed = agreed_terms(&terms, Some(&maker_pub)).unwrap();
        let txid = "cc".repeat(32);
        let rf = BsvRefundRecord {
            vout: 0,
            to: "76a914".to_string() + &"00".repeat(20) + "88ac",
            value: bsv_refund_value(100_000).to_string(),
            remittance: SelfRemittance {
                derivation_prefix: "p1".into(),
                derivation_suffix: "s1".into(),
                sender_identity_key: maker_ik,
            },
            cosig: Some("30440220".into()),
        };
        journal_swap_lock(&svc, &sum, &agreed, SwapRole::Taker, "own", &txid, 0, 100_000, None, Some(rf.clone()));
        assert_eq!(replay_swap_custody(&svc), 1);
        let replayed = read_settle_state(&svc).swaps.get(&terms.swap_id).cloned().unwrap();
        assert_eq!(replayed.own.funding.as_ref().unwrap().txid, txid);
        assert_eq!(replayed.own.refunds.as_ref().unwrap(), &vec![rf]);

        // 4. Non-BSV UTXO reservation blocks concurrent double-spend (`HC-S23-08`).
        let ltc_tx = crate::coin_tx::CoinTx {
            version: 2,
            inputs: vec![crate::coin_tx::CoinTxInput {
                txid: "dd".repeat(32),
                vout: 0,
                script_sig: Vec::new(),
                sequence: 0xffff_fffe,
                witness: Vec::new(),
            }],
            outputs: vec![crate::coin_tx::CoinTxOutput {
                value: 50_000,
                script_pub_key: vec![0x51],
            }],
            locktime: 0,
        };
        crate::coin_wallet::reserve_coin_utxos_pre_broadcast(
            &svc,
            &sum,
            MarketCoin::Ltc,
            &ltc_tx,
            &"ee".repeat(32),
            "02000000",
            "ltc1dest",
            50_000,
            500,
            None,
            Some("swap-1".into()),
        )
        .unwrap();
        let dup = crate::coin_wallet::reserve_coin_utxos_pre_broadcast(
            &svc,
            &sum,
            MarketCoin::Ltc,
            &ltc_tx,
            &"ff".repeat(32),
            "02000000",
            "ltc1dest",
            50_000,
            500,
            None,
            Some("swap-2".into()),
        );
        assert!(dup.is_err() && dup.unwrap_err().contains("COIN_UTXO_RESERVED"));
        let filtered = crate::coin_wallet::filter_unreserved_coin_utxos(
            &svc,
            &sum,
            MarketCoin::Ltc,
            vec![crate::coin_tx::CoinUtxo {
                txid: "dd".repeat(32),
                vout: 0,
                value: 50_500,
                confirmed: true,
                block_height: Some(1),
            }],
        );
        assert!(filtered.is_empty());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hc_s23_03_unbroadcast_pre_persisted_lock_retries_fund_instead_of_marking_funded() {
        let mut own = OwnLeg::default();
        assert!(!own_funding_broadcast(&own));
        own.funding = Some(FundingRef {
            txid: "aa".repeat(32),
            main: 0,
            fee: None,
            beef: None,
        });
        // Non-BSV pre-broadcast crash leaves pending_raw_tx + pending_broadcast set.
        own.pending_raw_tx = Some("02000000".into());
        own.pending_broadcast = true;
        assert!(!own_funding_broadcast(&own));

        // BSV pre-broadcast crash leaves pending_broadcast set without pending_raw_tx.
        own.pending_raw_tx = None;
        assert!(!own_funding_broadcast(&own));

        // SwapSettleMachine stays in Locking and accepts Fund retry while unbroadcast.
        let snap = SwapSettleMachine::resolve_state(SwapSettleState::Locking);
        assert!(SwapSettleMachine::can(&snap, &SwapSettleEvent::Fund));

        // Clearing both after broadcast marks the lock funded.
        own.pending_broadcast = false;
        assert!(own_funding_broadcast(&own));
        assert_eq!(swap_tone("failed"), "stopped");
    }

    #[test]
    fn hc_s23_04_v1_bsv_refund_cosig_roundtrip_and_tamper_rejection() {
        let refund_key = SecretKeyBytes::from_bytes([0x31u8; 32]).unwrap();
        let cosign_key = SecretKeyBytes::from_bytes([0x42u8; 32]).unwrap();
        let claim_key = SecretKeyBytes::from_bytes([0x53u8; 32]).unwrap();
        let refund_pub: [u8; 33] = decode_hex(&refund_key.public_key_hex().unwrap()).unwrap().try_into().unwrap();
        let cosign_pub: [u8; 33] = decode_hex(&cosign_key.public_key_hex().unwrap()).unwrap().try_into().unwrap();
        let claim_pub: [u8; 33] = decode_hex(&claim_key.public_key_hex().unwrap()).unwrap().try_into().unwrap();
        let locktime = 1_800_100_000u32;
        let script = htlc_script(
            MarketCoin::Bsv,
            &HtlcTerms {
                hash: [0x99u8; 32],
                claim_pub,
                refund_pub,
                locktime,
                cosign_pub: Some(cosign_pub),
            },
        )
        .unwrap();
        let coin = HtlcCoin {
            txid: "ab".repeat(32),
            vout: 0,
            amount: 100_000,
            script,
        };
        let to_script = p2pkh_locking_script_from_pubkey(&refund_pub);
        let val = bsv_refund_value(coin.amount);
        assert!(val > 0 && val < coin.amount);

        let cosig_hex = cosign_bsv_refund(&coin, &to_script, val, locktime, &cosign_key).unwrap();
        assert!(bsv_cosign_valid(&coin, &to_script, val, locktime, &cosign_pub, &cosig_hex));

        // Tampering with funded outpoint, value, locktime, or cosigner must fail verification (`HC-S23-04`).
        let mut wrong_txid = coin.clone();
        wrong_txid.txid = "cd".repeat(32);
        assert!(!bsv_cosign_valid(&wrong_txid, &to_script, val, locktime, &cosign_pub, &cosig_hex));
        let mut wrong_vout = coin.clone();
        wrong_vout.vout = 1;
        assert!(!bsv_cosign_valid(&wrong_vout, &to_script, val, locktime, &cosign_pub, &cosig_hex));
        assert!(!bsv_cosign_valid(&coin, &to_script, val - 1, locktime, &cosign_pub, &cosig_hex));
        assert!(!bsv_cosign_valid(&coin, &to_script, val, locktime + 1, &cosign_pub, &cosig_hex));
        assert!(!bsv_cosign_valid(&coin, &to_script, val, locktime, &claim_pub, &cosig_hex));

        // Building the v1 BSV refund spend binds the exact fixed value, locktime, and cosig.
        let cosig_bytes = decode_hex(&cosig_hex).unwrap();
        let signed = sign_htlc_spend(
            MarketCoin::Bsv,
            std::slice::from_ref(&coin),
            &to_script,
            &refund_key,
            &HtlcSpendPath::Refund {
                locktime,
                cosigs: Some(vec![cosig_bytes]),
            },
            Some(val),
            BSV_FEE_PER_BYTE,
        )
        .unwrap();
        assert_eq!(signed.value, val);
        assert_eq!(signed.tx.locktime, locktime);
        assert_eq!(*signed.tx.inputs[0].script_sig.last().unwrap(), 0x00); // OP_0 selects OP_ELSE refund branch
    }

    #[test]
    fn changenow_swap_view_and_find_swap_view() {
        let rec = SwapRecord {
            id: "3a7ea1b4703eea".into(),
            via: "changenow".into(),
            from: "bsv".into(),
            to: "ltc".into(),
            pay: "1000000".into(),
            receive: "500000".into(),
            deposit_address: "1deposit".into(),
            payout: "Lpayout".into(),
            stage: "paid".into(),
            status: "success".into(),
            txid: Some("aa".repeat(32)),
            payout_txid: Some("5801657f76940e8b70250e7291f56963dd46576832bedebb047d5253e7aa3088".into()),
            error: None,
            created_at: 1000,
            updated_at: 2000,
        };
        let view = exolix_swap_view(&rec);
        assert_eq!(view.id, "changenow:3a7ea1b4703eea");
        assert_eq!(view.route, "changenow");
        assert_eq!(view.legs.len(), 2);
        assert_eq!(view.legs[0].label, "Deposit to ChangeNOW");
        assert_eq!(view.legs[1].label, "Payout from ChangeNOW");

        let dir = std::env::temp_dir().join(format!(
            "hc-changenow-find-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc
            .restore_vault_root_key_onboard("changenow-test", &"55".repeat(32), "main")
            .unwrap();
        crate::swap_service::save_swap_record_atomic(&svc, rec).unwrap();
        assert_eq!(
            find_swap_view(&svc, "changenow:3a7ea1b4703eea").map(|v| v.route),
            Some("changenow")
        );
        assert_eq!(
            find_swap_view(&svc, "3a7ea1b4703eea").map(|v| v.id),
            Some("changenow:3a7ea1b4703eea".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
