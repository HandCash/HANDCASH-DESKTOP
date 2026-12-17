// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Verifiable maker fill-time tracking and track records (BRC-258).
//!
//! 1:1 Rust parity with `src/wallet/swap/makerTrackRecord.ts` and
//! `src/wallet/swap/makerTrackRecordStore.ts`.

use crate::state::{now_ms, AppServices, SessionSummary};
use crate::swap_service::{
    compute_median, compute_p90, fill_offer, parse_swap_asset, swap_fee, swap_offer_book_url,
    verify_swap_offer, MakerTrackRecord, SignedSwapOffer, SwapLegId, MAKER_LOCK_S, TAKER_LOCK_S,
};
use crate::swap_settle::{
    leg_outputs, read_settle_state, swap_legs, AgreedTerms, SettleOutcome, SettleRecord,
    SwapFeeWire, SwapRole, SwapTerms,
};
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    anyone_private_key, sign_ecdsa_der, verify_ecdsa_der, Counterparty, KeyDeriver, SecretKeyBytes,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

pub const SWAP_TRACK_RECORD_KEY_BASE: &str = "handcash.swapTrackRecord.v1";
pub const SWAP_RECORD_PROTOCOL: (u8, &str) = (2, "swap record");
pub const SWAP_RECORD_BOX: &str = "swap-record";
pub const SWAP_RECORD_VERSION: u8 = 1;
const ATTESTATION_DOMAIN: &str = "handcash swap record v1\n";
const REPUTATION_CLAIM_DOMAIN: &str = "handcash-claim:v1";
const TAKER_BURIAL_MAX_DELAY_S: i64 = 3 * 3600;
const MAX_ATTESTATIONS_PER_MAKER: usize = 200;
const V1_TAKER_LOCK_S: i64 = 36 * 3600;
const V1_MAKER_LOCK_S: i64 = 18 * 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MakerOutcome {
    Settled,
    Refunded,
    Missed,
    Declined,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockProofAnchor {
    pub chain: String,
    pub txid: String,
    pub main: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at_sec: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_block_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buried_block_time: Option<i64>,
    pub htlc_script_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapFillAttestationPayload {
    pub v: u8,
    pub swap_id: String,
    pub offer: SignedSwapOffer,
    pub taker: String,
    pub pay: String,
    pub receive: String,
    pub fee: Option<SwapFeeWire>,
    pub hash: String,
    pub taker_pub: String,
    pub maker_pub: String,
    pub taken_at: i64,
    pub t1: i64,
    pub t2: i64,
    pub taker_lock: Option<LockProofAnchor>,
    pub maker_lock: Option<LockProofAnchor>,
    pub outcome: MakerOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decline_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at_sec: Option<i64>,
    pub evidence_class: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapFillAttestation {
    #[serde(flatten)]
    pub payload: SwapFillAttestationPayload,
    pub attestation_hash: String,
    pub taker_sig: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maker_sig: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapFillObservation {
    pub swap_id: String,
    pub offer_nonce: String,
    pub maker: String,
    pub taker: String,
    pub taken_at_sec: i64,
    pub outcome: MakerOutcome,
    pub evidence_class: String,
    pub fill_time_sec: Option<u64>,
    pub maker_seen_delay_sec: Option<u64>,
    pub settle_time_sec: Option<u64>,
    pub attestation_hash: String,
    pub is_local: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedMakerBundleSummary {
    pub maker: String,
    pub bundle_hash: String,
    pub created_at: i64,
    pub all_disclosed_settled: bool,
    pub distinct_attesters: Vec<String>,
    pub fills: u32,
    pub misses: u32,
    pub declines: u32,
    pub refunded: u32,
    pub distinct_takers: u32,
    pub fill_time_median_sec: Option<u64>,
    pub fill_time_p90_sec: Option<u64>,
    pub settle_time_median_sec: Option<u64>,
    pub settle_time_p90_sec: Option<u64>,
    pub seq: u64,
    pub prev_bundle_hash: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackRecordStoreState {
    pub v: u8,
    #[serde(default)]
    pub attestations: HashMap<String, SwapFillAttestation>,
    #[serde(default)]
    pub maker_bundles: HashMap<String, Value>,
    #[serde(default)]
    pub previous_maker_bundles: HashMap<String, Value>,
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_pub_hex(s: &str) -> bool {
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_der_hex(s: &str) -> bool {
    s.len() >= 16
        && s.len() <= 160
        && s.len() % 2 == 0
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Deterministic canonical JSON serialization matching `canonicalizeEvidenceJson` in TS.
pub fn canonicalize_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(canonicalize_json).collect();
            format!("[{}]", inner.join(","))
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let entries: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string()),
                        canonicalize_json(v)
                    )
                })
                .collect();
            format!("{{{}}}", entries.join(","))
        }
    }
}

pub fn attestation_preimage(payload: &SwapFillAttestationPayload) -> Result<String, String> {
    let val = serde_json::to_value(payload).map_err(|e| e.to_string())?;
    Ok(format!("{ATTESTATION_DOMAIN}{}", canonicalize_json(&val)))
}

pub fn compute_attestation_hash(payload: &SwapFillAttestationPayload) -> Result<String, String> {
    let pre = attestation_preimage(payload)?;
    Ok(encode_hex(&sha256(pre.as_bytes())))
}

fn has_burial_anchor(lock: Option<&LockProofAnchor>) -> bool {
    let Some(l) = lock else { return false; };
    is_hex(&l.txid.to_ascii_lowercase(), 64)
        && is_hex(&l.htlc_script_hash.to_ascii_lowercase(), 64)
        && l.buried_block_height.is_some_and(|h| h > 0)
        && l.buried_block_time.is_some_and(|t| t > 0)
}

fn classify_evidence(
    outcome: MakerOutcome,
    taken_at_sec: i64,
    taker_lock: Option<&LockProofAnchor>,
    maker_lock: Option<&LockProofAnchor>,
) -> &'static str {
    let taker_buried = has_burial_anchor(taker_lock)
        && taker_lock
            .and_then(|l| l.buried_block_time)
            .is_some_and(|bt| bt <= taken_at_sec + TAKER_BURIAL_MAX_DELAY_S);
    let maker_buried = has_burial_anchor(maker_lock);
    match outcome {
        MakerOutcome::Settled | MakerOutcome::Refunded => {
            if taker_buried && maker_buried { "settled" } else { "unconfirmed" }
        }
        MakerOutcome::Missed | MakerOutcome::Declined => {
            if taker_buried { "settled" } else { "unconfirmed" }
        }
    }
}

fn compute_durations(
    outcome: MakerOutcome,
    taken_at_sec: i64,
    taker_lock: Option<&LockProofAnchor>,
    maker_lock: Option<&LockProofAnchor>,
    settled_at_sec: Option<i64>,
) -> (Option<u64>, Option<u64>, Option<u64>) {
    let taker_buried = taker_lock.and_then(|l| l.buried_block_time);
    let maker_seen_delay = match (taker_buried, maker_lock.and_then(|l| l.seen_at_sec)) {
        (Some(tb), Some(ms)) => Some(ms.saturating_sub(tb).max(0) as u64),
        _ => None,
    };
    let buried_to_buried = match (taker_buried, maker_lock.and_then(|l| l.buried_block_time)) {
        (Some(tb), Some(mb)) => Some(mb.saturating_sub(tb).max(0) as u64),
        _ => None,
    };
    let fill_time = buried_to_buried.or(maker_seen_delay);
    let settle_time = if outcome == MakerOutcome::Settled {
        settled_at_sec.map(|s| s.saturating_sub(taken_at_sec).max(0) as u64)
    } else {
        None
    };
    (fill_time, maker_seen_delay, settle_time)
}

fn classify_record_outcome(record: &SettleRecord) -> Option<MakerOutcome> {
    let outcome = record.outcome?;
    match outcome {
        SettleOutcome::Swapped => Some(MakerOutcome::Settled),
        SettleOutcome::Declined => Some(MakerOutcome::Declined),
        SettleOutcome::Missed => Some(MakerOutcome::Missed),
        SettleOutcome::Expired | SettleOutcome::Unsent => None,
        SettleOutcome::Refunded => {
            if record.declined.is_some() {
                return Some(MakerOutcome::Declined);
            }
            let maker_funded = match record.role {
                SwapRole::Taker => record.peer.funding.is_some() && record.peer.refused.is_none(),
                SwapRole::Maker => record.own.funding.is_some(),
            };
            if !maker_funded {
                Some(MakerOutcome::Missed)
            } else {
                Some(MakerOutcome::Refunded)
            }
        }
    }
}

/// Derive a verifiable fill-time observation from a local `SettleRecord`.
pub fn derive_swap_observation(record: &SettleRecord) -> Option<SwapFillObservation> {
    let outcome = classify_record_outcome(record)?;
    let terms = &record.terms;
    if verify_swap_offer(&terms.offer, terms.taken_at).is_err() {
        return None;
    }
    let maker = terms.offer.offer.maker.to_ascii_lowercase();
    let taker = terms.taker.to_ascii_lowercase();
    if maker == taker {
        return None;
    }
    let maker_pub = terms
        .maker_pub
        .as_deref()
        .or(record.maker_pub.as_deref())?
        .to_ascii_lowercase();
    if !is_pub_hex(&maker_pub) {
        return None;
    }
    let agreed = AgreedTerms {
        terms: terms.clone(),
        maker_pub: maker_pub.clone(),
    };
    let (taker_leg_info, maker_leg_info) = swap_legs(terms).ok()?;
    let (taker_out, _) = leg_outputs(&agreed, SwapLegId::Taker).ok()?;
    let (maker_out, _) = leg_outputs(&agreed, SwapLegId::Maker).ok()?;
    let taker_script_hash = encode_hex(&sha256(&taker_out.script_pub_key));
    let maker_script_hash = encode_hex(&sha256(&maker_out.script_pub_key));

    let taker_lock = match record.role {
        SwapRole::Taker => record.own.funding.as_ref().map(|f| LockProofAnchor {
            chain: taker_leg_info.chain.as_str().to_string(),
            txid: f.txid.to_ascii_lowercase(),
            main: f.main,
            fee: f.fee,
            seen_at_sec: record.own.funded_sent_at.or(record.own.funding_started_at).map(|ms| ms / 1000),
            buried_block_height: if record.own.buried { record.own.buried_block_height } else { None },
            buried_block_time: if record.own.buried {
                record.own.buried_block_time.map(|t| t as i64)
            } else {
                None
            },
            htlc_script_hash: taker_script_hash,
        }),
        SwapRole::Maker => record.peer.funding.as_ref().map(|f| LockProofAnchor {
            chain: taker_leg_info.chain.as_str().to_string(),
            txid: f.txid.to_ascii_lowercase(),
            main: f.main,
            fee: f.fee,
            seen_at_sec: record.peer.seen_at.map(|ms| ms / 1000),
            buried_block_height: if record.peer.buried { record.peer.buried_block_height } else { None },
            buried_block_time: if record.peer.buried {
                record.peer.buried_block_time.map(|t| t as i64)
            } else {
                None
            },
            htlc_script_hash: taker_script_hash,
        }),
    };
    let maker_lock = match record.role {
        SwapRole::Taker => record.peer.funding.as_ref().filter(|_| record.peer.refused.is_none()).map(|f| LockProofAnchor {
            chain: maker_leg_info.chain.as_str().to_string(),
            txid: f.txid.to_ascii_lowercase(),
            main: f.main,
            fee: f.fee,
            seen_at_sec: record.peer.seen_at.map(|ms| ms / 1000),
            buried_block_height: if record.peer.buried { record.peer.buried_block_height } else { None },
            buried_block_time: if record.peer.buried {
                record.peer.buried_block_time.map(|t| t as i64)
            } else {
                None
            },
            htlc_script_hash: maker_script_hash,
        }),
        SwapRole::Maker => record.own.funding.as_ref().map(|f| LockProofAnchor {
            chain: maker_leg_info.chain.as_str().to_string(),
            txid: f.txid.to_ascii_lowercase(),
            main: f.main,
            fee: f.fee,
            seen_at_sec: record.own.funded_sent_at.or(record.own.funding_started_at).map(|ms| ms / 1000),
            buried_block_height: if record.own.buried { record.own.buried_block_height } else { None },
            buried_block_time: if record.own.buried {
                record.own.buried_block_time.map(|t| t as i64)
            } else {
                None
            },
            htlc_script_hash: maker_script_hash,
        }),
    };

    let taken_at_sec = terms.taken_at / 1000;
    let settled_at_sec = record.settled_at.map(|ms| ms / 1000);
    let evidence_class = classify_evidence(outcome, taken_at_sec, taker_lock.as_ref(), maker_lock.as_ref());
    let (fill_time_sec, maker_seen_delay_sec, settle_time_sec) =
        compute_durations(outcome, taken_at_sec, taker_lock.as_ref(), maker_lock.as_ref(), settled_at_sec);

    let payload = SwapFillAttestationPayload {
        v: SWAP_RECORD_VERSION,
        swap_id: terms.swap_id.to_ascii_lowercase(),
        offer: terms.offer.clone(),
        taker: taker.clone(),
        pay: terms.pay.clone(),
        receive: terms.receive.clone(),
        fee: terms.fee.clone(),
        hash: terms.hash.to_ascii_lowercase(),
        taker_pub: terms.taker_pub.to_ascii_lowercase(),
        maker_pub,
        taken_at: terms.taken_at,
        t1: terms.t1,
        t2: terms.t2,
        taker_lock,
        maker_lock,
        outcome,
        decline_reason: record.declined.clone(),
        settled_at_sec,
        evidence_class: evidence_class.to_string(),
        created_at: record.updated_at,
    };
    let attestation_hash = compute_attestation_hash(&payload).ok()?;

    Some(SwapFillObservation {
        swap_id: payload.swap_id,
        offer_nonce: terms.offer.offer.nonce.clone(),
        maker,
        taker,
        taken_at_sec,
        outcome,
        evidence_class: evidence_class.to_string(),
        fill_time_sec,
        maker_seen_delay_sec,
        settle_time_sec,
        attestation_hash,
        is_local: true,
    })
}

/// Sign a taker-originated `SwapFillAttestation` under BRC-42 `(2, "swap record")`.
pub fn sign_swap_fill_attestation(
    payload: SwapFillAttestationPayload,
    taker_root: &SecretKeyBytes,
) -> Result<SwapFillAttestation, String> {
    let pub_hex = taker_root.public_key_hex().map_err(|e| e.to_string())?;
    if !pub_hex.eq_ignore_ascii_case(&payload.taker) {
        return Err("taker_root does not match payload.taker".into());
    }
    let pre = attestation_preimage(&payload)?;
    let digest = sha256(pre.as_bytes());
    let deriver = KeyDeriver::new(taker_root.clone());
    let child = deriver
        .derive_private_key(
            SWAP_RECORD_PROTOCOL,
            &payload.swap_id,
            Counterparty::parse(Some("anyone"), false),
        )
        .map_err(|e| e.to_string())?;
    let sig = sign_ecdsa_der(&child, &digest).map_err(|e| e.to_string())?;
    Ok(SwapFillAttestation {
        payload,
        attestation_hash: encode_hex(&digest),
        taker_sig: encode_hex(&sig),
        maker_sig: None,
    })
}

fn valid_lock_anchor(
    anchor: &LockProofAnchor,
    expected_chain: &str,
    expected_script_hash: &str,
) -> bool {
    anchor.chain.eq_ignore_ascii_case(expected_chain)
        && is_hex(&anchor.txid.to_ascii_lowercase(), 64)
        && anchor.htlc_script_hash.eq_ignore_ascii_case(expected_script_hash)
        && anchor.seen_at_sec.is_none_or(|t| t > 0)
        && anchor.buried_block_height.is_none_or(|h| h > 0)
        && anchor.buried_block_time.is_none_or(|t| t > 0)
}

/// Independently verify a taker-signed `SwapFillAttestation` (never trust any offer-book relay).
pub fn verify_swap_fill_attestation(
    att: &SwapFillAttestation,
    require_settled_only: bool,
) -> Result<SwapFillObservation, String> {
    let p = &att.payload;
    if p.v != SWAP_RECORD_VERSION {
        return Err("unsupported-version".into());
    }
    if !is_hex(&p.swap_id, 32) {
        return Err("bad-swap-id".into());
    }
    if !is_pub_hex(&p.taker) || !is_pub_hex(&p.taker_pub) || !is_pub_hex(&p.maker_pub) {
        return Err("bad-pubkey".into());
    }
    if !is_hex(&p.hash, 64) || !is_hex(&att.attestation_hash, 64) {
        return Err("bad-hash".into());
    }
    if !is_der_hex(&att.taker_sig) {
        return Err("bad-taker-sig".into());
    }
    if let Some(ref msig) = att.maker_sig {
        if !is_der_hex(msig) {
            return Err("bad-maker-sig".into());
        }
    }
    if p.evidence_class != "settled" && p.evidence_class != "unconfirmed" {
        return Err("bad-evidence-class".into());
    }
    if verify_swap_offer(&p.offer, p.taken_at).is_err() {
        return Err("invalid-offer".into());
    }
    let maker = p.offer.offer.maker.to_ascii_lowercase();
    let taker = p.taker.to_ascii_lowercase();
    if maker == taker {
        return Err("self-trade".into());
    }
    let pay_u: u128 = p.pay.parse().map_err(|_| "bad-pay".to_string())?;
    let recv_u: u128 = p.receive.parse().map_err(|_| "bad-receive".to_string())?;
    let expected_recv = fill_offer(&p.offer.offer, pay_u, 0).ok_or_else(|| "wrong-receive".to_string())?;
    if expected_recv != recv_u {
        return Err("wrong-receive".into());
    }
    let give_coin = parse_swap_asset(&p.offer.offer.give).ok_or_else(|| "bad-asset".to_string())?;
    let get_coin = parse_swap_asset(&p.offer.offer.get).ok_or_else(|| "bad-asset".to_string())?;
    let expected_fee = swap_fee(give_coin, get_coin, pay_u, recv_u);
    let fee_matches = match (expected_fee, &p.fee) {
        (None, None) => true,
        (Some(ef), Some(wf)) => {
            let leg_str = match ef.leg {
                SwapLegId::Taker => "taker",
                SwapLegId::Maker => "maker",
            };
            wf.leg == leg_str && wf.amount == ef.amount.to_string()
        }
        _ => false,
    };
    if !fee_matches {
        return Err("wrong-fee".into());
    }
    let taken_at_sec = p.taken_at / 1000;
    let version = if p.t1 == taken_at_sec + TAKER_LOCK_S as i64 && p.t2 == taken_at_sec + MAKER_LOCK_S as i64 {
        2u8
    } else if p.t1 == taken_at_sec + V1_TAKER_LOCK_S && p.t2 == taken_at_sec + V1_MAKER_LOCK_S {
        1u8
    } else {
        return Err("wrong-locktimes".into());
    };

    let agreed = AgreedTerms {
        terms: SwapTerms {
            v: version,
            swap_id: p.swap_id.clone(),
            offer: p.offer.clone(),
            taker: taker.clone(),
            pay: p.pay.clone(),
            receive: p.receive.clone(),
            fee: p.fee.clone(),
            hash: p.hash.clone(),
            taker_pub: p.taker_pub.clone(),
            maker_pub: Some(p.maker_pub.clone()),
            taken_at: p.taken_at,
            t1: p.t1,
            t2: p.t2,
        },
        maker_pub: p.maker_pub.clone(),
    };
    let (taker_leg, maker_leg) = swap_legs(&agreed.terms)?;
    let (taker_out, _) = leg_outputs(&agreed, SwapLegId::Taker)?;
    let (maker_out, _) = leg_outputs(&agreed, SwapLegId::Maker)?;
    let expected_taker_sh = encode_hex(&sha256(&taker_out.script_pub_key));
    let expected_maker_sh = encode_hex(&sha256(&maker_out.script_pub_key));

    if let Some(ref tl) = p.taker_lock {
        if !valid_lock_anchor(tl, taker_leg.chain.as_str(), &expected_taker_sh) {
            return Err("bad-taker-lock".into());
        }
    }
    if let Some(ref ml) = p.maker_lock {
        if !valid_lock_anchor(ml, maker_leg.chain.as_str(), &expected_maker_sh) {
            return Err("bad-maker-lock".into());
        }
    }
    if p.outcome == MakerOutcome::Settled && (p.taker_lock.is_none() || p.maker_lock.is_none()) {
        return Err("settled-missing-locks".into());
    }

    let verified_class = classify_evidence(p.outcome, taken_at_sec, p.taker_lock.as_ref(), p.maker_lock.as_ref());
    if p.evidence_class == "settled" && verified_class != "settled" {
        return Err("inflated-evidence-class".into());
    }
    if require_settled_only && verified_class != "settled" {
        return Err("unconfirmed-rejected".into());
    }

    let pre = attestation_preimage(p)?;
    let digest = sha256(pre.as_bytes());
    let expected_hash = encode_hex(&digest);
    if !att.attestation_hash.eq_ignore_ascii_case(&expected_hash) {
        return Err("hash-mismatch".into());
    }

    let anyone = KeyDeriver::new(anyone_private_key());
    let taker_pub_key = anyone
        .derive_public_key(
            SWAP_RECORD_PROTOCOL,
            &p.swap_id,
            Counterparty::parse(Some(&taker), false),
            false,
        )
        .map_err(|_| "signature-error".to_string())?;
    let taker_sig_bytes = decode_hex(&att.taker_sig).map_err(|_| "signature-error".to_string())?;
    if !verify_ecdsa_der(&taker_pub_key, &digest, &taker_sig_bytes).unwrap_or(false) {
        return Err("invalid-taker-sig".into());
    }
    if let Some(ref msig) = att.maker_sig {
        let maker_pub_key = anyone
            .derive_public_key(
                SWAP_RECORD_PROTOCOL,
                &p.swap_id,
                Counterparty::parse(Some(&maker), false),
                false,
            )
            .map_err(|_| "signature-error".to_string())?;
        let msig_bytes = decode_hex(msig).map_err(|_| "signature-error".to_string())?;
        if !verify_ecdsa_der(&maker_pub_key, &digest, &msig_bytes).unwrap_or(false) {
            return Err("invalid-maker-sig".into());
        }
    }

    let (fill_time_sec, maker_seen_delay_sec, settle_time_sec) =
        compute_durations(p.outcome, taken_at_sec, p.taker_lock.as_ref(), p.maker_lock.as_ref(), p.settled_at_sec);

    Ok(SwapFillObservation {
        swap_id: p.swap_id.clone(),
        offer_nonce: p.offer.offer.nonce.clone(),
        maker,
        taker,
        taken_at_sec,
        outcome: p.outcome,
        evidence_class: verified_class.to_string(),
        fill_time_sec,
        maker_seen_delay_sec,
        settle_time_sec,
        attestation_hash: expected_hash,
        is_local: false,
    })
}

fn verify_evidence_sig(sig: &Value, preimage: &str, expected_identity: Option<&str>) -> Option<String> {
    let signer = sig.get("signer")?;
    let mode = signer.get("mode")?.as_str()?;
    let identity = signer.get("identityKey")?.as_str()?.to_ascii_lowercase();
    if !is_pub_hex(&identity) {
        return None;
    }
    if let Some(exp) = expected_identity {
        if !identity.eq_ignore_ascii_case(exp) {
            return None;
        }
    }
    let sig_hex = sig.get("signatureDerHex")?.as_str()?;
    let sig_bytes = decode_hex(sig_hex).ok()?;
    let digest = sha256(preimage.as_bytes());
    if mode == "identity" {
        let pub_bytes = decode_hex(&identity).ok()?;
        let arr: [u8; 33] = pub_bytes.try_into().ok()?;
        return verify_ecdsa_der(&arr, &digest, &sig_bytes).unwrap_or(false).then_some(identity);
    }
    if mode == "brc43" {
        let proto = signer.get("protocolID")?.as_array()?;
        if proto.len() != 2 {
            return None;
        }
        let level = proto[0].as_u64()? as u8;
        let name = proto[1].as_str()?;
        let key_id = signer.get("keyID")?.as_str()?;
        let counterparty = signer.get("counterparty")?.as_str()?;
        if counterparty != "anyone" {
            return None;
        }
        let anyone = KeyDeriver::new(anyone_private_key());
        let pub_bytes = anyone
            .derive_public_key((level, name), key_id, Counterparty::parse(Some(&identity), false), false)
            .ok()?;
        if let Some(dp) = signer.get("derivedPublicKey").and_then(Value::as_str) {
            if !encode_hex(&pub_bytes).eq_ignore_ascii_case(dp) {
                return None;
            }
        }
        return verify_ecdsa_der(&pub_bytes, &digest, &sig_bytes).unwrap_or(false).then_some(identity);
    }
    None
}

/// Verify a maker's `SelectiveReputationBundle` (`evidenceBundle.ts` format) in Rust.
pub fn verify_maker_reputation_bundle_json(
    bundle: &Value,
    require_settled_only: bool,
) -> Result<VerifiedMakerBundleSummary, String> {
    if bundle.get("v").and_then(Value::as_u64) != Some(1) {
        return Err("unsupported bundle version".into());
    }
    if bundle.get("kind").and_then(Value::as_str) != Some("reputation") {
        return Err("not a reputation bundle".into());
    }
    let payload = bundle.get("payload").ok_or("missing payload")?;
    let bundle_hash = bundle.get("bundleHash").and_then(Value::as_str).ok_or("missing bundleHash")?.to_ascii_lowercase();
    let preimage = format!("handcash-evidence:v1:reputation\n{}", canonicalize_json(payload));
    let computed_hash = encode_hex(&sha256(preimage.as_bytes()));
    if computed_hash != bundle_hash {
        return Err("bundleHash mismatch".into());
    }
    let maker = payload
        .get("subjectIdentityKey")
        .and_then(Value::as_str)
        .ok_or("missing subjectIdentityKey")?
        .to_ascii_lowercase();
    if !is_pub_hex(&maker) {
        return Err("bad subjectIdentityKey".into());
    }
    let created_at = payload.get("createdAt").and_then(Value::as_i64).unwrap_or(0);

    // Verify claimsRoot over payload.commitments.
    let commitments = payload.get("commitments").and_then(Value::as_array).ok_or("missing commitments")?;
    let mut sorted_commitments: Vec<(&str, &str, String)> = Vec::with_capacity(commitments.len());
    let mut commitment_map: HashMap<&str, (&str, String)> = HashMap::new();
    for c in commitments {
        let k = c.get("key").and_then(Value::as_str).ok_or("bad commitment key")?;
        let ec = c.get("evidenceClass").and_then(Value::as_str).ok_or("bad commitment class")?;
        let ch = c.get("commitmentHex").and_then(Value::as_str).ok_or("bad commitment hex")?.to_ascii_lowercase();
        sorted_commitments.push((k, ec, ch.clone()));
        commitment_map.insert(k, (ec, ch));
    }
    sorted_commitments.sort_by(|a, b| a.0.cmp(b.0));
    let root_arr: Vec<Value> = sorted_commitments
        .iter()
        .map(|(k, ec, ch)| json!({ "key": k, "evidenceClass": ec, "commitmentHex": ch }))
        .collect();
    let root_pre = format!("handcash-claims-root:v1\n{}", canonicalize_json(&Value::Array(root_arr)));
    let expected_root = encode_hex(&sha256(root_pre.as_bytes()));
    let claimed_root = payload.get("claimsRoot").and_then(Value::as_str).unwrap_or_default().to_ascii_lowercase();
    if expected_root != claimed_root {
        return Err("claimsRoot mismatch".into());
    }

    // Verify subject signature.
    let subj_sig = bundle.get("subjectSignature").ok_or("missing subjectSignature")?;
    if verify_evidence_sig(subj_sig, &preimage, Some(&maker)).is_none() {
        return Err("invalid subjectSignature".into());
    }

    // Verify optional counterparty attestations.
    let mut distinct_attesters: Vec<String> = Vec::new();
    if let Some(atts) = bundle.get("attestations").and_then(Value::as_array) {
        for a in atts {
            if let Some(id) = verify_evidence_sig(a, &preimage, None) {
                if id != maker && !distinct_attesters.contains(&id) {
                    distinct_attesters.push(id);
                }
            }
        }
    }

    // Verify every disclosed claim against its salted commitment.
    let disclosed = bundle.get("disclosed").and_then(Value::as_array).ok_or("missing disclosed")?;
    let mut claims: HashMap<String, Value> = HashMap::new();
    let mut all_settled = !disclosed.is_empty();
    for dc in disclosed {
        let k = dc.get("key").and_then(Value::as_str).ok_or("bad disclosed key")?;
        let ec = dc.get("evidenceClass").and_then(Value::as_str).ok_or("bad disclosed class")?;
        let salt = dc.get("saltHex").and_then(Value::as_str).ok_or("bad salt")?.to_ascii_lowercase();
        let val = dc.get("value").ok_or("missing value")?;
        let mut sources: Vec<String> = dc
            .get("sourceBundleHashes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        sources.sort();
        let sources_val = Value::Array(sources.into_iter().map(Value::String).collect());
        let claim_pre = format!(
            "{REPUTATION_CLAIM_DOMAIN}\n{k}\n{ec}\n{}\n{}\n{salt}",
            canonicalize_json(val),
            canonicalize_json(&sources_val)
        );
        let computed_comm = encode_hex(&sha256(claim_pre.as_bytes()));
        let Some((comm_ec, comm_hex)) = commitment_map.get(k) else {
            return Err("disclosed claim missing commitment".into());
        };
        if *comm_ec != ec || *comm_hex != computed_comm {
            return Err("disclosed claim commitment mismatch".into());
        }
        if ec != "settled" {
            all_settled = false;
        }
        claims.insert(k.to_string(), val.clone());
    }
    if require_settled_only && !all_settled {
        return Err("unconfirmed disclosed claims".into());
    }

    let num_u32 = |k: &str| claims.get(k).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
    let num_u64 = |k: &str| claims.get(k).and_then(Value::as_u64);
    let fills = num_u32("swap.fills").ok_or("missing swap.fills")?;
    let misses = num_u32("swap.misses").ok_or("missing swap.misses")?;
    let declines = num_u32("swap.declines").ok_or("missing swap.declines")?;
    let refunded = num_u32("swap.refunded").unwrap_or(0);
    let distinct_takers = num_u32("swap.distinctTakers").unwrap_or(0);
    let seq = num_u64("swap.seq").unwrap_or(u64::from(fills + misses + declines + refunded));
    let prev_bundle_hash = claims
        .get("swap.prevBundleHash")
        .and_then(Value::as_str)
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| is_hex(s, 64));

    Ok(VerifiedMakerBundleSummary {
        maker,
        bundle_hash,
        created_at,
        all_disclosed_settled: all_settled,
        distinct_attesters,
        fills,
        misses,
        declines,
        refunded,
        distinct_takers,
        fill_time_median_sec: num_u64("swap.fillTimeMedianSec"),
        fill_time_p90_sec: num_u64("swap.fillTimeP90Sec"),
        settle_time_median_sec: num_u64("swap.settleTimeMedianSec"),
        settle_time_p90_sec: num_u64("swap.settleTimeP90Sec"),
        seq,
        prev_bundle_hash,
    })
}

/// Compute one maker's verified track record by merging local facts, verified
/// taker-signed attestations, and optional current/previous selective reputation bundles.
pub fn compute_maker_track_record(
    maker_identity_key: &str,
    local_observations: &[SwapFillObservation],
    attestations: &[SwapFillAttestation],
    maker_bundle: Option<&Value>,
    previous_maker_bundle: Option<&Value>,
    require_settled_only: bool,
) -> MakerTrackRecord {
    let maker = maker_identity_key.to_ascii_lowercase();
    let mut by_swap: HashMap<String, SwapFillObservation> = HashMap::new();
    let mut insert_obs = |obs: SwapFillObservation| {
        if obs.maker != maker || obs.taker == maker {
            return;
        }
        if require_settled_only && obs.evidence_class != "settled" {
            return;
        }
        let score = |o: &SwapFillObservation| -> u8 {
            (if o.evidence_class == "settled" { 2 } else { 0 }) + u8::from(o.is_local)
        };
        match by_swap.get(&obs.swap_id) {
            Some(prev) if score(&obs) <= score(prev) => {}
            _ => {
                by_swap.insert(obs.swap_id.clone(), obs);
            }
        }
    };

    for obs in local_observations {
        insert_obs(obs.clone());
    }
    for att in attestations {
        if let Ok(obs) = verify_swap_fill_attestation(att, require_settled_only) {
            insert_obs(obs);
        }
    }

    let mut fills = 0u32;
    let mut misses = 0u32;
    let mut declines = 0u32;
    let mut refunded = 0u32;
    let mut settled_count = 0u32;
    let mut unconfirmed_count = 0u32;
    let mut takers: HashSet<String> = HashSet::new();
    let mut fill_times: Vec<u64> = Vec::new();
    let mut settle_times: Vec<u64> = Vec::new();

    for obs in by_swap.values() {
        takers.insert(obs.taker.clone());
        if obs.evidence_class == "settled" {
            settled_count += 1;
        } else {
            unconfirmed_count += 1;
        }
        match obs.outcome {
            MakerOutcome::Settled => {
                fills += 1;
                if let Some(ft) = obs.fill_time_sec {
                    fill_times.push(ft);
                }
                if let Some(st) = obs.settle_time_sec {
                    settle_times.push(st);
                }
            }
            MakerOutcome::Missed => misses += 1,
            MakerOutcome::Declined => declines += 1,
            MakerOutcome::Refunded => {
                refunded += 1;
                if obs.evidence_class == "settled" {
                    if let Some(ft) = obs.fill_time_sec {
                        fill_times.push(ft);
                    }
                }
            }
        }
    }

    let total_tracked = fills + misses + declines + refunded;
    let mut record = MakerTrackRecord {
        maker: maker.clone(),
        fills,
        misses,
        declines,
        refunded,
        total_tracked,
        settled_count,
        unconfirmed_count,
        distinct_takers: takers.len() as u32,
        fill_time_median_sec: compute_median(&fill_times),
        fill_time_p90_sec: compute_p90(&fill_times),
        settle_time_median_sec: compute_median(&settle_times),
        settle_time_p90_sec: compute_p90(&settle_times),
        suppression_detected: false,
        suppression_reason: None,
        evidence_class: if settled_count > 0 {
            "settled".to_string()
        } else if unconfirmed_count > 0 {
            "unconfirmed".to_string()
        } else {
            "none".to_string()
        },
    };

    let verified_cur = maker_bundle
        .and_then(|b| verify_maker_reputation_bundle_json(b, false).ok())
        .filter(|s| s.maker == maker);
    let verified_prev = previous_maker_bundle
        .and_then(|b| verify_maker_reputation_bundle_json(b, false).ok())
        .filter(|s| s.maker == maker);

    if let Some(s) = verified_cur {
        if s.misses < record.misses {
            record.suppression_detected = true;
            record.suppression_reason = Some(format!(
                "Maker bundle reports {} missed fill(s), but {} verified miss(es) exist.",
                s.misses, record.misses
            ));
        }
        if let Some(prev) = verified_prev {
            if s.misses < prev.misses {
                record.suppression_detected = true;
                record.suppression_reason = Some("Maker bundle lowered its previously signed miss count.".into());
            } else if s.seq < prev.seq || (s.seq == prev.seq && s.bundle_hash != prev.bundle_hash) {
                record.suppression_detected = true;
                record.suppression_reason = Some("Maker bundle broke its monotonic sequence chain.".into());
            }
        }

        if record.total_tracked == 0
            && !record.suppression_detected
            && !s.distinct_attesters.is_empty()
            && (!require_settled_only || s.all_disclosed_settled)
        {
            record.fills = s.fills;
            record.misses = s.misses;
            record.declines = s.declines;
            record.refunded = s.refunded;
            record.total_tracked = s.fills + s.misses + s.declines + s.refunded;
            record.distinct_takers = s.distinct_takers.max(s.distinct_attesters.len() as u32);
            record.fill_time_median_sec = s.fill_time_median_sec;
            record.fill_time_p90_sec = s.fill_time_p90_sec;
            record.settle_time_median_sec = s.settle_time_median_sec;
            record.settle_time_p90_sec = s.settle_time_p90_sec;
            if s.all_disclosed_settled {
                record.settled_count = record.total_tracked;
                record.evidence_class = if record.total_tracked > 0 { "settled" } else { "none" }.into();
            } else {
                record.unconfirmed_count = record.total_tracked;
                record.evidence_class = if record.total_tracked > 0 { "unconfirmed" } else { "none" }.into();
            }
        } else if s.misses > record.misses {
            record.misses = s.misses;
            record.total_tracked = record.fills + record.misses + record.declines + record.refunded;
        }
    }

    record
}

fn storage_key(summary: &SessionSummary) -> String {
    format!(
        "{SWAP_TRACK_RECORD_KEY_BASE}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.to_ascii_lowercase()
    )
}

pub fn read_track_record_store(services: &AppServices) -> TrackRecordStoreState {
    let Some(summary) = services.current_session_summary() else {
        return TrackRecordStoreState { v: 1, ..Default::default() };
    };
    let Some(raw) = services.durable.get(&storage_key(&summary)) else {
        return TrackRecordStoreState { v: 1, ..Default::default() };
    };
    serde_json::from_str(&raw).unwrap_or(TrackRecordStoreState { v: 1, ..Default::default() })
}

fn write_track_record_store(services: &AppServices, state: &TrackRecordStoreState) {
    let Some(summary) = services.current_session_summary() else {
        return;
    };
    if let Ok(json) = serde_json::to_string(state) {
        let _ = services.durable.try_set(&storage_key(&summary), &json, false);
    }
}

fn prune_maker_attestations(state: &mut TrackRecordStoreState, maker: &str) {
    let mut entries: Vec<(String, MakerOutcome, i64)> = state
        .attestations
        .iter()
        .filter(|(_, a)| a.payload.offer.offer.maker.eq_ignore_ascii_case(maker))
        .map(|(id, a)| (id.clone(), a.payload.outcome, a.payload.created_at))
        .collect();
    if entries.len() <= MAX_ATTESTATIONS_PER_MAKER {
        return;
    }
    entries.sort_by(|a, b| b.2.cmp(&a.2));
    let mut kept: HashSet<String> = HashSet::new();
    for (id, outcome, _) in &entries {
        if *outcome == MakerOutcome::Missed && kept.len() < MAX_ATTESTATIONS_PER_MAKER {
            kept.insert(id.clone());
        }
    }
    for (id, _, _) in &entries {
        if kept.len() >= MAX_ATTESTATIONS_PER_MAKER {
            break;
        }
        kept.insert(id.clone());
    }
    for (id, _, _) in &entries {
        if !kept.contains(id) {
            state.attestations.remove(id);
        }
    }
}

pub fn ingest_verified_attestation(services: &AppServices, att: SwapFillAttestation) -> bool {
    if verify_swap_fill_attestation(&att, false).is_err() {
        return false;
    }
    let mut state = read_track_record_store(services);
    state.v = 1;
    let id = att.payload.swap_id.clone();
    if let Some(existing) = state.attestations.get(&id) {
        let upgrade = existing.payload.evidence_class != "settled" && att.payload.evidence_class == "settled";
        let gained_sig = existing.maker_sig.is_none() && att.maker_sig.is_some();
        if !upgrade && !gained_sig {
            return false;
        }
    }
    let maker = att.payload.offer.offer.maker.to_ascii_lowercase();
    state.attestations.insert(id, att);
    prune_maker_attestations(&mut state, &maker);
    write_track_record_store(services, &state);
    true
}

pub fn ingest_verified_maker_bundle(services: &AppServices, bundle: Value) -> bool {
    let Ok(summary) = verify_maker_reputation_bundle_json(&bundle, false) else {
        return false;
    };
    let mut state = read_track_record_store(services);
    state.v = 1;
    if let Some(cur) = state.maker_bundles.get(&summary.maker) {
        if cur
            .get("bundleHash")
            .and_then(Value::as_str)
            .is_some_and(|h| h.eq_ignore_ascii_case(&summary.bundle_hash))
        {
            return false;
        }
        state
            .previous_maker_bundles
            .insert(summary.maker.clone(), cur.clone());
    }
    state.maker_bundles.insert(summary.maker, bundle);
    write_track_record_store(services, &state);
    true
}

pub fn compute_local_maker_track_records(
    services: &AppServices,
    makers: &[String],
) -> HashMap<String, MakerTrackRecord> {
    let store = read_track_record_store(services);
    let settle = read_settle_state(services);
    let local_obs: Vec<SwapFillObservation> = settle
        .swaps
        .values()
        .filter_map(derive_swap_observation)
        .collect();
    let attestations: Vec<SwapFillAttestation> = store.attestations.values().cloned().collect();
    let mut out = HashMap::new();
    for raw in makers {
        let m = raw.trim().to_ascii_lowercase();
        if m.is_empty() || out.contains_key(&m) {
            continue;
        }
        let rec = compute_maker_track_record(
            &m,
            &local_obs,
            &attestations,
            store.maker_bundles.get(&m),
            store.previous_maker_bundles.get(&m),
            false,
        );
        out.insert(m, rec);
    }
    out
}

/// Fetch relayed attestations and maker reputation bundles from BRC-CLOUD,
/// verify every item locally (never trusting the host), persist verified items,
/// and return the merged verified track record map + degraded flag.
pub async fn load_verified_maker_track_records(
    services: &AppServices,
    makers: &[String],
) -> (HashMap<String, MakerTrackRecord>, bool) {
    let mut unique: Vec<String> = makers
        .iter()
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .collect();
    unique.sort();
    unique.dedup();
    if unique.is_empty() {
        return (HashMap::new(), false);
    }
    let mut degraded = false;
    if !services.is_network_disabled() {
        let url = swap_offer_book_url(&format!("/records?makers={}", unique.join(",")));
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build();
        if let Ok(client) = client {
            match client.get(&url).header("Accept", "application/json").send().await {
                Ok(res) if res.status().is_success() => {
                    if let Ok(body) = res.json::<Value>().await {
                        if let Some(items) = body
                            .get("attestations")
                            .or_else(|| body.get("records"))
                            .and_then(Value::as_array)
                        {
                            for item in items {
                                if let Ok(att) = serde_json::from_value::<SwapFillAttestation>(item.clone()) {
                                    ingest_verified_attestation(services, att);
                                }
                            }
                        }
                        if let Some(bundles) = body.get("reputationBundles").and_then(Value::as_array) {
                            for b in bundles {
                                ingest_verified_maker_bundle(services, b.clone());
                            }
                        }
                    }
                }
                Ok(res) if matches!(res.status().as_u16(), 404 | 405) => {}
                _ => degraded = true,
            }
        } else {
            degraded = true;
        }
    }
    let _ = now_ms();
    (compute_local_maker_track_records(services, &unique), degraded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machines::MarketCoin;
    use crate::swap_service::{
        route_swap_with_records, sign_swap_offer, ExolixQuote, OfferPrice, RankedSwapRoute,
        SwapOffer,
    };
    use crate::swap_settle::{FundingRef, OwnLeg, PeerLeg};

    fn key_from_byte(b: u8) -> SecretKeyBytes {
        let mut raw = [0u8; 32];
        raw[31] = b;
        SecretKeyBytes::from_bytes(raw).expect("valid key")
    }

    fn make_offer(maker_key: &SecretKeyBytes, nonce_byte: u8, give_price: &str, created_at: i64) -> SignedSwapOffer {
        let maker = maker_key.public_key_hex().unwrap();
        let offer = SwapOffer {
            v: 1,
            maker,
            give: "ltc".into(),
            get: "bsv".into(),
            price: OfferPrice {
                give: give_price.into(),
                get: "1000000".into(),
            },
            min_get: "100000".into(),
            max_get: "5000000".into(),
            created_at,
            expires_at: created_at + 3_600_000,
            nonce: format!("{:02x}", nonce_byte).repeat(32),
            messagebox: None,
        };
        sign_swap_offer(offer, maker_key).unwrap()
    }

    fn make_settle_record(
        maker_key: &SecretKeyBytes,
        taker_key: &SecretKeyBytes,
        swap_id_byte: u8,
        taken_at_ms: i64,
        outcome: SettleOutcome,
        taker_buried_time: Option<u64>,
        maker_buried_time: Option<u64>,
        settled_at_ms: Option<i64>,
    ) -> SettleRecord {
        let offer = make_offer(maker_key, swap_id_byte, "500000", taken_at_ms - 60_000);
        let taker = taker_key.public_key_hex().unwrap();
        let maker_pub = key_from_byte(swap_id_byte.wrapping_add(40)).public_key_hex().unwrap();
        let taker_pub = key_from_byte(swap_id_byte.wrapping_add(80)).public_key_hex().unwrap();
        let taken_s = taken_at_ms / 1000;
        let pay = 1_000_000u128;
        let recv = fill_offer(&offer.offer, pay, 0).unwrap();
        let fee = swap_fee(MarketCoin::Ltc, MarketCoin::Bsv, pay, recv).map(|f| SwapFeeWire {
            leg: match f.leg {
                SwapLegId::Taker => "taker".into(),
                SwapLegId::Maker => "maker".into(),
            },
            amount: f.amount.to_string(),
        });
        SettleRecord {
            v: 1,
            role: SwapRole::Taker,
            counterparty: offer.offer.maker.clone(),
            terms: SwapTerms {
                v: 2,
                swap_id: format!("{:02x}", swap_id_byte).repeat(16),
                offer,
                taker,
                pay: pay.to_string(),
                receive: recv.to_string(),
                fee,
                hash: "aa".repeat(32),
                taker_pub,
                maker_pub: Some(maker_pub.clone()),
                taken_at: taken_at_ms,
                t1: taken_s + TAKER_LOCK_S as i64,
                t2: taken_s + MAKER_LOCK_S as i64,
            },
            maker_pub: Some(maker_pub),
            accepted: true,
            declined: (outcome == SettleOutcome::Declined).then(|| "busy".into()),
            secret: None,
            own: OwnLeg {
                funding: Some(FundingRef {
                    txid: "11".repeat(32),
                    main: 0,
                    fee: Some(1),
                    beef: None,
                }),
                buried: taker_buried_time.is_some(),
                buried_block_time: taker_buried_time,
                buried_block_height: taker_buried_time.map(|_| 850_000),
                buried_at: taker_buried_time.map(|t| (t as i64) * 1000),
                ..Default::default()
            },
            peer: PeerLeg {
                funding: maker_buried_time.map(|_| FundingRef {
                    txid: "22".repeat(32),
                    main: 0,
                    fee: None,
                    beef: None,
                }),
                seen_at: maker_buried_time.map(|t| ((t - 120) as i64) * 1000),
                buried: maker_buried_time.is_some(),
                buried_block_time: maker_buried_time,
                buried_block_height: maker_buried_time.map(|_| 2_700_000),
                buried_at: maker_buried_time.map(|t| (t as i64) * 1000),
                ..Default::default()
            },
            phase: None,
            waiting: None,
            outcome: Some(outcome),
            settled_at: settled_at_ms,
            fee_reported_at: None,
            last_error: None,
            created_at: taken_at_ms,
            updated_at: settled_at_ms.unwrap_or(taken_at_ms + 1_000),
        }
    }

    #[test]
    fn derives_fill_time_settle_time_and_excludes_self_trades() {
        let maker = key_from_byte(11);
        let taker = key_from_byte(12);
        let base_s: u64 = 1_700_000_000;
        let rec = make_settle_record(
            &maker,
            &taker,
            1,
            (base_s as i64) * 1000,
            SettleOutcome::Swapped,
            Some(base_s + 300),
            Some(base_s + 900),
            Some(((base_s + 1200) as i64) * 1000),
        );
        let obs = derive_swap_observation(&rec).expect("valid observation");
        assert_eq!(obs.outcome, MakerOutcome::Settled);
        assert_eq!(obs.evidence_class, "settled");
        assert_eq!(obs.fill_time_sec, Some(600));
        assert_eq!(obs.settle_time_sec, Some(1200));

        // Self-trade must be rejected.
        let self_rec = make_settle_record(
            &maker,
            &maker,
            2,
            (base_s as i64) * 1000,
            SettleOutcome::Swapped,
            Some(base_s + 300),
            Some(base_s + 600),
            Some(((base_s + 900) as i64) * 1000),
        );
        assert!(derive_swap_observation(&self_rec).is_none());
    }

    #[test]
    fn verifies_signed_attestation_and_rejects_forgery_and_inflated_class() {
        let maker = key_from_byte(21);
        let taker = key_from_byte(22);
        let base_s: i64 = 1_700_010_000;
        let rec = make_settle_record(
            &maker,
            &taker,
            3,
            base_s * 1000,
            SettleOutcome::Swapped,
            Some((base_s + 200) as u64),
            Some((base_s + 800) as u64),
            Some((base_s + 1000) * 1000),
        );
        let agreed = AgreedTerms {
            terms: rec.terms.clone(),
            maker_pub: rec.maker_pub.clone().unwrap(),
        };
        let (t_out, _) = leg_outputs(&agreed, SwapLegId::Taker).unwrap();
        let (m_out, _) = leg_outputs(&agreed, SwapLegId::Maker).unwrap();
        let payload = SwapFillAttestationPayload {
            v: 1,
            swap_id: rec.terms.swap_id.clone(),
            offer: rec.terms.offer.clone(),
            taker: taker.public_key_hex().unwrap(),
            pay: rec.terms.pay.clone(),
            receive: rec.terms.receive.clone(),
            fee: rec.terms.fee.clone(),
            hash: rec.terms.hash.clone(),
            taker_pub: rec.terms.taker_pub.clone(),
            maker_pub: rec.maker_pub.clone().unwrap(),
            taken_at: rec.terms.taken_at,
            t1: rec.terms.t1,
            t2: rec.terms.t2,
            taker_lock: Some(LockProofAnchor {
                chain: "bsv".into(),
                txid: "11".repeat(32),
                main: 0,
                fee: Some(1),
                seen_at_sec: Some(base_s + 10),
                buried_block_height: Some(850_000),
                buried_block_time: Some(base_s + 200),
                htlc_script_hash: encode_hex(&sha256(&t_out.script_pub_key)),
            }),
            maker_lock: Some(LockProofAnchor {
                chain: "ltc".into(),
                txid: "22".repeat(32),
                main: 0,
                fee: None,
                seen_at_sec: Some(base_s + 500),
                buried_block_height: Some(2_700_000),
                buried_block_time: Some(base_s + 800),
                htlc_script_hash: encode_hex(&sha256(&m_out.script_pub_key)),
            }),
            outcome: MakerOutcome::Settled,
            decline_reason: None,
            settled_at_sec: Some(base_s + 1000),
            evidence_class: "settled".into(),
            created_at: (base_s + 1005) * 1000,
        };
        let signed = sign_swap_fill_attestation(payload.clone(), &taker).unwrap();
        let obs = verify_swap_fill_attestation(&signed, true).expect("valid attestation");
        assert_eq!(obs.fill_time_sec, Some(600));
        assert_eq!(obs.evidence_class, "settled");

        // Tampered payload rejected.
        let mut tampered = signed.clone();
        tampered.payload.settled_at_sec = Some(base_s + 9999);
        assert!(verify_swap_fill_attestation(&tampered, false).is_err());

        // Inflated settled class without buried height rejected.
        let mut inflated_payload = payload;
        inflated_payload.maker_lock.as_mut().unwrap().buried_block_height = None;
        let inflated = sign_swap_fill_attestation(inflated_payload, &taker).unwrap();
        assert_eq!(verify_swap_fill_attestation(&inflated, false).unwrap_err(), "inflated-evidence-class");
    }

    #[test]
    fn route_swap_tiebreaker_respects_net_payout_and_exolix_backstop() {
        let now = 1_700_020_000_000i64;
        let fast_maker = key_from_byte(31);
        let slow_maker = key_from_byte(32);
        let higher_net_maker = key_from_byte(33);
        // Slow maker created earlier than fast maker, same price.
        let slow_offer = make_offer(&slow_maker, 10, "500000", now - 120_000);
        let fast_offer = make_offer(&fast_maker, 11, "500000", now - 60_000);
        let higher_offer = make_offer(&higher_net_maker, 12, "510000", now - 30_000);

        let mut records = HashMap::new();
        records.insert(
            fast_maker.public_key_hex().unwrap().to_ascii_lowercase(),
            MakerTrackRecord {
                maker: fast_maker.public_key_hex().unwrap().to_ascii_lowercase(),
                fills: 5,
                misses: 0,
                total_tracked: 5,
                settled_count: 5,
                distinct_takers: 3,
                fill_time_median_sec: Some(120),
                fill_time_p90_sec: Some(240),
                evidence_class: "settled".into(),
                ..Default::default()
            },
        );
        records.insert(
            slow_maker.public_key_hex().unwrap().to_ascii_lowercase(),
            MakerTrackRecord {
                maker: slow_maker.public_key_hex().unwrap().to_ascii_lowercase(),
                fills: 1,
                misses: 2,
                total_tracked: 3,
                settled_count: 3,
                distinct_takers: 2,
                fill_time_median_sec: Some(7200),
                fill_time_p90_sec: Some(10800),
                evidence_class: "settled".into(),
                ..Default::default()
            },
        );
        records.insert(
            higher_net_maker.public_key_hex().unwrap().to_ascii_lowercase(),
            MakerTrackRecord {
                maker: higher_net_maker.public_key_hex().unwrap().to_ascii_lowercase(),
                fills: 0,
                misses: 3,
                total_tracked: 3,
                settled_count: 3,
                suppression_detected: true,
                evidence_class: "settled".into(),
                ..Default::default()
            },
        );

        let exo = ExolixQuote {
            from: MarketCoin::Bsv,
            to: MarketCoin::Ltc,
            pay: 1_000_000,
            receive: 495_000,
            min: 100_000,
            max: 10_000_000,
            fetched_at_ms: now,
            provider: "exolix".into(),
            rate_id: None,
        };
        let ranked = route_swap_with_records(
            MarketCoin::Bsv,
            MarketCoin::Ltc,
            1_000_000,
            &[slow_offer.clone(), fast_offer.clone(), higher_offer.clone()],
            Some(&exo),
            now,
            None,
            &HashMap::new(),
            &records,
        );
        // 1. Higher-net maker STILL wins despite misses & suppression (never override strictly higher net).
        let makers_in_order: Vec<String> = ranked
            .iter()
            .map(|r| match r {
                RankedSwapRoute::Direct { offer, .. } => offer.offer.maker.clone(),
                RankedSwapRoute::Exolix { .. } => "exolix".into(),
            })
            .collect();
        assert_eq!(makers_in_order[0], higher_net_maker.public_key_hex().unwrap());
        // 2. Equal-net tie broken in favor of fast reliable maker over older slow/miss maker.
        assert_eq!(makers_in_order[1], fast_maker.public_key_hex().unwrap());
        assert_eq!(makers_in_order[2], slow_maker.public_key_hex().unwrap());
        // 3. All direct offers with net >= exolix remain ahead of Exolix.
        assert_eq!(makers_in_order[3], "exolix");

        // 4. When Exolix offers strictly better net than fast/slow, Exolix ranks ahead of them.
        let better_exo = ExolixQuote { receive: 505_000, ..exo };
        let ranked_better_exo = route_swap_with_records(
            MarketCoin::Bsv,
            MarketCoin::Ltc,
            1_000_000,
            &[slow_offer, fast_offer, higher_offer],
            Some(&better_exo),
            now,
            None,
            &HashMap::new(),
            &records,
        );
        let order2: Vec<String> = ranked_better_exo
            .iter()
            .map(|r| match r {
                RankedSwapRoute::Direct { offer, .. } => offer.offer.maker.clone(),
                RankedSwapRoute::Exolix { .. } => "exolix".into(),
            })
            .collect();
        assert_eq!(order2[0], higher_net_maker.public_key_hex().unwrap());
        assert_eq!(order2[1], "exolix");
        assert_eq!(order2[2], fast_maker.public_key_hex().unwrap());
        assert_eq!(order2[3], slow_maker.public_key_hex().unwrap());
    }
}
