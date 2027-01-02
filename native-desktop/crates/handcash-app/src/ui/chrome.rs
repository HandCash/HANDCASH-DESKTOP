// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of HandCash Desktop wallet chrome components:
//! - `src/components/FiatCurrencyMenu.tsx`
//! - `src/components/WalletAccountMenu.tsx`
//! - `src/components/WalletActionDock.tsx`
//! - `src/components/AppToastHost.tsx`

use crate::icons::{
    AddIcon, AppsIcon, BackIcon, CheckIcon, CloseIcon, CopyIcon, DownloadIcon, EditIcon,
    ExpandMoreIcon, FiatFlagIcon, FireIcon, LaunchIcon, PersonAddIcon, SendIcon, SettingsIcon,
    SwapIcon, TickerCoinMark,
};
use crate::machines::{
    session_to_wallet_profile, FiatCode, MarketCoin, NavChild, NavSection, ToastNotice,
};
use crate::state::{copy_to_clipboard, format_bsv, AppServices, SessionSummary, WalletSnapshot};
use crate::ui::primitives::ProfileAvatar;
use aeon_dioxus::{use_aeon_machine, AeonMachineHandle};
use dioxus::prelude::*;
use handcash_machines::app::{AppEvent, AppMachine};
use handcash_machines::wallet_account_menu::{
    WalletAccountMenuEvent, WalletAccountMenuMachine, WalletAccountMenuState,
};
use std::sync::Arc;

/// Tone for a docked CTA inside `WalletActionBar` (`placement="nav"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionTone {
    Primary,
    Secondary,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionIcon {
    Add,
    Check,
    Close,
    Back,
    Send,
    Fire,
    PersonAdd,
    Download,
    Copy,
    Launch,
    Apps,
    Settings,
    Swap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockActionSpec {
    pub id: &'static str,
    pub label: std::borrow::Cow<'static, str>,
    pub short_label: std::borrow::Cow<'static, str>,
    pub tone: ActionTone,
    pub icon: ActionIcon,
    pub disabled: bool,
    pub title: Option<std::borrow::Cow<'static, str>>,
    pub tertiary_before: Option<Box<DockActionSpec>>,
}

impl DockActionSpec {
    pub const fn new(
        id: &'static str,
        label: &'static str,
        tone: ActionTone,
        icon: ActionIcon,
    ) -> Self {
        Self {
            id,
            label: std::borrow::Cow::Borrowed(label),
            short_label: std::borrow::Cow::Borrowed(label),
            tone,
            icon,
            disabled: false,
            title: None,
            tertiary_before: None,
        }
    }

    pub fn new_owned(
        id: &'static str,
        label: impl Into<String>,
        tone: ActionTone,
        icon: ActionIcon,
    ) -> Self {
        let owned = label.into();
        Self {
            id,
            label: std::borrow::Cow::Owned(owned.clone()),
            short_label: std::borrow::Cow::Owned(owned),
            tone,
            icon,
            disabled: false,
            title: None,
            tertiary_before: None,
        }
    }

    pub fn short_label(mut self, short_label: &'static str) -> Self {
        self.short_label = std::borrow::Cow::Borrowed(short_label);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn title_owned(mut self, title: impl Into<String>) -> Self {
        self.title = Some(std::borrow::Cow::Owned(title.into()));
        self
    }

    pub fn with_tertiary(mut self, tertiary: DockActionSpec) -> Self {
        self.tertiary_before = Some(Box::new(tertiary));
        self
    }
}

/// Declarative CTA specification docked directly into `.wallet-nav-titlebar-tabs[data-permission=""]`
/// and `.wallet-nav-bar-track`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockSpec {
    pub aria_label: &'static str,
    pub secondary: Option<DockActionSpec>,
    pub primary: DockActionSpec,
}

impl DockSpec {
    pub fn three(
        aria_label: &'static str,
        tertiary: DockActionSpec,
        secondary: DockActionSpec,
        primary: DockActionSpec,
    ) -> Self {
        Self {
            aria_label,
            secondary: Some(secondary.with_tertiary(tertiary)),
            primary,
        }
    }

    pub fn actions(&self) -> Vec<DockActionSpec> {
        let mut actions = Vec::with_capacity(3);
        if let Some(ref sec) = self.secondary {
            if let Some(ref tert) = sec.tertiary_before {
                actions.push((**tert).clone());
            }
            let mut clean_sec = sec.clone();
            clean_sec.tertiary_before = None;
            actions.push(clean_sec);
        }
        if let Some(ref tert) = self.primary.tertiary_before {
            actions.push((**tert).clone());
        }
        let mut clean_prim = self.primary.clone();
        clean_prim.tertiary_before = None;
        actions.push(clean_prim);
        actions
    }

    pub fn default_highlighted_idx(&self, actions: &[DockActionSpec]) -> Option<usize> {
        // Prefer the primary CTA when enabled; never promote Cancel/secondary into a green resting highlight.
        if !self.primary.disabled {
            actions.len().checked_sub(1)
        } else {
            None
        }
    }

    pub fn default_cta_attr(&self) -> Option<&'static str> {
        let actions = self.actions();
        self.default_highlighted_idx(&actions).map(|i| {
            if actions[i].tone == ActionTone::Danger {
                "danger"
            } else {
                "primary"
            }
        })
    }
}

/// Monotonic CTA dispatch event (`(sequence, action_id)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DockTrigger {
    pub seq: u64,
    pub action_id: &'static str,
}

/// Canonical WalletNav Action Bar channel provided by `Dashboard` via Dioxus context.
/// Every wallet activity and approval flow registers its declarative `DockSpec` here so
/// desktop titlebar pills and compact/mobile bottom action bars stay 100% consistent.
#[derive(Clone, Copy)]
pub struct WalletActionDock {
    pub spec: Signal<Option<DockSpec>>,
    pub trigger: Signal<DockTrigger>,
}

impl WalletActionDock {
    pub fn new() -> Self {
        Self {
            spec: Signal::new(None),
            trigger: Signal::new(DockTrigger::default()),
        }
    }

    pub fn try_use() -> Option<Self> {
        try_use_context::<Self>()
    }

    pub fn set(&mut self, desired: Option<DockSpec>) {
        if *self.spec.peek() != desired {
            self.spec.set(desired);
        }
    }

    pub fn clear(&mut self) {
        if self.spec.peek().is_some() {
            self.spec.set(None);
        }
    }
}

