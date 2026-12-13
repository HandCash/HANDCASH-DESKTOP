// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Phase 7 App Browser & Launcher components.
//! 1:1 port of:
//! - `src/components/AppLaunchMenu.tsx`
//! - `src/components/AppLaunchPanel.tsx`
//! - `src/components/AppsSearchBar.tsx`
//! - `src/components/AppBrowserTabSwitcher.tsx`
//! - `src/components/AppBrowserPanel.tsx`

use crate::embedded_webview::{
    is_embedded_webview_available, origin_and_host_for_url, preferred_browser_mode,
    EmbeddedWebviewMode, EmbeddedWebviewStatus, WebviewCommand,
};
use crate::icons::{
    BackIcon, CloseIcon, GlobeIcon, LaunchIcon, LockIcon, RefreshIcon, SearchIcon,
};
use crate::machines::NavChild;
use crate::state::AppServices;
use crate::ui::apps::AppAvatar;
use crate::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, DockSpec};
use crate::ui::permissions::{WalletRequestActions, WalletRequestTemplate};
use crate::ui::primitives::{DeferredImage, SearchField, TopBarPopover};
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::{button, status_banner};
use dioxus::prelude::*;
use handcash_machines::app_browser::{
    AppBrowserEvent, AppBrowserMachine, AppBrowserState, AppBrowserTarget,
};
use handcash_machines::app_browser_page::{
    app_browser_location, AppBrowserPageEvent, AppBrowserPageHistory, AppBrowserPageInput,
    AppBrowserPageMachine, AppBrowserPageState,
};
use std::sync::Arc;

const QUICK_LAUNCH_SITES: &[(&str, &str)] = &[
    ("HandCash Market", "https://market.handcash.io"),
    ("HandCash", "https://handcash.io"),
];

/// Validate whether a URL is a safe http(s) target for app launch/browser
/// using the canonical `handcash_machines::app_browser::decide_app_browser_target`.
pub fn decide_app_browser_target(raw: &str) -> Result<(String, String), &'static str> {
    match handcash_machines::app_browser::decide_app_browser_target(raw) {
        AppBrowserTarget::Open { url, host } => Ok((url, host)),
        AppBrowserTarget::Refuse { reason, .. } => Err(match reason {
            handcash_machines::app_browser::AppBrowserRefusalReason::Empty => "Enter a web address",
            _ => "Not a valid web address",
        }),
    }
}

pub fn apps_search_address(query: &str, can_open: bool) -> Option<String> {
    if !can_open {
        return None;
    }
    decide_app_browser_target(query).ok().map(|(_, host)| host)
}

/// Open a web URL respecting the user's Settings -> Browser preference.
///
/// When In-app browser is enabled and `handcash-webview` is available, routes
/// into `NavChild::AppBrowser` (if `nav_child` is provided) or launches the
/// isolated `handcash-webview` session directly. Otherwise opens in the OS
/// default browser.
pub fn open_url_with_preference(
    services: &AppServices,
    url: &str,
    title: Option<&str>,
    nav_child: Option<Signal<Option<NavChild>>>,
) -> Result<(), String> {
    let trimmed = url.trim();
    if preferred_browser_mode(services) == EmbeddedWebviewMode::InApp {
        if let Some((safe_url, origin, host)) = origin_and_host_for_url(trimmed) {
            let label = title
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&host)
                .to_string();
            if let Some(mut nav) = nav_child {
                nav.set(Some(NavChild::AppBrowser {
                    origin,
                    name: label,
                    url: safe_url,
                }));
                return Ok(());
            }
            crate::embedded_webview::open_preferred_url(services, &safe_url, Some(&label))?;
            return Ok(());
        }
    }
    crate::state::open_external_url(trimmed)
}

/// 1:1 port of `src/components/AppLaunchMenu.tsx`.
#[component]
pub fn AppLaunchMenu(
    url: String,
    origin: String,
    name: String,
    #[props(default)] compact: bool,
    #[props(default)] on_launch: Option<EventHandler<(String, String)>>,
) -> Element {
    let _ = compact;
    let Ok((safe_url, _)) = decide_app_browser_target(&url) else {
        return rsx! {};
    };
    let orig = origin.clone();
    rsx! {
        button::Root {
            variant: button::ButtonVariant::Solid,
            class: "btn btn-primary btn-icon connected-app-icon-action",
            aria_label: "Launch {name}",
            title: "Launch {name}",
            onclick: move |_| {
                if let Some(cb) = on_launch {
                    cb.call((orig.clone(), safe_url.clone()));
                }
            },
            LaunchIcon { size: 17 }
        }
    }
}

