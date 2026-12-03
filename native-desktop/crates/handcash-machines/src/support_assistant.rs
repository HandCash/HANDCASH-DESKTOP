// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Local Support & Troubleshooting Assistant statechart for HandCash Desktop.
//!
//! Pure chart with closed hierarchical states (`browsingFaq`, `viewingTopic`,
//! `diagnostics.{idle,running,error}`) and declarative `Effect::CollectDiagnostics`.

use crate::{HandCashChart, Snapshot, StateValue, Statechart};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SupportTab {
    #[default]
    Faq,
    Diagnostics,
}

impl SupportTab {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Faq => "faq",
            Self::Diagnostics => "diagnostics",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SupportCategory {
    #[default]
    All,
    WalletLayers,
    SyncAndHistory,
    MultiDevice,
    Brc100Bridge,
    ItemsAndTokens,
    Recovery,
}

impl SupportCategory {
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::WalletLayers,
        Self::SyncAndHistory,
        Self::MultiDevice,
        Self::Brc100Bridge,
        Self::ItemsAndTokens,
        Self::Recovery,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::WalletLayers => "wallet-layers",
            Self::SyncAndHistory => "sync-history",
            Self::MultiDevice => "multi-device",
            Self::Brc100Bridge => "brc100-bridge",
            Self::ItemsAndTokens => "items-tokens",
            Self::Recovery => "recovery",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::WalletLayers => "Wallet layers",
            Self::SyncAndHistory => "Sync & history",
            Self::MultiDevice => "Multi-device",
            Self::Brc100Bridge => "BRC-100 bridge",
            Self::ItemsAndTokens => "Items & tokens",
            Self::Recovery => "Recovery",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticsPhase {
    Idle,
    Running,
    Error,
}

impl DiagnosticsPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupportAssistantState {
    BrowsingFaq,
    ViewingTopic,
    Diagnostics(DiagnosticsPhase),
}

impl SupportAssistantState {
    pub const fn active_tab(self) -> SupportTab {
        match self {
            Self::BrowsingFaq | Self::ViewingTopic => SupportTab::Faq,
            Self::Diagnostics(_) => SupportTab::Diagnostics,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SupportAssistantInput {
    pub initial_tab: SupportTab,
    pub initial_topic_id: Option<String>,
    pub initial_query: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SupportAssistantContext {
    pub query: String,
    pub category: SupportCategory,
    pub selected_topic_id: Option<String>,
    pub last_run_at_ms: Option<i64>,
    pub error: Option<String>,
    pub run_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SupportAssistantEvent {
    SelectTab(SupportTab),
    SetQuery(String),
    ClearQuery,
    SelectCategory(SupportCategory),
    OpenTopic(String),
    CloseTopic,
    RunDiagnostics,
    DiagnosticsSucceeded { at_ms: i64 },
    DiagnosticsFailed { error: String },
    Reset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SupportAssistantEffect {
    /// Refresh read-only local diagnostics and dependency health probes.
    CollectDiagnostics,
}

pub struct SupportAssistantMachine;

impl Statechart for SupportAssistantMachine {
    type State = SupportAssistantState;
    type Context = SupportAssistantContext;
    type Event = SupportAssistantEvent;
    type Input = SupportAssistantInput;

    const ID: &'static str = "supportAssistant";

    fn initial(input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        let query = input.initial_query.unwrap_or_default();
        let topic = input
            .initial_topic_id
            .filter(|s| !s.trim().is_empty());
        let state = match input.initial_tab {
            SupportTab::Diagnostics => SupportAssistantState::Diagnostics(DiagnosticsPhase::Idle),
            SupportTab::Faq => {
                if topic.is_some() {
                    SupportAssistantState::ViewingTopic
                } else {
                    SupportAssistantState::BrowsingFaq
                }
            }
        };
        Snapshot::new(
            state,
            SupportAssistantContext {
                query,
                category: SupportCategory::All,
                selected_topic_id: topic,
                last_run_at_ms: None,
                error: None,
                run_count: 0,
            },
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
            SupportAssistantState::BrowsingFaq => StateValue::leaf("browsingFaq"),
            SupportAssistantState::ViewingTopic => StateValue::leaf("viewingTopic"),
            SupportAssistantState::Diagnostics(phase) => {
                StateValue::compound("diagnostics", StateValue::leaf(phase.as_str()))
            }
        }
    }
}

impl HandCashChart for SupportAssistantMachine {
    const MANIFEST_ID: &'static str = "supportAssistant";
    const TOP_LEVEL_STATES: &'static [&'static str] =
        &["browsingFaq", "viewingTopic", "diagnostics"];
    type Effect = SupportAssistantEffect;

    fn step(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> (Snapshot<Self::State, Self::Context>, Vec<Self::Effect>) {
        let mut ctx = snapshot.context.clone();
        let mut effects = Vec::new();
        let next = match (snapshot.value, event) {
            (_, SupportAssistantEvent::Reset) => {
                ctx = SupportAssistantContext::default();
                SupportAssistantState::BrowsingFaq
            }
            (_, SupportAssistantEvent::SelectTab(SupportTab::Faq)) => {
                if ctx.selected_topic_id.is_some() {
                    SupportAssistantState::ViewingTopic
                } else {
                    SupportAssistantState::BrowsingFaq
                }
            }
            (
                SupportAssistantState::Diagnostics(DiagnosticsPhase::Running),
                SupportAssistantEvent::SelectTab(SupportTab::Diagnostics),
            ) => SupportAssistantState::Diagnostics(DiagnosticsPhase::Running),
            (_, SupportAssistantEvent::SelectTab(SupportTab::Diagnostics)) => {
                if ctx.error.is_some() {
                    SupportAssistantState::Diagnostics(DiagnosticsPhase::Error)
                } else {
                    SupportAssistantState::Diagnostics(DiagnosticsPhase::Idle)
                }
            }
            (_, SupportAssistantEvent::SetQuery(query)) => {
                ctx.query = query;
                ctx.selected_topic_id = None;
                SupportAssistantState::BrowsingFaq
            }
            (_, SupportAssistantEvent::ClearQuery) => {
                ctx.query.clear();
                ctx.selected_topic_id = None;
                SupportAssistantState::BrowsingFaq
            }
            (_, SupportAssistantEvent::SelectCategory(cat)) => {
                ctx.category = cat;
                ctx.selected_topic_id = None;
                SupportAssistantState::BrowsingFaq
            }
            (_, SupportAssistantEvent::OpenTopic(topic_id)) => {
                let trimmed = topic_id.trim();
                if trimmed.is_empty() {
                    return (snapshot.clone(), Vec::new());
                }
                ctx.selected_topic_id = Some(trimmed.to_string());
                SupportAssistantState::ViewingTopic
            }
            (SupportAssistantState::ViewingTopic, SupportAssistantEvent::CloseTopic) => {
                ctx.selected_topic_id = None;
                SupportAssistantState::BrowsingFaq
            }
            (
                SupportAssistantState::Diagnostics(DiagnosticsPhase::Running),
                SupportAssistantEvent::RunDiagnostics,
            ) => {
                return (snapshot.clone(), Vec::new());
            }
            (_, SupportAssistantEvent::RunDiagnostics) => {
                ctx.error = None;
                effects.push(SupportAssistantEffect::CollectDiagnostics);
                SupportAssistantState::Diagnostics(DiagnosticsPhase::Running)
            }
            (
                SupportAssistantState::Diagnostics(DiagnosticsPhase::Running),
                SupportAssistantEvent::DiagnosticsSucceeded { at_ms },
            ) => {
                ctx.last_run_at_ms = Some(at_ms);
                ctx.error = None;
                ctx.run_count = ctx.run_count.saturating_add(1);
                SupportAssistantState::Diagnostics(DiagnosticsPhase::Idle)
            }
            (
                SupportAssistantState::Diagnostics(DiagnosticsPhase::Running),
                SupportAssistantEvent::DiagnosticsFailed { error },
            ) => {
                ctx.error = Some(error);
                SupportAssistantState::Diagnostics(DiagnosticsPhase::Error)
            }
            _ => return (snapshot.clone(), Vec::new()),
        };
        (Snapshot::new(next, ctx), effects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectActor;

    #[test]
    fn browses_faq_opens_topic_and_closes_back() {
        let mut actor = EffectActor::<SupportAssistantMachine>::default();
        assert_eq!(*actor.state(), SupportAssistantState::BrowsingFaq);
        assert_eq!(actor.state_attr(), "browsingFaq");

        actor.send(SupportAssistantEvent::SetQuery("brc-39".into()));
        assert_eq!(actor.context().query, "brc-39");
        assert_eq!(*actor.state(), SupportAssistantState::BrowsingFaq);

        actor.send(SupportAssistantEvent::OpenTopic("refresh-vs-history".into()));
        assert_eq!(*actor.state(), SupportAssistantState::ViewingTopic);
        assert_eq!(actor.state_attr(), "viewingTopic");
        assert_eq!(
            actor.context().selected_topic_id.as_deref(),
            Some("refresh-vs-history")
        );

        actor.send(SupportAssistantEvent::CloseTopic);
        assert_eq!(*actor.state(), SupportAssistantState::BrowsingFaq);
        assert_eq!(actor.context().selected_topic_id, None);
        assert_eq!(actor.context().query, "brc-39");
    }

    #[test]
    fn diagnostics_lifecycle_emits_collect_effect_and_guards_reentry() {
        let mut actor = EffectActor::<SupportAssistantMachine>::default();
        actor.send(SupportAssistantEvent::RunDiagnostics);
        assert_eq!(
            *actor.state(),
            SupportAssistantState::Diagnostics(DiagnosticsPhase::Running)
        );
        assert_eq!(actor.state_attr(), "diagnostics:running");
        assert_eq!(
            actor.take_effects(),
            vec![SupportAssistantEffect::CollectDiagnostics]
        );

        // Re-entrant RunDiagnostics is ignored while running.
        actor.send(SupportAssistantEvent::RunDiagnostics);
        assert!(actor.take_effects().is_empty());

        actor.send(SupportAssistantEvent::DiagnosticsSucceeded { at_ms: 1_700_000_000_000 });
        assert_eq!(
            *actor.state(),
            SupportAssistantState::Diagnostics(DiagnosticsPhase::Idle)
        );
        assert_eq!(actor.state_attr(), "diagnostics:idle");
        assert_eq!(actor.context().last_run_at_ms, Some(1_700_000_000_000));
        assert_eq!(actor.context().run_count, 1);
    }

    #[test]
    fn diagnostics_failure_records_error_and_allows_retry() {
        let mut actor = EffectActor::<SupportAssistantMachine>::default();
        actor.send(SupportAssistantEvent::RunDiagnostics);
        actor.take_effects();
        actor.send(SupportAssistantEvent::DiagnosticsFailed {
            error: "probe timeout".into(),
        });
        assert_eq!(
            *actor.state(),
            SupportAssistantState::Diagnostics(DiagnosticsPhase::Error)
        );
        assert_eq!(actor.state_attr(), "diagnostics:error");
        assert_eq!(actor.context().error.as_deref(), Some("probe timeout"));

        actor.send(SupportAssistantEvent::RunDiagnostics);
        assert_eq!(
            *actor.state(),
            SupportAssistantState::Diagnostics(DiagnosticsPhase::Running)
        );
        assert_eq!(actor.context().error, None);
        assert_eq!(
            actor.take_effects(),
            vec![SupportAssistantEffect::CollectDiagnostics]
        );
    }

    #[test]
    fn category_and_clear_query_return_to_faq_list() {
        let mut actor = EffectActor::<SupportAssistantMachine>::default();
        actor.send(SupportAssistantEvent::OpenTopic("brc100-app-not-connecting".into()));
        assert_eq!(*actor.state(), SupportAssistantState::ViewingTopic);

        actor.send(SupportAssistantEvent::SelectCategory(SupportCategory::Brc100Bridge));
        assert_eq!(*actor.state(), SupportAssistantState::BrowsingFaq);
        assert_eq!(actor.context().category, SupportCategory::Brc100Bridge);
        assert_eq!(actor.context().selected_topic_id, None);

        actor.send(SupportAssistantEvent::SetQuery("bridge".into()));
        actor.send(SupportAssistantEvent::ClearQuery);
        assert_eq!(actor.context().query, "");
    }
}
