// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Phase 3 BRC-100 app permission prompts & identity publish review.
//! 1:1 port of:
//! - `src/components/ConnectScopesList.tsx`
//! - `src/components/GrantDurationPicker.tsx`
//! - `src/components/WalletRequestTemplate.tsx`
//! - `src/components/PermissionItemPreview.tsx`
//! - `src/components/IdentityPublishReview.tsx`
//! - `src/components/AutoPayControls.tsx`
//! - `src/components/PermissionDetailsPanel.tsx`
//! - `src/components/PermissionRequestPanel.tsx`
//! - `src/components/ConnectPermissionDialog.tsx`
//! - `src/components/ActionPermissionDialog.tsx`

use crate::icons::{CheckIcon, CollectablesIcon};
use crate::ui::apps::{AppAvatar, ScopeIcon};
use crate::ui::chrome::{
    use_wallet_action_dock, ActionIcon, ActionTone, DockActionSpec, DockSpec,
    WalletActionBarFooter, WalletActionBarInline, WalletActionDock,
};
use crate::ui::primitives::{DeferredImage, ProfileIdenticon};
use aeon_dioxus::use_aeon_machine;
use aeon_ui::{button, dialog, prompt, segment_group};
use dioxus::prelude::*;
use handcash_machines::permission_decision::{
    PermissionDecisionEvent, PermissionDecisionMachine, PermissionDecisionState,
};

pub use crate::ui_helpers::{
    human_action_copy, is_auto_payable_action, PendingPromptView, PermissionScopeInfo,
    SpendingAuthorizationDeclaration, CONNECT_GRANTED_SCOPES, DEFAULT_AUTO_PAY_MAX_USD,
    DEFAULT_AUTO_PAY_WINDOW_HOURS, GRANT_DURATIONS,
};

pub fn get_permission_scope(scope_id: &str) -> Option<PermissionScopeInfo> {
    match scope_id {
        "identity" => Some(CONNECT_GRANTED_SCOPES[0].clone()),
        "receive" | "accept-incoming" => Some(CONNECT_GRANTED_SCOPES[1].clone()),
        "sign-data" => Some(CONNECT_GRANTED_SCOPES[2].clone()),
        "auto-pay" => Some(PermissionScopeInfo {
            id: "auto-pay",
            label: "Auto-pay",
            description: "Allows small outgoing coin payments within your configured limit without prompting.",
            allows: &[
                "Sign plain coin payments within the dollar and window limit",
            ],
        }),
        "items-view" => Some(PermissionScopeInfo {
            id: "items-view",
            label: "View Ordinals",
            description: "Lets this app list matching Ordinals held in your wallet.",
            allows: &["Read Ordinal titles, origins, and metadata"],
        }),
        "tokens-view" => Some(PermissionScopeInfo {
            id: "tokens-view",
            label: "View tokens",
            description: "Lets this app list fungible token balances held in your wallet.",
            allows: &["Read token symbols and balances"],
        }),
        "items-receive" => Some(PermissionScopeInfo {
            id: "items-receive",
            label: "Receive items & tokens",
            description: "Lets this app deliver collectables and tokens without a receive prompt.",
            allows: &["Internalize incoming collectables and tokens"],
        }),
        _ => None,
    }
}

/// 1:1 port of `src/components/ConnectScopesList.tsx`.
#[component]
pub fn ConnectScopesList() -> Element {
    rsx! {
        div { class: "scope-list scope-list-compact", aria_label: "Permissions requested",
            for scope in CONNECT_GRANTED_SCOPES.iter() {
                div { key: "{scope.id}", class: "scope-row scope-row-compact",
                    span { class: "scope-icon", aria_hidden: "true",
                        ScopeIcon { scope_id: scope.id.to_string(), size: 14 }
                    }
                    strong { "{scope.label}" }
                }
            }
        }
    }
}


/// 1:1 port of `src/components/GrantDurationPicker.tsx`.
#[component]
pub fn GrantDurationPicker(
    pending_id: u64,
    grant_duration: String,
    #[props(default)] on_change: Option<EventHandler<String>>,
) -> Element {
    let label_id = format!("grant-duration-{pending_id}");
    let durations: Vec<(&str, &str)> = GRANT_DURATIONS
        .iter()
        .map(|&(id, label)| (id, if id == "forever" { "Always" } else { label }))
        .collect();
    rsx! {
        div {
            class: "grant-duration",
            "data-aeon-scope": "grant-duration",
            "data-aeon-state": "{grant_duration}",
            span { class: "grant-duration-label", id: "{label_id}", "Connected for" }
            segment_group::Root {
                value: Some(grant_duration.clone()),
                on_value_change: on_change,
                for (id, label) in durations {
                    segment_group::Item { key: "{id}", value: id.to_string(), "{label}" }
                }
            }
        }
    }
}

/// Action configuration for `WalletRequestTemplate`.
#[derive(Clone, Debug, PartialEq)]
pub struct WalletRequestActions {
    pub aria_label: String,
    pub secondary_label: String,
    pub secondary_disabled: bool,
    pub primary_label: String,
    pub primary_disabled: bool,
}

/// 1:1 port of `src/components/WalletRequestTemplate.tsx`.
/// Docks into `WalletActionDock` when `placement == "nav"` and a dock context is present
/// (unless `use_dock` is false, e.g. compact permission requests using their own bottom-bar bridge),
/// and renders `WalletActionBarInline` when `placement == "inline"`.
#[component]
pub fn WalletRequestTemplate(
    scope: String,
    #[props(default)] state: Option<String>,
    actions: WalletRequestActions,
    #[props(default = "nav".to_string())] placement: String,
    #[props(default)] class: Option<String>,
    #[props(default)] dock_spec_override: Option<DockSpec>,
    #[props(default = true)] use_dock: bool,
    #[props(default)] on_tertiary: Option<EventHandler<()>>,
    #[props(default)] on_secondary: Option<EventHandler<()>>,
    #[props(default)] on_primary: Option<EventHandler<()>>,
    children: Element,
) -> Element {
    let spec = dock_spec_override.unwrap_or_else(|| DockSpec {
        aria_label: "Wallet decision",
        secondary: Some(
            DockActionSpec::new_owned(
                "secondary",
                actions.secondary_label.clone(),
                ActionTone::Danger,
                ActionIcon::Close,
            )
            .disabled(actions.secondary_disabled),
        ),
        primary: DockActionSpec::new_owned(
            "primary",
            actions.primary_label.clone(),
            ActionTone::Primary,
            ActionIcon::Check,
        )
        .disabled(actions.primary_disabled),
    });
    let dock = if placement == "nav" && use_dock {
        WalletActionDock::try_use()
    } else {
        None
    };
    let inline = placement == "inline" || (placement == "nav" && use_dock && dock.is_none());
    use_wallet_action_dock(
        dock,
        dock.is_some().then(|| spec.clone()),
        move |action_id| match action_id {
            "tertiary" => {
                if let Some(cb) = on_tertiary {
                    cb.call(());
                }
            }
            "secondary" => {
                if let Some(cb) = on_secondary {
                    cb.call(());
                }
            }
            "primary" => {
                if let Some(cb) = on_primary {
                    cb.call(());
                }
            }
            _ => {}
        },
    );
    let cls = format!(
        "permission-request-panel {} {}",
        if inline { "permission-request-panel--column" } else { "" },
        class.unwrap_or_default()
    );
    let st = state.unwrap_or_else(|| "pending".to_string());
    rsx! {
        div {
            class: "{cls.trim()}",
            "data-aeon-scope": "{scope}",
            "data-aeon-state": "{st}",
            if inline {
                div { class: "permission-request-scroll", {children} }
                WalletActionBarInline {
                    spec,
                    class: Some("connect-actions permission-request-actions".to_string()),
                    on_action: move |action_id| match action_id {
                        "tertiary" => {
                            if let Some(cb) = on_tertiary {
                                cb.call(());
                            }
                        }
                        "secondary" => {
                            if let Some(cb) = on_secondary {
                                cb.call(());
                            }
                        }
                        "primary" => {
                            if let Some(cb) = on_primary {
                                cb.call(());
                            }
                        }
                        _ => {}
                    },
                }
            } else {
                {children}
            }
        }
    }
}