/// 1:1 port of `src/components/AppLaunchPanel.tsx`.
#[component]
pub fn AppLaunchPanel(
    origin: String,
    name: String,
    url: String,
    #[props(default)] in_app_available: bool,
    #[props(default)] prefer_in_app: bool,
    #[props(default)] on_open_external: Option<EventHandler<String>>,
    #[props(default)] on_open_in_app: Option<EventHandler<String>>,
    #[props(default)] on_cancel: Option<EventHandler<()>>,
) -> Element {
    let safe_url = decide_app_browser_target(&url).ok().map(|(u, _)| u);
    let can_open = safe_url.is_some();
    let url_open = safe_url.clone();
    let url_in_app = safe_url.clone();
    let has_in_app_btn = in_app_available && on_open_in_app.is_some();
    let in_app_primary = has_in_app_btn && prefer_in_app;

    let actions = WalletRequestActions {
        aria_label: format!("Launch {name}"),
        secondary_label: "Cancel".to_string(),
        secondary_disabled: false,
        primary_label: if in_app_primary {
            "Open in-app".to_string()
        } else {
            "Open in browser".to_string()
        },
        primary_disabled: !can_open,
    };
    let cancel_action =
        DockActionSpec::new("cancel", "Cancel", ActionTone::Danger, ActionIcon::Close);
    let dock_spec_override = if has_in_app_btn {
        if in_app_primary {
            DockSpec::three(
                "Launch app",
                DockActionSpec::new("tertiary", "Cancel", ActionTone::Danger, ActionIcon::Close),
                DockActionSpec::new(
                    "secondary",
                    "Open in browser",
                    ActionTone::Secondary,
                    ActionIcon::Launch,
                )
                .short_label("Browser")
                .disabled(!can_open),
                DockActionSpec::new(
                    "primary",
                    "Open in-app",
                    ActionTone::Primary,
                    ActionIcon::Apps,
                )
                .short_label("In-app")
                .disabled(!can_open),
            )
        } else {
            DockSpec::three(
                "Launch app",
                DockActionSpec::new("tertiary", "Cancel", ActionTone::Danger, ActionIcon::Close),
                DockActionSpec::new(
                    "secondary",
                    "Open in-app",
                    ActionTone::Secondary,
                    ActionIcon::Apps,
                )
                .short_label("In-app")
                .disabled(!can_open),
                DockActionSpec::new(
                    "primary",
                    "Open in browser",
                    ActionTone::Primary,
                    ActionIcon::Launch,
                )
                .short_label("Browser")
                .disabled(!can_open),
            )
        }
    } else {
        DockSpec {
            aria_label: "Launch app",
            secondary: Some(DockActionSpec {
                id: "secondary",
                ..cancel_action
            }),
            primary: DockActionSpec::new(
                "primary",
                "Open in browser",
                ActionTone::Primary,
                ActionIcon::Launch,
            )
            .short_label("Browser")
            .disabled(!can_open),
        }
    };

    let note = if in_app_primary {
        "Opens in HandCash’s isolated in-app browser by default (Settings → Browser). Same wallet permissions either way."
    } else if in_app_available {
        "Opens in your system browser by default. Use in-app to keep the session inside HandCash, or change your default in Settings → Browser."
    } else {
        "Opens in your system browser with the same connected wallet permissions."
    };

    let open_external_cb = {
        let url_open = url_open.clone();
        EventHandler::new(move |_| {
            if let (Some(cb), Some(u)) = (on_open_external, url_open.clone()) {
                cb.call(u);
            }
        })
    };
    let open_in_app_cb = {
        let url_in_app = url_in_app.clone();
        EventHandler::new(move |_| {
            if let (Some(cb), Some(u)) = (on_open_in_app, url_in_app.clone()) {
                cb.call(u);
            }
        })
    };

    rsx! {
        WalletRequestTemplate {
            scope: "app-launch".to_string(),
            state: Some(if in_app_available { "ready" } else { "external-only" }.to_string()),
            actions,
            placement: "nav".to_string(),
            class: Some("nav-child-panel app-launch-panel".to_string()),
            dock_spec_override: Some(dock_spec_override),
            on_tertiary: if has_in_app_btn { on_cancel } else { None },
            on_secondary: if has_in_app_btn {
                Some(if in_app_primary { open_external_cb } else { open_in_app_cb })
            } else {
                on_cancel
            },
            on_primary: Some(if in_app_primary {
                EventHandler::new(move |_| {
                    if let (Some(cb), Some(u)) = (on_open_in_app, url_in_app.clone()) {
                        cb.call(u);
                    }
                })
            } else {
                EventHandler::new(move |_| {
                    if let (Some(cb), Some(u)) = (on_open_external, url_open.clone()) {
                        cb.call(u);
                    }
                })
            }),
            div { class: "connect-app-hero app-launch-hero",
                AppAvatar { origin: origin.clone(), name: name.clone(), size: "md" }
                div {
                    p { class: "permission-eyebrow", "Launch connected app" }
                    h2 { class: "permission-request-title", "{name}" }
                    p { class: "mono permission-origin", "{origin}" }
                }
            }
            p { class: "permission-note", "{note}" }
        }
    }
}

