// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) + `aeon-primitives` (`Statechart`) port of the
//! startup bootstrap screen (`startup.rs`) — zero Dioxus, zero `VirtualDom`.

use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use crate::native_ui::{NativeTreeSession, TreeBuilder};
use crate::theme::{cached_theme_override_css, read_resolved_theme};
use aeon_core::StateValue;
use aeon_native::NodeId;
use aeon_primitives::{Snapshot, Statechart};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapState {
    Loading,
    Ready,
    Failed,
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
                Snapshot::new(BootstrapState::Loading, BootstrapContext::default())
            }
            _ => snapshot.clone(),
        }
    }

    fn state_value(state: &Self::State) -> StateValue {
        match state {
            BootstrapState::Loading => StateValue::leaf("loading"),
            BootstrapState::Ready => StateValue::leaf("ready"),
            BootstrapState::Failed => StateValue::leaf("failed"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapAction {
    Retry,
}

/// Project a [`BootstrapMachine`] snapshot directly into an [`aeon_native::AeonTree`].
pub fn render_bootstrap_tree(
    b: &mut TreeBuilder<'_, BootstrapAction>,
    root: NodeId,
    snapshot: &Snapshot<BootstrapState, BootstrapContext>,
) {
    let resolved = read_resolved_theme();
    let theme_override_css = cached_theme_override_css(&resolved);
    let scoped_sheets: &str = &SCOPED_SHEETS;
    let mode_str = resolved.mode.as_str();

    b.div(root)
        .attr("data-aeon-theme", "carbon")
        .attr("data-aeon-mode", mode_str)
        .children(|b, provider| {
            b.style_sheet(provider, scoped_sheets);
            b.style_sheet(provider, theme_override_css);
            b.div(provider)
                .class(ROOT_CLASSES)
                .attr("data-hc", "")
                .attr("data-aeon-mode", mode_str)
                .attr("data-aeon-platform", PLATFORM)
                .children(|b, hc_root| {
                    let app_state = match snapshot.value {
                        BootstrapState::Loading => "bootstrapping",
                        BootstrapState::Ready => "ready",
                        BootstrapState::Failed => "startup-error",
                    };
                    b.div(hc_root)
                        .class("app-shell")
                        .scope("app-shell")
                        .part("root")
                        .attr("data-app-state", app_state)
                        .children(|b, shell| {
                            b.div(shell)
                                .class("stage stage-auth")
                                .part("content")
                                .children(|b, stage| match snapshot.value {
                                    BootstrapState::Failed => {
                                        let err = snapshot
                                            .context
                                            .error
                                            .as_deref()
                                            .unwrap_or("Unknown startup error");
                                        b.div(stage)
                                            .class("auth-shell")
                                            .scope("auth-shell")
                                            .state("failed")
                                            .children(|b, auth| {
                                                b.div(auth)
                                                    .class("auth-shell-content")
                                                    .inline_style("display:flex;flex-direction:column;align-items:center;gap:16px;text-align:center;")
                                                    .children(|b, content| {
                                                        b.h1(content)
                                                            .id("startup-brand")
                                                            .class("brand-wordmark")
                                                            .text("HandCash")
                                                            .finish();
                                                        b.p(content)
                                                            .id("startup-error-msg")
                                                            .class("startup-error-msg")
                                                            .text(format!("Could not start HandCash: {err}"))
                                                            .finish();
                                                        b.button(content)
                                                            .id("startup-retry-btn")
                                                            .class("hc-btn hc-btn-primary")
                                                            .inline_style("padding:10px 18px;border-radius:10px;")
                                                            .on_click(BootstrapAction::Retry)
                                                            .text("Retry")
                                                            .finish();
                                                    })
                                                    .finish();
                                            })
                                            .finish();
                                    }
                                    BootstrapState::Loading | BootstrapState::Ready => {
                                        let pct = if snapshot.context.total > 0 {
                                            ((snapshot.context.step as u32 * 100)
                                                / snapshot.context.total as u32)
                                                .min(100)
                                        } else {
                                            10
                                        };
                                        b.div(stage)
                                            .class("auth-shell")
                                            .scope("startup-loading")
                                            .state(BootstrapMachine::state_attr(&snapshot.value))
                                            .children(|b, auth| {
                                                b.div(auth)
                                                    .class("auth-shell-content")
                                                    .inline_style("display:flex;flex-direction:column;align-items:center;gap:16px;text-align:center;")
                                                    .children(|b, content| {
                                                        b.h1(content)
                                                            .id("startup-brand")
                                                            .class("brand-wordmark")
                                                            .text("HandCash")
                                                            .finish();
                                                        b.p(content)
                                                            .id("startup-phase-label")
                                                            .class("startup-phase-label")
                                                            .inline_style("margin:0;font-size:14px;opacity:0.85;")
                                                            .text(snapshot.context.label.clone())
                                                            .finish();
                                                        b.div(content)
                                                            .id("startup-progress-track")
                                                            .class("startup-progress-track")
                                                            .role("progressbar")
                                                            .attr("aria-valuenow", pct.to_string())
                                                            .attr("aria-valuemin", "0")
                                                            .attr("aria-valuemax", "100")
                                                            .inline_style("width:200px;height:4px;border-radius:999px;background:rgba(128,128,128,0.22);overflow:hidden;")
                                                            .children(|b, track| {
                                                                b.div(track)
                                                                    .id("startup-progress-fill")
                                                                    .class("startup-progress-fill")
                                                                    .inline_style(format!(
                                                                        "height:100%;width:{pct}%;background:var(--hc-accent, #22c55e);border-radius:999px;"
                                                                    ))
                                                                    .finish();
                                                            })
                                                            .finish();
                                                    })
                                                    .finish();
                                            })
                                            .finish();
                                    }
                                })
                                .finish();
                        })
                        .finish();
                })
                .finish();
        })
        .finish();
}

/// Convenience helper to project and lay out the bootstrap screen into a session.
pub fn project_bootstrap(
    session: &mut NativeTreeSession<BootstrapAction>,
    snapshot: &Snapshot<BootstrapState, BootstrapContext>,
) {
    session.rebuild(|b, root| render_bootstrap_tree(b, root, snapshot));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_ui::MachineHost;

    #[test]
    fn bootstrap_machine_tracks_progress_and_suppresses_noops() {
        let mut host = MachineHost::<BootstrapMachine>::default();
        assert_eq!(*host.state(), BootstrapState::Loading);
        assert_eq!(host.state_attr(), "loading");

        // Retry in Loading state is a no-op and must not dirty the tree.
        assert!(!host.send(BootstrapEvent::Retry));

        assert!(host.send(BootstrapEvent::Progress {
            label: "Opening vault…".into(),
            step: 2,
            total: 3,
        }));
        assert_eq!(host.context().step, 2);
        assert!(host.send(BootstrapEvent::Failed("disk full".into())));
        assert_eq!(*host.state(), BootstrapState::Failed);
        assert_eq!(host.state_attr(), "failed");
        assert!(host.send(BootstrapEvent::Retry));
        assert_eq!(*host.state(), BootstrapState::Loading);
    }

    #[test]
    fn bootstrap_pure_aeon_tree_lays_out_and_hover_skips_relayout() {
        let mut host = MachineHost::<BootstrapMachine>::default();
        host.send(BootstrapEvent::Progress {
            label: "Starting bridge…".into(),
            step: 2,
            total: 4,
        });

        let mut session = NativeTreeSession::<BootstrapAction>::new(1120.0, 760.0);
        project_bootstrap(&mut session, host.snapshot());
        session.paint();

        let track = session
            .layout_of_id("startup-progress-track")
            .expect("progress track laid out");
        assert!((track.abs_rect.width - 200.0).abs() < 1.0, "track width={}", track.abs_rect.width);
        assert!((track.abs_rect.height - 4.0).abs() < 1.0, "track height={}", track.abs_rect.height);

        let fill = session
            .layout_of_id("startup-progress-fill")
            .expect("progress fill laid out");
        assert!((fill.abs_rect.width - 100.0).abs() < 1.5, "50% fill width={}", fill.abs_rect.width);

        // Hovering must NOT set dirty_layout (eliminating hover relayout stalls).
        assert!(!session.tree.dirty_layout);
        let _ = session.dispatch_hover_paint_only(
            track.abs_rect.x + 10.0,
            track.abs_rect.y + 2.0,
        );
        assert!(!session.tree.dirty_layout, "hover must stay paint-only");
    }

    #[test]
    fn bootstrap_error_screen_dispatches_retry_click_without_dioxus() {
        let mut host = MachineHost::<BootstrapMachine>::default();
        host.send(BootstrapEvent::Failed("vault locked".into()));

        let mut session = NativeTreeSession::<BootstrapAction>::new(1120.0, 760.0);
        project_bootstrap(&mut session, host.snapshot());

        let btn = session
            .layout_of_id("startup-retry-btn")
            .expect("retry button laid out");
        assert!(btn.abs_rect.width > 20.0 && btn.abs_rect.height > 15.0);

        let cx = btn.abs_rect.x + btn.abs_rect.width * 0.5;
        let cy = btn.abs_rect.y + btn.abs_rect.height * 0.5;
        assert_eq!(session.dispatch_click(cx, cy), Some(BootstrapAction::Retry));
    }
}
