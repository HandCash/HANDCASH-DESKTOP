// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) + `aeon-primitives` (`Statechart`) projection
//! of the startup bootstrap screen (zero Dioxus, zero `VirtualDom`).

use crate::native_ui::{ActionRegistry, TreeAction};
use aeon_core::StateValue;
use aeon_native::{ImageAttr, NodeId, TreeBuilder};
use aeon_primitives::{Snapshot, Statechart};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapState {
    Loading,
    Ready,
    Failed,
}

impl BootstrapState {
    pub fn as_attr(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapContext {
    pub label: String,
    pub step: u8,
    pub total: u8,
    pub error: Option<String>,
}

impl Default for BootstrapContext {
    fn default() -> Self {
        Self {
            label: "Starting HandCash…".to_string(),
            step: 0,
            total: 3,
            error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapEvent {
    Progress {
        label: String,
        step: u8,
        total: u8,
    },
    Ready,
    Failed(String),
    Retry,
}

/// Closed `aeon-primitives` statechart for the startup bootstrap phase.
pub struct BootstrapMachine;

impl Statechart for BootstrapMachine {
    type State = BootstrapState;
    type Context = BootstrapContext;
    type Event = BootstrapEvent;
    type Input = ();

    const ID: &'static str = "handcash-bootstrap";

    fn initial(_input: Self::Input) -> Snapshot<Self::State, Self::Context> {
        Snapshot::new(BootstrapState::Loading, BootstrapContext::default())
    }

    fn transition(
        snapshot: &Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> Snapshot<Self::State, Self::Context> {
        let mut next_ctx = snapshot.context.clone();
        match (snapshot.value, event) {
            (BootstrapState::Loading, BootstrapEvent::Progress { label, step, total }) => {
                next_ctx.label = label;
                next_ctx.step = step;
                next_ctx.total = total;
                next_ctx.error = None;
                Snapshot::new(BootstrapState::Loading, next_ctx)
            }
            (BootstrapState::Loading, BootstrapEvent::Ready) => {
                next_ctx.step = next_ctx.total;
                next_ctx.error = None;
                Snapshot::new(BootstrapState::Ready, next_ctx)
            }
            (BootstrapState::Loading, BootstrapEvent::Failed(err)) => {
                next_ctx.error = Some(err);
                Snapshot::new(BootstrapState::Failed, next_ctx)
            }
            (BootstrapState::Failed, BootstrapEvent::Retry) => {
                next_ctx.label = "Starting HandCash…".to_string();
                next_ctx.step = 0;
                next_ctx.error = None;
                Snapshot::new(BootstrapState::Loading, next_ctx)
            }
            _ => snapshot.clone(),
        }
    }

    fn state_value(state: &Self::State) -> StateValue {
        StateValue::leaf(state.as_attr())
    }
}

/// Project the bootstrap loading or startup error screen directly into `AeonTree`.
pub fn project_bootstrap(
    builder: &mut TreeBuilder<'_>,
    shell_parent: NodeId,
    snap: &Snapshot<BootstrapState, BootstrapContext>,
    logo: Option<ImageAttr>,
    actions: &mut ActionRegistry,
) {
    let app_state = match snap.value {
        BootstrapState::Failed => "startup-error",
        _ => "bootstrapping",
    };
    builder
        .div(shell_parent)
        .class("app-shell")
        .attr("data-app-state", app_state)
        .children(|b, app_shell| {
            b.main(app_shell).class("stage stage-auth").children(|b, stage| {
                let scope = match snap.value {
                    BootstrapState::Failed => "auth-shell",
                    _ => "startup-loading",
                };
                b.div(stage)
                    .class("auth-shell")
                    .scope(scope)
                    .state(snap.value.as_attr())
                    .children(|b, auth_shell| {
                        crate::native_ui::auth::project_auth_backdrop(b, auth_shell, true);
                        b.div(auth_shell)
                            .class("auth-shell-content")
                            .inline_style("position:relative;z-index:2;display:flex;flex-direction:column;align-items:center;gap:16px;text-align:center;")
                            .children(|b, content| {
                                project_brand_header(b, content, logo);
                                match snap.value {
                                    BootstrapState::Failed => {
                                        let err = snap
                                            .context
                                            .error
                                            .as_deref()
                                            .unwrap_or("Unknown startup error");
                                        b.div(content)
                                            .class("auth-error startup-error-msg")
                                            .role("alert")
                                            .text(format!("Could not start HandCash: {err}"));
                                        let retry_id = b
                                            .button(content)
                                            .class("btn btn-primary")
                                            .clickable()
                                            .text("Retry")
                                            .finish();
                                        actions.on_click(retry_id, TreeAction::RetryBootstrap);
                                    }
                                    BootstrapState::Loading | BootstrapState::Ready => {
                                        let pct = if snap.context.total > 0 {
                                            ((snap.context.step as u32 * 100)
                                                / snap.context.total as u32)
                                                .min(100)
                                        } else {
                                            10
                                        };
                                        b.p(content)
                                            .class("startup-phase-label")
                                            .inline_style("margin:0;font-size:14px;opacity:0.85;")
                                            .text(snap.context.label.clone());
                                        b.div(content)
                                            .class("startup-progress-track")
                                            .role("progressbar")
                                            .attr("aria-valuenow", pct.to_string())
                                            .attr("aria-valuemin", "0")
                                            .attr("aria-valuemax", "100")
                                            .inline_style("width:200px;height:4px;border-radius:999px;background:rgba(128,128,128,0.22);overflow:hidden;")
                                            .children(|b, track| {
                                                b.div(track)
                                                    .class("startup-progress-fill")
                                                    .inline_style(format!(
                                                        "height:100%;width:{pct}%;background:var(--hc-accent, #22c55e);border-radius:999px;"
                                                    ));
                                            });
                                    }
                                }
                            });
                    });
            });
        });
}

pub fn project_brand_header(
    builder: &mut TreeBuilder<'_>,
    parent: NodeId,
    logo: Option<ImageAttr>,
) {
    builder
        .div(parent)
        .class("brand-lockup")
        .inline_style("display:flex;align-items:center;justify-content:center;align-self:center;width:100%;gap:10px;")
        .children(|b, lockup| {
            if let Some(img) = logo {
                b.img(lockup)
                    .class("brand-logo-img")
                    .attr("alt", "HandCash")
                    .inline_style("width:36px;height:36px;border-radius:9px;")
                    .image(img);
            }
            b.span(lockup).class("brand-name").text("HANDCASH");
        });
}
