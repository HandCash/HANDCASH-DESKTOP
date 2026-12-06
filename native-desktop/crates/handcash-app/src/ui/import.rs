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
use handcash_machines::import_item_browser::{ImportItemBrowserInput, ImportItemBrowserMachine};
use handcash_machines::legacy_import::{
    LegacyImportEvent, LegacyImportMachine, LegacyImportSourceState, LegacyImportState,
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImportSourceKind {
    HandCash,
    Twetch,
    Yours,
    Phrase,
    Wif,
}

impl ImportSourceKind {
    pub const ALL: &'static [Self] = &[
        Self::HandCash,
        Self::Twetch,
        Self::Yours,
        Self::Phrase,
        Self::Wif,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HandCash => "handcash",
            Self::Twetch => "twetch",
            Self::Yours => "yours",
            Self::Phrase => "phrase",
            Self::Wif => "wif",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::HandCash => "HandCash (legacy)",
            Self::Twetch => "Twetch",
            Self::Yours => "Yours Wallet",
            Self::Phrase => "Recovery phrase",
            Self::Wif => "Private keys (WIF)",
        }
    }

    pub const fn hint(self) -> &'static str {
        match self {
            Self::HandCash => "Two xprv keys exported from a legacy HandCash account",
            Self::Twetch => "12-word recovery phrase from Twetch",
            Self::Yours => "Backup JSON exported from Yours Wallet",
            Self::Phrase => "12- or 24-word BIP39 recovery phrase",
            Self::Wif => "One or more WIF private keys",
        }
    }

    pub const fn is_wallet_brand(self) -> bool {
        matches!(self, Self::HandCash | Self::Twetch | Self::Yours)
    }
}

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

/// Fields submitted by `ImportSecretForm`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretFields {
    pub primary: String,
    pub secondary: String,
    pub passphrase: String,
    pub label: String,
}

