// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Local, statechart-driven Support & Troubleshooting Assistant panel.
//!
//! Driven 100% by `handcash_machines::support_assistant::SupportAssistantMachine`
//! via `aeon_dioxus::use_aeon_machine` (zero ad-hoc `use_signal` calls).

use crate::icons::{ActivityIcon, CopyIcon, FileIcon, InfoIcon, RefreshIcon};
use crate::machines::{NavChild, SettingSubpage, ToastNotice};
use crate::state::{copy_to_clipboard, now_ms, AppServices, SessionSummary, WalletSnapshot};
use crate::support::{
    collect_local_diagnostics, find_faq_topic, format_diagnostics_report, search_faq,
};
use aeon_dioxus::use_aeon_machine;
use aeon_ui::{button, list_row};
use dioxus::prelude::*;
use handcash_machines::support_assistant::{
    DiagnosticsPhase, SupportAssistantEvent, SupportAssistantMachine, SupportAssistantState,
    SupportCategory, SupportTab,
};
use std::sync::Arc;

#[component]
pub fn SupportAssistantPanel(
    profile: SessionSummary,
    snap: WalletSnapshot,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let machine = use_aeon_machine::<SupportAssistantMachine>();
    let state = machine.state();
    let ctx = machine.context();
    let state_attr = machine.state_attr();
    let active_tab = state.active_tab();
    let is_running = matches!(state, SupportAssistantState::Diagnostics(DiagnosticsPhase::Running));

    let trigger_diagnostics = {
        let svc = Arc::clone(&services);
        move || {
            machine.send(SupportAssistantEvent::RunDiagnostics);
            let svc_bg = Arc::clone(&svc);
            spawn(async move {
                let svc_probe = Arc::clone(&svc_bg);
                let join = svc_bg
                    .engine
                    .runtime_handle()
                    .spawn(async move {
                        svc_probe.refresh_dependency_health_async().await;
                    })
                    .await;
                match join {
                    Ok(()) => {
                        machine.send(SupportAssistantEvent::DiagnosticsSucceeded {
                            at_ms: now_ms(),
                        });
                    }
                    Err(e) => {
                        machine.send(SupportAssistantEvent::DiagnosticsFailed {
                            error: format!("Diagnostic probe task failed: {e}"),
                        });
                    }
                }
            });
        }
    };

    let diag = collect_local_diagnostics(&services, &profile, &snap);
    let findings_count = diag.findings.len();
    let matches = search_faq(&ctx.query, ctx.category);
    let selected_topic = ctx
        .selected_topic_id
        .as_deref()
        .and_then(find_faq_topic);

    rsx! {
        div {
            class: "nav-section-body settings-nav settings-scroll support-assistant",
            "data-aeon-scope": "support-assistant",
            "data-aeon-state": "{state_attr}",

            div { class: "connected-panel-head settings-panel-head", "data-aeon-part": "head",
                div {
                    h2 { "Support & troubleshooting" }
                    p { class: "settings-row-desc",
                        "Local FAQ and read-only wallet diagnostics. Never modifies keys, holding, or ledger state."
                    }
                }
            }

            div {
                class: "support-mode-tabs",
                "data-aeon-part": "tabs",
                role: "tablist",
                button {
                    r#type: "button",
                    role: "tab",
                    class: "support-tab-btn",
                    aria_selected: if active_tab == SupportTab::Faq { "true" } else { "false" },
                    "data-selected": if active_tab == SupportTab::Faq { Some("") } else { None },
                    onclick: move |_| { crate::sound::click(); machine.send(SupportAssistantEvent::SelectTab(SupportTab::Faq)) },
                    InfoIcon { size: 16 }
                    span { "FAQ" }
                }
                button {
                    r#type: "button",
                    role: "tab",
                    class: "support-tab-btn",
                    aria_selected: if active_tab == SupportTab::Diagnostics { "true" } else { "false" },
                    "data-selected": if active_tab == SupportTab::Diagnostics { Some("") } else { None },
                    onclick: {
                        let trigger = trigger_diagnostics.clone();
                        let never_ran = ctx.last_run_at_ms.is_none();
                        move |_| {
                            if never_ran {
                                trigger();
                            } else {
                                machine.send(SupportAssistantEvent::SelectTab(SupportTab::Diagnostics));
                            }
                        }
                    },
                    ActivityIcon { size: 16 }
                    span { "Diagnostics" }
                    if findings_count > 0 {
                        span { class: "support-tab-badge", "{findings_count}" }
                    }
                }
            }

            match state {
                SupportAssistantState::BrowsingFaq => rsx! {
                    div { class: "support-faq", "data-aeon-part": "faq-browser",
                        div { class: "support-search-row", "data-aeon-part": "search",
                            input {
                                r#type: "search",
                                class: "support-search-input",
                                placeholder: "Search issues (e.g. refresh, BRC-39, bridge, pending, backup)…",
                                value: "{ctx.query}",
                                oninput: move |e| {
                                    machine.send(SupportAssistantEvent::SetQuery(e.value()));
                                },
                            }
                            if !ctx.query.is_empty() {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost settings-action-btn",
                                    onclick: move |_| { crate::sound::click(); machine.send(SupportAssistantEvent::ClearQuery) },
                                    button::Label { "Clear" }
                                }
                            }
                        }

                        div { class: "support-categories", "data-aeon-part": "categories",
                            for cat in SupportCategory::ALL {
                                button {
                                    key: "{cat.as_str()}",
                                    r#type: "button",
                                    class: "support-chip",
                                    "data-selected": if ctx.category == cat { Some("") } else { None },
                                    onclick: move |_| { crate::sound::click(); machine.send(SupportAssistantEvent::SelectCategory(cat)) },
                                    "{cat.label()}"
                                }
                            }
                        }

                        if matches.is_empty() {
                            div { class: "support-empty", "data-aeon-part": "empty",
                                p { "No FAQ articles match \"{ctx.query}\"." }
                                div { class: "actions",
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost",
                                        onclick: move |_| { crate::sound::click(); machine.send(SupportAssistantEvent::Reset) },
                                        button::Label { "Show all topics" }
                                    }
                                    button::Root {
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary",
                                        onclick: {
                                            let trigger = trigger_diagnostics.clone();
                                            move |_| trigger()
                                        },
                                        button::Label { "Run local diagnostics" }
                                    }
                                }
                            }
                        } else {
                            ul { class: "settings-list support-topic-list", "data-aeon-part": "topics",
                                for hit in matches {
                                    {let topic = hit.topic; rsx! {
                                        li { key: "{topic.id}", class: "settings-nav-item",
                                            button {
                                                r#type: "button",
                                                class: "settings-nav-row",
                                                "data-aeon-scope": "listRow",
                                                "data-aeon-part": "root",
                                                onclick: move |_| { crate::sound::click();
                                                    machine.send(SupportAssistantEvent::OpenTopic(topic.id.to_string()));
                                                },
                                                span { "data-aeon-scope": "listRow", "data-aeon-part": "content",
                                                    span { "data-aeon-scope": "listRow", "data-aeon-part": "label", "{topic.title}" }
                                                    span { "data-aeon-scope": "listRow", "data-aeon-part": "description", "{topic.summary}" }
                                                }
                                                span { "data-aeon-scope": "listRow", "data-aeon-part": "trailing",
                                                    span { class: "spec-tag", "{topic.wallet_layer}" }
                                                }
                                            }
                                        }
                                    }}
                                }
                            }
                        }
                    }
                },
                SupportAssistantState::ViewingTopic => {
                    if let Some(topic) = selected_topic {
                        rsx! {
                            div { class: "support-topic-detail", "data-aeon-part": "topic-detail",
                                div { class: "support-topic-head",
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost settings-action-btn",
                                        onclick: move |_| { crate::sound::click(); machine.send(SupportAssistantEvent::CloseTopic) },
                                        button::Label { "← All topics" }
                                    }
                                    span { class: "spec-tag", "{topic.wallet_layer}" }
                                }
                                h3 { "{topic.title}" }
                                p { class: "support-topic-body", "{topic.body}" }
                                section { class: "settings-group",
                                    h4 { class: "settings-group-title", "Troubleshooting steps" }
                                    ol { class: "support-steps",
                                        for (idx, step) in topic.steps.iter().enumerate() {
                                            li { key: "{idx}", "{step}" }
                                        }
                                    }
                                }
                                div { class: "actions support-topic-actions",
                                    button::Root {
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary",
                                        onclick: {
                                            let trigger = trigger_diagnostics.clone();
                                            move |_| trigger()
                                        },
                                        ActivityIcon { size: 16 }
                                        button::Label { "Run local diagnostics" }
                                    }
                                    if let Some(sub) = topic.related_setting {
                                        button::Root {
                                            variant: button::ButtonVariant::Ghost,
                                            class: "btn btn-ghost",
                                            onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(sub))) },
                                            button::Label { "Open {sub.label()}" }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {
                            div { class: "support-empty",
                                p { "Topic not found." }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click(); machine.send(SupportAssistantEvent::CloseTopic) },
                                    button::Label { "Back to FAQ" }
                                }
                            }
                        }
                    }
                }
                SupportAssistantState::Diagnostics(_) => rsx! {
                    div { class: "support-diagnostics", "data-aeon-part": "diagnostics",
                        div { class: "support-diag-toolbar",
                            span { class: "settings-row-desc",
                                if is_running {
                                    "Running read-only local checks and upstream probes…"
                                } else if let Some(ref err) = ctx.error {
                                    "Probe error: {err}"
                                } else if ctx.run_count > 0 {
                                    "Read-only snapshot updated (run #{ctx.run_count})."
                                } else {
                                    "Read-only snapshot of local wallet layers, network probes, and BRC-100 queue."
                                }
                            }
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary settings-action-btn",
                                    disabled: is_running,
                                    onclick: {
                                        let trigger = trigger_diagnostics.clone();
                                        move |_| trigger()
                                    },
                                    RefreshIcon { size: 16 }
                                    button::Label { if is_running { "Checking…" } else { "Run check" } }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost settings-action-btn",
                                    onclick: {
                                        let report = format_diagnostics_report(&diag);
                                        move |_| {
                                            if copy_to_clipboard(&report).is_ok() {
                                                toast.set(Some(ToastNotice {
                                                    title: "Diagnostics copied".into(),
                                                    body: Some("Redacted report copied (no handle, keys, or addresses).".into()),
                                                    tone: "success",
                                                }));
                                            }
                                        }
                                    },
                                    CopyIcon { size: 16 }
                                    button::Label { "Copy report" }
                                }
                            }
                        }

                        if !diag.findings.is_empty() {
                            section { class: "settings-group", "data-aeon-part": "findings",
                                h3 { class: "settings-group-title", "Findings ({diag.findings.len()})" }
                                ul { class: "settings-list",
                                    for finding in diag.findings.iter() {
                                        {let fid = finding.id; let faq_id = finding.faq_topic_id; let setting = finding.setting; let tone = finding.tone.as_str(); rsx! {
                                            li { key: "{fid}",
                                                list_row::Root { "data-aeon-layout": "control",
                                                    list_row::Label { "{finding.title}" }
                                                    list_row::Description { "{finding.detail}" }
                                                    list_row::Trailing {
                                                        span {
                                                            class: "status-pill status-pill-compact",
                                                            "data-tone": "{tone}",
                                                            if tone == "error" { "Issue" } else if tone == "warn" { "Attention" } else { "Note" }
                                                        }
                                                        if let Some(topic_id) = faq_id {
                                                            button::Root {
                                                                variant: button::ButtonVariant::Ghost,
                                                                class: "btn btn-ghost settings-action-btn",
                                                                onclick: move |_| { crate::sound::click();
                                                                    machine.send(SupportAssistantEvent::OpenTopic(topic_id.to_string()));
                                                                },
                                                                button::Label { "Guide" }
                                                            }
                                                        } else if let Some(sub) = setting {
                                                            button::Root {
                                                                variant: button::ButtonVariant::Ghost,
                                                                class: "btn btn-ghost settings-action-btn",
                                                                onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(sub))) },
                                                                button::Label { "Open" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }}
                                    }
                                }
                            }
                        }

                        section { class: "settings-group", "data-aeon-part": "wallet-layers",
                            h3 { class: "settings-group-title", "Wallet layers" }
                            ul { class: "settings-list",
                                for layer in diag.layers.iter() {
                                    li { key: "{layer.id}",
                                        list_row::Root { "data-aeon-layout": "control",
                                            list_row::Label { "{layer.label}" }
                                            list_row::Description { "{layer.detail}" }
                                            list_row::Trailing {
                                                span {
                                                    class: "status-pill status-pill-compact",
                                                    "data-tone": "{layer.tone.as_str()}",
                                                    "{layer.status}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        section { class: "settings-group", "data-aeon-part": "network-sync",
                            h3 { class: "settings-group-title", "Network & BRC-100 bridge" }
                            ul { class: "settings-list",
                                li { key: "bridge",
                                    list_row::Root { "data-aeon-layout": "control",
                                        list_row::Label { "Local BRC-100 bridge" }
                                        list_row::Description { "{diag.bridge_http_url} · {diag.bridge_https_url}" }
                                        list_row::Trailing {
                                            span {
                                                class: "status-pill status-pill-compact",
                                                "data-tone": if diag.bridge_online { "ok" } else { "error" },
                                                if diag.bridge_online { "Online" } else { "Offline" }
                                            }
                                        }
                                    }
                                }
                                for probe in diag.health.probes.iter() {
                                    li { key: "{probe.id}",
                                        list_row::Root { "data-aeon-layout": "control",
                                            list_row::Label { "{probe.label}" }
                                            list_row::Description { "{probe.detail}" }
                                            list_row::Trailing {
                                                span {
                                                    class: "status-pill status-pill-compact",
                                                    "data-tone": "{probe.status.tone()}",
                                                    "data-aeon-state": "{probe.status.as_str()}",
                                                    "{probe.status.label()}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        section { class: "settings-group", "data-aeon-part": "pending-brc100",
                            h3 { class: "settings-group-title", "Pending BRC-100 requests ({diag.pending_brc100.total_count()})" }
                            if diag.pending_brc100.total_count() == 0 {
                                p { class: "settings-row-desc", "No BRC-100 Connect or Action permission prompts are waiting." }
                            } else {
                                ul { class: "settings-list",
                                    if let Some(ref active) = diag.pending_brc100.active {
                                        li { key: "active-{active.id}",
                                            list_row::Root { "data-aeon-layout": "control",
                                                list_row::Label { "{active.origin_host}" }
                                                list_row::Description { "Active {active.kind} prompt (#{active.id}) waiting for decision" }
                                                list_row::Trailing {
                                                    span { class: "status-pill status-pill-compact", "data-tone": "warn", "Active" }
                                                }
                                            }
                                        }
                                    }
                                    for item in diag.pending_brc100.queued.iter() {
                                        li { key: "queued-{item.id}",
                                            list_row::Root { "data-aeon-layout": "control",
                                                list_row::Label { "{item.origin_host}" }
                                                list_row::Description { "Queued {item.kind} prompt (#{item.id})" }
                                                list_row::Trailing {
                                                    span { class: "status-pill status-pill-compact", "data-tone": "muted", "Queued" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        section { class: "settings-group", "data-aeon-part": "quick-tools",
                            h3 { class: "settings-group-title", "Related tools" }
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost settings-action-btn",
                                    onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::WalletHealth))) },
                                    ActivityIcon { size: 16 }
                                    button::Label { "Wallet health" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost settings-action-btn",
                                    onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::RecoverTx))) },
                                    RefreshIcon { size: 16 }
                                    button::Label { "Recover from transaction" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost settings-action-btn",
                                    onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::Logs))) },
                                    FileIcon { size: 16 }
                                    button::Label { "Session logs" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
