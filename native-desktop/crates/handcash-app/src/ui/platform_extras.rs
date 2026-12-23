// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Phase 10 Platform Extras.
//! 1:1 port of:
//! - `src/components/UpdatePrompt.tsx`
//! - `src/components/ScreenshotToast.tsx`
//! - `src/components/calls/CallDock.tsx`

use aeon_dioxus::use_aeon_machine;
use aeon_ui::{button, dialog, prompt, toast};
use dioxus::prelude::*;
use handcash_machines::call::CallMachine;
use handcash_machines::call_view::CallViewMachine;
use handcash_machines::update::{
    update_state_attr, UpdateEvent, UpdateMachine, UpdateMode, UpdatePhase, UpdateStatus,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateToastCopy {
    pub title: String,
    pub body: String,
    pub action: Option<&'static str>,
    pub dismissable: bool,
    pub sticky: bool,
}

/// 1:1 port of `toastCopy` in `src/components/UpdatePrompt.tsx`.
pub fn update_toast_copy(
    phase: &str,
    version: Option<&str>,
    percent: Option<u8>,
    error: Option<&str>,
    from_check: bool,
    sideload_manual: bool,
    product_name: &str,
) -> Option<UpdateToastCopy> {
    let product_with_ver = match version {
        Some(v) if !v.is_empty() => format!("{product_name} {v}"),
        _ => product_name.to_string(),
    };
    match phase {
        "ready" => Some(UpdateToastCopy {
            title: "Update ready".to_string(),
            body: format!("{product_with_ver} is ready to install."),
            action: Some("restart"),
            dismissable: true,
            sticky: true,
        }),
        "installing" => Some(UpdateToastCopy {
            title: "Installing update…".to_string(),
            body: format!("Restarting {product_with_ver}…"),
            action: None,
            dismissable: false,
            sticky: true,
        }),
        "downloading" => Some(UpdateToastCopy {
            title: if sideload_manual {
                "Opening installer…".to_string()
            } else {
                "Downloading update…".to_string()
            },
            body: if sideload_manual {
                format!("{product_with_ver} — follow the download prompt to install.")
            } else {
                format!("{} — {}%", version.filter(|v| !v.is_empty()).unwrap_or("Update"), percent.unwrap_or(0))
            },
            action: None,
            dismissable: false,
            sticky: true,
        }),
        "available" => Some(UpdateToastCopy {
            title: "Update available".to_string(),
            body: if sideload_manual {
                error
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{product_with_ver} is ready. Download and install the new build."))
            } else {
                format!("{product_with_ver} is available.")
            },
            action: Some("download"),
            dismissable: true,
            sticky: true,
        }),
        "checking" => Some(UpdateToastCopy {
            title: "Checking for updates…".to_string(),
            body: "Looking for a newer HandCash Desktop build.".to_string(),
            action: None,
            dismissable: false,
            sticky: true,
        }),
        "error" => Some(UpdateToastCopy {
            title: "Update check failed".to_string(),
            body: error
                .unwrap_or("Something went wrong while checking for updates.")
                .to_string(),
            action: None,
            dismissable: true,
            sticky: false,
        }),
        "not-available" if from_check => Some(UpdateToastCopy {
            title: "Updater unavailable in this beta build".to_string(),
            body: error
                .map(str::to_string)
                .unwrap_or_else(|| {
                    "Signed update manifests are not yet published for this beta build."
                        .to_string()
                }),
            action: None,
            dismissable: true,
            sticky: false,
        }),
        _ => None,
    }
}

/// 1:1 port of `src/components/UpdatePrompt.tsx`.
#[component]
pub fn UpdatePrompt(
    #[props(default = "idle".to_string())] phase: String,
    #[props(default = "default".to_string())] mode: String,
    #[props(default)] available_version: Option<String>,
    #[props(default)] percent: Option<u8>,
    #[props(default)] error: Option<String>,
    #[props(default)] can_install: bool,
    #[props(default)] prompt_open: bool,
    #[props(default)] from_check: bool,
    #[props(default)] sideload_manual: bool,
    #[props(default)] on_download: Option<EventHandler<()>>,
    #[props(default)] on_install: Option<EventHandler<()>>,
    #[props(default)] on_dismiss: Option<EventHandler<()>>,
) -> Element {
    let update_chart = use_aeon_machine::<UpdateMachine>();
    let dismiss_key = available_version
        .clone()
        .unwrap_or_else(|| phase.clone());
    let sync_phase = phase.clone();
    let sync_mode = mode.clone();
    let sync_ver = available_version.clone().or_else(|| Some(dismiss_key.clone()));
    let sync_err = error.clone();
    use_effect(move || {
        update_chart.send(UpdateEvent::Sync {
            status: UpdateStatus {
                phase: UpdatePhase::parse(&sync_phase),
                mode: UpdateMode::parse(&sync_mode),
                current_version: crate::state::APP_VERSION.to_string(),
                available_version: sync_ver.clone(),
                percent: percent.map(i32::from),
                error: sync_err.clone(),
                can_install,
            },
        });
    });
    let chart_ctx = update_chart.context();
    let chart_state = update_chart.state();
    let scope_state_attr = update_state_attr(chart_state, &chart_ctx);
    let is_dismissed = chart_ctx
        .prompt_dismissed_version
        .as_deref()
        == Some(dismiss_key.as_str());
    let copy = update_toast_copy(
        &phase,
        available_version.as_deref(),
        percent,
        error.as_deref(),
        from_check,
        sideload_manual,
        "HandCash Desktop",
    );
    rsx! {
        div { "data-aeon-scope": "app-update", "data-aeon-state": "{scope_state_attr}",
            if !is_dismissed {
                if let Some(c) = copy {
                    toast::Viewport {
                        placement: toast::ToastPlacement::BottomEnd,
                        class: "aeonToast__viewport update-toast-viewport",
                        "data-aeon-state": "active",
                        div {
                            class: "aeonToast__root update-toast",
                            role: "status",
                            aria_live: "polite",
                            "data-aeon-scope": "toast",
                            "data-aeon-part": "root",
                            "data-aeon-state": "{phase}",
                            p { class: "aeonToast__title", "data-aeon-scope": "toast", "data-aeon-part": "title", "{c.title}" }
                            p { class: "aeonToast__description", "data-aeon-scope": "toast", "data-aeon-part": "description", "{c.body}" }
                            if let Some(act) = c.action {
                                div { class: "update-toast-actions",
                                    if act == "download" {
                                        button::Root {
                                            variant: button::ButtonVariant::Solid,
                                            class: "btn btn-primary",
                                            onclick: move |_| { crate::sound::click();
                                                update_chart.send(UpdateEvent::Download);
                                                if let Some(cb) = on_download { cb.call(()); }
                                            },
                                            button::Label { if sideload_manual { "Get update" } else { "Update" } }
                                        }
                                    } else if act == "restart" {
                                        button::Root {
                                            variant: button::ButtonVariant::Solid,
                                            class: "btn btn-primary",
                                            onclick: move |_| { crate::sound::click();
                                                update_chart.send(UpdateEvent::Install);
                                                if let Some(cb) = on_install { cb.call(()); }
                                            },
                                            button::Label { "Restart to Update" }
                                        }
                                    }
                                }
                            }
                            if c.dismissable {
                                button {
                                    r#type: "button",
                                    class: "aeonToast__closeTrigger",
                                    "data-aeon-scope": "toast",
                                    "data-aeon-part": "closeTrigger",
                                    aria_label: "Dismiss",
                                    onclick: move |_| { crate::sound::click();
                                        update_chart.send(UpdateEvent::DismissPrompt);
                                        if let Some(cb) = on_dismiss { cb.call(()); }
                                    },
                                    "×"
                                }
                            }
                        }
                    }
                }
            }
            if prompt_open {
                dialog::Root {
                    open: Some(true),
                    on_open_change: move |open: bool| {
                        if !open {
                            if let Some(cb) = on_dismiss { cb.call(()); }
                        }
                    },
                    dialog::Portal {
                        dialog::Backdrop {
                            class: "permission-backdrop",
                            "data-hc-dismiss": "true",
                        }
                        dialog::Positioner { class: "permission-positioner",
                            div {
                                style: "display: flex; max-width: 100%; max-height: 100%;",
                                onkeydown: move |e: KeyboardEvent| {
                                    if e.key() == Key::Escape {
                                        e.stop_propagation();
                                        if let Some(cb) = on_dismiss { cb.call(()); }
                                    }
                                },
                                prompt::Root {
                                    status: prompt::PromptStatus::Pending,
                                    class: "panel modal update-prompt-modal",
                                    role: "dialog",
                                    aria_modal: "true",
                                    tabindex: "-1",
                                prompt::Eyebrow { "Security" }
                                h2 { "Restart to Update" }
                                p {
                                    "HandCash Desktop "
                                    strong { "{available_version.clone().unwrap_or_default()}" }
                                    " has been downloaded and is ready to install."
                                }
                                prompt::Actions {
                                    prompt::Secondary {
                                        class: "btn btn-ghost",
                                        onclick: move |_| { crate::sound::click();
                                            if let Some(cb) = on_dismiss { cb.call(()); }
                                        },
                                        "Later"
                                    }
                                    prompt::Primary {
                                        class: "btn btn-primary",
                                        onclick: move |_| { crate::sound::click();
                                            update_chart.send(UpdateEvent::Install);
                                            if let Some(cb) = on_install { cb.call(()); }
                                        },
                                        "Restart to Update"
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

/// 1:1 port of `src/components/ScreenshotToast.tsx`.
/// Surfaces a toast when `native_media_auth::capture_screenshot_to_clipboard` copies a screenshot.
#[component]
pub fn ScreenshotToast(#[props(default)] copied_version: Option<String>) -> Element {
    let Some(version) = copied_version else {
        return rsx! {};
    };
    rsx! {
        toast::Viewport {
            placement: toast::ToastPlacement::BottomEnd,
            class: "screenshot-toast-viewport",
            div {
                class: "aeonToast__root screenshot-toast",
                role: "status",
                aria_live: "polite",
                "data-aeon-scope": "toast",
                "data-aeon-part": "root",
                "data-aeon-state": "copied",
                p { class: "aeonToast__title", "data-aeon-scope": "toast", "data-aeon-part": "title", "Screenshot copied" }
                p { class: "aeonToast__description", "data-aeon-scope": "toast", "data-aeon-part": "description", "v{version} BETA" }
            }
        }
    }
}

/// 1:1 port of `clock` in `src/components/calls/CallDock.tsx`.
pub fn format_call_clock(elapsed_ms: u64) -> String {
    let s = elapsed_ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// 1:1 port of `src/components/calls/CallDock.tsx`.
/// Renders null in `idle`; projects live call state from `p2p_chat_calls` when active.
#[component]
pub fn CallDock(
    #[props(default = "idle".to_string())] state: String,
    #[props(default)] peer_label: String,
    #[props(default)] status_label: String,
    #[props(default)] elapsed_ms: u64,
    #[props(default)] muted: bool,
    #[props(default)] camera_on: bool,
    #[props(default)] encrypted: bool,
    #[props(default)] on_accept: Option<EventHandler<()>>,
    #[props(default)] on_decline: Option<EventHandler<()>>,
    #[props(default)] on_toggle_mute: Option<EventHandler<()>>,
    #[props(default)] on_toggle_camera: Option<EventHandler<()>>,
    #[props(default)] on_hang_up: Option<EventHandler<()>>,
    #[props(default)] on_dismiss: Option<EventHandler<()>>,
) -> Element {
    let call_chart = use_aeon_machine::<CallMachine>();
    let view_chart = use_aeon_machine::<CallViewMachine>();
    let _ = call_chart.state();
    let _view_state = view_chart.state().as_str();
    let _view_corner = view_chart.context().corner.as_str();
    if state == "idle" {
        return rsx! {};
    }
    let incoming = state == "incoming";
    let ended = state == "ended";
    let live = state == "active";
    rsx! {
        aside {
            class: "call-dock",
            role: "region",
            aria_label: "Call",
            "data-aeon-scope": "call-dock",
            "data-aeon-state": "{state}",
            div { class: "call-dock-info", "data-aeon-part": "info",
                strong { "{peer_label}" }
                span {
                    if live {
                        "{status_label} · {format_call_clock(elapsed_ms)}"
                    } else {
                        "{status_label}"
                    }
                }
                if live && encrypted {
                    span { title: "Media is end-to-end encrypted", "Encrypted" }
                }
            }
            div { class: "call-dock-actions", "data-aeon-part": "actions",
                if incoming {
                    button::Root {
                        class: "btn",
                        onclick: move |_| { crate::sound::click(); if let Some(cb) = on_accept { cb.call(()); } },                        button::Label { "Answer" }
                    }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| { crate::sound::click(); if let Some(cb) = on_decline { cb.call(()); } },                        button::Label { "Decline" }
                    }
                } else if ended {
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| { crate::sound::click(); if let Some(cb) = on_dismiss { cb.call(()); } },                        button::Label { "Close" }
                    }
                } else {
                    if live {
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            aria_pressed: if muted { "true" } else { "false" },
                            onclick: move |_| { crate::sound::click(); if let Some(cb) = on_toggle_mute { cb.call(()); } },                            button::Label { if muted { "Unmute" } else { "Mute" } }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            aria_pressed: if camera_on { "true" } else { "false" },
                            onclick: move |_| { crate::sound::click(); if let Some(cb) = on_toggle_camera { cb.call(()); } },                            button::Label { if camera_on { "Camera off" } else { "Camera on" } }
                        }
                    }
                    button::Root {
                        class: "btn",
                        onclick: move |_| { crate::sound::click(); if let Some(cb) = on_hang_up { cb.call(()); } },                        button::Label { if live { "Hang up" } else { "Cancel" } }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_toast_copy_and_call_clock_match_ts() {
        let ready = update_toast_copy("ready", Some("1.3.722"), None, None, false, false, "HandCash Desktop").unwrap();
        assert_eq!(ready.title, "Update ready");
        assert_eq!(ready.action, Some("restart"));
        let dl = update_toast_copy("downloading", Some("1.3.722"), Some(42), None, false, false, "HandCash Desktop").unwrap();
        assert_eq!(dl.body, "1.3.722 — 42%");
        assert!(update_toast_copy("not-available", None, None, None, false, false, "HandCash Desktop").is_none());
        assert!(update_toast_copy("not-available", None, None, None, true, false, "HandCash Desktop").is_some());
        assert_eq!(format_call_clock(0), "0:00");
        assert_eq!(format_call_clock(65_000), "1:05");
    }
}
