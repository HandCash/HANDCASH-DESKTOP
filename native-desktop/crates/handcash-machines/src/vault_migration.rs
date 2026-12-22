// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Lossless pure-Rust port of `src/wallet/vaultMigrationMachine.ts`.
//!
//! Models two safety-critical workflows:
//! 1. Vault root key rotation (`oldMaster` -> `newMaster`) with mandatory backup,
//!    local holding, and chain-confirmed audit gates before promotion.
//! 2. Approval-gated single-account transfers where incoming transfers ALWAYS
//!    land in `PendingApproval` and never auto-inject into active accounts.

use serde::{Deserialize, Serialize};

use crate::{HandCashChart, Snapshot, StateValue, Statechart};

// ---------------------------------------------------------------------------
// Vault root key rotation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VaultRotationPhase {
    Idle,
    Preflight,
    TargetBackedUp,
    Frozen,
    Sweeping,
    Metadata,
    Identity,
    Auditing,
    Promoted,
    Aborted,
}

impl VaultRotationPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Preflight => "preflight",
            Self::TargetBackedUp => "targetBackedUp",
            Self::Frozen => "frozen",
            Self::Sweeping => "sweeping",
            Self::Metadata => "metadata",
            Self::Identity => "identity",
            Self::Auditing => "auditing",
            Self::Promoted => "promoted",
            Self::Aborted => "aborted",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Preflight => "Preflight",
            Self::TargetBackedUp => "New vault backed up",
            Self::Frozen => "Accounts frozen",
            Self::Sweeping => "Sweeping assets",
            Self::Metadata => "Migrating metadata",
            Self::Identity => "Identity & revocation",
            Self::Auditing => "Auditing confirmations",
            Self::Promoted => "Promoted",
            Self::Aborted => "Aborted",
        }
    }

    pub const fn is_pausable(self) -> bool {
        matches!(
            self,
            Self::Preflight
                | Self::TargetBackedUp
                | Self::Frozen
                | Self::Sweeping
                | Self::Metadata
                | Self::Identity
                | Self::Auditing
        )
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Promoted | Self::Aborted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VaultRotationPauseReason {
    Funds,
    StaleFunding,
    Offline,
    HeldElsewhere,
    User,
    Error,
}

impl VaultRotationPauseReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Funds => "funds",
            Self::StaleFunding => "stale-funding",
            Self::Offline => "offline",
            Self::HeldElsewhere => "held-elsewhere",
            Self::User => "user",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultRotationState {
    pub phase: VaultRotationPhase,
    #[serde(default)]
    pub paused_from: Option<VaultRotationPhase>,
    #[serde(default)]
    pub pause_reason: Option<VaultRotationPauseReason>,
    #[serde(default)]
    pub old_identity_key: Option<String>,
    #[serde(default)]
    pub new_identity_key: Option<String>,
    #[serde(default)]
    pub target_backed_up: bool,
    #[serde(default)]
    pub all_accounts_held_here: bool,
    #[serde(default)]
    pub all_sweeps_confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for VaultRotationState {
    fn default() -> Self {
        Self::initial()
    }
}

impl VaultRotationState {
    pub const fn initial() -> Self {
        Self {
            phase: VaultRotationPhase::Idle,
            paused_from: None,
            pause_reason: None,
            old_identity_key: None,
            new_identity_key: None,
            target_backed_up: false,
            all_accounts_held_here: false,
            all_sweeps_confirmed: false,
            error: None,
        }
    }

    pub const fn is_paused(&self) -> bool {
        self.paused_from.is_some()
    }

    pub const fn is_terminal(&self) -> bool {
        self.phase.is_terminal()
    }

    pub fn can_promote(&self) -> bool {
        self.phase == VaultRotationPhase::Auditing
            && self.paused_from.is_none()
            && self.target_backed_up
            && self.all_accounts_held_here
            && self.all_sweeps_confirmed
            && self.old_identity_key.as_deref().is_some_and(|s| !s.is_empty())
            && self.new_identity_key.as_deref().is_some_and(|s| !s.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultRotationEvent {
    StartPreflight {
        old_identity_key: String,
        new_identity_key: String,
    },
    SetTargetBackedUp {
        confirmed: bool,
    },
    FreezeAccounts {
        all_accounts_held_here: bool,
    },
    StartSweep,
    CompleteSweep,
    CompleteMetadata,
    CompleteIdentity,
    ConfirmAudit {
        all_sweeps_confirmed: bool,
    },
    Promote,
    Pause {
        reason: VaultRotationPauseReason,
        error: Option<String>,
    },
    Resume,
    Abort {
        reason: Option<String>,
    },
}

pub fn transition_vault_rotation(
    state: &VaultRotationState,
    event: VaultRotationEvent,
) -> Result<VaultRotationState, String> {
    if state.is_terminal() {
        return Err(format!("Vault rotation is already {}.", state.phase.as_str()));
    }

    match event {
        VaultRotationEvent::Abort { reason } => {
            let mut next = state.clone();
            next.phase = VaultRotationPhase::Aborted;
            next.paused_from = None;
            next.pause_reason = None;
            next.error = reason;
            return Ok(next);
        }
        VaultRotationEvent::Pause { reason, error } => {
            if !state.phase.is_pausable() {
                return Err(format!(
                    "Cannot pause from phase \"{}\".",
                    state.phase.as_str()
                ));
            }
            if let Some(paused_from) = state.paused_from {
                return Err(format!(
                    "Already paused at \"{}\".",
                    paused_from.as_str()
                ));
            }
            let mut next = state.clone();
            next.paused_from = Some(state.phase);
            next.pause_reason = Some(reason);
            next.error = error;
            return Ok(next);
        }
        VaultRotationEvent::Resume => {
            let Some(paused_from) = state.paused_from else {
                return Err("Vault rotation is not paused.".to_string());
            };
            let mut next = state.clone();
            next.phase = paused_from;
            next.paused_from = None;
            next.pause_reason = None;
            next.error = None;
            return Ok(next);
        }
        _ => {}
    }

    if state.is_paused() {
        let reason = state
            .pause_reason
            .map(|r| r.as_str())
            .unwrap_or("paused");
        return Err(format!(
            "Vault rotation is paused ({reason}); resume before continuing."
        ));
    }

    match event {
        VaultRotationEvent::StartPreflight {
            old_identity_key,
            new_identity_key,
        } => {
            if state.phase != VaultRotationPhase::Idle {
                return Err(format!(
                    "Cannot start preflight from \"{}\".",
                    state.phase.as_str()
                ));
            }
            let old_ik = old_identity_key.trim().to_ascii_lowercase();
            let new_ik = new_identity_key.trim().to_ascii_lowercase();
            if old_ik.is_empty() || new_ik.is_empty() {
                return Err("Both old and new vault identity keys are required.".to_string());
            }
            if old_ik == new_ik {
                return Err("New vault identity key must differ from the old vault.".to_string());
            }
            Ok(VaultRotationState {
                phase: VaultRotationPhase::Preflight,
                paused_from: None,
                pause_reason: None,
                old_identity_key: Some(old_ik),
                new_identity_key: Some(new_ik),
                target_backed_up: false,
                all_accounts_held_here: false,
                all_sweeps_confirmed: false,
                error: None,
            })
        }
        VaultRotationEvent::SetTargetBackedUp { confirmed } => {
            if !matches!(
                state.phase,
                VaultRotationPhase::Preflight | VaultRotationPhase::TargetBackedUp
            ) {
                return Err(format!(
                    "Cannot confirm target backup from \"{}\".",
                    state.phase.as_str()
                ));
            }
            let mut next = state.clone();
            if !confirmed {
                next.phase = VaultRotationPhase::Preflight;
                next.target_backed_up = false;
            } else {
                next.phase = VaultRotationPhase::TargetBackedUp;
                next.target_backed_up = true;
            }
            Ok(next)
        }
        VaultRotationEvent::FreezeAccounts {
            all_accounts_held_here,
        } => {
            if state.phase != VaultRotationPhase::TargetBackedUp {
                return Err(
                    "Confirm backup of the new vault before freezing accounts.".to_string(),
                );
            }
            if !state.target_backed_up {
                return Err("New vault backup is not confirmed.".to_string());
            }
            if !all_accounts_held_here {
                return Err(
                    "All accounts must be held on this device before freezing.".to_string(),
                );
            }
            let mut next = state.clone();
            next.phase = VaultRotationPhase::Frozen;
            next.all_accounts_held_here = true;
            Ok(next)
        }
        VaultRotationEvent::StartSweep => {
            if state.phase != VaultRotationPhase::Frozen {
                return Err(format!(
                    "Cannot start sweep from \"{}\".",
                    state.phase.as_str()
                ));
            }
            let mut next = state.clone();
            next.phase = VaultRotationPhase::Sweeping;
            Ok(next)
        }
        VaultRotationEvent::CompleteSweep => {
            if state.phase != VaultRotationPhase::Sweeping {
                return Err(format!(
                    "Cannot complete sweep from \"{}\".",
                    state.phase.as_str()
                ));
            }
            let mut next = state.clone();
            next.phase = VaultRotationPhase::Metadata;
            Ok(next)
        }
        VaultRotationEvent::CompleteMetadata => {
            if state.phase != VaultRotationPhase::Metadata {
                return Err(format!(
                    "Cannot complete metadata transform from \"{}\".",
                    state.phase.as_str()
                ));
            }
            let mut next = state.clone();
            next.phase = VaultRotationPhase::Identity;
            Ok(next)
        }
        VaultRotationEvent::CompleteIdentity => {
            if state.phase != VaultRotationPhase::Identity {
                return Err(format!(
                    "Cannot complete identity step from \"{}\".",
                    state.phase.as_str()
                ));
            }
            let mut next = state.clone();
            next.phase = VaultRotationPhase::Auditing;
            Ok(next)
        }
        VaultRotationEvent::ConfirmAudit {
            all_sweeps_confirmed,
        } => {
            if state.phase != VaultRotationPhase::Auditing {
                return Err(format!(
                    "Cannot confirm audit from \"{}\".",
                    state.phase.as_str()
                ));
            }
            if !all_sweeps_confirmed {
                return Err(
                    "Unconfirmed sweep transactions cannot advance audit to promoted.".to_string(),
                );
            }
            let mut next = state.clone();
            next.all_sweeps_confirmed = true;
            Ok(next)
        }
        VaultRotationEvent::Promote => {
            if !state.can_promote() {
                return Err(
                    "Vault rotation cannot be promoted until backup, holding, and chain-confirmed audit pass."
                        .to_string(),
                );
            }
            let mut next = state.clone();
            next.phase = VaultRotationPhase::Promoted;
            next.error = None;
            Ok(next)
        }
        VaultRotationEvent::Abort { .. }
        | VaultRotationEvent::Pause { .. }
        | VaultRotationEvent::Resume => unreachable!(),
    }
}

/// `Statechart` / `HandCashChart` adapter for `VaultRotationState`.
pub struct VaultRotationMachine;

impl Statechart for VaultRotationMachine {
    type State = VaultRotationPhase;
    type Context = VaultRotationState;
    type Event = VaultRotationEvent;
    type Input = ();

    const ID: &'static str = "vaultRotation";

    fn initial(_input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(VaultRotationPhase::Idle, VaultRotationState::initial())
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

impl HandCashChart for VaultRotationMachine {
    const MANIFEST_ID: &'static str = "vaultRotation";
    const TOP_LEVEL_STATES: &'static [&'static str] = &[
        "idle",
        "preflight",
        "targetBackedUp",
        "frozen",
        "sweeping",
        "metadata",
        "identity",
        "auditing",
        "promoted",
        "aborted",
    ];
    type Effect = ();

    fn is_done(state: &Self::State) -> bool {
        state.is_terminal()
    }

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        match transition_vault_rotation(&snapshot.context, event) {
            Ok(next) => (Snapshot::new(next.phase, next), Vec::new()),
            Err(err) => {
                let mut ctx = snapshot.context.clone();
                ctx.error = Some(err);
                (Snapshot::new(snapshot.value, ctx), Vec::new())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Approval-gated account transfers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountTransferDirection {
    Outbound,
    Inbound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutboundTransferStatus {
    Draft,
    AwaitingRecipient,
    Accepted,
    Transferring,
    Completed,
    Declined,
    Cancelled,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InboundTransferStatus {
    PendingApproval,
    Approved,
    Importing,
    Active,
    Declined,
    Expired,
}

impl OutboundTransferStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::AwaitingRecipient => "awaitingRecipient",
            Self::Accepted => "accepted",
            Self::Transferring => "transferring",
            Self::Completed => "completed",
            Self::Declined => "declined",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Declined | Self::Cancelled | Self::Expired)
    }
}

impl InboundTransferStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PendingApproval => "pendingApproval",
            Self::Approved => "approved",
            Self::Importing => "importing",
            Self::Active => "active",
            Self::Declined => "declined",
            Self::Expired => "expired",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::PendingApproval => "Awaiting approval",
            Self::Approved => "Approved",
            Self::Importing => "Importing",
            Self::Active => "Active",
            Self::Declined => "Declined",
            Self::Expired => "Expired",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Active | Self::Declined | Self::Expired)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboundTransferEvent {
    Send,
    RecipientAccepted,
    RecipientDeclined,
    StartTransfer,
    Complete,
    Cancel,
    Expire,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboundTransferEvent {
    Approve { user_confirmed: bool },
    Decline,
    StartImport,
    CompleteImport,
    Expire,
}

/// Hard gate: a received wallet/account may ONLY be activated/imported into the
/// recipient's active wallet list after explicit user approval.
pub const fn can_activate_transferred_account(status: InboundTransferStatus) -> bool {
    matches!(status, InboundTransferStatus::Approved)
}

pub fn transition_outbound_transfer(
    status: OutboundTransferStatus,
    event: OutboundTransferEvent,
) -> Result<OutboundTransferStatus, String> {
    if status.is_terminal() {
        return Err(format!(
            "Outbound transfer is already {}.",
            status.as_str()
        ));
    }
    match event {
        OutboundTransferEvent::Send => {
            if status != OutboundTransferStatus::Draft {
                return Err(format!("Cannot send from \"{}\".", status.as_str()));
            }
            Ok(OutboundTransferStatus::AwaitingRecipient)
        }
        OutboundTransferEvent::RecipientAccepted => {
            if status != OutboundTransferStatus::AwaitingRecipient {
                return Err(format!("Cannot accept from \"{}\".", status.as_str()));
            }
            Ok(OutboundTransferStatus::Accepted)
        }
        OutboundTransferEvent::RecipientDeclined => {
            if status != OutboundTransferStatus::AwaitingRecipient {
                return Err(format!("Cannot decline from \"{}\".", status.as_str()));
            }
            Ok(OutboundTransferStatus::Declined)
        }
        OutboundTransferEvent::StartTransfer => {
            if status != OutboundTransferStatus::Accepted {
                return Err("Recipient must accept before transfer starts.".to_string());
            }
            Ok(OutboundTransferStatus::Transferring)
        }
        OutboundTransferEvent::Complete => {
            if status != OutboundTransferStatus::Transferring {
                return Err(format!("Cannot complete from \"{}\".", status.as_str()));
            }
            Ok(OutboundTransferStatus::Completed)
        }
        OutboundTransferEvent::Cancel => {
            if !matches!(
                status,
                OutboundTransferStatus::Draft
                    | OutboundTransferStatus::AwaitingRecipient
                    | OutboundTransferStatus::Accepted
            ) {
                return Err(format!(
                    "Cannot cancel transfer once \"{}\".",
                    status.as_str()
                ));
            }
            Ok(OutboundTransferStatus::Cancelled)
        }
        OutboundTransferEvent::Expire => {
            if status != OutboundTransferStatus::AwaitingRecipient {
                return Err(format!(
                    "Cannot expire transfer from \"{}\".",
                    status.as_str()
                ));
            }
            Ok(OutboundTransferStatus::Expired)
        }
    }
}

pub fn transition_inbound_transfer(
    status: InboundTransferStatus,
    event: InboundTransferEvent,
) -> Result<InboundTransferStatus, String> {
    if status.is_terminal() {
        return Err(format!(
            "Incoming transfer is already {}.",
            status.as_str()
        ));
    }
    match event {
        InboundTransferEvent::Approve { user_confirmed } => {
            if status != InboundTransferStatus::PendingApproval {
                return Err(format!(
                    "Cannot approve incoming transfer from \"{}\".",
                    status.as_str()
                ));
            }
            if !user_confirmed {
                return Err(
                    "Explicit user confirmation is required to accept a transferred wallet."
                        .to_string(),
                );
            }
            Ok(InboundTransferStatus::Approved)
        }
        InboundTransferEvent::Decline => {
            if status != InboundTransferStatus::PendingApproval {
                return Err(format!(
                    "Cannot decline incoming transfer from \"{}\".",
                    status.as_str()
                ));
            }
            Ok(InboundTransferStatus::Declined)
        }
        InboundTransferEvent::StartImport => {
            if !can_activate_transferred_account(status) {
                return Err(
                    "Incoming transferred wallet must be explicitly approved before importing."
                        .to_string(),
                );
            }
            Ok(InboundTransferStatus::Importing)
        }
        InboundTransferEvent::CompleteImport => {
            if status != InboundTransferStatus::Importing {
                return Err(format!(
                    "Cannot complete import from \"{}\".",
                    status.as_str()
                ));
            }
            Ok(InboundTransferStatus::Active)
        }
        InboundTransferEvent::Expire => {
            if status != InboundTransferStatus::PendingApproval {
                return Err(format!(
                    "Cannot expire incoming transfer from \"{}\".",
                    status.as_str()
                ));
            }
            Ok(InboundTransferStatus::Expired)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutboundTransferContext {
    pub error: Option<String>,
}

/// `Statechart` / `HandCashChart` adapter for `OutboundTransferStatus`.
pub struct OutboundTransferMachine;

impl Statechart for OutboundTransferMachine {
    type State = OutboundTransferStatus;
    type Context = OutboundTransferContext;
    type Event = OutboundTransferEvent;
    type Input = ();

    const ID: &'static str = "outboundTransfer";

    fn initial(_input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(
            OutboundTransferStatus::Draft,
            OutboundTransferContext::default(),
        )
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

impl HandCashChart for OutboundTransferMachine {
    const MANIFEST_ID: &'static str = "outboundTransfer";
    const TOP_LEVEL_STATES: &'static [&'static str] = &[
        "draft",
        "awaitingRecipient",
        "accepted",
        "transferring",
        "completed",
        "declined",
        "cancelled",
        "expired",
    ];
    type Effect = ();

    fn is_done(state: &Self::State) -> bool {
        state.is_terminal()
    }

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        match transition_outbound_transfer(snapshot.value, event) {
            Ok(next) => (
                Snapshot::new(next, OutboundTransferContext { error: None }),
                Vec::new(),
            ),
            Err(err) => (
                Snapshot::new(snapshot.value, OutboundTransferContext { error: Some(err) }),
                Vec::new(),
            ),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboundTransferContext {
    pub error: Option<String>,
}

/// `Statechart` / `HandCashChart` adapter for `InboundTransferStatus`.
pub struct InboundTransferMachine;

impl Statechart for InboundTransferMachine {
    type State = InboundTransferStatus;
    type Context = InboundTransferContext;
    type Event = InboundTransferEvent;
    type Input = ();

    const ID: &'static str = "inboundTransfer";

    fn initial(_input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(
            InboundTransferStatus::PendingApproval,
            InboundTransferContext::default(),
        )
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

impl HandCashChart for InboundTransferMachine {
    const MANIFEST_ID: &'static str = "inboundTransfer";
    const TOP_LEVEL_STATES: &'static [&'static str] = &[
        "pendingApproval",
        "approved",
        "importing",
        "active",
        "declined",
        "expired",
    ];
    type Effect = ();

    fn is_done(state: &Self::State) -> bool {
        state.is_terminal()
    }

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        match transition_inbound_transfer(snapshot.value, event) {
            Ok(next) => (
                Snapshot::new(next, InboundTransferContext { error: None }),
                Vec::new(),
            ),
            Err(err) => (
                Snapshot::new(snapshot.value, InboundTransferContext { error: Some(err) }),
                Vec::new(),
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_rotation_happy_path_and_promotion_gate() {
        let s = VaultRotationState::initial();
        let s = transition_vault_rotation(
            &s,
            VaultRotationEvent::StartPreflight {
                old_identity_key: "02AAA".into(),
                new_identity_key: "02BBB".into(),
            },
        )
        .unwrap();
        assert_eq!(s.phase, VaultRotationPhase::Preflight);
        assert_eq!(s.old_identity_key.as_deref(), Some("02aaa"));
        assert_eq!(s.new_identity_key.as_deref(), Some("02bbb"));

        // Cannot freeze before target backup is confirmed.
        assert!(transition_vault_rotation(
            &s,
            VaultRotationEvent::FreezeAccounts {
                all_accounts_held_here: true
            }
        )
        .is_err());

        let s = transition_vault_rotation(
            &s,
            VaultRotationEvent::SetTargetBackedUp { confirmed: true },
        )
        .unwrap();
        assert_eq!(s.phase, VaultRotationPhase::TargetBackedUp);

        // Cannot freeze while an account is held on another device.
        assert!(transition_vault_rotation(
            &s,
            VaultRotationEvent::FreezeAccounts {
                all_accounts_held_here: false
            }
        )
        .is_err());

        let s = transition_vault_rotation(
            &s,
            VaultRotationEvent::FreezeAccounts {
                all_accounts_held_here: true
            },
        )
        .unwrap();
        let s = transition_vault_rotation(&s, VaultRotationEvent::StartSweep).unwrap();
        let s = transition_vault_rotation(&s, VaultRotationEvent::CompleteSweep).unwrap();
        let s = transition_vault_rotation(&s, VaultRotationEvent::CompleteMetadata).unwrap();
        let s = transition_vault_rotation(&s, VaultRotationEvent::CompleteIdentity).unwrap();
        assert_eq!(s.phase, VaultRotationPhase::Auditing);

        // Cannot promote before chain-confirmed audit.
        assert!(transition_vault_rotation(&s, VaultRotationEvent::Promote).is_err());
        assert!(transition_vault_rotation(
            &s,
            VaultRotationEvent::ConfirmAudit {
                all_sweeps_confirmed: false
            }
        )
        .is_err());

        let s = transition_vault_rotation(
            &s,
            VaultRotationEvent::ConfirmAudit {
                all_sweeps_confirmed: true
            },
        )
        .unwrap();
        let s = transition_vault_rotation(&s, VaultRotationEvent::Promote).unwrap();
        assert_eq!(s.phase, VaultRotationPhase::Promoted);
        assert!(s.is_terminal());
        assert!(transition_vault_rotation(&s, VaultRotationEvent::Abort { reason: None }).is_err());
    }

    #[test]
    fn pause_resume_and_abort_preserve_safety() {
        let s = VaultRotationState::initial();
        let s = transition_vault_rotation(
            &s,
            VaultRotationEvent::StartPreflight {
                old_identity_key: "02aaa".into(),
                new_identity_key: "02bbb".into(),
            },
        )
        .unwrap();
        let s = transition_vault_rotation(
            &s,
            VaultRotationEvent::Pause {
                reason: VaultRotationPauseReason::User,
                error: None,
            },
        )
        .unwrap();
        assert!(s.is_paused());
        assert!(transition_vault_rotation(
            &s,
            VaultRotationEvent::SetTargetBackedUp { confirmed: true }
        )
        .is_err());
        let s = transition_vault_rotation(&s, VaultRotationEvent::Resume).unwrap();
        assert!(!s.is_paused());
        let s = transition_vault_rotation(
            &s,
            VaultRotationEvent::Abort {
                reason: Some("cancelled".into()),
            },
        )
        .unwrap();
        assert_eq!(s.phase, VaultRotationPhase::Aborted);
    }

    #[test]
    fn inbound_transfer_requires_explicit_approval() {
        let st = InboundTransferStatus::PendingApproval;
        assert!(!can_activate_transferred_account(st));
        assert!(transition_inbound_transfer(st, InboundTransferEvent::StartImport).is_err());
        assert!(
            transition_inbound_transfer(
                st,
                InboundTransferEvent::Approve {
                    user_confirmed: false
                }
            )
            .is_err()
        );
        let st = transition_inbound_transfer(
            st,
            InboundTransferEvent::Approve {
                user_confirmed: true,
            },
        )
        .unwrap();
        assert!(can_activate_transferred_account(st));
        let st = transition_inbound_transfer(st, InboundTransferEvent::StartImport).unwrap();
        let st = transition_inbound_transfer(st, InboundTransferEvent::CompleteImport).unwrap();
        assert_eq!(st, InboundTransferStatus::Active);
        assert!(transition_inbound_transfer(st, InboundTransferEvent::Decline).is_err());
    }

    #[test]
    fn vault_rotation_machine_preserves_refusal_error_in_context() {
        let mut actor = crate::EffectActor::<VaultRotationMachine>::default();
        actor.send(VaultRotationEvent::StartPreflight {
            old_identity_key: "02aaa".into(),
            new_identity_key: "02bbb".into(),
        });
        assert_eq!(*actor.state(), VaultRotationPhase::Preflight);
        assert!(actor.context().error.is_none());
        actor.send(VaultRotationEvent::FreezeAccounts {
            all_accounts_held_here: true,
        });
        assert_eq!(*actor.state(), VaultRotationPhase::Preflight);
        assert!(actor.context().error.is_some());
    }

    #[test]
    fn outbound_transfer_machine_walks_happy_path_and_preserves_errors() {
        let mut actor = crate::EffectActor::<OutboundTransferMachine>::default();
        assert_eq!(actor.state_attr(), "draft");
        actor.send(OutboundTransferEvent::StartTransfer);
        assert_eq!(actor.state_attr(), "draft");
        assert!(actor.context().error.is_some());
        actor.send(OutboundTransferEvent::Send);
        assert_eq!(actor.state_attr(), "awaitingRecipient");
        assert!(actor.context().error.is_none());
        actor.send(OutboundTransferEvent::RecipientAccepted);
        actor.send(OutboundTransferEvent::StartTransfer);
        actor.send(OutboundTransferEvent::Complete);
        assert_eq!(actor.state_attr(), "completed");
        assert!(OutboundTransferMachine::is_done(actor.state()));
    }

    #[test]
    fn inbound_transfer_machine_enforces_explicit_approval_and_preserves_errors() {
        let mut actor = crate::EffectActor::<InboundTransferMachine>::default();
        assert_eq!(actor.state_attr(), "pendingApproval");
        actor.send(InboundTransferEvent::StartImport);
        assert_eq!(actor.state_attr(), "pendingApproval");
        assert!(actor.context().error.is_some());
        actor.send(InboundTransferEvent::Approve {
            user_confirmed: false,
        });
        assert_eq!(actor.state_attr(), "pendingApproval");
        assert!(actor.context().error.is_some());
        actor.send(InboundTransferEvent::Approve {
            user_confirmed: true,
        });
        assert_eq!(actor.state_attr(), "approved");
        assert!(actor.context().error.is_none());
        actor.send(InboundTransferEvent::StartImport);
        actor.send(InboundTransferEvent::CompleteImport);
        assert_eq!(actor.state_attr(), "active");
        assert!(InboundTransferMachine::is_done(actor.state()));
    }
}
