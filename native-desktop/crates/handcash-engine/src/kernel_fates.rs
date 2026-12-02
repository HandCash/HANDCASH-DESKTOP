// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust ports of the TypeScript wallet kernel fate classifiers:
//! - `src/wallet/kernel/spvVerdict.ts`
//! - `src/wallet/kernel/txFinality.ts`
//! - `src/wallet/kernel/abandonedSpendFate.ts`
//! - `src/wallet/kernel/arcadePinFate.ts`
//! - `src/wallet/kernel/writtenOffCoinFate.ts`
//! - `src/wallet/kernel/landingFate.ts`
//! - `src/wallet/kernel/inboundHintFate.ts`

// ─── spvVerdict.ts ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpvVerdict {
    Verified,
    Invalid { reason: String },
    Incomplete { reason: String },
}

const SPV_INVALID_MARKERS: &[&str] = &[
    "has no inputs",
    "has no outputs",
    "coinbase input",
    "more than once",
    "source output that does not exist",
    "script evaluation error",
    "script verification failed",
    "does not reference its supplied source",
    "insufficient fee",
];

pub fn classify_spv_throw(message: &str) -> SpvVerdict {
    let truncated: String = message.chars().take(240).collect();
    let lower = truncated.to_ascii_lowercase();
    if SPV_INVALID_MARKERS.iter().any(|m| lower.contains(m)) {
        SpvVerdict::Invalid { reason: truncated }
    } else {
        SpvVerdict::Incomplete { reason: truncated }
    }
}

// ─── txFinality.ts ──────────────────────────────────────────────────────────

