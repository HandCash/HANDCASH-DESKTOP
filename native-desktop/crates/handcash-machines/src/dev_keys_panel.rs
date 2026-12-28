// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Developer keys panel statechart (inspecting certificate / revealing secret).
//! Funding delegates to the normal Send Money flow (`SendMachine`).

use crate::{HandCashChart, Snapshot, StateValue, Statechart};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevKeysPanelState {
    List,
    Inspecting,
}

impl DevKeysPanelState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Inspecting => "inspecting",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DevKeysPanelContext {
    pub cert_key: Option<u32>,
    pub revealed_key: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevKeysPanelEvent {
    InspectCert { n: u32 },
    CloseCert,
    ToggleReveal { n: u32 },
    HideReveal,
}

pub struct DevKeysPanelMachine;

impl Statechart for DevKeysPanelMachine {
    type State = DevKeysPanelState;
    type Context = DevKeysPanelContext;
    type Event = DevKeysPanelEvent;
    type Input = ();

    const ID: &'static str = "devKeysPanel";

    fn initial(_input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(DevKeysPanelState::List, DevKeysPanelContext::default())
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

impl HandCashChart for DevKeysPanelMachine {
    const MANIFEST_ID: &'static str = "devKeysPanel";
    const TOP_LEVEL_STATES: &'static [&'static str] = &["list", "inspecting"];
    type Effect = ();

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        let mut ctx = snapshot.context;
        let next = match (snapshot.value, event) {
            (state, DevKeysPanelEvent::ToggleReveal { n }) => {
                ctx.revealed_key = if ctx.revealed_key == Some(n) {
                    None
                } else {
                    Some(n)
                };
                state
            }
            (state, DevKeysPanelEvent::HideReveal) => {
                ctx.revealed_key = None;
                state
            }
            (DevKeysPanelState::List, DevKeysPanelEvent::InspectCert { n }) => {
                ctx.cert_key = Some(n);
                DevKeysPanelState::Inspecting
            }
            (DevKeysPanelState::Inspecting, DevKeysPanelEvent::InspectCert { n }) => {
                if ctx.cert_key == Some(n) {
                    ctx.cert_key = None;
                    DevKeysPanelState::List
                } else {
                    ctx.cert_key = Some(n);
                    DevKeysPanelState::Inspecting
                }
            }
            (DevKeysPanelState::Inspecting, DevKeysPanelEvent::CloseCert) => {
                ctx.cert_key = None;
                DevKeysPanelState::List
            }
            _ => return (snapshot.clone(), Vec::new()),
        };
        (Snapshot::new(next, ctx), Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectActor;

    #[test]
    fn toggles_between_list_and_inspecting_and_reveal_for_one_key() {
        let mut actor = EffectActor::<DevKeysPanelMachine>::default();
        assert_eq!(*actor.state(), DevKeysPanelState::List);

        // Inspect certificate toggles open, switches key, and toggles closed
        actor.send(DevKeysPanelEvent::InspectCert { n: 1 });
        assert_eq!(*actor.state(), DevKeysPanelState::Inspecting);
        assert_eq!(actor.context().cert_key, Some(1));

        actor.send(DevKeysPanelEvent::InspectCert { n: 2 });
        assert_eq!(*actor.state(), DevKeysPanelState::Inspecting);
        assert_eq!(actor.context().cert_key, Some(2));

        actor.send(DevKeysPanelEvent::InspectCert { n: 2 });
        assert_eq!(*actor.state(), DevKeysPanelState::List);
        assert_eq!(actor.context().cert_key, None);

        // CloseCert closes inspecting cleanly
        actor.send(DevKeysPanelEvent::InspectCert { n: 3 });
        assert_eq!(*actor.state(), DevKeysPanelState::Inspecting);
        actor.send(DevKeysPanelEvent::CloseCert);
        assert_eq!(*actor.state(), DevKeysPanelState::List);
        assert_eq!(actor.context().cert_key, None);

        // Reveal toggles one key at a time and hides cleanly
        actor.send(DevKeysPanelEvent::ToggleReveal { n: 1 });
        assert_eq!(*actor.state(), DevKeysPanelState::List);
        assert_eq!(actor.context().revealed_key, Some(1));
        actor.send(DevKeysPanelEvent::ToggleReveal { n: 2 });
        assert_eq!(actor.context().revealed_key, Some(2));
        actor.send(DevKeysPanelEvent::ToggleReveal { n: 2 });
        assert_eq!(actor.context().revealed_key, None);
        actor.send(DevKeysPanelEvent::ToggleReveal { n: 3 });
        actor.send(DevKeysPanelEvent::HideReveal);
        assert_eq!(actor.context().revealed_key, None);
    }
}
