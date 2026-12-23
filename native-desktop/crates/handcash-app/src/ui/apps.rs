// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of HandCash Desktop Connected Apps, App Launcher Grid, Notes & Developer Keys:
//! - `src/components/ConnectedAppsPanel.tsx`
//! - `src/components/AppLauncherGrid.tsx`
//! - `src/components/AppAvatar.tsx`
//! - `src/components/AppDetailsPanel.tsx`
//! - `src/components/NotesPanel.tsx`
//! - `src/components/DevKeysPanel.tsx`

use crate::browser_tabs::BrowserTabsStore;
use crate::icons::{
    CheckIcon, CodeIcon, CopyIcon, EyeIcon, EyeOffIcon, FileIcon, GlobeIcon, KeyIcon,
    LaunchIcon, SettingsIcon, ViewGridIcon,
};
use crate::machines::{CollectionView, NavChild, ToastNotice};
use crate::state::{
    copy_to_clipboard, format_relative_time, note_title, now_ms,
    AppServices, ConnectedAppRecord, WalletSnapshot,
};
use crate::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, DockSpec, DockTrigger};
use crate::ui::collectables::CollectionViewToggle;
use crate::ui::EmptyState;
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::button;
use dioxus::prelude::*;
use handcash_machines::app_launcher::{AppLauncherEvent, AppLauncherMachine};
use handcash_machines::async_action::{
    AsyncActionConfirm, AsyncActionEvent, AsyncActionMachine, AsyncActionState,
};
use handcash_machines::dev_keys_panel::{
    DevKeysPanelEvent, DevKeysPanelMachine, DevKeysPanelState,
};
use handcash_machines::grant_expiry::{GrantExpiryInput, GrantExpiryMachine, GrantExpiryState};
use handcash_machines::notes::{Note as MachineNote, NotesEvent, NotesMachine, NotesState};
use std::sync::Arc;

fn app_title(app: &ConnectedAppRecord) -> String {
    if !app.name.trim().is_empty() {
        return app.name.trim().to_string();
    }
    app.origin
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string()
}

fn app_initials(origin: &str) -> String {
    let host = origin
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    host.chars()
        .next()
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_else(|| "A".into())
}

/// Normalize an app origin into a fetchable favicon URL (supports both full http(s) origins
/// and bare hostnames stored on activity rows).
pub(crate) fn app_favicon_url(origin: &str) -> Option<String> {
    let trimmed = origin.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return Some(format!("{trimmed}/favicon.ico"));
    }
    if trimmed.contains('.') && !trimmed.contains(char::is_whitespace) && !trimmed.contains('/') {
        return Some(format!("https://{trimmed}/favicon.ico"));
    }
    None
}

/// Canonical identity seed for a connected app: uses its cryptographic app key when
/// `origin` is an `app:<pubkey>` principal, otherwise the normalized origin host.
fn app_identity_id(origin: &str) -> String {
    if let Some(key) = crate::app_identity_auth::parse_app_principal_key(origin) {
        return key;
    }
    let trimmed = origin
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        origin.trim().to_string()
    }
}

