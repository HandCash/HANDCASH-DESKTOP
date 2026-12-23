// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Phase 7 App Browser & Launcher components.
//! 1:1 port of:
//! - `src/components/AppLaunchMenu.tsx`
//! - `src/components/AppLaunchPanel.tsx`
//! - `src/components/AppsSearchBar.tsx`
//! - `src/components/AppBrowserTabSwitcher.tsx`
//! - `src/components/AppBrowserPanel.tsx`

use crate::browser_tabs::surface_id_for_origin;
use crate::embedded_webview::{
    origin_and_host_for_url, preferred_browser_mode, EmbeddedWebviewMode,
};
use crate::icons::{
    BackIcon, CloseIcon, LaunchIcon, LockIcon, RefreshIcon, SearchIcon, WarningIcon,
};
use crate::machines::NavChild;
use crate::state::AppServices;
use crate::ui::apps::AppAvatar;
use crate::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, DockSpec};
use crate::ui::permissions::{WalletRequestActions, WalletRequestTemplate};
use crate::ui::primitives::{DeferredImage, SearchField, TopBarPopover};
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::button;
use dioxus::prelude::*;
use handcash_machines::app_browser::{
    AppBrowserEvent, AppBrowserMachine, AppBrowserState, AppBrowserTarget,
};
use handcash_machines::app_browser_page::{
    app_browser_location, app_browser_page_host, AppBrowserLocation, AppBrowserPageEvent,
    AppBrowserPageInput, AppBrowserPageMachine, AppBrowserPageState,
};