/// Bind a panel's declarative `DockSpec` to the active `WalletActionDock` and dispatch
/// clicks to `on_action` (always invoking the latest closure with zero `use_signal` calls).
/// Returns a `Copy` `EventHandler<&'static str>` invoking the exact same handler for inline fallbacks.
pub fn use_wallet_action_dock(
    dock: Option<WalletActionDock>,
    desired: Option<DockSpec>,
    on_action: impl FnMut(&'static str) + 'static,
) -> EventHandler<&'static str> {
    let ctx_dock = WalletActionDock::try_use();
    let sub_dock = dock.or(ctx_dock);
    let last_seq = use_hook(|| {
        std::rc::Rc::new(std::cell::Cell::new(
            sub_dock.map(|d| d.trigger.peek().seq).unwrap_or_default(),
        ))
    });
    let is_active = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(dock.is_some())));
    is_active.set(dock.is_some());
    if let Some(mut d) = dock {
        d.set(desired);
    }
    let handler_slot = use_hook(|| {
        std::rc::Rc::new(std::cell::RefCell::new(
            None::<Box<dyn FnMut(&'static str)>>
        ))
    });
    *handler_slot.borrow_mut() = Some(Box::new(on_action));
    let slot_eff = handler_slot.clone();
    let active_eff = is_active.clone();
    use_effect(move || {
        let Some(d) = sub_dock else {
            return;
        };
        let trig = *d.trigger.read();
        if trig.seq == last_seq.get() {
            return;
        }
        last_seq.set(trig.seq);
        if !active_eff.get() {
            return;
        }
        let cb_opt = slot_eff.borrow_mut().take();
        if let Some(mut cb) = cb_opt {
            cb(trig.action_id);
            if slot_eff.borrow().is_none() {
                *slot_eff.borrow_mut() = Some(cb);
            }
        }
    });
    EventHandler::new(move |action_id: &'static str| {
        let cb_opt = handler_slot.borrow_mut().take();
        if let Some(mut cb) = cb_opt {
            cb(action_id);
            if handler_slot.borrow().is_none() {
                *handler_slot.borrow_mut() = Some(cb);
            }
        }
    })
}