pub fn secret_fields_ready(kind: ImportSourceKind, fields: &SecretFields) -> bool {
    if fields.primary.trim().is_empty() {
        return false;
    }
    if kind == ImportSourceKind::HandCash {
        let has_second = !fields.secondary.trim().is_empty();
        let has_two_xprvs = fields.primary.matches("xprv").count() >= 2;
        return has_second || has_two_xprvs;
    }
    true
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
    let mut primary = use_signal(String::new);
    let mut secondary = use_signal(String::new);
    let mut passphrase = use_signal(String::new);
    let mut label = use_signal(String::new);

    let fields = SecretFields {
        primary: primary.read().clone(),
        secondary: secondary.read().clone(),
        passphrase: passphrase.read().clone(),
        label: label.read().clone(),
    };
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
                        value: "{primary}",
                        placeholder: "xprv… — or paste the whole export here",
                        disabled: saving,
                        oninput: move |e| primary.set(e.value()),
                    }
                }
                field::Root { class: "field",
                    field::Label { r#for: "import-hc-second", "Second key" }
                    textarea {
                        id: "import-hc-second",
                        class: "input mono",
                        rows: 3,
                        value: "{secondary}",
                        placeholder: "xprv…",
                        disabled: saving,
                        oninput: move |e| secondary.set(e.value()),
                    }
                }
            } else if matches!(kind, ImportSourceKind::Phrase | ImportSourceKind::Twetch) {
                field::Root { class: "field",
                    field::Label { r#for: "import-phrase-words", "Recovery phrase" }
                    textarea {
                        id: "import-phrase-words",
                        class: "input mono",
                        rows: 3,
                        value: "{primary}",
                        placeholder: "twelve words separated by spaces",
                        disabled: saving,
                        oninput: move |e| primary.set(e.value()),
                    }
                }
                if kind == ImportSourceKind::Phrase {
                    field::Root { class: "field",
                        field::Label { r#for: "import-phrase-passphrase", "BIP39 passphrase (optional)" }
                        input {
                            id: "import-phrase-passphrase",
                            class: "input",
                            r#type: "password",
                            value: "{passphrase}",
                            disabled: saving,
                            oninput: move |e| passphrase.set(e.value()),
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
                        value: "{primary}",
                        placeholder: "{{\"mnemonic\": \"…\", \"payPk\": \"…\", \"ordPk\": \"…\"}}",
                        disabled: saving,
                        oninput: move |e| primary.set(e.value()),
                    }
                }
            } else {
                field::Root { class: "field",
                    field::Label { r#for: "import-wif", "Private keys" }
                    textarea {
                        id: "import-wif",
                        class: "input mono",
                        rows: 3,
                        value: "{primary}",
                        placeholder: "K… / L… / 5… — one per line",
                        disabled: saving,
                        oninput: move |e| primary.set(e.value()),
                    }
                }
            }
            field::Root { class: "field",
                field::Label { r#for: "import-label", "Name (optional)" }
                input {
                    id: "import-label",
                    class: "input",
                    value: "{label}",
                    placeholder: kind.label(),
                    disabled: saving,
                    oninput: move |e| label.set(e.value()),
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
                    onclick: move |_| on_submit.call(submit_fields.clone()),
                    button::Label { if saving { "Saving…" } else { "Save and scan" } }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    disabled: saving,
                    onclick: move |_| on_back.call(()),
                    button::Label { "Back" }
                }
            }
        }
    }
}

/// Item entry shown in `ImportItemBrowser`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportBrowserItem {
    pub outpoint: String,
    pub name: String,
    pub shelf_label: String,
}

/// 1:1 port of `src/components/import/ImportItemBrowser.tsx`.
#[component]
pub fn ImportItemBrowser(
    source_label: String,
    items: Vec<ImportBrowserItem>,
    on_back: EventHandler<()>,
) -> Element {
    let browser_chart = use_aeon_machine_with::<ImportItemBrowserMachine>(ImportItemBrowserInput {
        source_id: source_label.clone(),
    });
    let _ = browser_chart.state();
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
    rsx! {
        div {
            class: "nav-child-panel import-item-browser",
            "data-aeon-scope": "import-item-browser",
            "data-aeon-state": "ready",
            div { class: "connected-panel-head",
                h3 { "{source_label}" }
                span { class: "settings-row-desc", "{filtered.len()} items" }
            }
            div { class: "root-search friends-search", role: "search",
                SearchField {
                    id: "import-item-search".to_string(),
                    label: "Search items".to_string(),
                    placeholder: Some("Name, app or id".to_string()),
                    value: query.read().clone(),
                    on_value_change: move |next| query.set(next),
                }
            }
            if filtered.is_empty() {
                div { class: "friends-empty",
                    strong { if q.is_empty() { "No items left." } else { "No items found" } }
                    if !q.is_empty() {
                        span { "Try another name, app, or id." }
                    }
                }
            } else {
                ul { class: "connected-app-list", "data-aeon-part": "items",
                    for item in filtered {
                        li { key: "{item.outpoint}", class: "connected-app-row",
                            strong { "{item.name}" }
                            span { class: "settings-row-desc", "{item.shelf_label}" }
                        }
                    }
                }
            }
            div { class: "actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    button::Label { "Import selected" }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    onclick: move |_| on_back.call(()),
                    button::Label { "Back" }
                }
            }
        }
    }
}

/// Summary of one saved legacy import source for `ImportSourceView`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedSourceView {
    pub id: String,
    pub kind: ImportSourceKind,
    pub label: String,
    pub cash_sats: u64,
    pub item_count: usize,
    pub scan_complete: bool,
}