/// Validate whether a URL is a safe http(s) target for app launch/browser
/// using the canonical `handcash_machines::app_browser::decide_app_browser_target`.
pub fn decide_app_browser_target(raw: &str) -> Result<(String, String), String> {
    match handcash_machines::app_browser::decide_app_browser_target(raw) {
        AppBrowserTarget::Open { url, host } => Ok((url, host)),
        AppBrowserTarget::Refuse { message, .. } => Err(message),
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
            onclick: move |_| { crate::sound::click();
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
                                onclick: move |_| { crate::sound::click();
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
                        onclick: move |_| { crate::sound::click();
                            if let Some(o) = prev_origin.clone() { on_select.call(o); }
                        },
                        BackIcon { size: 18 }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Next page",
                        disabled: next_origin.is_none(),
                        onclick: move |_| { crate::sound::click();
                            if let Some(o) = next_origin.clone() { on_select.call(o); }
                        },
                        BackIcon { size: 18 }
                    }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| { crate::sound::click(); on_done.call(()) },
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
                            article {
                                key: "{tab.origin}",
                                class: "app-browser-tab-card",
                                "data-active": if is_active { Some("") } else { None },
                                button {
                                    r#type: "button",
                                    class: "app-browser-tab-select app-browser-tab-card-main",
                                    aria_label: "Open {tab.name}",
                                    onclick: move |_| { crate::sound::click();
                                        on_select.call(sel_origin.clone());
                                        if is_active {
                                            on_done.call(());
                                        }
                                    },
                                    div { class: "app-browser-tab-preview", aria_hidden: "true",
                                        if let Some(preview) = tab.preview_data_url.clone() {
                                            DeferredImage {
                                                src: Some(preview),
                                                alt: String::new(),
                                                fallback: Some(rsx! {
                                                    span { class: "app-browser-tab-preview-fallback",
                                                        AppAvatar { origin: tab.origin.clone(), name: tab.name.clone(), size: "md" }
                                                        span { "{tab.name}" }
                                                    }
                                                }),
                                            }
                                        } else {
                                            span { class: "app-browser-tab-preview-fallback",
                                                AppAvatar { origin: tab.origin.clone(), name: tab.name.clone(), size: "md" }
                                                span { "{tab.name}" }
                                            }
                                        }
                                    }
                                    span { class: "app-browser-tab-copy",
                                        strong { "{tab.name}" }
                                        small { "{tab.url}" }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "app-browser-tab-close",
                                    aria_label: "Close {tab.name} tab",
                                    onclick: move |_| { crate::sound::click(); on_close.call(close_origin.clone()) },
                                    CloseIcon { size: 16 }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(feature = "aeon-servo")]
fn map_mouse_button(btn: Option<dioxus::html::input_data::MouseButton>) -> aeon_servo::WebViewPointerButton {
    use dioxus::html::input_data::MouseButton;
    match btn {
        Some(MouseButton::Secondary) => aeon_servo::WebViewPointerButton::Secondary,
        Some(MouseButton::Auxiliary) => aeon_servo::WebViewPointerButton::Auxiliary,
        Some(MouseButton::Fourth) => aeon_servo::WebViewPointerButton::Back,
        Some(MouseButton::Fifth) => aeon_servo::WebViewPointerButton::Forward,
        _ => aeon_servo::WebViewPointerButton::Primary,
    }
}

#[cfg(feature = "aeon-servo")]
fn map_modifiers(mods: Modifiers) -> aeon_servo::WebViewModifiers {
    aeon_servo::WebViewModifiers {
        shift: mods.contains(Modifiers::SHIFT),
        ctrl: mods.contains(Modifiers::CONTROL),
        alt: mods.contains(Modifiers::ALT),
        meta: mods.contains(Modifiers::META),
    }
}

#[cfg(feature = "aeon-servo")]
fn map_key_event(ev: &KeyboardEvent) -> aeon_servo::WebViewKeyEvent {
    let key_str = ev.key().to_string();
    let text = match ev.key() {
        Key::Character(s) => Some(s),
        _ => None,
    };
    aeon_servo::WebViewKeyEvent {
        key: key_str,
        code: ev.code().to_string(),
        text,
        modifiers: map_modifiers(ev.modifiers()),
        repeat: ev.is_auto_repeating(),
    }
}

/// 1:1 port of `src/components/AppBrowserPanel.tsx` backed by `aeon-servo`
/// (`data-aeon-gpu-surface`) inside `aeon-native`.
#[component]
pub fn AppBrowserPanel(
    name: String,
    origin: String,
    url: String,
    #[props(default)] surface_id: Option<String>,
    #[props(default = true)] visible: bool,
    #[props(default)] auto_launch_in_app: bool,
    #[props(default)] on_navigated: Option<EventHandler<(String, String)>>,
    #[props(default)] on_preview: Option<EventHandler<(String, String)>>,
    #[props(default)] on_open_external: Option<EventHandler<String>>,
    #[props(default)] on_switch_tab: Option<EventHandler<(String, String, String)>>,
    #[props(default)] on_close: Option<EventHandler<String>>,
) -> Element {
    let _ = auto_launch_in_app;
    #[cfg(feature = "aeon-servo")]
    let servo = try_use_context::<crate::servo_browser::ServoBrowserHost>();
    #[cfg(not(feature = "aeon-servo"))]
    let webview_services = try_use_context::<std::sync::Arc<AppServices>>();
    let browser_chart = use_aeon_machine::<AppBrowserMachine>();
    let page_chart = use_aeon_machine_with::<AppBrowserPageMachine>(AppBrowserPageInput {
        origin: origin.clone(),
        url: url.clone(),
    });
    let address_synced_url =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(String::new())));
    #[cfg(feature = "aeon-servo")]
    let servo_opened_key =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Option::<(String, String)>::None)));
    #[cfg(not(feature = "aeon-servo"))]
    let webview_opened_key =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Option::<(String, String)>::None)));
    let _ = page_chart.context().webview_rev;

    let trimmed_url = url.trim().to_string();
    let is_blank_home = trimmed_url.is_empty();
    let target = if is_blank_home {
        Ok((String::new(), String::new()))
    } else {
        decide_app_browser_target(&trimmed_url)
    };
    let close_orig = origin.clone();
    let (safe_url, initial_host) = match target {
        Ok(pair) => pair,
        Err(refusal_msg) => {
            let _ = browser_chart.state();
            return rsx! {
                div {
                    class: "nav-child-panel app-browser-panel",
                    "data-aeon-scope": "app-browser",
                    "data-aeon-state": "unavailable",
                    div { "data-aeon-part": "notice", role: "alert",
                        strong { "{name} cannot open here" }
                        span { "{refusal_msg}" }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click();
                                if let Some(cb) = on_close { cb.call(close_orig.clone()); }
                            },
                            button::Label { "Close tab" }
                        }
                    }
                }
            };
        }
    };

    let page_ctx = page_chart.context();
    let display_url = if !page_ctx.url.trim().is_empty() {
        page_ctx.url.clone()
    } else {
        safe_url.clone()
    };
    let display_name = if name.trim().is_empty() {
        if initial_host.is_empty() {
            "Browser".to_string()
        } else {
            initial_host.clone()
        }
    } else {
        name.clone()
    };
    let page_host = if display_url.is_empty() {
        initial_host.clone()
    } else {
        app_browser_page_host(&display_url)
    };

    // Keep inline address editor synced with the active page URL.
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

    let location_kind = if display_url.is_empty() || origin.is_empty() {
        AppBrowserLocation::App
    } else {
        app_browser_location(&origin, &display_url)
    };
    let location_attr = match location_kind {
        AppBrowserLocation::App => "app",
        AppBrowserLocation::Insecure => "insecure",
        AppBrowserLocation::Elsewhere => "elsewhere",
    };
    let location_title = if location_kind == AppBrowserLocation::Elsewhere {
        page_host.clone()
    } else {
        display_name.clone()
    };
    let location_subtitle = match location_kind {
        AppBrowserLocation::Elsewhere => format!("Not {display_name}"),
        AppBrowserLocation::Insecure => format!("Not secure · {page_host}"),
        AppBrowserLocation::App => page_host.clone(),
    };

    let history = page_ctx.history;
    let progress = page_ctx.progress;
    let failure_text = page_ctx.failure.clone().unwrap_or_default();
    let loading = matches!(page_chart.state(), AppBrowserPageState::Loading);
    let failed = matches!(page_chart.state(), AppBrowserPageState::Failed);
    let panel_state = page_chart.state().as_str();
    let gpu_surface_id = surface_id.unwrap_or_else(|| surface_id_for_origin(&origin));

    // Open/attach Servo surface once per (surface_id, safe_url) and sync visibility.
    #[cfg(feature = "aeon-servo")]
    {
        let servo_open = servo.clone();
        let sid_open = gpu_surface_id.clone();
        let open_url = safe_url.clone();
        let opened_key = servo_opened_key.clone();
        use_effect(move || {
            let Some(ref host) = servo_open else {
                return;
            };
            if open_url.is_empty() {
                return;
            }
            let key = (sid_open.clone(), open_url.clone());
            {
                let mut slot = opened_key.borrow_mut();
                if slot.as_ref() == Some(&key) {
                    return;
                }
                *slot = Some(key);
            }
            host.open_tab(&sid_open, &open_url);
        });

        if let Some(ref host) = servo {
            host.set_visible(&gpu_surface_id, visible);
        }

        if let Some(host) = servo.clone() {
            let sid_watch = gpu_surface_id.clone();
            let orig_watch = origin.clone();
            use_future(move || {
                let host = host.clone();
                let sid_watch = sid_watch.clone();
                let orig_watch = orig_watch.clone();
                let mut rx = host.subscribe();
                async move {
                    let mut last_url = String::new();
                    let mut was_loading = false;
                    let mut last_error: Option<String> = None;
                    loop {
                        if let Some(snap) = host.snapshot(&sid_watch) {
                            let hist = handcash_machines::app_browser_page::AppBrowserPageHistory {
                                back: snap.can_go_back,
                                forward: snap.can_go_forward,
                            };
                            if !snap.url.is_empty() && snap.url != last_url {
                                last_url = snap.url.clone();
                                page_chart.send(AppBrowserPageEvent::Navigated {
                                    url: snap.url.clone(),
                                    history: hist,
                                });
                                if let Some(cb) = on_navigated {
                                    cb.call((orig_watch.clone(), snap.url.clone()));
                                }
                            }
                            if let Some(err) = snap.load_error.clone() {
                                if last_error.as_deref() != Some(err.as_str()) {
                                    last_error = Some(err.clone());
                                    page_chart.send(AppBrowserPageEvent::Failed { description: err });
                                }
                            } else {
                                last_error = None;
                                if snap.loading {
                                    if !was_loading {
                                        page_chart.send(AppBrowserPageEvent::Loading);
                                    }
                                    if snap.progress > 0 {
                                        page_chart.send(AppBrowserPageEvent::Progress {
                                            value: f64::from(snap.progress),
                                        });
                                    }
                                    was_loading = true;
                                } else {
                                    if was_loading || matches!(page_chart.state(), AppBrowserPageState::Loading) {
                                        page_chart.send(AppBrowserPageEvent::Loaded { history: hist });
                                        if let Some(cb) = on_preview {
                                            if let Some(data_url) = host.capture_preview_data_url(&sid_watch, 720) {
                                                cb.call((orig_watch.clone(), data_url));
                                            }
                                        }
                                    }
                                    was_loading = false;
                                }
                            }
                            page_chart.send(AppBrowserPageEvent::WebviewTick);
                        }
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                }
            });
        }
    }
    #[cfg(not(feature = "aeon-servo"))]
    {
        let _ = on_preview;
        let wv_open_svc = webview_services.clone();
        let wv_open_origin = origin.clone();
        let wv_open_title = display_name.clone();
        let wv_open_url = safe_url.clone();
        let opened_key = webview_opened_key.clone();
        use_effect(move || {
            if !auto_launch_in_app || !visible || wv_open_url.is_empty() || wv_open_origin.is_empty() {
                return;
            }
            let Some(ref svc) = wv_open_svc else {
                return;
            };
            let key = (wv_open_origin.clone(), wv_open_url.clone());
            {
                let mut slot = opened_key.borrow_mut();
                if slot.as_ref() == Some(&key) {
                    return;
                }
                *slot = Some(key);
            }
            let bridge_url = svc.local_bridge_http_url();
            let solana = crate::solana::is_enabled(svc);
            if let Err(err) = svc.webview.open(&wv_open_origin, &wv_open_title, &wv_open_url, &bridge_url, solana) {
                page_chart.send(AppBrowserPageEvent::Failed { description: err });
            } else {
                page_chart.send(AppBrowserPageEvent::Loading);
            }
        });

        if let Some(svc) = webview_services.clone() {
            let orig_watch = origin.clone();
            use_future(move || {
                let svc = svc.clone();
                let orig_watch = orig_watch.clone();
                let mut rx = svc.webview.subscribe();
                async move {
                    let mut last_url = String::new();
                    let mut was_loading = false;
                    let mut last_error: Option<String> = None;
                    loop {
                        if let Some(snap) = svc.webview.snapshot(&orig_watch) {
                            let hist = handcash_machines::app_browser_page::AppBrowserPageHistory {
                                back: snap.active,
                                forward: snap.active,
                            };
                            if !snap.url.is_empty() && snap.url != last_url {
                                last_url = snap.url.clone();
                                page_chart.send(AppBrowserPageEvent::Navigated {
                                    url: snap.url.clone(),
                                    history: hist,
                                });
                                if let Some(cb) = on_navigated {
                                    cb.call((orig_watch.clone(), snap.url.clone()));
                                }
                            }
                            match snap.status {
                                crate::embedded_webview::EmbeddedWebviewStatus::Failed(err) => {
                                    if last_error.as_deref() != Some(err.as_str()) {
                                        last_error = Some(err.clone());
                                        page_chart.send(AppBrowserPageEvent::Failed { description: err });
                                    }
                                    was_loading = false;
                                }
                                crate::embedded_webview::EmbeddedWebviewStatus::Launching
                                | crate::embedded_webview::EmbeddedWebviewStatus::Loading => {
                                    last_error = None;
                                    if !was_loading {
                                        page_chart.send(AppBrowserPageEvent::Loading);
                                    }
                                    was_loading = true;
                                }
                                crate::embedded_webview::EmbeddedWebviewStatus::Ready => {
                                    last_error = None;
                                    if was_loading || matches!(page_chart.state(), AppBrowserPageState::Loading) {
                                        page_chart.send(AppBrowserPageEvent::Loaded { history: hist });
                                    }
                                    was_loading = false;
                                }
                                crate::embedded_webview::EmbeddedWebviewStatus::Idle
                                | crate::embedded_webview::EmbeddedWebviewStatus::Closed => {
                                    was_loading = false;
                                }
                            }
                            page_chart.send(AppBrowserPageEvent::WebviewTick);
                        }
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                }
            });
        }
    }
    let show_address_form = page_ctx.editing_address || is_blank_home;

    let ext_url = display_url.clone();
    let ext_url_fail = display_url.clone();
    let nav_origin = origin.clone();
    let progress_style = progress.map(|p| format!("width: {}%;", p.max(8)));
    #[cfg(not(feature = "aeon-servo"))]
    let (wv_back, wv_fwd, wv_stop, wv_reload, wv_nav, wv_retry, wv_focus) = (
        webview_services.clone(),
        webview_services.clone(),
        webview_services.clone(),
        webview_services.clone(),
        webview_services.clone(),
        webview_services.clone(),
        webview_services.clone(),
    );
    #[cfg(not(feature = "aeon-servo"))]
    let (wv_orig_back, wv_orig_fwd, wv_orig_stop, wv_orig_reload, wv_orig_nav, wv_orig_retry, wv_orig_focus) = (
        origin.clone(),
        origin.clone(),
        origin.clone(),
        origin.clone(),
        origin.clone(),
        origin.clone(),
        origin.clone(),
    );
    #[cfg(not(feature = "aeon-servo"))]
    let (wv_title_nav, wv_title_retry, wv_url_retry) = (
        display_name.clone(),
        display_name.clone(),
        display_url.clone(),
    );
    #[cfg(feature = "aeon-servo")]
    let (
        servo_back,
        servo_fwd,
        servo_stop,
        servo_reload,
        servo_nav,
        servo_retry,
        servo_move,
        servo_down,
        servo_up,
        servo_leave,
        servo_wheel,
        servo_kd,
        servo_ku,
        servo_focus,
        servo_blur,
    ) = (
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
        servo.clone(),
    );
    #[cfg(feature = "aeon-servo")]
    let (
        sid_back,
        sid_fwd,
        sid_stop,
        sid_reload,
        sid_nav,
        sid_retry,
        sid_move,
        sid_down,
        sid_up,
        sid_leave,
        sid_wheel,
        sid_kd,
        sid_ku,
        sid_focus,
        sid_blur,
    ) = (
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
        gpu_surface_id.clone(),
    );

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
                        disabled: !history.back,
                        onclick: move |_| { crate::sound::click();
                            page_chart.send(AppBrowserPageEvent::Back);
                            #[cfg(feature = "aeon-servo")]
                            if let Some(ref host) = servo_back {
                                host.go_back(&sid_back);
                            }
                            #[cfg(not(feature = "aeon-servo"))]
                            if let Some(ref svc) = wv_back {
                                let _ = svc.webview.send_command(&wv_orig_back, crate::embedded_webview::WebviewCommand::Back);
                            }
                        },
                        BackIcon { size: 16 }
                    }
                    button {
                        r#type: "button",
                        class: "app-browser-forward",
                        aria_label: "Forward",
                        title: "Forward",
                        disabled: !history.forward,
                        onclick: move |_| { crate::sound::click();
                            page_chart.send(AppBrowserPageEvent::Forward);
                            #[cfg(feature = "aeon-servo")]
                            if let Some(ref host) = servo_fwd {
                                host.go_forward(&sid_fwd);
                            }
                            #[cfg(not(feature = "aeon-servo"))]
                            if let Some(ref svc) = wv_fwd {
                                let _ = svc.webview.send_command(&wv_orig_fwd, crate::embedded_webview::WebviewCommand::Forward);
                            }
                        },
                        BackIcon { size: 16 }
                    }
                    if loading {
                        button {
                            r#type: "button",
                            aria_label: "Stop loading",
                            title: "Stop loading",
                            onclick: move |_| { crate::sound::click();
                                page_chart.send(AppBrowserPageEvent::Stop);
                                #[cfg(feature = "aeon-servo")]
                                if let Some(ref host) = servo_stop {
                                    host.stop(&sid_stop);
                                }
                                #[cfg(not(feature = "aeon-servo"))]
                                if let Some(ref svc) = wv_stop {
                                    let _ = svc.webview.send_command(&wv_orig_stop, crate::embedded_webview::WebviewCommand::Stop);
                                }
                            },
                            CloseIcon { size: 16 }
                        }
                    } else {
                        button {
                            r#type: "button",
                            aria_label: "Reload",
                            title: "Reload",
                            disabled: display_url.is_empty(),
                            onclick: move |_| { crate::sound::click();
                                page_chart.send(AppBrowserPageEvent::Reload);
                                #[cfg(feature = "aeon-servo")]
                                if let Some(ref host) = servo_reload {
                                    host.reload(&sid_reload);
                                }
                                #[cfg(not(feature = "aeon-servo"))]
                                if let Some(ref svc) = wv_reload {
                                    let _ = svc.webview.send_command(&wv_orig_reload, crate::embedded_webview::WebviewCommand::Reload);
                                }
                            },
                            RefreshIcon { size: 16 }
                        }
                    }
                }
                if show_address_form {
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
                            page_chart.send(AppBrowserPageEvent::SetEditingAddress(false));
                            browser_chart.send(AppBrowserEvent::OpenDone { ok: true, error: None });
                            if next_origin == nav_origin || nav_origin.is_empty() {
                                #[cfg(feature = "aeon-servo")]
                                if let Some(ref host) = servo_nav {
                                    host.load_url(&sid_nav, &next_url);
                                }
                                #[cfg(not(feature = "aeon-servo"))]
                                if let Some(ref svc) = wv_nav {
                                    if svc.webview.send_command(&wv_orig_nav, crate::embedded_webview::WebviewCommand::Navigate { url: next_url.clone() }).is_err() {
                                        let bridge_url = svc.local_bridge_http_url();
                                        let solana = crate::solana::is_enabled(svc);
                                        let _ = svc.webview.open(&wv_orig_nav, &wv_title_nav, &next_url, &bridge_url, solana);
                                    }
                                }
                                page_chart.send(AppBrowserPageEvent::Loading);
                                page_chart.send(AppBrowserPageEvent::Navigated {
                                    url: next_url.clone(),
                                    history,
                                });
                                if let Some(cb) = on_navigated {
                                    cb.call((next_origin.clone(), next_url.clone()));
                                }
                                if nav_origin.is_empty() {
                                    if let Some(cb) = on_switch_tab {
                                        cb.call((next_origin, next_host, next_url));
                                    }
                                }
                            } else if let Some(cb) = on_switch_tab {
                                cb.call((next_origin, next_host, next_url));
                            }
                        },
                        if location_kind == AppBrowserLocation::App {
                            LockIcon { size: 13 }
                        } else {
                            WarningIcon { size: 13 }
                        }
                        input {
                            class: "app-browser-address-input mono",
                            r#type: "text",
                            aria_label: "Web address",
                            placeholder: "Enter a web address (e.g. market.handcash.io)",
                            value: "{address_input}",
                            oninput: move |ev| {
                                browser_chart.send(AppBrowserEvent::Type { value: ev.value() });
                            },
                            onkeydown: move |ev| {
                                if ev.key() == Key::Escape && !is_blank_home {
                                    page_chart.send(AppBrowserPageEvent::SetEditingAddress(false));
                                }
                            },
                        }
                    }
                } else {
                    div {
                        class: "app-browser-location",
                        "data-aeon-part": "location",
                        "data-aeon-state": location_attr,
                        title: "{display_url}",
                        onclick: move |_| { crate::sound::click(); page_chart.send(AppBrowserPageEvent::SetEditingAddress(true)) },
                        strong {
                            if location_kind == AppBrowserLocation::App {
                                LockIcon { size: 11 }
                            } else {
                                WarningIcon { size: 11 }
                            }
                            span { "{location_title}" }
                        }
                        span { "{location_subtitle}" }
                    }
                }
                div { class: "app-browser-navigation",
                    button {
                        r#type: "button",
                        aria_label: "Open in system browser",
                        title: "Open in system browser",
                        disabled: ext_url.is_empty(),
                        onclick: move |_| { crate::sound::click();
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
                        aria_label: "Close {display_name} tab",
                        title: "Close tab",
                        onclick: move |_| { crate::sound::click();
                            if let Some(cb) = on_close {
                                cb.call(close_orig.clone());
                            }
                        },
                        CloseIcon { size: 16 }
                    }
                }
            }
            if let Some(err) = address_error {
                div { class: "app-browser-address-error", role: "alert", "{err}" }
            }
            div { class: "app-browser-stage",
                div {
                    class: "app-browser-content",
                    "data-aeon-gpu-surface": "{gpu_surface_id}",
                    tabindex: "0",
                    aria_busy: loading,
                    onmousemove: move |ev: MouseEvent| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_move {
                            let p = ev.element_coordinates();
                            host.pointer_move(&sid_move, p.x as f32, p.y as f32);
                        }
                        #[cfg(not(feature = "aeon-servo"))]
                        let _ = ev;
                    },
                    onmousedown: move |ev: MouseEvent| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_down {
                            let p = ev.element_coordinates();
                            host.set_focused(&sid_down, true);
                            host.pointer_down(
                                &sid_down,
                                map_mouse_button(ev.trigger_button()),
                                p.x as f32,
                                p.y as f32,
                            );
                        }
                        #[cfg(not(feature = "aeon-servo"))]
                        if let Some(ref svc) = wv_focus {
                            let _ = svc.webview.send_command(&wv_orig_focus, crate::embedded_webview::WebviewCommand::Focus);
                        }
                        #[cfg(not(feature = "aeon-servo"))]
                        let _ = ev;
                    },
                    onmouseup: move |ev: MouseEvent| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_up {
                            let p = ev.element_coordinates();
                            host.pointer_up(
                                &sid_up,
                                map_mouse_button(ev.trigger_button()),
                                p.x as f32,
                                p.y as f32,
                            );
                        }
                        #[cfg(not(feature = "aeon-servo"))]
                        let _ = ev;
                    },
                    onmouseleave: move |_| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_leave {
                            host.pointer_leave(&sid_leave);
                        }
                    },
                    onwheel: move |ev: WheelEvent| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_wheel {
                            let d = ev.delta().strip_units();
                            let p = ev.element_coordinates();
                            host.wheel(
                                &sid_wheel,
                                d.x as f32,
                                d.y as f32,
                                p.x as f32,
                                p.y as f32,
                                map_modifiers(ev.modifiers()),
                            );
                        }
                        #[cfg(not(feature = "aeon-servo"))]
                        let _ = ev;
                    },
                    onkeydown: move |ev: KeyboardEvent| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_kd {
                            ev.prevent_default();
                            host.key_down(&sid_kd, map_key_event(&ev));
                        }
                        #[cfg(not(feature = "aeon-servo"))]
                        let _ = ev;
                    },
                    onkeyup: move |ev: KeyboardEvent| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_ku {
                            host.key_up(&sid_ku, map_key_event(&ev));
                        }
                        #[cfg(not(feature = "aeon-servo"))]
                        let _ = ev;
                    },
                    onfocus: move |_| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_focus {
                            host.set_focused(&sid_focus, true);
                        }
                    },
                    onblur: move |_| {
                        #[cfg(feature = "aeon-servo")]
                        if let Some(ref host) = servo_blur {
                            host.set_focused(&sid_blur, false);
                        }
                    },
                }
                if failed {
                    div { "data-aeon-part": "notice", role: "alert",
                        strong { "{display_name} could not be opened" }
                        span { "{failure_text}" }
                        div { "data-aeon-part": "notice-actions",
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary",
                                onclick: move |_| { crate::sound::click();
                                    page_chart.send(AppBrowserPageEvent::Retry);
                                    #[cfg(feature = "aeon-servo")]
                                    if let Some(ref host) = servo_retry {
                                        host.reload(&sid_retry);
                                    }
                                    #[cfg(not(feature = "aeon-servo"))]
                                    if let Some(ref svc) = wv_retry {
                                        if svc.webview.send_command(&wv_orig_retry, crate::embedded_webview::WebviewCommand::Reload).is_err() && !wv_url_retry.is_empty() {
                                            let bridge_url = svc.local_bridge_http_url();
                                            let solana = crate::solana::is_enabled(svc);
                                            if let Err(err) = svc.webview.open(&wv_orig_retry, &wv_title_retry, &wv_url_retry, &bridge_url, solana) {
                                                page_chart.send(AppBrowserPageEvent::Failed { description: err });
                                            }
                                        }
                                    }
                                },
                                button::Label { "Try again" }
                            }
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: move |_| { crate::sound::click();
                                    if !ext_url_fail.is_empty() {
                                        if let Some(cb) = on_open_external {
                                            cb.call(ext_url_fail.clone());
                                        } else {
                                            let _ = crate::native_services::launch_app_browser_window(&ext_url_fail);
                                        }
                                    }
                                },
                                button::Label { "Open in browser" }
                            }
                        }
                    }
                }
                if loading {
                    span {
                        "data-aeon-part": "progress",
                        "data-aeon-state": if progress.is_none() { "indeterminate" } else { "determinate" },
                        style: progress_style,
                        aria_hidden: "true",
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

    #[test]
    fn app_browser_panel_ssr_matches_ts_markup_and_gpu_surface() {
        fn valid_host() -> Element {
            rsx! {
                AppBrowserPanel {
                    name: "HandCash Market".to_string(),
                    origin: "https://market.handcash.io".to_string(),
                    url: "https://market.handcash.io/items".to_string(),
                }
            }
        }
        let mut dom = VirtualDom::new(valid_host);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("app-browser-toolbar"));
        assert!(html.contains("app-browser-location"));
        assert!(html.contains("HandCash Market"));
        assert!(html.contains("market.handcash.io"));
        assert!(html.contains(r#"data-aeon-gpu-surface="hc-browser-"#));
        assert!(!html.contains("Focus in-app window"), "placeholder banner must be gone");

        fn invalid_host() -> Element {
            rsx! {
                AppBrowserPanel {
                    name: "Bad App".to_string(),
                    origin: "javascript:alert(1)".to_string(),
                    url: "javascript:alert(1)".to_string(),
                }
            }
        }
        let mut dom2 = VirtualDom::new(invalid_host);
        dom2.rebuild_in_place();
        let html2 = dioxus_ssr::render(&dom2);
        assert!(html2.contains(r#"data-aeon-state="unavailable""#));
        assert!(html2.contains("Bad App cannot open here"));
        assert!(html2.contains("Close tab"));
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn app_browser_visual_render_parity_snapshots() {
        use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
        use crate::theme::{cached_theme_override_css, HandCashThemeProvider, ResolvedTheme};
        use aeon_native::AeonNativeSession;
        use std::path::Path;

        crate::theme::register_bundled_fonts();
        let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.alignity/renders");
        let _ = std::fs::create_dir_all(&out_dir);

        fn panel_host() -> Element {
            let resolved = ResolvedTheme::dark_handcash();
            let override_css = cached_theme_override_css(&resolved);
            rsx! {
                HandCashThemeProvider {
                    mode: resolved.mode,
                    style { "{SCOPED_SHEETS.as_str()}" }
                    style { "{override_css}" }
                    div {
                        class: ROOT_CLASSES,
                        "data-hc": "",
                        "data-aeon-mode": resolved.mode.as_str(),
                        "data-aeon-platform": PLATFORM,
                        style: "width:100%;height:100%;display:flex;flex-direction:column;",
                        AppBrowserPanel {
                            name: "HandCash Market".to_string(),
                            origin: "https://market.handcash.io".to_string(),
                            url: "https://market.handcash.io/items".to_string(),
                        }
                    }
                }
            }
        }
        let mut session = AeonNativeSession::new(panel_host, 960.0, 640.0);
        session.sync();
        let panel_png = out_dir.join("browser-panel-parity.png");
        session.save_png(&panel_png).expect("render browser-panel-parity.png");
        assert!(std::fs::metadata(&panel_png).unwrap().len() > 1000);

        fn tabs_host() -> Element {
            let resolved = ResolvedTheme::dark_handcash();
            let override_css = cached_theme_override_css(&resolved);
            let tabs = vec![
                BrowserTabEntry {
                    origin: "https://market.handcash.io".to_string(),
                    name: "HandCash Market".to_string(),
                    url: "https://market.handcash.io/items".to_string(),
                    preview_data_url: None,
                },
                BrowserTabEntry {
                    origin: "https://handcash.io".to_string(),
                    name: "HandCash".to_string(),
                    url: "https://handcash.io/".to_string(),
                    preview_data_url: None,
                },
            ];
            rsx! {
                HandCashThemeProvider {
                    mode: resolved.mode,
                    style { "{SCOPED_SHEETS.as_str()}" }
                    style { "{override_css}" }
                    div {
                        class: ROOT_CLASSES,
                        "data-hc": "",
                        "data-aeon-mode": resolved.mode.as_str(),
                        "data-aeon-platform": PLATFORM,
                        style: "width:100%;height:100%;position:relative;",
                        AppBrowserTabSwitcher {
                            tabs,
                            active_origin: Some("https://market.handcash.io".to_string()),
                            on_select: move |_| {},
                            on_close: move |_| {},
                            on_done: move |_| {},
                        }
                    }
                }
            }
        }
        let mut session2 = AeonNativeSession::new(tabs_host, 960.0, 640.0);
        session2.sync();
        let tabs_png = out_dir.join("browser-tab-switcher-parity.png");
        session2.save_png(&tabs_png).expect("render browser-tab-switcher-parity.png");
        assert!(std::fs::metadata(&tabs_png).unwrap().len() > 1000);
    }
}
