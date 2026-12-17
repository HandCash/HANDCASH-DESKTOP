// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Lossless port of `src/machines/makerTrackRecordMachine.ts` (BRC-258).

use std::collections::{BTreeMap, BTreeSet};

use crate::{HandCashChart, Snapshot, StateValue, Statechart};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MakerTrackRecordSummary {
    pub maker: String,
    pub fills: u32,
    pub misses: u32,
    pub declines: u32,
    pub refunded: u32,
    pub distinct_takers: u32,
    pub fill_time_median_sec: Option<u64>,
    pub fill_time_p90_sec: Option<u64>,
    pub settle_time_median_sec: Option<u64>,
    pub settle_time_p90_sec: Option<u64>,
    pub suppression_detected: bool,
    pub settled_evidence: bool,
    pub compact_label: String,
    pub warning: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MakerTrackRecordState {
    Idle,
    Loading,
    Ready,
    Degraded,
    Publishing,
}

impl MakerTrackRecordState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Degraded => "degraded",
            Self::Publishing => "publishing",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MakerTrackRecordContext {
    pub makers: Vec<String>,
    pub records: BTreeMap<String, MakerTrackRecordSummary>,
    pub degraded: bool,
    pub last_published_count: u32,
    pub last_received_count: u32,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MakerTrackRecordEvent {
    Load { makers: Vec<String> },
    LoadDone { records: BTreeMap<String, MakerTrackRecordSummary>, degraded: bool },
    LoadError { error: String },
    Refresh,
    PublishPending,
    PublishDone { published: u32, received: u32 },
    PublishError { error: String },
    Reset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MakerTrackRecordEffect {
    LoadRecords { makers: Vec<String> },
    PublishPending,
}

fn normalize_makers(makers: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = makers
        .iter()
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .collect();
    set.into_iter().collect()
}

pub struct MakerTrackRecordMachine;

impl Statechart for MakerTrackRecordMachine {
    type State = MakerTrackRecordState;
    type Context = MakerTrackRecordContext;
    type Event = MakerTrackRecordEvent;
    type Input = ();

    const ID: &'static str = "makerTrackRecord";

    fn initial(_input: ()) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(MakerTrackRecordState::Idle, MakerTrackRecordContext::default())
    }

    fn transition(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> Snapshot<Self::State, Self::Context> {
        Self::step(snapshot, event).0
    }

    fn state_value(state: &Self::State) -> StateValue {
        StateValue::leaf(state.as_str())
    }
}

impl HandCashChart for MakerTrackRecordMachine {
    const MANIFEST_ID: &'static str = "makerTrackRecord";
    const TOP_LEVEL_STATES: &'static [&'static str] =
        &["idle", "loading", "ready", "degraded", "publishing"];

    type Effect = MakerTrackRecordEffect;

    fn can(snapshot: &Snapshot<Self::State, Self::Context>, event: &Self::Event) -> bool {
        match (snapshot.value, event) {
            (MakerTrackRecordState::Idle, MakerTrackRecordEvent::Load { .. })
            | (MakerTrackRecordState::Idle, MakerTrackRecordEvent::PublishPending) => true,
            (MakerTrackRecordState::Loading, MakerTrackRecordEvent::Load { .. })
            | (MakerTrackRecordState::Loading, MakerTrackRecordEvent::LoadDone { .. })
            | (MakerTrackRecordState::Loading, MakerTrackRecordEvent::LoadError { .. })
            | (MakerTrackRecordState::Loading, MakerTrackRecordEvent::Reset) => true,
            (MakerTrackRecordState::Ready | MakerTrackRecordState::Degraded, MakerTrackRecordEvent::Load { .. })
            | (MakerTrackRecordState::Ready | MakerTrackRecordState::Degraded, MakerTrackRecordEvent::PublishPending)
            | (MakerTrackRecordState::Ready | MakerTrackRecordState::Degraded, MakerTrackRecordEvent::Reset) => true,
            (MakerTrackRecordState::Ready | MakerTrackRecordState::Degraded, MakerTrackRecordEvent::Refresh) => {
                !snapshot.context.makers.is_empty()
            }
            (MakerTrackRecordState::Publishing, MakerTrackRecordEvent::PublishDone { .. })
            | (MakerTrackRecordState::Publishing, MakerTrackRecordEvent::PublishError { .. }) => true,
            _ => false,
        }
    }

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        let mut ctx = snapshot.context.clone();
        let mut effects = Vec::new();
        match (snapshot.value, event) {
            (MakerTrackRecordState::Idle | MakerTrackRecordState::Loading | MakerTrackRecordState::Ready | MakerTrackRecordState::Degraded, MakerTrackRecordEvent::Load { makers }) => {
                let norm = normalize_makers(&makers);
                if norm.is_empty() {
                    return (Snapshot::new(MakerTrackRecordState::Idle, MakerTrackRecordContext::default()), effects);
                }
                ctx.makers = norm.clone();
                ctx.error = None;
                effects.push(MakerTrackRecordEffect::LoadRecords { makers: norm });
                (Snapshot::new(MakerTrackRecordState::Loading, ctx), effects)
            }
            (MakerTrackRecordState::Loading, MakerTrackRecordEvent::LoadDone { records, degraded }) => {
                ctx.records = records;
                ctx.degraded = degraded;
                ctx.error = if degraded {
                    Some("Attestation relay unavailable; showing locally verified records.".into())
                } else {
                    None
                };
                let next = if degraded {
                    MakerTrackRecordState::Degraded
                } else {
                    MakerTrackRecordState::Ready
                };
                (Snapshot::new(next, ctx), effects)
            }
            (MakerTrackRecordState::Loading, MakerTrackRecordEvent::LoadError { error }) => {
                ctx.degraded = true;
                ctx.error = Some(error);
                (Snapshot::new(MakerTrackRecordState::Degraded, ctx), effects)
            }
            (MakerTrackRecordState::Ready | MakerTrackRecordState::Degraded, MakerTrackRecordEvent::Refresh) => {
                if ctx.makers.is_empty() {
                    return (snapshot.clone(), effects);
                }
                ctx.error = None;
                effects.push(MakerTrackRecordEffect::LoadRecords { makers: ctx.makers.clone() });
                (Snapshot::new(MakerTrackRecordState::Loading, ctx), effects)
            }
            (MakerTrackRecordState::Idle | MakerTrackRecordState::Ready | MakerTrackRecordState::Degraded, MakerTrackRecordEvent::PublishPending) => {
                effects.push(MakerTrackRecordEffect::PublishPending);
                (Snapshot::new(MakerTrackRecordState::Publishing, ctx), effects)
            }
            (MakerTrackRecordState::Publishing, MakerTrackRecordEvent::PublishDone { published, received }) => {
                ctx.last_published_count = published;
                ctx.last_received_count = received;
                ctx.error = None;
                if ctx.makers.is_empty() {
                    (Snapshot::new(MakerTrackRecordState::Idle, ctx), effects)
                } else {
                    effects.push(MakerTrackRecordEffect::LoadRecords { makers: ctx.makers.clone() });
                    (Snapshot::new(MakerTrackRecordState::Loading, ctx), effects)
                }
            }
            (MakerTrackRecordState::Publishing, MakerTrackRecordEvent::PublishError { error }) => {
                ctx.degraded = true;
                ctx.error = Some(error);
                (Snapshot::new(MakerTrackRecordState::Degraded, ctx), effects)
            }
            (MakerTrackRecordState::Loading | MakerTrackRecordState::Ready | MakerTrackRecordState::Degraded, MakerTrackRecordEvent::Reset) => {
                (Snapshot::new(MakerTrackRecordState::Idle, MakerTrackRecordContext::default()), effects)
            }
            _ => (snapshot.clone(), effects),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_and_recovers_from_degraded() {
        let s0 = MakerTrackRecordMachine::initial(());
        assert_eq!(s0.value, MakerTrackRecordState::Idle);

        let (s1, eff1) = MakerTrackRecordMachine::step(
            &s0,
            MakerTrackRecordEvent::Load { makers: vec!["02AA".into(), "02aa".into()] },
        );
        assert_eq!(s1.value, MakerTrackRecordState::Loading);
        assert_eq!(s1.context.makers, vec!["02aa".to_string()]);
        assert_eq!(eff1, vec![MakerTrackRecordEffect::LoadRecords { makers: vec!["02aa".into()] }]);

        let mut map = BTreeMap::new();
        map.insert("02aa".into(), MakerTrackRecordSummary { maker: "02aa".into(), fills: 5, ..Default::default() });
        let (s2, _) = MakerTrackRecordMachine::step(&s1, MakerTrackRecordEvent::LoadDone { records: map, degraded: true });
        assert_eq!(s2.value, MakerTrackRecordState::Degraded);
        assert_eq!(s2.context.records.get("02aa").map(|r| r.fills), Some(5));

        let (s3, eff3) = MakerTrackRecordMachine::step(&s2, MakerTrackRecordEvent::PublishPending);
        assert_eq!(s3.value, MakerTrackRecordState::Publishing);
        assert_eq!(eff3, vec![MakerTrackRecordEffect::PublishPending]);

        let (s4, eff4) = MakerTrackRecordMachine::step(&s3, MakerTrackRecordEvent::PublishDone { published: 1, received: 2 });
        assert_eq!(s4.value, MakerTrackRecordState::Loading);
        assert_eq!(s4.context.last_published_count, 1);
        assert_eq!(eff4.len(), 1);
    }
}