/// Shared signal tracking which dashboard dropdown menu is currently open
/// (e.g. `Some("account")`, `Some("fiat")`, `Some("settings-fiat")`).
/// Provided by `Dashboard` so nested dropdowns close on outside click and
/// remain mutually exclusive with hero menus.
#[derive(Clone, Copy)]
pub struct OpenMenuSignal(pub Signal<Option<&'static str>>);

fn render_action_icon(icon: ActionIcon) -> Element {
    match icon {
        ActionIcon::Add => rsx! { AddIcon { size: 17 } },
        ActionIcon::Check => rsx! { CheckIcon { size: 18 } },
        ActionIcon::Close => rsx! { CloseIcon { size: 18 } },
        ActionIcon::Back => rsx! { BackIcon { size: 18 } },
        ActionIcon::Send => rsx! { SendIcon { size: 17 } },
        ActionIcon::Fire => rsx! { FireIcon { size: 17 } },
        ActionIcon::PersonAdd => rsx! { PersonAddIcon { size: 17 } },
        ActionIcon::Download => rsx! { DownloadIcon { size: 17 } },
        ActionIcon::Copy => rsx! { CopyIcon { size: 16 } },
        ActionIcon::Launch => rsx! { LaunchIcon { size: 17 } },
        ActionIcon::Apps => rsx! { AppsIcon { size: 17 } },
        ActionIcon::Settings => rsx! { SettingsIcon { size: 17 } },
        ActionIcon::Swap => rsx! { SwapIcon { size: 17 } },
    }
}

/// 1:1 port of `src/components/WalletActionBar.tsx` (`<footer class="wallet-action-bar wallet-action-bar--nav">`).
#[component]
pub fn WalletActionBarFooter(
    spec: DockSpec,
    #[props(into, default)] trigger: Option<Signal<DockTrigger>>,
    #[props(default)] on_action: Option<EventHandler<&'static str>>,
) -> Element {
    let mut hovered_idx = use_signal(|| Option::<usize>::None);
    let actions = spec.actions();

    let fallback_idx: Option<usize> = spec.default_highlighted_idx(&actions);

    let cur_hover = (*hovered_idx.read()).filter(|&i| actions.get(i).is_some_and(|a| !a.disabled));
    let highlighted_idx = cur_hover.or(fallback_idx);

    let data_cta = highlighted_idx.map(|i| {
        if actions[i].tone == ActionTone::Danger {
            "danger"
        } else {
            "primary"
        }
    });

    rsx! {
        footer {
            class: "wallet-action-bar wallet-action-bar--nav",
            role: "group",
            aria_label: "{spec.aria_label}",
            "data-cta": data_cta,
            onmouseleave: move |_| hovered_idx.set(None),
            for (idx, action) in actions.into_iter().enumerate() {
                {
                    let is_highlighted = highlighted_idx == Some(idx) && !action.disabled;
                    let slot_tone = if !is_highlighted {
                        "neutral"
                    } else if action.tone == ActionTone::Danger {
                        "danger"
                    } else {
                        "primary"
                    };
                    let slot_class = format!("wallet-action-slot wallet-action-slot--{slot_tone}");
                    let btn_class = match action.tone {
                        ActionTone::Primary => "wallet-nav-tab wallet-nav-tab-accept",
                        ActionTone::Danger => "wallet-nav-tab wallet-nav-tab-danger",
                        ActionTone::Secondary => "wallet-nav-tab wallet-nav-tab-deny",
                    };
                    let aid = action.id;
                    let title_text = action.title.as_deref().unwrap_or(&action.label);
                    rsx! {
                        span {
                            key: "{action.id}-{idx}",
                            class: "{slot_class}",
                            "data-highlighted": if is_highlighted { Some("") } else { None },
                            button {
                                r#type: "button",
                                class: "{btn_class}",
                                "data-selected": if is_highlighted { Some("") } else { None },
                                disabled: action.disabled,
                                title: "{title_text}",
                                aria_label: "{action.label}",
                                onmouseenter: move |_| hovered_idx.set(Some(idx)),
                                onclick: move |_| { crate::sound::click();
                                    if let Some(mut trig) = trigger {
                                        let next_seq = trig.peek().seq.wrapping_add(1);
                                        trig.set(DockTrigger {
                                            seq: next_seq,
                                            action_id: aid,
                                        });
                                    }
                                    if let Some(cb) = on_action {
                                        cb.call(aid);
                                    }
                                },                                span { class: "wallet-nav-tab-icon",
                                    {render_action_icon(action.icon)}
                                }
                                span { class: "wallet-nav-tab-label", "{action.label}" }
                                span { class: "wallet-nav-tab-label-short", "{action.short_label}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/WalletActionBar.tsx` (`placement="nav"`),
/// rendered directly inside `.wallet-nav-titlebar-tabs[data-permission=""]`.
#[component]
pub fn WalletActionBarNav(spec: DockSpec, trigger: Signal<DockTrigger>) -> Element {
    let aria = spec.aria_label;
    rsx! {
        div {
            class: "wallet-nav-titlebar-tabs",
            role: "group",
            aria_label: "{aria}",
            "data-permission": "",
            WalletActionBarFooter { spec, trigger }
        }
    }
}

/// 1:1 port of `src/components/WalletActionBar.tsx` (`placement="inline"`),
/// used when a `WalletRequestTemplate` or approval flow renders outside `WalletNav`
/// (e.g. Desktop side-column permission prompts, locked-wallet modals, or isolated tests).
#[component]
pub fn WalletActionBarInline(
    spec: DockSpec,
    #[props(default)] class: Option<String>,
    on_action: EventHandler<&'static str>,
) -> Element {
    let actions = spec.actions();
    let extra = class.unwrap_or_default();
    let cls = format!("wallet-action-bar wallet-action-bar--inline {extra}");
    rsx! {
        footer {
            class: "{cls.trim()}",
            role: "group",
            aria_label: "{spec.aria_label}",
            for (idx, action) in actions.into_iter().enumerate() {
                {
                    let btn_class = match action.tone {
                        ActionTone::Primary => "btn btn-primary",
                        ActionTone::Danger => "btn btn-danger",
                        ActionTone::Secondary => "btn btn-ghost",
                    };
                    let aid = action.id;
                    let title_text = action.title.as_deref().unwrap_or(&action.label);
                    rsx! {
                        button {
                            key: "{action.id}-{idx}",
                            r#type: "button",
                            class: "{btn_class}",
                            disabled: action.disabled,
                            title: "{title_text}",
                            aria_label: "{action.label}",
                            onclick: move |_| { crate::sound::click(); on_action.call(aid) },
                            {render_action_icon(action.icon)}
                            span { "{action.label}" }
                        }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/FiatCurrencyMenu.tsx` (25 HandCash supported fiat currencies persisted to durable store).
#[component]
pub fn FiatCurrencyMenu(
    mut fiat_code: Signal<FiatCode>,
    amount_label: String,
    mut open_menu: Signal<Option<&'static str>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let open = *open_menu.read() == Some("fiat");
    let current = *fiat_code.read();

    rsx! {
        div {
            class: "wallet-nav-actions-pill wallet-hero-metric fiat-currency-menu",
            "data-aeon-scope": "fiat-currency",
            "data-aeon-state": if open { "open" } else { "closed" },
            onclick: move |e| {
                e.stop_propagation();
            },
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape && *open_menu.read() == Some("fiat") {
                    open_menu.set(None);
                }
            },
            button {
                r#type: "button",
                class: "fiat-currency-trigger",
                "data-aeon-part": "trigger",
                aria_haspopup: "dialog",
                aria_expanded: open,
                aria_controls: "fiat-currency-dropdown",
                title: "Choose display currency",
                aria_label: "{amount_label} {current.iso()} · Choose display currency",
                onclick: move |_| { crate::sound::click();
                    let prev = *open_menu.read();
                    let next = if prev == Some("fiat") { None } else { Some("fiat") };
                    open_menu.set(next);
                },
                span { class: "fiat-currency-flag", aria_hidden: true,
                    FiatFlagIcon { code: current, size: 20 }
                }
                span { class: "wallet-hero-metric-amount", "{amount_label}" }
                ExpandMoreIcon {
                    size: 16,
                    class: if open { "wallet-account-caret is-open" } else { "wallet-account-caret" },
                }
            }

            if open {
                section {
                    id: "fiat-currency-dropdown",
                    class: "wallet-account-dropdown fiat-currency-menu-dropdown",
                    "data-aeon-part": "content",
                    aria_label: "Choose currency",
                    header { class: "wallet-account-heading",
                        div { strong { "Choose currency" } }
                        span { class: "wallet-account-count", "{FiatCode::ALL.len()}" }
                    }
                    ul { class: "wallet-account-list", role: "listbox", aria_label: "Currencies",
                        for opt in FiatCode::ALL {
                            {
                                let selected = opt == current;
                                let svc_save = Arc::clone(&services);
                                rsx! {
                                    li { key: "{opt.as_str()}",
                                        div { class: "wallet-account-row",
                                            button {
                                                r#type: "button",
                                                role: "option",
                                                aria_selected: selected,
                                                "data-aeon-state": if selected { "selected" } else { "idle" },
                                                class: if selected { "wallet-account-option is-selected" } else { "wallet-account-option" },
                                                onclick: move |_| { crate::sound::click();
                                                    fiat_code.set(opt);
                                                    svc_save.save_fiat_currency(opt);
                                                    if svc_save.current_fx_rates().rate_for(opt).is_none() {
                                                        let svc_bg = Arc::clone(&svc_save);
                                                        svc_save.engine.runtime_handle().spawn(async move {
                                                            svc_bg.refresh_fx_rates_async().await;
                                                        });
                                                    }
                                                    open_menu.set(None);
                                                },
                                                span { class: "wallet-account-option-lead",
                                                    span { class: "fiat-currency-option-flag", aria_hidden: true,
                                                        FiatFlagIcon { code: opt, size: 22 }
                                                    }
                                                    span { class: "wallet-account-option-copy",
                                                        strong { "{opt.iso()}" }
                                                        span { "{opt.name()}" }
                                                    }
                                                }
                                                if selected {
                                                    CheckIcon { size: 17, class: "wallet-account-option-check" }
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

/// 1:1 port of `src/components/FiatCurrencyPanel.tsx` (full-stage government-currency picker).
#[component]
pub fn FiatCurrencyPanel(
    mut fiat_code: Signal<FiatCode>,
    #[props(default)] on_picked: Option<EventHandler<FiatCode>>,
) -> Element {
    let services = try_use_context::<Arc<AppServices>>();
    let current = *fiat_code.read();

    rsx! {
        div {
            class: "panel fiat-currency-panel",
            "data-aeon-scope": "fiat-currency",
            "data-aeon-state": "open",
            ul {
                class: "fiat-currency-panel-list",
                "data-aeon-part": "list",
                role: "listbox",
                aria_label: "Government currency",
                for opt in FiatCode::ALL {
                    {
                        let selected = opt == current;
                        let svc_opt = services.clone();
                        rsx! {
                            li { key: "{opt.as_str()}", role: "none",
                                button {
                                    r#type: "button",
                                    role: "option",
                                    class: "fiat-currency-option",
                                    aria_selected: if selected { "true" } else { "false" },
                                    "data-aeon-state": if selected { "selected" } else { "idle" },
                                    onclick: move |_| { crate::sound::click();
                                        fiat_code.set(opt);
                                        if let Some(ref svc) = svc_opt {
                                            svc.save_fiat_currency(opt);
                                            if svc.current_fx_rates().rate_for(opt).is_none() {
                                                let svc_bg = Arc::clone(svc);
                                                svc.engine.runtime_handle().spawn(async move {
                                                    svc_bg.refresh_fx_rates_async().await;
                                                });
                                            }
                                        }
                                        if let Some(cb) = on_picked {
                                            cb.call(opt);
                                        }
                                    },
                                    span { class: "fiat-currency-option-flag", aria_hidden: true,
                                        FiatFlagIcon { code: opt, size: 22 }
                                    }
                                    span { class: "fiat-currency-option-copy",
                                        strong { "{opt.iso()}" }
                                        span { "{opt.name()}" }
                                    }
                                    if selected {
                                        span { class: "fiat-currency-option-check", aria_hidden: true, "✓" }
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

/// 1:1 port of `src/components/WalletAccountMenu.tsx` (multi-account switcher + holding status + Add wallet).
#[component]
pub fn WalletAccountMenu(
    profile: SessionSummary,
    app_machine: AeonMachineHandle<AppMachine>,
    snapshot: Signal<WalletSnapshot>,
    nav_section: Signal<NavSection>,
    nav_child: Signal<Option<NavChild>>,
    toast: Signal<Option<ToastNotice>>,
    open_menu: Signal<Option<&'static str>>,
    #[props(default)] chart: Option<AeonMachineHandle<WalletAccountMenuMachine>>,
    #[props(default)] identity_label: Option<String>,
    #[props(default)] identity_copy: Option<String>,
) -> Element {
    match chart {
        Some(menu_chart) => rsx! {
            WalletAccountMenuInner {
                profile,
                app_machine,
                snapshot,
                nav_section,
                nav_child,
                toast,
                open_menu,
                menu_chart,
                identity_label,
                identity_copy,
            }
        },
        None => rsx! {
            WalletAccountMenuWithOwnChart {
                profile,
                app_machine,
                snapshot,
                nav_section,
                nav_child,
                toast,
                open_menu,
                identity_label,
                identity_copy,
            }
        },
    }
}

#[component]
fn WalletAccountMenuWithOwnChart(
    profile: SessionSummary,
    app_machine: AeonMachineHandle<AppMachine>,
    snapshot: Signal<WalletSnapshot>,
    nav_section: Signal<NavSection>,
    nav_child: Signal<Option<NavChild>>,
    toast: Signal<Option<ToastNotice>>,
    open_menu: Signal<Option<&'static str>>,
    identity_label: Option<String>,
    identity_copy: Option<String>,
) -> Element {
    let menu_chart = use_aeon_machine::<WalletAccountMenuMachine>();
    rsx! {
        WalletAccountMenuInner {
            profile,
            app_machine,
            snapshot,
            nav_section,
            nav_child,
            toast,
            open_menu,
            menu_chart,
            identity_label,
            identity_copy,
        }
    }
}

#[component]
fn WalletAccountMenuInner(
    profile: SessionSummary,
    app_machine: AeonMachineHandle<AppMachine>,
    mut snapshot: Signal<WalletSnapshot>,
    mut nav_section: Signal<NavSection>,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
    mut open_menu: Signal<Option<&'static str>>,
    menu_chart: AeonMachineHandle<WalletAccountMenuMachine>,
    identity_label: Option<String>,
    identity_copy: Option<String>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let menu_state = menu_chart.state();
    let menu_ctx = menu_chart.context();
    let is_busy = matches!(
        menu_state,
        WalletAccountMenuState::Switching | WalletAccountMenuState::Creating
    );
    let open = *open_menu.read() == Some("account") || is_busy;
    use_effect(move || {
        let is_account_open = *open_menu.read() == Some("account");
        if !is_account_open && matches!(menu_chart.state(), WalletAccountMenuState::Open) {
            menu_chart.send(WalletAccountMenuEvent::Close);
        }
    });
    let state_attr = if is_busy {
        menu_chart.state_attr()
    } else if open {
        "open".to_string()
    } else {
        "closed".to_string()
    };

    // Subscribe to `snapshot` so background account discovery, BRC-249 holding changes,
    // and peer sync immediately re-render this menu even while it is open.
    let (snap_accounts, snap_own_profile) = {
        let s = snapshot.read();
        (s.vault_accounts.clone(), s.own_profile.clone())
    };
    let accounts = if snap_accounts.is_empty() {
        services.list_vault_accounts()
    } else {
        (*snap_accounts).clone()
    };
    let live_profile = services
        .current_session_summary()
        .unwrap_or_else(|| profile.clone());
    let signing_index = live_profile.account_index;
    let active_index = menu_ctx.viewed_account_index.unwrap_or(signing_index);
    let current_acc = accounts.iter().find(|a| a.index == active_index);
    let current_ik = current_acc
        .map(|a| a.identity_key.as_str())
        .unwrap_or(&live_profile.identity_key);
    let current_prof = if active_index == signing_index {
        let cached = || services.account_profile_for(&live_profile.chain, active_index, current_ik);
        match snap_own_profile {
            Some(mut prof) => {
                if prof.image_data_url.as_deref().is_none_or(|u| u.trim().is_empty()) {
                    prof.image_data_url = cached().and_then(|c| c.image_data_url);
                }
                Some(prof)
            }
            None => cached(),
        }
    } else {
        services.account_profile_for(&live_profile.chain, active_index, current_ik)
    };
    let current_handles = services.claimed_handles_for(&live_profile.chain, active_index, current_ik);
    let current_handle = current_handles.first().map(|h| format!("${}", h.handle));
    let current_handle_display = current_handles.first().map(|h| h.display.clone());
    // TS `walletIdentityChip`: claimed handle, else the short identity key.
    let short_ik = {
        let k = current_ik.trim();
        if k.chars().count() <= 16 {
            k.to_string()
        } else {
            let chars: Vec<char> = k.chars().collect();
            let head: String = chars[..8].iter().collect();
            let tail: String = chars[chars.len() - 6..].iter().collect();
            format!("{head}…{tail}")
        }
    };
    let current_name = identity_label
        .or_else(|| current_handle.clone())
        .or_else(|| current_prof.as_ref().map(|p| p.name.clone()))
        .unwrap_or_else(|| short_ik.clone());
    // Copy the pay address: the fully qualified claimed handle, else the identity key.
    let identity_copy = identity_copy
        .or(current_handle_display)
        .unwrap_or_else(|| current_ik.trim().to_string());
    let copy_title = format!("Copy {identity_copy}");
    let switch_seq = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(0u64)));
    let svc_open = Arc::clone(&services);
    let svc_create = Arc::clone(&services);

    rsx! {
        div {
            class: "wallet-account-menu",
                "data-aeon-scope": "wallet-account-menu",
                "data-aeon-state": "{state_attr}",
                onclick: move |e| {
                    e.stop_propagation();
                },
                onkeydown: move |e: KeyboardEvent| {
                    if e.key() == Key::Escape && *open_menu.read() == Some("account") {
                        menu_chart.send(WalletAccountMenuEvent::Close);
                        open_menu.set(None);
                    }
                },

                div { class: "wallet-hero-identity-row",
                    button {
                        r#type: "button",
                        class: "wallet-hero-identity",
                        "data-aeon-part": "trigger",
                        aria_controls: "wallet-account-dropdown",
                        aria_expanded: open,
                        aria_haspopup: "dialog",
                        disabled: is_busy,
                        title: "Switch wallet",
                        onclick: move |_| { crate::sound::click();
                            let prev = *open_menu.read();
                            if prev == Some("account") {
                                menu_chart.send(WalletAccountMenuEvent::Close);
                                open_menu.set(None);
                            } else {
                                if matches!(menu_chart.state(), WalletAccountMenuState::Closed) {
                                    menu_chart.send(WalletAccountMenuEvent::Toggle);
                                }
                                open_menu.set(Some("account"));
                                svc_open.spawn_discover_new_vault_accounts();
                            }
                        },
                        {
                            let trigger_label = current_prof
                                .as_ref()
                                .map(|p| p.name.clone())
                                .unwrap_or_else(|| current_name.clone());
                            let trigger_img = current_prof
                                .as_ref()
                                .and_then(|p| p.image_data_url.clone());
                            let trigger_ik = current_prof
                                .as_ref()
                                .map(|p| p.identity_key.clone())
                                .filter(|k| !k.trim().is_empty())
                                .or_else(|| {
                                    let k = current_ik.trim();
                                    (!k.is_empty()).then(|| k.to_string())
                                });
                            rsx! {
                                ProfileAvatar {
                                    label: trigger_label,
                                    image_url: trigger_img,
                                    identity_key: trigger_ik,
                                }
                            }
                        }
                        span { "{current_name}" }
                        ExpandMoreIcon {
                            size: 16,
                            class: if open { "wallet-account-caret is-open" } else { "wallet-account-caret" },
                        }
                    }
                    button {
                        r#type: "button",
                        class: "wallet-hero-identity-copy",
                        title: "{copy_title}",
                        aria_label: "Copy pay address",
                        onclick: move |_| match copy_to_clipboard(&identity_copy) {
                            Ok(()) => toast.set(Some(ToastNotice {
                                title: "Copied pay address".into(),
                                body: None,
                                tone: "success",
                            })),
                            Err(e) => toast.set(Some(ToastNotice {
                                title: "Copy failed".into(),
                                body: Some(e),
                                tone: "error",
                            })),
                        },
                        CopyIcon { size: 14 }
                    }
                }

                if open {
                    section {
                        id: "wallet-account-dropdown",
                        class: "wallet-account-dropdown",
                        "data-aeon-part": "content",
                        aria_label: "Choose wallet",
                        header { class: "wallet-account-heading",
                            div { strong { "Choose wallet" } }
                            span { class: "wallet-account-count", "{accounts.len()}" }
                        }

                        ul { class: "wallet-account-list", role: "listbox", aria_label: "Wallets",
                            for acc in accounts.iter() {
                                {
                                    let idx = acc.index;
                                    let selected = idx == active_index;
                                    let held_here = acc.held_here;
                                    let acc_prof = services.account_profile_for(&live_profile.chain, idx, &acc.identity_key);
                                    let acc_handles = services.claimed_handles_for(&live_profile.chain, idx, &acc.identity_key);
                                    let acc_handle = acc_handles.first().map(|h| {
                                        if acc_handles.len() > 1 {
                                            format!("${} +{}", h.handle, acc_handles.len() - 1)
                                        } else {
                                            format!("${}", h.handle)
                                        }
                                    });
                                    // TS label: account name, else Primary / Wallet N (set by list_vault_accounts).
                                    let fallback_label = acc.name.clone();
                                    let display_name = acc_prof
                                        .as_ref()
                                        .map(|p| p.name.clone())
                                        .unwrap_or_else(|| fallback_label.clone());
                                    let subtitle = if !held_here {
                                        "On another device".to_string()
                                    } else if let Some(ref h) = acc_handle {
                                        h.clone()
                                    } else if acc_prof.is_some() {
                                        fallback_label.clone()
                                    } else {
                                        "No public profile".to_string()
                                    };
                                    let svc_switch = Arc::clone(&services);
                                    let svc_edit = Arc::clone(&services);
                                    let switch_seq_row = std::rc::Rc::clone(&switch_seq);
                                    let switch_seq_edit = std::rc::Rc::clone(&switch_seq);
                                    let edit_label = if acc_prof.is_some() {
                                        format!("Edit {display_name} profile")
                                    } else {
                                        format!("Publish a profile for {display_name}")
                                    };
                                    let avatar_img = acc_prof.as_ref().and_then(|p| p.image_data_url.clone());
                                    let avatar_ik = acc_prof
                                        .as_ref()
                                        .map(|p| p.identity_key.clone())
                                        .filter(|k| !k.trim().is_empty())
                                        .or_else(|| {
                                            let k = acc.identity_key.trim();
                                            (!k.is_empty()).then(|| k.to_string())
                                        });
                                    rsx! {
                                        li { key: "{idx}",
                                            div { class: "wallet-account-row",
                                                button {
                                                    r#type: "button",
                                                    role: "option",
                                                    aria_selected: selected,
                                                    "data-aeon-state": if selected { "selected" } else { "idle" },
                                                    class: if selected { "wallet-account-option is-selected" } else { "wallet-account-option" },
                                                    disabled: is_busy,
                                                    onclick: move |_| { crate::sound::click();
                                                        if selected {
                                                            menu_chart.send(WalletAccountMenuEvent::Close);
                                                            open_menu.set(None);
                                                            return;
                                                        }
                                                        if !held_here || idx == signing_index {
                                                            let svc_persist = Arc::clone(&svc_switch);
                                                            let viewed_next = if held_here { None } else { Some(idx) };
                                                            svc_switch
                                                                .engine
                                                                .runtime_handle()
                                                                .spawn_blocking(move || {
                                                                    svc_persist.set_persisted_viewed_account_index(viewed_next);
                                                                });
                                                            if !held_here {
                                                                crate::native_services::spawn_fetch_viewed_account_readonly_snapshot(
                                                                    &svc_switch,
                                                                    idx,
                                                                    true,
                                                                );
                                                            } else if let Some(cur) = svc_switch.current_session_summary() {
                                                                svc_switch.spawn_post_switch_reconcile(cur.account_id, cur.generation);
                                                            }
                                                            menu_chart.send(WalletAccountMenuEvent::View {
                                                                account_index: viewed_next,
                                                            });
                                                            nav_child.set(None);
                                                            open_menu.set(None);
                                                            return;
                                                        }
                                                        menu_chart.send(WalletAccountMenuEvent::Choose { account_index: idx });
                                                        let my_seq = svc_switch.begin_switch_request();
                                                        switch_seq_row.set(my_seq);
                                                        let seq_check = std::rc::Rc::clone(&switch_seq_row);
                                                        let svc_bg = Arc::clone(&svc_switch);
                                                        open_menu.set(None);
                                                        nav_child.set(None);
                                                        spawn(async move {
                                                            let svc_act = Arc::clone(&svc_bg);
                                                            let switch_res = svc_bg
                                                                .engine
                                                                .runtime_handle()
                                                                .spawn_blocking(move || {
                                                                    let Some(next_profile) = svc_act.switch_vault_account_if_latest(idx, my_seq)? else {
                                                                        return Ok::<_, String>(None);
                                                                    };
                                                                    let fast_snap = svc_act.fast_switch_snapshot(&next_profile);
                                                                    Ok::<_, String>(Some((next_profile, fast_snap)))
                                                                })
                                                                .await
                                                                .unwrap_or_else(|e| Err(format!("Switch wallet task failed: {e}")));
                                                            if seq_check.get() != my_seq {
                                                                return;
                                                            }
                                                            match switch_res {
                                                                Ok(Some((next_profile, fast_snap))) => {
                                                                    let expected_id = next_profile.account_id.clone();
                                                                    let expected_gen = next_profile.generation;
                                                                    let still_current = svc_bg
                                                                        .current_session_summary()
                                                                        .is_some_and(|s| s.account_id == expected_id && s.generation == expected_gen);
                                                                    if !still_current {
                                                                        if matches!(menu_chart.state(), WalletAccountMenuState::Switching) {
                                                                            menu_chart.send(WalletAccountMenuEvent::Switched);
                                                                        }
                                                                        return;
                                                                    }
                                                                    let sats = fast_snap.balance.displayed_sats;
                                                                    snapshot.set(fast_snap);
                                                                    app_machine.send(AppEvent::AccountSwitched {
                                                                        profile: session_to_wallet_profile(&next_profile),
                                                                        balance_sats: sats,
                                                                    });
                                                                    if matches!(menu_chart.state(), WalletAccountMenuState::Switching) {
                                                                        menu_chart.send(WalletAccountMenuEvent::Switched);
                                                                    }
                                                                    svc_bg.spawn_post_switch_reconcile(expected_id, expected_gen);
                                                                }
                                                                Ok(None) => {
                                                                    if matches!(menu_chart.state(), WalletAccountMenuState::Switching) {
                                                                        menu_chart.send(WalletAccountMenuEvent::Switched);
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    open_menu.set(Some("account"));
                                                                    menu_chart.send(WalletAccountMenuEvent::Fail { error: e.clone() });
                                                                    toast.set(Some(ToastNotice {
                                                                        title: "Switch wallet".into(),
                                                                        body: Some(e),
                                                                        tone: "error",
                                                                    }));
                                                                }
                                                            }
                                                        });
                                                    },
                                                    span { class: "wallet-account-option-lead",
                                                        ProfileAvatar {
                                                            label: display_name.clone(),
                                                            image_url: avatar_img,
                                                            identity_key: avatar_ik,
                                                        }
                                                        span { class: "wallet-account-option-copy",
                                                            strong { "{display_name}" }
                                                            span { "{subtitle}" }
                                                        }
                                                    }
                                                    if selected {
                                                        CheckIcon { size: 17, class: "wallet-account-option-check" }
                                                    }
                                                }
                                                if held_here {
                                                    button {
                                                        r#type: "button",
                                                        class: "wallet-account-profile-btn",
                                                        disabled: is_busy,
                                                        title: "{edit_label}",
                                                        aria_label: "{edit_label}",
                                                        onclick: move |_| { crate::sound::click();
                                                            nav_child.set(None);
                                                            if selected {
                                                                nav_section.set(NavSection::Identity);
                                                                if matches!(menu_chart.state(), WalletAccountMenuState::Open) {
                                                                    menu_chart.send(WalletAccountMenuEvent::Close);
                                                                }
                                                                open_menu.set(None);
                                                                return;
                                                            }
                                                            menu_chart.send(WalletAccountMenuEvent::Choose { account_index: idx });
                                                            let my_seq = svc_edit.begin_switch_request();
                                                            switch_seq_edit.set(my_seq);
                                                            let seq_check = std::rc::Rc::clone(&switch_seq_edit);
                                                            let svc_bg = Arc::clone(&svc_edit);
                                                            open_menu.set(None);
                                                            spawn(async move {
                                                                let svc_act = Arc::clone(&svc_bg);
                                                                let switch_res = svc_bg
                                                                    .engine
                                                                    .runtime_handle()
                                                                    .spawn_blocking(move || {
                                                                        let Some(next_profile) = svc_act.switch_vault_account_if_latest(idx, my_seq)? else {
                                                                            return Ok::<_, String>(None);
                                                                        };
                                                                        let fast_snap = svc_act.fast_switch_snapshot(&next_profile);
                                                                        Ok::<_, String>(Some((next_profile, fast_snap)))
                                                                    })
                                                                    .await
                                                                    .unwrap_or_else(|e| Err(format!("Switch wallet task failed: {e}")));
                                                                if seq_check.get() != my_seq {
                                                                    return;
                                                                }
                                                                match switch_res {
                                                                    Ok(Some((next_profile, fast_snap))) => {
                                                                        let expected_id = next_profile.account_id.clone();
                                                                        let expected_gen = next_profile.generation;
                                                                        let still_current = svc_bg
                                                                            .current_session_summary()
                                                                            .is_some_and(|s| s.account_id == expected_id && s.generation == expected_gen);
                                                                        if !still_current {
                                                                            if matches!(menu_chart.state(), WalletAccountMenuState::Switching) {
                                                                                menu_chart.send(WalletAccountMenuEvent::Switched);
                                                                            }
                                                                            return;
                                                                        }
                                                                        let sats = fast_snap.balance.displayed_sats;
                                                                        snapshot.set(fast_snap);
                                                                        app_machine.send(AppEvent::AccountSwitched {
                                                                            profile: session_to_wallet_profile(&next_profile),
                                                                            balance_sats: sats,
                                                                        });
                                                                        nav_section.set(NavSection::Identity);
                                                                        if matches!(menu_chart.state(), WalletAccountMenuState::Switching) {
                                                                            menu_chart.send(WalletAccountMenuEvent::Switched);
                                                                        }
                                                                        if menu_chart.context().viewed_account_index.is_some() {
                                                                            menu_chart.send(WalletAccountMenuEvent::View { account_index: None });
                                                                        }
                                                                        svc_bg.spawn_post_switch_reconcile(expected_id, expected_gen);
                                                                    }
                                                                    Ok(None) => {
                                                                        if matches!(menu_chart.state(), WalletAccountMenuState::Switching) {
                                                                            menu_chart.send(WalletAccountMenuEvent::Switched);
                                                                        }
                                                                    }
                                                                    Err(e) => {
                                                                        open_menu.set(Some("account"));
                                                                        menu_chart.send(WalletAccountMenuEvent::Fail { error: e.clone() });
                                                                        toast.set(Some(ToastNotice {
                                                                            title: "Switch wallet".into(),
                                                                            body: Some(e),
                                                                            tone: "error",
                                                                        }));
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        EditIcon { size: 16 }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        button {
                            r#type: "button",
                            class: "wallet-account-create",
                            disabled: is_busy,
                            onclick: move |_| { crate::sound::click();
                                if matches!(menu_chart.state(), WalletAccountMenuState::Closed) {
                                    menu_chart.send(WalletAccountMenuEvent::Toggle);
                                }
                                menu_chart.send(WalletAccountMenuEvent::Create);
                                if let Some(history_base) =
                                    crate::native_services::resolved_history_base_url(&svc_create)
                                {
                                    let svc_bg = Arc::clone(&svc_create);
                                    spawn(async move {
                                        let svc_claim = Arc::clone(&svc_bg);
                                        let res = svc_bg
                                            .engine
                                            .runtime_handle()
                                            .spawn(async move {
                                                crate::native_services::claim_vault_account_with_url(
                                                    &svc_claim,
                                                    &history_base,
                                                )
                                                .await
                                            })
                                            .await
                                            .unwrap_or_else(|e| {
                                                Err(format!("Create wallet task failed: {e}"))
                                            });
                                        match res {
                                            Ok((row, next_profile)) => {
                                                let expected_id = next_profile.account_id.clone();
                                                let expected_gen = next_profile.generation;
                                                let svc_snap = Arc::clone(&svc_bg);
                                                let next_prof_snap = next_profile.clone();
                                                let Ok(next_snap) = svc_bg
                                                    .engine
                                                    .runtime_handle()
                                                    .spawn_blocking(move || svc_snap.fast_switch_snapshot(&next_prof_snap))
                                                    .await
                                                else {
                                                    open_menu.set(Some("account"));
                                                    menu_chart.send(WalletAccountMenuEvent::Fail {
                                                        error: "Create wallet snapshot task failed".into(),
                                                    });
                                                    return;
                                                };
                                                let still_current = svc_bg
                                                    .current_session_summary()
                                                    .is_some_and(|s| {
                                                        s.account_id == expected_id
                                                            && s.generation == expected_gen
                                                    });
                                                if !still_current {
                                                    if matches!(
                                                        menu_chart.state(),
                                                        WalletAccountMenuState::Creating
                                                    ) {
                                                        menu_chart.send(
                                                            WalletAccountMenuEvent::Created,
                                                        );
                                                    }
                                                    return;
                                                }
                                                let sats = next_snap.balance.displayed_sats;
                                                snapshot.set(next_snap);
                                                app_machine.send(AppEvent::AccountSwitched {
                                                    profile: session_to_wallet_profile(&next_profile),
                                                    balance_sats: sats,
                                                });
                                                nav_child.set(None);
                                                if matches!(
                                                    menu_chart.state(),
                                                    WalletAccountMenuState::Creating
                                                ) {
                                                    menu_chart.send(
                                                        WalletAccountMenuEvent::Created,
                                                    );
                                                }
                                                open_menu.set(None);
                                                svc_bg.spawn_post_switch_reconcile(expected_id, expected_gen);
                                                toast.set(Some(ToastNotice {
                                                    title: "Wallet created".into(),
                                                    body: Some(row.name),
                                                    tone: "success",
                                                }));
                                            }
                                            Err(e) => {
                                                open_menu.set(Some("account"));
                                                menu_chart.send(WalletAccountMenuEvent::Fail {
                                                    error: e.clone(),
                                                });
                                                toast.set(Some(ToastNotice {
                                                    title: "Create wallet".into(),
                                                    body: Some(e),
                                                    tone: "error",
                                                }));
                                            }
                                        }
                                    });
                                } else {
                                    let svc_bg = Arc::clone(&svc_create);
                                    spawn(async move {
                                        let svc_act = Arc::clone(&svc_bg);
                                        let res = svc_bg
                                            .engine
                                            .runtime_handle()
                                            .spawn_blocking(move || {
                                                if svc_act
                                                    .list_vault_accounts()
                                                    .iter()
                                                    .any(|a| !a.held_here)
                                                {
                                                    return Err("Another device holds this vault's wallets, and no backup host is configured to reserve a new one.".into());
                                                }
                                                let (row, next_profile) = svc_act.create_vault_account()?;
                                                let next_snap = svc_act.fast_switch_snapshot(&next_profile);
                                                Ok::<_, String>((row, next_profile, next_snap))
                                            })
                                            .await
                                            .unwrap_or_else(|e| Err(format!("Create wallet task failed: {e}")));
                                        match res {
                                            Ok((row, next_profile, next_snap)) => {
                                                let expected_id = next_profile.account_id.clone();
                                                let expected_gen = next_profile.generation;
                                                let still_current = svc_bg
                                                    .current_session_summary()
                                                    .is_some_and(|s| s.account_id == expected_id && s.generation == expected_gen);
                                                if !still_current {
                                                    if matches!(menu_chart.state(), WalletAccountMenuState::Creating) {
                                                        menu_chart.send(WalletAccountMenuEvent::Created);
                                                    }
                                                    return;
                                                }
                                                let sats = next_snap.balance.displayed_sats;
                                                snapshot.set(next_snap);
                                                app_machine.send(AppEvent::AccountSwitched {
                                                    profile: session_to_wallet_profile(&next_profile),
                                                    balance_sats: sats,
                                                });
                                                nav_child.set(None);
                                                if matches!(menu_chart.state(), WalletAccountMenuState::Creating) {
                                                    menu_chart.send(WalletAccountMenuEvent::Created);
                                                }
                                                open_menu.set(None);
                                                svc_bg.spawn_post_switch_reconcile(expected_id, expected_gen);
                                                toast.set(Some(ToastNotice {
                                                    title: "Wallet created".into(),
                                                    body: Some(row.name),
                                                    tone: "success",
                                                }));
                                            }
                                            Err(e) => {
                                                open_menu.set(Some("account"));
                                                menu_chart.send(WalletAccountMenuEvent::Fail {
                                                    error: e.clone(),
                                                });
                                                toast.set(Some(ToastNotice {
                                                    title: "Create wallet".into(),
                                                    body: Some(e),
                                                    tone: "error",
                                                }));
                                            }
                                        }
                                    });
                                }
                            },
                            AddIcon { size: 16 }
                            span { "Add wallet" }
                        }

                        if let Some(ref err) = menu_ctx.error {
                            p { class: "wallet-account-error", role: "alert", "{err}" }
                        }
                    }
                }
        }
    }
}

/// 1:1 port of `src/components/TickerCoinSelector.tsx` (multi-currency coin selector dropdown in `.wallet-hero-head`).
#[component]
pub fn TickerCoinSelector(
    mut active_coin: Signal<MarketCoin>,
    bsv_sats: u64,
    bsv_fiat_label: String,
    zero_fiat_label: String,
    #[props(default)] held: crate::state::HeldCoins,
    #[props(default)] fiat_code: FiatCode,
    #[props(default)] fx_rates: crate::state::FxRates,
    mut open_menu: Signal<Option<&'static str>>,
) -> Element {
    let open = *open_menu.read() == Some("coin");
    let services = try_use_context::<Arc<AppServices>>();
    let solana_enabled = true;
    let visible_coins = crate::solana::visible_market_coins(solana_enabled);
    let raw_current = *active_coin.read();
    let current = if raw_current == MarketCoin::Sol && !solana_enabled {
        MarketCoin::Bsv
    } else {
        raw_current
    };
    let sol_lamports = if solana_enabled {
        services
            .as_ref()
            .and_then(|svc| {
                let summary = svc.current_session_summary()?;
                crate::solana::read_cached_store(svc, &summary).map(|s| s.lamports_u64())
            })
            .unwrap_or(0)
    } else {
        0
    };
    let bsv_text = format_bsv(bsv_sats);
    let bsv_amount = bsv_text.trim_end_matches(" BSV").to_string();
    let trigger_aria = format!("Choose coin ({})", current.code());

    rsx! {
        div {
            class: "wallet-nav-actions-pill wallet-hero-metric ticker-coin-selector",
            "data-aeon-scope": "ticker-coin",
            "data-aeon-state": if open { "open" } else { "closed" },
            onclick: move |e| e.stop_propagation(),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape && *open_menu.read() == Some("coin") {
                    open_menu.set(None);
                }
            },
            button {
                r#type: "button",
                class: "ticker-coin-trigger",
                "data-aeon-part": "trigger",
                aria_haspopup: "dialog",
                aria_expanded: open,
                aria_label: "{trigger_aria}",
                title: "Choose coin",
                onclick: move |_| { crate::sound::click();
                    let next = if *open_menu.read() == Some("coin") { None } else { Some("coin") };
                    open_menu.set(next);
                },
                span { class: "ticker-coin-trigger-mark", aria_hidden: true,
                    TickerCoinMark { coin: current.as_str(), size: 18 }
                }
                span { class: "ticker-coin-trigger-code", "{current.code()}" }
                ExpandMoreIcon {
                    size: 16,
                    class: if open { "wallet-account-caret is-open" } else { "wallet-account-caret" },
                }
            }

            if open {
                section {
                    id: "ticker-coin-dropdown",
                    class: "wallet-account-dropdown ticker-coin-dropdown",
                    "data-aeon-part": "content",
                    aria_label: "Choose coin",
                    header { class: "wallet-account-heading",
                        div { strong { "Choose coin" } }
                        span { class: "wallet-account-count", "{visible_coins.len()}" }
                    }
                    ul { class: "wallet-account-list", role: "listbox", aria_label: "Coins",
                        for coin in visible_coins {
                            {
                                let selected = coin == current;
                                let amt_str = if coin == MarketCoin::Bsv {
                                    bsv_amount.clone()
                                } else if coin == MarketCoin::Sol {
                                    crate::state::format_coin(sol_lamports, coin.decimals())
                                } else {
                                    let units = held.units(coin).unwrap_or(0);
                                    crate::state::format_coin(units, coin.decimals())
                                };
                                let fiat_str = if coin == MarketCoin::Bsv {
                                    bsv_fiat_label.clone()
                                } else {
                                    let units = if coin == MarketCoin::Sol {
                                        sol_lamports
                                    } else {
                                        held.units(coin).unwrap_or(0)
                                    };
                                    if units > 0 {
                                        fx_rates
                                            .format_coin_fiat(coin, units, fiat_code)
                                            .unwrap_or_else(|| "—".to_string())
                                    } else {
                                        zero_fiat_label.clone()
                                    }
                                };
                                rsx! {
                                    li { key: "{coin.as_str()}",
                                        div { class: "wallet-account-row",
                                            button {
                                                r#type: "button",
                                                role: "option",
                                                aria_selected: selected,
                                                "data-aeon-state": if selected { "selected" } else { "idle" },
                                                class: if selected {
                                                    "wallet-account-option ticker-coin-row is-selected"
                                                } else {
                                                    "wallet-account-option ticker-coin-row"
                                                },
                                                onclick: move |_| { crate::sound::click();
                                                    active_coin.set(coin);
                                                    open_menu.set(None);
                                                },
                                                span { class: "wallet-account-option-lead",
                                                    span { class: "ticker-coin-option-mark", aria_hidden: true,
                                                        TickerCoinMark { coin: coin.as_str(), size: 22 }
                                                    }
                                                    span { class: "wallet-account-option-copy",
                                                        strong { "{coin.code()}" }
                                                        span { "{coin.name()}" }
                                                    }
                                                }
                                                span { class: "ticker-coin-option-balance",
                                                    strong { "{amt_str}" }
                                                    span { "{fiat_str}" }
                                                }
                                                if selected {
                                                    CheckIcon { size: 17, class: "wallet-account-option-check" }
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

/// 1:1 port of `src/components/AppToastHost.tsx`.
/// Intentionally empty: event toasts (payments, copy, errors) render in the
/// integrated BSV ticker slot (`bsv-toast-cover` in `ui/side.rs`).
#[component]
pub fn AppToastHost(toast: Signal<Option<ToastNotice>>) -> Element {
    let _ = toast;
    rsx! {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_highlighted_idx_does_not_highlight_cancel_when_primary_disabled() {
        let spec = DockSpec {
            aria_label: "Confirm password to wipe wallet",
            secondary: Some(DockActionSpec::new(
                "cancel",
                "Cancel",
                ActionTone::Secondary,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new(
                "verify",
                "Continue",
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .disabled(true),
        };
        let actions = spec.actions();
        assert_eq!(spec.default_highlighted_idx(&actions), None);
        assert_eq!(spec.default_cta_attr(), None);

        let enabled_spec = DockSpec {
            primary: spec.primary.clone().disabled(false),
            ..spec
        };
        let enabled_actions = enabled_spec.actions();
        assert_eq!(enabled_spec.default_highlighted_idx(&enabled_actions), Some(1));
        assert_eq!(enabled_spec.default_cta_attr(), Some("primary"));
    }
}
