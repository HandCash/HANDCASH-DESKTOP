// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Lossless port of `src/machines/walletAccountMenuMachine.ts` (2026-11-27 VIEW semantics).
//!
//! Choosing an account another install holds only views it (`View`): the
//! projection shows its cached balance read-only and never moves it. Viewing
//! and selecting never move an account; a spend from a viewed account moves it
//! in the background first and fails closed when the move does not succeed.

use crate::{HandCashChart, Snapshot, StateValue, Statechart};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AfterSwitch {
    #[default]
    Stay,
    Profile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalletAccountMenuState {
    Closed,
    Open,
    Switching,
    Creating,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalletAccountMenuContext {
    pub target_account_index: Option<u32>,
    /// Display-only selection; never activates an account or requests a move.
    pub viewed_account_index: Option<u32>,
    pub after_switch: AfterSwitch,
    pub error: Option<String>,
    pub displaced_while_busy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WalletAccountMenuEvent {
    Toggle,
    Close,
    Choose { account_index: u32 },
    EditProfile { account_index: u32, active: bool },
    Switched,
    Create,
    Created,
    /// View an account held on another device (or `None` to return to the active local account).
    /// Never switches or moves an account.
    View { account_index: Option<u32> },
    Displaced { next_account_index: Option<u32> },
    Fail { error: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalletAccountMenuEffect {
    OpenProfile,
    ViewAccount,
    RecheckDisplacement,
}

pub struct WalletAccountMenuMachine;

impl WalletAccountMenuMachine {
    fn settle_displacement(
        ctx: &mut WalletAccountMenuContext,
        effects: &mut Vec<WalletAccountMenuEffect>,
    ) {
        if ctx.displaced_while_busy {
            ctx.displaced_while_busy = false;
            effects.push(WalletAccountMenuEffect::RecheckDisplacement);
        }
    }
}

impl Statechart for WalletAccountMenuMachine {
    type State = WalletAccountMenuState;
    type Context = WalletAccountMenuContext;
    type Event = WalletAccountMenuEvent;
    type Input = ();

    const ID: &'static str = "walletAccountMenu";

    fn initial(_input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(
            WalletAccountMenuState::Closed,
            WalletAccountMenuContext::default(),
        )
    }

    fn transition(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> Snapshot<Self::State, Self::Context> {
        Self::step(snapshot, event).0
    }

    fn state_value(state: &Self::State) -> StateValue {
        match state {
            WalletAccountMenuState::Closed => StateValue::leaf("closed"),
            WalletAccountMenuState::Open => StateValue::leaf("open"),
            WalletAccountMenuState::Switching => StateValue::leaf("switching"),
            WalletAccountMenuState::Creating => StateValue::leaf("creating"),
        }
    }
}

impl HandCashChart for WalletAccountMenuMachine {
    const MANIFEST_ID: &'static str = "walletAccountMenu";
    const TOP_LEVEL_STATES: &'static [&'static str] = &["closed", "open", "switching", "creating"];
    type Effect = WalletAccountMenuEffect;

    fn can(snapshot: &Snapshot<Self::State, Self::Context>, event: &Self::Event) -> bool {
        matches!(
            (snapshot.value, event),
            (
                WalletAccountMenuState::Closed,
                WalletAccountMenuEvent::Toggle
                    | WalletAccountMenuEvent::View { .. }
                    | WalletAccountMenuEvent::Displaced { .. }
            ) | (
                WalletAccountMenuState::Open,
                WalletAccountMenuEvent::Toggle
                    | WalletAccountMenuEvent::Close
                    | WalletAccountMenuEvent::Displaced { .. }
                    | WalletAccountMenuEvent::Choose { .. }
                    | WalletAccountMenuEvent::View { .. }
                    | WalletAccountMenuEvent::EditProfile { .. }
                    | WalletAccountMenuEvent::Create
            ) | (
                WalletAccountMenuState::Switching,
                WalletAccountMenuEvent::Displaced { .. }
                    | WalletAccountMenuEvent::Switched
                    | WalletAccountMenuEvent::Fail { .. }
            ) | (
                WalletAccountMenuState::Creating,
                WalletAccountMenuEvent::Displaced { .. }
                    | WalletAccountMenuEvent::Created
                    | WalletAccountMenuEvent::Fail { .. }
            )
        )
    }

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        let mut ctx = snapshot.context.clone();
        let mut effects = Vec::new();
        let next_state = match (snapshot.value, event) {
            (WalletAccountMenuState::Closed, WalletAccountMenuEvent::Toggle) => {
                Self::settle_displacement(&mut ctx, &mut effects);
                WalletAccountMenuState::Open
            }
            (
                WalletAccountMenuState::Closed | WalletAccountMenuState::Open,
                WalletAccountMenuEvent::Displaced { .. },
            ) => {
                ctx.error = None;
                ctx.displaced_while_busy = false;
                snapshot.value
            }
            (
                WalletAccountMenuState::Open,
                WalletAccountMenuEvent::Toggle | WalletAccountMenuEvent::Close,
            ) => {
                Self::settle_displacement(&mut ctx, &mut effects);
                WalletAccountMenuState::Closed
            }
            (
                WalletAccountMenuState::Closed | WalletAccountMenuState::Open,
                WalletAccountMenuEvent::View { account_index },
            ) => {
                ctx.viewed_account_index = account_index;
                ctx.target_account_index = None;
                ctx.error = None;
                effects.push(WalletAccountMenuEffect::ViewAccount);
                Self::settle_displacement(&mut ctx, &mut effects);
                WalletAccountMenuState::Closed
            }
            (WalletAccountMenuState::Open, WalletAccountMenuEvent::Choose { account_index }) => {
                ctx.viewed_account_index = None;
                ctx.target_account_index = Some(account_index);
                ctx.after_switch = AfterSwitch::Stay;
                ctx.error = None;
                WalletAccountMenuState::Switching
            }
            (
                WalletAccountMenuState::Open,
                WalletAccountMenuEvent::EditProfile {
                    account_index,
                    active,
                },
            ) => {
                if active {
                    ctx.error = None;
                    effects.push(WalletAccountMenuEffect::OpenProfile);
                    Self::settle_displacement(&mut ctx, &mut effects);
                    WalletAccountMenuState::Closed
                } else {
                    ctx.target_account_index = Some(account_index);
                    ctx.after_switch = AfterSwitch::Profile;
                    ctx.error = None;
                    WalletAccountMenuState::Switching
                }
            }
            (WalletAccountMenuState::Open, WalletAccountMenuEvent::Create) => {
                ctx.error = None;
                WalletAccountMenuState::Creating
            }
            (WalletAccountMenuState::Switching, WalletAccountMenuEvent::Displaced { .. }) => {
                ctx.displaced_while_busy = true;
                WalletAccountMenuState::Switching
            }
            (WalletAccountMenuState::Switching, WalletAccountMenuEvent::Switched) => {
                ctx.viewed_account_index = None;
                let open_profile = ctx.after_switch == AfterSwitch::Profile;
                ctx.target_account_index = None;
                ctx.after_switch = AfterSwitch::Stay;
                ctx.error = None;
                if open_profile {
                    effects.push(WalletAccountMenuEffect::OpenProfile);
                }
                Self::settle_displacement(&mut ctx, &mut effects);
                WalletAccountMenuState::Closed
            }
            (WalletAccountMenuState::Switching, WalletAccountMenuEvent::Fail { error }) => {
                ctx.after_switch = AfterSwitch::Stay;
                ctx.error = Some(error);
                Self::settle_displacement(&mut ctx, &mut effects);
                WalletAccountMenuState::Open
            }
            (WalletAccountMenuState::Creating, WalletAccountMenuEvent::Displaced { .. }) => {
                ctx.displaced_while_busy = true;
                WalletAccountMenuState::Creating
            }
            (WalletAccountMenuState::Creating, WalletAccountMenuEvent::Created) => {
                ctx.viewed_account_index = None;
                ctx.error = None;
                Self::settle_displacement(&mut ctx, &mut effects);
                WalletAccountMenuState::Closed
            }
            (WalletAccountMenuState::Creating, WalletAccountMenuEvent::Fail { error }) => {
                ctx.error = Some(error);
                Self::settle_displacement(&mut ctx, &mut effects);
                WalletAccountMenuState::Open
            }
            _ => return (snapshot.clone(), Vec::new()),
        };
        (Snapshot::new(next_state, ctx), effects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectActor;

    fn start() -> EffectActor<WalletAccountMenuMachine> {
        let mut actor = EffectActor::<WalletAccountMenuMachine>::default();
        actor.send(WalletAccountMenuEvent::Toggle);
        actor
    }

    fn count(actor: &EffectActor<WalletAccountMenuMachine>, eff: WalletAccountMenuEffect) -> usize {
        actor.effects().iter().filter(|&&e| e == eff).count()
    }

    #[test]
    fn native_menu_selection_does_not_invoke_account_move() {
        let menu = include_str!("../../handcash-app/src/ui/chrome.rs");
        assert!(menu.contains("WalletAccountMenuEvent::View"));
        assert!(!menu.contains("move_account_here"));
        assert!(!menu.contains("WalletAccountMenuEvent::Move {"));
        assert!(!menu.contains("WalletAccountMenuState::Moving"));
        let dashboard = include_str!("../../handcash-app/src/ui/dashboard.rs");
        assert!(dashboard.contains("view_account_summary"));
        assert!(dashboard.contains("read_viewed_account_snapshot"));
        assert!(dashboard.contains("start_spend_from_view"));
        assert!(!dashboard.contains("On another device · Read only"));
        let css = include_str!("../../handcash-app/assets/styles/handcash.css").replace("\r\n", "\n");
        assert!(css.contains(
            "max-height: 34px;\n  align-self: center;\n  grid-template-rows: 1fr;"
        ));
    }

    #[test]
    fn editing_active_account_profile_opens_publish_identity_at_once() {
        let mut actor = start();
        actor.send(WalletAccountMenuEvent::EditProfile {
            account_index: 0,
            active: true,
        });
        assert_eq!(actor.state_attr(), "closed");
        assert_eq!(count(&actor, WalletAccountMenuEffect::OpenProfile), 1);
    }

    #[test]
    fn editing_another_accounts_profile_switches_first_then_opens_publish_identity() {
        let mut actor = start();
        actor.send(WalletAccountMenuEvent::EditProfile {
            account_index: 2,
            active: false,
        });
        assert_eq!(actor.state_attr(), "switching");
        assert_eq!(actor.context().target_account_index, Some(2));
        assert_eq!(count(&actor, WalletAccountMenuEffect::OpenProfile), 0);
        actor.send(WalletAccountMenuEvent::Switched);
        assert_eq!(actor.state_attr(), "closed");
        assert_eq!(count(&actor, WalletAccountMenuEffect::OpenProfile), 1);
    }

    #[test]
    fn plain_switch_or_failed_one_never_opens_publish_identity() {
        let mut actor = start();
        actor.send(WalletAccountMenuEvent::EditProfile {
            account_index: 2,
            active: false,
        });
        actor.send(WalletAccountMenuEvent::Fail {
            error: "locked".into(),
        });
        assert_eq!(actor.state_attr(), "open");
        actor.send(WalletAccountMenuEvent::Choose { account_index: 1 });
        actor.send(WalletAccountMenuEvent::Switched);
        assert_eq!(actor.state_attr(), "closed");
        assert_eq!(count(&actor, WalletAccountMenuEffect::OpenProfile), 0);
    }

    #[test]
    fn choosing_account_held_on_another_device_only_views_it_no_switch_no_move() {
        let mut actor = start();
        actor.send(WalletAccountMenuEvent::View {
            account_index: Some(3),
        });
        assert_eq!(actor.state_attr(), "closed");
        assert_eq!(actor.context().target_account_index, None);
        assert_eq!(actor.context().viewed_account_index, Some(3));
        assert_eq!(count(&actor, WalletAccountMenuEffect::ViewAccount), 1);
        assert_eq!(count(&actor, WalletAccountMenuEffect::OpenProfile), 0);
    }

    #[test]
    fn has_no_move_state_in_top_level_states() {
        assert!(!WalletAccountMenuMachine::TOP_LEVEL_STATES.contains(&"moving"));
        assert_eq!(
            WalletAccountMenuMachine::TOP_LEVEL_STATES,
            &["closed", "open", "switching", "creating"]
        );
    }

    #[test]
    fn viewing_never_switches_or_moves_and_can_return_to_active() {
        let mut actor = start();
        actor.send(WalletAccountMenuEvent::View {
            account_index: Some(2),
        });
        assert_eq!(actor.state_attr(), "closed");
        assert_eq!(actor.context().viewed_account_index, Some(2));
        assert_eq!(actor.context().target_account_index, None);
        assert_eq!(count(&actor, WalletAccountMenuEffect::ViewAccount), 1);
        actor.send(WalletAccountMenuEvent::Toggle);
        assert_eq!(actor.context().viewed_account_index, Some(2));
        actor.send(WalletAccountMenuEvent::View {
            account_index: None,
        });
        assert_eq!(actor.context().viewed_account_index, None);
        assert_eq!(actor.context().target_account_index, None);
        assert_eq!(count(&actor, WalletAccountMenuEffect::ViewAccount), 2);
    }

    #[test]
    fn viewing_from_closed_updates_viewed_index_and_stays_closed() {
        let mut actor = EffectActor::<WalletAccountMenuMachine>::default();
        assert_eq!(actor.state_attr(), "closed");
        actor.send(WalletAccountMenuEvent::View {
            account_index: Some(4),
        });
        assert_eq!(actor.state_attr(), "closed");
        assert_eq!(actor.context().viewed_account_index, Some(4));
        assert_eq!(actor.context().target_account_index, None);
        assert_eq!(count(&actor, WalletAccountMenuEffect::ViewAccount), 1);
        actor.send(WalletAccountMenuEvent::View {
            account_index: None,
        });
        assert_eq!(actor.state_attr(), "closed");
        assert_eq!(actor.context().viewed_account_index, None);
        assert_eq!(count(&actor, WalletAccountMenuEffect::ViewAccount), 2);
    }

    #[test]
    fn choosing_local_account_clears_display_only_selection() {
        let mut actor = start();
        actor.send(WalletAccountMenuEvent::View {
            account_index: Some(2),
        });
        actor.send(WalletAccountMenuEvent::Toggle);
        actor.send(WalletAccountMenuEvent::Choose { account_index: 1 });
        assert_eq!(actor.context().viewed_account_index, None);
        assert_eq!(actor.state_attr(), "switching");
    }

    #[test]
    fn keeps_displaced_wallet_visible_whether_another_local_wallet_exists_or_not() {
        for next_account_index in [Some(2), None] {
            let mut actor = start();
            actor.send(WalletAccountMenuEvent::Displaced { next_account_index });
            assert_eq!(actor.state_attr(), "open");
            assert_eq!(actor.context().target_account_index, None);
            actor.send(WalletAccountMenuEvent::Toggle);
            actor.send(WalletAccountMenuEvent::Displaced { next_account_index });
            assert_eq!(actor.state_attr(), "closed");
            assert_eq!(actor.context().target_account_index, None);
            assert_eq!(
                count(&actor, WalletAccountMenuEffect::RecheckDisplacement),
                0
            );
        }
    }

    #[test]
    fn displacement_during_switching_is_checked_again_once_switch_lands_or_fails() {
        for (settle, expected) in [
            (WalletAccountMenuEvent::Switched, "closed"),
            (
                WalletAccountMenuEvent::Fail {
                    error: "locked".into(),
                },
                "open",
            ),
        ] {
            let mut actor = start();
            actor.send(WalletAccountMenuEvent::Choose { account_index: 1 });
            actor.send(WalletAccountMenuEvent::Displaced {
                next_account_index: Some(2),
            });
            assert_eq!(actor.state_attr(), "switching");
            assert_eq!(
                count(&actor, WalletAccountMenuEffect::RecheckDisplacement),
                0
            );
            actor.send(settle);
            assert_eq!(actor.state_attr(), expected);
            assert!(!actor.context().displaced_while_busy);
            assert_eq!(
                count(&actor, WalletAccountMenuEffect::RecheckDisplacement),
                1
            );
        }
    }

    #[test]
    fn displacement_during_creating_is_checked_again_once_new_wallet_opens_or_fails() {
        for (settle, expected) in [
            (WalletAccountMenuEvent::Created, "closed"),
            (
                WalletAccountMenuEvent::Fail {
                    error: "offline".into(),
                },
                "open",
            ),
        ] {
            let mut actor = start();
            actor.send(WalletAccountMenuEvent::Create);
            actor.send(WalletAccountMenuEvent::Displaced {
                next_account_index: Some(2),
            });
            assert_eq!(actor.state_attr(), "creating");
            actor.send(settle);
            assert_eq!(actor.state_attr(), expected);
            assert_eq!(
                count(&actor, WalletAccountMenuEffect::RecheckDisplacement),
                1
            );
        }
    }

    #[test]
    fn accepts_displacement_in_every_state_and_never_rechecks_without_one() {
        let mut actor = start();
        for step in [
            WalletAccountMenuEvent::Toggle,
            WalletAccountMenuEvent::Toggle,
            WalletAccountMenuEvent::Choose { account_index: 1 },
            WalletAccountMenuEvent::Switched,
            WalletAccountMenuEvent::Toggle,
            WalletAccountMenuEvent::Create,
            WalletAccountMenuEvent::Created,
        ] {
            assert!(actor.can(&WalletAccountMenuEvent::Displaced {
                next_account_index: Some(1)
            }));
            actor.send(step);
        }
        assert_eq!(
            count(&actor, WalletAccountMenuEffect::RecheckDisplacement),
            0
        );
    }
}
