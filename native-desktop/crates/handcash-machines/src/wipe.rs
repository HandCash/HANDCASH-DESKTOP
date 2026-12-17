// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Lossless port of `src/machines/wipeMachine.ts` and `src/wallet/wipeHistoryGate.ts` pure helpers.

use crate::{HandCashChart, Snapshot, StateValue, Statechart};

pub const WIPE_GATE_TTL_MS: u64 = 2 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WipeHistoryGateKind {
    BackupOff,
    NothingToLose,
    Synced,
    Overridden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WipeHistoryGate {
    pub kind: WipeHistoryGateKind,
    pub checked_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WipeHistoryRefusal {
    Locked,
    CloudRicher { detail: String },
    UploadFailed { detail: String },
    Unconfirmed,
}

pub fn wipe_loss_warning(tokens: usize) -> String {
    let held = if tokens > 0 {
        let s = if tokens == 1 { "" } else { "s" };
        format!("{tokens} token{s} and any payments received peer to peer")
    } else {
        "Payments and tokens received peer to peer".to_string()
    };
    format!("{held} exist only on this device until history syncs. Your recovery phrase alone cannot bring them back.")
}

pub fn wipe_refusal_message(refusal: &WipeHistoryRefusal) -> String {
    match refusal {
        WipeHistoryRefusal::Locked => "Unlock the wallet to sync history first.".to_string(),
        WipeHistoryRefusal::CloudRicher { .. } => {
            "The cloud copy has history this device lacks. Restore from cloud in History backup, then wipe.".to_string()
        }
        WipeHistoryRefusal::UploadFailed { detail } => format!("History didn’t sync: {detail}"),
        WipeHistoryRefusal::Unconfirmed => {
            "The upload couldn’t be confirmed. Check the connection and try again.".to_string()
        }
    }
}

pub fn assert_wipe_gate_fresh(gate: Option<&WipeHistoryGate>, now: u64) -> Result<(), &'static str> {
    match gate {
        Some(g)
            if g.checked_at > 0
                && g.checked_at <= now.saturating_add(60_000)
                && now.saturating_sub(g.checked_at) <= WIPE_GATE_TTL_MS =>
        {
            Ok(())
        }
        _ => Err("History backup must sync before this device is wiped"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WipeState {
    Idle,
    Syncing,
    Blocked,
    Wiping,
    Success,
    Failure,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct WipeContext {
    pub password: String,
    pub unlocked: bool,
    pub recovery_acknowledged: bool,
    pub confirm_text: String,
    pub error: Option<String>,
    pub gate: Option<WipeHistoryGate>,
    pub refusal: Option<WipeHistoryRefusal>,
}

impl std::fmt::Debug for WipeContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WipeContext")
            .field("password", &"[REDACTED]")
            .field("unlocked", &self.unlocked)
            .field("recovery_acknowledged", &self.recovery_acknowledged)
            .field("confirm_text", &self.confirm_text)
            .field("error", &self.error)
            .field("gate", &self.gate)
            .field("refusal", &self.refusal)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WipeEvent {
    ChangePassword { password: String },
    Verified { password: Option<String> },
    AcknowledgeRecovery { acknowledged: bool },
    ChangeConfirm { confirm_text: String },
    Submit,
    Synced { gate: WipeHistoryGate },
    Blocked { reason: String, refusal: WipeHistoryRefusal },
    Override { gate: WipeHistoryGate },
    Back,
    Success,
    Fail { error: String },
    Retry,
}

pub struct WipeMachine;

impl Statechart for WipeMachine {
    type State = WipeState;
    type Context = WipeContext;
    type Event = WipeEvent;
    type Input = ();

    const ID: &'static str = "wipeWallet";

    fn initial(_input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(WipeState::Idle, WipeContext::default())
    }

    fn transition(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> Snapshot<Self::State, Self::Context> {
        Self::step(snapshot, event).0
    }

    fn state_value(state: &Self::State) -> StateValue {
        match state {
            WipeState::Idle => StateValue::leaf("idle"),
            WipeState::Syncing => StateValue::leaf("syncing"),
            WipeState::Blocked => StateValue::leaf("blocked"),
            WipeState::Wiping => StateValue::leaf("wiping"),
            WipeState::Success => StateValue::leaf("success"),
            WipeState::Failure => StateValue::leaf("failure"),
        }
    }
}

impl HandCashChart for WipeMachine {
    const MANIFEST_ID: &'static str = "wipe";
    const TOP_LEVEL_STATES: &'static [&'static str] = &[
        "idle",
        "syncing",
        "blocked",
        "wiping",
        "success",
        "failure",
    ];
    type Effect = ();

    fn is_done(state: &Self::State) -> bool {
        *state == WipeState::Success
    }

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        let mut ctx = snapshot.context.clone();
        let next_state = match (snapshot.value, event) {
            (WipeState::Idle | WipeState::Failure, WipeEvent::ChangePassword { password }) => {
                ctx.password = password;
                ctx.unlocked = true;
                ctx.error = None;
                WipeState::Idle
            }
            (WipeState::Idle | WipeState::Failure, WipeEvent::Verified { password }) => {
                ctx.password = password.unwrap_or_default();
                ctx.unlocked = true;
                ctx.error = None;
                WipeState::Idle
            }
            (
                WipeState::Idle | WipeState::Failure,
                WipeEvent::AcknowledgeRecovery { acknowledged },
            ) => {
                ctx.recovery_acknowledged = acknowledged;
                ctx.error = None;
                WipeState::Idle
            }
            (WipeState::Idle | WipeState::Failure, WipeEvent::ChangeConfirm { confirm_text }) => {
                ctx.confirm_text = confirm_text;
                ctx.error = None;
                WipeState::Idle
            }
            (WipeState::Idle, WipeEvent::Submit)
                if ctx.unlocked
                    && ctx.recovery_acknowledged
                    && ctx.confirm_text.trim().eq_ignore_ascii_case("DELETE") =>
            {
                ctx.gate = None;
                ctx.error = None;
                WipeState::Syncing
            }
            (WipeState::Syncing, WipeEvent::Synced { gate })
                if gate.checked_at > 0 && gate.kind != WipeHistoryGateKind::Overridden =>
            {
                ctx.gate = Some(gate);
                WipeState::Wiping
            }
            (WipeState::Syncing, WipeEvent::Blocked { reason, refusal }) => {
                ctx.error = Some(reason);
                ctx.refusal = Some(refusal);
                WipeState::Blocked
            }
            (WipeState::Blocked, WipeEvent::Override { gate })
                if gate.kind == WipeHistoryGateKind::Overridden && gate.checked_at > 0 =>
            {
                ctx.gate = Some(gate);
                ctx.error = None;
                WipeState::Wiping
            }
            (WipeState::Blocked, WipeEvent::Retry) => {
                ctx.error = None;
                WipeState::Syncing
            }
            (WipeState::Blocked, WipeEvent::Back) => {
                ctx.error = None;
                WipeState::Idle
            }
            (WipeState::Wiping, WipeEvent::Success) => WipeState::Success,
            (WipeState::Wiping, WipeEvent::Fail { error }) => {
                ctx.error = Some(error);
                WipeState::Failure
            }
            (WipeState::Failure, WipeEvent::Retry) => {
                ctx.error = None;
                WipeState::Idle
            }
            _ => return (snapshot.clone(), Vec::new()),
        };
        (Snapshot::new(next_state, ctx), Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectActor;

    fn blocked() -> EffectActor<WipeMachine> {
        let mut actor = EffectActor::<WipeMachine>::default();
        actor.send(WipeEvent::Verified { password: None });
        actor.send(WipeEvent::AcknowledgeRecovery { acknowledged: true });
        actor.send(WipeEvent::ChangeConfirm {
            confirm_text: "delete".into(),
        });
        actor.send(WipeEvent::Submit);
        actor.send(WipeEvent::Blocked {
            reason: "History didn’t sync: Failed to fetch".into(),
            refusal: WipeHistoryRefusal::UploadFailed {
                detail: "Failed to fetch".into(),
            },
        });
        actor
    }

    #[test]
    fn submit_requires_recovery_acknowledgement() {
        let mut actor = EffectActor::<WipeMachine>::default();
        actor.send(WipeEvent::Verified { password: None });
        actor.send(WipeEvent::ChangeConfirm {
            confirm_text: "DELETE".into(),
        });
        actor.send(WipeEvent::Submit);
        assert_eq!(actor.state_attr(), "idle");

        actor.send(WipeEvent::AcknowledgeRecovery { acknowledged: true });
        actor.send(WipeEvent::Submit);
        assert_eq!(actor.state_attr(), "syncing");
    }

    #[test]
    fn synced_and_override_reject_zero_timestamp_gates() {
        let mut actor = EffectActor::<WipeMachine>::default();
        actor.send(WipeEvent::Verified { password: None });
        actor.send(WipeEvent::AcknowledgeRecovery { acknowledged: true });
        actor.send(WipeEvent::ChangeConfirm {
            confirm_text: "DELETE".into(),
        });
        actor.send(WipeEvent::Submit);
        actor.send(WipeEvent::Synced {
            gate: WipeHistoryGate {
                kind: WipeHistoryGateKind::Synced,
                checked_at: 0,
            },
        });
        assert_eq!(actor.state_attr(), "syncing");
        actor.send(WipeEvent::Synced {
            gate: WipeHistoryGate {
                kind: WipeHistoryGateKind::Synced,
                checked_at: 1_700_000_000_000,
            },
        });
        assert_eq!(actor.state_attr(), "wiping");

        let mut b = blocked();
        b.send(WipeEvent::Override {
            gate: WipeHistoryGate {
                kind: WipeHistoryGateKind::Overridden,
                checked_at: 0,
            },
        });
        assert_eq!(b.state_attr(), "blocked");
    }

    #[test]
    fn assert_wipe_gate_fresh_rejects_zero_stale_and_future_timestamps() {
        let now = 1_700_000_200_000u64;
        assert!(assert_wipe_gate_fresh(None, now).is_err());
        assert!(assert_wipe_gate_fresh(
            Some(&WipeHistoryGate {
                kind: WipeHistoryGateKind::Synced,
                checked_at: 0,
            }),
            now
        )
        .is_err());
        assert!(assert_wipe_gate_fresh(
            Some(&WipeHistoryGate {
                kind: WipeHistoryGateKind::Synced,
                checked_at: now - WIPE_GATE_TTL_MS - 1,
            }),
            now
        )
        .is_err());
        assert!(assert_wipe_gate_fresh(
            Some(&WipeHistoryGate {
                kind: WipeHistoryGateKind::Synced,
                checked_at: now + 120_000,
            }),
            now
        )
        .is_err());
        assert!(assert_wipe_gate_fresh(
            Some(&WipeHistoryGate {
                kind: WipeHistoryGateKind::Synced,
                checked_at: now - 5_000,
            }),
            now
        )
        .is_ok());
    }

    #[test]
    fn keeps_the_refusal_when_the_history_gate_blocks() {
        let actor = blocked();
        assert_eq!(actor.state_attr(), "blocked");
        assert_eq!(
            actor.context().refusal,
            Some(WipeHistoryRefusal::UploadFailed {
                detail: "Failed to fetch".into()
            })
        );
    }

    #[test]
    fn wipes_from_blocked_only_with_an_overridden_gate() {
        let mut actor = blocked();
        actor.send(WipeEvent::Override {
            gate: WipeHistoryGate {
                kind: WipeHistoryGateKind::Synced,
                checked_at: 1000,
            },
        });
        assert_eq!(actor.state_attr(), "blocked");
        actor.send(WipeEvent::Override {
            gate: WipeHistoryGate {
                kind: WipeHistoryGateKind::Overridden,
                checked_at: 1000,
            },
        });
        assert_eq!(actor.state_attr(), "wiping");
        assert_eq!(
            actor.context().gate.map(|g| g.kind),
            Some(WipeHistoryGateKind::Overridden)
        );
    }

    #[test]
    fn ignores_override_outside_blocked() {
        let mut actor = EffectActor::<WipeMachine>::default();
        actor.send(WipeEvent::Override {
            gate: WipeHistoryGate {
                kind: WipeHistoryGateKind::Overridden,
                checked_at: 1000,
            },
        });
        assert_eq!(actor.state_attr(), "idle");
    }
}
