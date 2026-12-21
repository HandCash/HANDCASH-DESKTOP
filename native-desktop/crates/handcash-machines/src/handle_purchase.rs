// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Lossless port of `src/machines/handlePurchaseMachine.ts`.

use crate::{HandCashChart, Snapshot, StateValue, Statechart};

const CHECKING_STATUS: &str = "Checking availability and quote…";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandlePurchaseState {
    Idle,
    Buying,
    Done,
    Failed,
}

impl HandlePurchaseState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Buying => "buying",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandlePurchaseContext {
    pub handle_input: String,
    pub status: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandlePurchaseEvent {
    Edit { value: String },
    Submit,
    Status { message: String },
    Succeeded { message: String },
    Failed { error: String },
    Reset,
}

pub struct HandlePurchaseMachine;

impl Statechart for HandlePurchaseMachine {
    type State = HandlePurchaseState;
    type Context = HandlePurchaseContext;
    type Event = HandlePurchaseEvent;
    type Input = ();

    const ID: &'static str = "handlePurchase";

    fn initial(_input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(HandlePurchaseState::Idle, HandlePurchaseContext::default())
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

impl HandCashChart for HandlePurchaseMachine {
    const MANIFEST_ID: &'static str = "handlePurchase";
    const TOP_LEVEL_STATES: &'static [&'static str] = &["idle", "buying", "done", "failed"];
    type Effect = ();

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        let mut ctx = snapshot.context.clone();
        let next = match (snapshot.value, event) {
            (HandlePurchaseState::Idle, HandlePurchaseEvent::Edit { value }) => {
                ctx.handle_input = value;
                ctx.error = None;
                HandlePurchaseState::Idle
            }
            (HandlePurchaseState::Idle, HandlePurchaseEvent::Submit) => {
                ctx.status = Some(CHECKING_STATUS.to_string());
                ctx.error = None;
                HandlePurchaseState::Buying
            }
            (HandlePurchaseState::Idle, HandlePurchaseEvent::Failed { error }) => {
                ctx.status = None;
                ctx.error = Some(error);
                HandlePurchaseState::Failed
            }
            (HandlePurchaseState::Buying, HandlePurchaseEvent::Status { message }) => {
                ctx.status = Some(message);
                HandlePurchaseState::Buying
            }
            (HandlePurchaseState::Buying, HandlePurchaseEvent::Succeeded { message }) => {
                ctx.handle_input.clear();
                ctx.status = Some(message);
                ctx.error = None;
                HandlePurchaseState::Done
            }
            (HandlePurchaseState::Buying, HandlePurchaseEvent::Failed { error }) => {
                ctx.status = None;
                ctx.error = Some(error);
                HandlePurchaseState::Failed
            }
            (HandlePurchaseState::Done, HandlePurchaseEvent::Edit { value }) => {
                ctx.handle_input = value;
                ctx.status = None;
                ctx.error = None;
                HandlePurchaseState::Idle
            }
            (HandlePurchaseState::Done, HandlePurchaseEvent::Reset) => {
                ctx.handle_input.clear();
                ctx.status = None;
                ctx.error = None;
                HandlePurchaseState::Idle
            }
            (HandlePurchaseState::Failed, HandlePurchaseEvent::Edit { value }) => {
                ctx.handle_input = value;
                ctx.error = None;
                HandlePurchaseState::Idle
            }
            (HandlePurchaseState::Failed, HandlePurchaseEvent::Submit) => {
                ctx.status = Some(CHECKING_STATUS.to_string());
                ctx.error = None;
                HandlePurchaseState::Buying
            }
            (HandlePurchaseState::Failed, HandlePurchaseEvent::Reset) => {
                ctx.error = None;
                ctx.status = None;
                HandlePurchaseState::Idle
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
    fn handle_purchase_happy_path_and_reset() {
        let mut actor = EffectActor::<HandlePurchaseMachine>::default();
        assert_eq!(*actor.state(), HandlePurchaseState::Idle);

        actor.send(HandlePurchaseEvent::Edit {
            value: "alice".into(),
        });
        assert_eq!(actor.context().handle_input, "alice");
        assert_eq!(actor.context().error, None);

        actor.send(HandlePurchaseEvent::Submit);
        assert_eq!(*actor.state(), HandlePurchaseState::Buying);
        assert_eq!(actor.context().status.as_deref(), Some(CHECKING_STATUS));

        actor.send(HandlePurchaseEvent::Status {
            message: "Paying…".into(),
        });
        assert_eq!(actor.context().status.as_deref(), Some("Paying…"));

        actor.send(HandlePurchaseEvent::Succeeded {
            message: "Claimed $alice".into(),
        });
        assert_eq!(*actor.state(), HandlePurchaseState::Done);
        assert_eq!(actor.context().handle_input, "");
        assert_eq!(actor.context().status.as_deref(), Some("Claimed $alice"));
        assert_eq!(actor.context().error, None);

        actor.send(HandlePurchaseEvent::Reset);
        assert_eq!(*actor.state(), HandlePurchaseState::Idle);
        assert_eq!(actor.context().status, None);
    }

    #[test]
    fn handle_purchase_failure_retry_and_edit() {
        let mut actor = EffectActor::<HandlePurchaseMachine>::default();
        actor.send(HandlePurchaseEvent::Failed {
            error: "Unavailable".into(),
        });
        assert_eq!(*actor.state(), HandlePurchaseState::Failed);
        assert_eq!(actor.context().error.as_deref(), Some("Unavailable"));
        assert_eq!(actor.context().status, None);

        actor.send(HandlePurchaseEvent::Submit);
        assert_eq!(*actor.state(), HandlePurchaseState::Buying);
        assert_eq!(actor.context().status.as_deref(), Some(CHECKING_STATUS));
        assert_eq!(actor.context().error, None);

        actor.send(HandlePurchaseEvent::Failed {
            error: "Insufficient funds".into(),
        });
        actor.send(HandlePurchaseEvent::Edit {
            value: "bob".into(),
        });
        assert_eq!(*actor.state(), HandlePurchaseState::Idle);
        assert_eq!(actor.context().handle_input, "bob");
        assert_eq!(actor.context().error, None);
    }

    #[test]
    fn done_edit_clears_status_and_error() {
        let mut actor = EffectActor::<HandlePurchaseMachine>::default();
        actor.send(HandlePurchaseEvent::Submit);
        actor.send(HandlePurchaseEvent::Succeeded {
            message: "ok".into(),
        });
        actor.send(HandlePurchaseEvent::Edit {
            value: "carol".into(),
        });
        assert_eq!(*actor.state(), HandlePurchaseState::Idle);
        assert_eq!(actor.context().handle_input, "carol");
        assert_eq!(actor.context().status, None);
        assert_eq!(actor.context().error, None);
    }
}