/// 1:1 port of `src/components/AppsSearchBar.tsx`.
#[component]
pub fn AppsSearchBar(
    query: String,
    on_query_change: EventHandler<String>,
    #[props(default)] can_open: bool,
    #[props(default)] on_open_address: Option<EventHandler<String>>,
) -> Element {
    let address = apps_search_address(&query, can_open);
    let active = !query.trim().is_empty();
    let aria = if can_open {
        "Search apps or open a web address"
    } else {
        "Search peer apps"
    };
    rsx! {
        TopBarPopover {
            aria_label: aria.to_string(),
            title: Some("Search".to_string()),
            class: Some("panel-search-popover".to_string()),
            trigger_class: Some("wallet-nav-chrome-btn".to_string()),
            content_class: Some("panel-search-popover-content".to_string()),
            active,
            trigger: rsx! {
                SearchIcon { size: 16 }
                if active {
                    span { class: "wallet-nav-chrome-dot", aria_hidden: "true" }
                }
            },
            div {
                class: "root-search friends-search apps-search",
                role: "search",
                "data-aeon-scope": "app-browser",
                "data-aeon-state": if active { "typing" } else { "idle" },
                SearchField {
                    id: "apps-search-input".to_string(),
                    label: aria.to_string(),
                    value: query.clone(),
                    placeholder: Some(if can_open { "App or web address" } else { "App name" }.to_string()),
                    on_value_change: on_query_change,
                }
                if let Some(host) = address {
                    ul { class: "settings-list apps-search-open",
                        li {
                            button {
                                r#type: "button",
                                class: "settings-row",
                                onclick: move |_| {
                                    if let Some(cb) = on_open_address {
                                        cb.call(host.clone());
                                    }
                                },
                                LaunchIcon { size: 20 }
                                div { class: "settings-row-copy",
                                    strong { "Open {host}" }
                                    span { class: "settings-row-desc", "In the wallet browser" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Open embedded browser tab entry for `AppBrowserTabSwitcher`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserTabEntry {
    pub origin: String,
    pub name: String,
    pub url: String,
    pub preview_data_url: Option<String>,
}

/// 1:1 port of `src/components/AppBrowserTabSwitcher.tsx`.
#[component]
pub fn AppBrowserTabSwitcher(
    tabs: Vec<BrowserTabEntry>,
    #[props(default)] active_origin: Option<String>,
    on_select: EventHandler<String>,
    on_close: EventHandler<String>,
    on_done: EventHandler<()>,
) -> Element {
    let count = tabs.len();
    let active_idx = active_origin
        .as_deref()
        .and_then(|o| tabs.iter().position(|t| t.origin == o))
        .unwrap_or(0);
    let prev_origin = if active_idx > 0 {
        tabs.get(active_idx - 1).map(|t| t.origin.clone())
    } else {
        None
    };
    let next_origin = tabs.get(active_idx + 1).map(|t| t.origin.clone());
    rsx! {
        section {
            class: "app-browser-tab-switcher",
            "data-aeon-scope": "app-browser-tabs",
            "data-aeon-state": "open",
            aria_label: "Open app tabs",
            header { class: "app-browser-tab-switcher-head",
                div {
                    span { "Open web pages" }
                    strong { if count == 1 { "1 page" } else { "{count} pages" } }
                }
                div { class: "app-browser-tab-switcher-actions",
                    button {
                        r#type: "button",
                        aria_label: "Previous page",
                        disabled: prev_origin.is_none(),
                        onclick: move |_| {
                            if let Some(o) = prev_origin.clone() { on_select.call(o); }
                        },
                        BackIcon { size: 18 }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Next page",
                        disabled: next_origin.is_none(),
                        onclick: move |_| {
                            if let Some(o) = next_origin.clone() { on_select.call(o); }
                        },
                        BackIcon { size: 18 }
                    }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| on_done.call(()),
                        button::Label { "Done" }
                    }
                }
            }
            div { class: "app-browser-tab-carousel",
                for tab in tabs {
                    {
                        let is_active = active_origin.as_deref() == Some(tab.origin.as_str());
                        let sel_origin = tab.origin.clone();
                        let close_origin = tab.origin.clone();
                        rsx! {
                            div {
                                key: "{tab.origin}",
                                class: "app-browser-tab-card",
                                "data-active": if is_active { Some("true") } else { None },
                                button {
                                    r#type: "button",
                                    class: "app-browser-tab-select app-browser-tab-card-main",
                                    onclick: move |_| on_select.call(sel_origin.clone()),
                                    div { class: "app-browser-tab-preview",
                                        DeferredImage {
                                            src: tab.preview_data_url.clone(),
                                            alt: tab.name.clone(),
                                            fallback: Some(rsx! {
                                                span { class: "app-browser-tab-preview-fallback",
                                                    AppAvatar { origin: tab.origin.clone(), name: tab.name.clone(), size: "md" }
                                                    span { "{tab.name}" }
                                                }
                                            }),
                                        }
                                    }
                                    div { class: "app-browser-tab-copy",
                                        strong { "{tab.name}" }
                                        small { class: "mono", "{tab.url}" }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "app-browser-tab-close",
                                    aria_label: "Close {tab.name}",
                                    onclick: move |_| on_close.call(close_origin.clone()),
                                    CloseIcon { size: 14 }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Opens apps in the OS browser connected to the local BRC-100 bridge, with an
/// optional process-isolated embedded in-app webview mode (`handcash-webview`)
/// that bridges BRC-100 and (when Solana Lab is enabled) Solana Wallet Standard.
#[component]
pub fn AppBrowserPanel(
    name: String,
    origin: String,
    url: String,
    #[props(default)] auto_launch_in_app: bool,
    #[props(default)] on_open_external: Option<EventHandler<String>>,
    #[props(default)] on_switch_tab: Option<EventHandler<(String, String, String)>>,
    #[props(default)] on_close: Option<EventHandler<String>>,
) -> Element {
    let services = try_use_context::<Arc<AppServices>>();
    let browser_chart = use_aeon_machine::<AppBrowserMachine>();
    let page_chart = use_aeon_machine_with::<AppBrowserPageMachine>(AppBrowserPageInput {
        origin: origin.clone(),
        url: url.clone(),
    });
    let address_synced_url =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(String::new())));
    let auto_launched_key = use_hook(|| {
        std::rc::Rc::new(std::cell::RefCell::new(Option::<(String, String)>::None))
    });

    let _ = page_chart.context().webview_rev;

    if let Some(svc) = services.clone() {
        let watch_origin = origin.clone();
        use_future(move || {
            let svc = svc.clone();
            let watch_origin = watch_origin.clone();
            let mut rx = svc.webview.subscribe();
            async move {
                while rx.changed().await.is_ok() {
                    page_chart.send(AppBrowserPageEvent::WebviewTick);
                    match svc.webview.snapshot(&watch_origin) {
                        Some(snap) => match snap.status {
                            EmbeddedWebviewStatus::Launching | EmbeddedWebviewStatus::Loading => {
                                page_chart.send(AppBrowserPageEvent::Loading);
                            }
                            EmbeddedWebviewStatus::Ready => {
                                let history = AppBrowserPageHistory {
                                    back: true,
                                    forward: true,
                                };
                                if !snap.url.is_empty() {
                                    page_chart.send(AppBrowserPageEvent::Navigated {
                                        url: snap.url,
                                        history,
                                    });
                                }
                                page_chart.send(AppBrowserPageEvent::Loaded { history });
                            }
                            EmbeddedWebviewStatus::Failed(msg) => {
                                page_chart.send(AppBrowserPageEvent::Failed { description: msg });
                            }
                            EmbeddedWebviewStatus::Idle | EmbeddedWebviewStatus::Closed => {
                                page_chart.send(AppBrowserPageEvent::Loaded {
                                    history: AppBrowserPageHistory::default(),
                                });
                            }
                        },
                        None => {
                            page_chart.send(AppBrowserPageEvent::Loaded {
                                history: AppBrowserPageHistory::default(),
                            });
                        }
                    }
                }
            }
        });
    }

    let trimmed_url = url.trim().to_string();
    let is_blank_home = trimmed_url.is_empty();
    let target = if is_blank_home {
        Ok((String::new(), String::new()))
    } else {
        decide_app_browser_target(&trimmed_url)
    };
    let close_orig = origin.clone();
    let Ok((safe_url, initial_host)) = target else {
        let _ = browser_chart.state();
        return rsx! {
            div {
                class: "nav-child-panel app-browser-panel",
                "data-aeon-scope": "app-browser",
                "data-aeon-state": "error",
                div { class: "app-browser-stage",
                    div { "data-aeon-part": "notice", role: "alert",
                        strong { "{name} cannot open here" }
                        span { "Invalid web address." }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| {
                                if let Some(cb) = on_close { cb.call(close_orig.clone()); }
                            },
                            button::Label { "Close tab" }
                        }
                    }
                }
            }
        };
    };

    let embedded_available = services.is_some() && is_embedded_webview_available();
    let solana_lab_enabled = services
        .as_ref()
        .is_some_and(|svc| crate::solana::is_enabled(svc));
    let embedded_snap = services
        .as_ref()
        .filter(|_| !origin.is_empty())
        .and_then(|svc| svc.webview.snapshot(&origin));
    let embedded_active = embedded_snap.as_ref().is_some_and(|s| s.active);
    let active_sessions = services
        .as_ref()
        .map(|svc| svc.webview.active_sessions())
        .unwrap_or_default();

    // Auto-launch the isolated in-app webview once per (origin, url) when the user
    // explicitly enters AppBrowserPanel from the dashboard.
    {
        let svc_auto = services.clone();
        let auto_origin = origin.clone();
        let auto_name = name.clone();
        let auto_url = safe_url.clone();
        let auto_launched_key = auto_launched_key.clone();
        use_effect(move || {
            if !auto_launch_in_app || !embedded_available || auto_url.is_empty() || auto_origin.is_empty() {
                return;
            }
            let key = (auto_origin.clone(), auto_url.clone());
            {
                let mut launched = auto_launched_key.borrow_mut();
                if launched.as_ref() == Some(&key) {
                    return;
                }
                *launched = Some(key);
            }
            if let Some(svc) = svc_auto.as_ref() {
                let already_same = svc
                    .webview
                    .snapshot(&auto_origin)
                    .is_some_and(|s| s.active && s.url == auto_url);
                if !already_same {
                    let bridge_url = svc.local_bridge_http_url();
                    let solana = crate::solana::is_enabled(svc);
                    page_chart.send(AppBrowserPageEvent::Loading);
                    if let Err(e) = svc.webview.open(
                        &auto_origin,
                        &auto_name,
                        &auto_url,
                        &bridge_url,
                        solana,
                    ) {
                        page_chart.send(AppBrowserPageEvent::Failed { description: e });
                    }
                }
            }
        });
    }

    let display_url = embedded_snap
        .as_ref()
        .filter(|s| s.active && !s.url.is_empty())
        .map(|s| s.url.clone())
        .unwrap_or_else(|| safe_url.clone());
    let display_title = embedded_snap
        .as_ref()
        .filter(|s| s.active && !s.title.trim().is_empty())
        .map(|s| s.title.clone())
        .unwrap_or_else(|| {
            if name.trim().is_empty() {
                "In-app browser".to_string()
            } else {
                name.clone()
            }
        });
    let display_host = if display_url.is_empty() {
        String::new()
    } else {
        decide_app_browser_target(&display_url)
            .map(|(_, h)| h)
            .unwrap_or(initial_host)
    };

    // Keep address bar input synced whenever the active page URL changes.
    {
        let mut synced = address_synced_url.borrow_mut();
        if *synced != display_url {
            *synced = display_url.clone();
            browser_chart.send(AppBrowserEvent::Type {
                value: display_url.clone(),
            });
        }
    }

    let address_input = browser_chart.context().input.clone();
    let address_refused = matches!(browser_chart.state(), AppBrowserState::Refused);
    let address_error = address_refused
        .then(|| browser_chart.context().error.clone())
        .flatten();

    let location_attr = if display_url.is_empty() || origin.is_empty() {
        "app"
    } else {
        match app_browser_location(&origin, &display_url) {
            handcash_machines::app_browser_page::AppBrowserLocation::App => "app",
            handcash_machines::app_browser_page::AppBrowserLocation::Insecure => "insecure",
            handcash_machines::app_browser_page::AppBrowserLocation::Elsewhere => "elsewhere",
        }
    };
    let is_loading = embedded_snap.as_ref().is_some_and(|s| {
        matches!(
            s.status,
            EmbeddedWebviewStatus::Launching | EmbeddedWebviewStatus::Loading
        )
    }) || (embedded_active && matches!(page_chart.state(), AppBrowserPageState::Loading));

    let ext_url = display_url.clone();
    let reload_url = display_url.clone();
    let launch_url = safe_url.clone();
    let in_app_url = safe_url.clone();
    let in_app_origin = origin.clone();
    let in_app_title = display_title.clone();
    let back_origin = origin.clone();
    let fwd_origin = origin.clone();
    let reload_origin = origin.clone();
    let nav_origin = origin.clone();
    let focus_origin = origin.clone();
    let close_webview_origin = origin.clone();
    let close_tab_webview_origin = origin.clone();

    let svc_back = services.clone();
    let svc_fwd = services.clone();
    let svc_reload = services.clone();
    let svc_nav = services.clone();
    let svc_open_in_app = services.clone();
    let svc_focus = services.clone();
    let svc_close_webview = services.clone();
    let svc_close_tab = services.clone();
    let svc_tabs_select = services.clone();
    let svc_tabs_close = services.clone();
    let active_sessions_select = active_sessions.clone();

    let bridge_summary = if solana_lab_enabled {
        "BRC-100 + Solana Wallet Standard (Lab)"
    } else {
        "BRC-100 bridge"
    };
    let current_err = embedded_snap
        .as_ref()
        .and_then(|s| match &s.status {
            EmbeddedWebviewStatus::Failed(msg) => Some(msg.clone()),
            _ => None,
        })
        .or_else(|| {
            matches!(page_chart.state(), AppBrowserPageState::Failed)
                .then(|| page_chart.context().failure.clone())
                .flatten()
        });
    let panel_state = if embedded_active {
        "embedded"
    } else if is_blank_home {
        "idle"
    } else {
        page_chart.state().as_str()
    };
    let tab_entries: Vec<BrowserTabEntry> = active_sessions
        .iter()
        .map(|s| BrowserTabEntry {
            origin: s.origin.clone(),
            name: if s.title.trim().is_empty() {
                s.origin.clone()
            } else {
                s.title.clone()
            },
            url: s.url.clone(),
            preview_data_url: None,
        })
        .collect();
    let tab_count = tab_entries.len();
    let show_tabs_overlay = page_chart.context().tabs_open && tab_count > 0;

    rsx! {
        div {
            class: "nav-child-panel app-browser-panel",
            "data-aeon-scope": "app-browser",
            "data-aeon-state": panel_state,
            header { class: "app-browser-toolbar",
                div { class: "app-browser-navigation",
                    button {
                        r#type: "button",
                        aria_label: "Back",
                        title: "Back",
                        disabled: !embedded_active,
                        onclick: move |_| {
                            page_chart.send(AppBrowserPageEvent::Back);
                            if let Some(svc) = svc_back.as_ref() {
                                let _ = svc.webview.send_command(&back_origin, WebviewCommand::Back);
                            }
                        },
                        BackIcon { size: 16 }
                    }
                    button {
                        r#type: "button",
                        class: "app-browser-forward",
                        aria_label: "Forward",
                        title: "Forward",
                        disabled: !embedded_active,
                        onclick: move |_| {
                            page_chart.send(AppBrowserPageEvent::Forward);
                            if let Some(svc) = svc_fwd.as_ref() {
                                let _ = svc.webview.send_command(&fwd_origin, WebviewCommand::Forward);
                            }
                        },
                        BackIcon { size: 16 }
                    }
                    button {
                        r#type: "button",
                        aria_label: if is_loading && embedded_active { "Stop loading" } else { "Reload" },
                        title: if is_loading && embedded_active {
                            "Stop loading"
                        } else if embedded_active {
                            "Reload in-app webview"
                        } else {
                            "Open in browser"
                        },
                        disabled: !embedded_active && reload_url.is_empty(),
                        onclick: move |_| {
                            if embedded_active {
                                if is_loading {
                                    page_chart.send(AppBrowserPageEvent::Stop);
                                    if let Some(svc) = svc_reload.as_ref() {
                                        let _ = svc.webview.send_command(&reload_origin, WebviewCommand::Stop);
                                    }
                                } else {
                                    page_chart.send(AppBrowserPageEvent::Reload);
                                    if let Some(svc) = svc_reload.as_ref() {
                                        let _ = svc.webview.send_command(&reload_origin, WebviewCommand::Reload);
                                    }
                                }
                            } else if !reload_url.is_empty() {
                                browser_chart.send(AppBrowserEvent::Type { value: reload_url.clone() });
                                let _ = crate::native_services::launch_app_browser_window(&reload_url);
                            }
                        },
                        if is_loading && embedded_active {
                            CloseIcon { size: 15 }
                        } else {
                            RefreshIcon { size: 16 }
                        }
                    }
                }
                form {
                    class: "app-browser-address-form",
                    "data-aeon-part": "location",
                    "data-aeon-state": location_attr,
                    onsubmit: move |ev| {
                        ev.prevent_default();
                        let raw = browser_chart.context().input.clone();
                        browser_chart.send(AppBrowserEvent::Open);
                        let Some((next_url, next_origin, next_host)) = origin_and_host_for_url(&raw) else {
                            return;
                        };
                        if embedded_available {
                            if embedded_active && next_origin == nav_origin {
                                if let Some(svc) = svc_nav.as_ref() {
                                    match svc.webview.send_command(
                                        &nav_origin,
                                        WebviewCommand::Navigate { url: next_url.clone() },
                                    ) {
                                        Ok(()) => {
                                            let _ = svc.webview.send_command(&nav_origin, WebviewCommand::Focus);
                                            page_chart.send(AppBrowserPageEvent::Loading);
                                            browser_chart.send(AppBrowserEvent::OpenDone { ok: true, error: None });
                                        }
                                        Err(e) => {
                                            browser_chart.send(AppBrowserEvent::OpenDone { ok: false, error: Some(e) });
                                        }
                                    }
                                }
                            } else if let Some(cb) = on_switch_tab {
                                browser_chart.send(AppBrowserEvent::OpenDone { ok: true, error: None });
                                cb.call((next_origin, next_host, next_url));
                            } else if let Some(svc) = svc_nav.as_ref() {
                                let bridge_url = svc.local_bridge_http_url();
                                let solana = crate::solana::is_enabled(svc);
                                match svc.webview.open(&next_origin, &next_host, &next_url, &bridge_url, solana) {
                                    Ok(()) => browser_chart.send(AppBrowserEvent::OpenDone { ok: true, error: None }),
                                    Err(e) => browser_chart.send(AppBrowserEvent::OpenDone { ok: false, error: Some(e) }),
                                }
                            }
                        } else {
                            match crate::state::open_external_url(&next_url) {
                                Ok(()) => browser_chart.send(AppBrowserEvent::OpenDone { ok: true, error: None }),
                                Err(e) => browser_chart.send(AppBrowserEvent::OpenDone { ok: false, error: Some(e) }),
                            }
                        }
                    },
                    LockIcon { size: 13 }
                    input {
                        class: "app-browser-address-input mono",
                        r#type: "text",
                        aria_label: "Web address",
                        placeholder: "Enter a web address (e.g. market.handcash.io)",
                        value: "{address_input}",
                        oninput: move |ev| {
                            browser_chart.send(AppBrowserEvent::Type { value: ev.value() });
                        },
                    }
                }
                div { class: "app-browser-actions",
                    if tab_count > 0 {
                        button {
                            r#type: "button",
                            aria_label: "Open web pages",
                            title: "Open web pages ({tab_count})",
                            onclick: move |_| {
                                page_chart.send(AppBrowserPageEvent::ToggleTabs);
                            },
                            span { class: "app-browser-tab-count", "{tab_count}" }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Open in system browser",
                        title: "Open in system browser",
                        disabled: ext_url.is_empty(),
                        onclick: move |_| {
                            if ext_url.is_empty() {
                                return;
                            }
                            if let Some(cb) = on_open_external {
                                cb.call(ext_url.clone());
                            } else {
                                let _ = crate::native_services::launch_app_browser_window(&ext_url);
                            }
                        },
                        LaunchIcon { size: 16 }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Close tab",
                        title: "Close tab",
                        onclick: move |_| {
                            if !close_tab_webview_origin.is_empty() {
                                if let Some(svc) = svc_close_tab.as_ref() {
                                    svc.webview.close(&close_tab_webview_origin);
                                }
                            }
                            if let Some(cb) = on_close { cb.call(close_orig.clone()); }
                        },
                        CloseIcon { size: 16 }
                    }
                }
            }
            if let Some(err) = address_error {
                div { class: "app-browser-address-error", role: "alert", "{err}" }
            }
            div { class: "app-browser-stage",
                if is_loading {
                    div { "data-aeon-part": "progress", "data-aeon-state": "indeterminate" }
                }
                div { class: "app-browser-notice", "data-aeon-part": "notice",
                    if let Some(err) = current_err {
                        status_banner::Root { tone: status_banner::StatusTone::Danger, status: Some("error".to_string()),
                            status_banner::Copy {
                                status_banner::Title { "In-app browser unavailable" }
                                status_banner::Body { "{err}" }
                            }
                        }
                    } else if is_blank_home && !embedded_active {
                        status_banner::Root { tone: status_banner::StatusTone::Info, status: Some("idle".to_string()),
                            status_banner::Copy {
                                status_banner::Title { "HandCash in-app browser" }
                                status_banner::Body { "Enter any https:// or localhost web address above to open an isolated browser window connected to {bridge_summary}." }
                            }
                        }
                        div { class: "app-browser-quick-links",
                            for (site_label, site_url) in QUICK_LAUNCH_SITES {
                                {
                                    let site_label_str = (*site_label).to_string();
                                    let site_url_str = (*site_url).to_string();
                                    let svc_quick = services.clone();
                                    rsx! {
                                        button::Root {
                                            key: "{site_url}",
                                            variant: button::ButtonVariant::Ghost,
                                            class: "btn btn-ghost",
                                            onclick: move |_| {
                                                if let Some((u, o, _)) = origin_and_host_for_url(&site_url_str) {
                                                    if let Some(cb) = on_switch_tab {
                                                        cb.call((o, site_label_str.clone(), u));
                                                    } else if let Some(svc) = svc_quick.as_ref() {
                                                        let bridge_url = svc.local_bridge_http_url();
                                                        let solana = crate::solana::is_enabled(svc);
                                                        let _ = svc.webview.open(&o, &site_label_str, &u, &bridge_url, solana);
                                                    }
                                                }
                                            },
                                            GlobeIcon { size: 15 }
                                            button::Label { "{site_label}" }
                                        }
                                    }
                                }
                            }
                        }
                    } else if embedded_active {
                        status_banner::Root { tone: status_banner::StatusTone::Info, status: Some("embedded".to_string()),
                            status_banner::Copy {
                                status_banner::Title { "{display_title}" }
                                status_banner::Body { "Open in HandCash’s isolated browser ({display_host}) with {bridge_summary}." }
                            }
                        }
                    } else {
                        status_banner::Root { tone: status_banner::StatusTone::Info, status: Some("ready".to_string()),
                            status_banner::Copy {
                                status_banner::Title { "{display_title} is ready on the local BRC-100 bridge" }
                                status_banner::Body { "Open {safe_url} in the isolated in-app browser ({bridge_summary}) or in your system browser." }
                            }
                        }
                    }
                    if !is_blank_home || embedded_active {
                        div { "data-aeon-part": "notice-actions", class: "actions",
                            if embedded_active {
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    onclick: move |_| {
                                        if let Some(svc) = svc_focus.as_ref() {
                                            let _ = svc.webview.send_command(&focus_origin, WebviewCommand::Focus);
                                        }
                                    },
                                    button::Label { "Focus in-app window" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| {
                                        if let Some(svc) = svc_close_webview.as_ref() {
                                            svc.webview.close(&close_webview_origin);
                                        }
                                    },
                                    button::Label { "Close in-app window" }
                                }
                            } else {
                                if embedded_available {
                                    button::Root {
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary",
                                        onclick: move |_| {
                                            if let Some(svc) = svc_open_in_app.as_ref() {
                                                let bridge_url = svc.local_bridge_http_url();
                                                let solana = crate::solana::is_enabled(svc);
                                                page_chart.send(AppBrowserPageEvent::Loading);
                                                if let Err(e) = svc.webview.open(
                                                    &in_app_origin,
                                                    &in_app_title,
                                                    &in_app_url,
                                                    &bridge_url,
                                                    solana,
                                                ) {
                                                    page_chart.send(AppBrowserPageEvent::Failed { description: e });
                                                }
                                            }
                                        },
                                        button::Label { "Open in-app" }
                                    }
                                }
                                button::Root {
                                    variant: if embedded_available {
                                        button::ButtonVariant::Ghost
                                    } else {
                                        button::ButtonVariant::Solid
                                    },
                                    class: if embedded_available { "btn btn-ghost" } else { "btn btn-primary" },
                                    onclick: move |_| {
                                        let _ = crate::native_services::launch_app_browser_window(&launch_url);
                                    },
                                    button::Label { "Open in system browser" }
                                }
                            }
                        }
                    }
                }
                if show_tabs_overlay {
                    AppBrowserTabSwitcher {
                        tabs: tab_entries,
                        active_origin: (!origin.is_empty()).then_some(origin.clone()),
                        on_select: move |sel_origin: String| {
                            page_chart.send(AppBrowserPageEvent::CloseTabs);
                            if let Some(svc) = svc_tabs_select.as_ref() {
                                let _ = svc.webview.send_command(&sel_origin, WebviewCommand::Focus);
                            }
                            if let Some(cb) = on_switch_tab {
                                if let Some(s) = active_sessions_select.iter().find(|s| s.origin == sel_origin) {
                                    cb.call((s.origin.clone(), s.title.clone(), s.url.clone()));
                                }
                            }
                        },
                        on_close: move |close_o: String| {
                            if let Some(svc) = svc_tabs_close.as_ref() {
                                svc.webview.close(&close_o);
                            }
                        },
                        on_done: move |_| page_chart.send(AppBrowserPageEvent::CloseTabs),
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
    fn app_browser_target_and_search_address_match_ts() {
        assert_eq!(apps_search_address("market.handcash.io", false), None);
        assert_eq!(apps_search_address("market.handcash.io", true), Some("market.handcash.io".to_string()));
        assert_eq!(apps_search_address("hello world", true), None);
        let (u, h) = decide_app_browser_target("https://app.example.com/path").unwrap();
        assert_eq!(u, "https://app.example.com/path");
        assert_eq!(h, "app.example.com");
    }
}