/// 1:1 port of `src/components/import/ImportSourceView.tsx`.
#[component]
pub fn ImportSourceView(
    source: ImportedSourceView,
    #[props(default)] busy: bool,
    #[props(default)] error: Option<String>,
    #[props(default)] sweep_txid: Option<String>,
    #[props(default)] on_sweep_coins: Option<EventHandler<()>>,
    #[props(default)] on_rescan: Option<EventHandler<()>>,
    on_open_items: EventHandler<()>,
    on_back: EventHandler<()>,
) -> Element {
    rsx! {
        div {
            class: "nav-child-panel import-source-view",
            "data-aeon-scope": "import-source",
            "data-aeon-state": "viewing",
            header { class: "import-source-head", "data-aeon-part": "head",
                ImportSourceIcon { kind: source.kind, size: "lg".to_string() }
                div {
                    h3 { "{source.label}" }
                    p { class: "settings-row-desc", "{source.kind.label()}" }
                }
            }
            dl { class: "wallet-details",
                div { class: "wallet-detail",
                    span { "Coins" }
                    span { class: "wallet-detail-value mono", "{source.cash_sats} sats" }
                }
                div { class: "wallet-detail",
                    span { "Items" }
                    span { class: "wallet-detail-value", "{source.item_count}" }
                }
            }
            div { class: "actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    disabled: busy || source.cash_sats == 0,
                    onclick: move |_| { if let Some(cb) = on_sweep_coins { cb.call(()); } },
                    button::Label { if busy { "Sweeping..." } else { "Import coins" } }
                }
                if let Some(cb) = on_rescan {
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        disabled: busy,
                        onclick: move |_| cb.call(()),
                        button::Label { "Rescan" }
                    }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    disabled: source.item_count == 0,
                    onclick: move |_| on_open_items.call(()),
                    button::Label { "Browse items" }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    onclick: move |_| on_back.call(()),
                    button::Label { "Back" }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/import/ImportPanel.tsx`.
#[component]
pub fn ImportPanel() -> Element {
    let import_chart = use_aeon_machine::<LegacyImportMachine>();
    use_hook(move || {
        import_chart.send(LegacyImportEvent::Loaded);
        import_chart.send(LegacyImportEvent::Add);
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
                cash_sats: 0,
                item_count: 0,
                scan_complete: false,
            });
        let items = stored.as_ref().map(|s| s.browser_items()).unwrap_or_default();
        let sweep_txid = stored.as_ref().and_then(|s| s.last_sweep_txid.clone());
        if sub == LegacyImportSourceState::Browsing {
            return rsx! {
                ImportItemBrowser {
                    source_label: src.label,
                    items,
                    on_back: move |_| import_chart.send(LegacyImportEvent::Back),
                }
            };
        }
        let busy = matches!(sub, LegacyImportSourceState::Scanning | LegacyImportSourceState::Sweeping);
        let sid_rescan = source_id.clone();
        let sid_sweep = source_id.clone();
        return rsx! {
            ImportSourceView {
                source: src,
                busy,
                error: import_ctx.error.clone(),
                sweep_txid,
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
                }},
                on_sweep_coins: {
                    let svc_sweep = services.clone();
                    move |_| {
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
                    import_chart.send(LegacyImportEvent::Review);
                    import_chart.send(LegacyImportEvent::Confirm);
                    spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            crate::legacy_import::sweep_source_coins(&svc, &scope, &sid, &dest)
                        })
                        .await;
                        match res {
                            Ok(Ok(_)) => import_chart.send(LegacyImportEvent::Swept),
                            Ok(Err(error)) => import_chart.send(LegacyImportEvent::Fail {
                                error,
                                address_walk_available: false,
                            }),
                            Err(e) => import_chart.send(LegacyImportEvent::Fail {
                                error: format!("Sweep task failed: {e}"),
                                address_walk_available: false,
                            }),
                        }
                    });
                }},
                on_open_items: move |_| import_chart.send(LegacyImportEvent::Browse),
                on_back: move |_| import_chart.send(LegacyImportEvent::Back),
            }
        };
    }

    let saved_sources = services.as_ref().map(|s| crate::legacy_import::list_sources_for_active(s)).unwrap_or_default();
    let readiness_diag = services.as_ref().and_then(|svc| {
        let profile = svc.current_session_summary()?;
        let snap = svc.read_snapshot();
        Some(crate::support::collect_local_diagnostics(svc, &profile, &snap))
    });
    rsx! {
        div { class: "nav-child-panel", "data-aeon-scope": "legacy-import", "data-aeon-state": "{state_attr}",
            if let Some(ref diag) = readiness_diag {
                SettingsSection { title: "Migration readiness".to_string(), part: Some("readiness".to_string()),
                    dl { class: "wallet-details",
                        div { class: "wallet-detail",
                            span { "BRC-100 bridge" }
                            span { class: "wallet-detail-value", if diag.bridge_online { "Online" } else { "Offline" } }
                        }
                        div { class: "wallet-detail",
                            span { "Account holding (BRC-249)" }
                            span { class: "wallet-detail-value", if diag.held_here { "Held here" } else { "On another device (read-only)" } }
                        }
                        div { class: "wallet-detail",
                            span { "Pending BRC-100 prompts" }
                            span { class: "wallet-detail-value", "{diag.pending_brc100.total_count()}" }
                        }
                        div { class: "wallet-detail",
                            span { "Spendable / Pending change" }
                            span { class: "wallet-detail-value mono", "{diag.spendable_sats} / {diag.pending_change_sats} sats" }
                        }
                        div { class: "wallet-detail",
                            span { "Custody / BRC-39 History backup" }
                            span { class: "wallet-detail-value",
                                if diag.custody_backup_confirmed && diag.history_backup_confirmed {
                                    "Both confirmed"
                                } else if diag.custody_backup_confirmed {
                                    "Custody ok · History backup needed"
                                } else if diag.history_backup_confirmed {
                                    "Custody backup needed · History ok"
                                } else {
                                    "Back up Custody & History after migrating"
                                }
                            }
                        }
                    }
                    p { class: "settings-row-desc",
                        "Migrated 1Sat items verify full BRC-150 provenance before being marked proven. If a transfer arrived without remittance, use Settings → Recover from transaction with its 64-char txid."
                    }
                }
            }
            if !saved_sources.is_empty() {
                SettingsSection { title: "Imported wallets".to_string(), part: Some("sources".to_string()),
                    ul { class: "settings-list",
                        for saved in saved_sources {
                            {
                                let sid = saved.id.clone();
                                let kind = saved.kind;
                                let label = saved.label.clone();
                                let detail = if saved.scan_complete {
                                    format!("{} sats · {} items", saved.cash_sats(), saved.item_utxos.len())
                                } else {
                                    "Ready to scan and sweep".to_string()
                                };
                                rsx! {
                                    li { key: "{sid}",
                                        button {
                                            r#type: "button",
                                            class: "settings-row",
                                            onclick: move |_| {
                                                import_chart.send(LegacyImportEvent::Back);
                                                import_chart.send(LegacyImportEvent::Open { source_id: sid.clone() });
                                            },
                                            ImportSourceIcon { kind }
                                            div { class: "settings-row-copy",
                                                strong { "{label}" }
                                                span { class: "settings-row-desc", "{detail}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            SettingsSection { title: "From a wallet".to_string(), part: Some("kinds".to_string()),
                ul { class: "settings-list",
                    for kind in [ImportSourceKind::HandCash, ImportSourceKind::Twetch, ImportSourceKind::Yours] {
                        li { key: "{kind.as_str()}",
                            button {
                                r#type: "button",
                                class: "settings-row",
                                onclick: move |_| import_chart.send(LegacyImportEvent::Pick { kind: kind.as_str().to_string() }),
                                ImportSourceIcon { kind }
                                div { class: "settings-row-copy",
                                    strong { "{kind.label()}" }
                                    span { class: "settings-row-desc", "{kind.hint()}" }
                                }
                            }
                        }
                    }
                }
            }
            SettingsSection { title: "From a phrase or key".to_string(), part: Some("kinds".to_string()),
                ul { class: "settings-list",
                    for kind in [ImportSourceKind::Phrase, ImportSourceKind::Wif] {
                        li { key: "{kind.as_str()}",
                            button {
                                r#type: "button",
                                class: "settings-row",
                                onclick: move |_| import_chart.send(LegacyImportEvent::Pick { kind: kind.as_str().to_string() }),
                                ImportSourceIcon { kind }
                                div { class: "settings-row-copy",
                                    strong { "{kind.label()}" }
                                    span { class: "settings-row-desc", "{kind.hint()}" }
                                }
                            }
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