/// 1:1 port of `src/components/AppAvatar.tsx`.
#[component]
pub fn AppAvatar(
    origin: String,
    name: String,
    #[props(default = "md")] size: &'static str,
    #[props(default = false)] embedded: bool,
) -> Element {
    let identicon_size = match size {
        "lg" => 64,
        "sm" => 36,
        "xs" => 16,
        _ => 48,
    };
    let icon_url = app_favicon_url(&origin);
    let initials = app_initials(&origin);
    let identity_id = app_identity_id(&origin);
    let avatar_class = if embedded {
        format!("app-avatar app-avatar-{size} app-avatar-embedded")
    } else {
        format!("app-avatar app-avatar-{size}")
    };
    #[cfg(feature = "aeon")]
    {
        let load_state = crate::ui::artwork::use_avatar_load_state(icon_url.clone(), 96);
        let (cur_state, pixels, has_transparency) = match load_state {
            crate::ui::artwork::AvatarLoadState::Loading => ("loading", None, false),
            crate::ui::artwork::AvatarLoadState::Ready {
                image,
                has_transparency,
            } => ("ready", Some(image), has_transparency),
            crate::ui::artwork::AvatarLoadState::Fallback => ("fallback", None, false),
        };
        let src_attr = icon_url.unwrap_or_default();
        return rsx! {
            div {
                class: "{avatar_class}",
                "data-aeon-part": "avatar",
                "data-aeon-state": cur_state,
                "data-icon-transparent": if has_transparency { Some("true") } else { None },
                title: "{name}",
                if cur_state == "ready" {
                    img {
                        class: "app-avatar-img is-ready",
                        src: "{src_attr}",
                        "aeon-image": pixels,
                        alt: "",
                    }
                } else {
                    span {
                        class: "app-avatar-fallback",
                        aria_label: "{initials}",
                        crate::ui::primitives::ProfileIdenticon {
                            id: identity_id.clone(),
                            size: identicon_size,
                        }
                    }
                }
            }
        };
    }
    #[cfg(not(feature = "aeon"))]
    {
        let has_http = icon_url.is_some();
        let src_attr = icon_url.unwrap_or_default();
        let mut state = use_signal(move || if has_http { "loading" } else { "fallback" });
        let cur_state = *state.read();
        rsx! {
            div {
                class: "{avatar_class}",
                "data-aeon-part": "avatar",
                "data-aeon-state": cur_state,
                title: "{name}",
                if cur_state != "ready" {
                    span {
                        class: "app-avatar-fallback",
                        aria_label: "{initials}",
                        crate::ui::primitives::ProfileIdenticon {
                            id: identity_id.clone(),
                            size: identicon_size,
                        }
                    }
                }
                if cur_state != "fallback" {
                    img {
                        class: if cur_state == "ready" { "app-avatar-img is-ready" } else { "app-avatar-img" },
                        src: "{src_attr}",
                        alt: "",
                        onload: move |_| state.set("ready"),
                        onerror: move |_| state.set("fallback"),
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/GrantExpiryLine.tsx`.
#[component]
pub fn GrantExpiryLine(#[props(default)] expires_at: Option<i64>) -> Element {
    let now = now_ms();
    let expiry = use_aeon_machine_with::<GrantExpiryMachine>(GrantExpiryInput { expires_at, now });
    let expiry_state = expiry.state();
    let state_attr = expiry.state_attr();
    let text = match (expiry_state, expires_at) {
        (_, None) => "Connected until you disconnect".to_string(),
        (GrantExpiryState::Expired | GrantExpiryState::Revoked, _) => "Expired".to_string(),
        (_, Some(ts)) => {
            let rem_ms = ts.saturating_sub(now);
            let mins = (rem_ms / 60_000).max(1);
            if mins < 60 {
                format!("Expires in {mins}m")
            } else if mins < 24 * 60 {
                format!("Expires in {}h", mins / 60)
            } else {
                format!("Expires in {}d", mins / (24 * 60))
            }
        }
    };
    rsx! {
        p {
            class: "grant-expiry",
            "data-aeon-scope": "grant-expiry",
            "data-aeon-state": "{state_attr}",
            "{text}"
        }
    }
}

/// 1:1 port of `src/components/ScopeIcon.tsx`.
#[component]
pub fn ScopeIcon(scope_id: String, #[props(default = 13)] size: u32) -> Element {
    match scope_id.as_str() {
        "auto-pay" => rsx! { crate::icons::CoinGlyphIcon { size } },
        "receive" => rsx! { crate::icons::ReceiveIcon { size } },
        "items" | "tokens" => rsx! { crate::icons::CollectablesIcon { size } },
        _ => rsx! { crate::icons::EyeIcon { size } },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LauncherTileKind {
    NativeNotes,
    PeerApp(ConnectedAppRecord),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LauncherTile {
    id: String,
    label: String,
    subtitle: String,
    kind: LauncherTileKind,
}

impl LauncherTile {
    fn kind_attr(&self) -> &'static str {
        match self.kind {
            LauncherTileKind::NativeNotes => "native",
            LauncherTileKind::PeerApp(_) => "peer",
        }
    }
}

fn open_launcher_tile(kind: &LauncherTileKind, mut nav_child: Signal<Option<NavChild>>) {
    match kind {
        LauncherTileKind::NativeNotes => {
            nav_child.set(Some(NavChild::Notes));
        }
        LauncherTileKind::PeerApp(app) => {
            if let Ok((safe_url, _)) = crate::ui::app_browser::decide_app_browser_target(&app.origin) {
                nav_child.set(Some(NavChild::AppLaunch {
                    origin: app.origin.clone(),
                    name: app_title(app),
                    url: safe_url,
                }));
            } else {
                nav_child.set(Some(NavChild::AppDetails(app.origin.clone())));
            }
        }
    }
}

fn dock_spec_for_tile(kind: &LauncherTileKind) -> DockSpec {
    match kind {
        LauncherTileKind::NativeNotes => DockSpec {
            aria_label: "Notes app actions",
            secondary: Some(DockActionSpec::new(
                "cancel-app",
                "Cancel",
                ActionTone::Secondary,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new(
                "open-app",
                "Open Notes",
                ActionTone::Primary,
                ActionIcon::Launch,
            )
            .short_label("Open"),
        },
        LauncherTileKind::PeerApp(app) => {
            let has_home = crate::ui::app_browser::decide_app_browser_target(&app.origin).is_ok();
            DockSpec::three(
                "App actions",
                DockActionSpec::new(
                    "cancel-app",
                    "Cancel",
                    ActionTone::Secondary,
                    ActionIcon::Close,
                ),
                DockActionSpec::new(
                    "manage-app",
                    "Manage",
                    ActionTone::Secondary,
                    ActionIcon::Settings,
                ),
                DockActionSpec::new(
                    "open-app",
                    "Open",
                    ActionTone::Primary,
                    ActionIcon::Launch,
                )
                .disabled(!has_home),
            )
        }
    }
}

/// Connected Apps launcher & list (Notes + connected peer apps; leverages WalletActionDock).
#[component]
pub fn ConnectedAppsPanel(
    snap: WalletSnapshot,
    view: Signal<CollectionView>,
    mut nav_child: Signal<Option<NavChild>>,
    #[props(default)] query_ext: Option<Signal<String>>,
    #[props(default)] browser_tabs: Option<Signal<BrowserTabsStore>>,
    #[props(default = true)] is_visible: bool,
    #[props(default)] focused_tile_ext: Option<Signal<Option<String>>>,
) -> Element {
    let _ = snap;
    let services = use_context::<Arc<AppServices>>();
    let local_query = use_signal(String::new);
    let mut query = query_ext.unwrap_or(local_query);
    let launcher = use_aeon_machine::<AppLauncherMachine>();

    let apps = services.list_connected_apps();
    let q = query.read().trim().to_ascii_lowercase();
    let cur_view = *view.read();
    let show_notes = q.is_empty() || "notes".contains(&q);
    let filtered_apps: Vec<ConnectedAppRecord> = apps
        .iter()
        .filter(|a| {
            q.is_empty()
                || a.name.to_ascii_lowercase().contains(&q)
                || a.origin.to_ascii_lowercase().contains(&q)
        })
        .cloned()
        .collect();

    let mut tiles = Vec::new();
    if show_notes {
        tiles.push(LauncherTile {
            id: "native:notes".into(),
            label: "Notes".into(),
            subtitle: "Private device notes".into(),
            kind: LauncherTileKind::NativeNotes,
        });
    }
    for app in filtered_apps.iter() {
        let host = app
            .origin
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_string();
        tiles.push(LauncherTile {
            id: format!("peer:{}", app.origin),
            label: app_title(app),
            subtitle: host,
            kind: LauncherTileKind::PeerApp(app.clone()),
        });
    }

    let raw_focused = launcher.context().focused;
    if (!is_visible || cur_view != CollectionView::Grid) && raw_focused.is_some() {
        launcher.send(AppLauncherEvent::Dismiss);
    }
    let cur_focused = if is_visible && cur_view == CollectionView::Grid {
        raw_focused.filter(|id| tiles.iter().any(|t| t.id == *id))
    } else {
        None
    };
    if let Some(mut ext) = focused_tile_ext {
        if *ext.peek() != cur_focused {
            ext.set(cur_focused.clone());
        }
    }

    let focused_tile = cur_focused
        .as_deref()
        .and_then(|id| tiles.iter().find(|t| t.id == id))
        .cloned();
    let dock = crate::ui::chrome::WalletActionDock::try_use();
    let has_dock = dock.is_some();
    let desired_dock = if is_visible {
        focused_tile.as_ref().map(|tile| dock_spec_for_tile(&tile.kind))
    } else {
        None
    };
    let focused_for_dock = focused_tile.clone();
    let _on_dock_action = crate::ui::chrome::use_wallet_action_dock(
        if is_visible { dock } else { None },
        desired_dock,
        move |action_id| {
            if !is_visible {
                return;
            }
            match action_id {
                "cancel-app" => launcher.send(AppLauncherEvent::Dismiss),
                "manage-app" => {
                    if let Some(LauncherTile {
                        kind: LauncherTileKind::PeerApp(ref app),
                        ..
                    }) = focused_for_dock
                    {
                        launcher.send(AppLauncherEvent::Dismiss);
                        nav_child.set(Some(NavChild::AppDetails(app.origin.clone())));
                    }
                }
                "open-app" => {
                    if let Some(ref tile) = focused_for_dock {
                        launcher.send(AppLauncherEvent::Dismiss);
                        open_launcher_tile(&tile.kind, nav_child);
                    }
                }
                _ => {}
            }
        },
    );

    let launcher_state_attr = launcher.state_attr();
    let open_tab_count = browser_tabs
        .map(|bt| bt.read().open_tab_count())
        .unwrap_or(0);
    let typed_web_target = crate::embedded_webview::origin_and_host_for_url(query.read().as_str());

    rsx! {
        div {
            class: "nav-section-body nav-section-with-scroll",
            "data-aeon-scope": "connected-apps",
            "data-aeon-state": cur_view.as_str(),

            div { class: "connected-panel-head",
                h2 { "Apps" }
                crate::ui::primitives::TitlebarActions {
                    section: crate::machines::NavSection::Apps,
                    class: "connected-panel-head-actions",
                    crate::ui::primitives::PanelFilter {
                        id: "apps-search-input".to_string(),
                        label: "Search apps or web address".to_string(),
                        placeholder: "App or web address…".to_string(),
                        value: query.read().clone(),
                        on_value_change: move |next| query.set(next),
                        shown: filtered_apps.len(),
                        total: apps.len(),
                        menu_key: Some("apps-search"),
                    }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "wallet-nav-chrome-btn connected-app-tabs-button",
                        aria_label: format!(
                            "Show {open_tab_count} open web {}",
                            if open_tab_count == 1 { "page" } else { "pages" }
                        ),
                        title: "Open web pages",
                        disabled: open_tab_count == 0,
                        onclick: move |_| { crate::sound::click();
                            if let Some(mut bt) = browser_tabs {
                                bt.write().set_tab_switcher_open(true);
                            }
                        },
                        ViewGridIcon { size: 16 }
                        span { "{open_tab_count}" }
                    }
                    button {
                        r#type: "button",
                        class: "wallet-nav-chrome-btn",
                        aria_label: "Developer keys",
                        title: "Developer keys",
                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::DevKeys)) },
                        CodeIcon { size: 16 }
                    }
                    CollectionViewToggle { view }
                }
            }

            if let Some((target_url, target_origin, target_host)) = typed_web_target {
                {
                    let open_url = target_url.clone();
                    let open_origin = target_origin.clone();
                    let open_host = target_host.clone();
                    let open_desc = "In the wallet browser";
                    rsx! {
                        ul { class: "settings-list apps-search-open",
                            li {
                                button {
                                    r#type: "button",
                                    class: "settings-row",
                                    onclick: move |_| { crate::sound::click();
                                        query.set(String::new());
                                        if let Some(mut bt) = browser_tabs {
                                            bt.write().open_tab(
                                                open_origin.clone(),
                                                open_host.clone(),
                                                open_url.clone(),
                                            );
                                        }
                                        nav_child.set(Some(NavChild::AppBrowser {
                                            origin: open_origin.clone(),
                                            name: open_host.clone(),
                                            url: open_url.clone(),
                                        }));
                                    },
                                    GlobeIcon { size: 20 }
                                    div { class: "settings-row-copy",
                                        strong { "Open {target_host}" }
                                        span { class: "settings-row-desc", "{open_desc}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if cur_view == CollectionView::Grid {
                div { class: "nav-section-scroll-body",
                    if tiles.is_empty() {
                        div { class: "friends-empty",
                            strong { "No apps found" }
                            span { "Try another name or origin." }
                        }
                    } else {
                        ul {
                            "data-aeon-scope": "app-launcher",
                            "data-aeon-state": "{launcher_state_attr}",
                            for tile in tiles.iter() {
                                {
                                    let tid = tile.id.clone();
                                    let tlabel = tile.label.clone();
                                    let tsub = tile.subtitle.clone();
                                    let tkind = tile.kind.clone();
                                    let tkind_dock = tile.kind.clone();
                                    let tkind_panel = tile.kind.clone();
                                    let tkind_open = tile.kind.clone();
                                    let kind_attr = tile.kind_attr();
                                    let is_open = cur_focused.as_deref() == Some(tile.id.as_str());
                                    let cell_state = if is_open { "focused" } else { "idle" };
                                    let aria_lbl = if is_open {
                                        format!("Open {tlabel}")
                                    } else {
                                        tlabel.clone()
                                    };
                                    let peer_origin = match &tile.kind {
                                        LauncherTileKind::PeerApp(a) => Some(a.origin.clone()),
                                        LauncherTileKind::NativeNotes => None,
                                    };
                                    let peer_principal_key = peer_origin
                                        .as_deref()
                                        .and_then(crate::app_identity_auth::parse_app_principal_key);
                                    let icon_el = match &tile.kind {
                                        LauncherTileKind::PeerApp(a) => rsx! {
                                            AppAvatar { origin: a.origin.clone(), name: tlabel.clone(), size: "md" }
                                        },
                                        LauncherTileKind::NativeNotes => rsx! {
                                            span { class: "app-launcher-glyph", "aria-hidden": "true",
                                                FileIcon { size: 22 }
                                            }
                                        },
                                    };
                                    let icon_el_panel = match &tile.kind {
                                        LauncherTileKind::PeerApp(a) => rsx! {
                                            AppAvatar { origin: a.origin.clone(), name: tlabel.clone(), size: "md" }
                                        },
                                        LauncherTileKind::NativeNotes => rsx! {
                                            span { class: "app-launcher-glyph", "aria-hidden": "true",
                                                FileIcon { size: 22 }
                                            }
                                        },
                                    };

                                    rsx! {
                                        li {
                                            key: "{tid}",
                                            "data-aeon-part": "cell",
                                            "data-aeon-state": "{cell_state}",
                                            style: if is_open { "grid-column: span 3;" } else { "" },
                                            button {
                                                r#type: "button",
                                                "data-aeon-part": "tile",
                                                "data-kind": "{kind_attr}",
                                                aria_label: "{aria_lbl}",
                                                aria_expanded: is_open,
                                                title: "{tlabel}",
                                                onclick: move |_| { crate::sound::click();
                                                    launcher.send(AppLauncherEvent::Tap { id: tid.clone() });
                                                    if is_open {
                                                        if let Some(mut ext) = focused_tile_ext {
                                                            ext.set(None);
                                                        }
                                                        if let Some(mut d) = dock {
                                                            d.clear();
                                                        }
                                                        open_launcher_tile(&tkind, nav_child);
                                                    } else {
                                                        if let Some(mut ext) = focused_tile_ext {
                                                            ext.set(Some(tid.clone()));
                                                        }
                                                        if let Some(mut d) = dock {
                                                            d.set(Some(dock_spec_for_tile(&tkind_dock)));
                                                        }
                                                    }
                                                },
                                                span { class: "app-launcher-icon-frame",
                                                    {icon_el}
                                                }
                                            }
                                            if is_open {
                                                div {
                                                    "data-aeon-part": "panel",
                                                    onclick: move |_| { crate::sound::click();
                                                        if has_dock {
                                                            launcher.send(AppLauncherEvent::Dismiss);
                                                            open_launcher_tile(&tkind_panel, nav_child);
                                                        }
                                                    },
                                                    span { class: "app-launcher-icon-frame",
                                                        {icon_el_panel}
                                                    }
                                                    div { "data-aeon-part": "body",
                                                        span { "data-aeon-part": "label",
                                                            crate::ui::primitives::TextOverflowCarousel {
                                                                label: tlabel.clone(),
                                                                class: "app-launcher-label-text".to_string(),
                                                                max_fit_chars: 14,
                                                            }
                                                        }
                                                        if has_dock {
                                                            if let Some(ref principal_key) = peer_principal_key {
                                                                crate::ui::primitives::ProfileFingerprint {
                                                                    id: principal_key.clone(),
                                                                    class: Some("app-launcher-identity-pill".to_string()),
                                                                }
                                                            } else {
                                                                span { "data-aeon-part": "subtitle", "{tsub}" }
                                                            }
                                                        } else {
                                                            div { "data-aeon-part": "actions",
                                                                if let Some(orig) = peer_origin {
                                                                    button::Root {
                                                                        variant: button::ButtonVariant::Ghost,
                                                                        class: "btn btn-ghost",
                                                                        aria_label: format!("Manage {tlabel}"),
                                                                        title: "Manage",
                                                                        onclick: move |_| { crate::sound::click();
                                                                            nav_child.set(Some(NavChild::AppDetails(orig.clone())));
                                                                        },
                                                                        SettingsIcon { size: 16 }
                                                                        span { "Manage" }
                                                                    }
                                                                }
                                                                button::Root {
                                                                    variant: button::ButtonVariant::Ghost,
                                                                    class: "btn btn-ghost",
                                                                    aria_label: format!("Open {tlabel}"),
                                                                    title: "Open",
                                                                    onclick: move |_| { crate::sound::click();
                                                                        open_launcher_tile(&tkind_open, nav_child);
                                                                    },
                                                                    LaunchIcon { size: 16 }
                                                                    span { "Open" }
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
                }
            } else if !show_notes && filtered_apps.is_empty() {
                div { class: "friends-empty",
                    strong { "No apps found" }
                    span { "Try another name or origin." }
                }
            } else {
                div { class: "nav-section-scroll-body",
                    ul { class: "connected-app-list",
                        if show_notes {
                            li { class: "connected-app-row", "data-ready": "",
                                div { class: "connected-app-row-live",
                                    div { class: "connected-app-card-top",
                                        button {
                                            r#type: "button",
                                            class: "connected-app-main",
                                            onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Notes)) },
                                            span { class: "app-launcher-glyph", "aria-hidden": "true",
                                                FileIcon { size: 20 }
                                            }
                                            span { class: "connected-app-body",
                                                strong { class: "connected-app-name", "Notes" }
                                                span { class: "connected-app-host", "Private device notes" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        for app in filtered_apps.iter() {
                            {
                                let orig = app.origin.clone();
                                let orig_manage = app.origin.clone();
                                let orig_open = app.origin.clone();
                                let title = app_title(app);
                                let title_open = title.clone();
                                let spent_24h = services.get_origin_spent_sats_since(&app.origin, now_ms().saturating_sub(86_400_000));
                                let spent_24h_label = format!("{spent_24h} sats");
                                rsx! {
                                    li { key: "{app.origin}", class: "connected-app-row", "data-ready": "",
                                        div { class: "connected-app-row-live",
                                            div { class: "connected-app-card-top",
                                                button {
                                                    r#type: "button",
                                                    class: "connected-app-main",
                                                    onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::AppDetails(orig.clone()))) },
                                                    AppAvatar { origin: app.origin.clone(), name: title.clone(), size: "sm" }
                                                    span { class: "connected-app-body",
                                                        strong { class: "connected-app-name", "{title}" }
                                                        span { class: "connected-app-host mono", "{app.origin}" }
                                                    }
                                                }
                                            }
                                            div { class: "connected-app-stats",
                                                span { class: "connected-app-usd",
                                                    span { class: "connected-app-usd-primary", "{spent_24h_label}" }
                                                    span { class: "connected-app-usd-label", "spent 24h" }
                                                }
                                                div {
                                                    class: "connected-app-limit connected-app-limit--empty",
                                                    "aria-hidden": "true",
                                                }
                                            }
                                            div { class: "connected-app-card-actions",
                                                button::Root {
                                                    variant: button::ButtonVariant::Ghost,
                                                    class: "btn btn-ghost btn-icon connected-app-icon-action",
                                                    aria_label: format!("Manage {title}"),
                                                    title: format!("Manage {title}"),
                                                    onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::AppDetails(orig_manage.clone()))) },
                                                    SettingsIcon { size: 17 }
                                                }
                                                crate::ui::app_browser::AppLaunchMenu {
                                                    url: orig_open.clone(),
                                                    origin: orig_open.clone(),
                                                    name: title_open.clone(),
                                                    on_launch: Some(EventHandler::new(move |(origin, url): (String, String)| {
                                                        nav_child.set(Some(NavChild::AppLaunch {
                                                            origin,
                                                            name: title_open.clone(),
                                                            url,
                                                        }));
                                                    })),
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
}

/// 1:1 port of `src/components/AppDetailsPanel.tsx` with CTAs baked into the WalletNav action bar.
#[component]
pub fn AppDetailsPanel(
    origin: String,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<DockSpec>>,
    dock_trigger: Signal<DockTrigger>,
    mut toast: Signal<Option<ToastNotice>>,
    #[props(default)] app_override: Option<ConnectedAppRecord>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut confirming_disconnect = use_signal(|| false);
    let mut last_seq = use_signal(|| dock_trigger.read().seq);

    let app_opt = app_override.or_else(|| {
        services
            .list_connected_apps()
            .into_iter()
            .find(|a| a.origin == origin)
    });

    let Some(app) = app_opt else {
        if dock_spec.read().is_some() {
            dock_spec.set(None);
        }
        return rsx! {
            div { class: "nav-child-panel", "data-aeon-scope": "app-details",
                p { class: "connected-empty-line", "App not found" }
            }
        };
    };

    let home_url = crate::ui::app_browser::decide_app_browser_target(&app.origin)
        .ok()
        .map(|(u, _)| u);
    let is_confirming = *confirming_disconnect.read();
    let desired_dock = if is_confirming {
        DockSpec {
            aria_label: "Confirm disconnect app",
            secondary: Some(DockActionSpec::new(
                "cancel-disconnect",
                "Cancel",
                ActionTone::Secondary,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new(
                "confirm-disconnect",
                "Disconnect",
                ActionTone::Danger,
                ActionIcon::Close,
            ),
        }
    } else {
        DockSpec {
            aria_label: "App actions",
            secondary: Some(DockActionSpec::new(
                "ask-disconnect",
                "Disconnect",
                ActionTone::Danger,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new(
                "open-app",
                "Open",
                ActionTone::Primary,
                ActionIcon::Launch,
            )
            .disabled(home_url.is_none()),
        }
    };
    if *dock_spec.read() != Some(desired_dock.clone()) {
        dock_spec.set(Some(desired_dock));
    }

    {
        let svc_act = Arc::clone(&services);
        let orig_act = app.origin.clone();
        let title_act = app_title(&app);
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == *last_seq.read() {
                return;
            }
            last_seq.set(trig.seq);
            match trig.action_id {
                "ask-disconnect" => confirming_disconnect.set(true),
                "cancel-disconnect" => confirming_disconnect.set(false),
                "confirm-disconnect" => match svc_act.revoke_connected_app(&orig_act) {
                    Ok(()) => {
                        toast.set(Some(ToastNotice {
                            title: "Disconnected".into(),
                            body: Some(title_act.clone()),
                            tone: "success",
                        }));
                        dock_spec.set(None);
                        nav_child.set(None);
                    }
                    Err(e) => toast.set(Some(ToastNotice {
                        title: "Disconnect failed".into(),
                        body: Some(e),
                        tone: "error",
                    })),
                },
                "open-app" => {
                    if let Ok((safe_url, _)) = crate::ui::app_browser::decide_app_browser_target(&orig_act) {
                        dock_spec.set(None);
                        nav_child.set(Some(NavChild::AppLaunch {
                            origin: orig_act.clone(),
                            name: title_act.clone(),
                            url: safe_url,
                        }));
                    }
                }
                _ => {}
            }
        });
    }

    let title = app_title(&app);
    let incoming_allowed = app.accept_incoming_funds.unwrap_or(false);
    let _incoming_origin = app.origin.clone();
    let _svc_incoming = Arc::clone(&services);
    let has_dock = crate::ui::chrome::WalletActionDock::try_use().is_some();
    let launch_origin = app.origin.clone();
    let revoke_origin = app.origin.clone();
    let revoke_title = title.clone();
    let svc_revoke = Arc::clone(&services);
    let has_home = app.origin.starts_with("https://") || app.origin.starts_with("http://");

    rsx! {
        div {
            class: "nav-child-panel app-details-inline",
            "data-aeon-scope": "app-details",
            div { class: "app-details-head app-details-overview-head",
                div { class: "app-details-identity",
                    AppAvatar { origin: app.origin.clone(), name: title.clone(), size: "md" }
                    div { class: "app-details-head-text",
                        h3 { id: "app-details-title", "{title}" }
                        span { class: "mono app-details-host", "{app.origin}" }
                        GrantExpiryLine { expires_at: app.expires_at }
                    }
                }
                {
                    let spent_24h = services.get_origin_spent_sats_since(&app.origin, now_ms().saturating_sub(86_400_000));
                    let spent_label = if spent_24h > 0 { format!("{spent_24h} sats") } else { "—".to_string() };
                    rsx! {
                        dl { class: "app-activity-stats", aria_label: "Activity",
                            div {
                                dt { "Spent 24h" }
                                dd { "{spent_label}" }
                            }
                            div {
                                dt { "Earned 24h" }
                                dd { "—" }
                            }
                        }
                    }
                }
            }

            div { class: "app-details-section",
                p { class: "scope-list-label", "Permissions" }
                {
                    let perm_orig_id = app.origin.clone();
                    let perm_orig_rec = app.origin.clone();
                    let perm_orig_ap = app.origin.clone();
                    let auto_pay_on = services.get_auto_pay_settings(&app.origin).is_some_and(|a| a.enabled);
                    rsx! {
                        div { class: "permission-chips", aria_label: "Permissions",
                            button {
                                r#type: "button",
                                class: "permission-chip",
                                title: "Use connected, non-spending wallet APIs. Spending, signatures, encryption, identity proofs, and protected inventory require separate approval.",
                                onclick: move |_| nav_child.set(Some(NavChild::Permission {
                                    origin: perm_orig_id.clone(),
                                    scope_id: "identity".into(),
                                })),
                                ScopeIcon { scope_id: "view".to_string(), size: 13 }
                                "View only, no spending"
                            }
                            if incoming_allowed {
                                button {
                                    r#type: "button",
                                    class: "permission-chip",
                                    title: "Receive funds sent to this wallet without prompting each time.",
                                    onclick: move |_| nav_child.set(Some(NavChild::Permission {
                                        origin: perm_orig_rec.clone(),
                                        scope_id: "receive".into(),
                                    })),
                                    ScopeIcon { scope_id: "receive".to_string(), size: 13 }
                                    "Receive automatically"
                                }
                            }
                            if auto_pay_on {
                                button {
                                    r#type: "button",
                                    class: "permission-chip",
                                    title: "Manage auto-pay budget for this app.",
                                    onclick: move |_| nav_child.set(Some(NavChild::Permission {
                                        origin: perm_orig_ap.clone(),
                                        scope_id: "auto-pay".into(),
                                    })),
                                    ScopeIcon { scope_id: "auto-pay".to_string(), size: 13 }
                                    "Auto-pay enabled"
                                }
                            }
                        }
                    }
                }
            }

            if is_confirming {
                p { class: "error", role: "alert",
                    "Disconnect {title} ({app.origin})? Confirm in the action bar above."
                }
            }

            if !has_dock {
                div { class: "actions app-details-actions wallet-action-bar",
                    if has_home {
                        crate::ui::app_browser::AppLaunchMenu {
                            url: launch_origin.clone(),
                            origin: launch_origin.clone(),
                            name: title.clone(),
                            on_launch: Some(EventHandler::new(move |(origin, url): (String, String)| {
                                nav_child.set(Some(NavChild::AppLaunch {
                                    origin,
                                    name: title.clone(),
                                    url,
                                }));
                            })),
                        }
                    }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| match svc_revoke.revoke_connected_app(&revoke_origin) {
                            Ok(()) => {
                                toast.set(Some(ToastNotice {
                                    title: "Disconnected".into(),
                                    body: Some(revoke_title.clone()),
                                    tone: "success".into(),
                                }));
                                dock_spec.set(None);
                                nav_child.set(None);
                            }
                            Err(e) => toast.set(Some(ToastNotice {
                                title: "Disconnect failed".into(),
                                body: Some(e),
                                tone: "error".into(),
                            })),
                        },
                        button::Label { "Disconnect" }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/NotesPanel.tsx` (sealed per-account private notes),
/// refactored to dock list & editor CTAs into `WalletActionDock`.
#[component]
pub fn NotesPanel(mut toast: Signal<Option<ToastNotice>>) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let notes_chart = use_aeon_machine::<NotesMachine>();
    let initial_notes: Vec<MachineNote> = services
        .list_notes()
        .into_iter()
        .map(|n| MachineNote {
            id: n.id,
            body: n.body,
            saved_at: n.saved_at.max(0) as u64,
        })
        .collect();
    use_hook(move || {
        notes_chart.send(NotesEvent::OpenDone {
            notes: initial_notes,
            unreadable: 0,
        });
    });

    let cur_state = notes_chart.state();
    let cur_ctx = notes_chart.context();
    let state_attr = notes_chart.state_attr();
    let busy = matches!(cur_state, NotesState::Saving | NotesState::Deleting);
    let is_editing = matches!(
        cur_state,
        NotesState::Editing | NotesState::Saving | NotesState::Deleting
    );
    let svc_save = Arc::clone(&services);
    let svc_del = Arc::clone(&services);
    let now = now_ms();

    let has_note_id = cur_ctx.note_id.is_some();
    let delete_label = if has_note_id { "Delete" } else { "Discard" };
    let done_label = if cur_state == NotesState::Saving { "Sealing…" } else { "Done" };
    let id_for_delete = cur_ctx.note_id.clone();
    let id_for_save = cur_ctx.note_id.clone();
    let draft_val = cur_ctx.draft.clone();
    let changed = cur_ctx.draft != cur_ctx.original;

    let dock = crate::ui::chrome::WalletActionDock::try_use();
    let has_dock = dock.is_some();
    let desired_dock = if is_editing {
        DockSpec {
            aria_label: "Note editor actions",
            secondary: Some(
                DockActionSpec::new(
                    "delete-note",
                    delete_label,
                    if has_note_id { ActionTone::Danger } else { ActionTone::Secondary },
                    ActionIcon::Close,
                )
                .disabled(busy),
            ),
            primary: DockActionSpec::new(
                "save-note",
                done_label,
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .disabled(busy),
        }
    } else {
        DockSpec {
            aria_label: "Notes actions",
            secondary: None,
            primary: DockActionSpec::new(
                "new-note",
                "New note",
                ActionTone::Primary,
                ActionIcon::Add,
            )
            .short_label("New"),
        }
    };

    let on_action = crate::ui::chrome::use_wallet_action_dock(
        dock,
        Some(desired_dock),
        move |action_id| match action_id {
            "new-note" => notes_chart.send(NotesEvent::New),
            "delete-note" => {
                notes_chart.send(NotesEvent::Delete);
                if let Some(ref id_str) = id_for_delete {
                    match svc_del.delete_note(id_str) {
                        Ok(_) => notes_chart.send(NotesEvent::DeleteDone),
                        Err(e) => notes_chart.send(NotesEvent::DeleteError { error: e }),
                    }
                }
            }
            "save-note" => {
                let body_val = notes_chart.context().draft.clone();
                notes_chart.send(NotesEvent::Done);
                if changed {
                    match svc_save.save_note(id_for_save.as_deref(), &body_val) {
                        Ok(next_list) => {
                            let saved = next_list.into_iter().next().map(|n| MachineNote {
                                id: n.id,
                                body: n.body,
                                saved_at: n.saved_at.max(0) as u64,
                            });
                            notes_chart.send(NotesEvent::SaveDone { note: saved });
                            toast.set(Some(ToastNotice {
                                title: "Note saved".into(),
                                body: None,
                                tone: "success",
                            }));
                        }
                        Err(e) => notes_chart.send(NotesEvent::SaveError { error: e }),
                    }
                }
            }
            _ => {}
        },
    );

    rsx! {
        div {
            class: "nav-section-body settings-detail settings-scroll",
            "data-aeon-scope": "notes",
            "data-aeon-state": "{state_attr}",

            if is_editing {
                div { class: "settings-form", "data-aeon-part": "editor",
                    textarea {
                        class: "input notes-editor",
                        aria_label: "Note",
                        placeholder: "Write a note",
                        rows: "10",
                        disabled: busy,
                        value: "{draft_val}",
                        oninput: move |e| notes_chart.send(NotesEvent::Edit { body: e.value() }),
                    }
                    if let Some(ref e) = cur_ctx.error {
                        p { class: "permission-note", role: "alert", "{e}" }
                    }
                    if !has_dock {
                        div { class: "actions",
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                "data-aeon-part": "delete",
                                disabled: busy,
                                onclick: move |_| { crate::sound::click(); on_action.call("delete-note") },
                                button::Label {
                                    {delete_label}
                                }
                            }
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary",
                                "data-aeon-part": "done",
                                disabled: busy,
                                onclick: move |_| { crate::sound::click(); on_action.call("save-note") },
                                button::Label { "{done_label}" }
                            }
                        }
                    }
                }
            } else if cur_ctx.notes.is_empty() {
                EmptyState {
                    icon: Some(rsx! { FileIcon { size: 28 } }),
                    title: "No notes yet".to_string(),
                    body: Some("Sealed on this device. Only this account can open them.".to_string()),
                    action: if !has_dock {
                        Some(rsx! {
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary btn-compact",
                                "data-aeon-part": "new",
                                onclick: move |_| { crate::sound::click(); on_action.call("new-note") },
                                button::Label { "New note" }
                            }
                        })
                    } else {
                        None
                    },
                }
            } else {
                div { "data-aeon-part": "head",
                    p { class: "settings-section-lede", style: "margin: 0;",
                        "Sealed on this device. Only this account can open them."
                    }
                    if !has_dock {
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary btn-compact",
                            "data-aeon-part": "new",
                            onclick: move |_| { crate::sound::click(); on_action.call("new-note") },
                            button::Label { "New note" }
                        }
                    }
                }
                ul { class: "settings-list", "data-aeon-part": "list",
                    for note in cur_ctx.notes {
                        {
                            let nid = note.id.clone();
                            let ntitle = note_title(&note.body);
                            let nwhen = format_relative_time(note.saved_at as i64, now);
                            rsx! {
                                li { key: "{nid}", class: "settings-nav-item",
                                    button {
                                        r#type: "button",
                                        class: "settings-nav-row",
                                        "data-aeon-scope": "listRow",
                                        "data-aeon-part": "root",
                                        onclick: move |_| { crate::sound::click(); notes_chart.send(NotesEvent::Open { id: nid.clone() }) },
                                        span {
                                            "aria-hidden": "true",
                                            "data-aeon-scope": "listRow",
                                            "data-aeon-part": "leading",
                                            span {
                                                "aria-hidden": "true",
                                                class: "settings-row-icon",
                                                "data-tone": "default",
                                                FileIcon { size: 17 }
                                            }
                                        }
                                        span { "data-aeon-scope": "listRow", "data-aeon-part": "label", "{ntitle}" }
                                        span { "data-aeon-scope": "listRow", "data-aeon-part": "description", "{nwhen}" }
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

const DEV_KEY_MASKED_SECRET: &str = "••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••";

#[derive(Clone, Debug, PartialEq, Eq)]
enum DevKeysPendingAction {
    CopyConfig(u32),
    CopyPrivateKey(u32),
    RevokeCert(u32),
    Recover(u32),
    Remove(u32),
    RemoveLegacyStub(String),
}

#[derive(Clone, Debug, Default)]
struct DevKeysUiDraft {
    amount: String,
    pending_action: Option<DevKeysPendingAction>,
    copied_target: Option<String>,
    copied_gen: u64,
    rev: u64,
}

fn bump_dev_keys_rev(mut draft: Signal<DevKeysUiDraft>) {
    let mut d = draft.write();
    d.rev = d.rev.wrapping_add(1);
}

fn mark_dev_key_copied(mut draft: Signal<DevKeysUiDraft>, target: String) {
    let gen = {
        let mut d = draft.write();
        d.copied_gen = d.copied_gen.wrapping_add(1);
        d.copied_target = Some(target);
        d.copied_gen
    };
    spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let mut d = draft.write();
        if d.copied_gen == gen {
            d.copied_target = None;
        }
    });
}

fn execute_dev_key_pending_action(
    mut draft: Signal<DevKeysUiDraft>,
    action_chart: aeon_dioxus::AeonMachineHandle<AsyncActionMachine>,
    svc_go: Arc<AppServices>,
    mut toast: Signal<Option<ToastNotice>>,
) {
    let pending = draft.write().pending_action.take();
    let Some(pending) = pending else {
        action_chart.send(AsyncActionEvent::Cancel);
        return;
    };
    action_chart.send(AsyncActionEvent::Confirm);
    match pending {
        DevKeysPendingAction::CopyConfig(n) => {
            match crate::dev_keys::export_dev_key_config(&svc_go, n) {
                Ok(env_cfg) => {
                    if crate::state::copy_secret_to_clipboard(&env_cfg).is_ok() {
                        action_chart.send(AsyncActionEvent::Succeed);
                        mark_dev_key_copied(draft, format!("env:{n}"));
                        toast.set(Some(ToastNotice {
                            title: format!("Key {n} .env copied"),
                            body: None,
                            tone: "success",
                        }));
                    } else {
                        let err = "Could not copy the .env config.".to_string();
                        action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                        toast.set(Some(ToastNotice {
                            title: "Developer key".into(),
                            body: Some(err),
                            tone: "error",
                        }));
                    }
                }
                Err(err) => {
                    action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                    toast.set(Some(ToastNotice {
                        title: "Developer key".into(),
                        body: Some(err),
                        tone: "error",
                    }));
                }
            }
        }
        DevKeysPendingAction::CopyPrivateKey(n) => {
            match crate::dev_keys::export_dev_key_private_key(&svc_go, n) {
                Ok(raw_sk) => {
                    if crate::state::copy_secret_to_clipboard(&raw_sk).is_ok() {
                        action_chart.send(AsyncActionEvent::Succeed);
                        mark_dev_key_copied(draft, format!("priv:{n}"));
                        toast.set(Some(ToastNotice {
                            title: format!("Key {n} private key copied"),
                            body: None,
                            tone: "success",
                        }));
                    } else {
                        let err = "Could not copy the private key.".to_string();
                        action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                        toast.set(Some(ToastNotice {
                            title: "Developer key".into(),
                            body: Some(err),
                            tone: "error",
                        }));
                    }
                }
                Err(err) => {
                    action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                    toast.set(Some(ToastNotice {
                        title: "Developer key".into(),
                        body: Some(err),
                        tone: "error",
                    }));
                }
            }
        }
        DevKeysPendingAction::RevokeCert(n) => {
            match crate::dev_keys::revoke_dev_key_certificate(&svc_go, n) {
                Ok(()) => {
                    action_chart.send(AsyncActionEvent::Succeed);
                    bump_dev_keys_rev(draft);
                    toast.set(Some(ToastNotice {
                        title: format!("Key {n} certificate revoked"),
                        body: None,
                        tone: "success",
                    }));
                }
                Err(err) => {
                    action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                    toast.set(Some(ToastNotice {
                        title: "Developer key".into(),
                        body: Some(err),
                        tone: "error",
                    }));
                }
            }
        }
        DevKeysPendingAction::Recover(n) => {
            spawn(async move {
                match crate::dev_keys::recover_dev_wallet_async(&svc_go, n).await {
                    Ok((_, satoshis)) => {
                        action_chart.send(AsyncActionEvent::Succeed);
                        bump_dev_keys_rev(draft);
                        toast.set(Some(ToastNotice {
                            title: format!("Recovered {satoshis} sats"),
                            body: None,
                            tone: "success",
                        }));
                    }
                    Err(err) => {
                        action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                        toast.set(Some(ToastNotice {
                            title: "Developer key".into(),
                            body: Some(err),
                            tone: "error",
                        }));
                    }
                }
            });
        }
        DevKeysPendingAction::Remove(n) => {
            spawn(async move {
                match crate::dev_keys::remove_dev_key_async(&svc_go, n).await {
                    Ok(()) => {
                        action_chart.send(AsyncActionEvent::Succeed);
                        bump_dev_keys_rev(draft);
                        toast.set(Some(ToastNotice {
                            title: "Developer key removed".into(),
                            body: None,
                            tone: "success",
                        }));
                    }
                    Err(err) => {
                        action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                        toast.set(Some(ToastNotice {
                            title: "Developer key".into(),
                            body: Some(err),
                            tone: "error",
                        }));
                    }
                }
            });
        }
        DevKeysPendingAction::RemoveLegacyStub(id) => {
            match crate::dev_keys::remove_legacy_stub_dev_key(&svc_go, &id) {
                Ok(()) => {
                    action_chart.send(AsyncActionEvent::Succeed);
                    bump_dev_keys_rev(draft);
                    toast.set(Some(ToastNotice {
                        title: "Developer key removed".into(),
                        body: None,
                        tone: "success",
                    }));
                }
                Err(err) => {
                    action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                    toast.set(Some(ToastNotice {
                        title: "Developer key".into(),
                        body: Some(err),
                        tone: "error",
                    }));
                }
            }
        }
    }
}

/// 1:1 port of `src/components/DevKeysPanel.tsx`.
#[component]
pub fn DevKeysPanel(mut toast: Signal<Option<ToastNotice>>) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let dev_keys_chart = use_aeon_machine::<DevKeysPanelMachine>();
    let action_chart = use_aeon_machine::<AsyncActionMachine>();
    let mut draft = use_signal(DevKeysUiDraft::default);
    let local_approval = try_use_context::<crate::ui::permissions::LocalApprovalSlot>();
    let active_approval_id = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(None::<u64>)));
    let svc_dec = Arc::clone(&services);

    {
        let active_approval_id = std::rc::Rc::clone(&active_approval_id);
        use_effect(move || {
        let Some(mut slot) = local_approval else {
            return;
        };
        let ctx = action_chart.context();
        let st: &'static str = match action_chart.state() {
        AsyncActionState::Idle => "idle",
        AsyncActionState::Confirming => "confirming",
        AsyncActionState::Busy => "busy",
        AsyncActionState::Failure => "failure",
    };
        let current_id = active_approval_id.get();
        if let Some(c) = ctx.confirm {
            let id = match current_id {
                Some(existing) => {
                    let same = slot.request.peek().as_ref().is_some_and(|r| {
                        r.id == existing && r.title == c.title && r.body == c.body
                    });
                    if same {
                        existing
                    } else {
                        let n = crate::ui::permissions::next_local_approval_id();
                        active_approval_id.set(Some(n));
                        n
                    }
                }
                None => {
                    let n = crate::ui::permissions::next_local_approval_id();
                    active_approval_id.set(Some(n));
                    n
                }
            };
            let req = crate::ui::permissions::LocalApprovalRequest {
                id,
                eyebrow: "Developer keys".to_string(),
                title: c.title,
                body: c.body,
                confirm_label: c.confirm_label,
                cancel_label: c.cancel_label.unwrap_or_else(|| "Cancel".to_string()),
                danger: c.danger,
                state_attr: st,
            };
            if slot.request.peek().as_ref() != Some(&req) {
                slot.request.set(Some(req));
            }
        } else if let Some(id) = current_id {
            active_approval_id.set(None);
            if slot.request.peek().as_ref().is_some_and(|r| r.id == id) {
                slot.request.set(None);
            }
        }
        });
    }
    {
        let active_approval_id = std::rc::Rc::clone(&active_approval_id);
        use_effect(move || {
        let Some(mut slot) = local_approval else {
            return;
        };
        let Some((dec_id, approved)) = *slot.decision.read() else {
            return;
        };
        if active_approval_id.get() != Some(dec_id) {
            return;
        }
        slot.decision.set(None);
        active_approval_id.set(None);
        if slot.request.peek().as_ref().is_some_and(|r| r.id == dec_id) {
            slot.request.set(None);
        }
        if approved {
            execute_dev_key_pending_action(draft, action_chart, Arc::clone(&svc_dec), toast);
        } else {
            draft.write().pending_action = None;
            action_chart.send(AsyncActionEvent::Cancel);
        }
        });
    }
    use_drop(move || {
        if let (Some(mut slot), Some(id)) = (local_approval, active_approval_id.get()) {
            if slot.request.peek().as_ref().is_some_and(|r| r.id == id) {
                slot.request.set(None);
            }
        }
    });

    let svc_init = Arc::clone(&services);
    use_hook(move || {
        let wallet_nums: Vec<u32> = crate::dev_keys::list_dev_keys(&svc_init)
            .into_iter()
            .filter(|k| k.wallet.is_some() && k.public_key.is_some() && k.legacy_stub.is_none())
            .map(|k| k.n)
            .collect();
        for n in wallet_nums {
            let svc_ref = Arc::clone(&svc_init);
            spawn(async move {
                let _ = crate::dev_keys::refresh_dev_wallet_async(&svc_ref, n).await;
                bump_dev_keys_rev(draft);
            });
        }
    });

    let _rev = draft.read().rev;
    let dev_keys_state = dev_keys_chart.state_attr();
    let action_state: &'static str = match action_chart.state() {
        AsyncActionState::Idle => "idle",
        AsyncActionState::Confirming => "confirming",
        AsyncActionState::Busy => "busy",
        AsyncActionState::Failure => "failure",
    };
    let action_ctx = action_chart.context();
    let busy = matches!(action_chart.state(), AsyncActionState::Busy);
    let fund_key = if dev_keys_chart.state() == DevKeysPanelState::Funding {
        dev_keys_chart.context().fund_key
    } else {
        None
    };
    let inspect_key = if dev_keys_chart.state() == DevKeysPanelState::Inspecting {
        dev_keys_chart.context().cert_key
    } else {
        None
    };
    let revealed_key = dev_keys_chart.context().revealed_key;
    let copied_target = draft.read().copied_target.clone();
    let running = |name: &str| busy && action_ctx.action.as_deref() == Some(name);
    let cur_keys = crate::dev_keys::list_dev_keys(&services);
    let now = now_ms();

    let make_create_handler = |svc_create: Arc<AppServices>| {
        move |_| {
            if busy {
                return;
            }
            action_chart.send(AsyncActionEvent::Start {
                action: "create".into(),
            });
            match crate::dev_keys::generate_dev_key(&svc_create) {
                Ok(n) => {
                    action_chart.send(AsyncActionEvent::Succeed);
                    bump_dev_keys_rev(draft);
                    toast.set(Some(ToastNotice {
                        title: format!("Key {n} created"),
                        body: None,
                        tone: "success",
                    }));
                    let svc_ref = Arc::clone(&svc_create);
                    spawn(async move {
                        let _ = crate::dev_keys::refresh_dev_wallet_async(&svc_ref, n).await;
                        bump_dev_keys_rev(draft);
                    });
                }
                Err(e) => {
                    action_chart.send(AsyncActionEvent::Fail { error: e.clone() });
                    toast.set(Some(ToastNotice {
                        title: "Developer key".into(),
                        body: Some(e),
                        tone: "error",
                    }));
                }
            }
        }
    };
    let create_key_empty = make_create_handler(Arc::clone(&services));
    let create_key_head = make_create_handler(Arc::clone(&services));

    let wallet_statuses: Vec<&crate::dev_keys::DevWalletStatus> = cur_keys
        .iter()
        .filter_map(|k| k.wallet.as_ref().map(|w| &w.status))
        .collect();
    let held_list: Vec<Option<&crate::dev_keys::DevWalletSummary>> = wallet_statuses
        .iter()
        .map(|s| crate::dev_keys::dev_wallet_holdings(s))
        .collect();
    let reading = wallet_statuses.iter().enumerate().any(|(i, s)| {
        held_list[i].is_none() && !matches!(s, crate::dev_keys::DevWalletStatus::Unreachable { .. })
    });
    let unreachable = held_list.iter().filter(|h| h.is_none()).count();
    let total_money: u64 = held_list
        .iter()
        .filter_map(|h| h.map(|s| s.money))
        .sum();
    let held_label = if reading {
        "Reading…".to_string()
    } else if unreachable == wallet_statuses.len() && !wallet_statuses.is_empty() {
        "—".to_string()
    } else {
        format!("{total_money} sats")
    };

    let active_certs = cur_keys
        .iter()
        .filter(|k| k.certificate.as_ref().is_some_and(|c| c.active))
        .count();
    let confirm_modal = action_ctx.confirm.clone();
    let svc_confirm = Arc::clone(&services);

    rsx! {
        div {
            class: "nav-section-body settings-detail settings-scroll",
            "data-aeon-scope": "dev-keys",
            "data-aeon-state": "{dev_keys_state}",
            header { "data-aeon-part": "header",
                div { "data-aeon-part": "header-copy",
                    h2 { "data-aeon-part": "title", "Developer keys" }
                    p { "data-aeon-part": "explainer",
                        "Isolated server wallets with revocable BRC-52 certificates. Servers spend only what you fund and never see your identity key."
                    }
                }
                div { "data-aeon-part": "header-actions",
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        disabled: busy || fund_key.is_some(),
                        onclick: create_key_head,
                        KeyIcon { size: 16 }
                        button::Label { {if running("create") { "Creating…" } else { "New key" }} }
                    }
                }
            }

            if cur_keys.is_empty() {
                div { "data-aeon-part": "empty",
                    EmptyState {
                        icon: Some(rsx! { KeyIcon { size: 28 } }),
                        title: "No developer keys yet",
                        body: Some("Create a server key to provision an isolated wallet, a revocable BRC-52 certificate, and a ready-to-paste .env config.".into()),
                        action: Some(rsx! {
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary",
                                disabled: busy,
                                onclick: create_key_empty,
                                KeyIcon { size: 16 }
                                button::Label { {if running("create") { "Creating…" } else { "Create developer key" }} }
                            }
                        }),
                    }
                }
            } else {
                div {
                    class: "dev-wallet-metrics",
                    "data-aeon-part": "overview",
                    div { "data-aeon-part": "chip",
                        span { "data-aeon-part": "value", "{cur_keys.len()}" }
                        span { "data-aeon-part": "label",
                            {if cur_keys.len() == 1 { format!("Key · {} wallet", wallet_statuses.len()) } else { format!("Keys · {} wallets", wallet_statuses.len()) }}
                        }
                    }
                    div { "data-aeon-part": "chip",
                        span { "data-aeon-part": "value", "{active_certs}" }
                        span { "data-aeon-part": "label", {if active_certs == 1 { "Active cert" } else { "Active certs" }} }
                    }
                    div { "data-aeon-part": "chip",
                        span { "data-aeon-part": "value", "{held_label}" }
                        span { "data-aeon-part": "label", "Held by servers" }
                    }
                }
                ul {
                    "data-aeon-part": "keys",
                    "data-aeon-state": "{action_state}",
                    for key in cur_keys {
                        {
                            let key_id = if let Some(ref stub) = key.legacy_stub {
                                format!("stub:{}", stub.id)
                            } else {
                                format!("key:{}", key.n)
                            };
                            let title = if let Some(ref stub) = key.legacy_stub {
                                stub.label.clone()
                            } else {
                                format!("Key {}", key.n)
                            };
                            let n = key.n;
                            let is_funding = fund_key == Some(n) && key.legacy_stub.is_none();
                            let is_inspecting_cert = inspect_key == Some(n) && key.legacy_stub.is_none();
                            let is_revealed = revealed_key == Some(n) && key.legacy_stub.is_none();
                            let is_active_sign = key.sign.as_ref().is_some_and(|s| s.active);
                            let revealed_secret = if is_revealed {
                                crate::dev_keys::export_dev_key_private_key(&services, n).ok()
                            } else {
                                None
                            };
                            let showing_secret = revealed_secret.is_some();
                            let pub_target = format!("pub:{key_id}");
                            let priv_target = format!("priv:{n}");
                            let env_target = format!("env:{n}");
                            let pub_copied = copied_target.as_deref() == Some(pub_target.as_str());
                            let priv_copied = copied_target.as_deref() == Some(priv_target.as_str());
                            let env_copied = copied_target.as_deref() == Some(env_target.as_str());
                            let pk_opt = key.public_key.clone();
                            let created_str = if key.created_at > 0 {
                                Some(format_relative_time(key.created_at, now))
                            } else {
                                None
                            };
                            let sign_badge = crate::dev_keys::dev_key_sign_label(&key);
                            let copy_body_text = crate::dev_keys::dev_key_copy_body(&key);
                            let can_recover = crate::dev_keys::dev_key_recoverable(&key);
                            let can_remove = crate::dev_keys::dev_key_removable(&key);
                            let has_active_cert = key.certificate.as_ref().is_some_and(|c| c.active);
                            let cert_opt = key.certificate.clone();
                            let wallet_opt = key.wallet.clone();
                            let card_state = wallet_opt
                                .as_ref()
                                .map(|w| w.status.kind_str())
                                .unwrap_or("sign-only");
                            let wallet_badge = wallet_opt.as_ref().map(|w| match w.status {
                                crate::dev_keys::DevWalletStatus::Loading => ("Syncing", "loading"),
                                crate::dev_keys::DevWalletStatus::Ready { .. } => ("Active", "active"),
                                crate::dev_keys::DevWalletStatus::Settling { .. } => ("Settling", "settling"),
                                crate::dev_keys::DevWalletStatus::Unreachable { .. } => ("Unreachable", "unreachable"),
                            });
                            let legacy_stub = key.legacy_stub.clone();
                            let amount_val = draft.read().amount.clone();
                            let fund_sats: u64 = amount_val.trim().parse().unwrap_or(0);
                            let svc_fund = Arc::clone(&services);
                            let svc_ref = Arc::clone(&services);
                            let svc_priv = Arc::clone(&services);
                            let svc_env = Arc::clone(&services);
                            let sign_risk_note = crate::dev_keys::dev_key_sign_note(&key);
                            rsx! {
                                li {
                                    key: "{key_id}",
                                    "data-aeon-part": "key",
                                    "data-aeon-state": "{card_state}",
                                    div { "data-aeon-part": "key-head",
                                        span { "data-aeon-part": "key-icon", aria_hidden: "true",
                                            KeyIcon { size: 18 }
                                        }
                                        div { "data-aeon-part": "key-title",
                                            strong { "{title}" }
                                            span { "data-aeon-part": "key-meta",
                                                if let Some(ref created) = created_str {
                                                    span { "{created}" }
                                                }
                                            }
                                        }
                                        div { "data-aeon-part": "capabilities",
                                            if let Some((label, st)) = wallet_badge {
                                                span { "data-aeon-part": "capability", "data-aeon-state": "{st}", "{label}" }
                                            }
                                            if let Some(ref badge) = sign_badge {
                                                span { "data-aeon-part": "capability", "data-aeon-state": "signing", "{badge}" }
                                            }
                                            if let Some(ref cert) = cert_opt {
                                                span {
                                                    "data-aeon-part": "capability",
                                                    "data-aeon-state": if cert.active { "certificate" } else { "revoked" },
                                                    {if cert.active { "BRC-52" } else { "Revoked" }}
                                                }
                                            }
                                            if legacy_stub.is_some() {
                                                span { "data-aeon-part": "capability", "Legacy" }
                                            }
                                        }
                                    }

                                    if let Some(ref w) = wallet_opt {
                                        {
                                            let held = crate::dev_keys::dev_wallet_holdings(&w.status);
                                            let bal = held.map(|s| format!("{} sats", s.money)).unwrap_or_else(|| "—".into());
                                            let items = held.map(|s| s.items.to_string()).unwrap_or_else(|| "—".into());
                                            let tokens = held.map(|s| s.tokens.to_string()).unwrap_or_else(|| "—".into());
                                            let note = crate::dev_keys::dev_key_wallet_note(&w.status, &w.storage_host);
                                            let note_state = w.status.kind_str();
                                            rsx! {
                                                div { class: "dev-wallet-metrics",
                                                    div { "data-aeon-part": "chip",
                                                        span { "data-aeon-part": "value", "{bal}" }
                                                        span { "data-aeon-part": "label", "Balance" }
                                                    }
                                                    div { "data-aeon-part": "chip",
                                                        span { "data-aeon-part": "value", "{items}" }
                                                        span { "data-aeon-part": "label", "Items" }
                                                    }
                                                    div { "data-aeon-part": "chip",
                                                        span { "data-aeon-part": "value", "{tokens}" }
                                                        span { "data-aeon-part": "label", "Tokens" }
                                                    }
                                                }
                                                p { "data-aeon-part": "key-note", "data-aeon-state": "{note_state}", "{note}" }
                                            }
                                        }
                                    } else if legacy_stub.is_some() {
                                        p { "data-aeon-part": "key-note",
                                            "Legacy developer key record preserved from earlier Rust build."
                                        }
                                    } else {
                                        p { "data-aeon-part": "key-note",
                                            {crate::dev_keys::dev_key_sign_note(&key)}
                                        }
                                    }

                                    if let Some(ref pk) = pk_opt {
                                        {
                                            let pk_copy = pk.clone();
                                            let pub_tgt = pub_target.clone();
                                            let priv_tgt = priv_target.clone();
                                            let priv_risk = sign_risk_note.clone();
                                            let secret_display = revealed_secret
                                                .clone()
                                                .unwrap_or_else(|| DEV_KEY_MASKED_SECRET.to_string());
                                            rsx! {
                                                div { "data-aeon-part": "credentials",
                                                    div { "data-aeon-part": "credential-row",
                                                        div { "data-aeon-part": "credential-head",
                                                            span { "data-aeon-part": "credential-label", "Public key" }
                                                            div { "data-aeon-part": "credential-actions",
                                                                button {
                                                                    r#type: "button",
                                                                    "data-aeon-part": "credential-btn",
                                                                    "data-aeon-state": if pub_copied { "copied" } else { "idle" },
                                                                    onclick: move |_| { crate::sound::click();
                                                                        if copy_to_clipboard(&pk_copy).is_ok() {
                                                                            mark_dev_key_copied(draft, pub_tgt.clone());
                                                                            toast.set(Some(ToastNotice {
                                                                                title: "Public key copied".into(),
                                                                                body: None,
                                                                                tone: "success",
                                                                            }));
                                                                        } else {
                                                                            toast.set(Some(ToastNotice {
                                                                                title: "Developer key".into(),
                                                                                body: Some("Could not copy public key.".into()),
                                                                                tone: "error",
                                                                            }));
                                                                        }
                                                                    },
                                                                    if pub_copied { CheckIcon { size: 13 } } else { CopyIcon { size: 13 } }
                                                                    span { {if pub_copied { "Copied" } else { "Copy" }} }
                                                                }
                                                            }
                                                        }
                                                        input {
                                                            id: "dev-key-pubkey-{key_id}",
                                                            r#type: "text",
                                                            readonly: true,
                                                            value: "{pk}",
                                                            "data-aeon-part": "credential-value",
                                                            aria_label: "{title} public key",
                                                        }
                                                    }
                                                    if legacy_stub.is_none() {
                                                        div { "data-aeon-part": "credential-row",
                                                            div { "data-aeon-part": "credential-head",
                                                                span { "data-aeon-part": "credential-label", "SERVER_PRIVATE_KEY" }
                                                                div { "data-aeon-part": "credential-actions",
                                                                    button {
                                                                        r#type: "button",
                                                                        "data-aeon-part": "credential-btn",
                                                                        aria_pressed: showing_secret,
                                                                        onclick: move |_| { crate::sound::click();
                                                                            dev_keys_chart.send(DevKeysPanelEvent::ToggleReveal { n });
                                                                        },
                                                                        if showing_secret { EyeOffIcon { size: 13 } } else { EyeIcon { size: 13 } }
                                                                        span { {if showing_secret { "Hide" } else { "Reveal" }} }
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        "data-aeon-part": "credential-btn",
                                                                        "data-aeon-state": if priv_copied { "copied" } else { "idle" },
                                                                        disabled: busy,
                                                                        onclick: move |_| { crate::sound::click();
                                                                            if is_active_sign {
                                                                                draft.write().pending_action = Some(DevKeysPendingAction::CopyPrivateKey(n));
                                                                                action_chart.send(AsyncActionEvent::Request {
                                                                                    action: "copyKey".into(),
                                                                                    confirm: AsyncActionConfirm {
                                                                                        title: format!("Copy Key {n} private key?"),
                                                                                        body: priv_risk.clone(),
                                                                                        confirm_label: "Copy key".into(),
                                                                                        cancel_label: None,
                                                                                        danger: false,
                                                                                    },
                                                                                });
                                                                            } else {
                                                                                match crate::dev_keys::export_dev_key_private_key(&svc_priv, n) {
                                                                                    Ok(raw_sk) => {
                                                                                        if crate::state::copy_secret_to_clipboard(&raw_sk).is_ok() {
                                                                                            mark_dev_key_copied(draft, priv_tgt.clone());
                                                                                            toast.set(Some(ToastNotice {
                                                                                                title: format!("Key {n} private key copied"),
                                                                                                body: None,
                                                                                                tone: "success",
                                                                                            }));
                                                                                        } else {
                                                                                            toast.set(Some(ToastNotice {
                                                                                                title: "Developer key".into(),
                                                                                                body: Some("Could not copy the private key.".into()),
                                                                                                tone: "error",
                                                                                            }));
                                                                                        }
                                                                                    }
                                                                                    Err(err) => {
                                                                                        toast.set(Some(ToastNotice {
                                                                                            title: "Developer key".into(),
                                                                                            body: Some(err),
                                                                                            tone: "error",
                                                                                        }));
                                                                                    }
                                                                                }
                                                                            }
                                                                        },
                                                                        if priv_copied { CheckIcon { size: 13 } } else { CopyIcon { size: 13 } }
                                                                        span { {if priv_copied { "Copied" } else { "Copy key" }} }
                                                                    }
                                                                }
                                                            }
                                                            input {
                                                                id: "dev-key-secret-{n}",
                                                                r#type: if showing_secret { "text" } else { "password" },
                                                                readonly: true,
                                                                value: "{secret_display}",
                                                                "data-aeon-part": "credential-value",
                                                                "data-aeon-state": if showing_secret { "revealed" } else { "masked" },
                                                                aria_label: "Key {n} SERVER_PRIVATE_KEY",
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if let Some(ref cert) = cert_opt {
                                        {
                                            let cert_state = if cert.active { "active" } else { "revoked" };
                                            let serial_full = cert.serial_number.clone();
                                            let serial_short = crate::dev_keys::dev_key_short_pubkey(&cert.serial_number);
                                            let certifier_full = cert.certifier.clone();
                                            let certifier_short = crate::dev_keys::dev_key_short_pubkey(&cert.certifier);
                                            rsx! {
                                                div { "data-aeon-part": "cert", "data-aeon-state": "{cert_state}",
                                                    div { "data-aeon-part": "cert-bar",
                                                        div { "data-aeon-part": "cert-summary",
                                                            span { "data-aeon-part": "cert-dot", "data-aeon-state": "{cert_state}", aria_hidden: "true" }
                                                            span { "data-aeon-part": "cert-title", "BRC-52 certificate" }
                                                            span { "data-aeon-part": "cert-status", "data-aeon-state": "{cert_state}",
                                                                {if cert.active { "Active" } else { "Revoked" }}
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            "data-aeon-part": "cert-toggle",
                                                            aria_expanded: is_inspecting_cert,
                                                            onclick: move |_| { crate::sound::click();
                                                                dev_keys_chart.send(DevKeysPanelEvent::InspectCert { n });
                                                            },
                                                            {if is_inspecting_cert { "Hide details" } else { "Certificate details" }}
                                                        }
                                                    }
                                                    if is_inspecting_cert {
                                                        dl { "data-aeon-part": "cert-details",
                                                            div { "data-aeon-part": "cert-row",
                                                                dt { "Status" }
                                                                dd {
                                                                    {if cert.active {
                                                                        "Active — included in Copy .env exports"
                                                                    } else {
                                                                        "Revoked — omitted from future .env exports"
                                                                    }}
                                                                }
                                                            }
                                                            div { "data-aeon-part": "cert-row",
                                                                dt { "Serial" }
                                                                dd {
                                                                    button {
                                                                        r#type: "button",
                                                                        "data-aeon-part": "cert-copy",
                                                                        title: "{serial_full}",
                                                                        onclick: move |_| { crate::sound::click();
                                                                            if copy_to_clipboard(&serial_full).is_ok() {
                                                                                toast.set(Some(ToastNotice {
                                                                                    title: "Certificate serial copied".into(),
                                                                                    body: None,
                                                                                    tone: "success",
                                                                                }));
                                                                            }
                                                                        },
                                                                        "{serial_short}"
                                                                    }
                                                                }
                                                            }
                                                            div { "data-aeon-part": "cert-row",
                                                                dt { "Certifier" }
                                                                dd {
                                                                    button {
                                                                        r#type: "button",
                                                                        "data-aeon-part": "cert-copy",
                                                                        title: "{certifier_full}",
                                                                        onclick: move |_| { crate::sound::click();
                                                                            if copy_to_clipboard(&certifier_full).is_ok() {
                                                                                toast.set(Some(ToastNotice {
                                                                                    title: "Certifier key copied".into(),
                                                                                    body: None,
                                                                                    tone: "success",
                                                                                }));
                                                                            }
                                                                        },
                                                                        "{certifier_short}"
                                                                    }
                                                                }
                                                            }
                                                            div { "data-aeon-part": "cert-row",
                                                                dt { "Scope" }
                                                                dd { "Isolated server wallet — cannot sign as your identity" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if is_funding {
                                        div { class: "settings-form", "data-aeon-part": "fund", style: "display: flex; flex-direction: column; gap: 8px;",
                                            input {
                                                placeholder: "Amount (sats), e.g. 10000",
                                                value: "{amount_val}",
                                                oninput: move |e| {
                                                    let digits: String = e.value().chars().filter(|c| c.is_ascii_digit()).collect();
                                                    draft.write().amount = digits;
                                                },
                                            }
                                            div { style: "display: flex; gap: 6px; flex-wrap: wrap;",
                                                for sats in crate::dev_keys::DEV_KEY_FUND_PRESETS {
                                                    button {
                                                        r#type: "button",
                                                        class: "permission-chip",
                                                        "data-aeon-state": if fund_sats == sats { "selected" } else { "idle" },
                                                        onclick: move |_| { crate::sound::click(); draft.write().amount = sats.to_string() },
                                                        "{sats} sats"
                                                    }
                                                }
                                            }
                                            div { class: "actions", style: "display: flex; gap: 8px;",
                                                button::Root {
                                                    variant: button::ButtonVariant::Ghost,
                                                    class: "btn btn-ghost",
                                                    disabled: busy,
                                                    onclick: move |_| { crate::sound::click();
                                                        draft.write().amount.clear();
                                                        dev_keys_chart.send(DevKeysPanelEvent::Cancel);
                                                    },
                                                    button::Label { "Cancel" }
                                                }
                                                button::Root {
                                                    variant: button::ButtonVariant::Solid,
                                                    class: "btn btn-primary",
                                                    disabled: fund_sats == 0 || busy,
                                                    onclick: move |_| { crate::sound::click();
                                                        if fund_sats == 0 || busy {
                                                            return;
                                                        }
                                                        action_chart.send(AsyncActionEvent::Start { action: "fund".into() });
                                                        let svc_go = Arc::clone(&svc_fund);
                                                        spawn(async move {
                                                            match crate::dev_keys::fund_dev_wallet_async(&svc_go, n, fund_sats).await {
                                                                Ok(_) => {
                                                                    draft.write().amount.clear();
                                                                    bump_dev_keys_rev(draft);
                                                                    dev_keys_chart.send(DevKeysPanelEvent::Done);
                                                                    action_chart.send(AsyncActionEvent::Succeed);
                                                                    toast.set(Some(ToastNotice {
                                                                        title: format!("Sent {fund_sats} sats to Key {n}"),
                                                                        body: None,
                                                                        tone: "success",
                                                                    }));
                                                                }
                                                                Err(err) => {
                                                                    action_chart.send(AsyncActionEvent::Fail { error: err.clone() });
                                                                    toast.set(Some(ToastNotice {
                                                                        title: "Developer key".into(),
                                                                        body: Some(err),
                                                                        tone: "error",
                                                                    }));
                                                                }
                                                            }
                                                        });
                                                    },
                                                    button::Label {
                                                        {if running("fund") { "Sending…".to_string() } else if fund_sats > 0 { format!("Fund {fund_sats} sats") } else { "Fund".to_string() }}
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        div { "data-aeon-part": "key-actions",
                                            if let Some(ref stub) = legacy_stub {
                                                {
                                                    let pk_copy = stub.public_key.clone();
                                                    let stub_id = stub.id.clone();
                                                    rsx! {
                                                        button::Root {
                                                            variant: button::ButtonVariant::Ghost,
                                                            class: "btn btn-ghost",
                                                            onclick: move |_| { crate::sound::click();
                                                                if copy_to_clipboard(&pk_copy).is_ok() {
                                                                    toast.set(Some(ToastNotice {
                                                                        title: "Copied public key".into(),
                                                                        body: None,
                                                                        tone: "success",
                                                                    }));
                                                                }
                                                            },
                                                            button::Label { "Copy key" }
                                                        }
                                                        button::Root {
                                                            variant: button::ButtonVariant::Ghost,
                                                            class: "btn btn-ghost",
                                                            disabled: busy,
                                                            onclick: move |_| { crate::sound::click();
                                                                draft.write().pending_action = Some(DevKeysPendingAction::RemoveLegacyStub(stub_id.clone()));
                                                                action_chart.send(AsyncActionEvent::Request {
                                                                    action: "remove".into(),
                                                                    confirm: AsyncActionConfirm {
                                                                        title: "Remove legacy developer key?".into(),
                                                                        body: "Removes this preserved legacy key record from local storage.".into(),
                                                                        confirm_label: "Remove".into(),
                                                                        cancel_label: None,
                                                                        danger: true,
                                                                    },
                                                                });
                                                            },
                                                            button::Label { "Remove" }
                                                        }
                                                    }
                                                }
                                            } else {
                                                if wallet_opt.is_some() {
                                                    button::Root {
                                                        variant: button::ButtonVariant::Solid,
                                                        class: "btn btn-primary",
                                                        disabled: pk_opt.is_none() || busy,
                                                        onclick: move |_| { crate::sound::click();
                                                            draft.write().amount.clear();
                                                            dev_keys_chart.send(DevKeysPanelEvent::Fund { n });
                                                        },
                                                        button::Label { "Fund" }
                                                    }
                                                }
                                                button::Root {
                                                    variant: if wallet_opt.is_some() { button::ButtonVariant::Outline } else { button::ButtonVariant::Solid },
                                                    class: if wallet_opt.is_some() { "btn" } else { "btn btn-primary" },
                                                    "data-aeon-state": if env_copied { "copied" } else { "idle" },
                                                    disabled: pk_opt.is_none() || busy,
                                                    onclick: move |_| { crate::sound::click();
                                                        if is_active_sign {
                                                            draft.write().pending_action = Some(DevKeysPendingAction::CopyConfig(n));
                                                            action_chart.send(AsyncActionEvent::Request {
                                                                action: "copy".into(),
                                                                confirm: AsyncActionConfirm {
                                                                    title: format!("Copy Key {n} .env?"),
                                                                    body: copy_body_text.clone(),
                                                                    confirm_label: "Copy .env".into(),
                                                                    cancel_label: None,
                                                                    danger: false,
                                                                },
                                                            });
                                                        } else {
                                                            match crate::dev_keys::export_dev_key_config(&svc_env, n) {
                                                                Ok(env_cfg) => {
                                                                    if crate::state::copy_secret_to_clipboard(&env_cfg).is_ok() {
                                                                        mark_dev_key_copied(draft, env_target.clone());
                                                                        toast.set(Some(ToastNotice {
                                                                            title: format!("Key {n} .env copied"),
                                                                            body: None,
                                                                            tone: "success",
                                                                        }));
                                                                    } else {
                                                                        toast.set(Some(ToastNotice {
                                                                            title: "Developer key".into(),
                                                                            body: Some("Could not copy the .env config.".into()),
                                                                            tone: "error",
                                                                        }));
                                                                    }
                                                                }
                                                                Err(err) => {
                                                                    toast.set(Some(ToastNotice {
                                                                        title: "Developer key".into(),
                                                                        body: Some(err),
                                                                        tone: "error",
                                                                    }));
                                                                }
                                                            }
                                                        }
                                                    },
                                                    if env_copied { CheckIcon { size: 14 } } else { CopyIcon { size: 14 } }
                                                    button::Label { {if env_copied { "Copied" } else if running("copy") { "Copying…" } else { "Copy .env" }} }
                                                }
                                                if has_active_cert {
                                                    button::Root {
                                                        variant: button::ButtonVariant::Ghost,
                                                        class: "btn btn-danger",
                                                        "data-aeon-part": "revoke",
                                                        disabled: busy,
                                                        onclick: move |_| { crate::sound::click();
                                                            draft.write().pending_action = Some(DevKeysPendingAction::RevokeCert(n));
                                                            action_chart.send(AsyncActionEvent::Request {
                                                                action: "revoke".into(),
                                                                confirm: AsyncActionConfirm {
                                                                    title: format!("Revoke Key {n} certificate?"),
                                                                    body: "Servers should stop trusting this certificate. The isolated wallet balance is unchanged — Recover still moves money back.".into(),
                                                                    confirm_label: "Revoke".into(),
                                                                    cancel_label: None,
                                                                    danger: true,
                                                                },
                                                            });
                                                        },
                                                        button::Label { {if running("revoke") { "Revoking…" } else { "Revoke" }} }
                                                    }
                                                }
                                                if can_recover {
                                                    button::Root {
                                                        variant: button::ButtonVariant::Ghost,
                                                        class: "btn btn-ghost",
                                                        disabled: pk_opt.is_none() || busy,
                                                        onclick: move |_| { crate::sound::click();
                                                            draft.write().pending_action = Some(DevKeysPendingAction::Recover(n));
                                                            action_chart.send(AsyncActionEvent::Request {
                                                                action: "recover".into(),
                                                                confirm: AsyncActionConfirm {
                                                                    title: format!("Recover Key {n}?"),
                                                                    body: "Moves its money back here. Items and tokens stay with the server. Stop the server first.".into(),
                                                                    confirm_label: "Recover".into(),
                                                                    cancel_label: None,
                                                                    danger: false,
                                                                },
                                                            });
                                                        },
                                                        button::Label { {if running("recover") { "Recovering…" } else { "Recover" }} }
                                                    }
                                                }
                                                if let Some(ref w) = wallet_opt {
                                                    button::Root {
                                                        variant: button::ButtonVariant::Ghost,
                                                        class: "btn btn-ghost",
                                                        disabled: pk_opt.is_none() || busy || w.refreshing,
                                                        onclick: move |_| { crate::sound::click();
                                                            action_chart.send(AsyncActionEvent::Start { action: "refresh".into() });
                                                            let svc_go = Arc::clone(&svc_ref);
                                                            spawn(async move {
                                                                let _ = crate::dev_keys::refresh_dev_wallet_async(&svc_go, n).await;
                                                                action_chart.send(AsyncActionEvent::Succeed);
                                                                bump_dev_keys_rev(draft);
                                                            });
                                                        },
                                                        button::Label { {if w.refreshing { "Refreshing…" } else { "Refresh" }} }
                                                    }
                                                }
                                                if can_remove {
                                                    button::Root {
                                                        variant: button::ButtonVariant::Ghost,
                                                        class: "btn btn-danger",
                                                        disabled: busy,
                                                        onclick: move |_| { crate::sound::click();
                                                            draft.write().pending_action = Some(DevKeysPendingAction::Remove(n));
                                                            action_chart.send(AsyncActionEvent::Request {
                                                                action: "remove".into(),
                                                                confirm: AsyncActionConfirm {
                                                                    title: format!("Remove Key {n}?"),
                                                                    body: "A server still holding it keeps working until you stop it.".into(),
                                                                    confirm_label: "Remove".into(),
                                                                    cancel_label: None,
                                                                    danger: true,
                                                                },
                                                            });
                                                        },
                                                        button::Label { {if running("remove") { "Removing…" } else { "Remove" }} }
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

            if local_approval.is_none() {
                crate::ui::primitives::AsyncActionPrompt {
                    confirm: confirm_modal.map(|c| crate::ui::primitives::AsyncConfirmSpec {
                        title: c.title,
                        body: c.body,
                        confirm_label: c.confirm_label,
                        cancel_label: c.cancel_label,
                        danger: c.danger,
                    }),
                    state_attr: action_state,
                    on_cancel: move |_| {
                        draft.write().pending_action = None;
                        action_chart.send(AsyncActionEvent::Cancel);
                    },
                    on_confirm: move |_| {
                        execute_dev_key_pending_action(draft, action_chart, Arc::clone(&svc_confirm), toast);
                    },
                }
            }
        }
    }
}