/// 1:1 port of `src/components/PermissionItemPreview.tsx`.
#[component]
pub fn PermissionItemPreview(
    #[props(default)] outpoint: Option<String>,
    #[props(default)] token_id: Option<String>,
    #[props(default)] item_name: Option<String>,
    #[props(default)] item_image_url: Option<String>,
    #[props(default)] preview_kind: Option<String>,
    #[props(default)] proven: bool,
) -> Element {
    let Some(name) = item_name.filter(|s| !s.trim().is_empty()) else {
        return rsx! {};
    };
    let kind = preview_kind.unwrap_or_else(|| {
        if token_id.as_deref().is_some_and(|s| !s.is_empty()) {
            "token".to_string()
        } else {
            "collectable".to_string()
        }
    });
    let is_handle_card = kind == "handle-card-3d";
    let subtitle = if is_handle_card {
        "3D Handle IPT · embedded GLB on-chain".to_string()
    } else if kind == "token" {
        match token_id.as_deref().filter(|s| !s.is_empty()) {
            Some(id) => {
                let short = if id.len() > 14 {
                    format!("{}…{}", &id[..8], &id[id.len() - 6..])
                } else {
                    id.to_string()
                };
                format!("tokens · {short}")
            }
            None => "tokens".to_string(),
        }
    } else if proven && outpoint.is_some() {
        "Origin verified".to_string()
    } else {
        "Collectable".to_string()
    };
    if is_handle_card {
        return rsx! {
            div {
                class: "permission-item-preview handle-card-preview-3d handle-card-preview-3d-compact",
                "data-aeon-part": "handle-card-3d-preview",
                if let Some(ref src) = item_image_url {
                    img {
                        src: "{src}",
                        alt: "{name}",
                        width: "280",
                        height: "175",
                        style: "width:100%;max-width:280px;height:auto;border-radius:10px;display:block;margin:0 auto;",
                    }
                }
                div { class: "permission-item-preview-copy",
                    span { "{subtitle}" }
                    strong { title: "{name}", "{name}" }
                }
            }
        };
    }
    rsx! {
        div { class: "permission-item-preview", "data-aeon-part": "item-preview",
            DeferredImage {
                src: item_image_url,
                alt: name.clone(),
                width: Some(56),
                height: Some(56),
                fallback: Some(rsx! {
                    span { class: "permission-item-preview-fallback", aria_hidden: "true",
                        CollectablesIcon { size: 22 }
                    }
                }),
            }
            div { class: "permission-item-preview-copy",
                span { "{subtitle}" }
                strong { title: "{name}", "{name}" }
            }
        }
    }
}

/// 1:1 port of `AutoPayChoice` + `SpendingAuthorizationDeclaration` in `src/components/AutoPayControls.tsx`.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoPayChoice {
    pub enabled: bool,
    pub max_usd: f64,
    pub window_hours: u32,
}

pub fn connect_permission_note(
    spending_authorization: Option<&SpendingAuthorizationDeclaration>,
    auto_pay_enabled: bool,
) -> String {
    let receive = "Incoming plain BSV is accepted automatically. Disconnect anytime in Apps.";
    if let Some(auth) = spending_authorization {
        let pay = if auto_pay_enabled {
            "Matching outgoing payments stay silent within that monthly cap."
        } else {
            "Outgoing payments still need approval unless you enable Auto-pay."
        };
        return format!("{}. {pay} {receive}", auth.label);
    }
    if auto_pay_enabled {
        format!("Matching outgoing payments stay silent within your Auto-pay limits. Items still need separate approval. {receive}")
    } else {
        format!("Outgoing payments and items still need separate approval. {receive}")
    }
}


pub fn auto_pay_limits_invalid(enabled: bool, max_usd: &str, window_hours: &str) -> bool {
    if !enabled {
        return false;
    }
    let usd_ok = max_usd.trim().parse::<f64>().is_ok_and(|v| v.is_finite() && v > 0.0);
    let hrs_ok = window_hours.trim().parse::<f64>().is_ok_and(|v| v.is_finite() && v > 0.0);
    !usd_ok || !hrs_ok
}