pub const SEQUENCE_FINAL: u32 = 0xffff_ffff;
pub const LOCKTIME_THRESHOLD: u64 = 500_000_000;
pub const MEDIAN_TIME_LAG_S: u64 = 3_600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalityTx {
    pub txid: String,
    pub lock_time: u64,
    pub sequences: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainTip {
    pub height: u64,
    pub now_sec: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonFinalBy {
    Height,
    Time,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finality {
    Final,
    NonFinal {
        txid: String,
        lock_time: u64,
        by: NonFinalBy,
    },
}

pub fn final_at_any_tip(tx: &FinalityTx) -> bool {
    tx.lock_time == 0 || tx.sequences.iter().all(|&s| s == SEQUENCE_FINAL)
}

pub fn lock_time_reached(lock_time: u64, tip: ChainTip) -> bool {
    if lock_time < LOCKTIME_THRESHOLD {
        lock_time < tip.height.saturating_add(1)
    } else {
        lock_time < tip.now_sec.saturating_sub(MEDIAN_TIME_LAG_S)
    }
}

pub fn judge_finality(txs: &[FinalityTx], tip: Option<ChainTip>) -> Option<Finality> {
    for tx in txs {
        if final_at_any_tip(tx) {
            continue;
        }
        let tip = tip?;
        if lock_time_reached(tx.lock_time, tip) {
            continue;
        }
        return Some(Finality::NonFinal {
            txid: tx.txid.clone(),
            lock_time: tx.lock_time,
            by: if tx.lock_time < LOCKTIME_THRESHOLD {
                NonFinalBy::Height
            } else {
                NonFinalBy::Time
            },
        });
    }
    Some(Finality::Final)
}

// ─── abandonedSpendFate.ts ──────────────────────────────────────────────────

pub const ABANDON_GRACE_MS: u64 = 6 * 60 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSpentStatus {
    Unspent,
    Spent,
    Unknown,
    Phantom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbandonedSpendFacts {
    pub has_arcade_contact: bool,
    pub on_chain: Option<bool>,
    pub inputs: Vec<InputSpentStatus>,
    pub created_at: u64,
    pub now: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbandonedSpendFate {
    Keep { reason: &'static str },
    Abandoned { reason: &'static str },
}

pub fn decide_abandoned_spend(facts: &AbandonedSpendFacts) -> AbandonedSpendFate {
    if facts.on_chain == Some(true) {
        return AbandonedSpendFate::Keep { reason: "on chain" };
    }
    if facts.on_chain != Some(false) {
        return AbandonedSpendFate::Keep {
            reason: "chain absence unconfirmed",
        };
    }
    if facts.has_arcade_contact {
        return AbandonedSpendFate::Keep {
            reason: "Arcade-pinned",
        };
    }
    if facts.inputs.is_empty() {
        return AbandonedSpendFate::Keep {
            reason: "inputs unknown",
        };
    }
    if facts.inputs.contains(&InputSpentStatus::Unknown) {
        return AbandonedSpendFate::Keep {
            reason: "input status unconfirmed",
        };
    }
    if facts.inputs.contains(&InputSpentStatus::Spent) {
        return AbandonedSpendFate::Keep {
            reason: "input already spent elsewhere",
        };
    }
    if facts.created_at == 0 {
        return AbandonedSpendFate::Keep {
            reason: "age unknown",
        };
    }
    if facts.now.saturating_sub(facts.created_at) < ABANDON_GRACE_MS {
        return AbandonedSpendFate::Keep {
            reason: "within grace window",
        };
    }
    if facts
        .inputs
        .iter()
        .all(|&s| s == InputSpentStatus::Phantom)
    {
        return AbandonedSpendFate::Abandoned {
            reason: "never broadcast — every input is change from a spend that never landed",
        };
    }
    AbandonedSpendFate::Abandoned {
        reason: "never broadcast — no Arcade pin, absent on chain, no input has moved",
    }
}

// ─── arcadePinFate.ts ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArcadeVerdict {
    Accepted,
    Rejected,
    Pending,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArcadePinFate {
    Binds { reason: &'static str },
    Void { reason: &'static str },
}

pub fn decide_arcade_pin_fate(has_pin: bool, verdict: ArcadeVerdict) -> ArcadePinFate {
    if !has_pin {
        return ArcadePinFate::Void {
            reason: "no Arcade contact",
        };
    }
    match verdict {
        ArcadeVerdict::Rejected => ArcadePinFate::Void {
            reason: "Arcade rejected this transaction — it can never be mined",
        },
        ArcadeVerdict::Accepted => ArcadePinFate::Binds {
            reason: "Arcade accepted this transaction",
        },
        ArcadeVerdict::Pending => ArcadePinFate::Binds {
            reason: "Arcade is still working this transaction",
        },
        ArcadeVerdict::Unknown => ArcadePinFate::Binds {
            reason: "Arcade verdict unavailable",
        },
    }
}

// ─── writtenOffCoinFate.ts ──────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxLiveness {
    Settled,
    Pending,
    Dead,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrittenOffCoinFacts {
    pub satoshis: u64,
    pub creator: TxLiveness,
    pub spent_locally: bool,
    pub overlay_held: bool,
    pub has_script: bool,
}

pub fn is_written_off_candidate(facts: &WrittenOffCoinFacts) -> bool {
    if facts.satoshis == 0 || facts.spent_locally || facts.overlay_held {
        return false;
    }
    matches!(facts.creator, TxLiveness::Settled | TxLiveness::Pending)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainSpendAnswer {
    Unspent,
    Spent {
        spender: String,
        spender_is_local: bool,
    },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrittenOffKeepReason {
    NotCandidate,
    ChainSilent,
    SpenderLocal,
    LiveChange,
    NoScript,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrittenOffCoinFate {
    Restore,
    Hide { spender: String },
    Keep { reason: WrittenOffKeepReason },
}

pub fn decide_written_off_coin_fate(
    facts: &WrittenOffCoinFacts,
    chain: &ChainSpendAnswer,
) -> WrittenOffCoinFate {
    if !is_written_off_candidate(facts) {
        return WrittenOffCoinFate::Keep {
            reason: WrittenOffKeepReason::NotCandidate,
        };
    }
    match chain {
        ChainSpendAnswer::Unknown => WrittenOffCoinFate::Keep {
            reason: WrittenOffKeepReason::ChainSilent,
        },
        ChainSpendAnswer::Spent {
            spender,
            spender_is_local,
        } => {
            if *spender_is_local {
                WrittenOffCoinFate::Keep {
                    reason: WrittenOffKeepReason::SpenderLocal,
                }
            } else {
                WrittenOffCoinFate::Hide {
                    spender: spender.clone(),
                }
            }
        }
        ChainSpendAnswer::Unspent => {
            if facts.creator != TxLiveness::Settled {
                return WrittenOffCoinFate::Keep {
                    reason: WrittenOffKeepReason::LiveChange,
                };
            }
            if !facts.has_script {
                return WrittenOffCoinFate::Keep {
                    reason: WrittenOffKeepReason::NoScript,
                };
            }
            WrittenOffCoinFate::Restore
        }
    }
}

// ─── landingFate.ts ─────────────────────────────────────────────────────────

pub const QUEUED_EVIDENCE_AFTER_MS: u64 = 15_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpentConflict {
    pub outpoint: String,
    pub spender: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingArcade {
    Landed {
        status: String,
    },
    Queued {
        status: String,
    },
    Stalled {
        status: String,
        reason: String,
    },
    Rejected {
        reason: String,
        conflict: Option<SpentConflict>,
    },
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LandingEvidence {
    pub on_chain: Option<bool>,
    pub spent_elsewhere: Vec<SpentConflict>,
    pub rejected_parents: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandingDeadCause {
    ArcadeRejected,
    InputSpentElsewhere,
    ParentRejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingFate {
    Landed {
        reason: String,
    },
    Dead {
        cause: LandingDeadCause,
        reason: String,
    },
    GatherEvidence {
        reason: String,
    },
    Waiting {
        reason: String,
    },
}

pub fn with_arcade_conflict(
    evidence: &LandingEvidence,
    arcade: &LandingArcade,
) -> LandingEvidence {
    let LandingArcade::Rejected {
        conflict: Some(conflict),
        ..
    } = arcade
    else {
        return evidence.clone();
    };
    if evidence
        .spent_elsewhere
        .iter()
        .any(|s| s.outpoint == conflict.outpoint)
    {
        return evidence.clone();
    }
    let mut next = evidence.clone();
    next.spent_elsewhere.push(conflict.clone());
    next
}

pub fn decide_landing(
    arcade: &LandingArcade,
    elapsed_ms: u64,
    evidence: Option<&LandingEvidence>,
) -> LandingFate {
    if let LandingArcade::Landed { status } = arcade {
        return LandingFate::Landed {
            reason: format!("Arcade {status}"),
        };
    }
    if evidence.and_then(|e| e.on_chain) == Some(true) {
        return LandingFate::Landed {
            reason: "on chain".into(),
        };
    }
    let Some(raw_evidence) = evidence else {
        return match arcade {
            LandingArcade::Rejected { .. } => LandingFate::GatherEvidence {
                reason: "Arcade rejected — name the dead inputs".into(),
            },
            LandingArcade::Stalled { status, reason } => LandingFate::GatherEvidence {
                reason: format!("Arcade {status}: {reason}"),
            },
            LandingArcade::Queued { status } => {
                if elapsed_ms >= QUEUED_EVIDENCE_AFTER_MS {
                    LandingFate::GatherEvidence {
                        reason: "no network verdict yet".into(),
                    }
                } else {
                    LandingFate::Waiting {
                        reason: format!("Arcade {status}"),
                    }
                }
            }
            LandingArcade::Unknown => {
                if elapsed_ms >= QUEUED_EVIDENCE_AFTER_MS {
                    LandingFate::GatherEvidence {
                        reason: "no network verdict yet".into(),
                    }
                } else {
                    LandingFate::Waiting {
                        reason: "Arcade silent".into(),
                    }
                }
            }
            LandingArcade::Landed { .. } => unreachable!(),
        };
    };

    let merged = with_arcade_conflict(raw_evidence, arcade);
    if let Some(first) = merged.spent_elsewhere.first() {
        let prefix: String = first.spender.chars().take(12).collect();
        return LandingFate::Dead {
            cause: LandingDeadCause::InputSpentElsewhere,
            reason: format!(
                "{} input(s) already spent by {prefix}",
                merged.spent_elsewhere.len()
            ),
        };
    }
    if let LandingArcade::Rejected { reason, .. } = arcade {
        return LandingFate::Dead {
            cause: LandingDeadCause::ArcadeRejected,
            reason: reason.clone(),
        };
    }
    if let Some(parent) = merged.rejected_parents.first() {
        let prefix: String = parent.chars().take(12).collect();
        return LandingFate::Dead {
            cause: LandingDeadCause::ParentRejected,
            reason: format!("spends change of dead tx {prefix}"),
        };
    }
    LandingFate::Waiting {
        reason: match arcade {
            LandingArcade::Stalled { .. } => "Arcade retrying; no input proven spent".into(),
            _ => "not on chain yet; no input proven spent".into(),
        },
    }
}

// ─── inboundHintFate.ts ─────────────────────────────────────────────────────

pub const UNRESOLVABLE_GRACE_MS: u64 = 2 * 60 * 60_000;
pub const BODYLESS_HINT_RETRY_MS: u64 = 15 * 60_000;
pub const DOUBLE_SPENT_HINT_STATUS: &str =
    "Unavailable — double-spent: the sender's coins were spent elsewhere";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyLookup {
    Hit,
    Miss,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingAncestorFacts {
    pub txid: String,
    pub body_lookup: BodyLookup,
    pub on_chain: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundHintFacts {
    pub is_arcade_ghost: bool,
    pub has_deliverable_beef: bool,
    pub body_lookup: BodyLookup,
    pub raw_body_can_recover: bool,
    pub on_chain: Option<bool>,
    pub missing_ancestor: Option<MissingAncestorFacts>,
    pub conflict: Option<SpentConflict>,
    pub first_seen_at: u64,
    pub now: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundHintFate {
    Retry,
    ArcadeGhost,
    Unresolvable { reason: String },
}

fn hint_age_ms(first_seen_at: u64, now: u64) -> u64 {
    if first_seen_at == 0 {
        0
    } else {
        now.saturating_sub(first_seen_at)
    }
}

pub fn may_be_unresolvable(facts: &InboundHintFacts) -> bool {
    if facts.is_arcade_ghost {
        return false;
    }
    if facts.conflict.is_some() {
        return true;
    }
    if facts.missing_ancestor.is_some() {
        return hint_age_ms(facts.first_seen_at, facts.now) >= UNRESOLVABLE_GRACE_MS;
    }
    if facts.has_deliverable_beef {
        return false;
    }
    if facts.body_lookup == BodyLookup::Unknown {
        return false;
    }
    if facts.body_lookup == BodyLookup::Hit && facts.raw_body_can_recover {
        return false;
    }
    hint_age_ms(facts.first_seen_at, facts.now) >= UNRESOLVABLE_GRACE_MS
}

pub fn decide_inbound_hint_fate(facts: &InboundHintFacts) -> InboundHintFate {
    if facts.is_arcade_ghost {
        return InboundHintFate::ArcadeGhost;
    }
    if let Some(ref conflict) = facts.conflict {
        let prefix: String = conflict.spender.chars().take(12).collect();
        return InboundHintFate::Unresolvable {
            reason: format!("double-spent — {} was spent by {prefix}…", conflict.outpoint),
        };
    }
    if hint_age_ms(facts.first_seen_at, facts.now) < UNRESOLVABLE_GRACE_MS {
        return InboundHintFate::Retry;
    }
    if let Some(ref parent) = facts.missing_ancestor {
        if parent.body_lookup == BodyLookup::Miss && parent.on_chain == Some(false) {
            let prefix: String = parent.txid.chars().take(12).collect();
            return InboundHintFate::Unresolvable {
                reason: format!("spends {prefix}… which no provider has and the chain never saw"),
            };
        }
        return InboundHintFate::Retry;
    }
    if facts.has_deliverable_beef {
        return InboundHintFate::Retry;
    }
    if facts.body_lookup == BodyLookup::Hit && !facts.raw_body_can_recover {
        return InboundHintFate::Unresolvable {
            reason: "sender did not deliver usable AtomicBEEF for this transfer".into(),
        };
    }
    if facts.body_lookup != BodyLookup::Miss {
        return InboundHintFate::Retry;
    }
    if facts.on_chain != Some(false) {
        return InboundHintFate::Retry;
    }
    InboundHintFate::Unresolvable {
        reason: "sender never broadcast — no body at any provider and absent on chain".into(),
    }
}

pub fn should_defer_bodyless_hint_retry(
    last_fail_at: Option<u64>,
    first_seen_at: u64,
    now: u64,
    grace_ms: Option<u64>,
    retry_ms: Option<u64>,
) -> bool {
    let Some(last_fail_at) = last_fail_at else {
        return false;
    };
    let grace = grace_ms.unwrap_or(UNRESOLVABLE_GRACE_MS);
    if hint_age_ms(first_seen_at, now) >= grace {
        return false;
    }
    now.saturating_sub(last_fail_at) < retry_ms.unwrap_or(BODYLESS_HINT_RETRY_MS)
}

pub fn is_terminal_inbound_hint_status(status: Option<&str>) -> bool {
    let Some(raw) = status else {
        return false;
    };
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return false;
    }
    s == "received" || s.starts_with("unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported 1:1 from `src/wallet/kernel/spvVerdict.test.ts`
    #[test]
    fn spv_verdict_classifies_tx_defects_vs_incomplete() {
        for msg in [
            "Script evaluation error: The top stack element must be truthy after script evaluation.",
            "Verification failed because transaction ab spends outpoint cd:0 more than once.",
            "Verification failed because input 0 of transaction ab references a source output that does not exist.",
        ] {
            assert!(matches!(classify_spv_throw(msg), SpvVerdict::Invalid { .. }));
        }
        for msg in [
            "no chain tracker could confirm the merkle root at height 900000",
            "Invalid merkle path for transaction ab",
            "Verification failed because the input at index 0 of transaction ab is missing an associated source transaction.",
            "fetch failed",
        ] {
            assert!(matches!(classify_spv_throw(msg), SpvVerdict::Incomplete { .. }));
        }
    }

    // Ported 1:1 from `src/wallet/kernel/txFinality.test.ts`
    #[test]
    fn tx_finality_enforces_height_and_mtp_locks() {
        let mk = |lock_time: u64, sequences: Vec<u32>| FinalityTx {
            txid: "aa".repeat(32),
            lock_time,
            sequences,
        };
        let tip = ChainTip {
            height: 900_000,
            now_sec: 1_800_000_000,
        };

        assert_eq!(
            judge_finality(&[mk(0, vec![0]), mk(950_000, vec![SEQUENCE_FINAL])], None),
            Some(Finality::Final)
        );
        assert_eq!(judge_finality(&[mk(899_000, vec![0])], None), None);
        assert_eq!(judge_finality(&[mk(900_000, vec![0])], Some(tip)), Some(Finality::Final));
        assert!(matches!(
            judge_finality(&[mk(900_001, vec![0])], Some(tip)),
            Some(Finality::NonFinal { by: NonFinalBy::Height, lock_time: 900_001, .. })
        ));

        let just_past = tip.now_sec - 60;
        assert!(just_past >= LOCKTIME_THRESHOLD);
        assert!(matches!(
            judge_finality(&[mk(just_past, vec![1])], Some(tip)),
            Some(Finality::NonFinal { by: NonFinalBy::Time, .. })
        ));
        assert_eq!(
            judge_finality(&[mk(tip.now_sec - MEDIAN_TIME_LAG_S - 1, vec![1])], Some(tip)),
            Some(Finality::Final)
        );

        let parent = FinalityTx {
            txid: "bb".repeat(32),
            lock_time: 950_000,
            sequences: vec![5],
        };
        assert!(matches!(
            judge_finality(&[mk(0, vec![0]), parent.clone()], Some(tip)),
            Some(Finality::NonFinal { ref txid, .. }) if *txid == parent.txid
        ));
    }

    // Ported 1:1 from `src/wallet/kernel/abandonedSpendFate.test.ts`
    #[test]
    fn abandoned_spend_fate_reclaims_unbroadcast_and_phantom_chains() {
        const NOW: u64 = 1_800_000_000_000;
        let base = || AbandonedSpendFacts {
            has_arcade_contact: false,
            on_chain: Some(false),
            inputs: vec![InputSpentStatus::Unspent, InputSpentStatus::Unspent],
            created_at: NOW - ABANDON_GRACE_MS - 1,
            now: NOW,
        };

        match decide_abandoned_spend(&base()) {
            AbandonedSpendFate::Abandoned { reason } => assert!(reason.contains("never broadcast")),
            other => panic!("expected Abandoned, got {other:?}"),
        }
        assert_eq!(
            decide_abandoned_spend(&AbandonedSpendFacts { has_arcade_contact: true, ..base() }),
            AbandonedSpendFate::Keep { reason: "Arcade-pinned" }
        );
        assert!(matches!(
            decide_abandoned_spend(&AbandonedSpendFacts { on_chain: Some(true), ..base() }),
            AbandonedSpendFate::Keep { .. }
        ));
        assert_eq!(
            decide_abandoned_spend(&AbandonedSpendFacts { on_chain: None, ..base() }),
            AbandonedSpendFate::Keep { reason: "chain absence unconfirmed" }
        );
        assert_eq!(
            decide_abandoned_spend(&AbandonedSpendFacts {
                inputs: vec![InputSpentStatus::Unspent, InputSpentStatus::Unknown],
                ..base()
            }),
            AbandonedSpendFate::Keep { reason: "input status unconfirmed" }
        );
        assert_eq!(
            decide_abandoned_spend(&AbandonedSpendFacts {
                inputs: vec![InputSpentStatus::Unspent, InputSpentStatus::Spent],
                ..base()
            }),
            AbandonedSpendFate::Keep { reason: "input already spent elsewhere" }
        );
        assert_eq!(
            decide_abandoned_spend(&AbandonedSpendFacts {
                created_at: NOW - ABANDON_GRACE_MS + 60_000,
                ..base()
            }),
            AbandonedSpendFate::Keep { reason: "within grace window" }
        );
        assert_eq!(
            decide_abandoned_spend(&AbandonedSpendFacts { created_at: 0, ..base() }),
            AbandonedSpendFate::Keep { reason: "age unknown" }
        );
        assert_eq!(
            decide_abandoned_spend(&AbandonedSpendFacts { inputs: vec![], ..base() }),
            AbandonedSpendFate::Keep { reason: "inputs unknown" }
        );

        // Phantom chains
        assert!(matches!(
            decide_abandoned_spend(&AbandonedSpendFacts {
                inputs: vec![
                    InputSpentStatus::Phantom,
                    InputSpentStatus::Unspent,
                    InputSpentStatus::Unspent,
                ],
                ..base()
            }),
            AbandonedSpendFate::Abandoned { .. }
        ));
        assert_eq!(
            decide_abandoned_spend(&AbandonedSpendFacts {
                inputs: vec![InputSpentStatus::Phantom],
                ..base()
            }),
            AbandonedSpendFate::Abandoned {
                reason: "never broadcast — every input is change from a spend that never landed",
            }
        );
        assert!(matches!(
            decide_abandoned_spend(&AbandonedSpendFacts {
                inputs: vec![InputSpentStatus::Phantom, InputSpentStatus::Spent],
                ..base()
            }),
            AbandonedSpendFate::Keep { .. }
        ));
        assert!(matches!(
            decide_abandoned_spend(&AbandonedSpendFacts {
                inputs: vec![InputSpentStatus::Phantom, InputSpentStatus::Unknown],
                ..base()
            }),
            AbandonedSpendFate::Keep { .. }
        ));
    }

    // Ported 1:1 from `src/wallet/kernel/arcadePinFate.test.ts`
    #[test]
    fn arcade_pin_fate_matches_ts() {
        match decide_arcade_pin_fate(true, ArcadeVerdict::Rejected) {
            ArcadePinFate::Void { reason } => assert!(reason.contains("never be mined")),
            other => panic!("expected Void, got {other:?}"),
        }
        assert!(matches!(
            decide_arcade_pin_fate(true, ArcadeVerdict::Accepted),
            ArcadePinFate::Binds { .. }
        ));
        assert!(matches!(
            decide_arcade_pin_fate(true, ArcadeVerdict::Pending),
            ArcadePinFate::Binds { .. }
        ));
        assert!(matches!(
            decide_arcade_pin_fate(true, ArcadeVerdict::Unknown),
            ArcadePinFate::Binds { .. }
        ));
        assert!(matches!(
            decide_arcade_pin_fate(false, ArcadeVerdict::Unknown),
            ArcadePinFate::Void { .. }
        ));
    }

    // Ported 1:1 from `src/wallet/kernel/writtenOffCoinFate.test.ts`
    #[test]
    fn written_off_coin_fate_matches_ts() {
        let settled = WrittenOffCoinFacts {
            satoshis: 95_018,
            creator: TxLiveness::Settled,
            spent_locally: false,
            overlay_held: false,
            has_script: true,
        };
        let spender = "d65f31d0".repeat(8);

        assert!(is_written_off_candidate(&settled));
        assert!(is_written_off_candidate(&WrittenOffCoinFacts {
            creator: TxLiveness::Pending,
            ..settled
        }));
        assert!(!is_written_off_candidate(&WrittenOffCoinFacts {
            spent_locally: true,
            ..settled
        }));
        assert!(!is_written_off_candidate(&WrittenOffCoinFacts {
            overlay_held: true,
            ..settled
        }));
        assert!(!is_written_off_candidate(&WrittenOffCoinFacts {
            creator: TxLiveness::Dead,
            ..settled
        }));
        assert!(!is_written_off_candidate(&WrittenOffCoinFacts {
            creator: TxLiveness::None,
            ..settled
        }));
        assert!(!is_written_off_candidate(&WrittenOffCoinFacts {
            satoshis: 0,
            ..settled
        }));

        assert_eq!(
            decide_written_off_coin_fate(&settled, &ChainSpendAnswer::Unspent),
            WrittenOffCoinFate::Restore
        );
        assert_eq!(
            decide_written_off_coin_fate(
                &WrittenOffCoinFacts {
                    creator: TxLiveness::Pending,
                    satoshis: 133_712,
                    ..settled
                },
                &ChainSpendAnswer::Spent {
                    spender: spender.clone(),
                    spender_is_local: false,
                },
            ),
            WrittenOffCoinFate::Hide {
                spender: spender.clone(),
            }
        );
        assert_eq!(
            decide_written_off_coin_fate(
                &settled,
                &ChainSpendAnswer::Spent {
                    spender,
                    spender_is_local: true,
                },
            ),
            WrittenOffCoinFate::Keep {
                reason: WrittenOffKeepReason::SpenderLocal,
            }
        );
        assert_eq!(
            decide_written_off_coin_fate(&settled, &ChainSpendAnswer::Unknown),
            WrittenOffCoinFate::Keep {
                reason: WrittenOffKeepReason::ChainSilent,
            }
        );
        assert_eq!(
            decide_written_off_coin_fate(
                &WrittenOffCoinFacts {
                    creator: TxLiveness::Pending,
                    ..settled
                },
                &ChainSpendAnswer::Unspent,
            ),
            WrittenOffCoinFate::Keep {
                reason: WrittenOffKeepReason::LiveChange,
            }
        );
        assert_eq!(
            decide_written_off_coin_fate(
                &WrittenOffCoinFacts {
                    has_script: false,
                    ..settled
                },
                &ChainSpendAnswer::Unspent,
            ),
            WrittenOffCoinFate::Keep {
                reason: WrittenOffKeepReason::NoScript,
            }
        );
    }

    // Ported 1:1 from `src/wallet/kernel/landingFate.test.ts`
    #[test]
    fn landing_fate_matches_ts() {
        let spender = "59a99dc737b29920c847f583ec1022023dad7583790dbdabe253c5c0868f85d5".to_string();
        let parent = "95936498eda958249c465029dc10d75f02fbfdeefb0ac48f282cfb9aba160198".to_string();
        let stalled = LandingArcade::Stalled {
            status: "PENDING_RETRY".into(),
            reason: "failed to validate transaction".into(),
        };
        let none = LandingEvidence {
            on_chain: Some(false),
            spent_elsewhere: vec![],
            rejected_parents: vec![],
        };

        assert!(matches!(
            decide_landing(
                &LandingArcade::Landed { status: "SEEN_ON_NETWORK".into() },
                5_000,
                None,
            ),
            LandingFate::Landed { .. }
        ));
        assert!(matches!(
            decide_landing(
                &LandingArcade::Queued { status: "RECEIVED".into() },
                5_000,
                None,
            ),
            LandingFate::Waiting { .. }
        ));
        assert!(matches!(
            decide_landing(&stalled, 5_000, None),
            LandingFate::GatherEvidence { .. }
        ));
        assert!(matches!(
            decide_landing(
                &LandingArcade::Queued { status: "STORED".into() },
                QUEUED_EVIDENCE_AFTER_MS,
                None,
            ),
            LandingFate::GatherEvidence { .. }
        ));
        assert!(matches!(
            decide_landing(
                &stalled,
                30_000,
                Some(&LandingEvidence {
                    spent_elsewhere: vec![SpentConflict {
                        outpoint: "d4c1.7".into(),
                        spender: spender.clone(),
                    }],
                    ..none.clone()
                }),
            ),
            LandingFate::Dead { cause: LandingDeadCause::InputSpentElsewhere, .. }
        ));
        assert!(matches!(
            decide_landing(
                &stalled,
                30_000,
                Some(&LandingEvidence {
                    rejected_parents: vec![parent],
                    ..none.clone()
                }),
            ),
            LandingFate::Dead { cause: LandingDeadCause::ParentRejected, .. }
        ));
        assert!(matches!(
            decide_landing(&stalled, 30 * 60_000, Some(&none)),
            LandingFate::Waiting { .. }
        ));
        assert!(matches!(
            decide_landing(
                &LandingArcade::Rejected {
                    reason: "DOUBLE_SPEND_ATTEMPTED".into(),
                    conflict: None,
                },
                30_000,
                Some(&LandingEvidence {
                    on_chain: Some(true),
                    spent_elsewhere: vec![SpentConflict {
                        outpoint: "x.0".into(),
                        spender: spender.clone(),
                    }],
                    rejected_parents: vec![],
                }),
            ),
            LandingFate::Landed { .. }
        ));

        let conflict = SpentConflict {
            outpoint: "d4c1.7".into(),
            spender,
        };
        let rej = LandingArcade::Rejected {
            reason: "DOUBLE_SPEND_ATTEMPTED".into(),
            conflict: Some(conflict.clone()),
        };
        assert_eq!(
            with_arcade_conflict(
                &LandingEvidence {
                    spent_elsewhere: vec![conflict],
                    ..none.clone()
                },
                &rej,
            )
            .spent_elsewhere
            .len(),
            1
        );
        assert!(matches!(
            decide_landing(&rej, 30_000, Some(&none)),
            LandingFate::Dead { cause: LandingDeadCause::InputSpentElsewhere, .. }
        ));
    }

    // Ported 1:1 from `src/wallet/kernel/inboundHintFate.test.ts`
    #[test]
    fn inbound_hint_fate_matches_ts() {
        const NOW: u64 = 1_800_000_000_000;
        let unbroadcast = || InboundHintFacts {
            is_arcade_ghost: false,
            has_deliverable_beef: false,
            body_lookup: BodyLookup::Miss,
            raw_body_can_recover: true,
            on_chain: Some(false),
            missing_ancestor: None,
            conflict: None,
            first_seen_at: NOW - UNRESOLVABLE_GRACE_MS - 1,
            now: NOW,
        };

        match decide_inbound_hint_fate(&unbroadcast()) {
            InboundHintFate::Unresolvable { reason } => assert!(reason.contains("never broadcast")),
            other => panic!("expected Unresolvable, got {other:?}"),
        }
        assert_eq!(
            decide_inbound_hint_fate(&InboundHintFacts { is_arcade_ghost: true, ..unbroadcast() }),
            InboundHintFate::ArcadeGhost
        );
        assert_eq!(
            decide_inbound_hint_fate(&InboundHintFacts { has_deliverable_beef: true, ..unbroadcast() }),
            InboundHintFate::Retry
        );
        assert_eq!(
            decide_inbound_hint_fate(&InboundHintFacts { body_lookup: BodyLookup::Unknown, ..unbroadcast() }),
            InboundHintFate::Retry
        );
        assert_eq!(
            decide_inbound_hint_fate(&InboundHintFacts { body_lookup: BodyLookup::Hit, ..unbroadcast() }),
            InboundHintFate::Retry
        );
        match decide_inbound_hint_fate(&InboundHintFacts {
            body_lookup: BodyLookup::Hit,
            raw_body_can_recover: false,
            on_chain: Some(true),
            ..unbroadcast()
        }) {
            InboundHintFate::Unresolvable { reason } => assert!(reason.contains("AtomicBEEF")),
            other => panic!("expected Unresolvable, got {other:?}"),
        }
        assert_eq!(
            decide_inbound_hint_fate(&InboundHintFacts { on_chain: None, ..unbroadcast() }),
            InboundHintFate::Retry
        );
        assert_eq!(
            decide_inbound_hint_fate(&InboundHintFacts { on_chain: Some(true), ..unbroadcast() }),
            InboundHintFate::Retry
        );
        assert_eq!(
            decide_inbound_hint_fate(&InboundHintFacts {
                first_seen_at: NOW - UNRESOLVABLE_GRACE_MS + 60_000,
                ..unbroadcast()
            }),
            InboundHintFate::Retry
        );
        assert_eq!(
            decide_inbound_hint_fate(&InboundHintFacts { first_seen_at: 0, ..unbroadcast() }),
            InboundHintFate::Retry
        );

        assert!(should_defer_bodyless_hint_retry(Some(NOW - 60_000), NOW - 60_000, NOW, None, None));
        assert!(!should_defer_bodyless_hint_retry(
            Some(NOW - BODYLESS_HINT_RETRY_MS - 1),
            NOW - 60_000,
            NOW,
            None,
            None
        ));
        assert!(!should_defer_bodyless_hint_retry(
            Some(NOW - 60_000),
            NOW - UNRESOLVABLE_GRACE_MS - 1,
            NOW,
            None,
            None
        ));

        assert!(may_be_unresolvable(&unbroadcast()));
        assert!(!may_be_unresolvable(&InboundHintFacts { has_deliverable_beef: true, ..unbroadcast() }));
        assert!(!may_be_unresolvable(&InboundHintFacts { body_lookup: BodyLookup::Unknown, ..unbroadcast() }));
        assert!(may_be_unresolvable(&InboundHintFacts {
            body_lookup: BodyLookup::Hit,
            raw_body_can_recover: false,
            ..unbroadcast()
        }));

        // Dead parent
        let parent_id = "6a".repeat(32);
        let dead_parent = InboundHintFacts {
            has_deliverable_beef: true,
            body_lookup: BodyLookup::Unknown,
            on_chain: None,
            missing_ancestor: Some(MissingAncestorFacts {
                txid: parent_id.clone(),
                body_lookup: BodyLookup::Miss,
                on_chain: Some(false),
            }),
            ..unbroadcast()
        };
        assert!(may_be_unresolvable(&dead_parent));
        match decide_inbound_hint_fate(&dead_parent) {
            InboundHintFate::Unresolvable { reason } => assert!(reason.contains(&parent_id[..12])),
            other => panic!("expected Unresolvable, got {other:?}"),
        }

        // Conflict retires immediately without grace
        let conflict = InboundHintFacts {
            has_deliverable_beef: true,
            body_lookup: BodyLookup::Unknown,
            on_chain: None,
            first_seen_at: NOW - 5_000,
            conflict: Some(SpentConflict {
                outpoint: format!("{}.3", "ef".repeat(32)),
                spender: format!("d65f31d0{}", "0".repeat(56)),
            }),
            ..unbroadcast()
        };
        assert!(may_be_unresolvable(&conflict));
        match decide_inbound_hint_fate(&conflict) {
            InboundHintFate::Unresolvable { reason } => {
                assert!(reason.contains("double-spent"));
                assert!(reason.contains("d65f31d0"));
            }
            other => panic!("expected Unresolvable, got {other:?}"),
        }

        assert!(is_terminal_inbound_hint_status(Some(DOUBLE_SPENT_HINT_STATUS)));
        assert!(is_terminal_inbound_hint_status(Some("Received")));
        assert!(is_terminal_inbound_hint_status(Some("unavailable")));
        assert!(!is_terminal_inbound_hint_status(Some("Receiving (SPV)")));
        assert!(!is_terminal_inbound_hint_status(None));
        assert!(!is_terminal_inbound_hint_status(Some("")));
    }
}
