// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Phase 5 Legacy Wallet Import UI components.
//! 1:1 port of:
//! - `src/components/import/importSourceIcons.tsx`
//! - `src/components/import/ImportSecretForm.tsx`
//! - `src/components/import/ImportSourceView.tsx`
//! - `src/components/import/ImportItemBrowser.tsx`
//! - `src/components/import/ImportPanel.tsx`

use crate::icons::{FileIcon, KeyIcon};
use crate::state::AppServices;
use crate::ui::primitives::{DeferredImage, SearchField, SettingsSection};
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::{button, field};
use dioxus::prelude::*;
use handcash_machines::import_item_browser::{
    ImportItemBrowserEvent, ImportItemBrowserInput, ImportItemBrowserMachine, ImportItemPage,
    IMPORT_PAGE_SIZE,
};
use handcash_machines::legacy_import::{
    LegacyImportEvent, LegacyImportMachine, LegacyImportSourceState, LegacyImportState,
};
use std::sync::Arc;

pub use crate::ui_helpers::{secret_fields_ready, ImportSourceKind, SecretFields};

/// 1:1 port of `src/components/import/importSourceIcons.tsx`.
#[component]
pub fn ImportSourceIcon(
    kind: ImportSourceKind,
    #[props(default = "md".to_string())] size: String,
) -> Element {
    let px = if size == "lg" { 24 } else { 20 };
    if kind.is_wallet_brand() {
        rsx! {
            span {
                class: "import-source-mark",
                "data-kind": kind.as_str(),
                "data-size": "{size}",
                aria_hidden: "true",
                DeferredImage {
                    src: None,
                    alt: String::new(),
                    fallback: Some(rsx! {
                        span { class: "import-source-glyph", "data-size": "{size}",
                            KeyIcon { size: px }
                        }
                    }),
                }
            }
        }
    } else {
        rsx! {
            span { class: "import-source-glyph", "data-size": "{size}", aria_hidden: "true",
                if matches!(kind, ImportSourceKind::Phrase) {
                    FileIcon { size: px }
                } else {
                    KeyIcon { size: px }
                }
            }
        }
    }
}