/// 1:1 port of `src/components/AutoPayControls.tsx`.
#[component]
pub fn AutoPayControls(
    app_name: String,
    enabled: bool,
    max_usd: String,
    window_hours: String,
    #[props(default)] on_enabled_change: Option<EventHandler<bool>>,
    #[props(default)] on_max_usd_change: Option<EventHandler<String>>,
    #[props(default)] on_window_hours_change: Option<EventHandler<String>>,
    #[props(default)] monthly_cap: Option<SpendingAuthorizationDeclaration>,
) -> Element {
    let use_monthly_cap = monthly_cap.is_some();
    rsx! {
        div { class: "auto-pay", "data-aeon-part": "auto-pay",
            div {
                class: "auto-pay-toggle",
                role: "checkbox",
                tabindex: "0",
                aria_checked: if enabled { "true" } else { "false" },
                "data-state": if enabled { "checked" } else { "unchecked" },
                "data-checked": if enabled { Some("") } else { None },
                onclick: move |_| { crate::sound::click();
                    if let Some(cb) = on_enabled_change {
                        cb.call(!enabled);
                    }
                },
                onkeydown: move |e: KeyboardEvent| {
                    if matches!(e.key(), Key::Enter) || matches!(e.key(), Key::Character(ref s) if s == " ") {
                        e.prevent_default();
                        crate::sound::click();
                        if let Some(cb) = on_enabled_change {
                            cb.call(!enabled);
                        }
                    }
                },
                span { class: "auto-pay-check", aria_hidden: "true",
                    if enabled {
                        CheckIcon { size: 11 }
                    }
                }
                span { class: "auto-pay-label", "Auto-pay from {app_name}" }
            }
            if enabled && !use_monthly_cap {
                div { class: "auto-pay-params", role: "group", aria_label: "Auto-pay limits",
                    label { class: "auto-pay-field",
                        span { class: "auto-pay-prefix", "$" }
                        input {
                            r#type: "number",
                            min: "0.01",
                            step: "0.01",
                            value: "{max_usd}",
                            aria_label: "Maximum dollars",
                            oninput: move |e| {
                                if let Some(cb) = on_max_usd_change { cb.call(e.value()); }
                            },
                        }
                    }
                    span { class: "auto-pay-sep", "every" }
                    span { class: "auto-pay-unit",
                        label { class: "auto-pay-field auto-pay-field-hours",
                            input {
                                r#type: "number",
                                min: "1",
                                step: "1",
                                value: "{window_hours}",
                                aria_label: "Hours",
                                oninput: move |e| {
                                    if let Some(cb) = on_window_hours_change { cb.call(e.value()); }
                                },
                            }
                        }
                        span { class: "auto-pay-sep", "hours" }
                    }
                }
            }
            if enabled {
                if let Some(cap) = monthly_cap {
                    p { class: "permission-note auto-pay-cap-note", "Within {cap.label}." }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/IdentityPublishReview.tsx`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityPublishPlanView {
    pub kind: String,
    pub name: String,
    pub fee_sats: u64,
    pub max_fee_sats: u64,
    pub image_summary: String,
    pub signing_key_label: String,
    pub retired_key_label: Option<String>,
    pub tx_summaries: Vec<(String, String)>,
}

#[component]
pub fn IdentityPublishReview(
    #[props(default)] stage: Option<String>,
    #[props(default)] pending_kind: Option<String>,
    #[props(default)] plan: Option<IdentityPublishPlanView>,
    #[props(default)] error: Option<String>,
    #[props(default)] on_approve: Option<EventHandler<()>>,
    #[props(default)] on_cancel: Option<EventHandler<()>>,
    #[props(default)] on_dismiss: Option<EventHandler<()>>,
) -> Element {
    let Some(stage_str) = stage else {
        return rsx! {};
    };
    let kind = plan
        .as_ref()
        .map(|p| p.kind.as_str())
        .or(pending_kind.as_deref())
        .unwrap_or("publish");
    let (title, effect, approve_label) = match kind {
        "update" => (
            "Update BAP profile",
            "Replaces the BAP copy of your profile. The earlier one stays on-chain.",
            "Sign and update",
        ),
        "rotate" => (
            "Rotate BAP signing key",
            "Same BAP profile and ID. A new key signs its changes from now on.",
            "Sign rotation",
        ),
        "link" => (
            "Link BAP profile",
            "Your identity key and the BAP profile both sign that it names the assets you issue. Public and permanent on-chain.",
            "Sign and link",
        ),
        _ => (
            "Publish to BAP",
            "Copies your profile to a BAP identity for wallets that read BAP. Public and permanent on-chain.",
            "Sign and publish",
        ),
    };
    let status = if stage_str == "publishing" {
        prompt::PromptStatus::Confirming
    } else {
        prompt::PromptStatus::Pending
    };
    let effective_state = stage_str.as_str();
    let dismiss_allowed = stage_str != "publishing";
    let is_refused = stage_str == "refused";
    let on_backdrop_dismiss = if is_refused { on_dismiss } else { on_cancel };
    let on_escape_dismiss = on_backdrop_dismiss;
    rsx! {
        div {
            class: "permission-backdrop",
            "data-hc-dismiss": if dismiss_allowed { Some("true") } else { None },
            onclick: move |_| { crate::sound::click();
                if dismiss_allowed {
                    if let Some(cb) = on_backdrop_dismiss { cb.call(()); }
                }
            },
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape && dismiss_allowed {
                    e.stop_propagation();
                    if let Some(cb) = on_escape_dismiss { cb.call(()); }
                }
            },
            div {
                style: "display: flex; max-width: 100%; max-height: 100%;",
                onclick: move |e| e.stop_propagation(),
                prompt::Root {
                    status,
                    class: "panel modal permission-modal action-permission-modal",
                    role: "dialog",
                    aria_modal: "true",
                    tabindex: "-1",
                    "data-aeon-part": "identity-publish-review",
                    "data-aeon-state": "{effective_state}",
                h2 { class: "permission-request-title", "{title}" }
                if stage_str == "refused" {
                    prompt::Effect { role: "alert", "{error.clone().unwrap_or_default()}" }
                } else {
                    prompt::Effect { "{effect}" }
                }
                if let Some(p) = plan.as_ref().filter(|_| stage_str != "refused") {
                    prompt::Amount { class: "action-amount",
                        span { "Network fee" }
                        strong { "about {p.fee_sats} sats" }
                        em { class: "action-amount-bsv", "at most {p.max_fee_sats} sats" }
                    }
                    prompt::Meta { class: "permission-meta",
                        div { dt { "Name" } dd { "{p.name}" } }
                        div { dt { "Image" } dd { "{p.image_summary}" } }
                        div {
                            dt { if p.retired_key_label.is_some() { "New signing key" } else { "Signing key" } }
                            dd { class: "mono", "{p.signing_key_label}" }
                        }
                        if let Some(ret) = p.retired_key_label.as_ref() {
                            div { dt { "Retires" } dd { class: "mono", "{ret}" } }
                        }
                        for (desc, detail) in p.tx_summaries.iter() {
                            div { key: "{desc}", "data-aeon-part": "identity-record-tx",
                                dt { "{desc}" }
                                dd { "{detail}" }
                            }
                        }
                    }
                } else if stage_str == "quoting" {
                    p { class: "lede", "Preparing…" }
                }
                prompt::Actions { class: "actions",
                    if stage_str == "refused" {
                        prompt::Primary {
                            class: "btn btn-primary",
                            onclick: move |_| { crate::sound::click();
                                if let Some(cb) = on_dismiss { cb.call(()); }
                            },
                            "Back"
                        }
                    } else {
                        prompt::Secondary {
                            class: "btn btn-ghost",
                            disabled: stage_str == "publishing",
                            onclick: move |_| { crate::sound::click();
                                if let Some(cb) = on_cancel { cb.call(()); }
                            },
                            "Cancel"
                        }
                        prompt::Primary {
                            class: "btn btn-primary",
                            disabled: stage_str != "reviewing",
                            onclick: move |_| { crate::sound::click();
                                if let Some(cb) = on_approve { cb.call(()); }
                            },
                            if stage_str == "publishing" { "Signing…" } else { "{approve_label}" }
                        }
                    }
                }
            }
            }
        }
    }
}

/// 1:1 port of `src/components/PermissionDetailsPanel.tsx`.
#[component]
pub fn PermissionDetailsPanel(
    origin: String,
    scope_id: String,
    #[props(default)] auto_pay: Option<AutoPayChoice>,
    #[props(default)] accepts_incoming: bool,
    #[props(default)] item_grant_copy: Option<String>,
    #[props(default)] on_clear_auto_pay: Option<EventHandler<()>>,
    #[props(default)] on_require_receive_approval: Option<EventHandler<()>>,
) -> Element {
    let Some(scope) = get_permission_scope(&scope_id) else {
        return rsx! { p { class: "connected-empty-line", "Permission not found" } };
    };
    let app_name = origin
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string();
    let show_receive_toggle =
        (scope_id == "receive" || scope_id == "accept-incoming") && accepts_incoming;
    rsx! {
        div {
            class: "nav-child-panel permission-details",
            "data-aeon-scope": "permission-details",
            "data-aeon-state": "{scope.id}",
            div { class: "permission-details-hero",
                span { class: "scope-icon", aria_hidden: "true",
                    ScopeIcon { scope_id: scope.id.to_string(), size: 18 }
                }
                div { class: "permission-details-head",
                    strong { class: "permission-details-title", "{scope.label}" }
                    span { class: "permission-details-sub", "{app_name}" }
                }
            }
            p { class: "permission-details-lede", "{scope.description}" }
            if let Some(copy) = item_grant_copy {
                p { class: "permission-details-lede", "{copy}" }
            }
            ul { class: "permission-details-allows",
                for item in scope.allows.iter() {
                    li { key: "{item}", "{item}" }
                }
            }
            if let Some(ap) = auto_pay.filter(|a| a.enabled) {
                div { class: "permission-details-limits",
                    span {
                        "Limit "
                        strong { "${ap.max_usd}" }
                        " / {ap.window_hours}h"
                    }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost btn-compact",
                        onclick: move |_| { crate::sound::click();
                            if let Some(cb) = on_clear_auto_pay { cb.call(()); }
                        },
                        button::Label { "Turn off" }
                    }
                }
            }
            if show_receive_toggle {
                div { class: "permission-details-limits",
                    span { "Auto-accepting plain BSV receives" }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost btn-compact",
                        onclick: move |_| { crate::sound::click();
                            if let Some(cb) = on_require_receive_approval { cb.call(()); }
                        },
                        button::Label { "Require approval" }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `humanActionCopy` in `src/wallet/appIdentity.ts`.
pub fn app_homepage(origin: &str) -> Option<String> {
    let trimmed = origin.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Shared reactive subscription to BRC-100 pending permission prompts.
/// Used by `PermissionModalHost` (locked), `DashboardSideColumn` (desktop unlocked),
/// and `Dashboard` (compact/mobile unlocked).
pub fn use_pending_permission() -> Option<crate::brc100_native::PendingPermissionModal> {
    let mut perm_rev = use_signal(|| 0u64);
    use_future(move || async move {
        let mut updates = crate::brc100_native::subscribe_permissions();
        while updates.changed().await.is_ok() {
            let next = perm_rev.peek().wrapping_add(1);
            perm_rev.set(next);
        }
    });
    let _ = perm_rev.read();
    crate::brc100_native::current_pending_permission()
}

/// Resolve a pending permission prompt, persist optional Auto-pay choice, and emit the matching TS toast notification.
pub fn resolve_permission_allow(
    id: u64,
    is_connect: bool,
    origin: &str,
    app_name: &str,
    title: &str,
    auto_pay: Option<AutoPayChoice>,
    mut toast: Option<Signal<Option<crate::machines::ToastNotice>>>,
) -> bool {
    if !crate::brc100_native::resolve_pending_permission(id, true) {
        return false;
    }
    crate::sound::play(if is_connect {
        crate::sound::WalletSound::Connect
    } else {
        crate::sound::WalletSound::Approve
    });
    if let Some(ap) = auto_pay {
        if let Some(svc) = try_use_context::<std::sync::Arc<crate::state::AppServices>>() {
            let _ = svc.set_auto_pay_settings(origin, ap.enabled, ap.max_usd, ap.window_hours);
        }
    }
    if let Some(ref mut t) = toast {
        if is_connect {
            t.set(Some(crate::machines::ToastNotice {
                title: "Connected".into(),
                body: Some(format!("{app_name} can use your wallet")),
                tone: "success",
            }));
        } else {
            t.set(Some(crate::machines::ToastNotice {
                title: "Approved".into(),
                body: Some(if title.is_empty() { app_name.to_string() } else { title.to_string() }),
                tone: "success",
            }));
        }
    }
    true
}


/// Draft form state for one prompt; reset together when the prompt changes.
#[derive(Clone, Debug, PartialEq)]
struct PromptDraft {
    enabled: bool,
    max_usd: String,
    window_hours: String,
    grant_duration: String,
    accept_incoming: bool,
}

impl PromptDraft {
    fn for_prompt(
        services: Option<&crate::state::AppServices>,
        origin: &str,
        grant_duration: String,
        accept_incoming: bool,
    ) -> Self {
        let existing = services.and_then(|svc| svc.get_auto_pay_settings(origin));
        if let Some(ap) = existing.filter(|a| a.enabled) {
            return Self {
                enabled: true,
                max_usd: ap.max_usd.to_string(),
                window_hours: ap.window_hours.to_string(),
                grant_duration,
                accept_incoming,
            };
        }
        Self {
            enabled: false,
            max_usd: DEFAULT_AUTO_PAY_MAX_USD.to_string(),
            window_hours: DEFAULT_AUTO_PAY_WINDOW_HOURS.to_string(),
            grant_duration,
            accept_incoming,
        }
    }

    fn auto_pay_choice(&self) -> AutoPayChoice {
        AutoPayChoice {
            enabled: self.enabled,
            max_usd: self.max_usd.parse().unwrap_or(DEFAULT_AUTO_PAY_MAX_USD),
            window_hours: self.window_hours.parse().unwrap_or(DEFAULT_AUTO_PAY_WINDOW_HOURS),
        }
    }
}

/// Shared compact/mobile permission dock state synced between `PermissionRequestPanel` and `CompactPermissionNavFooter`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionNavDockState {
    pub request_id: u64,
    pub primary_label: String,
    pub primary_disabled: bool,
    pub secondary_label: String,
    pub secondary_disabled: bool,
    pub cta: Option<&'static str>,
}

/// Local wallet confirmation routed into the same approval area as BRC-100 prompts
/// (`DashboardSideColumn` on desktop, `.compact-only-permission` on compact widths).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalApprovalRequest {
    pub id: u64,
    pub eyebrow: String,
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub cancel_label: String,
    pub danger: bool,
    pub state_attr: &'static str,
}

/// Context slot connecting local panels (e.g. Developer keys) to the shared approval area.
#[derive(Clone, Copy)]
pub struct LocalApprovalSlot {
    pub request: Signal<Option<LocalApprovalRequest>>,
    /// `(request_id, approved)` set by the approval UI when the user clicks confirm or cancel.
    pub decision: Signal<Option<(u64, bool)>>,
}

pub fn next_local_approval_id() -> u64 {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub fn use_local_approval_slot() -> LocalApprovalSlot {
    LocalApprovalSlot {
        request: use_signal(|| Option::<LocalApprovalRequest>::None),
        decision: use_signal(|| Option::<(u64, bool)>::None),
    }
}

/// Combined compact/mobile permission dock state and footer click trigger.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionNavBridgeState {
    pub dock: Option<PermissionNavDockState>,
    pub trigger: Option<(u64, bool)>,
}

/// Hook creating the shared state signal for compact permission nav dock and footer clicks.
pub fn use_permission_nav_bridge() -> Signal<PermissionNavBridgeState> {
    use_signal(PermissionNavBridgeState::default)
}

/// 1:1 port of `src/components/PermissionRequestPanel.tsx`.
#[component]
pub fn PermissionRequestPanel(
    pending: PendingPromptView,
    #[props(default = "nav".to_string())] placement: String,
    #[props(default)] secondary_label: Option<String>,
    #[props(default)] on_duration_change: Option<EventHandler<String>>,
    #[props(default)] on_allow: Option<Callback<Option<AutoPayChoice>, bool>>,
    #[props(default)] on_deny: Option<Callback<(), bool>>,
    #[props(default)] nav_bridge: Option<Signal<PermissionNavBridgeState>>,
) -> Element {
    let decision = use_aeon_machine::<PermissionDecisionMachine>();
    let services_opt = try_use_context::<std::sync::Arc<crate::state::AppServices>>();
    let build_draft = |origin: &str, grant_duration: String| {
        let accept_incoming = services_opt
            .as_ref()
            .and_then(|svc| {
                svc.find_connected_app_by_host(origin)
                    .and_then(|a| a.accept_incoming_funds)
            })
            .unwrap_or(false);
        PromptDraft::for_prompt(services_opt.as_deref(), origin, grant_duration, accept_incoming)
    };
    let owner = (pending.id, pending.origin.clone());
    let mut prompt_state = use_signal(|| {
        (
            (pending.id, pending.origin.clone()),
            build_draft(&pending.origin, pending.grant_duration.clone()),
        )
    });
    if prompt_state.peek().0 != owner {
        let next_draft = build_draft(&pending.origin, pending.grant_duration.clone());
        prompt_state.set((owner.clone(), next_draft));
        decision.send(PermissionDecisionEvent::Reset);
    }
    let allow_owner = owner.clone();
    let deny_owner = owner;

    let committing = decision.state() == PermissionDecisionState::Committing;
    let is_connect = pending.kind == "connect";
    let connect_identity = if is_connect {
        services_opt
            .as_deref()
            .and_then(crate::ui_helpers::resolve_connect_identity)
    } else {
        None
    };
    let show_auto_pay =
        is_connect || is_auto_payable_action(Some(&pending.kind), &pending.method, Some(&pending.title));
    let show_accept_incoming = !is_connect && pending.title == "Accept incoming funds";
    let draft = prompt_state.read().1.clone();
    let limits_bad = auto_pay_limits_invalid(draft.enabled, &draft.max_usd, &draft.window_hours);
    let allow_disabled =
        committing || (show_auto_pay && pending.monthly_cap.is_none() && limits_bad);

    let actions = WalletRequestActions {
        aria_label: "Permission decision".to_string(),
        secondary_label: secondary_label.unwrap_or_else(|| "Deny".to_string()),
        secondary_disabled: committing,
        primary_label: if committing {
            "Approving…".to_string()
        } else {
            "Approve".to_string()
        },
        primary_disabled: allow_disabled,
    };
    let scope = if is_connect {
        "connect-permission-inline"
    } else {
        "action-permission-inline"
    };
    let state = decision.state_attr();
    let origin_for_allow = pending.origin.clone();

    let on_primary = EventHandler::new(move |_| {
        // Re-read the chart synchronously: a rendered boolean is stale for a
        // second tap in the same frame. Claim the edge before calling out.
        if allow_disabled || prompt_state.peek().0 != allow_owner
            || decision.state() != PermissionDecisionState::Pending { return; }
        decision.send(PermissionDecisionEvent::Approve);
        let cur_draft = prompt_state.peek().1.clone();
        let choice = if show_auto_pay {
            Some(cur_draft.auto_pay_choice())
        } else {
            None
        };
        let prev_accept_incoming = if show_accept_incoming {
            services_opt.as_ref().and_then(|svc| {
                svc.find_connected_app_by_host(&origin_for_allow)
                    .map(|a| a.accept_incoming_funds)
            })
        } else {
            None
        };
        // Persist before unblocking the BRC-100 HTTP handler so an immediate follow-up
        // internalizeAction sees the updated setting instead of racing it.
        if let (Some(prev), Some(ref svc)) = (prev_accept_incoming, &services_opt) {
            if prev != Some(cur_draft.accept_incoming) {
                let _ = svc.set_connected_app_accept_incoming(&origin_for_allow, cur_draft.accept_incoming);
            }
        }
        let accepted = on_allow.is_some_and(|cb| cb.call(choice));
        if accepted {
            return;
        }
        if let (Some(prev), Some(ref svc)) = (prev_accept_incoming, &services_opt) {
            if prev != Some(cur_draft.accept_incoming) {
                let _ = svc.set_connected_app_accept_incoming(&origin_for_allow, prev.unwrap_or(false));
            }
        }
        if prompt_state.peek().0 == allow_owner {
            decision.send(PermissionDecisionEvent::Reset);
        }
    });
    let on_secondary = EventHandler::new(move |_| {
        if prompt_state.peek().0 != deny_owner
            || decision.state() != PermissionDecisionState::Pending { return; }
        decision.send(PermissionDecisionEvent::Cancel);
        let accepted = on_deny.is_some_and(|cb| cb.call(()));
        if !accepted && prompt_state.peek().0 == deny_owner {
            decision.send(PermissionDecisionEvent::Reset);
        }
    });

    // Sync compact nav dock state and consume footer Approve/Deny triggers so compact nav footer
    // drives the exact same PermissionDecisionMachine, validation, and auto-pay persistence.
    if placement == "nav" {
        if let Some(mut bridge_sig) = nav_bridge {
            let next_dock = PermissionNavDockState {
                request_id: pending.id,
                primary_label: actions.primary_label.clone(),
                primary_disabled: actions.primary_disabled,
                secondary_label: actions.secondary_label.clone(),
                secondary_disabled: actions.secondary_disabled,
                cta: if actions.primary_disabled { None } else { Some("primary") },
            };
            if bridge_sig.peek().dock.as_ref() != Some(&next_dock) {
                bridge_sig.write().dock = Some(next_dock);
            }
            let trig_val = bridge_sig.read().trigger;
            if let Some((req_id, is_allow)) = trig_val {
                if req_id == pending.id {
                    bridge_sig.write().trigger = None;
                    if is_allow {
                        on_primary.call(());
                    } else {
                        on_secondary.call(());
                    }
                }
            }
        }
    }

    let (action_eyebrow, action_verb) = human_action_copy(&pending.method, Some(&pending.title));
    let home = if is_connect { app_homepage(&pending.origin) } else { None };
    let primary_amt = pending
        .amount_primary
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "—")
        .or(pending.amount_label.as_deref().filter(|s| !s.is_empty()));
    let detail_limit = if pending.title == "Mint token" { 4 } else { 2 };

    rsx! {
        WalletRequestTemplate {
            scope: scope.to_string(),
            state: Some(state),
            actions,
            placement,
            use_dock: nav_bridge.is_none(),
            on_secondary: Some(on_secondary),
            on_primary: Some(on_primary),
            div { class: "connect-app-hero",
                AppAvatar { origin: pending.origin.clone(), name: pending.app_name.clone(), size: "md" }
                div { class: "connect-app-hero-copy",
                    if is_connect {
                        p { class: "permission-eyebrow", "Connect" }
                        h2 { class: "permission-request-title", "{pending.app_name}" }
                        p { class: "connect-app-host mono", "{pending.origin}" }
                    } else {
                        p { class: "permission-eyebrow", "{action_eyebrow}" }
                        h2 { class: "permission-request-title", "{pending.title}" }
                        p { class: "permission-origin", "{pending.app_name}" }
                        p { class: "lede permission-lede-compact", style: "margin-bottom: 0;", "{action_verb}." }
                    }
                }
            }
            if is_connect {
                div { class: "permission-connect-lede",
                    span { class: "lede permission-lede-compact", "Wants to connect to your wallet" }
                    if let Some(ref url) = home {
                        button {
                            r#type: "button",
                            class: "link-btn permission-visit-link",
                            onclick: {
                                let target = url.clone();
                                let app_title = pending.app_name.clone();
                                let svc_visit = try_use_context::<std::sync::Arc<crate::state::AppServices>>();
                                move |_| {
                                    if let Some(ref svc) = svc_visit {
                                        let _ = crate::ui::app_browser::open_url_with_preference(
                                            svc,
                                            &target,
                                            Some(&app_title),
                                            None,
                                        );
                                    } else {
                                        let _ = crate::state::open_external_url(&target);
                                    }
                                }
                            },
                            "Visit site"
                        }
                    }
                }
                if let Some(ref id_info) = connect_identity {
                    div {
                        class: "connect-identity-card",
                        "data-aeon-part": "connect-identity",
                        span { class: "connect-identity-avatar", "aria-hidden": "true",
                            if let Some(ref src) = id_info.shared_avatar {
                                crate::ui::artwork::ArtworkImage {
                                    src: src.clone(),
                                    width: 28,
                                    height: 28,
                                }
                            } else {
                                ProfileIdenticon { id: id_info.shared_key.clone(), size: 28 }
                            }
                        }
                        div { class: "connect-identity-copy",
                            span { class: "connect-identity-label", "{id_info.heading_label()}" }
                            div { class: "connect-identity-primary",
                                span { class: "connect-identity-name", "{id_info.shared_name}" }
                                if let Some(ref h) = id_info.shared_handle {
                                    span { class: "connect-identity-key", "{h}" }
                                }
                                span {
                                    class: "connect-identity-key mono",
                                    title: "{id_info.shared_key}",
                                    "{crate::state::truncate_mid(&id_info.shared_key, 10)}"
                                }
                            }
                            if !id_info.issuer_is_shared() {
                                span {
                                    class: "connect-identity-issuer",
                                    title: "{id_info.issuer_key}",
                                    if id_info.signs_issuance {
                                        "Issuing as: {id_info.issuer_name} · {crate::state::truncate_mid(&id_info.issuer_key, 8)}"
                                    } else {
                                        "Issuing as: {id_info.issuer_name} (unsigned)"
                                    }
                                }
                            }
                        }
                    }
                }
                ConnectScopesList {}
                GrantDurationPicker {
                    pending_id: pending.id,
                    grant_duration: draft.grant_duration.clone(),
                    on_change: move |next: String| {
                        prompt_state.write().1.grant_duration = next.clone();
                        if let Some(cb) = on_duration_change {
                            cb.call(next);
                        }
                    },
                }
                AutoPayControls {
                    app_name: pending.app_name.clone(),
                    enabled: draft.enabled,
                    max_usd: draft.max_usd.clone(),
                    window_hours: draft.window_hours.clone(),
                    monthly_cap: pending.monthly_cap.clone(),
                    on_enabled_change: move |v| prompt_state.write().1.enabled = v,
                    on_max_usd_change: move |v| prompt_state.write().1.max_usd = v,
                    on_window_hours_change: move |v| prompt_state.write().1.window_hours = v,
                }
                p { class: "permission-note",
                    "{connect_permission_note(pending.monthly_cap.as_ref(), draft.enabled)}"
                }
            } else {
                if pending.item_outpoint.is_some() || pending.token_id.is_some() || pending.item_name.is_some() {
                    PermissionItemPreview {
                        outpoint: pending.item_outpoint.clone(),
                        token_id: pending.token_id.clone(),
                        item_name: pending.item_name.clone(),
                        item_image_url: pending.item_image_url.clone(),
                        preview_kind: pending.preview_kind.clone(),
                    }
                }
                if let Some(amt) = primary_amt {
                    div { class: "action-amount",
                        span { "Amount" }
                        strong { "{amt}" }
                        if let Some(sec) = pending.amount_secondary.as_ref().filter(|_| pending.amount_primary.as_deref().is_some_and(|p| !p.is_empty() && p != "—")) {
                            em { class: "action-amount-bsv", "{sec}" }
                        } else if pending.amount_primary.is_none() {
                            if let Some(note) = pending.amount_note.as_ref() {
                                em { class: "action-amount-bsv", "{note}" }
                            }
                        }
                    }
                }
                if show_accept_incoming {
                    div { class: "auto-pay", "data-aeon-part": "accept-incoming",
                        div {
                            class: "auto-pay-toggle",
                            role: "checkbox",
                            tabindex: "0",
                            aria_checked: if draft.accept_incoming { "true" } else { "false" },
                            "data-state": if draft.accept_incoming { "checked" } else { "unchecked" },
                            "data-checked": if draft.accept_incoming { Some("") } else { None },
                            onclick: move |_| { crate::sound::click();
                                let cur = prompt_state.peek().1.accept_incoming;
                                prompt_state.write().1.accept_incoming = !cur;
                            },
                            onkeydown: move |e: KeyboardEvent| {
                                if matches!(e.key(), Key::Enter) || matches!(e.key(), Key::Character(ref s) if s == " ") {
                                    e.prevent_default();
                                    crate::sound::click();
                                    let cur = prompt_state.peek().1.accept_incoming;
                                    prompt_state.write().1.accept_incoming = !cur;
                                }
                            },
                            span { class: "auto-pay-check", aria_hidden: "true",
                                if draft.accept_incoming {
                                    CheckIcon { size: 11 }
                                }
                            }
                            span { class: "auto-pay-label", "Accept funds automatically from {pending.app_name}" }
                        }
                    }
                }
                dl { class: "permission-meta",
                    div { dt { "What for" } dd { "{pending.summary}" } }
                    if pending.title == "Mint token" {
                        div {
                            dt { "Extra transaction" }
                            dd { "A 2-sat Sigma signing anchor, sent with the mint, and its network fee" }
                        }
                    }
                    for line in pending.details.iter().take(detail_limit) {
                        div { key: "{line}", dt { "Detail" } dd { "{line}" } }
                    }
                }
                if show_auto_pay {
                    AutoPayControls {
                        app_name: pending.app_name.clone(),
                        enabled: draft.enabled,
                        max_usd: draft.max_usd.clone(),
                        window_hours: draft.window_hours.clone(),
                        on_enabled_change: move |v| prompt_state.write().1.enabled = v,
                        on_max_usd_change: move |v| prompt_state.write().1.max_usd = v,
                        on_window_hours_change: move |v| prompt_state.write().1.window_hours = v,
                    }
                }
            }
        }
    }
}

/// Shared approval panel for local wallet confirmations (e.g. Developer keys actions)
/// reusing `WalletRequestTemplate` and `.permission-side-panel` chrome without fake external-app copy.
#[component]
pub fn LocalApprovalPanel(
    request: LocalApprovalRequest,
    #[props(default = "inline".to_string())] placement: String,
    on_confirm: EventHandler<()>,
    on_cancel: EventHandler<()>,
) -> Element {
    let primary_tone = if request.danger {
        ActionTone::Danger
    } else {
        ActionTone::Primary
    };
    let primary_icon = if request.danger {
        ActionIcon::Close
    } else {
        ActionIcon::Check
    };
    let spec = DockSpec {
        aria_label: "Wallet confirmation",
        secondary: Some(DockActionSpec::new_owned(
            "secondary",
            request.cancel_label.clone(),
            ActionTone::Secondary,
            ActionIcon::Close,
        )),
        primary: DockActionSpec::new_owned(
            "primary",
            request.confirm_label.clone(),
            primary_tone,
            primary_icon,
        ),
    };
    let actions = WalletRequestActions {
        aria_label: "Wallet confirmation".to_string(),
        secondary_label: request.cancel_label.clone(),
        secondary_disabled: false,
        primary_label: request.confirm_label.clone(),
        primary_disabled: false,
    };
    rsx! {
        WalletRequestTemplate {
            scope: "local-approval".to_string(),
            state: Some(request.state_attr.to_string()),
            actions,
            placement,
            dock_spec_override: Some(spec),
            use_dock: false,
            on_secondary: Some(EventHandler::new(move |_| on_cancel.call(()))),
            on_primary: Some(EventHandler::new(move |_| on_confirm.call(()))),
            div { class: "connect-app-hero",
                div { class: "connect-app-hero-copy",
                    p { class: "permission-eyebrow", "{request.eyebrow}" }
                    h2 { class: "permission-request-title", "{request.title}" }
                }
            }
            dl { class: "permission-meta",
                div { dt { "What for" } dd { "{request.body}" } }
            }
        }
    }
}

/// Compact/mobile bottom nav Deny / Approve footer (1:1 with `WalletNav.tsx` `mobileInlinePermission` + `WalletActionBar.tsx`).
#[component]
pub fn CompactPermissionNavFooter(
    modal: crate::brc100_native::PendingPermissionModal,
    #[props(default)] toast: Option<Signal<Option<crate::machines::ToastNotice>>>,
    #[props(default)] nav_bridge: Option<Signal<PermissionNavBridgeState>>,
) -> Element {
    let (is_connect, view) = match modal {
        crate::brc100_native::PendingPermissionModal::Connect(v) => (true, v),
        crate::brc100_native::PendingPermissionModal::Action(v) => (false, v),
    };
    let request_id = view.id;
    let origin = view.origin.clone();
    let app_name = view.app_name.clone();
    let title = view.title.clone();
    let dock = nav_bridge
        .and_then(|s| s.read().dock.clone())
        .filter(|d| d.request_id == request_id);
    let primary_disabled = dock.as_ref().map(|d| d.primary_disabled).unwrap_or(false);
    let secondary_disabled = dock.as_ref().map(|d| d.secondary_disabled).unwrap_or(false);
    let primary_label = dock
        .as_ref()
        .map(|d| d.primary_label.clone())
        .unwrap_or_else(|| "Approve".into());
    let secondary_label = dock
        .as_ref()
        .map(|d| d.secondary_label.clone())
        .unwrap_or_else(|| "Deny".into());
    let spec = DockSpec {
        aria_label: "Permission decision",
        secondary: Some(
            DockActionSpec::new_owned(
                "deny",
                secondary_label,
                ActionTone::Danger,
                ActionIcon::Close,
            )
            .disabled(secondary_disabled),
        ),
        primary: DockActionSpec::new_owned(
            "approve",
            primary_label,
            ActionTone::Primary,
            ActionIcon::Check,
        )
        .disabled(primary_disabled),
    };
    rsx! {
        WalletActionBarFooter {
            spec,
            on_action: move |action_id| match action_id {
                "deny" => {
                    if secondary_disabled {
                        return;
                    }
                    if let Some(mut bridge) = nav_bridge {
                        bridge.write().trigger = Some((request_id, false));
                    } else {
                        let _ = crate::brc100_native::resolve_pending_permission(request_id, false);
                    }
                }
                "approve" => {
                    if primary_disabled {
                        return;
                    }
                    if let Some(mut bridge) = nav_bridge {
                        bridge.write().trigger = Some((request_id, true));
                    } else {
                        let _ = resolve_permission_allow(
                            request_id,
                            is_connect,
                            &origin,
                            &app_name,
                            &title,
                            None,
                            toast,
                        );
                    }
                }
                _ => {}
            },
        }
    }
}

/// 1:1 port of `src/components/ConnectPermissionDialog.tsx`.
#[component]
pub fn ConnectPermissionDialog(
    #[props(default)] pending: Option<PendingPromptView>,
    #[props(default)] on_duration_change: Option<EventHandler<String>>,
    #[props(default)] on_allow: Option<Callback<Option<AutoPayChoice>, bool>>,
    #[props(default)] on_deny: Option<Callback<(), bool>>,
) -> Element {
    let open = pending.is_some();
    rsx! {
        div {
            "data-aeon-scope": "connect-permission",
            "data-aeon-state": if open { "pending" } else { "idle" },
            if let Some(p) = pending {
                dialog::Root {
                    open: Some(true),
                    on_open_change: move |next_open: bool| {
                        if !next_open {
                            if let Some(cb) = on_deny {
                                cb.call(());
                            }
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
                                        if let Some(cb) = on_deny {
                                            cb.call(());
                                        }
                                    }
                                },
                                prompt::Root {
                                    status: prompt::PromptStatus::Pending,
                                    class: "panel modal permission-modal connect-permission-modal",
                                    role: "dialog",
                                    aria_modal: "true",
                                    tabindex: "-1",
                                    PermissionRequestPanel {
                                        pending: p,
                                        placement: "inline".to_string(),
                                        on_duration_change,
                                        on_allow,
                                        on_deny,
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

/// 1:1 port of `src/components/ActionPermissionDialog.tsx`.
#[component]
pub fn ActionPermissionDialog(
    #[props(default)] pending: Option<PendingPromptView>,
    #[props(default)] on_allow: Option<Callback<Option<AutoPayChoice>, bool>>,
    #[props(default)] on_deny: Option<Callback<(), bool>>,
) -> Element {
    let state = if pending.is_some() { "pending" } else { "idle" };
    rsx! {
        div {
            "data-aeon-scope": "action-permission",
            "data-aeon-state": "{state}",
            if let Some(p) = pending {
                dialog::Root {
                    open: Some(true),
                    on_open_change: move |next_open: bool| {
                        if !next_open {
                            if let Some(cb) = on_deny {
                                cb.call(());
                            }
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
                                        if let Some(cb) = on_deny {
                                            cb.call(());
                                        }
                                    }
                                },
                                prompt::Root {
                                    status: prompt::PromptStatus::Pending,
                                    class: "panel modal permission-modal action-permission-modal",
                                    role: "dialog",
                                    aria_modal: "true",
                                    tabindex: "-1",
                                    PermissionRequestPanel {
                                        pending: p,
                                        placement: "inline".to_string(),
                                        secondary_label: Some("Cancel".to_string()),
                                        on_allow,
                                        on_deny,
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

/// Isolated permission modal host so BRC-100 approval prompts never re-render `HandCashApp` root.
/// Mirrors `src/App.tsx`: modal dialogs are only shown when the wallet is locked;
/// when unlocked, desktop renders inline in `DashboardSideColumn` and compact/mobile renders inline in `Dashboard`.
#[component]
pub fn PermissionModalHost(
    #[props(default = false)] wallet_unlocked: bool,
    #[props(default)] toast: Option<Signal<Option<crate::machines::ToastNotice>>>,
) -> Element {
    let pending_perm = use_pending_permission();
    if wallet_unlocked {
        return rsx! {};
    }
    rsx! {
        if let Some(modal) = pending_perm {
            match modal {
                crate::brc100_native::PendingPermissionModal::Connect(view) => {
                    let request_id = view.id;
                    let origin = view.origin.clone();
                    let app_name = view.app_name.clone();
                    let title = view.title.clone();
                    rsx! {
                        ConnectPermissionDialog {
                            pending: Some(view),
                            on_duration_change: Some(EventHandler::new(move |dur| {
                                crate::brc100_native::set_pending_grant_duration(request_id, dur);
                            })),
                            on_allow: Some(Callback::new(move |choice| {
                                resolve_permission_allow(request_id, true, &origin, &app_name, &title, choice, toast)
                            })),
                            on_deny: Some(Callback::new(move |_| {
                                let ok = crate::brc100_native::resolve_pending_permission(request_id, false);
                                if ok {
                                    crate::sound::play(crate::sound::WalletSound::Deny);
                                }
                                ok
                            })),
                        }
                    }
                }
                crate::brc100_native::PendingPermissionModal::Action(view) => {
                    let request_id = view.id;
                    let origin = view.origin.clone();
                    let app_name = view.app_name.clone();
                    let title = view.title.clone();
                    rsx! {
                        ActionPermissionDialog {
                            pending: Some(view),
                            on_allow: Some(Callback::new(move |choice| {
                                resolve_permission_allow(request_id, false, &origin, &app_name, &title, choice, toast)
                            })),
                            on_deny: Some(Callback::new(move |_| {
                                let ok = crate::brc100_native::resolve_pending_permission(request_id, false);
                                if ok {
                                    crate::sound::play(crate::sound::WalletSound::Deny);
                                }
                                ok
                            })),
                        }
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
    fn auto_pay_classification_and_validation_match_ts() {
        assert!(!is_auto_payable_action(Some("connect"), "createAction", None));
        assert!(is_auto_payable_action(Some("action"), "sendCoins", Some("Pay")));
        assert!(is_auto_payable_action(Some("action"), "createAction", Some("Pay app")));
        assert!(!is_auto_payable_action(Some("action"), "createAction", Some("Send item")));
        assert!(!is_auto_payable_action(Some("action"), "signAction", Some("Mint token")));
        assert!(!auto_pay_limits_invalid(false, "", ""));
        assert!(auto_pay_limits_invalid(true, "0", "24"));
        assert!(!auto_pay_limits_invalid(true, "2.5", "24"));
    }

    #[test]
    fn connect_note_reflects_monthly_cap_and_auto_pay() {
        let note_off = connect_permission_note(None, false);
        assert!(note_off.contains("separate approval"));
        let note_on = connect_permission_note(None, true);
        assert!(note_on.contains("Auto-pay limits"));
        let cap = SpendingAuthorizationDeclaration {
            amount_sats: 100_000,
            label: "Up to $5/month".to_string(),
        };
        let note_cap = connect_permission_note(Some(&cap), true);
        assert!(note_cap.contains("Up to $5/month"));
        assert!(note_cap.contains("monthly cap"));
    }

    #[test]
    fn human_action_copy_and_homepage_match_ts() {
        assert_eq!(human_action_copy("walletPayment", None), ("Payment", "needs your approval to pay"));
        assert_eq!(human_action_copy("createAction", Some("Pay app")), ("Payment request", "wants to make a payment"));
        assert_eq!(human_action_copy("createAction", Some("Send item")), ("Item transfer", "wants to send or release a collectable"));
        assert_eq!(human_action_copy("createAction", Some("Mint token")), ("Identity mint", "wants to mint a token backed by your identity"));
        assert_eq!(human_action_copy("createSignature", Some("Prove wallet identity")), ("Identity proof", "wants proof that this wallet approved its challenge"));
        assert_eq!(human_action_copy("internalizeAction", Some("Accept incoming funds")), ("Incoming funds", "wants to add funds to your wallet"));
        assert_eq!(human_action_copy("listOutputs", Some("View Ordinals")), ("View Ordinals", "wants to see Ordinals in your wallet"));
        assert_eq!(human_action_copy("listOutputs", Some("View tokens")), ("View tokens", "wants to see tokens in your wallet"));
        assert_eq!(human_action_copy("getBalance", Some("View BSV balance")), ("View BSV balance", "wants to see your BSV balance"));
        assert_eq!(human_action_copy("listCoins", Some("View Litecoin balance")), ("View Litecoin balance", "wants to see your Litecoin balance"));
        assert_eq!(human_action_copy("listLtcDeposits", Some("View Litecoin balance")), ("View Litecoin balance", "wants to see your Litecoin balance"));
        assert_eq!(human_action_copy("listArcUsd", Some("View USDC balance")), ("View USDC balance", "wants to see your USDC balance"));
        assert_eq!(app_homepage("https://market.handcash.io"), Some("https://market.handcash.io".to_string()));
        assert_eq!(app_homepage("app://local"), None);
    }

    #[test]
    fn ssr_permission_request_panel_and_modal_host_parity() {
        fn scene() -> Element {
            let connect = PendingPromptView {
                id: 1,
                kind: "connect".into(),
                origin: "https://market.handcash.io".into(),
                app_name: "HandCash Market".into(),
                method: "waitForAuthentication".into(),
                title: "Connect".into(),
                summary: "Connect wallet".into(),
                details: vec![],
                grant_duration: "month".into(),
                amount_primary: None,
                amount_secondary: None,
                amount_label: None,
                amount_note: None,
                item_outpoint: None,
                token_id: None,
                item_name: None,
                item_image_url: None,
                preview_kind: None,
                monthly_cap: None,
                signing_required: false,
            };
            let mint = PendingPromptView {
                id: 2,
                kind: "action".into(),
                origin: "https://market.handcash.io".into(),
                app_name: "HandCash Market".into(),
                method: "createAction".into(),
                title: "Mint token".into(),
                summary: "Mint identity token".into(),
                details: vec!["d1".into(), "d2".into(), "d3".into()],
                grant_duration: "session".into(),
                amount_primary: None,
                amount_secondary: None,
                amount_label: Some("100 sats".into()),
                amount_note: Some("plus fee".into()),
                item_outpoint: None,
                token_id: None,
                item_name: None,
                item_image_url: None,
                preview_kind: None,
                monthly_cap: None,
                signing_required: true,
            };
            rsx! {
                div {
                    PermissionRequestPanel { pending: connect, placement: "inline".to_string() }
                    PermissionRequestPanel { pending: mint, placement: "inline".to_string() }
                    PermissionModalHost { wallet_unlocked: true }
                }
            }
        }
        let html = dioxus_ssr::render_element(scene());
        assert!(html.contains("Visit site"), "connect prompt should render Visit site link");
        assert!(html.contains("Identity mint"), "action prompt should render human_action_copy eyebrow");
        assert!(html.contains("wants to mint a token backed by your identity"), "action prompt should render human_action_copy verb");
        assert!(html.contains("Extra transaction"), "Mint token should render Extra transaction row");
        assert!(html.contains("100 sats"), "action prompt should fall back to amount_label");
        assert!(html.contains("plus fee"), "action prompt should render amount_note when amount_primary is None");
        assert!(html.contains("Approve"), "action prompt should show Approve");
        assert!(!html.to_ascii_lowercase().contains("autofocus"), "approval UI must never set autofocus on decision buttons");
        assert_eq!(DEFAULT_AUTO_PAY_MAX_USD, 10.0, "default auto-pay max USD must match TS ($10)");
    }

    #[test]
    fn ssr_compact_nav_footer_cta_and_icons_match_ts() {
        fn scene() -> Element {
            let connect = crate::brc100_native::PendingPermissionModal::Connect(PendingPromptView {
                id: 10,
                kind: "connect".into(),
                origin: "https://market.handcash.io".into(),
                app_name: "HandCash Market".into(),
                method: "waitForAuthentication".into(),
                title: "Connect".into(),
                summary: "Connect".into(),
                details: vec![],
                grant_duration: "month".into(),
                amount_primary: None,
                amount_secondary: None,
                amount_label: None,
                amount_note: None,
                item_outpoint: None,
                token_id: None,
                item_name: None,
                item_image_url: None,
                preview_kind: None,
                monthly_cap: None,
                signing_required: false,
            });
            let gated = crate::brc100_native::PendingPermissionModal::Action(PendingPromptView {
                id: 11,
                kind: "action".into(),
                origin: "https://studio.handcash.io".into(),
                app_name: "HandCash Studio".into(),
                method: "createAction".into(),
                title: "Mint token".into(),
                summary: "Mint".into(),
                details: vec![],
                grant_duration: "session".into(),
                amount_primary: None,
                amount_secondary: None,
                amount_label: None,
                amount_note: None,
                item_outpoint: None,
                token_id: None,
                item_name: None,
                item_image_url: None,
                preview_kind: None,
                monthly_cap: None,
                signing_required: true,
            });
            rsx! {
                div {
                    section { id: "connect-footer", CompactPermissionNavFooter { modal: connect } }
                    section { id: "action-footer", CompactPermissionNavFooter { modal: gated } }
                }
            }
        }
        let html = dioxus_ssr::render_element(scene());
        assert!(html.contains("wallet-nav-tab-icon"), "compact nav footer must wrap icons in .wallet-nav-tab-icon");
        assert!(html.contains("data-cta=\"primary\""), "enabled connect footer must set data-cta=primary");
        assert!(!html.contains("data-cta=\"danger\""), "gated footer must never rest with Deny selected (data-cta=danger)");
        assert!(!html.to_ascii_lowercase().contains("autofocus"), "compact nav footer must never set autofocus");
    }

    #[test]
    fn ssr_identity_publish_review_stages_and_error_alert() {
        fn scene() -> Element {
            let plan = IdentityPublishPlanView {
                kind: "publish".into(),
                name: "Alice Builder".into(),
                fee_sats: 42,
                max_fee_sats: 100,
                image_summary: "New · 12.0 KB image/png".into(),
                signing_key_label: "identity-0 · 02abcd…1234".into(),
                retired_key_label: None,
                tx_summaries: vec![("Profile record".into(), "120 B · 0-sat data".into())],
            };
            rsx! {
                div {
                    IdentityPublishReview { stage: Some("quoting".into()) }
                    IdentityPublishReview { stage: Some("publishing".into()), plan: Some(plan.clone()) }
                    IdentityPublishReview { stage: Some("refused".into()), error: Some("Insufficient balance for BAP publish".into()) }
                }
            }
        }
        let html = dioxus_ssr::render_element(scene());
        assert!(html.contains("Preparing…"), "quoting stage should show Preparing…");
        assert!(html.contains("Signing…"), "publishing stage should show Signing…");
        assert!(html.contains("Insufficient balance for BAP publish"), "refused stage should render error alert");
        assert!(html.contains("Back"), "refused stage should render Back button");
    }

    #[test]
    fn auto_pay_settings_round_trip_in_durable_store() {
        let tmp = std::env::temp_dir().join(format!("hc-autopay-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = crate::state::AppServices::open_in(tmp.clone(), false).expect("open services");
        assert!(svc.get_auto_pay_settings("https://market.handcash.io").is_none());
        svc.set_auto_pay_settings("https://market.handcash.io", true, 12.5, 48).expect("save auto-pay");
        let loaded = svc.get_auto_pay_settings("https://market.handcash.io/checkout").expect("load auto-pay");
        assert!(loaded.enabled);
        assert!((loaded.max_usd - 12.5).abs() < 1e-6);
        assert_eq!(loaded.window_hours, 48);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
