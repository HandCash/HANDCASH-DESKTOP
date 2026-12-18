// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Off-thread startup bootstrapper for `handcash-aeon`: paints an Aeon loading
//! screen on frame 1 while durable storage, WalletEngine, and the local BRC-100
//! bridge initialize on a background thread with real phase progress events.

use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use crate::state::AppServices;
use crate::theme::{cached_theme_override_css, read_resolved_theme, HandCashThemeProvider};
use crate::ui::{BrandLogo, HandCashApp};
use aeon_ui::aeon_primitives::AsideState;
use aeon_ui::app_shell;
use dioxus::prelude::*;
use std::sync::Arc;

/// Real startup initialization phase emitted by the background loader thread.
#[derive(Clone)]
pub enum StartupPhase {
    Loading {
        label: &'static str,
        step: u8,
        total: u8,
    },
    Ready(Arc<AppServices>),
    Failed(String),
}

/// Shared watch receiver passed as root context to [`HandCashBootstrapApp`] so the
/// Aeon window paints its loading screen immediately before services initialize.
#[derive(Clone)]
pub struct StartupHandle {
    pub rx: tokio::sync::watch::Receiver<StartupPhase>,
}

#[component]
fn BootstrapReady() -> Element {
    let handle = use_context::<StartupHandle>();
    let services = match handle.rx.borrow().clone() {
        StartupPhase::Ready(svc) => svc,
        _ => unreachable!("BootstrapReady rendered only in Ready phase"),
    };
    use_context_provider(|| services);
    rsx! { HandCashApp {} }
}

/// Root component for `handcash-aeon`: paints an Aeon loading screen on frame 1
/// while durable storage, WalletEngine, and the local BRC-100 bridge initialize
/// off the UI thread, then hands off directly to [`HandCashApp`].
#[component]
pub fn HandCashBootstrapApp() -> Element {
    let handle = use_context::<StartupHandle>();
    let mut phase = use_signal(|| handle.rx.borrow().clone());

    {
        let rx_outer = handle.rx.clone();
        use_future(move || {
            let mut rx = rx_outer.clone();
            async move {
                while rx.changed().await.is_ok() {
                    let next = rx.borrow().clone();
                    let done = matches!(next, StartupPhase::Ready(_) | StartupPhase::Failed(_));
                    phase.set(next);
                    if done {
                        break;
                    }
                }
            }
        });
    }

    let current = phase.read().clone();
    match current {
        StartupPhase::Ready(_) => rsx! {
            BootstrapReady {}
        },
        StartupPhase::Failed(err) => {
            let resolved = read_resolved_theme();
            let theme_override_css = cached_theme_override_css(&resolved);
            rsx! {
                HandCashThemeProvider {
                    mode: resolved.mode,
                    if !cfg!(feature = "desktop") {
                        style { "{SCOPED_SHEETS.as_str()}" }
                    }
                    style { "{theme_override_css}" }
                    div {
                        class: ROOT_CLASSES,
                        "data-hc": "",
                        "data-aeon-mode": resolved.mode.as_str(),
                        "data-aeon-platform": PLATFORM,
                        "data-omarchy-theme": resolved.omarchy_name.as_deref(),
                        app_shell::Root {
                            aside: AsideState::Collapsed,
                            dock_visible: false,
                            observe_layout_mode: false,
                            class: "app-shell",
                            "data-app-state": "startup-error",
                            app_shell::Content { class: "stage stage-auth",
                                div { class: "auth-shell", "data-aeon-scope": "auth-shell",
                                    div { class: "auth-shell-content",
                                        BrandLogo { size: 40, show_wordmark: true }
                                        p { class: "startup-error-msg", "Could not start HandCash: {err}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        StartupPhase::Loading { label, step, total } => {
            let resolved = read_resolved_theme();
            let theme_override_css = cached_theme_override_css(&resolved);
            let pct = if total > 0 {
                ((step as u32 * 100) / total as u32).min(100)
            } else {
                10
            };
            rsx! {
                HandCashThemeProvider {
                    mode: resolved.mode,
                    if !cfg!(feature = "desktop") {
                        style { "{SCOPED_SHEETS.as_str()}" }
                    }
                    style { "{theme_override_css}" }
                    div {
                        class: ROOT_CLASSES,
                        "data-hc": "",
                        "data-aeon-mode": resolved.mode.as_str(),
                        "data-aeon-platform": PLATFORM,
                        "data-omarchy-theme": resolved.omarchy_name.as_deref(),
                        app_shell::Root {
                            aside: AsideState::Collapsed,
                            dock_visible: false,
                            observe_layout_mode: false,
                            class: "app-shell",
                            "data-app-state": "bootstrapping",
                            app_shell::Content { class: "stage stage-auth",
                                div {
                                    class: "auth-shell",
                                    "data-aeon-scope": "startup-loading",
                                    "data-aeon-state": "loading",
                                    div {
                                        class: "auth-shell-content",
                                        style: "display:flex;flex-direction:column;align-items:center;gap:16px;text-align:center;",
                                        BrandLogo { size: 40, show_wordmark: true }
                                        p {
                                            class: "startup-phase-label",
                                            style: "margin:0;font-size:14px;opacity:0.85;",
                                            "{label}"
                                        }
                                        div {
                                            class: "startup-progress-track",
                                            role: "progressbar",
                                            aria_valuenow: "{pct}",
                                            aria_valuemin: "0",
                                            aria_valuemax: "100",
                                            style: "width:200px;height:4px;border-radius:999px;background:rgba(128,128,128,0.22);overflow:hidden;",
                                            div {
                                                class: "startup-progress-fill",
                                                style: "height:100%;width:{pct}%;background:var(--hc-accent, #22c55e);border-radius:999px;",
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