/// 1:1 port of `src/components/import/ImportSecretForm.tsx`.
#[component]
pub fn ImportSecretForm(
    kind: ImportSourceKind,
    #[props(default)] saving: bool,
    #[props(default)] error: Option<String>,
    on_submit: EventHandler<SecretFields>,
    on_back: EventHandler<()>,
) -> Element {
    let mut fields_sig = use_signal(SecretFields::default);

    let fields = fields_sig.read().clone();
    let ready = secret_fields_ready(kind, &fields);
    let submit_fields = fields.clone();

    rsx! {
        div {
            class: "settings-form",
            "data-aeon-part": "secret-form",
            "data-aeon-state": kind.as_str(),
            header { class: "import-source-head", "data-aeon-part": "head",
                ImportSourceIcon { kind, size: "lg".to_string() }
                div {
                    h3 { class: "confirm-password-title", "{kind.label()}" }
                    p { class: "confirm-password-lede", "{kind.hint()}" }
                }
            }
            if kind == ImportSourceKind::HandCash {
                field::Root { class: "field",
                    field::Label { r#for: "import-hc-first", "First key" }
                    textarea {
                        id: "import-hc-first",
                        class: "input mono",
                        rows: 3,
                        value: "{fields.primary}",
                        placeholder: "xprv… — or paste the whole export here",
                        disabled: saving,
                        oninput: move |e| fields_sig.write().primary = e.value(),
                    }
                }
                field::Root { class: "field",
                    field::Label { r#for: "import-hc-second", "Second key" }
                    textarea {
                        id: "import-hc-second",
                        class: "input mono",
                        rows: 3,
                        value: "{fields.secondary}",
                        placeholder: "xprv…",
                        disabled: saving,
                        oninput: move |e| fields_sig.write().secondary = e.value(),
                    }
                }
            } else if matches!(kind, ImportSourceKind::Phrase | ImportSourceKind::Twetch) {
                field::Root { class: "field",
                    field::Label { r#for: "import-phrase-words", "Recovery phrase" }
                    textarea {
                        id: "import-phrase-words",
                        class: "input mono",
                        rows: 3,
                        value: "{fields.primary}",
                        placeholder: "twelve words separated by spaces",
                        disabled: saving,
                        oninput: move |e| fields_sig.write().primary = e.value(),
                    }
                }
                if kind == ImportSourceKind::Phrase {
                    field::Root { class: "field",
                        field::Label { r#for: "import-phrase-passphrase", "BIP39 passphrase (optional)" }
                        input {
                            id: "import-phrase-passphrase",
                            class: "input",
                            r#type: "password",
                            value: "{fields.passphrase}",
                            disabled: saving,
                            oninput: move |e| fields_sig.write().passphrase = e.value(),
                        }
                    }
                }
            } else if kind == ImportSourceKind::Yours {
                field::Root { class: "field",
                    field::Label { r#for: "import-yours-json", "Paste backup JSON" }
                    textarea {
                        id: "import-yours-json",
                        class: "input mono",
                        rows: 4,
                        value: "{fields.primary}",
                        placeholder: "{{\"mnemonic\": \"…\", \"payPk\": \"…\", \"ordPk\": \"…\"}}",
                        disabled: saving,
                        oninput: move |e| fields_sig.write().primary = e.value(),
                    }
                }
            } else {
                field::Root { class: "field",
                    field::Label { r#for: "import-wif", "Private keys" }
                    textarea {
                        id: "import-wif",
                        class: "input mono",
                        rows: 3,
                        value: "{fields.primary}",
                        placeholder: "K… / L… / 5… — one per line",
                        disabled: saving,
                        oninput: move |e| fields_sig.write().primary = e.value(),
                    }
                }
            }
            field::Root { class: "field",
                field::Label { r#for: "import-label", "Name (optional)" }
                input {
                    id: "import-label",
                    class: "input",
                    value: "{fields.label}",
                    placeholder: kind.label(),
                    disabled: saving,
                    oninput: move |e| fields_sig.write().label = e.value(),
                }
            }
            p { class: "settings-row-desc",
                "Saved encrypted on this device. It never becomes your HandCash identity or signs in to apps, and nothing moves until you choose Import."
            }
            if let Some(err) = error {
                p { class: "error", role: "alert", "{err}" }
            }
            div { class: "actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    disabled: !ready || saving,
                    onclick: move |_| { crate::sound::click(); on_submit.call(submit_fields.clone()) },
                    button::Label { if saving { "Saving…" } else { "Save and scan" } }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    disabled: saving,
                    onclick: move |_| { crate::sound::click(); on_back.call(()) },
                    button::Label { "Back" }
                }
            }
        }
    }
}

pub use crate::ui_helpers::{ImportBrowserItem, ImportedSourceView};

/// 1:1 port of `src/components/import/ImportItemBrowser.tsx`.
/// Paginates strictly at `IMPORT_PAGE_SIZE` (60 rows) so large wallets (e.g. 6,000+ 1-sat items)
/// never mount thousands of DOM nodes or freeze layout in `aeon-native`.
#[component]
pub fn ImportItemBrowser(
    source_label: String,
    items: Vec<ImportBrowserItem>,
    #[props(default)] on_import_items: Option<EventHandler<Vec<String>>>,
    on_back: EventHandler<()>,
) -> Element {
    let browser_chart = use_aeon_machine_with::<ImportItemBrowserMachine>(ImportItemBrowserInput {
        source_id: source_label.clone(),
    });
    let mut query = use_signal(String::new);
    let q = query.read().trim().to_ascii_lowercase();
    let filtered: Vec<ImportBrowserItem> = items
        .into_iter()
        .filter(|it| {
            q.is_empty()
                || it.name.to_ascii_lowercase().contains(&q)
                || it.shelf_label.to_ascii_lowercase().contains(&q)
                || it.outpoint.to_ascii_lowercase().contains(&q)
        })
        .collect();
    let total = filtered.len();
    let page_count = total.max(1).div_ceil(IMPORT_PAGE_SIZE);
    let raw_page = browser_chart.context().last.unwrap_or(0);
    let page = raw_page.min(page_count.saturating_sub(1));
    let start = page.saturating_mul(IMPORT_PAGE_SIZE);
    let end = (start + IMPORT_PAGE_SIZE).min(total);
    let visible: Vec<ImportBrowserItem> = if start < total {
        filtered[start..end].to_vec()
    } else {
        Vec::new()
    };
    let count_label = if total > crate::legacy_import::MAX_ITEMS_PER_SWEEP_TX {
        format!("{total} items · {}/tx", crate::legacy_import::MAX_ITEMS_PER_SWEEP_TX)
    } else {
        format!("{total} items")
    };
    let import_outpoints: Vec<String> = filtered.iter().map(|it| it.outpoint.clone()).collect();
    let import_disabled = total == 0 || on_import_items.is_none();
    let dock = crate::ui::chrome::WalletActionDock::try_use();
    let desired_dock = crate::ui::chrome::DockSpec {
        aria_label: "Import items",
        secondary: Some(crate::ui::chrome::DockActionSpec::new(
            "back",
            "Back",
            crate::ui::chrome::ActionTone::Secondary,
            crate::ui::chrome::ActionIcon::Back,
        )),
        primary: crate::ui::chrome::DockActionSpec::new(
            "import",
            "Import selected",
            crate::ui::chrome::ActionTone::Primary,
            crate::ui::chrome::ActionIcon::Download,
        )
        .short_label("Import")
        .disabled(import_disabled),
    };
    let dispatch_import = {
        let ops = import_outpoints.clone();
        move |action_id: &'static str| match action_id {
            "back" => on_back.call(()),
            "import" => {
                if !import_disabled {
                    if let Some(cb) = on_import_items {
                        cb.call(ops.clone());
                    }
                }
            }
            _ => {}
        }
    };
    let on_import_action = crate::ui::chrome::use_wallet_action_dock(
        dock,
        Some(desired_dock.clone()),
        dispatch_import,
    );
    let page_label = format!(
        "Page {} of {} ({}–{} of {total})",
        page + 1,
        page_count,
        start + 1,
        end
    );
    let set_page = move |next_page: usize, q_now: String| {
        // Keep `ctx.open` non-empty so `Filter` enters `PageRegionState::Reading` even for empty queries.
        if browser_chart.context().open.is_none() {
            browser_chart.send(ImportItemBrowserEvent::Open {
                group: Some("all".to_string()),
            });
        }
        browser_chart.send(ImportItemBrowserEvent::Filter { query: q_now });
        browser_chart.send(ImportItemBrowserEvent::ReadPageDone {
            page: ImportItemPage {
                items: Vec::new(),
                last: Some(next_page),
                more: next_page + 1 < page_count,
            },
        });
    };
    rsx! {
        div {
            class: "nav-child-panel import-item-browser",
            "data-aeon-scope": "import-item-browser",
            "data-aeon-state": "ready",
            div { class: "connected-panel-head",
                h3 { "{source_label}" }
                span { class: "settings-row-desc", "{count_label}" }
            }
            div { class: "root-search friends-search", role: "search",
                SearchField {
                    id: "import-item-search".to_string(),
                    label: "Search items".to_string(),
                    placeholder: Some("Name, app or id".to_string()),
                    value: query.read().clone(),
                    on_value_change: move |next: String| {
                        query.set(next.clone());
                        set_page(0, next);
                    },
                }
            }
            if visible.is_empty() {
                div { class: "friends-empty",
                    strong { if q.is_empty() { "No items left." } else { "No items found" } }
                    if !q.is_empty() {
                        span { "Try another name, app, or id." }
                    }
                }
            } else {
                ul { class: "connected-app-list", "data-aeon-part": "items",
                    for item in visible {
                        li { key: "{item.outpoint}", class: "connected-app-row",
                            strong { "{item.name}" }
                            span { class: "settings-row-desc", "{item.shelf_label}" }
                        }
                    }
                }
                if page_count > 1 {
                    div { class: "actions", "data-aeon-part": "pagination",
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            disabled: page == 0,
                            onclick: {
                                let q_prev = q.clone();
                                move |_| set_page(page.saturating_sub(1), q_prev.clone())
                            },
                            button::Label { "Previous" }
                        }
                        span { class: "settings-row-desc", "{page_label}" }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            disabled: page + 1 >= page_count,
                            onclick: {
                                let q_next = q.clone();
                                move |_| set_page(page + 1, q_next.clone())
                            },
                            button::Label { "Next" }
                        }
                    }
                }
            }
            if dock.is_none() {
                crate::ui::chrome::WalletActionBarInline {
                    spec: desired_dock,
                    on_action: on_import_action,
                }
            }
        }
    }
}

const MIGRATE_LOGIN_URL: &str = "https://migrate.handcash.io/login";

static SWEEP_STOP_FLAG: std::sync::OnceLock<std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>> =
    std::sync::OnceLock::new();

fn reset_sweep_stop_flag() -> Arc<std::sync::atomic::AtomicBool> {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slot = SWEEP_STOP_FLAG.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        if let Some(prev) = guard.replace(flag.clone()) {
            prev.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    flag
}

fn request_sweep_pause() {
    if let Some(slot) = SWEEP_STOP_FLAG.get() {
        if let Ok(guard) = slot.lock() {
            if let Some(flag) = guard.as_ref() {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

fn format_bsv_sats(sats: u64) -> String {
    let whole = sats / 100_000_000;
    let frac = sats % 100_000_000;
    if frac == 0 {
        format!("{whole} BSV")
    } else {
        let frac_str = format!("{frac:08}");
        let trimmed = frac_str.trim_end_matches('0');
        format!("{whole}.{trimmed} BSV")
    }
}

fn source_row_summary(saved: &crate::legacy_import::StoredLegacySource) -> String {
    let kind = saved.kind.label();
    if !saved.has_scan && !saved.scan_complete {
        return format!("{kind} · not scanned yet");
    }
    if !saved.scan_complete {
        return format!("{kind} · scan incomplete — rescan to check remaining assets");
    }
    let cash = saved.cash_sats();
    let items = saved.item_count();
    let mut held = Vec::new();
    if cash > 0 {
        held.push(format_bsv_sats(cash));
    }
    if items > 0 {
        let noun = if items == 1 { "item" } else { "items" };
        held.push(format!("{items} {noun}"));
    }
    if held.is_empty() {
        format!("{kind} · nothing left to import")
    } else {
        format!("{kind} · {}", held.join(" · "))
    }
}



/// 1:1 port of `src/components/import/ImportSourceView.tsx`.
#[component]
pub fn ImportSourceView(
    source: ImportedSourceView,
    #[props(default)] busy: bool,
    #[props(default)] reviewing_sweep: bool,
    #[props(default)] sweep_destination: Option<String>,
    #[props(default)] confirming_remove: bool,
    #[props(default)] removing: bool,
    #[props(default)] error: Option<String>,
    #[props(default)] progress: Option<String>,
    #[props(default)] percent: Option<u8>,
    #[props(default)] sweep_txid: Option<String>,
    #[props(default)] on_pause: Option<EventHandler<()>>,
    #[props(default)] on_sweep_coins: Option<EventHandler<()>>,
    #[props(default)] on_confirm_sweep: Option<EventHandler<()>>,
    #[props(default)] on_cancel_sweep: Option<EventHandler<()>>,
    #[props(default)] on_rescan: Option<EventHandler<()>>,
    #[props(default)] on_remove: Option<EventHandler<()>>,
    #[props(default)] on_confirm_remove: Option<EventHandler<()>>,
    #[props(default)] on_cancel_remove: Option<EventHandler<()>>,
    on_open_items: EventHandler<()>,
    on_back: EventHandler<()>,
) -> Element {
    let state_attr = if removing {
        "removing"
    } else if confirming_remove {
        "confirmingRemove"
    } else if reviewing_sweep {
        "reviewing"
    } else if busy {
        "scanning"
    } else {
        "viewing"
    };
    let subtitle = match source.handle.as_deref() {
        Some(h) if !h.is_empty() => format!("{} · ${h}", source.kind.label()),
        _ => source.kind.label().to_string(),
    };
    let coins_display = if source.cash_sats > 0 {
        format!("{} ({} sats)", format_bsv_sats(source.cash_sats), source.cash_sats)
    } else {
        "0 sats".to_string()
    };
    let dock = crate::ui::chrome::WalletActionDock::try_use();
    let desired_dock = if confirming_remove || removing {
        Some(crate::ui::chrome::DockSpec {
            aria_label: "Confirm remove import source",
            secondary: Some(
                crate::ui::chrome::DockActionSpec::new(
                    "keep",
                    "Keep",
                    crate::ui::chrome::ActionTone::Secondary,
                    crate::ui::chrome::ActionIcon::Back,
                )
                .disabled(removing),
            ),
            primary: crate::ui::chrome::DockActionSpec::new(
                "confirm-remove",
                if removing { "Removing…" } else { "Remove" },
                crate::ui::chrome::ActionTone::Danger,
                crate::ui::chrome::ActionIcon::Close,
            )
            .disabled(removing),
        })
    } else if reviewing_sweep {
        Some(crate::ui::chrome::DockSpec {
            aria_label: "Confirm irreversible coin sweep",
            secondary: Some(
                crate::ui::chrome::DockActionSpec::new(
                    "cancel-sweep",
                    "Cancel",
                    crate::ui::chrome::ActionTone::Secondary,
                    crate::ui::chrome::ActionIcon::Back,
                )
                .disabled(busy),
            ),
            primary: crate::ui::chrome::DockActionSpec::new(
                "confirm-sweep",
                if busy { "Sweeping…" } else { "Confirm import" },
                crate::ui::chrome::ActionTone::Primary,
                crate::ui::chrome::ActionIcon::Check,
            )
            .disabled(busy),
        })
    } else if source.cash_sats > 0 {
        Some(crate::ui::chrome::DockSpec {
            aria_label: "Import source actions",
            secondary: Some(crate::ui::chrome::DockActionSpec::new(
                "back",
                "Back",
                crate::ui::chrome::ActionTone::Secondary,
                crate::ui::chrome::ActionIcon::Back,
            )),
            primary: crate::ui::chrome::DockActionSpec::new(
                "sweep-coins",
                if busy { "Sweeping…" } else { "Import coins" },
                crate::ui::chrome::ActionTone::Primary,
                crate::ui::chrome::ActionIcon::Download,
            )
            .short_label(if busy { "Sweeping…" } else { "Import" })
            .disabled(busy),
        })
    } else {
        None
    };
    let dispatch_source = move |action_id: &'static str| match action_id {
        "keep" => {
            if !removing {
                if let Some(cb) = on_cancel_remove {
                    cb.call(());
                }
            }
        }
        "confirm-remove" => {
            if !removing {
                if let Some(cb) = on_confirm_remove {
                    cb.call(());
                }
            }
        }
        "confirm-sweep" => {
            if reviewing_sweep && !busy {
                if let Some(cb) = on_confirm_sweep {
                    cb.call(());
                }
            }
        }
        "cancel-sweep" => {
            if !busy {
                if let Some(cb) = on_cancel_sweep {
                    cb.call(());
                }
            }
        }
        "sweep-coins" => {
            if !busy {
                if let Some(cb) = on_sweep_coins {
                    cb.call(());
                }
            }
        }
        "back" => on_back.call(()),
        _ => {}
    };
    let on_source_action = crate::ui::chrome::use_wallet_action_dock(dock, desired_dock.clone(), dispatch_source);
    rsx! {
        div {
            class: "nav-child-panel import-source-view",
            "data-aeon-scope": "import-source",
            "data-aeon-state": "{state_attr}",
            header { class: "import-source-head", "data-aeon-part": "head",
                ImportSourceIcon { kind: source.kind, size: "lg".to_string() }
                div {
                    h3 { "{source.label}" }
                    p { class: "settings-row-desc", "{subtitle}" }
                }
            }
            dl { class: "wallet-details",
                div { class: "wallet-detail",
                    span { "BSV" }
                    span { class: "wallet-detail-value mono", "{coins_display}" }
                }
                div { class: "wallet-detail",
                    span { "Items" }
                    span { class: "wallet-detail-value", "{source.item_count}" }
                }
            }
            if reviewing_sweep {
                div { class: "status-banner", "data-tone": "warn", "data-aeon-part": "sweep-confirm",
                    strong { "Confirm sweeping {coins_display}?" }
                    p { class: "settings-row-desc",
                        if let Some(ref dest) = sweep_destination {
                            "This broadcasts an irreversible on-chain sweep to {dest}."
                        } else {
                            "This broadcasts an irreversible on-chain sweep into your active wallet."
                        }
                    }
                    if dock.is_none() {
                        if let Some(spec) = desired_dock.clone() {
                            crate::ui::chrome::WalletActionBarInline {
                                spec,
                                on_action: on_source_action,
                            }
                        }
                    }
                }
            }
            if confirming_remove || removing {
                div { class: "status-banner", "data-tone": "danger", "data-aeon-part": "remove-confirm",
                    strong { "Remove {source.label}?" }
                    p { class: "settings-row-desc",
                        "The keys are deleted from this device. Anything not imported stays on chain, reachable only with your own copy of these keys."
                    }
                    if dock.is_none() {
                        if let Some(spec) = desired_dock.clone() {
                            crate::ui::chrome::WalletActionBarInline {
                                spec,
                                on_action: on_source_action,
                            }
                        }
                    }
                }
            }
            if let Some(ref err) = error {
                p { class: "error", role: "alert", "{err}" }
            }
            if busy {
                if let Some(ref msg) = progress {
                    div { class: "status-banner", "data-tone": "info", "data-aeon-part": "progress", role: "status",
                        strong {
                            if let Some(pct) = percent {
                                "{msg} ({pct}%)"
                            } else {
                                "{msg}"
                            }
                        }
                        if let Some(cb) = on_pause {
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click(); cb.call(()); },
                                    button::Label { "Pause after batch" }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(ref summary) = source.last_sweep_summary {
                p { class: "settings-row-desc", "data-aeon-part": "last-sweep", "{summary}" }
            } else if let Some(ref txid) = sweep_txid {
                p { class: "settings-row-desc mono", "data-aeon-part": "last-sweep", "Last sweep tx: {txid}" }
            }
            if !busy && !confirming_remove && !removing && source.cash_sats == 0 && source.item_count > 0 {
                p { class: "settings-hint", "data-aeon-part": "fee-note",
                    "No BSV on this source — item sweep fees will be paid from your main wallet."
                }
            }
            if !busy && !confirming_remove && !removing && source.has_scan && source.cash_sats == 0 && source.item_count == 0 {
                p { class: "settings-hint", "data-aeon-part": "empty",
                    if source.scan_complete {
                        "No compatible assets found in the last scan. Rescan if coins or items arrived since."
                    } else {
                        "The scan is incomplete. Rescan to check your remaining assets; an unfinished scan does not mean the old wallet is empty."
                    }
                }
            }
            if !confirming_remove && !removing && !reviewing_sweep {
                div { class: "actions", "data-aeon-part": "actions",
                    if source.cash_sats > 0 && dock.is_none() {
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            disabled: busy,
                            onclick: move |_| { crate::sound::click(); if let Some(cb) = on_sweep_coins { cb.call(()); } },                            button::Label { if busy { "Sweeping…" } else { "Import coins" } }
                        }
                    }
                    if source.item_count > 0 {
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            disabled: busy,
                            onclick: move |_| { crate::sound::click(); on_open_items.call(()) },
                            button::Label { "Choose items" }
                        }
                    }
                    if let Some(cb) = on_rescan {
                        button::Root {
                            variant: if source.cash_sats > 0 { button::ButtonVariant::Ghost } else { button::ButtonVariant::Solid },
                            class: if source.cash_sats > 0 { "btn btn-ghost" } else { "btn btn-primary" },
                            disabled: busy,
                            onclick: move |_| { crate::sound::click(); cb.call(()) },
                            button::Label { if busy { "Scanning…" } else if source.has_scan { "Rescan" } else { "Scan" } }
                        }
                    }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| { crate::sound::click(); on_back.call(()) },
                        button::Label { "Back" }
                    }
                }
                if let Some(cb) = on_remove {
                    div { class: "actions", "data-aeon-part": "danger",
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            disabled: busy,
                            onclick: move |_| { crate::sound::click(); cb.call(()) },
                            button::Label { "Remove this wallet" }
                        }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/import/ImportPanel.tsx`.
#[component]
pub fn ImportPanel() -> Element {
    let import_chart = use_aeon_machine::<LegacyImportMachine>();
    let mut sources_rev = use_signal(|| 0u64);
    let _ = *sources_rev.read();
    use_hook(move || {
        import_chart.send(LegacyImportEvent::Loaded);
    });
    let services_for_intent = try_use_context::<Arc<AppServices>>();
    use_effect(move || {
        if let Some(intent) = crate::legacy_import::take_pending_import_intent() {
            if let Some(sid) = intent.source_id {
                import_chart.send(LegacyImportEvent::Imported {
                    source_id: sid.clone(),
                });
                if let Some(svc) = services_for_intent.clone() {
                    if let Some(summary) = svc.current_session_summary() {
                        let scope = crate::legacy_import::AccountScope::from_summary(&summary);
                        spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                crate::legacy_import::scan_source_on_chain(&svc, &scope, &sid)
                            })
                            .await;
                            match res {
                                Ok(Ok(_)) => import_chart.send(LegacyImportEvent::Scanned),
                                Ok(Err(error)) => import_chart.send(LegacyImportEvent::Fail {
                                    error,
                                    address_walk_available: false,
                                }),
                                Err(e) => import_chart.send(LegacyImportEvent::Fail {
                                    error: format!("Scan task failed: {e}"),
                                    address_walk_available: false,
                                }),
                            }
                        });
                    }
                }
            } else if let Some(kind) = intent.kind {
                import_chart.send(LegacyImportEvent::Pick {
                    kind: kind.as_str().to_string(),
                });
            }
        }
    });
    let import_state = import_chart.state();
    let import_ctx = import_chart.context();
    let state_attr = import_chart.state_attr();

    let picked_kind = import_ctx.kind.as_deref().and_then(|k| match k {
        "handcash" => Some(ImportSourceKind::HandCash),
        "twetch" => Some(ImportSourceKind::Twetch),
        "yours" => Some(ImportSourceKind::Yours),
        "phrase" => Some(ImportSourceKind::Phrase),
        "wif" => Some(ImportSourceKind::Wif),
        _ => None,
    });

    let services = try_use_context::<Arc<AppServices>>();
    let active_chain_testnet = services
        .as_ref()
        .and_then(|s| s.session.lock().ok().and_then(|g| g.as_ref().map(|sess| sess.summary.chain == "test")))
        .unwrap_or(false);
    let active_dest_addr: Option<String> = services
        .as_ref()
        .and_then(|s| s.session.lock().ok().and_then(|g| g.as_ref().map(|sess| sess.summary.address.clone())));

    if matches!(import_state, LegacyImportState::Entering | LegacyImportState::Saving) {
        if let Some(kind) = picked_kind {
            let saving = matches!(import_state, LegacyImportState::Saving);
            let form_err = import_ctx.error.clone();
            return rsx! {
                div { class: "nav-child-panel",
                    ImportSecretForm {
                        kind,
                        saving,
                        error: form_err,
                        on_submit: {
                            let svc_submit = services.clone();
                            move |fields: SecretFields| {
                            let Some(svc) = svc_submit.clone() else {
                                import_chart.send(LegacyImportEvent::Fail { error: "Wallet services unavailable.".into(), address_walk_available: false });
                                return;
                            };
                            let Some(summary) = svc.current_session_summary() else {
                                import_chart.send(LegacyImportEvent::Fail { error: "Unlock your wallet before importing keys.".into(), address_walk_available: false });
                                return;
                            };
                            let held_here = svc.list_vault_accounts().into_iter().find(|a| a.index == summary.account_index).map(|a| a.held_here).unwrap_or(true);
                            if !held_here {
                                import_chart.send(LegacyImportEvent::Fail { error: "Active account is held on another device. Switch to a held account before importing.".into(), address_walk_available: false });
                                return;
                            }
                            let scope = crate::legacy_import::AccountScope::from_summary(&summary);
                            match crate::legacy_import::parse_import_secret(kind, &fields, active_chain_testnet) {
                                Ok(parsed) => {
                                    let sid = parsed.id.clone();
                                    if let Err(error) = crate::legacy_import::save_source_for_account(&svc, &scope, parsed) {
                                        import_chart.send(LegacyImportEvent::Fail { error, address_walk_available: false });
                                        return;
                                    }
                                    import_chart.send(LegacyImportEvent::Submit);
                                    import_chart.send(LegacyImportEvent::Saved { source_id: sid.clone() });
                                    spawn(async move {
                                        let res = tokio::task::spawn_blocking(move || {
                                            crate::legacy_import::scan_source_on_chain(&svc, &scope, &sid)
                                        })
                                        .await;
                                        match res {
                                            Ok(Ok(_)) => import_chart.send(LegacyImportEvent::Scanned),
                                            Ok(Err(error)) => import_chart.send(LegacyImportEvent::Fail {
                                                error,
                                                address_walk_available: false,
                                            }),
                                            Err(e) => import_chart.send(LegacyImportEvent::Fail {
                                                error: format!("Scan task failed: {e}"),
                                                address_walk_available: false,
                                            }),
                                        }
                                    });
                                }
                                Err(error) => {
                                    import_chart.send(LegacyImportEvent::Submit);
                                    import_chart.send(LegacyImportEvent::Fail {
                                        error,
                                        address_walk_available: false,
                                    });
                                }
                            }
                        }},
                        on_back: move |_| import_chart.send(LegacyImportEvent::Back),
                    }
                }
            };
        }
    }

    if let LegacyImportState::Source(sub) = import_state {
        let source_id = import_ctx.source_id.clone().unwrap_or_default();
        let stored = services.as_ref().and_then(|s| crate::legacy_import::get_source_for_active(s, &source_id));
        let src = stored
            .as_ref()
            .map(|s| s.to_view())
            .unwrap_or_else(|| ImportedSourceView {
                id: source_id.clone(),
                kind: picked_kind.unwrap_or(ImportSourceKind::Phrase),
                label: if source_id.is_empty() { "Imported wallet".to_string() } else { source_id.clone() },
                handle: None,
                cash_sats: 0,
                item_count: 0,
                has_scan: false,
                scan_complete: false,
                last_sweep_summary: None,
            });
        let sweep_txid = stored.as_ref().and_then(|s| s.last_sweep_txid.clone());
        if sub == LegacyImportSourceState::Browsing {
            let items = stored.as_ref().map(|s| s.browser_items()).unwrap_or_default();
            let sid_items = source_id.clone();
            let svc_items = services.clone();
            let dest_items = active_dest_addr.clone();
            return rsx! {
                ImportItemBrowser {
                    source_label: src.label,
                    items,
                    on_import_items: Some(EventHandler::new(move |outpoints: Vec<String>| {
                        let (Some(svc), Some(dest)) = (svc_items.clone(), dest_items.clone()) else {
                            import_chart.send(LegacyImportEvent::Fail {
                                error: "Unlock your wallet before sweeping 1-sat items.".into(),
                                address_walk_available: false,
                            });
                            return;
                        };
                        let Some(summary) = svc.current_session_summary() else {
                            import_chart.send(LegacyImportEvent::Fail {
                                error: "Unlock your wallet before sweeping 1-sat items.".into(),
                                address_walk_available: false,
                            });
                            return;
                        };
                        let scope = crate::legacy_import::AccountScope::from_summary(&summary);
                        let sid = sid_items.clone();
                        // LegacyImportMachine only enters Sweeping via Viewing -> Reviewing -> Sweeping.
                        import_chart.send(LegacyImportEvent::Back);
                        import_chart.send(LegacyImportEvent::Review);
                        import_chart.send(LegacyImportEvent::Confirm);
                        let stop_flag = reset_sweep_stop_flag();
                        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                        let handle = tokio::task::spawn_blocking(move || {
                            let sel = if outpoints.is_empty() { None } else { Some(outpoints.as_slice()) };
                            crate::legacy_import::sweep_source_items_with_progress(
                                &svc,
                                &scope,
                                &sid,
                                sel,
                                &dest,
                                Some(stop_flag.as_ref()),
                                |p| { let _ = tx.send(p); },
                            )
                        });
                        spawn(async move {
                            while let Some(p) = rx.recv().await {
                                import_chart.send(LegacyImportEvent::Progress {
                                    message: p.message,
                                    percent: p.percent,
                                });
                            }
                            let res = handle.await;
                            match res {
                                Ok(Ok(_outcome)) => {
                                    let next = *sources_rev.read() + 1;
                                    sources_rev.set(next);
                                    import_chart.send(LegacyImportEvent::Swept);
                                }
                                Ok(Err(error)) => {
                                    let next = *sources_rev.read() + 1;
                                    sources_rev.set(next);
                                    import_chart.send(LegacyImportEvent::Fail {
                                        error,
                                        address_walk_available: false,
                                    });
                                }
                                Err(e) => import_chart.send(LegacyImportEvent::Fail {
                                    error: format!("Item sweep task failed: {e}"),
                                    address_walk_available: false,
                                }),
                            }
                        });
                    })),
                    on_back: move |_| import_chart.send(LegacyImportEvent::Back),
                }
            };
        }
        let busy = matches!(sub, LegacyImportSourceState::Scanning | LegacyImportSourceState::Sweeping);
        let reviewing_sweep = sub == LegacyImportSourceState::Reviewing;
        let confirming_remove = sub == LegacyImportSourceState::ConfirmingRemove;
        let removing = sub == LegacyImportSourceState::Removing;
        let sid_rescan = source_id.clone();
        let sid_sweep = source_id.clone();
        let sid_remove = source_id.clone();
        return rsx! {
            ImportSourceView {
                source: src,
                busy,
                reviewing_sweep,
                sweep_destination: active_dest_addr.clone(),
                confirming_remove,
                removing,
                error: import_ctx.error.clone(),
                progress: import_ctx.progress.clone(),
                percent: import_ctx.percent,
                sweep_txid,
                on_pause: (sub == LegacyImportSourceState::Sweeping).then(|| {
                    EventHandler::new(move |_| {
                        request_sweep_pause();
                        import_chart.send(LegacyImportEvent::Pause);
                    })
                }),
                on_rescan: {
                    let svc_rescan = services.clone();
                    move |_| {
                    let Some(svc) = svc_rescan.clone() else { return; };
                    let Some(summary) = svc.current_session_summary() else { return; };
                    let scope = crate::legacy_import::AccountScope::from_summary(&summary);
                    let sid = sid_rescan.clone();
                    import_chart.send(LegacyImportEvent::Rescan);
                    spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            crate::legacy_import::scan_source_on_chain(&svc, &scope, &sid)
                        })
                        .await;
                        match res {
                            Ok(Ok(_)) => {
                                let next = *sources_rev.read() + 1;
                                sources_rev.set(next);
                                import_chart.send(LegacyImportEvent::Scanned);
                            }
                            Ok(Err(error)) => import_chart.send(LegacyImportEvent::Fail {
                                error,
                                address_walk_available: false,
                            }),
                            Err(e) => import_chart.send(LegacyImportEvent::Fail {
                                error: format!("Scan task failed: {e}"),
                                address_walk_available: false,
                            }),
                        }
                    });
                }},
                on_sweep_coins: move |_| {
                    // Enter Reviewing confirmation step; never auto-confirm irreversible sweep (`HC-S35-03`).
                    import_chart.send(LegacyImportEvent::Review);
                },
                on_cancel_sweep: move |_| import_chart.send(LegacyImportEvent::Back),
                on_confirm_sweep: {
                    let svc_sweep = services.clone();
                    move |_| {
                    if import_chart.peek_snapshot().value
                        != LegacyImportState::Source(LegacyImportSourceState::Reviewing)
                    {
                        return;
                    }
                    let (Some(svc), Some(dest)) = (svc_sweep.clone(), active_dest_addr.clone()) else {
                        import_chart.send(LegacyImportEvent::Fail {
                            error: "Unlock your wallet before sweeping legacy coins.".into(),
                            address_walk_available: false,
                        });
                        return;
                    };
                    let Some(summary) = svc.current_session_summary() else {
                        import_chart.send(LegacyImportEvent::Fail {
                            error: "Unlock your wallet before sweeping legacy coins.".into(),
                            address_walk_available: false,
                        });
                        return;
                    };
                    let scope = crate::legacy_import::AccountScope::from_summary(&summary);
                    let sid = sid_sweep.clone();
                    import_chart.send(LegacyImportEvent::Confirm);
                    if import_chart.peek_snapshot().value
                        != LegacyImportState::Source(LegacyImportSourceState::Sweeping)
                    {
                        return;
                    }
                    spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            crate::legacy_import::sweep_source_coins(&svc, &scope, &sid, &dest)
                        })
                        .await;
                        match res {
                            Ok(Ok(_)) => {
                                let next = *sources_rev.read() + 1;
                                sources_rev.set(next);
                                import_chart.send(LegacyImportEvent::Swept);
                            }
                            Ok(Err(error)) => {
                                let next = *sources_rev.read() + 1;
                                sources_rev.set(next);
                                import_chart.send(LegacyImportEvent::Fail {
                                    error,
                                    address_walk_available: false,
                                });
                            }
                            Err(e) => import_chart.send(LegacyImportEvent::Fail {
                                error: format!("Sweep task failed: {e}"),
                                address_walk_available: false,
                            }),
                        }
                    });
                }},
                on_remove: move |_| import_chart.send(LegacyImportEvent::Remove),
                on_cancel_remove: move |_| import_chart.send(LegacyImportEvent::Back),
                on_confirm_remove: {
                    let svc_rm = services.clone();
                    move |_| {
                        if import_chart.peek_snapshot().value
                            != LegacyImportState::Source(LegacyImportSourceState::ConfirmingRemove)
                        {
                            return;
                        }
                        let Some(svc) = svc_rm.clone() else { return; };
                        let Some(summary) = svc.current_session_summary() else { return; };
                        let scope = crate::legacy_import::AccountScope::from_summary(&summary);
                        let sid = sid_remove.clone();
                        import_chart.send(LegacyImportEvent::Confirm);
                        if import_chart.peek_snapshot().value
                            != LegacyImportState::Source(LegacyImportSourceState::Removing)
                        {
                            return;
                        }
                        match crate::legacy_import::remove_source_for_account(&svc, &scope, &sid) {
                            Ok(_) => {
                                let next = *sources_rev.read() + 1;
                                sources_rev.set(next);
                                import_chart.send(LegacyImportEvent::Removed);
                            }
                            Err(error) => import_chart.send(LegacyImportEvent::Fail {
                                error,
                                address_walk_available: false,
                            }),
                        }
                    }
                },
                on_open_items: move |_| import_chart.send(LegacyImportEvent::Browse),
                on_back: move |_| import_chart.send(LegacyImportEvent::Back),
            }
        };
    }

    if matches!(import_state, LegacyImportState::AwaitingImport(_)) {
        let progress_msg = import_ctx
            .progress
            .clone()
            .unwrap_or_else(|| "Waiting for your browser…".to_string());
        return rsx! {
            div { class: "nav-section-body settings-detail settings-scroll", "data-aeon-scope": "legacy-import", "data-aeon-state": "{state_attr}",
                div { class: "status-banner", "data-tone": "info",
                    strong { "Continue in your browser" }
                    p { class: "settings-row-desc",
                        "Sign in, then choose Import wallet. Return here to review the scan before moving funds."
                    }
                    p { class: "settings-hint", role: "status", "{progress_msg}" }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click(); let _ = crate::platform::open_external_url(MIGRATE_LOGIN_URL); },                            button::Label { "Open sign-in again" }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click(); import_chart.send(LegacyImportEvent::Back) },
                            button::Label { "Back to imports" }
                        }
                    }
                }
            }
        };
    }

    let saved_sources = services.as_ref().map(|s| crate::legacy_import::list_sources_for_active(s)).unwrap_or_default();
    let is_picking = matches!(import_state, LegacyImportState::Picking);
    let show_saved_list = !is_picking && !saved_sources.is_empty();
    let show_kind_picker = is_picking || saved_sources.is_empty();
    rsx! {
        div { class: "nav-section-body settings-detail settings-scroll", "data-aeon-scope": "legacy-import", "data-aeon-state": "{state_attr}",
            if show_saved_list {
                SettingsSection { title: "Imported wallets".to_string(), part: Some("sources".to_string()),
                    ul { class: "settings-list",
                        for saved in saved_sources {
                            {
                                let sid = saved.id.clone();
                                let kind = saved.kind;
                                let label = match saved.handle.as_deref() {
                                    Some(h) if !h.is_empty() && !saved.label.contains(h) => format!("{} (${h})", saved.label),
                                    _ => saved.label.clone(),
                                };
                                let detail = source_row_summary(&saved);
                                rsx! {
                                    li { key: "{sid}", class: "settings-nav-item",
                                        button {
                                            r#type: "button",
                                            class: "settings-nav-row",
                                            "data-aeon-scope": "listRow",
                                            "data-aeon-part": "root",
                                            onclick: move |_| { crate::sound::click();
                                                import_chart.send(LegacyImportEvent::Open { source_id: sid.clone() });
                                            },
                                            span { "aria-hidden": "true", "data-aeon-scope": "listRow", "data-aeon-part": "leading",
                                                ImportSourceIcon { kind }
                                            }
                                            aeon_ui::list_row::Label { "{label}" }
                                            aeon_ui::list_row::Description { "{detail}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "actions",
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| { crate::sound::click(); import_chart.send(LegacyImportEvent::Add) },
                        button::Label { "Add another wallet" }
                    }
                }
            }
            if show_kind_picker {
                SettingsSection { title: "From a wallet".to_string(), part: Some("kinds".to_string()),
                    ul { class: "settings-list",
                        for kind in [ImportSourceKind::HandCash, ImportSourceKind::Twetch, ImportSourceKind::Yours] {
                            li { key: "{kind.as_str()}", class: "settings-nav-item",
                                button {
                                    r#type: "button",
                                    class: "settings-nav-row",
                                    "data-aeon-scope": "listRow",
                                    "data-aeon-part": "root",
                                    onclick: move |_| { crate::sound::click(); import_chart.send(LegacyImportEvent::Pick { kind: kind.as_str().to_string() }) },
                                    span { "aria-hidden": "true", "data-aeon-scope": "listRow", "data-aeon-part": "leading",
                                        ImportSourceIcon { kind }
                                    }
                                    aeon_ui::list_row::Label { "{kind.label()}" }
                                    aeon_ui::list_row::Description { "{kind.hint()}" }
                                }
                            }
                        }
                    }
                }
                SettingsSection { title: "From a phrase or key".to_string(), part: Some("kinds".to_string()),
                    ul { class: "settings-list",
                        for kind in [ImportSourceKind::Phrase, ImportSourceKind::Wif] {
                            li { key: "{kind.as_str()}", class: "settings-nav-item",
                                button {
                                    r#type: "button",
                                    class: "settings-nav-row",
                                    "data-aeon-scope": "listRow",
                                    "data-aeon-part": "root",
                                    onclick: move |_| { crate::sound::click(); import_chart.send(LegacyImportEvent::Pick { kind: kind.as_str().to_string() }) },
                                    span { "aria-hidden": "true", "data-aeon-scope": "listRow", "data-aeon-part": "leading",
                                        ImportSourceIcon { kind }
                                    }
                                    aeon_ui::list_row::Label { "{kind.label()}" }
                                    aeon_ui::list_row::Description { "{kind.hint()}" }
                                }
                            }
                        }
                    }
                }
                if is_picking {
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click(); import_chart.send(LegacyImportEvent::Back) },
                            button::Label { "Back" }
                        }
                    }
                }
            }
            if crate::platform::IS_DESKTOP {
                div { class: "actions",
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        onclick: move |_| { crate::sound::click();
                            import_chart.send(LegacyImportEvent::SignIn { now_ms: crate::state::now_ms().max(0) as u64 });
                            if let Err(error) = crate::platform::open_external_url(MIGRATE_LOGIN_URL) {
                                import_chart.send(LegacyImportEvent::Fail { error, address_walk_available: false });
                            }
                        },
                        button::Label { "Sign in to your old HandCash wallet" }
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
    fn handcash_import_requires_two_keys_or_combined_export() {
        let one = SecretFields { primary: "xprv111".into(), ..Default::default() };
        assert!(!secret_fields_ready(ImportSourceKind::HandCash, &one));
        let combined = SecretFields { primary: "xprv111\nxprv222".into(), ..Default::default() };
        assert!(secret_fields_ready(ImportSourceKind::HandCash, &combined));
        let split = SecretFields { primary: "xprv111".into(), secondary: "xprv222".into(), ..Default::default() };
        assert!(secret_fields_ready(ImportSourceKind::HandCash, &split));
        assert!(secret_fields_ready(ImportSourceKind::Phrase, &one));
    }
}
