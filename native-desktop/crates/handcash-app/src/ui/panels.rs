// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of the HandCash Desktop navigation panels:
//! `SendPanel`, `ReceivePanel`, `RecentActivity` / `TransactionsPanel`,
//! `ConnectedAppsPanel`, `InventoryPanel`, `FriendsPanel`, `IdentityPanel`, `SettingsPanel`.

use crate::health::{dependency_health_alert, DependencyHealthSnapshot, HealthAlert};
use crate::icons::{
    ActivityIcon, AppsIcon, ArcUsdGlyphIcon, BlockIcon, CheckIcon, CodeIcon, CoinGlyphIcon,
    CopyIcon, DarkModeIcon, DevicesIcon, DownloadIcon, EncryptIcon, ExpandMoreIcon, FileIcon,
    FingerprintIcon, GlobeIcon, InfoIcon, LaunchIcon, LightModeIcon, LockIcon, LtcGlyphIcon, MonitorIcon,
    PaletteIcon, RefreshIcon, RepeatIcon, ScanQrIcon, ScreenshotIcon, SystemUpdateIcon,
    TouchAppIcon, VolumeUpIcon, WarningIcon,
};
use crate::machines::{FiatCode, NavChild, SettingSubpage, ToastNotice};
use crate::state::{
    copy_to_clipboard, load_builtin_chart_apps, open_external_url, truncate_mid,
    AcceptedCoins, AppServices, IdentityCardItem, LabFeature, RecoverScan,
    SessionSummary, WalletSnapshot, APP_VERSION,
};
use crate::theme::AppearancePreference;
use crate::ui::auth::{KeySliceList, PasswordField};
use crate::ui::primitives::{ProfileAvatar, ProfileIdenticon};
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with, AeonMachineHandle};
use aeon_ui::{button, list_row};
use base64::Engine as _;
use dioxus::prelude::*;
use handcash_machines::app::{AppEvent, AppMachine};
use handcash_machines::async_action::{AsyncActionEvent, AsyncActionMachine, AsyncActionState};
use handcash_machines::chart_apps::{
    ChartAppsEvent, ChartAppsInput, ChartAppsMachine, ChartAppsState,
};
use handcash_machines::fiat_currency_menu::{
    FiatCurrencyMenuEvent, FiatCurrencyMenuMachine, FiatCurrencyMenuState,
};
use handcash_machines::public_identities::{
    IssuerIdentityField, IssuerIdentityFields, IssuerIdentityImage, PublicIdentitiesEvent,
    PublicIdentitiesMachine, PublicIdentitiesState,
};
use handcash_machines::settings_preferences::{
    AppearancePreference as MachineAppearance, SettingsPreferencePath, SettingsPreferences,
    SettingsPreferencesEvent, SettingsPreferencesMachine,
};
use handcash_machines::wipe::{
    WipeEvent, WipeHistoryGate, WipeHistoryGateKind, WipeMachine,
};
use handcash_primitives::brc140::Brc140IssuedSet;
use std::collections::BTreeSet;
use std::sync::Arc;

/// Split a dense payload into QR frames mirroring `splitQrFrames` (`src/components/AnimatedQr.tsx`).
pub fn split_qr_frames(value: &str, chunk_size: usize) -> Vec<String> {
    let size = chunk_size.max(32);
    if value.len() <= size {
        return vec![value.to_string()];
    }
    let bytes = value.as_bytes();
    let total = bytes.len().div_ceil(size);
    bytes
        .chunks(size)
        .enumerate()
        .map(|(idx, chunk)| {
            let part = String::from_utf8_lossy(chunk);
            format!("HCQR:{}/{}:{part}", idx + 1, total)
        })
        .collect()
}

/// 1:1 port of `src/components/AnimatedQr.tsx`.
#[component]
pub fn AnimatedQr(
    value: String,
    #[props(default = 180)] size: u32,
    #[props(default = "Animated recovery code".to_string())] alt: String,
    #[props(default = 10)] fps: u32,
) -> Element {
    let mut cached_frames = use_signal(|| {
        (
            String::new(),
            0u32,
            Vec::<(String, Option<dioxus::dioxus_core::AttributeValue>)>::new(),
        )
    });
    if cached_frames.peek().0 != value || cached_frames.peek().1 != size {
        let built = split_qr_frames(&value, 220)
            .into_iter()
            .map(|frame_data| {
                if frame_data.is_empty() {
                    (String::new(), None)
                } else {
                    let svg = crate::scan_login::render_qr_svg_data_uri(&frame_data);
                    let pixels = crate::scan_login::render_qr_image_attr(&frame_data, size);
                    (svg, pixels)
                }
            })
            .collect::<Vec<_>>();
        cached_frames.set((value.clone(), size, built));
    }
    let count = cached_frames.read().2.len().max(1);
    let mut frame_idx = use_signal(|| 0usize);
    let hz = fps.clamp(8, 12);
    let frame_count_bg = count;
    use_future(move || async move {
        if frame_count_bg < 2 {
            return;
        }
        let step_ms = (1000 / hz).max(80) as u64;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(step_ms)).await;
            let next = (*frame_idx.read() + 1) % frame_count_bg;
            frame_idx.set(next);
        }
    });
    let cur = (*frame_idx.read()).min(count - 1);
    let (qr_src, qr_pixels) = cached_frames
        .read()
        .2
        .get(cur)
        .cloned()
        .unwrap_or_default();
    rsx! {
        div { class: "animated-qr", "data-aeon-part": "animated-qr", aria_label: "{alt}",
            if !qr_src.is_empty() {
                img {
                    src: "{qr_src}",
                    "aeon-image": qr_pixels,
                    width: "{size}",
                    height: "{size}",
                    style: "width: {size}px; height: {size}px; display: block;",
                    alt: "{alt}",
                    draggable: "false",
                }
            } else {
                crate::ui::primitives::SkeletonQr { size }
            }
            p { class: "animated-qr-count", aria_live: "polite",
                "{cur + 1} / {count}"
            }
        }
    }
}

/// 1:1 port of `src/components/settings/LabsPanel.tsx`.
#[component]
pub fn LabsPanel() -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut rev = use_signal(|| 0u64);
    let _ = *rev.read();
    rsx! {
        div {
            class: "nav-section-body settings-nav settings-scroll",
            "data-aeon-scope": "labs",
            p { class: "settings-row-desc", "data-aeon-part": "intro",
                "Experimental features; off by default, on this device only."
            }
            ul { class: "settings-list",
                for feature in LabFeature::ALL {
                    {
                        let enabled = services.lab_enabled(feature);
                        let svc_lab = Arc::clone(&services);
                        rsx! {
                            crate::ui::primitives::SettingsControlRow {
                                key: "{feature.key()}",
                                label: feature.title().to_string(),
                                description: Some(feature.description().to_string()),
                                button {
                                    r#type: "button",
                                    role: "switch",
                                    aria_checked: if enabled { "true" } else { "false" },
                                    aria_label: "{feature.title()}",
                                    class: "settings-icon-toggle-btn",
                                    "data-aeon-part": "lab-switch",
                                    "data-aeon-state": if enabled { "on" } else { "off" },
                                    "data-selected": if enabled { Some("") } else { None },
                                    onclick: move |_| { crate::sound::click();
                                        svc_lab.set_lab_enabled(feature, !enabled);
                                        let next = *rev.read() + 1;
                                        rev.set(next);
                                    },
                                    if enabled { "On" } else { "Off" }
                                }
                            }
                            if feature == LabFeature::Solana {
                                crate::ui::solana::SolanaRpcSetting {}
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/settings/HistoryBackupUrlField.tsx`.
#[component]
pub fn HistoryBackupUrlField(
    #[props(default = "history-backup-url".to_string())] id: String,
    #[props(default = "History host".to_string())] label: String,
    #[props(default = true)] show_actions: bool,
    #[props(default)] current_url: String,
    #[props(default)] on_saved: Option<EventHandler<String>>,
) -> Element {
    let default_host = crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL;
    let mut custom_host = use_signal(|| {
        let t = current_url.trim().trim_end_matches('/');
        !t.is_empty() && t != default_host
    });
    let mut draft = use_signal(|| {
        if current_url.trim().is_empty() {
            default_host.to_string()
        } else {
            current_url.clone()
        }
    });
    let is_custom = *custom_host.read();
    let cur_draft = draft.read().clone();
    rsx! {
        div { class: "settings-form settings-form-compact", "data-aeon-part": "history-url-field",
            ul { class: "settings-list",
                crate::ui::primitives::SettingsControlRow {
                    label: "Custom history host".to_string(),
                    icon: Some(rsx! { crate::icons::CloudUploadIcon { size: 20 } }),
                    description: Some(if is_custom {
                        "Backups go to the URL below".to_string()
                    } else {
                        "Off · backups go to HandCash".to_string()
                    }),
                    button {
                        r#type: "button",
                        role: "switch",
                        aria_checked: if is_custom { "true" } else { "false" },
                        aria_label: "Custom history host",
                        class: "settings-icon-toggle-btn",
                        "data-selected": if is_custom { Some("") } else { None },
                        onclick: move |_| { crate::sound::click();
                            let next = !*custom_host.read();
                            custom_host.set(next);
                            if !next {
                                draft.set(default_host.to_string());
                                if let Some(cb) = on_saved {
                                    cb.call(default_host.to_string());
                                }
                            }
                        },
                        if is_custom { "On" } else { "Off" }
                    }
                }
            }
            if is_custom {
                aeon_ui::field::Root { class: "field",
                    aeon_ui::field::Label { r#for: id.clone(), "{label}" }
                    input {
                        id: "{id}",
                        r#type: "url",
                        "data-aeon-part": "control",
                        placeholder: "{default_host}",
                        value: "{cur_draft}",
                        autocomplete: "off",
                        spellcheck: "false",
                        oninput: move |e| draft.set(e.value()),
                    }
                }
            }
            if show_actions && is_custom {
                div { class: "actions",
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        onclick: move |_| { crate::sound::click();
                            let next = draft.read().trim().to_string();
                            if let Some(cb) = on_saved {
                                cb.call(next);
                            }
                        },
                        button::Label { "Save URL" }
                    }
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| { crate::sound::click();
                            custom_host.set(false);
                            draft.set(default_host.to_string());
                            if let Some(cb) = on_saved {
                                cb.call(default_host.to_string());
                            }
                        },
                        button::Label { "Use HandCash" }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/LogViewerPanel.tsx`.
#[component]
pub fn LogViewerPanel(mut toast: Signal<Option<ToastNotice>>) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut log_rev = use_signal(|| 0u64);
    let mut filter = use_signal(String::new);
    let svc_init = Arc::clone(&services);
    let mut upload_url = use_signal(move || {
        let key = "handcash.logs.uploadUrl";
        if let Some(existing) = svc_init.durable.get(key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
            return existing;
        }
        let mut raw = [0u8; 10];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
        let url = format!(
            "https://handcash.io/services/v1/logs/hc-{}",
            handcash_primitives::encoding::encode_hex(&raw),
        );
        let _ = svc_init.durable.set(key, &url, false);
        url
    });
    let _ = *log_rev.read();
    let payload = services.host_log.read_logs(Some(256 * 1024));
    let raw_text = payload
        .get("text")
        .or_else(|| payload.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or("No log lines yet.")
        .to_string();
    let log_path = payload
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let q = filter.read().trim().to_ascii_lowercase();
    let filtered_text = if q.is_empty() {
        raw_text.clone()
    } else {
        let matched: Vec<&str> = raw_text
            .lines()
            .filter(|line| line.to_ascii_lowercase().contains(&q))
            .collect();
        if matched.is_empty() {
            "No matching lines.".to_string()
        } else {
            matched.join("\n")
        }
    };
    let copy_text = filtered_text.clone();
    let svc_open = Arc::clone(&services);
    let cur_filter = filter.read().clone();
    let cur_upload = upload_url.read().clone();

    rsx! {
        div { class: "nav-section-body settings-scroll log-viewer", "data-aeon-scope": "log-viewer",
            p { class: "settings-hint",
                "Copy lines for support, or open the log folder. Logs are privacy-scrubbed before writing."
            }
            crate::ui::primitives::SettingsSection { title: "Send to support".to_string(), part: "upload",
                div { class: "settings-form settings-form-compact log-viewer-tools",
                    aeon_ui::field::Root { class: "field",
                        aeon_ui::field::Label { r#for: "log-upload-url", "Upload URL" }
                        input {
                            id: "log-upload-url",
                            class: "settings-control-input settings-control-input-block",
                            r#type: "url",
                            "data-aeon-part": "log-upload-url",
                            placeholder: "https://…/v1/logs/hc-…",
                            value: "{cur_upload}",
                            oninput: {
                                let svc_save = Arc::clone(&services);
                                move |e| {
                                    let val = e.value();
                                    let _ = svc_save.durable.set("handcash.logs.uploadUrl", val.trim(), false);
                                    upload_url.set(val);
                                }
                            },
                        }
                        p { class: "field-hint", "Logs are privacy-scrubbed before uploading to the support URL." }
                    }
                    div { class: "actions", "data-aeon-state": if cur_upload.trim().is_empty() { "idle" } else { "ready" },
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            "data-aeon-part": "upload-logs",
                            "data-aeon-state": if cur_upload.trim().is_empty() { "idle" } else { "ready" },
                            disabled: cur_upload.trim().is_empty(),
                            onclick: {
                                let svc_upload = Arc::clone(&services);
                                let target_url = cur_upload.clone();
                                let payload_text = raw_text.clone();
                                move |_| {
                                    let svc_bg = Arc::clone(&svc_upload);
                                    let u = target_url.clone();
                                    let body = payload_text.clone();
                                    spawn(async move {
                                        match crate::native_services::upload_support_logs_guarded(&svc_bg, &u, &body, crate::state::APP_VERSION).await {
                                            Ok(r) => toast.set(Some(ToastNotice {
                                                title: "Logs uploaded".into(),
                                                body: Some(format!("Sent {} scrubbed lines ({} B).", r.lines_sent, r.bytes_sent)),
                                                tone: "success",
                                            })),
                                            Err(e) => toast.set(Some(ToastNotice {
                                                title: "Upload failed".into(),
                                                body: Some(e),
                                                tone: "error",
                                            })),
                                        }
                                    });
                                }
                            },
                            button::Label { "Upload session" }
                        }
                    }
                }
            }
            crate::ui::primitives::SettingsSection { title: "This session".to_string(), part: "session",
                div { class: "settings-form settings-form-compact log-viewer-tools",
                    aeon_ui::field::Root { class: "field",
                        aeon_ui::field::Label { r#for: "log-filter", "Filter" }
                        input {
                            id: "log-filter",
                            "data-aeon-part": "control",
                            placeholder: "cloud-backup, sync, error…",
                            value: "{cur_filter}",
                            autocomplete: "off",
                            spellcheck: "false",
                            oninput: move |e| filter.set(e.value()),
                        }
                    }
                    div { class: "actions log-viewer-actions", "data-aeon-part": "log-actions",
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            "data-aeon-part": "refresh-logs",
                            onclick: move |_| { crate::sound::click();
                                let next = *log_rev.read() + 1;
                                log_rev.set(next);
                            },
                            button::Label { "Refresh" }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| match copy_to_clipboard(&copy_text) {
                                Ok(()) => toast.set(Some(ToastNotice {
                                    title: "Logs copied".into(),
                                    body: None,
                                    tone: "success",
                                })),
                                Err(e) => toast.set(Some(ToastNotice {
                                    title: "Copy failed".into(),
                                    body: Some(e),
                                    tone: "error",
                                })),
                            },
                            button::Label { "Copy" }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            "data-aeon-part": "open-logs",
                            onclick: move |_| { crate::sound::click();
                                let _ = svc_open.host_log.open_logs();
                            },
                            button::Label { "Open folder" }
                        }
                    }
                }
            }
            if !log_path.is_empty() {
                p { class: "settings-log-path mono", title: "{log_path}", "{log_path}" }
            }
            pre { class: "log-viewer-pre", tabindex: "0", aria_label: "Log output", "{filtered_text}" }
        }
    }
}

/// 1:1 port of `src/components/StatechartsPanel.tsx` (list view backed by `handcash_machines::manifest::migrated_charts()`).
#[component]
pub fn StatechartsPanel(profile: SessionSummary, snap: WalletSnapshot) -> Element {
    let charts = handcash_machines::manifest::migrated_charts();
    let rows = [
        ("Session", "ready".to_string()),
        ("Engine", format!("phase {} · gen {}", snap.engine_phase, snap.engine_generation)),
        ("Account", format!("#{} · {} · {}", profile.account_index, profile.chain, profile.derivation)),
        ("BRC-100 bridge", snap.bridge_http_url.clone()),
        ("UTXOs / 1Sat items", format!("{} / {}", snap.balance.spendable_utxo_count, snap.balance.item_count)),
        ("Migrated statecharts", format!("{} / {}", charts.len(), handcash_machines::manifest::TS_MANIFEST_IDS.len())),
    ];
    rsx! {
        div { class: "nav-child-panel statecharts-panel", "data-aeon-scope": "statecharts",
            h3 { "Statecharts" }
            p { class: "settings-row-desc",
                "Live runtime states and executable Aeon statechart catalog ({charts.len()} charts)."
            }
            ul { class: "identity-list",
                for (label, value) in rows {
                    li { key: "{label}", class: "identity-field",
                        span { class: "identity-field-label", "{label}" }
                        strong { class: "mono", "{value}" }
                    }
                }
            }
            ul { class: "identity-list", "data-aeon-part": "catalog",
                for chart in charts {
                    li { key: "{chart.manifest_id}", class: "identity-field",
                        span { class: "identity-field-label mono", "{chart.manifest_id}" }
                        strong { class: "mono", "{chart.top_level_states.join(\" · \")}" }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/ChartAppView.tsx` (state runner view for a verified chart app).
#[component]
pub fn ChartAppView(
    app: crate::state::BuiltinChartApp,
    state_name: String,
    on_transition: EventHandler<String>,
    on_back: EventHandler<()>,
) -> Element {
    let state_obj = app.raw_json.get("states").and_then(|s| s.get(&state_name));
    let copy = state_obj
        .and_then(|s| s.get("description").or_else(|| s.get("meta").and_then(|m| m.get("copy"))))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let transitions: Vec<(String, String)> = state_obj
        .and_then(|s| s.get("on"))
        .and_then(|o| o.as_object())
        .map(|map| {
            map.iter()
                .filter_map(|(evt, target)| {
                    let t = target
                        .as_str()
                        .or_else(|| target.get("target").and_then(|v| v.as_str()))?;
                    Some((evt.clone(), t.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    rsx! {
        div { class: "nav-child-panel chart-app-view", "data-aeon-scope": "chart-app-view", "data-aeon-state": "{state_name}",
            div { class: "connected-panel-head",
                h3 { "{app.name}" }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    onclick: move |_| { crate::sound::click(); on_back.call(()) },
                    button::Label { "Close" }
                }
            }
            p { class: "settings-row-desc", "{app.summary}" }
            div { class: "chart-app-state-card",
                strong { class: "mono", "State: {state_name}" }
                if !copy.is_empty() {
                    p { class: "settings-row-desc", "{copy}" }
                }
                if !transitions.is_empty() {
                    div { class: "actions",
                        for (ev, target) in transitions {
                            {
                                let tgt = target.clone();
                                rsx! {
                                    button::Root {
                                        key: "{ev}-{target}",
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary",
                                        onclick: move |_| { crate::sound::click(); on_transition.call(tgt.clone()) },
                                        button::Label { "{ev} → {target}" }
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

/// 1:1 port of `src/components/ReceivePanel.tsx` with multi-coin derivation & NetworkPicker.
#[component]
pub fn ReceivePanel(
    profile: SessionSummary,
    #[props(default = crate::machines::MarketCoin::Bsv)] initial_coin: crate::machines::MarketCoin,
    #[props(default = AcceptedCoins::All)] accepted_coins: AcceptedCoins,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = try_use_context::<Arc<AppServices>>();
    let solana_enabled = true;
    let peerpay_available = matches!(
        crate::machines::classify_recipient(&format!("peerpay:{}", profile.identity_key)),
        Some(crate::machines::RecipientKind::PeerPay { .. })
    );
    let mut receive_state = use_signal(move || {
        let start_coin = if accepted_coins == AcceptedCoins::All
            && (initial_coin != crate::machines::MarketCoin::Sol || solana_enabled)
        {
            initial_coin
        } else {
            crate::machines::MarketCoin::Bsv
        };
        let default_mode = if peerpay_available {
            "peerpay"
        } else {
            "address"
        };
        (default_mode, start_coin, start_coin.as_str().to_string())
    });
    let (current_mode, raw_coin, raw_asset) = receive_state.read().clone();
    let is_solana_selected = accepted_coins == AcceptedCoins::All
        && solana_enabled
        && crate::solana::is_solana_asset_id(&raw_asset);
    let coin = if accepted_coins == AcceptedCoins::All
        && (raw_coin != crate::machines::MarketCoin::Sol || solana_enabled)
    {
        raw_coin
    } else {
        crate::machines::MarketCoin::Bsv
    };
    let mut picker_opts = crate::ui::swaps::network_options_for(accepted_coins);
    if accepted_coins == AcceptedCoins::All && solana_enabled {
        if let Some(svc) = services.as_ref() {
            picker_opts.extend(crate::solana::network_options(svc, Some(&profile)));
        }
    }
    let is_bsv = coin == crate::machines::MarketCoin::Bsv;
    let effective_mode = if is_bsv && peerpay_available && current_mode == "peerpay" {
        "peerpay"
    } else {
        "address"
    };
    let value = if is_bsv {
        if effective_mode == "peerpay" {
            format!("peerpay:{}", profile.identity_key)
        } else {
            profile.address.clone()
        }
    } else {
        services
            .as_ref()
            .and_then(|svc| svc.derive_account_coin_address(coin).ok())
            .unwrap_or_else(|| profile.address.clone())
    };
    let subtitle = crate::multicoin::coin_receive_subtitle(coin, is_bsv && effective_mode == "peerpay");
    let eta_label = format!(
        "{} · {}",
        crate::multicoin::coin_picker_detail(coin),
        coin.code()
    );
    let qr_src = crate::scan_login::render_qr_svg_data_uri(&value);
    let qr_pixels = crate::scan_login::render_qr_image_attr(&value, 200);
    let val_for_qr = value.clone();
    let val_for_addr = value.clone();
    let val_for_btn = value.clone();
    let copy_label = if is_bsv && effective_mode == "peerpay" {
        "Copy PeerPay"
    } else {
        "Copy address"
    };

    rsx! {
        div {
            class: "nav-child-panel receive-panel",
            "data-aeon-scope": "receive",
            "data-chain": if is_solana_selected { raw_asset.as_str() } else { coin.as_str() },
            if accepted_coins == AcceptedCoins::All {
                crate::ui::swaps::NetworkPicker {
                    label: "Coin".to_string(),
                    value: if is_solana_selected { raw_asset.clone() } else { coin.as_str().to_string() },
                    options: Some(picker_opts),
                    on_change: move |next: String| {
                        if solana_enabled && crate::solana::is_solana_asset_id(&next) {
                            let mut st = receive_state.write();
                            st.1 = crate::machines::MarketCoin::Sol;
                            st.2 = next;
                        } else if let Some(c) = crate::swap_service::parse_swap_asset(&next) {
                            let mut st = receive_state.write();
                            st.1 = c;
                            st.2 = c.as_str().to_string();
                        }
                    },
                }
            }
            if is_solana_selected {
                crate::ui::solana::SolanaReceiveBody {
                    profile: profile.clone(),
                    asset_id: raw_asset.clone(),
                    toast,
                }
            } else {
            div { class: "receive-layout",
                header { class: "receive-panel-intro",
                    h3 { class: "receive-panel-title", "Receive {coin.code()}" }
                }

                div { class: "receive-qr", "data-aeon-part": "media",
                    button {
                        r#type: "button",
                        class: "qr-frame receive-qr-frame",
                        title: "Click to copy",
                        onclick: move |_| match copy_to_clipboard(&val_for_qr) {
                            Ok(()) => toast.set(Some(ToastNotice {
                                title: "Copied".into(),
                                body: Some(format!("{} receive address copied.", coin.code())),
                                tone: "success",
                            })),
                            Err(e) => toast.set(Some(ToastNotice {
                                title: "Copy failed".into(),
                                body: Some(e),
                                tone: "error",
                            })),
                        },
                        img {
                            src: "{qr_src}",
                            "aeon-image": qr_pixels,
                            width: "200",
                            height: "200",
                            style: "width: 100%; height: 100%; display: block;",
                            alt: "Receive {coin.code()} QR code",
                            draggable: "false",
                        }
                    }
                    if is_bsv && peerpay_available {
                        div { class: "receive-mode-toggle", role: "group",
                            button {
                                r#type: "button",
                                class: "receive-mode-opt",
                                "data-active": if effective_mode == "peerpay" { Some("") } else { None },
                                aria_pressed: effective_mode == "peerpay",
                                onclick: move |_| { crate::sound::click(); receive_state.write().0 = "peerpay" },
                                "PeerPay"
                            }
                            button {
                                r#type: "button",
                                class: "receive-mode-opt",
                                "data-active": if effective_mode == "address" { Some("") } else { None },
                                aria_pressed: effective_mode == "address",
                                onclick: move |_| { crate::sound::click(); receive_state.write().0 = "address" },
                                "Address"
                            }
                        }
                    }
                }

                div { class: "receive-side",
                    div { class: "field receive-address-field",
                        label { "{subtitle}" }
                        button {
                            r#type: "button",
                            class: "mono qr-value receive-address",
                            title: "Click to copy",
                            onclick: move |_| match copy_to_clipboard(&val_for_addr) {
                                Ok(()) => toast.set(Some(ToastNotice {
                                    title: "Copied".into(),
                                    body: Some("Copied to clipboard.".into()),
                                    tone: "success",
                                })),
                                Err(e) => toast.set(Some(ToastNotice {
                                    title: "Copy failed".into(),
                                    body: Some(e),
                                    tone: "error",
                                })),
                            },
                            span { class: "receive-address-text", "{value}" }
                        }
                    }
                    p { class: "receive-eta-row", "data-native": "",
                        span { class: "receive-eta-label", "Arrival" }
                        strong { class: "receive-eta-value", "{eta_label}" }
                    }
                }

                div { class: "actions receive-actions",
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        onclick: move |_| match copy_to_clipboard(&val_for_btn) {
                            Ok(()) => toast.set(Some(ToastNotice {
                                title: "Copied".into(),
                                body: Some("Copied to clipboard.".into()),
                                tone: "success",
                            })),
                            Err(e) => toast.set(Some(ToastNotice {
                                title: "Copy failed".into(),
                                body: Some(e),
                                tone: "error",
                            })),
                        },
                        button::Label { "{copy_label}" }
                    }
                }
            }
            }
        }
    }
}

#[component]
pub fn SwapPanel(
    snap: WalletSnapshot,
    #[props(default = crate::machines::MarketCoin::Bsv)] initial_from: crate::machines::MarketCoin,
    #[props(default = FiatCode::Usd)] fiat_code: FiatCode,
    #[props(default)] fx_rates: crate::state::FxRates,
    nav_child: Signal<Option<NavChild>>,
    toast: Signal<Option<ToastNotice>>,
) -> Element {
    rsx! {
        crate::ui::swaps::SwapPanel {
            snap,
            initial_from,
            fiat_code,
            fx_rates,
            nav_child,
            toast,
        }
    }
}

#[component]
pub fn ScanPanel(
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    rsx! {
        div { class: "nav-child-panel",
            crate::ui::devices::QrScanner {
                hint: "Point your camera at a QR code".to_string(),
                on_scan: move |raw: String| {
                    if serde_json::from_str::<crate::scan_login::ScanLoginPayload>(raw.trim()).is_ok() {
                        toast.set(Some(ToastNotice {
                            title: "Unsupported QR code".into(),
                            body: Some(
                                "App sign-in QR codes are no longer supported. Use BRC-100 migration from HandCash web or another HandCash app.".into(),
                            ),
                            tone: "error",
                        }));
                        return;
                    }
                    nav_child.set(Some(NavChild::Send(Some(raw))));
                },
                on_cancel: move |_| nav_child.set(None),
            }
        }
    }
}

/// 1:1 port of `src/components/IdentityCards.tsx`.
#[component]
pub fn IdentityCards(
    cards: Vec<IdentityCardItem>,
    mut toast: Signal<Option<ToastNotice>>,
    #[props(default)] profile: Option<SessionSummary>,
    #[props(default)] on_select_default: Option<EventHandler<String>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut pinned_order = use_signal(|| Option::<Vec<String>>::None);
    let ordered_cards = {
        if let Some(pinned) = pinned_order.read().as_ref() {
            let mut key_cards = Vec::new();
            let mut handle_cards = Vec::new();
            for card in cards {
                if card.kind == "handle" {
                    handle_cards.push(card);
                } else {
                    key_cards.push(card);
                }
            }
            handle_cards.sort_by_key(|c| {
                c.handle
                    .as_deref()
                    .and_then(|h| pinned.iter().position(|p| p.eq_ignore_ascii_case(h)))
                    .unwrap_or(usize::MAX)
            });
            key_cards.extend(handle_cards);
            key_cards
        } else {
            cards
        }
    };
    let current_handle_order: Vec<String> = ordered_cards
        .iter()
        .filter(|c| c.kind == "handle")
        .filter_map(|c| c.handle.clone())
        .collect();
    rsx! {
        div {
            class: "id-deck",
            "data-aeon-scope": "identity-cards",
            aria_label: "Identity cards",
            for c in ordered_cards {
                {
                    let ik_copy = c.identity_key.clone();
                    let handle_opt = c.handle.clone();
                    let is_handle = c.kind == "handle";
                    let is_default = is_handle && c.is_default;
                    let services = services.clone();
                    let profile = profile.clone();
                    let current_handle_order = current_handle_order.clone();
                    let has_ipt = c.ipt_asset_id.is_some();
                    let kind_label = if c.kind == "key" {
                        "KEY"
                    } else if has_ipt {
                        "IPT · BRC-169"
                    } else {
                        "BRC-169"
                    };
                    let own_str = if c.own { "true" } else { "false" };
                    let card_class = if is_default { "id-card is-selected" } else { "id-card" };
                    let aria_selected = if is_handle {
                        Some(if is_default { "true" } else { "false" })
                    } else {
                        None
                    };
                    let data_selected = if is_default { Some("true") } else { None };
                    let card_title = if is_handle {
                        if is_default {
                            format!("Default handle: {}", c.title)
                        } else {
                            format!("Set {} as default handle", c.title)
                        }
                    } else {
                        format!("Copy identity key\n{}", c.identity_key)
                    };
                    rsx! {
                        button {
                            key: "{c.id}",
                            r#type: "button",
                            class: "{card_class}",
                            "data-aeon-part": "card",
                            "data-aeon-state": "{c.kind}",
                            "data-own": "{own_str}",
                            "data-selected": data_selected,
                            aria_selected: aria_selected,
                            title: "{card_title}",
                            onclick: move |_| { crate::sound::click();
                                if is_handle {
                                    if let (Some(ref prof), Some(ref handle)) = (&profile, &handle_opt) {
                                        if pinned_order.read().is_none() {
                                            pinned_order.set(Some(current_handle_order.clone()));
                                        }
                                        match crate::brc100_native::set_default_claimed_handle(&services, prof, handle) {
                                            Ok(selected) => {
                                                toast.set(Some(ToastNotice {
                                                    title: "Default handle updated".into(),
                                                    body: Some(format!("${}", selected.handle)),
                                                    tone: "success",
                                                }));
                                                if let Some(cb) = &on_select_default {
                                                    cb.call(selected.handle);
                                                }
                                            }
                                            Err(err) => {
                                                toast.set(Some(ToastNotice {
                                                    title: "Handle".into(),
                                                    body: Some(err),
                                                    tone: "error",
                                                }));
                                            }
                                        }
                                    }
                                } else if copy_to_clipboard(&ik_copy).is_ok() {
                                    toast.set(Some(ToastNotice {
                                        title: "Copied wallet key".into(),
                                        body: None,
                                        tone: "success",
                                    }));
                                }
                            },
                            span { class: "id-card-top",
                                span { class: "id-card-title", "{c.title}" }
                                span { class: "id-card-kind", "{kind_label}" }
                            }
                            span { class: "id-card-chip", "aria-hidden": "true" }
                            span {
                                class: "id-card-number mono",
                                for (r, row) in c.groups.chunks(4).enumerate() {
                                    span {
                                        key: "{r}",
                                        class: "id-card-number-row",
                                        for (i, g) in row.iter().enumerate() {
                                            span { key: "{i}", "{g}" }
                                        }
                                    }
                                }
                            }
                            span { class: "id-card-bottom",
                                span { class: "id-card-holder", "{c.holder}" }
                                if is_default {
                                    span { class: "id-card-default-badge", "DEFAULT" }
                                }
                                if c.kind == "handle" {
                                    span {
                                        class: "id-card-mark id-card-mark-ipt",
                                        "aria-hidden": "true",
                                        crate::icons::HandCashMarkIcon { size: 24 }
                                    }
                                } else {
                                    span { class: "id-card-mark", "aria-hidden": "true" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Avatar for a public-identity row: decodes `data:image/*` / HTTPS URLs into
/// `aeon-image` pixels on the Aeon renderer, falling back to `ProfileIdenticon`.
#[component]
fn PublicIdentityAvatar(
    image_url: Option<String>,
    profile_id: String,
    #[props(default = 40)] size: u32,
) -> Element {
    let image = image_url.filter(|u| !u.trim().is_empty());
    #[cfg(feature = "aeon")]
    let aeon_pixels = crate::ui::artwork::use_avatar_pixels(image.clone(), size.max(96));
    #[cfg(feature = "aeon")]
    let has_ready_image = image.is_some() && aeon_pixels.is_some();
    #[cfg(not(feature = "aeon"))]
    let has_ready_image = image.is_some();
    let state = if has_ready_image { "image" } else { "identicon" };
    let size_str = size.to_string();
    rsx! {
        span {
            class: "public-identity-avatar",
            "data-aeon-part": "avatar",
            "data-aeon-state": "{state}",
            "aria-hidden": "true",
            if has_ready_image {
                if let Some(src) = image {
                    {
                        #[cfg(feature = "aeon")]
                        {
                            let _ = src;
                            rsx! {
                                img {
                                    class: "public-identity-avatar-img",
                                    "aeon-image": aeon_pixels,
                                    alt: "",
                                    width: "{size_str}",
                                    height: "{size_str}",
                                }
                            }
                        }
                        #[cfg(not(feature = "aeon"))]
                        {
                            rsx! {
                                img {
                                    class: "public-identity-avatar-img",
                                    src: "{src}",
                                    alt: "",
                                    width: "{size_str}",
                                    height: "{size_str}",
                                }
                            }
                        }
                    }
                }
            } else {
                ProfileIdenticon { id: profile_id, size }
            }
        }
    }
}

/// Predecoded image preview for the Add/Edit profile image picker.
#[component]
fn ProfileImagePreview(src: String) -> Element {
    #[cfg(feature = "aeon")]
    let aeon_pixels = crate::ui::artwork::use_avatar_pixels(Some(src.clone()), 160);
    #[cfg(feature = "aeon")]
    let has_ready_image = aeon_pixels.is_some();
    #[cfg(not(feature = "aeon"))]
    let has_ready_image = true;
    if has_ready_image {
        #[cfg(feature = "aeon")]
        {
            return rsx! {
                img {
                    "aeon-image": aeon_pixels,
                    alt: "",
                    width: "80",
                    height: "80",
                    style: "width: 80px; height: 80px; display: block; object-fit: cover; border-radius: inherit;",
                }
            };
        }
        #[cfg(not(feature = "aeon"))]
        {
            return rsx! {
                img {
                    src: "{src}",
                    alt: "",
                    width: "80",
                    height: "80",
                    style: "width: 80px; height: 80px; display: block; object-fit: cover; border-radius: inherit;",
                }
            };
        }
    }
    rsx! {
        span { "aria-hidden": "true", "…" }
    }
}

/// 1:1 port of `src/components/IdentityPanel.tsx`, `src/components/IdentityCards.tsx`,
/// and `src/components/PublicIdentitiesPanel.tsx`.
#[component]
pub fn IdentityPanel(
    profile: SessionSummary,
    #[props(default)] snap: WalletSnapshot,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut rev = use_signal(|| 0u64);
    let resume_action = use_aeon_machine::<AsyncActionMachine>();
    let _ = *rev.read();

    let pub_view = services.list_public_identities_view(&profile);
    let current_prof = match snap.own_profile.clone() {
        Some(mut prof) => {
            if prof.image_data_url.as_deref().is_none_or(|u| u.trim().is_empty()) {
                prof.image_data_url = services
                    .account_profile_for(&profile.chain, profile.account_index, &profile.identity_key)
                    .and_then(|c| c.image_data_url);
            }
            Some(prof)
        }
        None => services.account_profile_for(
            &profile.chain,
            profile.account_index,
            &profile.identity_key,
        ),
    };
    let cards = services.build_identity_cards(&profile);
    let qr_data = use_memo(use_reactive((&profile.identity_key,), |(ik,)| {
        #[cfg(feature = "aeon")]
        let pixels = crate::scan_login::render_qr_aeon_image_attr(&ik, 112);
        #[cfg(not(feature = "aeon"))]
        let pixels: Option<()> = None;
        #[cfg(feature = "aeon")]
        let svg = if pixels.is_some() {
            String::new()
        } else {
            crate::scan_login::render_qr_svg_data_uri(&ik)
        };
        #[cfg(not(feature = "aeon"))]
        let svg = crate::scan_login::render_qr_svg_data_uri(&ik);
        (svg, pixels)
    }));
    let (qr_src, qr_pixels) = {
        let q = qr_data.read();
        #[cfg(feature = "aeon")]
        let attr = q.1.clone().map(|img| img.into_attr_value());
        #[cfg(not(feature = "aeon"))]
        let attr: Option<dioxus::dioxus_core::AttributeValue> = None;
        (q.0.clone(), attr)
    };
    let has_claimed_handle = cards.iter().any(|c| c.kind == "handle");
    let pending_purchases =
        crate::handle_market_native::list_pending_handle_purchases(&services, &profile);
    let bap_profile_id = pub_view
        .rows
        .iter()
        .find(|r| r.bap_published)
        .map(|r| r.bap_id.clone())
        .or_else(|| services.load_identity_details(&profile).bap_profile_id);
    let has_resumable_paid = pending_purchases
        .iter()
        .any(|p| p.state == handcash_engine::handle_market::HandlePurchaseState::Paid);

    rsx! {
        div {
            class: "nav-section-body identity-nav nav-section-with-scroll",
            "data-aeon-scope": "identity",
            div { class: "connected-panel-head",
                h2 { "Identity" }
            }
            div { class: "nav-section-scroll-body",
                IdentityCards {
                    cards,
                    toast,
                    profile: Some(profile.clone()),
                    on_select_default: Some(EventHandler::new(move |_| {
                        rev += 1;
                    })),
                }

                section { class: "identity-card identity-overview", aria_label: "Wallet identity",
                    div { class: "identity-hero",
                        div { class: "identity-qr",
                            div { class: "identity-qr-frame",
                                img {
                                    class: "identity-qr-img",
                                    src: "{qr_src}", "aeon-image": qr_pixels,
                                    width: "112", height: "112",
                                    alt: "Identity QR",
                                }
                            }
                        }
                        div {
                            class: "identity-meta",
                            if let Some(ref prof) = current_prof {
                                div { class: "identity-profile-row",
                                    ProfileAvatar {
                                        label: prof.name.clone(),
                                        image_url: prof.image_data_url.clone(),
                                        identity_key: Some(prof.identity_key.clone()),
                                    }
                                    div { class: "identity-profile-text",
                                        strong { class: "identity-profile-name", "{prof.name}" }
                                        if !prof.description.trim().is_empty() {
                                            span { class: "identity-profile-bio", "{prof.description}" }
                                        }
                                    }
                                }
                            } else if snap.sync.syncing_profile {
                                div {
                                    class: "identity-profile-row identity-profile-loading",
                                    "data-aeon-part": "identity-profile-skeleton",
                                    "data-aeon-state": "syncing",
                                    style: "opacity:0.5;",
                                    div { class: "identity-profile-text",
                                        span { class: "identity-profile-bio", "Syncing profile…" }
                                    }
                                }
                            }
                            ul { class: "identity-list",
                                li { class: "identity-field",
                                    span { class: "identity-field-label", "Network" }
                                    strong {
                                        class: "identity-network",
                                        "data-network": "{profile.chain}",
                                        if profile.chain == "main" {
                                            "Bitcoin SV Mainnet"
                                        } else {
                                            "Bitcoin SV Testnet"
                                        }
                                    }
                                }
                                if let Some(ref bap_id) = bap_profile_id {
                                    li { class: "identity-field",
                                        span { class: "identity-field-label", "Profile ID" }
                                        strong {
                                            class: "mono identity-bap-id",
                                            title: "{bap_id}",
                                            ProfileIdenticon { id: bap_id.clone(), size: 16 }
                                            "{truncate_mid(bap_id, 10)}"
                                        }
                                    }
                                }
                            }
                            {
                                let svc_claim = try_use_context::<Arc<AppServices>>();
                                let claim_btn_label = if has_claimed_handle {
                                    "Claim another handle"
                                } else {
                                    "Claim handle"
                                };
                                rsx! {
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost identity-claim-btn",
                                        onclick: move |_| { crate::sound::click();
                                            let claim_url = crate::handle_market_native::claim_handle_url();
                                            let res = if let Some(ref svc) = svc_claim {
                                                crate::ui::app_browser::open_url_with_preference(
                                                    svc,
                                                    &claim_url,
                                                    Some("Claim handle"),
                                                    None,
                                                )
                                            } else {
                                                open_external_url(&claim_url)
                                            };
                                            if let Err(e) = res {
                                                toast.set(Some(ToastNotice {
                                                    title: "Claim handle".into(),
                                                    body: Some(e),
                                                    tone: "error",
                                                }));
                                            }
                                        },
                                        button::Label { "{claim_btn_label}" }
                                    }
                                }
                            }
                        }
                    }
                    p { class: "identity-note",
                        if bap_profile_id.is_some() {
                            "People pay your wallet key. Your profile ID is the public name they check: a copycat can borrow your name and picture, never this ID."
                        } else {
                            "People pay your wallet key, and your profile is signed by it: a copycat can borrow your name and picture, never this key."
                        }
                    }
                }

                if !pending_purchases.is_empty() {
                    section {
                        class: "identity-card identity-pending-purchases",
                        "data-aeon-part": "pending-handle-purchases",
                        aria_label: "Pending handle purchases",
                        h3 { "Pending handle purchases" }
                        for purchase in pending_purchases.iter() {
                            div {
                                key: "{purchase.order_id}",
                                class: "identity-pending-purchase-row",
                                strong { "${purchase.handle}" }
                                match purchase.state {
                                    handcash_engine::handle_market::HandlePurchaseState::Paid => rsx! {
                                        p { class: "identity-note",
                                            "Paid ({purchase.price_sats} sats, order {purchase.order_id}) — awaiting issuance. Resuming uses the same payment."
                                        }
                                    },
                                    handcash_engine::handle_market::HandlePurchaseState::RefundOwed => {
                                        let reason = purchase.refund_reason.as_deref().unwrap_or("refused");
                                        rsx! {
                                            p { class: "identity-note", role: "alert",
                                                "Refund owed for order {purchase.order_id} ({reason}). HandCash owes you a refund of {purchase.price_sats} sats."
                                            }
                                        }
                                    }
                                    handcash_engine::handle_market::HandlePurchaseState::Paying => rsx! {
                                        p { class: "identity-note",
                                            "Payment started for order {purchase.order_id} ({purchase.price_sats} sats) — check Activity."
                                        }
                                    },
                                }
                            }
                        }
                        if has_resumable_paid {
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost identity-resume-purchase-btn",
                                disabled: resume_action.state() == AsyncActionState::Busy,
                                onclick: {
                                    let svc_resume = Arc::clone(&services);
                                    move |_| {
                                        resume_action.send(AsyncActionEvent::Start {
                                            action: "Resuming handle issuance…".into(),
                                        });
                                        let svc_task = Arc::clone(&svc_resume);
                                        spawn(async move {
                                            let outcomes =
                                                crate::handle_market_native::resume_handle_purchases_for_active_account(
                                                    svc_task,
                                                )
                                                .await;
                                            let issued_count = outcomes.iter().filter(|o| o.result.is_ok()).count();
                                            if issued_count > 0 {
                                                resume_action.send(AsyncActionEvent::Succeed);
                                                toast.set(Some(ToastNotice {
                                                    title: "Handle issuance".into(),
                                                    body: Some(format!("Finished {issued_count} handle purchase(s).")),
                                                    tone: "success",
                                                }));
                                            } else if let Some(first_err) = outcomes.iter().find_map(|o| o.result.as_ref().err()) {
                                                resume_action.send(AsyncActionEvent::Fail {
                                                    error: first_err.message.clone(),
                                                });
                                            } else {
                                                resume_action.send(AsyncActionEvent::Succeed);
                                                toast.set(Some(ToastNotice {
                                                    title: "Handle issuance".into(),
                                                    body: Some("The handles market is not open yet.".into()),
                                                    tone: "info",
                                                }));
                                            }
                                            let next_rev = *rev.read() + 1;
                                            rev.set(next_rev);
                                        });
                                    }
                                },
                                button::Label { "Resume issuance" }
                            }
                        }
                        if resume_action.state() == AsyncActionState::Busy {
                            if let Some(ref status_msg) = resume_action.context().action {
                                p { class: "identity-note", "{status_msg}" }
                            }
                        }
                        if resume_action.state() == AsyncActionState::Failure {
                            if let Some(ref err_msg) = resume_action.context().error {
                                p { class: "identity-note", role: "alert", "{err_msg}" }
                            }
                        }
                    }
                }

                PublicIdentitiesPanel {
                    profile: profile.clone(),
                    rev,
                    toast,
                    preloaded_view: Some(pub_view),
                }
            }
        }
    }
}

fn data_url_to_issuer_image(url: &str) -> Option<IssuerIdentityImage> {
    let rest = url.strip_prefix("data:")?;
    let (content_type, b64) = rest.split_once(";base64,")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    Some(IssuerIdentityImage {
        content_type: content_type.to_string(),
        bytes,
    })
}

fn issuer_image_to_data_url(img: &IssuerIdentityImage) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(&img.bytes);
    format!("data:{};base64,{b64}", img.content_type)
}

/// Sniff image MIME type from file header magic bytes instead of trusting file extensions.
fn sniff_profile_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// 1:1 port of `src/components/PublicIdentitiesPanel.tsx`.
#[component]
pub fn PublicIdentitiesPanel(
    profile: SessionSummary,
    mut rev: Signal<u64>,
    mut toast: Signal<Option<ToastNotice>>,
    #[props(default)] preloaded_view: Option<crate::state::PublicIdentitiesView>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let _ = *rev.read();

    let pub_chart = use_aeon_machine::<PublicIdentitiesMachine>();
    let mut more_open = use_signal(|| false);
    let mut row_menu_key = use_signal(|| Option::<String>::None);
    let mut import_key_input = use_signal(String::new);
    let mut status_err = use_signal(|| Option::<String>::None);
    let compose_img_cache = use_hook(|| {
        std::rc::Rc::new(std::cell::RefCell::new(Option::<(
            IssuerIdentityImage,
            String,
        )>::None))
    });

    let pub_state = pub_chart.state();
    let pub_ctx = pub_chart.context();
    let pub_state_attr = pub_chart.state_attr();
    let view = preloaded_view
        .unwrap_or_else(|| services.list_public_identities_view(&profile));
    let signs = view.signs_issuance;

    let svc_export = Arc::clone(&services);
    let svc_restore = Arc::clone(&services);
    let svc_toggle_sign = Arc::clone(&services);
    let svc_import_key = Arc::clone(&services);
    let svc_save_prof = Arc::clone(&services);
    let prof_export = profile.clone();
    let prof_restore = profile.clone();
    let prof_toggle = profile.clone();
    let prof_import = profile.clone();
    let prof_save = profile.clone();

    let section_title = if view.rows.len() <= 1 {
        "Public identity"
    } else {
        "Public identities"
    };

    rsx! {
        section {
            class: "identity-card identity-compose",
            "data-aeon-scope": "public-identities",
            "data-aeon-state": "{pub_state_attr}",
            aria_label: "{section_title}",
            onclick: move |_| { crate::sound::click();
                if *more_open.read() {
                    more_open.set(false);
                }
                if row_menu_key.read().is_some() {
                    row_menu_key.set(None);
                }
            },
            div {
                "data-aeon-part": "actions",
                "data-aeon-state": "idle",
                if pub_state == PublicIdentitiesState::Browsing {
                    div {
                        class: "public-identities-head",
                        "data-aeon-part": "head",
                        "data-menu-open": if *more_open.read() { Some("true") } else { None },
                        onkeydown: move |e: KeyboardEvent| {
                            if e.key() == Key::Escape && *more_open.read() {
                                e.stop_propagation();
                                more_open.set(false);
                            }
                        },
                        h3 { class: "identity-compose-title", "{section_title}" }
                        button {
                            r#type: "button",
                            class: "btn btn-ghost public-identity-more",
                            aria_label: "Identity backup and import",
                            aria_expanded: *more_open.read(),
                            onclick: move |e| { crate::sound::click();
                                e.stop_propagation();
                                let next = !*more_open.read();
                                more_open.set(next);
                                row_menu_key.set(None);
                            },
                            "More"
                        }
                        if *more_open.read() {
                            div {
                                id: "identity-more-dropdown",
                                class: "wallet-account-dropdown identity-more-dropdown",
                                role: "menu",
                                onclick: move |e| e.stop_propagation(),
                                button {
                                    r#type: "button",
                                    class: "wallet-account-option",
                                    role: "menuitem",
                                    onclick: move |_| { crate::sound::click();
                                        more_open.set(false);
                                        match svc_export.export_public_identities_backup_json(&prof_export) {
                                            Ok(json_str) => {
                                                spawn(async move {
                                                    if let Some(path) = crate::platform::save_file_async(
                                                        "handcash-identities-backup.json",
                                                        Some("JSON"),
                                                        &["json"],
                                                    )
                                                    .await
                                                    {
                                                        let write_path = path.clone();
                                                        let write_res = tokio::task::spawn_blocking(move || {
                                                            std::fs::write(&write_path, json_str)
                                                        })
                                                        .await
                                                        .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
                                                        match write_res {
                                                            Ok(()) => toast.set(Some(ToastNotice {
                                                                title: "Issuer backup saved".into(),
                                                                body: Some(path.display().to_string()),
                                                                tone: "success",
                                                            })),
                                                            Err(e) => status_err.set(Some(e.to_string())),
                                                        }
                                                    }
                                                });
                                            }
                                            Err(e) => status_err.set(Some(e)),
                                        }
                                    },
                                    "Back up identities"
                                }
                                button {
                                    r#type: "button",
                                    class: "wallet-account-option",
                                    role: "menuitem",
                                    onclick: move |_| { crate::sound::click();
                                        more_open.set(false);
                                        let svc_restore = Arc::clone(&svc_restore);
                                        let prof_restore = prof_restore.clone();
                                        spawn(async move {
                                            if let Some(path) = crate::platform::pick_file_async(
                                                Some("JSON"),
                                                &["json"],
                                            )
                                            .await
                                            {
                                                let svc_work = Arc::clone(&svc_restore);
                                                let prof_work = prof_restore.clone();
                                                let restore_res = svc_restore
                                                    .engine
                                                    .runtime_handle()
                                                    .spawn_blocking(move || {
                                                        std::fs::read_to_string(&path)
                                                            .map_err(|e| e.to_string())
                                                            .and_then(|raw| svc_work.restore_public_identities_backup_json(&prof_work, &raw))
                                                    })
                                                    .await
                                                    .unwrap_or_else(|e| Err(format!("Restore task failed: {e}")));
                                                match restore_res {
                                                    Ok(msg) => {
                                                        status_err.set(None);
                                                        let n = *rev.read() + 1;
                                                        rev.set(n);
                                                        toast.set(Some(ToastNotice {
                                                            title: "Identities restored".into(),
                                                            body: Some(msg),
                                                            tone: "success",
                                                        }));
                                                    }
                                                    Err(e) => status_err.set(Some(e)),
                                                }
                                            }
                                        });
                                    },
                                    "Restore backup"
                                }
                                button {
                                    r#type: "button",
                                    class: "wallet-account-option",
                                    role: "menuitem",
                                    onclick: move |_| { crate::sound::click();
                                        more_open.set(false);
                                        status_err.set(None);
                                        import_key_input.set(String::new());
                                        pub_chart.send(PublicIdentitiesEvent::ImportKey);
                                    },
                                    "Import signing key"
                                }
                                button {
                                    r#type: "button",
                                    class: "wallet-account-option",
                                    role: "menuitem",
                                    onclick: move |_| { crate::sound::click();
                                        more_open.set(false);
                                        let next_signs = !signs;
                                        let svc_bg = Arc::clone(&svc_toggle_sign);
                                        let prof_bg = prof_toggle.clone();
                                        spawn(async move {
                                            let svc_work = Arc::clone(&svc_bg);
                                            let res = svc_bg
                                                .engine
                                                .runtime_handle()
                                                .spawn_blocking(move || svc_work.set_signs_issuance(&prof_bg, next_signs))
                                                .await
                                                .unwrap_or_else(|e| Err(format!("Update signing setting failed: {e}")));
                                            match res {
                                                Ok(()) => {
                                                    let n = *rev.read() + 1;
                                                    rev.set(n);
                                                    toast.set(Some(ToastNotice {
                                                        title: if next_signs {
                                                            "New mints are signed by your identity key".into()
                                                        } else {
                                                            "New mints will be unsigned".into()
                                                        },
                                                        body: None,
                                                        tone: "success",
                                                    }));
                                                }
                                                Err(e) => status_err.set(Some(e)),
                                            }
                                        });
                                    },
                                    if signs { "Issue new mints unsigned" } else { "Sign new mints" }
                                }
                                {
                                    let svc_sync = Arc::clone(&services);
                                    let mut toast_sync = toast;
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "wallet-account-option",
                                            role: "menuitem",
                                            onclick: move |_| { crate::sound::click();
                                                more_open.set(false);
                                                let svc = Arc::clone(&svc_sync);
                                                spawn(async move {
                                                    match crate::device_peer::sync_identities_from_connected_peers_manual(&svc).await {
                                                        Ok(stats) => {
                                                            let total = stats.profiles_added + stats.bap_packages_added + stats.cards_added;
                                                            let n = *rev.read() + 1;
                                                            rev.set(n);
                                                            toast_sync.set(Some(ToastNotice {
                                                                title: if total > 0 {
                                                                    format!("Synced {total} identity record(s) from device")
                                                                } else {
                                                                    "Identities up to date with connected devices".into()
                                                                },
                                                                body: None,
                                                                tone: if total > 0 { "success" } else { "info" },
                                                            }));
                                                        }
                                                        Err(e) => status_err.set(Some(e)),
                                                    }
                                                });
                                            },
                                            "Sync from connected device"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    ul { class: "identity-list", "data-aeon-part": "records",
                        for row in view.rows.iter() {
                            {
                                let ik = row.identity_key.clone();
                                let ik_compose = row.identity_key.clone();
                                let ik_menu = row.identity_key.clone();
                                let ik_issuer = row.identity_key.clone();
                                let ik_present = row.identity_key.clone();
                                let ik_card = row.identity_key.clone();
                                let ik_copy = row.identity_key.clone();
                                let ik_remove = row.identity_key.clone();
                                let own = row.profile_source.as_deref() == Some("identity-key");
                                let rec_state = if own {
                                    "profile"
                                } else if row.profile_source.is_some() {
                                    "bap"
                                } else {
                                    "draft"
                                };
                                let display_name = row.name.clone().unwrap_or_else(|| "No profile".into());
                                let name_for_compose = row.name.clone().unwrap_or_default();
                                let bio_for_compose = row.description.clone().unwrap_or_default();
                                let img_for_compose = row.image_data_url.clone();
                                let img_avatar = row.image_data_url.clone();
                                let profile_id = row.identity_key.clone();
                                let is_issuer = row.is_selected_issuer;
                                let is_shown = row.is_presented;
                                let is_imported = row.signer == "imported";
                                let bap_pub = row.bap_published;
                                let has_prof = row.name.is_some();
                                let row_menu_open = row_menu_key.read().as_deref() == Some(ik.as_str());
                                let svc_row_iss = Arc::clone(&services);
                                let svc_row_pres = Arc::clone(&services);
                                let svc_row_card = Arc::clone(&services);
                                let svc_row_rm = Arc::clone(&services);
                                let prof_row_iss = profile.clone();
                                let prof_row_pres = profile.clone();
                                let prof_row_card = profile.clone();
                                let prof_row_rm = profile.clone();
                                let more_aria = format!("More for {}", row.name.as_deref().unwrap_or("this identity"));

                                rsx! {
                                    li {
                                        key: "{ik}",
                                        "data-aeon-part": "record",
                                        "data-aeon-state": "{rec_state}",
                                        "data-menu-open": if row_menu_open { Some("true") } else { None },
                                        PublicIdentityAvatar {
                                            image_url: img_avatar,
                                            profile_id: profile_id.clone(),
                                            size: 40,
                                        }
                                        div { class: "public-identity-main",
                                            strong { class: "public-identity-name", "{display_name}" }
                                            span {
                                                class: "public-identity-bap mono",
                                                title: "{profile_id}",
                                                "{truncate_mid(&profile_id, 10)}"
                                            }
                                            if let Some(ref desc) = row.description {
                                                p { class: "public-identity-bio", "{desc}" }
                                            }
                                            span { class: "public-identity-chips", "data-aeon-part": "chips",
                                                if is_issuer {
                                                    span {
                                                        "data-aeon-part": "chip",
                                                        "data-aeon-state": if signs { "issuer" } else { "unsigned" },
                                                        if signs { "Issuer" } else { "Mints unsigned" }
                                                    }
                                                }
                                                if is_shown {
                                                    span {
                                                        "data-aeon-part": "chip",
                                                        "data-aeon-state": "shown",
                                                        "Shared with contacts"
                                                    }
                                                }
                                                if bap_pub && own {
                                                    span {
                                                        "data-aeon-part": "chip",
                                                        "data-aeon-state": "bap",
                                                        "On BAP"
                                                    }
                                                }
                                                if is_imported {
                                                    span {
                                                        "data-aeon-part": "chip",
                                                        "data-aeon-state": "imported",
                                                        "Imported key"
                                                    }
                                                }
                                            }
                                        }
                                        div { class: "public-identity-actions",
                                            button::Root {
                                                variant: if own { button::ButtonVariant::Ghost } else { button::ButtonVariant::Solid },
                                                class: if own { "btn btn-ghost" } else { "btn btn-primary" },
                                                onclick: move |_| { crate::sound::click();
                                                    status_err.set(None);
                                                    more_open.set(false);
                                                    row_menu_key.set(None);
                                                    pub_chart.send(PublicIdentitiesEvent::Compose {
                                                        identity_key: ik_compose.clone(),
                                                        fields: Some(IssuerIdentityFields {
                                                            name: name_for_compose.clone(),
                                                            description: bio_for_compose.clone(),
                                                        }),
                                                        image: img_for_compose
                                                            .as_deref()
                                                            .and_then(data_url_to_issuer_image),
                                                    });
                                                },
                                                button::Label { if own { "Edit" } else { "Add profile" } }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "btn btn-ghost public-identity-more",
                                                aria_label: "{more_aria}",
                                                onclick: move |e| { crate::sound::click();
                                                    e.stop_propagation();
                                                    more_open.set(false);
                                                    let cur = row_menu_key.read().clone();
                                                    if cur.as_deref() == Some(ik_menu.as_str()) {
                                                        row_menu_key.set(None);
                                                    } else {
                                                        row_menu_key.set(Some(ik_menu.clone()));
                                                    }
                                                },
                                                "⋯"
                                            }
                                            if row_menu_open {
                                                div {
                                                    class: "wallet-account-dropdown identity-row-dropdown",
                                                    role: "menu",
                                                    onkeydown: move |e: KeyboardEvent| {
                                                        if e.key() == Key::Escape {
                                                            e.stop_propagation();
                                                            row_menu_key.set(None);
                                                        }
                                                    },
                                                    onclick: move |e| e.stop_propagation(),
                                                    if !is_issuer {
                                                        button {
                                                            r#type: "button",
                                                            class: "wallet-account-option",
                                                            role: "menuitem",
                                                            onclick: move |_| { crate::sound::click();
                                                                row_menu_key.set(None);
                                                                let svc_bg = Arc::clone(&svc_row_iss);
                                                                let prof_bg = prof_row_iss.clone();
                                                                let ik_bg = ik_issuer.clone();
                                                                spawn(async move {
                                                                    let svc_work = Arc::clone(&svc_bg);
                                                                    let res = svc_bg
                                                                        .engine
                                                                        .runtime_handle()
                                                                        .spawn_blocking(move || svc_work.select_public_identity_issuer(&prof_bg, &ik_bg))
                                                                        .await
                                                                        .unwrap_or_else(|e| Err(format!("Select issuer failed: {e}")));
                                                                    if let Err(e) = res {
                                                                        status_err.set(Some(e));
                                                                    } else {
                                                                        let n = *rev.read() + 1;
                                                                        rev.set(n);
                                                                    }
                                                                });
                                                            },
                                                            "Use as issuer"
                                                        }
                                                    }
                                                    if has_prof && !is_shown {
                                                        button {
                                                            r#type: "button",
                                                            class: "wallet-account-option",
                                                            role: "menuitem",
                                                            onclick: move |_| { crate::sound::click();
                                                                row_menu_key.set(None);
                                                                let svc_bg = Arc::clone(&svc_row_pres);
                                                                let prof_bg = prof_row_pres.clone();
                                                                let ik_bg = ik_present.clone();
                                                                spawn(async move {
                                                                    let svc_work = Arc::clone(&svc_bg);
                                                                    let res = svc_bg
                                                                        .engine
                                                                        .runtime_handle()
                                                                        .spawn_blocking(move || svc_work.present_public_identity(&prof_bg, &ik_bg))
                                                                        .await
                                                                        .unwrap_or_else(|e| Err(format!("Share profile failed: {e}")));
                                                                    if let Err(e) = res {
                                                                        status_err.set(Some(e));
                                                                    } else {
                                                                        let n = *rev.read() + 1;
                                                                        rev.set(n);
                                                                        toast.set(Some(ToastNotice {
                                                                            title: "Profile shared with contacts".into(),
                                                                            body: None,
                                                                            tone: "success",
                                                                        }));
                                                                    }
                                                                });
                                                            },
                                                            "Share this one instead"
                                                        }
                                                    }
                                                    if has_prof && is_shown {
                                                        button {
                                                            r#type: "button",
                                                            class: "wallet-account-option",
                                                            role: "menuitem",
                                                            onclick: move |_| { crate::sound::click();
                                                                row_menu_key.set(None);
                                                                match svc_row_card.export_identity_card_json(&prof_row_card, &ik_card) {
                                                                    Ok(card_json) => {
                                                                        spawn(async move {
                                                                            if let Some(path) = crate::platform::save_file_async(
                                                                                "handcash-identity-card.json",
                                                                                Some("JSON"),
                                                                                &["json"],
                                                                            )
                                                                            .await
                                                                            {
                                                                                let write_path = path.clone();
                                                                                let write_res = tokio::task::spawn_blocking(move || {
                                                                                    std::fs::write(&write_path, card_json)
                                                                                })
                                                                                .await
                                                                                .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
                                                                                match write_res {
                                                                                    Ok(()) => toast.set(Some(ToastNotice {
                                                                                        title: "Identity card saved".into(),
                                                                                        body: Some(path.display().to_string()),
                                                                                        tone: "success",
                                                                                    })),
                                                                                    Err(e) => status_err.set(Some(e.to_string())),
                                                                                }
                                                                            }
                                                                        });
                                                                    }
                                                                    Err(e) => status_err.set(Some(e)),
                                                                }
                                                            },
                                                            "Share identity card"
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "wallet-account-option",
                                                        role: "menuitem",
                                                        onclick: move |_| { crate::sound::click();
                                                            row_menu_key.set(None);
                                                            if copy_to_clipboard(&ik_copy).is_ok() {
                                                                toast.set(Some(ToastNotice {
                                                                    title: "Copied".into(),
                                                                    body: Some("Issuer wallet key copied.".into()),
                                                                    tone: "success",
                                                                }));
                                                            }
                                                        },
                                                        "Copy wallet key"
                                                    }
                                                    if is_imported {
                                                        button {
                                                            r#type: "button",
                                                            class: "wallet-account-option",
                                                            role: "menuitem",
                                                            onclick: move |_| { crate::sound::click();
                                                                row_menu_key.set(None);
                                                                let svc_bg = Arc::clone(&svc_row_rm);
                                                                let prof_bg = prof_row_rm.clone();
                                                                let ik_bg = ik_remove.clone();
                                                                spawn(async move {
                                                                    let svc_work = Arc::clone(&svc_bg);
                                                                    let res = svc_bg
                                                                        .engine
                                                                        .runtime_handle()
                                                                        .spawn_blocking(move || svc_work.remove_imported_public_identity(&prof_bg, &ik_bg))
                                                                        .await
                                                                        .unwrap_or_else(|e| Err(format!("Remove signer failed: {e}")));
                                                                    match res {
                                                                        Ok(()) => {
                                                                            let n = *rev.read() + 1;
                                                                            rev.set(n);
                                                                            toast.set(Some(ToastNotice {
                                                                                title: "Signer removed".into(),
                                                                                body: None,
                                                                                tone: "info",
                                                                            }));
                                                                        }
                                                                        Err(e) => status_err.set(Some(e)),
                                                                    }
                                                                });
                                                            },
                                                            "Remove signer"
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
                } else if pub_state == PublicIdentitiesState::Importing {
                    h3 { class: "identity-compose-title", "Import signing key" }
                    div { class: "field identity-compose-field",
                        label { r#for: "public-identity-import-key", "Private key" }
                        input {
                            id: "public-identity-import-key",
                            r#type: "password",
                            placeholder: "64-character hex private key",
                            autocomplete: "off",
                            value: "{import_key_input}",
                            oninput: move |e| import_key_input.set(e.value()),
                        }
                    }
                    div { class: "actions", style: "display: flex; flex-direction: row; align-items: center; gap: 8px; margin-top: 8px;",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            disabled: import_key_input.read().trim().is_empty(),
                            onclick: move |_| { crate::sound::click();
                                status_err.set(None);
                                let raw = import_key_input.read().clone();
                                let svc_bg = Arc::clone(&svc_import_key);
                                let prof_bg = prof_import.clone();
                                spawn(async move {
                                    let svc_work = Arc::clone(&svc_bg);
                                    let res = svc_bg
                                        .engine
                                        .runtime_handle()
                                        .spawn_blocking(move || svc_work.import_issuer_private_key(&prof_bg, &raw))
                                        .await
                                        .unwrap_or_else(|e| Err(format!("Import signing key failed: {e}")));
                                    match res {
                                        Ok(_) => {
                                            import_key_input.set(String::new());
                                            pub_chart.send(PublicIdentitiesEvent::Close);
                                            let n = *rev.read() + 1;
                                            rev.set(n);
                                            toast.set(Some(ToastNotice {
                                                title: "Signing key imported".into(),
                                                body: None,
                                                tone: "success",
                                            }));
                                        }
                                        Err(e) => status_err.set(Some(e)),
                                    }
                                });
                            },
                            button::Label { "Import" }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click();
                                import_key_input.set(String::new());
                                status_err.set(None);
                                pub_chart.send(PublicIdentitiesEvent::Close);
                            },
                            button::Label { "Cancel" }
                        }
                    }
                } else {
                    {
                        let target_ik = pub_ctx.identity_key.clone().unwrap_or_default();
                        let is_edit = view
                            .rows
                            .iter()
                            .find(|r| r.identity_key == target_ik)
                            .and_then(|r| r.profile_source.as_deref())
                            == Some("identity-key");
                        let cur_img = match pub_ctx.image.as_ref() {
                            Some(img) => {
                                let mut cache = compose_img_cache.borrow_mut();
                                if let Some((ref prev, ref url)) = *cache {
                                    if prev == img {
                                        Some(url.clone())
                                    } else {
                                        let url = issuer_image_to_data_url(img);
                                        *cache = Some((img.clone(), url.clone()));
                                        Some(url)
                                    }
                                } else {
                                    let url = issuer_image_to_data_url(img);
                                    *cache = Some((img.clone(), url.clone()));
                                    Some(url)
                                }
                            }
                            None => {
                                *compose_img_cache.borrow_mut() = None;
                                None
                            }
                        };
                        let draft_name_val = pub_ctx.fields.name.clone();
                        let draft_bio_val = pub_ctx.fields.description.clone();
                        let name_empty = draft_name_val.trim().is_empty();
                        let saving = pub_state == PublicIdentitiesState::Saving;
                        rsx! {
                            h3 { class: "identity-compose-title",
                                if is_edit { "Edit profile" } else { "Add profile" }
                            }
                            p { class: "identity-note",
                                "Signed by this identity key and kept on this device; contacts get it with your identity card. No transaction, no fee."
                            }
                            div { class: "public-identity-compose", "data-aeon-part": "compose",
                                style: "display: flex; flex-direction: row; align-items: flex-start; gap: 12px; width: 100%; min-width: 0; margin: 6px 0 2px;",
                                div { class: "public-identity-image-col",
                                    style: "display: flex; flex-direction: column; align-items: center; gap: 4px; flex-shrink: 0; width: 80px;",
                                    button {
                                        r#type: "button",
                                        class: "public-identity-image-pick",
                                        style: "position: relative; display: flex; flex-direction: column; align-items: center; justify-content: center; width: 80px; height: 80px; flex-shrink: 0;",
                                        "data-aeon-part": "image",
                                        "data-aeon-state": if cur_img.is_some() { "set" } else { "empty" },
                                        aria_label: if cur_img.is_some() { "Change image" } else { "Choose image" },
                                        onclick: move |_| { crate::sound::click();
                                            spawn(async move {
                                                if let Some(path) = crate::platform::pick_file_async(
                                                    Some("Image (PNG / JPEG / WebP)"),
                                                    &["png", "jpg", "jpeg", "webp"],
                                                )
                                                .await
                                                {
                                                    let read_res = tokio::task::spawn_blocking(move || {
                                                        std::fs::read(&path)
                                                    })
                                                    .await
                                                    .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
                                                    match read_res {
                                                        Ok(bytes) => {
                                                            if bytes.len() > 65_536 {
                                                                status_err.set(Some("Choose an image 64 KB or smaller.".into()));
                                                                return;
                                                            }
                                                            let Some(mime) = sniff_profile_image_mime(&bytes) else {
                                                                status_err.set(Some("Choose a valid PNG, JPEG, or WebP image.".into()));
                                                                return;
                                                            };
                                                            pub_chart.send(PublicIdentitiesEvent::Image {
                                                                image: IssuerIdentityImage {
                                                                    content_type: mime.to_string(),
                                                                    bytes,
                                                                },
                                                            });
                                                            status_err.set(None);
                                                        }
                                                        Err(e) => status_err.set(Some(e.to_string())),
                                                    }
                                                }
                                            });
                                        },
                                        if let Some(ref src) = cur_img {
                                            ProfileImagePreview { src: src.clone() }
                                        } else {
                                            span { "aria-hidden": "true", "+" }
                                        }
                                        span { class: "public-identity-image-label",
                                            if cur_img.is_some() { "Change" } else { "Image" }
                                        }
                                    }
                                    if cur_img.is_some() {
                                        button::Root {
                                            variant: button::ButtonVariant::Ghost,
                                            class: "btn btn-ghost public-identity-image-clear",
                                            onclick: move |_| { crate::sound::click(); pub_chart.send(PublicIdentitiesEvent::ClearImage) },
                                            button::Label { "Remove" }
                                        }
                                    }
                                }
                                div { class: "public-identity-compose-fields",
                                    style: "display: flex; flex-direction: column; gap: 6px; flex: 1; min-width: 0;",
                                    div { class: "field identity-compose-field",
                                        label { r#for: "public-identity-name", "Name" }
                                        input {
                                            id: "public-identity-name",
                                            maxlength: "64",
                                            value: "{draft_name_val}",
                                            oninput: move |e| pub_chart.send(PublicIdentitiesEvent::Field {
                                                field: IssuerIdentityField::Name,
                                                value: e.value(),
                                            }),
                                        }
                                    }
                                    div { class: "field identity-compose-field",
                                        label { r#for: "public-identity-bio", "Bio" }
                                        input {
                                            id: "public-identity-bio",
                                            maxlength: "160",
                                            placeholder: "Optional",
                                            value: "{draft_bio_val}",
                                            oninput: move |e| pub_chart.send(PublicIdentitiesEvent::Field {
                                                field: IssuerIdentityField::Description,
                                                value: e.value(),
                                            }),
                                        }
                                    }
                                }
                            }
                            div { class: "actions", style: "display: flex; flex-direction: row; align-items: center; gap: 8px; margin-top: 8px;",
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: name_empty || saving,
                                    onclick: move |_| { crate::sound::click();
                                        status_err.set(None);
                                        let snap_ctx = pub_chart.context();
                                        let tik = snap_ctx.identity_key.unwrap_or_default();
                                        let n = snap_ctx.fields.name;
                                        let b = snap_ctx.fields.description;
                                        let img = snap_ctx.image.as_ref().map(issuer_image_to_data_url);
                                        pub_chart.send(PublicIdentitiesEvent::Save);
                                        let svc_bg = Arc::clone(&svc_save_prof);
                                        let prof_bg = prof_save.clone();
                                        spawn(async move {
                                            let svc_work = Arc::clone(&svc_bg);
                                            let save_res = svc_bg
                                                .engine
                                                .runtime_handle()
                                                .spawn_blocking(move || {
                                                    svc_work.save_public_identity_profile(
                                                        &prof_bg,
                                                        &tik,
                                                        &n,
                                                        &b,
                                                        img.as_deref(),
                                                    )
                                                })
                                                .await
                                                .unwrap_or_else(|e| Err(format!("Save profile task failed: {e}")));
                                            match save_res {
                                                Ok(()) => {
                                                    pub_chart.send(PublicIdentitiesEvent::SaveDone);
                                                    let next = *rev.read() + 1;
                                                    rev.set(next);
                                                    toast.set(Some(ToastNotice {
                                                        title: "Profile saved".into(),
                                                        body: None,
                                                        tone: "success",
                                                    }));
                                                }
                                                Err(e) => pub_chart.send(PublicIdentitiesEvent::SaveError { error: e }),
                                            }
                                        });
                                    },
                                    button::Label { if saving { "Saving…" } else { "Save" } }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    disabled: saving,
                                    onclick: move |_| { crate::sound::click();
                                        status_err.set(None);
                                        pub_chart.send(PublicIdentitiesEvent::Close);
                                    },
                                    button::Label { "Cancel" }
                                }
                            }
                        }
                    }
                }
                if let Some(err) = pub_ctx.error.clone().or_else(|| status_err.read().clone()) {
                    p { role: "alert", class: "identity-compose-status error", "{err}" }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/settings/settingsStatus.ts`.
struct SettingRowStatus {
    text: String,
    tone: &'static str,
}

const HISTORY_STALE_MS: i64 = 14 * 24 * 60 * 60 * 1000;

fn format_ago_ms(ms: i64) -> String {
    let days = ms / (24 * 60 * 60 * 1000);
    if days >= 1 {
        return format!("{days}d ago");
    }
    let hours = ms / (60 * 60 * 1000);
    if hours >= 1 {
        format!("{hours}h ago")
    } else {
        "just now".to_string()
    }
}

fn keys_status(services: &AppServices) -> SettingRowStatus {
    if services.is_keys_backup_confirmed() {
        return SettingRowStatus {
            text: "Confirmed on this device".into(),
            tone: "ok",
        };
    }
    let deferred = services
        .vault_local_key(crate::state::BACKUP_DEFERRED_KEY)
        .and_then(|k| services.durable.get(&k))
        .as_deref()
        == Some("1");
    if deferred {
        return SettingRowStatus {
            text: "Do this later — still needed".into(),
            tone: "warn",
        };
    }
    SettingRowStatus {
        text: "Not backed up".into(),
        tone: "warn",
    }
}

fn history_status(services: &AppServices) -> SettingRowStatus {
    let prefs = services.load_history_backup_prefs();
    let confirmed = services.is_history_backup_confirmed();
    let url = prefs.effective_base_url().trim().trim_end_matches('/');
    if url.is_empty() {
        return if confirmed {
            SettingRowStatus { text: "File only · no cloud copy".into(), tone: "muted" }
        } else {
            SettingRowStatus { text: "Not backed up".into(), tone: "warn" }
        };
    }
    let host = if url == crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL {
        "HandCash".to_string()
    } else {
        let stripped = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        stripped.chars().take(22).collect()
    };
    if prefs.last_error.as_deref().is_some_and(|e| !e.trim().is_empty()) {
        return SettingRowStatus {
            text: format!("{host} · upload failing"),
            tone: "warn",
        };
    }
    let Some(last_uploaded) = prefs.last_uploaded_at else {
        return if confirmed {
            SettingRowStatus {
                text: format!("Saved locally · not uploaded to {host}"),
                tone: "muted",
            }
        } else {
            SettingRowStatus {
                text: format!("{host} · never uploaded"),
                tone: "warn",
            }
        };
    };
    let age = crate::state::now_ms().saturating_sub(last_uploaded).max(0);
    if age > HISTORY_STALE_MS {
        SettingRowStatus {
            text: format!("{host} · last upload {}", format_ago_ms(age)),
            tone: "warn",
        }
    } else {
        SettingRowStatus {
            text: format!("{host} · uploaded {}", format_ago_ms(age)),
            tone: "ok",
        }
    }
}

fn device_handoff_status(services: &AppServices) -> SettingRowStatus {
    let peers = services.list_peer_devices();
    if peers.is_empty() {
        return SettingRowStatus {
            text: "Not set up".into(),
            tone: "muted",
        };
    }
    let label = if peers.len() == 1 {
        "1 device".to_string()
    } else {
        format!("{} devices", peers.len())
    };
    SettingRowStatus {
        text: label,
        tone: "ok",
    }
}

fn unlock_status(services: &AppServices) -> SettingRowStatus {
    match services.device_lock_mode().as_deref() {
        Some("none") => SettingRowStatus {
            text: "No lock on this device".into(),
            tone: "muted",
        },
        Some("password") => SettingRowStatus {
            text: "Password".into(),
            tone: "ok",
        },
        Some("device") => SettingRowStatus {
            text: "Touch ID".into(),
            tone: "ok",
        },
        Some("both") => SettingRowStatus {
            text: "Password + Touch ID".into(),
            tone: "ok",
        },
        _ => {
            if services.is_no_device_lock() {
                SettingRowStatus {
                    text: "No lock on this device".into(),
                    tone: "muted",
                }
            } else if services.has_memorable_password() {
                SettingRowStatus {
                    text: "Password".into(),
                    tone: "ok",
                }
            } else {
                SettingRowStatus {
                    text: "Not set".into(),
                    tone: "warn",
                }
            }
        }
    }
}

fn vault_rotation_status(services: &AppServices) -> SettingRowStatus {
    use handcash_machines::vault_migration::VaultRotationPhase;
    if let Some(j) = crate::vault_rotation::read_vault_migration_journal(services).filter(|j| {
        j.state.phase != VaultRotationPhase::Idle && !j.state.is_terminal()
    }) {
        return if j.state.is_paused() {
            SettingRowStatus {
                text: format!("{} · paused", j.state.phase.label()),
                tone: "warn",
            }
        } else {
            SettingRowStatus {
                text: j.state.phase.label().to_string(),
                tone: "ok",
            }
        };
    }
    let now_u64 = crate::state::now_ms().max(0) as u64;
    let pending_count = crate::vault_rotation::try_list_pending_incoming_transfers(services, now_u64)
        .map(|v| v.len())
        .unwrap_or(0);
    if pending_count > 0 {
        let noun = if pending_count == 1 {
            "transfer"
        } else {
            "transfers"
        };
        return SettingRowStatus {
            text: format!("{pending_count} pending {noun}"),
            tone: "warn",
        };
    }
    let active_retired = services
        .current_session_summary()
        .is_some_and(|s| crate::vault_rotation::is_vault_retired(services, &s.identity_key));
    if active_retired {
        return SettingRowStatus {
            text: "Read-only (retired)".into(),
            tone: "warn",
        };
    }
    if !services.is_keys_backup_confirmed() {
        return SettingRowStatus {
            text: "Backup required".into(),
            tone: "warn",
        };
    }
    let retired = crate::vault_rotation::list_retired_vault_keys(services);
    if !retired.is_empty() {
        let noun = if retired.len() == 1 {
            "vault"
        } else {
            "vaults"
        };
        return SettingRowStatus {
            text: format!("{} retired {noun}", retired.len()),
            tone: "muted",
        };
    }
    SettingRowStatus {
        text: "Unavailable".into(),
        tone: "muted",
    }
}

fn status_for_setting(services: &AppServices, sub: SettingSubpage) -> Option<SettingRowStatus> {
    match sub {
        SettingSubpage::Backup => Some(keys_status(services)),
        SettingSubpage::HistoryBackup => Some(history_status(services)),
        SettingSubpage::DeviceHandoff => Some(device_handoff_status(services)),
        SettingSubpage::VaultRotation => Some(vault_rotation_status(services)),
        SettingSubpage::Unlock => Some(unlock_status(services)),
        _ => None,
    }
}

fn update_phase_label(phase: &str, error: Option<&str>) -> String {
    match phase {
        "checking" => "Checking…".to_string(),
        "available" => "Update available".to_string(),
        "downloading" => "Downloading…".to_string(),
        "ready" => "Ready to restart".to_string(),
        "installing" => "Restarting…".to_string(),
        "not-available" | "notAvailable" => error.unwrap_or("Up to date").to_string(),
        "error" => error.unwrap_or("Check failed").to_string(),
        _ => String::new(),
    }
}

/// 1:1 port of `src/components/SettingsPanel.tsx`.
#[component]
pub fn SettingsPanel(
    snap: WalletSnapshot,
    mut appearance: Signal<AppearancePreference>,
    mut nav_child: Signal<Option<NavChild>>,
    fiat_code: Signal<FiatCode>,
    mut accepted_coins: Signal<AcceptedCoins>,
) -> Element {
    let _ = &snap;
    let services = use_context::<Arc<AppServices>>();
    let app_pref = *appearance.read();
    let accepted_now = *accepted_coins.read();
    let prefs_chart = use_aeon_machine::<SettingsPreferencesMachine>();
    let init_appearance = match *appearance.peek() {
        AppearancePreference::System => MachineAppearance::System,
        AppearancePreference::Dark => MachineAppearance::Dark,
        AppearancePreference::Light => MachineAppearance::Light,
    };
    let init_sound = services.sfx_enabled();
    let init_in_app_browser = crate::embedded_webview::is_in_app_browser_enabled(&services);
    use_hook(move || {
        prefs_chart.send(SettingsPreferencesEvent::Sync(SettingsPreferences {
            appearance: init_appearance,
            sound: init_sound,
            in_app_browser: init_in_app_browser,
        }));
    });
    let sfx_now = prefs_chart.context().sound;
    let in_app_browser_now = prefs_chart.context().in_app_browser;
    let in_app_browser_available = crate::embedded_webview::is_embedded_webview_available();
    let mut updater_status_sig = use_signal(|| services.updater.status());
    {
        let svc_upd = Arc::clone(&services);
        use_future(move || {
            let svc = Arc::clone(&svc_upd);
            async move {
                let mut rx = svc.subscribe_updater();
                while rx.changed().await.is_ok() {
                    updater_status_sig.set(rx.borrow().clone());
                }
            }
        });
    }
    let updater_status = updater_status_sig.read().clone();
    let upd_can_install = updater_status
        .get("canInstall")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let upd_phase = updater_status
        .get("phase")
        .and_then(|v| v.as_str())
        .unwrap_or("idle")
        .to_string();
    let upd_mode = updater_status
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
        .to_string();
    let upd_channel = updater_status
        .get("channel")
        .and_then(|v| v.as_str())
        .unwrap_or("stable")
        .to_string();
    let upd_error = updater_status
        .get("error")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let upd_avail_ver = updater_status
        .get("availableVersion")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let upd_percent = updater_status.get("percent").and_then(|v| v.as_u64());
    let mut version_parts: Vec<String> = Vec::new();
    if upd_channel == "nightly" {
        version_parts.push("Nightly channel".to_string());
    }
    let phase_text = update_phase_label(&upd_phase, upd_error.as_deref());
    if !phase_text.is_empty() {
        version_parts.push(phase_text);
    }
    if let Some(ref ver) = upd_avail_ver {
        if ver != APP_VERSION {
            version_parts.push(format!("{ver} available"));
        }
    }
    if upd_phase == "downloading" {
        if let Some(pct) = upd_percent {
            version_parts.push(format!("{pct}%"));
        }
    }
    let version_detail = version_parts.join(" · ");
    let checking_update = upd_phase == "checking";
    let mut open = move |sub: SettingSubpage| nav_child.set(Some(NavChild::Setting(sub)));
    let health = use_dependency_health();
    {
        let svc = Arc::clone(&services);
        use_hook(move || spawn_health_refresh(&svc, None));
    }
    let health_view = health.read().clone();
    let health_alert = dependency_health_alert(&health_view);
    let alerting = matches!(health_alert, HealthAlert::Warn | HealthAlert::Error);
    let health_desc = if health_view.at == 0 {
        "Checking…".to_string()
    } else {
        health_view.summary.clone()
    };

    let settings_state_attr = prefs_chart.state_attr();

    rsx! {
        div {
            class: "nav-section-body settings-nav settings-with-scroll",
            "data-aeon-scope": "settings",
            "data-aeon-state": "{settings_state_attr}",            div { class: "connected-panel-head settings-panel-head",
                h2 { "Settings" }
            }
            div { class: "settings-scroll-body",
                // HandCash Recovery section
                section { class: "settings-group", "data-aeon-part": "handcash-recovery",
                    h3 { class: "settings-group-title", "HandCash Recovery" }
                    ul { class: "settings-list",
                        SettingsNavRow {
                            label: "Back this up on another device",
                            description: "Each device keeps a full copy",
                            icon: setting_icon(SettingSubpage::HandCashRecovery),
                            onclick: move |_| { crate::sound::click(); open(SettingSubpage::HandCashRecovery) },
                        }
                    }
                }

                // Services section
                {
                    let hist_prefs = services.load_history_backup_prefs();
                    let hist_url = hist_prefs.effective_base_url();
                    let hist_custom = !hist_url.is_empty()
                        && !crate::service_directory::KNOWN_HANDCASH_BACKUP_ORIGINS
                            .iter()
                            .any(|o| hist_url.eq_ignore_ascii_case(o));
                    let ws_custom = crate::service_directory::configured_wallet_storage_override(&services).is_some();
                    let mb_custom = crate::service_directory::configured_messagebox_provider(&services).is_some();
                    let ov_custom = crate::service_directory::configured_services_overlay_url(&services)
                        != crate::service_directory::DEFAULT_SERVICES_OVERLAY_URL;
                    let custom_count = usize::from(hist_custom)
                        + usize::from(ws_custom)
                        + usize::from(mb_custom)
                        + usize::from(ov_custom);
                    let svc_desc = if custom_count == 0 {
                        "Verified HandCash IDs & endpoints".to_string()
                    } else {
                        format!("{custom_count} custom provider{} configured", if custom_count == 1 { "" } else { "s" })
                    };
                    rsx! {
                        section { class: "settings-group", "data-aeon-part": "services",
                            h3 { class: "settings-group-title", "Services" }
                            ul { class: "settings-list",
                                SettingsNavRow {
                                    label: "Services",
                                    description: svc_desc,
                                    icon: setting_icon(SettingSubpage::Services),
                                    onclick: move |_| { crate::sound::click(); open(SettingSubpage::Services) },
                                }
                            }
                        }
                    }
                }

                // Account cycling section (high-risk, gated behind Labs)
                if services.lab_enabled(LabFeature::VaultRotation) {
                    section { class: "settings-group", "data-aeon-part": "account-cycling",
                        h3 { class: "settings-group-title", "Account cycling" }
                        ul { class: "settings-list",
                            SettingsNavRow {
                                label: "Cycle account",
                                description: "Experimental vault key rotation (Labs)",
                                icon: setting_icon(SettingSubpage::VaultRotation),
                                onclick: move |_| { crate::sound::click(); open(SettingSubpage::VaultRotation) },
                            }
                        }
                    }
                }

                // Security section (`SECURITY_ITEMS` in SettingsPanel.tsx)
                section { class: "settings-group", "data-aeon-part": "security",
                    h3 { class: "settings-group-title", "Security" }
                    ul { class: "settings-list",
                        for (sub, label, description) in SECURITY_ITEMS {
                            {
                                let row_status = status_for_setting(&services, sub);
                                let status_text = row_status.as_ref().map(|s| s.text.clone());
                                let status_tone = row_status.as_ref().map(|s| s.tone).unwrap_or("muted");
                                rsx! {
                                    SettingsNavRow {
                                        key: "{label}",
                                        label,
                                        description,
                                        status: status_text,
                                        status_tone,
                                        tone: setting_tone(sub),
                                        icon: setting_icon(sub),
                                        onclick: move |_| { crate::sound::click(); open(sub) },
                                    }
                                }
                            }
                        }
                    }
                }

                // Preferences section
                {
                    let fiat_menu = use_aeon_machine::<FiatCurrencyMenuMachine>();
                    let shared_menu = try_use_context::<crate::ui::chrome::OpenMenuSignal>();
                    let fiat_open = matches!(fiat_menu.state(), FiatCurrencyMenuState::Open)
                        && shared_menu
                            .map(|m| *m.0.read() == Some("settings-fiat"))
                            .unwrap_or(true);
                    rsx! {
                crate::ui::primitives::SettingsSection {
                    title: "Preferences".to_string(),
                    part: "preferences",
                    class: if fiat_open {
                        Some("is-menu-open".to_string())
                    } else {
                        None
                    },
                    ul { class: "settings-list",
                        crate::ui::primitives::SettingsControlRow {
                            icon: Some(rsx! { PaletteIcon { size: 20 } }),
                            label: "Appearance".to_string(),
                            description: (app_pref == AppearancePreference::System)
                                .then(|| "Follows Omarchy or your system theme.".to_string()),
                            crate::ui::primitives::SettingsIconToggle {
                                aria_label: "Appearance".to_string(),
                                value: match app_pref {
                                    AppearancePreference::System => "system".to_string(),
                                    AppearancePreference::Dark => "dark".to_string(),
                                    AppearancePreference::Light => "light".to_string(),
                                },
                                on_change: {
                                    let svc_app = Arc::clone(&services);
                                    move |next: String| {
                                        let (pref, m_pref) = match next.as_str() {
                                            "dark" => (AppearancePreference::Dark, MachineAppearance::Dark),
                                            "light" => (AppearancePreference::Light, MachineAppearance::Light),
                                            _ => (AppearancePreference::System, MachineAppearance::System),
                                        };
                                        prefs_chart.send(SettingsPreferencesEvent::Choose(
                                            SettingsPreferencePath::Appearance(m_pref),
                                        ));
                                        appearance.set(pref);
                                        svc_app.save_appearance(pref);
                                    }
                                },
                                options: vec![
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "system".to_string(),
                                        label: "System".to_string(),
                                        icon: rsx! { MonitorIcon { size: 16 } },
                                    },
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "dark".to_string(),
                                        label: "Dark".to_string(),
                                        icon: rsx! { DarkModeIcon { size: 16 } },
                                    },
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "light".to_string(),
                                        label: "Light".to_string(),
                                        icon: rsx! { LightModeIcon { size: 16 } },
                                    },
                                ],
                            }
                        }

                        crate::ui::primitives::SettingsControlRow {
                            icon: Some(rsx! { CoinGlyphIcon { size: 20 } }),
                            label: "Accept".to_string(),
                            description: Some(format!("{}. {}", accepted_now.title(), accepted_now.description())),
                            crate::ui::primitives::SettingsIconToggle {
                                aria_label: "Accept".to_string(),
                                value: accepted_now.as_str().to_string(),
                                on_change: {
                                    let svc_coins = Arc::clone(&services);
                                    move |next: String| {
                                        let choice = if next == "all" {
                                            AcceptedCoins::All
                                        } else {
                                            AcceptedCoins::Bitcoin
                                        };
                                        accepted_coins.set(choice);
                                        svc_coins.save_accepted_coins(choice);
                                    }
                                },
                                options: vec![
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "bitcoin".to_string(),
                                        label: AcceptedCoins::Bitcoin.title().to_string(),
                                        icon: rsx! { CoinGlyphIcon { size: 16 } },
                                    },
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "all".to_string(),
                                        label: AcceptedCoins::All.title().to_string(),
                                        icon: rsx! {
                                            span { class: "accepted-coins-glyphs",
                                                CoinGlyphIcon { size: 12 }
                                                LtcGlyphIcon { size: 12 }
                                            }
                                        },
                                    },
                                ],
                            }
                        }

                        li {
                            class: if fiat_open { "settings-fiat-row is-menu-open" } else { "settings-fiat-row" },
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span { class: "settings-row-icon", "data-tone": "default",
                                        ArcUsdGlyphIcon { size: 20 }
                                    }
                                }
                                list_row::Label { "Currency" }
                                list_row::Description { "Currency for balances and totals." }
                                list_row::Trailing {
                                    SettingsFiatDropdown { fiat_code, menu: Some(fiat_menu) }
                                }
                            }
                        }

                        li {
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span { class: "settings-row-icon", "data-tone": "default",
                                        VolumeUpIcon { size: 20 }
                                    }
                                }
                                list_row::Label { "Sound effects" }
                                list_row::Trailing {
                                    {
                                        let svc_sfx = Arc::clone(&services);
                                        rsx! {
                                            button {
                                                r#type: "button",
                                                role: "switch",
                                                aria_checked: sfx_now,
                                                class: "settings-icon-toggle-btn settings-sfx-toggle",
                                                "data-selected": if sfx_now { Some("") } else { None },
                                                onclick: move |_| {
                                                    let next = !sfx_now;
                                                    prefs_chart.send(SettingsPreferencesEvent::Choose(
                                                        SettingsPreferencePath::Sound(next),
                                                    ));
                                                    svc_sfx.set_sfx_enabled(next);
                                                    if next {
                                                        crate::sound::play_force(crate::sound::WalletSound::Receive);
                                                    }
                                                },
                                                if sfx_now { "On" } else { "Off" }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if services.lab_enabled(LabFeature::InAppBrowser) {
                        crate::ui::primitives::SettingsControlRow {
                            icon: Some(rsx! { GlobeIcon { size: 20 } }),
                            label: "Browser".to_string(),
                            description: Some(if !in_app_browser_available {
                                "Opens apps and links in your system browser (in-app browser helper not installed).".to_string()
                            } else if in_app_browser_now {
                                "Opens apps and links in HandCash’s isolated in-app browser with BRC-100 bridge.".to_string()
                            } else {
                                "Opens apps and links in your system browser. Switch to In-app for an isolated window inside HandCash.".to_string()
                            }),
                            crate::ui::primitives::SettingsIconToggle {
                                aria_label: "Browser".to_string(),
                                value: if in_app_browser_available && in_app_browser_now {
                                    "in-app".to_string()
                                } else {
                                    "external".to_string()
                                },
                                on_change: {
                                    let svc_browser = Arc::clone(&services);
                                    move |next: String| {
                                        let use_in_app = in_app_browser_available && next == "in-app";
                                        prefs_chart.send(SettingsPreferencesEvent::Choose(
                                            SettingsPreferencePath::InAppBrowser(use_in_app),
                                        ));
                                        crate::embedded_webview::set_in_app_browser_enabled(&svc_browser, use_in_app);
                                    }
                                },
                                options: vec![
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "external".to_string(),
                                        label: "System".to_string(),
                                        icon: rsx! { LaunchIcon { size: 16 } },
                                    },
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "in-app".to_string(),
                                        label: "In-app".to_string(),
                                        icon: rsx! { GlobeIcon { size: 16 } },
                                    },
                                ],
                            }
                        }
                        }

                        crate::ui::primitives::SettingsControlRow {
                            icon: Some(rsx! { SystemUpdateIcon { size: 20 } }),
                            label: "Updates".to_string(),
                            crate::ui::primitives::SettingsIconToggle {
                                aria_label: "Updates".to_string(),
                                value: upd_mode.clone(),
                                on_change: {
                                    let svc_mode = Arc::clone(&services);
                                    move |next: String| {
                                        let _ = svc_mode.updater.mode(&next);
                                    }
                                },
                                options: vec![
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "default".to_string(),
                                        label: "Automatic".to_string(),
                                        icon: rsx! { RepeatIcon { size: 16 } },
                                    },
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "manual".to_string(),
                                        label: "Manual".to_string(),
                                        icon: rsx! { TouchAppIcon { size: 16 } },
                                    },
                                    crate::ui::primitives::SettingsIconToggleOption {
                                        value: "none".to_string(),
                                        label: "Off".to_string(),
                                        icon: rsx! { BlockIcon { size: 16 } },
                                    },
                                ],
                            }
                        }

                        li {
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span { class: "settings-row-icon", "data-tone": "default",
                                        InfoIcon { size: 20 }
                                    }
                                }
                                list_row::Label { "Version {APP_VERSION}" }
                                if !version_detail.is_empty() {
                                    list_row::Description { "{version_detail}" }
                                }
                                list_row::Trailing {
                                    {
                                        let svc_upd = Arc::clone(&services);
                                        let is_ready = upd_phase == "ready" && upd_can_install;
                                        let is_installing = upd_phase == "installing";
                                        let has_avail = upd_avail_ver.is_some() && upd_phase == "available";
                                        let btn_disabled = upd_mode == "none"
                                            || checking_update
                                            || upd_phase == "downloading"
                                            || is_installing;
                                        rsx! {
                                            button::Root {
                                                variant: button::ButtonVariant::Solid,
                                                class: "btn btn-primary settings-action-btn",
                                                disabled: btn_disabled,
                                                onclick: move |_| { crate::sound::click();
                                                    let svc_bg = Arc::clone(&svc_upd);
                                                    spawn(async move {
                                                        let res = tokio::task::spawn_blocking(move || {
                                                            if is_ready {
                                                                svc_bg.updater.install().map(|_| true)
                                                            } else if has_avail {
                                                                svc_bg.updater.download();
                                                                Ok(false)
                                                            } else {
                                                                svc_bg.updater.check(false);
                                                                Ok(false)
                                                            }
                                                        })
                                                        .await;
                                                        if matches!(res, Ok(Ok(true))) {
                                                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                                                            std::process::exit(0);
                                                        }
                                                    });
                                                },
                                                button::Label {
                                                    if is_installing {
                                                        "Restarting…"
                                                    } else if is_ready {
                                                        "Restart to update"
                                                    } else if has_avail {
                                                        "Download"
                                                    } else if checking_update {
                                                        "Checking…"
                                                    } else if upd_phase == "downloading" {
                                                        "Downloading…"
                                                    } else {
                                                        "Check update"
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

                // Apps section (gated behind DeveloperTools lab)
                if services.lab_enabled(LabFeature::DeveloperTools) {
                section { class: "settings-group", "data-aeon-part": "chart-apps",
                    h3 { class: "settings-group-title", "Apps" }
                    ul { class: "settings-list",
                        SettingsNavRow {
                            label: "Apps",
                            description: CHART_APPS_DESCRIPTION,
                            icon: setting_icon(SettingSubpage::ChartApps),
                            onclick: move |_| { crate::sound::click(); open(SettingSubpage::ChartApps) },
                        }
                    }
                }
                }

                // Support section
                section { class: "settings-group", "data-aeon-part": "support",
                    h3 { class: "settings-group-title", "Support" }
                    ul { class: "settings-list",
                        SettingsNavRow {
                            label: "Wallet health",
                            description: if alerting { String::new() } else { health_desc.clone() },
                            status: if alerting { Some(health_desc.clone()) } else { None },
                            status_tone: "warn",
                            icon: setting_icon(SettingSubpage::WalletHealth),
                            onclick: move |_| { crate::sound::click(); open(SettingSubpage::WalletHealth) },
                            trailing_end: if alerting {
                                Some(rsx! { WalletHealthAlertBadge { tone: health_alert.as_str() } })
                            } else {
                                None
                            },
                        }
                        SettingsNavRow {
                            label: "Recover from transaction",
                            description: "Claim a token or item by its txid",
                            icon: setting_icon(SettingSubpage::RecoverTx),
                            onclick: move |_| { crate::sound::click(); open(SettingSubpage::RecoverTx) },
                        }
                        SettingsNavRow {
                            label: "Session logs",
                            description: "View, copy, and upload",
                            icon: setting_icon(SettingSubpage::Logs),
                            onclick: move |_| { crate::sound::click(); open(SettingSubpage::Logs) },
                        }
                        if crate::platform::IS_DESKTOP {
                            crate::ui::primitives::SettingsControlRow {
                                icon: Some(rsx! { ScreenshotIcon { size: 20 } }),
                                label: "Screenshot".to_string(),
                                description: Some("Copy this window to the clipboard".to_string()),
                                span { class: "settings-action-stack",
                                    button::Root {
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary settings-action-btn",
                                        onclick: move |_| { crate::sound::click();
                                            spawn(async move {
                                                let _ = tokio::task::spawn_blocking(
                                                    crate::native_media_auth::capture_screenshot_to_clipboard,
                                                )
                                                .await;
                                            });
                                        },
                                        button::Label { "Take screenshot" }
                                    }
                                    crate::ui::primitives::ShortcutHint {
                                        class: Some("settings-shortcut-hint".to_string()),
                                        keys: crate::ui::primitives::screenshot_shortcut_keys(Some(crate::platform::PLATFORM))
                                            .into_iter()
                                            .map(ToString::to_string)
                                            .collect(),
                                    }
                                }
                            }
                        }
                    }
                }

                // Labs section
                section { class: "settings-group", "data-aeon-part": "labs",
                    h3 { class: "settings-group-title", "Labs" }
                    ul { class: "settings-list",
                        SettingsNavRow {
                            label: "Labs",
                            description: "Experimental features, off by default",
                            icon: setting_icon(SettingSubpage::Labs),
                            onclick: move |_| { crate::sound::click(); open(SettingSubpage::Labs) },
                        }
                    }
                }

                // About section
                section { class: "settings-group", "data-aeon-part": "about",
                    h3 { class: "settings-group-title", "About" }
                    ul { class: "settings-list",
                        SettingsNavRow {
                            label: "Updates",
                            description: "Check for updates & changelog",
                            icon: setting_icon(SettingSubpage::Updates),
                            onclick: move |_| { crate::sound::click(); open(SettingSubpage::Updates) },
                        }
                        SettingsNavRow {
                            label: "HandCash",
                            description: if crate::platform::IS_MOBILE { "Mobile wallet" } else { "Desktop wallet" },
                            icon: setting_icon(SettingSubpage::About),
                            onclick: move |_| { crate::sound::click(); open(SettingSubpage::About) },
                        }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/settings/SettingsFiatDropdown.tsx`. Shares the
/// 1:1 port of `src/components/settings/SettingsFiatDropdown.tsx`, sharing the
/// durable `fiat_code` signal with the hero `FiatCurrencyMenu`.
#[component]
pub fn SettingsFiatDropdown(
    mut fiat_code: Signal<FiatCode>,
    #[props(default)] menu: Option<AeonMachineHandle<FiatCurrencyMenuMachine>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let local_menu = use_aeon_machine::<FiatCurrencyMenuMachine>();
    let fiat_menu = menu.unwrap_or(local_menu);
    let shared_menu = try_use_context::<crate::ui::chrome::OpenMenuSignal>();
    let shared_open = shared_menu.map(|m| *m.0.read() == Some("settings-fiat"));
    let is_open = matches!(fiat_menu.state(), FiatCurrencyMenuState::Open)
        && shared_open.unwrap_or(true);
    use_effect(move || {
        if let Some(m) = shared_menu {
            if *m.0.read() != Some("settings-fiat")
                && matches!(fiat_menu.state(), FiatCurrencyMenuState::Open)
            {
                fiat_menu.send(FiatCurrencyMenuEvent::Close);
            }
        }
    });
    let state_attr = if is_open { "open" } else { "closed" };
    let current = *fiat_code.read();

    rsx! {
        div {
            class: "wallet-account-menu settings-fiat-menu",
            "data-aeon-scope": "wallet-account-menu",
            "data-aeon-state": "{state_attr}",
            onclick: move |e| e.stop_propagation(),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    if let Some(mut m) = shared_menu {
                        if *m.0.read() == Some("settings-fiat") {
                            m.0.set(None);
                        }
                    }
                    fiat_menu.send(FiatCurrencyMenuEvent::Close);
                }
            },
            button {
                r#type: "button",
                class: "wallet-hero-identity settings-fiat-trigger",
                "data-aeon-part": "trigger",
                aria_controls: "settings-fiat-dropdown",
                aria_expanded: is_open,
                aria_haspopup: "listbox",
                aria_label: "Currency: {current.iso()}",
                onclick: move |_| { crate::sound::click();
                    let next_open = !is_open;
                    if let Some(mut m) = shared_menu {
                        m.0.set(if next_open {
                            Some("settings-fiat")
                        } else {
                            None
                        });
                    }
                    if next_open {
                        if !matches!(fiat_menu.state(), FiatCurrencyMenuState::Open) {
                            fiat_menu.send(FiatCurrencyMenuEvent::Toggle);
                        }
                    } else if matches!(fiat_menu.state(), FiatCurrencyMenuState::Open) {
                        fiat_menu.send(FiatCurrencyMenuEvent::Close);
                    }
                },
                span { class: "settings-fiat-flag", aria_hidden: true,
                    crate::icons::FiatFlagIcon { code: current, size: 20 }
                }
                span { "{current.iso()}" }
                ExpandMoreIcon {
                    size: 16,
                    class: if is_open { "wallet-account-caret is-open" } else { "wallet-account-caret" },
                }
            }
            if is_open {
                section {
                    id: "settings-fiat-dropdown",
                    class: "wallet-account-dropdown settings-fiat-dropdown",
                    "data-aeon-part": "content",
                    aria_label: "Choose currency",
                    header { class: "wallet-account-heading",
                        div { strong { "Choose currency" } }
                        span { class: "wallet-account-count", "{FiatCode::ALL.len()}" }
                    }
                    ul { class: "wallet-account-list", role: "listbox", aria_label: "Government currency",
                        for opt in FiatCode::ALL {
                            {
                                let selected = opt == current;
                                let svc = Arc::clone(&services);
                                rsx! {
                                    li { key: "{opt.as_str()}", role: "none",
                                        button {
                                            r#type: "button",
                                            role: "option",
                                            aria_selected: selected,
                                            class: if selected { "wallet-account-option is-selected" } else { "wallet-account-option" },
                                            onclick: move |_| { crate::sound::click();
                                                fiat_code.set(opt);
                                                svc.save_fiat_currency(opt);
                                                if svc.current_fx_rates().rate_for(opt).is_none() {
                                                    let svc_bg = Arc::clone(&svc);
                                                    svc.engine.runtime_handle().spawn(async move {
                                                        svc_bg.refresh_fx_rates_async().await;
                                                    });
                                                }
                                                if let Some(mut m) = shared_menu {
                                                    if *m.0.read() == Some("settings-fiat") {
                                                        m.0.set(None);
                                                    }
                                                }
                                                fiat_menu.send(FiatCurrencyMenuEvent::Choose {
                                                    code: opt.as_str().to_string(),
                                                });
                                            },
                                            span { class: "wallet-account-option-lead",
                                                span { class: "settings-fiat-flag", aria_hidden: true,
                                                    crate::icons::FiatFlagIcon { code: opt, size: 22 }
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

/// Mirrors `CHART_APPS_DESCRIPTION` in `src/apps/chartFormat.ts`.
const CHART_APPS_DESCRIPTION: &str =
    "Small single-purpose apps your wallet runs itself. Not a replacement for websites.";

/// 1:1 port of `SECURITY_ITEMS` in `src/components/SettingsPanel.tsx`.
const SECURITY_ITEMS: [(SettingSubpage, &str, &str); 6] = [
    (
        SettingSubpage::Backup,
        "Recovery backup",
        "Save your phrase or key slices",
    ),
    (
        SettingSubpage::HistoryBackup,
        "History",
        "Required for recovery",
    ),
    (
        SettingSubpage::DeviceHandoff,
        "Device backup",
        "Keep a copy on your other device",
    ),
    (
        SettingSubpage::Import,
        "Import",
        "HandCash, Twetch, Yours, phrases and keys",
    ),
    (
        SettingSubpage::Unlock,
        "Unlock",
        "Device lock or HandCash password",
    ),
    (
        SettingSubpage::WipeWallet,
        "Wipe wallet",
        "Remove from this device",
    ),
];

/// Port of `settingIconFor` tone in `src/components/settings/settingIcons.tsx`.
fn setting_tone(sub: SettingSubpage) -> &'static str {
    match sub {
        SettingSubpage::WipeWallet => "danger",
        _ => "default",
    }
}

/// Port of `settingIconFor` icon in `src/components/settings/settingIcons.tsx`.
fn setting_icon(sub: SettingSubpage) -> Element {
    match sub {
        SettingSubpage::Backup | SettingSubpage::HandCashRecovery => {
            rsx! { EncryptIcon { size: 20 } }
        }
        SettingSubpage::HistoryBackup => rsx! { DownloadIcon { size: 20 } },
        SettingSubpage::DeviceHandoff => {
            rsx! { DevicesIcon { size: 20 } }
        }
        SettingSubpage::Services => rsx! { AppsIcon { size: 20 } },
        SettingSubpage::VaultRotation => rsx! { RefreshIcon { size: 20 } },
        SettingSubpage::Import | SettingSubpage::RecoverTx => rsx! { RefreshIcon { size: 20 } },
        SettingSubpage::Unlock => rsx! { LockIcon { size: 20 } },
        SettingSubpage::WipeWallet => rsx! { WarningIcon { size: 20 } },
        SettingSubpage::Updates => rsx! { SystemUpdateIcon { size: 20 } },
        SettingSubpage::About => rsx! { LaunchIcon { size: 20 } },
        SettingSubpage::Support => rsx! { InfoIcon { size: 20 } },
        SettingSubpage::Statecharts | SettingSubpage::WalletHealth => {
            rsx! { ActivityIcon { size: 20 } }
        }
        SettingSubpage::Logs => rsx! { FileIcon { size: 20 } },
        SettingSubpage::Labs => rsx! { CodeIcon { size: 20 } },
        SettingSubpage::ChartApps => rsx! { AppsIcon { size: 20 } },
    }
}

#[component]
pub fn SettingsNavRow(
    label: &'static str,
    #[props(into, default)] description: String,
    /// Live status replaces the description (`status || description` in TS).
    #[props(default)]
    status: Option<String>,
    #[props(default = "muted")] status_tone: &'static str,
    #[props(default = "default")] tone: &'static str,
    icon: Element,
    onclick: EventHandler<MouseEvent>,
    #[props(default)] trailing_end: Option<Element>,
) -> Element {
    let desc_state = if status.is_some() {
        status_tone
    } else {
        "idle"
    };
    let desc = status.unwrap_or(description);
    rsx! {
        li { class: "settings-nav-item",
            button {
                r#type: "button",
                class: "settings-nav-row",
                "data-aeon-scope": "listRow",
                "data-aeon-part": "root",
                onclick: move |evt| { crate::sound::click(); onclick.call(evt) },
                span {
                    "aria-hidden": "true",
                    "data-aeon-scope": "listRow",
                    "data-aeon-part": "leading",
                    span {
                        "aria-hidden": "true",
                        class: "settings-row-icon",
                        "data-tone": "{tone}",
                        {icon}
                    }
                }
                list_row::Label { "{label}" }
                if !desc.is_empty() {
                    list_row::Description { "data-aeon-state": "{desc_state}", "{desc}" }
                }
                if let Some(end) = trailing_end {
                    list_row::Trailing { {end} }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/settings/WalletHealthAlertBadge.tsx`.
#[component]
pub fn WalletHealthAlertBadge(tone: &'static str) -> Element {
    rsx! {
        div { class: "settings-icon-toggle wallet-health-trailing", aria_hidden: "true",
            span {
                class: "settings-icon-toggle-btn wallet-health-alert",
                "data-tone": "{tone}",
                "data-selected": "",
                WarningIcon { size: 16 }
            }
        }
    }
}

/// Live dependency-health snapshot (`subscribeDependencyHealth`).
fn use_dependency_health() -> Signal<DependencyHealthSnapshot> {
    let services = use_context::<Arc<AppServices>>();
    let mut snap = use_signal(|| services.dependency_health());
    use_future(move || {
        let svc = Arc::clone(&services);
        async move {
            let mut rx = svc.subscribe_dependency_health();
            while rx.changed().await.is_ok() {
                snap.set(rx.borrow().clone());
            }
        }
    });
    snap
}

/// Fire one probe pass on the engine runtime; `done` flips back when it lands.
fn spawn_health_refresh(services: &Arc<AppServices>, mut running: Option<Signal<bool>>) {
    if let Some(r) = running.as_mut() {
        r.set(true);
    }
    let svc = Arc::clone(services);
    let handle = svc.engine.runtime_handle().clone();
    let task = handle.spawn(async move {
        svc.refresh_dependency_health_async().await;
    });
    if let Some(mut r) = running {
        spawn(async move {
            let _ = task.await;
            r.set(false);
        });
    }
}

/// 1:1 port of `src/components/settings/WalletHealthPanel.tsx`.
#[component]
fn WalletHealthPanel(
    mut snapshot: Signal<WalletSnapshot>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let snap = use_dependency_health();
    let checking = use_signal(|| false);
    let mut heal_state = use_signal(|| "idle");
    let mut heal_summary = use_signal(|| Option::<String>::None);
    {
        let svc = Arc::clone(&services);
        use_hook(move || spawn_health_refresh(&svc, Some(checking)));
    }
    let is_checking = *checking.read();
    let view = snap.read().clone();
    let svc_btn = Arc::clone(&services);
    let svc_heal = Arc::clone(&services);
    let cur_heal_state = *heal_state.read();
    let cur_heal_msg = heal_summary.read().clone();

    rsx! {
        div { class: "nav-section-body settings-nav", "data-aeon-scope": "wallet-health",
            div { class: "connected-panel-head settings-panel-head",
                h2 { "Wallet health" }
                div {
                    class: "connected-panel-head-actions",
                    "data-aeon-part": "health-actions",
                    "data-aeon-state": if is_checking { "running" } else { "idle" },
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary settings-action-btn",
                        disabled: is_checking,
                        onclick: move |_| { crate::sound::click(); spawn_health_refresh(&svc_btn, Some(checking)) },
                        button::Label { if is_checking { "Checking…" } else { "Refresh" } }
                    }
                }
            }

            ul { class: "settings-list",
                for probe in view.probes.iter() {
                    li { key: "{probe.id}",
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Label { "{probe.label}" }
                            list_row::Description {
                                if is_checking && view.at == 0 { "…" } else { "{probe.detail}" }
                            }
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

            section { class: "settings-group", "data-aeon-part": "utxo-heal",
                h3 { class: "settings-group-title", "Local recovery" }
                ul { class: "settings-list",
                    li {
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Leading {
                                span { class: "settings-row-icon", "data-tone": "default",
                                    SystemUpdateIcon { size: 20 }
                                }
                            }
                            list_row::Label { "Heal wallet UTXOs" }
                            list_row::Description {
                                if let Some(ref msg) = cur_heal_msg {
                                    "{msg}"
                                } else {
                                    "Snapshots local UTXOs to the write-once BRC-39 archive and reconciles proofs and 1Sat provenance."
                                }
                            }
                            list_row::Trailing {
                                span {
                                    class: "status-pill status-pill-compact",
                                    "data-tone": if cur_heal_state == "done" { "ok" } else if cur_heal_state == "error" { "error" } else { "muted" },
                                    "data-aeon-state": "{cur_heal_state}",
                                    if cur_heal_state == "done" {
                                        "OK"
                                    } else if cur_heal_state == "error" {
                                        "Failed"
                                    } else {
                                        "Ready"
                                    }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary settings-action-btn",
                                    disabled: cur_heal_state == "running",
                                    "data-aeon-part": "heal-action",
                                    "data-aeon-state": "{cur_heal_state}",
                                    onclick: move |_| { crate::sound::click();
                                        if *heal_state.peek() == "running" {
                                            return;
                                        }
                                        heal_state.set("running");
                                        let svc_run = Arc::clone(&svc_heal);
                                        spawn(async move {
                                            let svc_bg = Arc::clone(&svc_run);
                                            let res = svc_run
                                                .engine
                                                .runtime_handle()
                                                .spawn(async move {
                                                    svc_bg.heal_wallet_utxos_async().await
                                                })
                                                .await
                                                .unwrap_or_else(|e| {
                                                    Err(format!("Heal task failed: {e}"))
                                                });
                                            match res {
                                                Ok(summary) => {
                                                    heal_summary.set(Some(summary.clone()));
                                                    heal_state.set("done");
                                                    snapshot.set(svc_run.read_snapshot());
                                                    toast.set(Some(ToastNotice {
                                                        title: "Wallet UTXOs healed".into(),
                                                        body: Some(summary),
                                                        tone: "success",
                                                    }));
                                                }
                                                Err(e) => {
                                                    heal_summary.set(Some(e.clone()));
                                                    heal_state.set("error");
                                                    toast.set(Some(ToastNotice {
                                                        title: "Heal failed".into(),
                                                        body: Some(e),
                                                        tone: "error",
                                                    }));
                                                }
                                            }
                                        });
                                    },
                                    button::Label {
                                        if cur_heal_state == "running" { "Healing…" } else { "Heal" }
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

/// 1:1 port of `src/components/SettingsFeatureAbout.tsx`.
#[component]
pub fn SettingsFeatureAbout(tags: &'static [&'static str], copy: &'static str) -> Element {
    rsx! {
        footer { class: "settings-feature-about", "data-aeon-scope": "feature-about",
            div { class: "settings-feature-about-tags",
                for tag in tags.iter().copied() {
                    span { key: "{tag}", class: "spec-tag", "{tag}" }
                }
            }
            p { class: "settings-feature-about-copy", "{copy}" }
        }
    }
}

/// Password re-authentication gate for revealing recovery material or rotating BRC-140 slices
/// (`src/components/WalletBackupPanel.tsx:ConfirmPasswordGate` parity).
pub(crate) use crate::ui_helpers::verify_backup_reveal_gate;

/// 1:1 port of `src/components/WalletBackupPanel.tsx`.
#[component]
pub(crate) fn WalletBackupPanel(
    profile: SessionSummary,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let has_phrase = profile.has_mnemonic;
    let mut kind = use_signal(|| "split");
    let mut revealed = use_signal(|| false);
    let mut reauth_verified = use_signal(|| false);
    let mut gate_pw = use_signal(String::new);
    let mut gate_err = use_signal(|| Option::<String>::None);
    let mut copied = use_signal(|| false);
    let mut brc140_set = use_signal(|| Option::<Brc140IssuedSet>::None);
    let mut brc140_err = use_signal(|| Option::<String>::None);
    let mut saved_slices = use_signal(BTreeSet::<usize>::new);

    let cur_kind = *kind.read();
    let needs_password = !services.is_no_device_lock();
    let is_unlocked = services.current_session_summary().is_some();
    let is_revealed = *revealed.read() && is_unlocked && (!needs_password || *reauth_verified.read());
    let can_confirm = *copied.read();
    let phrase_val = if is_revealed && cur_kind == "phrase" {
        services.current_mnemonic()
    } else {
        None
    };
    let key_val = if is_revealed && cur_kind == "key" {
        services.current_root_key_hex()
    } else {
        None
    };
    let svc_reveal = Arc::clone(&services);
    let svc_confirm_phrase = Arc::clone(&services);
    let svc_confirm_key = Arc::clone(&services);
    let svc_confirm_split = Arc::clone(&services);
    let svc_rotate_split = Arc::clone(&services);

    rsx! {
        div {
            class: "nav-section-body settings-scroll",
            "data-aeon-scope": "wallet-backup",
            "data-aeon-state": if is_revealed { "revealed" } else { "idle" },
            p { class: "settings-hint",
                "Recommended: save two of three key slices in separate accounts or apps you control; HandCash receives none. A 24-word recovery phrase is also available."
            }
            div { class: "backup-format-tabs", role: "tablist", aria_label: "Recovery formats",
                button {
                    r#type: "button",
                    role: "tab",
                    aria_selected: if cur_kind == "split" { "true" } else { "false" },
                    class: if cur_kind == "split" { "btn btn-primary" } else { "btn btn-ghost" },
                    onclick: move |_| { crate::sound::click();
                        revealed.set(false);
                        reauth_verified.set(false);
                        gate_pw.set(String::new());
                        gate_err.set(None);
                        brc140_set.set(None);
                        copied.set(false);
                        kind.set("split");
                    },
                    "Key slices (Recommended)"
                }
                button {
                    r#type: "button",
                    role: "tab",
                    aria_selected: if cur_kind == "phrase" { "true" } else { "false" },
                    class: if cur_kind == "phrase" { "btn btn-primary" } else { "btn btn-ghost" },
                    disabled: !has_phrase,
                    onclick: move |_| { crate::sound::click();
                        revealed.set(false);
                        reauth_verified.set(false);
                        gate_pw.set(String::new());
                        gate_err.set(None);
                        brc140_set.set(None);
                        copied.set(false);
                        kind.set("phrase");
                    },
                    "Recovery phrase"
                }
                button {
                    r#type: "button",
                    role: "tab",
                    aria_selected: if cur_kind == "key" { "true" } else { "false" },
                    class: if cur_kind == "key" { "btn btn-primary" } else { "btn btn-ghost" },
                    onclick: move |_| { crate::sound::click();
                        revealed.set(false);
                        reauth_verified.set(false);
                        gate_pw.set(String::new());
                        gate_err.set(None);
                        brc140_set.set(None);
                        copied.set(false);
                        kind.set("key");
                    },
                    "Emergency key"
                }
            }

            if !is_revealed {
                form {
                    class: "confirm-password-gate",
                    "data-aeon-scope": "reveal-recovery",
                    onsubmit: move |e| {
                        e.prevent_default();
                        gate_err.set(None);
                        let pw = gate_pw.read().clone();
                        match verify_backup_reveal_gate(&svc_reveal, &pw) {
                            Ok(()) => {
                                gate_pw.set(String::new());
                                reauth_verified.set(true);
                                copied.set(false);
                                if *kind.read() == "split" && brc140_set.read().is_none() {
                                    match svc_reveal.load_or_issue_brc140_set() {
                                        Ok(set) => {
                                            brc140_err.set(None);
                                            brc140_set.set(Some(set));
                                        }
                                        Err(e) => brc140_err.set(Some(e)),
                                    }
                                }
                                revealed.set(true);
                            }
                            Err(err) => {
                                reauth_verified.set(false);
                                revealed.set(false);
                                gate_err.set(Some(err));
                            }
                        }
                    },
                    div { class: "confirm-password-copy",
                        h3 { class: "confirm-password-title", "Show recovery material" }
                        p { class: "confirm-password-lede",
                            if needs_password {
                                "Confirm your HandCash password before revealing recovery keys on this screen."
                            } else {
                                "No device password is set on this wallet. Confirm to show recovery material."
                            }
                        }
                    }
                    if needs_password {
                        PasswordField {
                            id: "reveal-recovery-password",
                            label: "HandCash password",
                            placeholder: "Your password",
                            value: gate_pw,
                        }
                    }
                    if let Some(ref err) = *gate_err.read() {
                        p { class: "error", role: "alert", "{err}" }
                    }
                    div {
                        class: "actions",
                        "data-aeon-part": "reveal-actions",
                        "data-aeon-state": "idle",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            button_type: "submit",
                            class: "btn btn-primary",
                            disabled: needs_password && gate_pw.read().trim().is_empty(),
                            button::Label {
                                if cur_kind == "split" {
                                    "Show slices"
                                } else if cur_kind == "phrase" {
                                    "Show phrase"
                                } else {
                                    "Show key"
                                }
                            }
                        }
                    }
                }
            }

            if is_revealed && cur_kind == "split" {
                if let Some(set) = brc140_set.read().clone() {
                    {
                        let threshold = set.threshold;
                        let saved_count = saved_slices.read().len();
                        let split_ready = saved_count >= threshold;
                        rsx! {
                            KeySliceList {
                                set,
                                saved_indices: saved_slices,
                                toast,
                                on_rotate: move |_| {
                                    if !svc_rotate_split.is_no_device_lock() && !*reauth_verified.read() {
                                        revealed.set(false);
                                        brc140_set.set(None);
                                        gate_err.set(Some("Confirm your password before rotating slices.".into()));
                                        return;
                                    }
                                    match svc_rotate_split.rotate_brc140_set() {
                                        Ok(new_set) => {
                                            saved_slices.set(BTreeSet::new());
                                            brc140_set.set(Some(new_set));
                                            toast.set(Some(ToastNotice {
                                                title: "New slice set issued".into(),
                                                body: Some("Previous slices will no longer combine with this set.".into()),
                                                tone: "info",
                                            }));
                                        }
                                        Err(e) => toast.set(Some(ToastNotice {
                                            title: "Rotate failed".into(),
                                            body: Some(e),
                                            tone: "error",
                                        })),
                                    }
                                },
                            }
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: !split_ready,
                                    onclick: move |_| { crate::sound::click();
                                        svc_confirm_split.mark_keys_backup_confirmed("split");
                                        revealed.set(false);
                                        toast.set(Some(ToastNotice {
                                            title: "Keys backup saved".into(),
                                            body: Some("History backup is next if you have not done it yet.".into()),
                                            tone: "success",
                                        }));
                                        nav_child.set(Some(NavChild::Setting(SettingSubpage::HistoryBackup)));
                                    },
                                    button::Label { "Done — slices saved" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click();
                                        revealed.set(false);
                                    },
                                    button::Label { "Hide" }
                                }
                            }
                        }
                    }
                } else if let Some(ref err) = *brc140_err.read() {
                    p { class: "error", role: "alert", "{err}" }
                }
            }

            if let Some(ref phrase) = phrase_val {
                {
                    let words: Vec<String> = phrase
                        .split_whitespace()
                        .map(ToString::to_string)
                        .collect();
                    let p_copy = phrase.clone();
                    rsx! {
                        div { class: "split-backup-shares",
                            p { class: "settings-hint", "Keep these words private." }
                            ol { class: "recovery-phrase-grid",
                                for (i, word) in words.iter().enumerate() {
                                    li { key: "{i}-{word}",
                                        span { class: "recovery-phrase-index", "{i + 1}." }
                                        " {word}"
                                    }
                                }
                            }
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click();
                                        if crate::state::copy_secret_to_clipboard(&p_copy).is_ok() {
                                            copied.set(true);
                                            toast.set(Some(ToastNotice {
                                                title: "Copied".into(),
                                                body: Some("Recovery phrase copied — clipboard auto-clears in 60s.".into()),
                                                tone: "success",
                                            }));
                                        }
                                    },
                                    button::Label { "Copy" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: !can_confirm,
                                    onclick: move |_| { crate::sound::click();
                                        svc_confirm_phrase.mark_keys_backup_confirmed("phrase");
                                        revealed.set(false);
                                        toast.set(Some(ToastNotice {
                                            title: "Keys backup saved".into(),
                                            body: Some("History backup is next if you have not done it yet.".into()),
                                            tone: "success",
                                        }));
                                        nav_child.set(Some(NavChild::Setting(SettingSubpage::HistoryBackup)));
                                    },
                                    button::Label { "I’ve saved my phrase" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click();
                                        revealed.set(false);
                                        copied.set(false);
                                    },
                                    button::Label { "Hide" }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref rk) = key_val {
                {
                    let rk_copy = rk.clone();
                    rsx! {
                        div { class: "split-backup-shares",
                            p { class: "settings-hint", "Keep this key private." }
                            p { class: "mono backup-root-key", "{rk}" }
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click();
                                        if crate::state::copy_secret_to_clipboard(&rk_copy).is_ok() {
                                            copied.set(true);
                                            toast.set(Some(ToastNotice {
                                                title: "Copied".into(),
                                                body: Some("Emergency key copied — clipboard auto-clears in 60s.".into()),
                                                tone: "success",
                                            }));
                                        }
                                    },
                                    button::Label { "Copy" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: !can_confirm,
                                    onclick: move |_| { crate::sound::click();
                                        svc_confirm_key.mark_keys_backup_confirmed("key");
                                        revealed.set(false);
                                        toast.set(Some(ToastNotice {
                                            title: "Keys backup saved".into(),
                                            body: Some("History backup is next if you have not done it yet.".into()),
                                            tone: "success",
                                        }));
                                        nav_child.set(Some(NavChild::Setting(SettingSubpage::HistoryBackup)));
                                    },
                                    button::Label { "I’ve saved my key" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click();
                                        revealed.set(false);
                                        copied.set(false);
                                    },
                                    button::Label { "Hide" }
                                }
                            }
                        }
                    }
                }
            }

            SettingsFeatureAbout {
                tags: &["BRC-140", "BRC-157", "BRC-75"],
                copy: "Any two slices from one set restore the wallet. Only Replace slice set creates a new set.",
            }
        }
    }
}

/// 1:1 port of `src/components/UnlockSettingsPanel.tsx` + `src/components/ConfirmPasswordGate.tsx`.
#[component]
fn UnlockSettingsPanel(mut toast: Signal<Option<ToastNotice>>) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut mode = use_signal(|| "overview");
    let mut gate_input = use_signal(String::new);
    let mut gate_verified_pw = use_signal(|| Option::<String>::None);
    let mut new_pw = use_signal(String::new);
    let mut confirm_pw = use_signal(String::new);
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut device_busy = use_signal(|| false);
    let mut rev = use_signal(|| 0u64);
    let _ = *rev.read();

    let cur_mode = *mode.read();
    let no_lock = services.is_no_device_lock();
    let has_mem_pw = services.has_memorable_password();
    let dev_status = services.device_auth_status();
    let device_available = dev_status.available;
    let has_device = services.vault_has_device_factor();
    let device_label = dev_status
        .biometry_label
        .unwrap_or_else(|| "Fingerprint / device lock".to_string());
    let busy = *device_busy.read();

    if cur_mode == "change-password" && gate_verified_pw.read().is_none() {
        let svc_gate = Arc::clone(&services);
        let pw_len = gate_input.read().len();
        return rsx! {
            div {
                class: "settings-detail settings-detail-compact settings-scroll",
                "data-aeon-scope": "settings-unlock",
                div {
                    class: "confirm-password-gate",
                    "data-aeon-scope": "confirm-password",
                    "data-aeon-state": "idle",
                    "data-factor": "password",
                    div { class: "confirm-password-copy",
                        h3 { class: "confirm-password-title", "Change password" }
                        p { class: "confirm-password-lede", "Confirm your current password to change it." }
                    }
                    form {
                        class: "settings-form settings-form-compact",
                        onsubmit: move |e| {
                            e.prevent_default();
                            error_msg.set(None);
                            let entered = gate_input.read().clone();
                            match svc_gate.verify_password(&entered) {
                                Ok(()) => {
                                    gate_input.set(String::new());
                                    gate_verified_pw.set(Some(entered));
                                }
                                Err(err) => error_msg.set(Some(err)),
                            }
                        },
                        PasswordField {
                            id: "unlock-change-password",
                            label: "HandCash password",
                            placeholder: "Your unlock password",
                            value: gate_input,
                        }
                        if let Some(ref err) = *error_msg.read() {
                            p { class: "error", role: "alert", "{err}" }
                        }
                        div { class: "actions",
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                button_type: "submit",
                                class: "btn btn-primary",
                                disabled: pw_len < 8,
                                button::Label { "Continue" }
                            }
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: move |_| { crate::sound::click();
                                    gate_input.set(String::new());
                                    error_msg.set(None);
                                    mode.set("overview");
                                },
                                button::Label { "Cancel" }
                            }
                        }
                    }
                }
            }
        };
    }

    if cur_mode == "change-password" {
        let svc_change = Arc::clone(&services);
        let new_empty = new_pw.read().is_empty();
        return rsx! {
            div {
                class: "settings-detail settings-detail-compact settings-scroll",
                "data-aeon-scope": "settings-unlock",
                "data-aeon-state": "change-password",
                div { class: "confirm-password-copy",
                    h3 { class: "confirm-password-title", "Choose a new password" }
                    p { class: "confirm-password-lede",
                        "This HandCash password is separate from your phone or computer unlock."
                    }
                }
                form {
                    class: "settings-form settings-form-compact",
                    "data-aeon-part": "factor-form",
                    "data-aeon-state": "idle",
                    onsubmit: move |e| {
                        e.prevent_default();
                        error_msg.set(None);
                        let np = new_pw.read().clone();
                        let cp = confirm_pw.read().clone();
                        if np != cp {
                            error_msg.set(Some("Passwords do not match".into()));
                            return;
                        }
                        if let Some(err) = handcash_primitives::vault::password_policy_error(&np) {
                            error_msg.set(Some(err));
                            return;
                        }
                        let cur = gate_verified_pw.read().clone().unwrap_or_default();
                        match svc_change.change_password(&cur, &np) {
                            Ok(()) => {
                                new_pw.set(String::new());
                                confirm_pw.set(String::new());
                                gate_verified_pw.set(None);
                                mode.set("overview");
                                let next = *rev.read() + 1;
                                rev.set(next);
                                toast.set(Some(ToastNotice {
                                    title: "Password updated".into(),
                                    body: None,
                                    tone: "success",
                                }));
                            }
                            Err(err) => error_msg.set(Some(err)),
                        }
                    },
                    PasswordField {
                        id: "settings-new-password",
                        label: "New password",
                        placeholder: "10+ chars, letter and number",
                        value: new_pw,
                    }
                    PasswordField {
                        id: "settings-confirm-password",
                        label: "Confirm password",
                        placeholder: "Type it again",
                        value: confirm_pw,
                    }
                    if let Some(ref err) = *error_msg.read() {
                        p { class: "error", role: "alert", "{err}" }
                    }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            button_type: "submit",
                            class: "btn btn-primary",
                            disabled: new_empty,
                            button::Label { "Update password" }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click();
                                new_pw.set(String::new());
                                confirm_pw.set(String::new());
                                gate_verified_pw.set(None);
                                error_msg.set(None);
                                mode.set("overview");
                            },
                            button::Label { "Back" }
                        }
                    }
                }
            }
        };
    }

    if cur_mode == "enable-device" {
        let svc_en = Arc::clone(&services);
        let pw_empty = gate_input.read().is_empty();
        return rsx! {
            div {
                class: "settings-detail settings-detail-compact settings-scroll",
                "data-aeon-scope": "settings-unlock",
                "data-aeon-state": "enable-device",
                div { class: "confirm-password-copy",
                    h3 { class: "confirm-password-title", "Enable {device_label}" }
                    p { class: "confirm-password-lede",
                        "Confirm your HandCash password to enroll this device."
                    }
                }
                form {
                    class: "settings-form settings-form-compact",
                    onsubmit: move |e| {
                        e.prevent_default();
                        if *device_busy.read() {
                            return;
                        }
                        error_msg.set(None);
                        let entered = gate_input.read().clone();
                        device_busy.set(true);
                        let svc = Arc::clone(&svc_en);
                        spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                svc.enable_device_unlock(&entered, "Enable device unlock")
                            })
                            .await;
                            device_busy.set(false);
                            match res {
                                Ok(Ok(())) => {
                                    gate_input.set(String::new());
                                    mode.set("overview");
                                    let next = *rev.read() + 1;
                                    rev.set(next);
                                    toast.set(Some(ToastNotice {
                                        title: "Device unlock enabled".into(),
                                        body: None,
                                        tone: "success",
                                    }));
                                }
                                Ok(Err(err)) => error_msg.set(Some(err)),
                                Err(err) => error_msg.set(Some(format!("Device unlock failed: {err}"))),
                            }
                        });
                    },
                    PasswordField {
                        id: "settings-enable-device-password",
                        label: "HandCash password",
                        placeholder: "Your current password",
                        value: gate_input,
                    }
                    if let Some(ref err) = *error_msg.read() {
                        p { class: "error", role: "alert", "{err}" }
                    }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            button_type: "submit",
                            class: "btn btn-primary",
                            disabled: pw_empty || busy,
                            button::Label { if busy { "Working…" } else { "Enable" } }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            disabled: busy,
                            onclick: move |_| { crate::sound::click();
                                gate_input.set(String::new());
                                error_msg.set(None);
                                mode.set("overview");
                            },
                            button::Label { "Back" }
                        }
                    }
                }
            }
        };
    }

    if cur_mode == "set-password" {
        let svc_set = Arc::clone(&services);
        let new_empty = new_pw.read().is_empty();
        return rsx! {
            div {
                class: "settings-detail settings-detail-compact settings-scroll",
                "data-aeon-scope": "settings-unlock",
                "data-aeon-state": "set-password",
                div { class: "confirm-password-copy",
                    h3 { class: "confirm-password-title", "Add a HandCash password" }
                    p { class: "confirm-password-lede",
                        "Backup unlock without biometrics; confirm with this device first."
                    }
                }
                form {
                    class: "settings-form settings-form-compact",
                    "data-aeon-part": "factor-form",
                    "data-aeon-state": "idle",
                    onsubmit: move |e| {
                        e.prevent_default();
                        error_msg.set(None);
                        let np = new_pw.read().clone();
                        let cp = confirm_pw.read().clone();
                        if np != cp {
                            error_msg.set(Some("Passwords do not match".into()));
                            return;
                        }
                        match svc_set.set_password_from_open(&np) {
                            Ok(()) => {
                                new_pw.set(String::new());
                                confirm_pw.set(String::new());
                                mode.set("overview");
                                let next = *rev.read() + 1;
                                rev.set(next);
                                toast.set(Some(ToastNotice {
                                    title: "HandCash password added".into(),
                                    body: None,
                                    tone: "success",
                                }));
                            }
                            Err(err) => error_msg.set(Some(err)),
                        }
                    },
                    PasswordField {
                        id: "settings-set-password",
                        label: "HandCash password",
                        placeholder: "10+ chars, letter and number",
                        value: new_pw,
                    }
                    PasswordField {
                        id: "settings-set-password-confirm",
                        label: "Confirm password",
                        placeholder: "Type it again",
                        value: confirm_pw,
                    }
                    if let Some(ref err) = *error_msg.read() {
                        p { class: "error", role: "alert", "{err}" }
                    }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            button_type: "submit",
                            class: "btn btn-primary",
                            disabled: new_empty,
                            button::Label { "Save password" }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click();
                                new_pw.set(String::new());
                                confirm_pw.set(String::new());
                                error_msg.set(None);
                                mode.set("overview");
                            },
                            button::Label { "Back" }
                        }
                    }
                }
            }
        };
    }

    rsx! {
        div {
            class: "settings-detail settings-detail-compact settings-scroll",
            "data-aeon-scope": "settings-unlock",
            "data-aeon-state": "overview",
            div { class: "confirm-password-copy",
                h3 { class: "confirm-password-title", "Unlock" }
                p { class: "confirm-password-lede",
                    if no_lock {
                        "This device opens the wallet without a prompt. Add a password any time."
                    } else {
                        "Use device unlock, a HandCash password, or both. Keep at least one."
                    }
                }
            }
            ul { class: "settings-list",
                li {
                    {
                        let svc_dev_en = Arc::clone(&services);
                        let svc_dev_dis = Arc::clone(&services);
                        rsx! {
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span { class: "settings-row-icon", "data-tone": "default",
                                        FingerprintIcon { size: 20 }
                                    }
                                }
                                list_row::Label { "{device_label}" }
                                list_row::Description {
                                    if !device_available {
                                        "Not available on this device"
                                    } else if has_device {
                                        "On · unlocks this device"
                                    } else {
                                        "Off · enable fingerprint or device lock"
                                    }
                                }
                                if device_available {
                                    list_row::Trailing {
                                        if has_device {
                                            button::Root {
                                                variant: button::ButtonVariant::Ghost,
                                                class: "btn btn-ghost",
                                                disabled: !has_mem_pw || busy,
                                                onclick: move |_| { crate::sound::click();
                                                    error_msg.set(None);
                                                    match svc_dev_dis.disable_device_unlock() {
                                                        Ok(()) => {
                                                            let next = *rev.read() + 1;
                                                            rev.set(next);
                                                            toast.set(Some(ToastNotice {
                                                                title: "Device unlock disabled".into(),
                                                                body: None,
                                                                tone: "success",
                                                            }));
                                                        }
                                                        Err(err) => error_msg.set(Some(err)),
                                                    }
                                                },
                                                button::Label { "Disable" }
                                            }
                                        } else {
                                            button::Root {
                                                variant: button::ButtonVariant::Solid,
                                                class: "btn btn-primary",
                                                disabled: busy,
                                                onclick: move |_| { crate::sound::click();
                                                    error_msg.set(None);
                                                    if no_lock {
                                                        if *device_busy.read() {
                                                            return;
                                                        }
                                                        device_busy.set(true);
                                                        let svc = Arc::clone(&svc_dev_en);
                                                        spawn(async move {
                                                            let res = tokio::task::spawn_blocking(move || {
                                                                svc.enable_device_unlock_from_open("Enable device unlock")
                                                            })
                                                            .await;
                                                            device_busy.set(false);
                                                            match res {
                                                                Ok(Ok(())) => {
                                                                    let next = *rev.read() + 1;
                                                                    rev.set(next);
                                                                    toast.set(Some(ToastNotice {
                                                                        title: "Device unlock enabled".into(),
                                                                        body: None,
                                                                        tone: "success",
                                                                    }));
                                                                }
                                                                Ok(Err(err)) => error_msg.set(Some(err)),
                                                                Err(err) => error_msg.set(Some(format!("Device unlock failed: {err}"))),
                                                            }
                                                        });
                                                    } else {
                                                        gate_input.set(String::new());
                                                        mode.set("enable-device");
                                                    }
                                                },
                                                button::Label { if busy { "Working…" } else { "Enable" } }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                li {
                    list_row::Root { "data-aeon-layout": "control",
                        list_row::Leading {
                            span { class: "settings-row-icon", "data-tone": "default",
                                LockIcon { size: 20 }
                            }
                        }
                        list_row::Label { "HandCash password" }
                        list_row::Description {
                            if no_lock {
                                "Off · no prompt on this device"
                            } else if has_mem_pw {
                                "On · separate from device lock"
                            } else {
                                "Off"
                            }
                        }
                        list_row::Trailing {
                            if has_mem_pw {
                                div { class: "actions",
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost",
                                        onclick: move |_| { crate::sound::click();
                                            error_msg.set(None);
                                            gate_input.set(String::new());
                                            gate_verified_pw.set(None);
                                            mode.set("change-password");
                                        },
                                        button::Label { "Change" }
                                    }
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost",
                                        disabled: true,
                                        button::Label { "Remove" }
                                    }
                                }
                            } else {
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: !no_lock,
                                    onclick: move |_| { crate::sound::click();
                                        error_msg.set(None);
                                        new_pw.set(String::new());
                                        confirm_pw.set(String::new());
                                        mode.set("set-password");
                                    },
                                    button::Label { "Add" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/AboutHandCashPanel.tsx`.
#[component]
fn UpdatesPanel(mut nav_child: Signal<Option<NavChild>>) -> Element {
    let services = use_context::<std::sync::Arc<AppServices>>();
    let status = services.updater.status();
    let phase = status.get("phase").and_then(|v| v.as_str()).unwrap_or("idle").to_string();
    let avail_ver = status.get("availableVersion").and_then(|v| v.as_str()).map(ToString::to_string);
    let error = status.get("error").and_then(|v| v.as_str()).map(ToString::to_string);
    let can_install = status.get("canInstall").and_then(|v| v.as_bool()).unwrap_or(false);
    let svc_check = std::sync::Arc::clone(&services);
    let svc_dl = std::sync::Arc::clone(&services);
    let svc_inst = std::sync::Arc::clone(&services);
    let changelog = include_str!("../../../../../CHANGELOG.md");
    let recent_lines: String = changelog.lines().take(60).collect::<Vec<_>>().join("\n");
    rsx! {
        section { class: "settings-subpage",
            h2 { class: "settings-subpage-title", "Updates" }
            p { class: "settings-row-desc", "Installed version: v{APP_VERSION}" }
            p { class: "settings-row-desc", "Status: {phase}" }
            if let Some(ref v) = avail_ver {
                p { class: "settings-row-desc", "Available: v{v}" }
            }
            if let Some(ref e) = error {
                p { class: "settings-row-desc", "{e}" }
            }
            div { class: "settings-actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    onclick: move |_| {
                        crate::sound::click();
                        let svc_bg = std::sync::Arc::clone(&svc_check);
                        spawn(async move {
                            let _ = tokio::task::spawn_blocking(move || svc_bg.updater.check(false)).await;
                        });
                    },
                    button::Label { "Check for updates" }
                }
                if phase == "available" {
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        onclick: move |_| {
                            crate::sound::click();
                            let svc_bg = std::sync::Arc::clone(&svc_dl);
                            spawn(async move {
                                let _ = tokio::task::spawn_blocking(move || svc_bg.updater.download()).await;
                            });
                        },
                        button::Label { "Download update" }
                    }
                }
                if phase == "ready" && can_install {
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        onclick: move |_| {
                            crate::sound::click();
                            let svc_bg = std::sync::Arc::clone(&svc_inst);
                            spawn(async move {
                                if matches!(tokio::task::spawn_blocking(move || svc_bg.updater.install()).await, Ok(Ok(_))) {
                                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                                    std::process::exit(0);
                                }
                            });
                        },
                        button::Label { "Restart to update" }
                    }
                }
            }
            h3 { class: "settings-group-title", "Changelog" }
            pre { class: "settings-changelog", "{recent_lines}" }
        }
    }
}

#[component]
fn AboutHandCashPanel(mut nav_child: Signal<Option<NavChild>>) -> Element {
    let dev_tools_enabled = try_use_context::<Arc<AppServices>>()
        .map(|s| s.lab_enabled(LabFeature::DeveloperTools))
        .unwrap_or(false);
    rsx! {
        div {
            class: "nav-section-body settings-scroll about-handcash",
            "data-aeon-scope": "about-handcash",
            p { class: "settings-hint about-handcash-lead",
                "Your Bitcoin SV keys stay here; you approve app access through the local bridge."
            }
            div { class: "about-handcash-body",
                p { "HandCash cannot recover your funds if you lose this device without a backup." }
            }
            section { class: "settings-group", "data-aeon-part": "app",
                h3 { class: "settings-group-title", "This app" }
                ul { class: "settings-list",
                    li {
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Leading {
                                span { class: "settings-row-icon", "data-tone": "default",
                                    InfoIcon { size: 20 }
                                }
                            }
                            list_row::Label { "Version" }
                            list_row::Trailing {
                                span { class: "settings-row-desc mono", "{APP_VERSION}" }
                            }
                        }
                    }
                    if dev_tools_enabled {
                    SettingsNavRow {
                        label: "Statecharts",
                        description: "The state machines behind each flow",
                        icon: setting_icon(SettingSubpage::Statecharts),
                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::Statecharts))) },
                    }
                    }
                }
            }
        }
    }
}

/// Settings child panels (Recovery backup, Import BRC-38/BRC-39, Unlock/Password, Wallet health, About, History backup, Wipe wallet, Device handoff, HandCash Recovery, Sign-in email, Chart apps).
#[component]
pub fn SettingSubpagePanel(
    subpage: SettingSubpage,
    profile: SessionSummary,
    snap: WalletSnapshot,
    mut snapshot: Signal<WalletSnapshot>,
    app_machine: AeonMachineHandle<AppMachine>,
    nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();

    match subpage {
        SettingSubpage::Backup => rsx! {
            WalletBackupPanel {
                profile,
                nav_child,
                toast,
            }
        },
        SettingSubpage::Import => {
            let svc_import = Arc::clone(&services);
            rsx! {
                crate::ui::import::ImportPanel {}
                div { class: "nav-child-panel", style: "display: flex; flex-direction: column; gap: 14px; margin-top: 16px;",
                    h3 { "Import BRC-38 / BRC-39 backup" }
                    p { class: "settings-row-desc",
                        "Merge an encrypted .brc39 backup or a BRC-38 JSON backup into this account's SQLite WAL store. Existing outputs and proven items are never removed."
                    }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            onclick: move |_| { crate::sound::click();
                                let svc_import = Arc::clone(&svc_import);
                                spawn(async move {
                                    if let Some(path) = crate::platform::pick_file_async(
                                        Some("History Backup (.brc39 / .json)"),
                                        &["brc39", "json"],
                                    )
                                    .await
                                    {
                                        match std::fs::read(&path)
                                            .map_err(|e| e.to_string())
                                            .and_then(|bytes| svc_import.restore_brc39_backup_bytes(&bytes, None))
                                        {
                                            Ok(msg) => {
                                                snapshot.set(svc_import.read_snapshot());
                                                toast.set(Some(ToastNotice {
                                                    title: "Import complete".into(),
                                                    body: Some(msg),
                                                    tone: "success",
                                                }));
                                            }
                                            Err(e) => toast.set(Some(ToastNotice {
                                                title: "Import failed".into(),
                                                body: Some(e),
                                                tone: "error",
                                            })),
                                        }
                                    }
                                });
                            },
                            DownloadIcon { size: 16 }
                            button::Label { "Choose backup file (.brc39 / .json)" }
                        }
                    }
                }
            }
        }
        SettingSubpage::Unlock => rsx! {
            UnlockSettingsPanel { toast }
        },
        SettingSubpage::WalletHealth => rsx! {
            WalletHealthPanel { snapshot, toast }
        },
        SettingSubpage::Support => rsx! {
            crate::ui::support::SupportAssistantPanel {
                profile,
                snap,
                nav_child,
                toast,
            }
        },
        SettingSubpage::Updates => rsx! {
            UpdatesPanel { nav_child }
        },
        SettingSubpage::About => rsx! {
            AboutHandCashPanel { nav_child }
        },
        SettingSubpage::Labs => rsx! {
            LabsPanel {}
        },
        SettingSubpage::Logs => rsx! {
            LogViewerPanel { toast }
        },
        SettingSubpage::Statecharts => rsx! {
            StatechartsPanel { profile, snap }
        },
        SettingSubpage::RecoverTx => rsx! {
            RecoverTxPanel { snapshot, toast }
        },
        SettingSubpage::HandCashRecovery => rsx! {
            HandCashRecoveryPanel {
                profile,
                nav_child,
                toast,
            }
        },
        SettingSubpage::HistoryBackup => rsx! {
            HistoryBackupPanel {
                profile,
                snapshot,
                nav_child,
                toast,
            }
        },
        SettingSubpage::DeviceHandoff => rsx! {
            DeviceHandoffPanel { nav_child, toast }
        },
        SettingSubpage::Services => rsx! {
            ServicesSettingsPanel {
                profile,
                nav_child,
                toast,
            }
        },
        SettingSubpage::VaultRotation => rsx! {
            VaultRotationPanel {
                profile,
                nav_child,
                toast,
            }
        },
        SettingSubpage::WipeWallet => rsx! {
            WipeWalletPanel {
                snap,
                snapshot,
                app_machine,
                nav_child,
                toast,
            }
        },
        SettingSubpage::ChartApps => rsx! {
            ChartAppsPanel { toast }
        },
    }
}

fn apply_vault_rotation_event(
    services: &AppServices,
    event: handcash_machines::vault_migration::VaultRotationEvent,
    success_title: &'static str,
    success_body: Option<&'static str>,
    error_title: &'static str,
    mut rev: Signal<u64>,
    mut toast: Signal<Option<ToastNotice>>,
) {
    let Some(mut journal) = crate::vault_rotation::read_vault_migration_journal(services) else {
        toast.set(Some(ToastNotice {
            title: error_title.into(),
            body: Some("No active vault rotation journal was found.".into()),
            tone: "error",
        }));
        return;
    };
    match handcash_machines::vault_migration::transition_vault_rotation(&journal.state, event) {
        Ok(next) => {
            journal.state = next;
            match crate::vault_rotation::write_vault_migration_journal(services, &journal) {
                Ok(()) => {
                    let next_rev = *rev.read() + 1;
                    rev.set(next_rev);
                    toast.set(Some(ToastNotice {
                        title: success_title.into(),
                        body: success_body.map(str::to_string),
                        tone: "info",
                    }));
                }
                Err(err) => toast.set(Some(ToastNotice {
                    title: "Failed to save rotation state".into(),
                    body: Some(err),
                    tone: "error",
                })),
            }
        }
        Err(err) => toast.set(Some(ToastNotice {
            title: error_title.into(),
            body: Some(err),
            tone: "error",
        })),
    }
}

/// Full profile bubble (avatar/logo, name, verified badge, short ID) for a service provider identity key.
#[component]
fn ServiceProviderBubble(
    chain: String,
    identity_key: String,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let is_handcash = crate::service_directory::HANDCASH_PINNED_ROOT_KEYS
        .iter()
        .any(|r| r.eq_ignore_ascii_case(&identity_key))
        || crate::service_directory::is_handcash_wallet_storage_identity_key(&identity_key);
    let resolved = services.resolve_issuer_display(&chain, &identity_key, None, true);
    let state: &'static str = if is_handcash { "listed" } else { resolved.state };
    let label = if is_handcash {
        if resolved.state == "listed" && !resolved.label.trim().is_empty() {
            resolved.label.clone()
        } else {
            "HandCash".to_string()
        }
    } else if matches!(resolved.state, "listed" | "verified" | "imitation" | "shared-name")
        && !resolved.label.trim().is_empty()
    {
        resolved.label.clone()
    } else {
        String::new()
    };
    let fp = crate::ui::primitives::profile_fingerprint(&identity_key);
    let title = if label.is_empty() {
        format!("Profile ID {identity_key}")
    } else if state == "listed" {
        format!("{label} · Profile ID {identity_key} · Verified by HandCash.")
    } else {
        format!("{label} · Profile ID {identity_key}")
    };
    rsx! {
        span {
            class: "identity-pill",
            "data-aeon-part": "issuer",
            "data-aeon-state": state,
            "data-has-lead": "",
            title: "{title}",
            span { class: "identity-pill-lead",
                if let Some(ref src) = resolved.image_url {
                    crate::ui::artwork::ArtworkImage {
                        class: "identity-pill-image",
                        src: src.clone(),
                        width: 16,
                        height: 16,
                    }
                } else if is_handcash {
                    img {
                        class: "identity-pill-image",
                        src: "{crate::icons::handcash_mark_png_data_uri()}",
                        "aeon-image": crate::icons::handcash_mark_image_attr(),
                        width: "16",
                        height: "16",
                        alt: "HandCash",
                        draggable: "false",
                    }
                } else {
                    crate::ui::primitives::ProfileIdenticon { id: identity_key.clone(), size: 10 }
                }
            }
            if !label.is_empty() {
                span { class: "identity-pill-label", "{label}" }
            }
            crate::ui::collectables::IssuerTrustBadge { state }
            span { class: "identity-pill-id mono", "{fp.short}" }
        }
    }
}

/// Connected wallet services — verified HandCash IDs & URLs by default, with per-service provider overrides.
#[component]
fn ServicesSettingsPanel(
    profile: SessionSummary,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    #[derive(Clone)]
    struct ServicesDraft {
        rev: u64,
        hist: String,
        ws: String,
        mb: String,
        ov: String,
    }
    let services = use_context::<Arc<AppServices>>();

    let chain = if profile.chain.eq_ignore_ascii_case("test") { "test" } else { "main" };
    let root_id = crate::service_directory::HANDCASH_SERVICE_ROOT_KEY;
    let default_storage_id = crate::service_directory::default_handcash_wallet_storage_identity_key(chain);
    let default_storage_url = if chain == "main" {
        crate::service_directory::BOOTSTRAP_WALLET_STORAGE_URL_MAIN
    } else {
        crate::service_directory::BOOTSTRAP_WALLET_STORAGE_URL_TEST
    };

    let hist_prefs = services.load_history_backup_prefs();
    let hist_cur = hist_prefs.effective_base_url().to_string();
    let hist_service_key = hist_prefs
        .service_identity_key
        .as_deref()
        .map(str::trim)
        .filter(|k| crate::service_directory::is_compressed_pubkey_hex(k))
        .map(str::to_ascii_lowercase);
    let hist_is_file_only = hist_cur.is_empty();
    let hist_is_default = !hist_is_file_only
        && (crate::service_directory::KNOWN_HANDCASH_BACKUP_ORIGINS
            .iter()
            .any(|o| hist_cur.eq_ignore_ascii_case(o))
            || hist_service_key.as_deref().is_some_and(|k| {
                crate::service_directory::HANDCASH_PINNED_ROOT_KEYS
                    .iter()
                    .any(|r| r.eq_ignore_ascii_case(k))
            }));
    let hist_resolved_url = if hist_is_file_only {
        "File-only (no cloud URL)".to_string()
    } else {
        crate::service_directory::resolve_history_backup_url(&services, &hist_cur)
    };
    let hist_active_id: Option<String> = if hist_is_default {
        Some(root_id.to_string())
    } else {
        hist_service_key.clone()
    };

    let ws_override = crate::service_directory::configured_wallet_storage_override(&services);
    let ws_is_default = ws_override.is_none();
    let ws_active_id: Option<String> = if ws_is_default {
        Some(default_storage_id.to_string())
    } else {
        ws_override
            .as_deref()
            .filter(|v| crate::service_directory::is_compressed_pubkey_hex(v))
            .map(str::to_ascii_lowercase)
    };
    let ws_resolved_url = if ws_is_default {
        let res = crate::service_directory::resolve_wallet_storage_endpoint(
            &services,
            Some(default_storage_id),
            Some(default_storage_url),
            chain,
        );
        if res.url.is_empty() { default_storage_url.to_string() } else { res.url }
    } else if let Some(ref custom) = ws_override {
        if crate::service_directory::is_compressed_pubkey_hex(custom) {
            let res = crate::service_directory::resolve_wallet_storage_endpoint(
                &services,
                Some(custom),
                None,
                chain,
            );
            if res.url.is_empty() {
                "Resolves via services directory".to_string()
            } else {
                res.url
            }
        } else {
            custom.clone()
        }
    } else {
        default_storage_url.to_string()
    };

    let mb_override = crate::service_directory::configured_messagebox_provider(&services);
    let mb_cur = crate::messagebox::default_messagebox_base(&services);
    let mb_is_default = mb_override.is_none();
    let mb_active_id: Option<String> = if mb_is_default {
        Some(root_id.to_string())
    } else {
        mb_override
            .as_deref()
            .filter(|v| crate::service_directory::is_compressed_pubkey_hex(v))
            .map(str::to_ascii_lowercase)
    };

    let ov_cur = crate::service_directory::configured_services_overlay_url(&services);
    let ov_is_default = ov_cur == crate::service_directory::DEFAULT_SERVICES_OVERLAY_URL;

    let ov_cur_init = ov_cur.clone();
    let mut drafts = use_signal(move || ServicesDraft {
        rev: 0,
        hist: if hist_is_default || hist_is_file_only {
            root_id.to_string()
        } else if let Some(k) = hist_service_key {
            k
        } else {
            hist_cur.clone()
        },
        ws: ws_override.unwrap_or_else(|| default_storage_id.to_string()),
        mb: mb_override.unwrap_or_else(|| root_id.to_string()),
        ov: if ov_is_default {
            root_id.to_string()
        } else {
            ov_cur_init
        },
    });
    let _ = drafts.read().rev;

    rsx! {
        div { class: "nav-section-body settings-detail settings-scroll", "data-aeon-scope": "services",
            p { class: "settings-hint",
                "Connected wallet services use verified HandCash identity keys and handcash.io/services endpoints by default."
            }
            div {
                "data-aeon-part": "services-change-warning",
                style: "display:flex;flex-direction:column;gap:4px;padding:10px 12px;border-radius:10px;border:1px solid rgba(245,158,11,0.45);background:rgba(245,158,11,0.12);margin-bottom:12px;",
                span { style: "font-size:12px;font-weight:700;color:#f59e0b;", "Warning: changing service providers" }
                span { style: "font-size:11px;line-height:1.45;opacity:0.86;",
                    "Only override these if you run or trust your own BRC-100 infrastructure. Misconfigured or untrusted endpoints can break history sync, peer messaging, and payments, or expose metadata. Keep the verified HandCash identities unless you know what you are doing."
                }
            }

            // 1. History backup
            crate::ui::primitives::SettingsSection { title: "History backup".to_string(), part: "service-history",
                div { class: "settings-form settings-form-compact",
                    div { style: "display:flex;align-items:center;gap:8px;flex-wrap:wrap;",
                        if let Some(ref active_id) = hist_active_id {
                            ServiceProviderBubble {
                                chain: chain.to_string(),
                                identity_key: active_id.clone(),
                            }
                        } else if !hist_is_file_only {
                            span { class: "field-hint", style: "margin:0;", "Custom" }
                        }
                        span { class: "field-hint mono", style: "margin:0;word-break:break-all;", "{hist_resolved_url}" }
                    }
                    input {
                        class: "settings-control-input settings-control-input-block",
                        r#type: "text",
                        placeholder: "Identity pubkey (02/03…) or https://handcash.io/services",
                        value: "{drafts.read().hist}",
                        oninput: move |e| drafts.write().hist = e.value(),
                    }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            onclick: {
                                let svc = Arc::clone(&services);
                                move |_| {
                                    let val = drafts.read().hist.trim().to_string();
                                    if val.is_empty()
                                        || crate::service_directory::HANDCASH_PINNED_ROOT_KEYS
                                            .iter()
                                            .any(|r| r.eq_ignore_ascii_case(&val))
                                    {
                                        let mut p = svc.load_history_backup_prefs();
                                        p.base_url = crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string();
                                        p.service_identity_key = Some(root_id.to_string());
                                        svc.save_history_backup_prefs(&p);
                                        {
                                            let mut d = drafts.write();
                                            d.hist = root_id.to_string();
                                            d.rev += 1;
                                        }
                                        toast.set(Some(ToastNotice { title: "History backup updated".into(), body: None, tone: "success" }));
                                    } else if crate::service_directory::is_compressed_pubkey_hex(&val) {
                                        let lower = val.to_ascii_lowercase();
                                        let resolved = crate::service_directory::resolve_service_endpoint(
                                            &svc,
                                            &crate::service_directory::ServiceEndpointQuery {
                                                identity_key: lower.clone(),
                                                service_type: crate::service_directory::HANDCASH_BACKUP_SERVICE_ID.to_string(),
                                                chain: None,
                                                fallback_url: None,
                                            },
                                        );
                                        match crate::native_services::validate_history_backup_url(&resolved.url) {
                                            Ok(norm) => {
                                                let mut p = svc.load_history_backup_prefs();
                                                p.base_url = norm;
                                                p.service_identity_key = Some(lower.clone());
                                                svc.save_history_backup_prefs(&p);
                                                {
                                                    let mut d = drafts.write();
                                                    d.hist = lower;
                                                    d.rev += 1;
                                                }
                                                toast.set(Some(ToastNotice { title: "History backup updated".into(), body: None, tone: "success" }));
                                            }
                                            Err(_) => toast.set(Some(ToastNotice {
                                                title: "Unknown service ID".into(),
                                                body: Some("No history backup URL resolved for that identity key. Enter an https:// URL or configure a services directory.".into()),
                                                tone: "error",
                                            })),
                                        }
                                    } else {
                                        match crate::native_services::validate_history_backup_url(&val) {
                                            Ok(norm) => {
                                                let mut p = svc.load_history_backup_prefs();
                                                let is_hc = crate::service_directory::KNOWN_HANDCASH_BACKUP_ORIGINS
                                                    .iter()
                                                    .any(|o| norm.eq_ignore_ascii_case(o));
                                                if is_hc {
                                                    p.base_url = crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string();
                                                    p.service_identity_key = Some(root_id.to_string());
                                                    svc.save_history_backup_prefs(&p);
                                                    drafts.write().hist = root_id.to_string();
                                                } else {
                                                    p.base_url = norm.clone();
                                                    p.service_identity_key = None;
                                                    svc.save_history_backup_prefs(&p);
                                                    drafts.write().hist = norm;
                                                }
                                                drafts.write().rev += 1;
                                                toast.set(Some(ToastNotice { title: "History backup updated".into(), body: None, tone: "success" }));
                                            }
                                            Err(e) => toast.set(Some(ToastNotice { title: "Invalid provider".into(), body: Some(e), tone: "error" })),
                                        }
                                    }
                                }
                            },
                            button::Label { "Save" }
                        }
                        if !hist_is_default {
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: {
                                    let svc = Arc::clone(&services);
                                    move |_| {
                                        let mut p = svc.load_history_backup_prefs();
                                        p.base_url = crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string();
                                        p.service_identity_key = Some(root_id.to_string());
                                        svc.save_history_backup_prefs(&p);
                                        {
                                            let mut d = drafts.write();
                                            d.hist = root_id.to_string();
                                            d.rev += 1;
                                        }
                                        toast.set(Some(ToastNotice { title: "Reset to HandCash".into(), body: None, tone: "info" }));
                                    }
                                },
                                button::Label { "Use HandCash" }
                            }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| nav_child.set(Some(NavChild::Setting(SettingSubpage::HistoryBackup))),
                            button::Label { "Backup options" }
                        }
                    }
                }
            }

            // 2. Wallet storage
            crate::ui::primitives::SettingsSection { title: "Wallet storage".to_string(), part: "service-wallet-storage",
                div { class: "settings-form settings-form-compact",
                    div { style: "display:flex;align-items:center;gap:8px;flex-wrap:wrap;",
                        if let Some(ref active_id) = ws_active_id {
                            ServiceProviderBubble {
                                chain: chain.to_string(),
                                identity_key: active_id.clone(),
                            }
                        } else {
                            span { class: "field-hint", style: "margin:0;", "Custom" }
                        }
                        span { class: "field-hint mono", style: "margin:0;word-break:break-all;", "{ws_resolved_url}" }
                    }
                    input {
                        class: "settings-control-input settings-control-input-block",
                        r#type: "text",
                        placeholder: "Identity pubkey (02/03…) or https://handcash.io/services/v1/wallet-storage",
                        value: "{drafts.read().ws}",
                        oninput: move |e| drafts.write().ws = e.value(),
                    }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            onclick: {
                                let svc = Arc::clone(&services);
                                move |_| {
                                    let val = drafts.read().ws.trim().to_string();
                                    match crate::service_directory::set_wallet_storage_provider(&svc, Some(&val)) {
                                        Ok(saved) => {
                                            {
                                                let mut d = drafts.write();
                                                d.ws = saved.unwrap_or_else(|| default_storage_id.to_string());
                                                d.rev += 1;
                                            }
                                            toast.set(Some(ToastNotice { title: "Wallet storage updated".into(), body: None, tone: "success" }));
                                        }
                                        Err(e) => toast.set(Some(ToastNotice { title: "Invalid provider".into(), body: Some(e.into()), tone: "error" })),
                                    }
                                }
                            },
                            button::Label { "Save" }
                        }
                        if !ws_is_default {
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: {
                                    let svc = Arc::clone(&services);
                                    move |_| {
                                        let _ = crate::service_directory::set_wallet_storage_provider(&svc, None);
                                        {
                                            let mut d = drafts.write();
                                            d.ws = default_storage_id.to_string();
                                            d.rev += 1;
                                        }
                                        toast.set(Some(ToastNotice { title: "Reset to HandCash".into(), body: None, tone: "info" }));
                                    }
                                },
                                button::Label { "Use HandCash" }
                            }
                        }
                    }
                }
            }

            // 3. Messagebox
            crate::ui::primitives::SettingsSection { title: "Messagebox".to_string(), part: "service-messagebox",
                div { class: "settings-form settings-form-compact",
                    div { style: "display:flex;align-items:center;gap:8px;flex-wrap:wrap;",
                        if let Some(ref active_id) = mb_active_id {
                            ServiceProviderBubble {
                                chain: chain.to_string(),
                                identity_key: active_id.clone(),
                            }
                        } else {
                            span { class: "field-hint", style: "margin:0;", "Custom" }
                        }
                        span { class: "field-hint mono", style: "margin:0;word-break:break-all;", "{mb_cur}" }
                    }
                    input {
                        class: "settings-control-input settings-control-input-block",
                        r#type: "text",
                        placeholder: "Identity pubkey (02/03…) or https://handcash.io/services/v1/messagebox",
                        value: "{drafts.read().mb}",
                        oninput: move |e| drafts.write().mb = e.value(),
                    }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            onclick: {
                                let svc = Arc::clone(&services);
                                move |_| {
                                    let val = drafts.read().mb.trim().to_string();
                                    match crate::service_directory::set_messagebox_provider(&svc, Some(&val)) {
                                        Ok(saved) => {
                                            {
                                                let mut d = drafts.write();
                                                d.mb = saved.unwrap_or_else(|| root_id.to_string());
                                                d.rev += 1;
                                            }
                                            toast.set(Some(ToastNotice { title: "Messagebox updated".into(), body: None, tone: "success" }));
                                        }
                                        Err(e) => toast.set(Some(ToastNotice { title: "Invalid provider".into(), body: Some(e.into()), tone: "error" })),
                                    }
                                }
                            },
                            button::Label { "Save" }
                        }
                        if !mb_is_default {
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: {
                                    let svc = Arc::clone(&services);
                                    move |_| {
                                        let _ = crate::service_directory::set_messagebox_provider(&svc, None);
                                        {
                                            let mut d = drafts.write();
                                            d.mb = root_id.to_string();
                                            d.rev += 1;
                                        }
                                        toast.set(Some(ToastNotice { title: "Reset to HandCash".into(), body: None, tone: "info" }));
                                    }
                                },
                                button::Label { "Use HandCash" }
                            }
                        }
                    }
                }
            }

            // 4. Services directory
            crate::ui::primitives::SettingsSection { title: "Services directory".to_string(), part: "service-overlay",
                div { class: "settings-form settings-form-compact",
                    div { style: "display:flex;align-items:center;gap:8px;flex-wrap:wrap;",
                        if ov_is_default {
                            ServiceProviderBubble {
                                chain: chain.to_string(),
                                identity_key: root_id.to_string(),
                            }
                        } else {
                            span { class: "field-hint", style: "margin:0;", "Custom" }
                        }
                        span { class: "field-hint mono", style: "margin:0;word-break:break-all;", "{ov_cur}" }
                    }
                    input {
                        class: "settings-control-input settings-control-input-block",
                        r#type: "text",
                        placeholder: "Identity pubkey (02/03…) or https://handcash.io/services",
                        value: "{drafts.read().ov}",
                        oninput: move |e| drafts.write().ov = e.value(),
                    }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            onclick: {
                                let svc = Arc::clone(&services);
                                move |_| {
                                    let val = drafts.read().ov.trim().to_string();
                                    match crate::service_directory::set_services_overlay_url(&svc, Some(&val)) {
                                        Ok(norm) => {
                                            {
                                                let mut d = drafts.write();
                                                d.ov = if norm == crate::service_directory::DEFAULT_SERVICES_OVERLAY_URL {
                                                    root_id.to_string()
                                                } else {
                                                    norm
                                                };
                                                d.rev += 1;
                                            }
                                            toast.set(Some(ToastNotice { title: "Services directory updated".into(), body: None, tone: "success" }));
                                        }
                                        Err(_) => toast.set(Some(ToastNotice { title: "Invalid provider".into(), body: Some("Enter a valid https:// URL or HandCash identity key.".into()), tone: "error" })),
                                    }
                                }
                            },
                            button::Label { "Save" }
                        }
                        if !ov_is_default {
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: {
                                    let svc = Arc::clone(&services);
                                    move |_| {
                                        let _ = crate::service_directory::set_services_overlay_url(&svc, None);
                                        {
                                            let mut d = drafts.write();
                                            d.ov = root_id.to_string();
                                            d.rev += 1;
                                        }
                                        toast.set(Some(ToastNotice { title: "Reset to HandCash".into(), body: None, tone: "info" }));
                                    }
                                },
                                button::Label { "Use HandCash" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Vault root key rotation status, retired vaults, and pending incoming account transfers.
#[component]
fn VaultRotationPanel(
    profile: SessionSummary,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    use handcash_machines::vault_migration::{
        VaultRotationEvent, VaultRotationPauseReason, VaultRotationPhase,
    };

    let services = use_context::<Arc<AppServices>>();
    if !services.lab_enabled(LabFeature::VaultRotation) {
        return rsx! {
            div { class: "nav-section-body settings-detail settings-scroll", "data-aeon-scope": "vault-rotation",
                h2 { "Cycle account" }
                p { class: "settings-hint",
                    "Cycle account (vault key rotation) is high-risk and disabled by default. Enable \"Cycle account (Vault rotation)\" in Settings → Labs to inspect it."
                }
                div { class: "actions",
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| nav_child.set(Some(NavChild::Setting(SettingSubpage::Labs))),
                        button::Label { "Open Labs" }
                    }
                }
            }
        };
    }
    let mut rev = use_signal(|| 0u64);
    let _ = *rev.read();

    let active_journal = crate::vault_rotation::read_vault_migration_journal(&services)
        .filter(|j| j.state.phase != VaultRotationPhase::Idle);
    let retired = crate::vault_rotation::list_retired_vault_keys(&services);
    let backup_confirmed = services.is_keys_backup_confirmed();
    let active_retired = crate::vault_rotation::is_vault_retired(&services, &profile.identity_key);
    let history_prefs = services.load_history_backup_prefs();
    let history_cloud = history_prefs.is_cloud_enabled();
    let local_archive_count = services.list_local_brc39_archive().len();
    let now_u64 = crate::state::now_ms().max(0) as u64;
    let pending_transfers =
        crate::vault_rotation::try_list_pending_incoming_transfers(&services, now_u64);

    let scope_state = match active_journal.as_ref() {
        Some(j) if j.state.is_paused() => "paused",
        Some(j) => j.state.phase.as_str(),
        None if active_retired => "retired",
        None => "idle",
    };
    let (badge_label, badge_tone) = match active_journal.as_ref() {
        Some(j) if j.state.is_paused() => ("Paused", "warn"),
        Some(j) if j.state.phase == VaultRotationPhase::Promoted => ("Promoted", "ok"),
        Some(j) if j.state.phase == VaultRotationPhase::Aborted => ("Aborted", "muted"),
        Some(j) => (j.state.phase.label(), "ok"),
        None if active_retired => ("Read-only", "error"),
        None => ("Unavailable", "muted"),
    };
    let is_paused = active_journal.as_ref().is_some_and(|j| j.state.is_paused());
    let is_terminal = active_journal.as_ref().is_some_and(|j| j.state.is_terminal());
    let is_pausable = active_journal
        .as_ref()
        .is_some_and(|j| j.state.phase.is_pausable());
    let phase_line = active_journal.as_ref().map(|j| {
        if let Some(reason) = j.state.pause_reason {
            format!(
                "Phase: {} (paused: {}) · {} journaled sweep item(s)",
                j.state.phase.label(),
                reason.as_str(),
                j.items.len()
            )
        } else {
            format!(
                "Phase: {} · {} journaled sweep item(s)",
                j.state.phase.label(),
                j.items.len()
            )
        }
    });
    let rotation_error = active_journal.as_ref().and_then(|j| j.state.error.clone());
    let dust_count = active_journal
        .as_ref()
        .map(|j| j.uneconomical_outpoints.len())
        .unwrap_or(0);

    let history_detail = if history_cloud {
        format!("Cloud URL configured · {local_archive_count} local snapshot(s).")
    } else if local_archive_count > 0 {
        format!("File-only mode · {local_archive_count} local snapshot(s).")
    } else {
        "No local BRC-39 snapshots saved yet.".to_string()
    };
    let (history_badge, history_tone) = if history_cloud {
        ("Configured", "ok")
    } else if local_archive_count > 0 {
        ("Local only", "muted")
    } else {
        ("Optional", "muted")
    };

    let retired_title = if retired.is_empty() {
        "Retired vaults (read-only)".to_string()
    } else {
        format!("Retired vaults ({})", retired.len())
    };
    let pending_title = match &pending_transfers {
        Ok(list) if !list.is_empty() => {
            format!("Pending incoming account transfers ({})", list.len())
        }
        _ => "Pending incoming account transfers".to_string(),
    };

    let svc_pause = Arc::clone(&services);
    let svc_resume = Arc::clone(&services);
    let svc_abort = Arc::clone(&services);

    rsx! {
        div {
            class: "nav-section-body settings-scroll",
            "data-aeon-scope": "vault-rotation",
            "data-aeon-state": "{scope_state}",
            p { class: "settings-hint",
                "Vault rotation is temporarily unavailable while we finish the automated sweep flow. Your wallet and recovery backups work as normal."
            }

            section { class: "settings-group", "data-aeon-part": "rotation-status",
                h3 { class: "settings-group-title", "Root key rotation" }
                ul { class: "settings-list",
                    li {
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Leading {
                                span {
                                    class: "settings-row-icon",
                                    "data-tone": if active_retired { "danger" } else { "default" },
                                    if is_paused || active_retired {
                                        WarningIcon { size: 18 }
                                    } else {
                                        RefreshIcon { size: 18 }
                                    }
                                }
                            }
                            list_row::Label { "Rotation status" }
                            list_row::Description {
                                if let Some(ref line) = phase_line {
                                    "{line}"
                                } else {
                                    "No rotation in progress. Rotating moves all accounts to a new root key and keeps your previous vault read-only for audit and recovery."
                                }
                            }
                            list_row::Trailing {
                                span {
                                    class: "status-pill status-pill-compact",
                                    "data-tone": badge_tone,
                                    "{badge_label}"
                                }
                            }
                        }
                    }
                }

                if let Some(ref err) = rotation_error {
                    p {
                        class: "settings-row-desc",
                        role: "alert",
                        "data-tone": "error",
                        "data-aeon-state": "warn",
                        style: "margin: 0; padding: 0 8px;",
                        "Note: {err}"
                    }
                }

                if dust_count > 0 {
                    p {
                        class: "settings-row-desc",
                        style: "margin: 0; padding: 0 8px;",
                        "Dust / uneconomical UTXOs left on retired vault: {dust_count}"
                    }
                }

                if active_journal.is_some() && !is_terminal {
                    div {
                        "data-aeon-part": "rotation-controls",
                        style: "display: flex; flex-wrap: wrap; gap: 8px; padding: 4px 8px 0;",
                        if is_paused {
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary settings-action-btn",
                                onclick: move |_| { crate::sound::click();
                                    apply_vault_rotation_event(
                                        &svc_resume,
                                        VaultRotationEvent::Resume,
                                        "Vault rotation resumed",
                                        None,
                                        "Cannot resume rotation",
                                        rev,
                                        toast,
                                    );
                                },
                                button::Label { "Resume rotation" }
                            }
                        } else if is_pausable {
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost settings-action-btn",
                                onclick: move |_| { crate::sound::click();
                                    apply_vault_rotation_event(
                                        &svc_pause,
                                        VaultRotationEvent::Pause {
                                            reason: VaultRotationPauseReason::User,
                                            error: None,
                                        },
                                        "Vault rotation paused",
                                        None,
                                        "Cannot pause rotation",
                                        rev,
                                        toast,
                                    );
                                },
                                button::Label { "Pause" }
                            }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-danger settings-action-btn",
                            onclick: move |_| { crate::sound::click();
                                apply_vault_rotation_event(
                                    &svc_abort,
                                    VaultRotationEvent::Abort {
                                        reason: Some("Aborted by user".into()),
                                    },
                                    "Vault rotation aborted",
                                    Some("Your existing vault remains active."),
                                    "Cannot abort rotation",
                                    rev,
                                    toast,
                                );
                            },
                            button::Label { "Abort rotation" }
                        }
                    }
                }

                if active_journal.is_none() {
                    ul { class: "settings-list", "data-aeon-part": "prerequisites",
                        li {
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span { class: "settings-row-icon", "data-tone": "default",
                                        EncryptIcon { size: 18 }
                                    }
                                }
                                list_row::Label { "Recovery backup" }
                                list_row::Description {
                                    if backup_confirmed {
                                        "Current recovery backup is confirmed on this device."
                                    } else {
                                        "Confirm your recovery phrase or key slices before rotating."
                                    }
                                }
                                list_row::Trailing {
                                    span {
                                        class: "status-pill status-pill-compact",
                                        "data-tone": if backup_confirmed { "ok" } else { "warn" },
                                        if backup_confirmed { "Confirmed" } else { "Required" }
                                    }
                                }
                            }
                        }
                        li {
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span {
                                        class: "settings-row-icon",
                                        "data-tone": if active_retired { "danger" } else { "default" },
                                        LockIcon { size: 18 }
                                    }
                                }
                                list_row::Label { "Active vault" }
                                list_row::Description {
                                    if active_retired {
                                        "This vault is retired (read-only) and cannot sign or spend."
                                    } else {
                                        "Active vault can sign and prepare a staged replacement."
                                    }
                                }
                                list_row::Trailing {
                                    span {
                                        class: "status-pill status-pill-compact",
                                        "data-tone": if active_retired { "error" } else { "ok" },
                                        if active_retired { "Retired" } else { "Writable" }
                                    }
                                }
                            }
                        }
                        li {
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span { class: "settings-row-icon", "data-tone": "default",
                                        DownloadIcon { size: 18 }
                                    }
                                }
                                list_row::Label { "History backup (BRC-39)" }
                                list_row::Description { "{history_detail}" }
                                list_row::Trailing {
                                    span {
                                        class: "status-pill status-pill-compact",
                                        "data-tone": history_tone,
                                        "{history_badge}"
                                    }
                                }
                            }
                        }
                        li {
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span { class: "settings-row-icon", "data-tone": "default",
                                        ActivityIcon { size: 18 }
                                    }
                                }
                                list_row::Label { "Automated sweep wizard" }
                                list_row::Description {
                                    "Sweep execution and promotion are gated until holding & confirmation checks run in Rust."
                                }
                                list_row::Trailing {
                                    span {
                                        class: "status-pill status-pill-compact",
                                        "data-tone": "muted",
                                        "Coming soon"
                                    }
                                }
                            }
                        }
                    }

                    div {
                        "data-aeon-part": "rotation-actions",
                        style: "display: flex; flex-wrap: wrap; gap: 8px; padding: 4px 8px 0;",
                        if !backup_confirmed {
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary settings-action-btn",
                                onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::Backup))) },
                                button::Label { "Confirm recovery backup" }
                            }
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost settings-action-btn",
                                onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::WalletHealth))) },
                                button::Label { "Check wallet health" }
                            }
                        } else {
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary settings-action-btn",
                                onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::WalletHealth))) },
                                button::Label { "Check wallet health" }
                            }
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost settings-action-btn",
                                onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::HistoryBackup))) },
                                button::Label { "History backup" }
                            }
                        }
                    }
                }
            }

            section { class: "settings-group", "data-aeon-part": "retired-vaults",
                h3 { class: "settings-group-title", "{retired_title}" }
                if retired.is_empty() {
                    p { class: "settings-row-desc",
                        "No retired vaults on this device. Completed rotations keep your previous vault here read-only for audit and recovery — retired vaults are never auto-wiped and cannot spend or sign."
                    }
                } else {
                    ul { class: "settings-list",
                        for ik in retired.iter() {
                            {
                                let short = truncate_mid(ik, 8);
                                rsx! {
                                    li { key: "{ik}",
                                        list_row::Root { "data-aeon-layout": "control",
                                            list_row::Leading {
                                                span { class: "settings-row-icon", "data-tone": "default",
                                                    LockIcon { size: 18 }
                                                }
                                            }
                                            list_row::Label {
                                                span { class: "mono", "{short}" }
                                            }
                                            list_row::Description {
                                                "Kept for audit · cannot spend or sign"
                                            }
                                            list_row::Trailing {
                                                span {
                                                    class: "status-pill status-pill-compact",
                                                    "data-tone": "muted",
                                                    "Read-only"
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

            section { class: "settings-group", "data-aeon-part": "pending-transfers",
                h3 { class: "settings-group-title", "{pending_title}" }
                match pending_transfers {
                    Err(err) => rsx! {
                        p {
                            class: "settings-row-desc",
                            role: "alert",
                            "data-tone": "error",
                            "data-aeon-state": "warn",
                            "{err}"
                        }
                    },
                    Ok(pending) if pending.is_empty() => rsx! {
                        p { class: "settings-row-desc",
                            "No pending incoming transfers. Account transfers sent by another identity wait here for your explicit Accept or Decline decision and never auto-activate."
                        }
                    },
                    Ok(pending) => rsx! {
                        ul { class: "settings-list",
                            for offer in pending {
                                {
                                    let offer_key = offer.transfer_id.clone();
                                    let tid_accept = offer.transfer_id.clone();
                                    let tid_decline = offer.transfer_id.clone();
                                    let from_short = truncate_mid(&offer.from_identity_key, 8);
                                    let summary = offer
                                        .asset_summary
                                        .as_deref()
                                        .unwrap_or("No asset summary provided")
                                        .to_string();
                                    let account_name = offer.account_name.clone();
                                    let svc_accept = Arc::clone(&services);
                                    let svc_decline = Arc::clone(&services);
                                    rsx! {
                                        li { key: "{offer_key}",
                                            list_row::Root { "data-aeon-layout": "control",
                                                list_row::Leading {
                                                    span { class: "settings-row-icon", "data-tone": "default",
                                                        DevicesIcon { size: 18 }
                                                    }
                                                }
                                                list_row::Label { "{account_name}" }
                                                list_row::Description {
                                                    "From {from_short} · {summary}"
                                                }
                                                list_row::Trailing {
                                                    div {
                                                        style: "display: flex; align-items: center; gap: 6px; flex-shrink: 0;",
                                                        button::Root {
                                                            variant: button::ButtonVariant::Solid,
                                                            class: "btn btn-primary settings-action-btn",
                                                            onclick: move |_| { crate::sound::click();
                                                                match crate::vault_rotation::decide_incoming_transfer(
                                                                    &svc_accept,
                                                                    &tid_accept,
                                                                    true,
                                                                    true,
                                                                    None,
                                                                ) {
                                                                    Ok(updated) => {
                                                                        let next_rev = *rev.read() + 1;
                                                                        rev.set(next_rev);
                                                                        toast.set(Some(ToastNotice {
                                                                            title: format!("Accepted {}", updated.account_name),
                                                                            body: Some("Approved for import. It will not activate automatically until import completes.".into()),
                                                                            tone: "success",
                                                                        }));
                                                                    }
                                                                    Err(err) => toast.set(Some(ToastNotice {
                                                                        title: "Transfer decision failed".into(),
                                                                        body: Some(err),
                                                                        tone: "error",
                                                                    })),
                                                                }
                                                            },
                                                            button::Label { "Accept" }
                                                        }
                                                        button::Root {
                                                            variant: button::ButtonVariant::Ghost,
                                                            class: "btn btn-ghost settings-action-btn",
                                                            onclick: move |_| { crate::sound::click();
                                                                match crate::vault_rotation::decide_incoming_transfer(
                                                                    &svc_decline,
                                                                    &tid_decline,
                                                                    false,
                                                                    true,
                                                                    None,
                                                                ) {
                                                                    Ok(updated) => {
                                                                        let next_rev = *rev.read() + 1;
                                                                        rev.set(next_rev);
                                                                        toast.set(Some(ToastNotice {
                                                                            title: format!("Declined {}", updated.account_name),
                                                                            body: None,
                                                                            tone: "info",
                                                                        }));
                                                                    }
                                                                    Err(err) => toast.set(Some(ToastNotice {
                                                                        title: "Transfer decision failed".into(),
                                                                        body: Some(err),
                                                                        tone: "error",
                                                                    })),
                                                                }
                                                            },
                                                            button::Label { "Decline" }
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

            SettingsFeatureAbout {
                tags: &["BRC-39", "BRC-249"],
                copy: "Vault rotation stages a replacement root key and keeps the retired vault read-only for audit and recovery. Incoming account transfers stay behind explicit approval.",
            }
        }
    }
}

/// 1:1 port of `src/components/RecoverFromTxPanel.tsx`: scans a txid for 1-sat outputs
/// paying this wallet and claims them into the wallet's `1sat` basket + BRC-150 verifier.
#[component]
fn RecoverTxPanel(
    mut snapshot: Signal<WalletSnapshot>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    #[derive(Clone, Default)]
    struct RecoverTxUi {
        txid: String,
        busy: bool,
        claiming: bool,
        result: Option<Result<RecoverScan, String>>,
        bnt_status: Option<Result<String, String>>,
    }
    let services = use_context::<Arc<AppServices>>();
    let svc_scan = Arc::clone(&services);
    let mut ui = use_signal(RecoverTxUi::default);
    let is_busy = ui.read().busy;
    let is_claiming = ui.read().claiming;
    let txid_val = ui.read().txid.clone();
    let state = if is_claiming {
        "claiming"
    } else if is_busy {
        "scanning"
    } else {
        "idle"
    };
    let current = ui.read().result.clone();
    rsx! {
        div {
            class: "nav-child-panel",
            "data-aeon-scope": "settings-recover-tx",
            "data-aeon-state": state,
            style: "display: flex; flex-direction: column; gap: 12px;",
            h3 { "Recover from transaction" }
            p { class: "settings-row-desc",
                "Paste the sender's transaction id to find 1-sat items or BNT/IPT token outputs in it. Scanning only reads the chain; claiming adds matched items to your wallet."
            }
            input {
                class: "mono",
                placeholder: "64-character transaction id",
                value: "{txid_val}",
                oninput: move |e| {
                    let mut st = ui.write();
                    st.result = None;
                    st.bnt_status = None;
                    st.txid = e.value();
                },
            }
            div { class: "actions", style: "display: flex; gap: 8px;",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    disabled: is_busy || is_claiming || txid_val.trim().is_empty(),
                    onclick: move |_| { crate::sound::click();
                        let svc = Arc::clone(&svc_scan);
                        let raw = ui.read().txid.clone();
                        {
                            let mut st = ui.write();
                            st.busy = true;
                            st.result = None;
                            st.bnt_status = None;
                        }
                        spawn(async move {
                            let handle = svc.engine.runtime_handle().clone();
                            let svc_bg = Arc::clone(&svc);
                            let out = handle
                                .spawn(async move { svc_bg.scan_recover_tx(&raw).await })
                                .await
                                .unwrap_or_else(|e| Err(e.to_string()));
                            let mut st = ui.write();
                            st.result = Some(out);
                            st.busy = false;
                        });
                    },
                    button::Label { if is_busy { "Scanning…" } else { "Scan transaction" } }
                }
            }
            match current {
                None => rsx! {},
                Some(Err(e)) => rsx! {
                    p { class: "settings-row-desc", role: "alert", "data-tone": "error", "{e}" }
                },
                Some(Ok(scan)) if scan.outputs.is_empty() && scan.bnt_outputs.is_empty() => rsx! {
                    p { class: "settings-row-desc",
                        "No 1-sat or BNT/IPT outputs in this transaction pay this wallet's address."
                    }
                },
                Some(Ok(scan)) => {
                    let count = scan.outputs.len();
                    let bnt_count = scan.bnt_outputs.len();
                    let scan_txid = scan.txid.clone();
                    let scan_txid_bnt = scan.txid.clone();
                    let scan_txid_resend = scan.txid.clone();
                    let bnt_note = scan.bnt_note.clone();
                    let can_resend_notice = services.can_resend_outbound_notice_for_tx(&scan.txid);
                    let current_bnt_status = ui.read().bnt_status.clone();
                    let svc_claim = Arc::clone(&services);
                    let svc_bnt_recover = Arc::clone(&services);
                    let svc_bnt_resend = Arc::clone(&services);
                    rsx! {
                        if count > 0 {
                            p { class: "settings-row-desc",
                                "{count} output(s) in this transaction pay this wallet."
                            }
                            ul { class: "identity-list",
                                for out in scan.outputs {
                                    li { key: "{out.outpoint}", class: "identity-field",
                                        span { class: "identity-field-label",
                                            if out.inscribed { "Inscribed output" } else { "1-sat output" }
                                        }
                                        strong { class: "mono", "{truncate_mid(&out.outpoint, 10)}" }
                                    }
                                }
                            }
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: is_claiming,
                                    onclick: move |_| { crate::sound::click();
                                        let svc = Arc::clone(&svc_claim);
                                        let raw_tx = scan_txid.clone();
                                        ui.write().claiming = true;
                                        spawn(async move {
                                            let handle = svc.engine.runtime_handle().clone();
                                            let svc_bg = Arc::clone(&svc);
                                            let out = handle
                                                .spawn(async move { svc_bg.claim_recover_tx(&raw_tx).await })
                                                .await
                                                .unwrap_or_else(|e| Err(e.to_string()));
                                            ui.write().claiming = false;
                                            match out {
                                                Ok(msg) => {
                                                    snapshot.set(svc.read_snapshot());
                                                    toast.set(Some(ToastNotice {
                                                        title: "Recovered".into(),
                                                        body: Some(msg),
                                                        tone: "success",
                                                    }));
                                                }
                                                Err(e) => toast.set(Some(ToastNotice {
                                                    title: "Claim failed".into(),
                                                    body: Some(e),
                                                    tone: "error",
                                                })),
                                            }
                                        });
                                    },
                                    button::Label {
                                        if is_claiming { "Claiming…" } else { "Claim into wallet" }
                                    }
                                }
                            }
                        }
                        if bnt_count > 0 {
                            p { class: "settings-row-desc",
                                "{bnt_count} BNT/IPT token output(s) detected in this transaction."
                            }
                            ul { class: "identity-list",
                                for out in scan.bnt_outputs {
                                    li { key: "{out.outpoint}", class: "identity-field",
                                        span { class: "identity-field-label",
                                            "{out.label} · {out.amount_display}"
                                        }
                                        strong { class: "mono", "{truncate_mid(&out.outpoint, 10)}" }
                                    }
                                }
                            }
                            if let Some(note) = bnt_note {
                                p { class: "settings-row-desc", "{note}" }
                            }
                            if count == 0 {
                                div { class: "actions", style: "display: flex; flex-wrap: wrap; gap: 8px;",
                                    button::Root {
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary",
                                        disabled: is_claiming,
                                        onclick: move |_| { crate::sound::click();
                                            let svc = Arc::clone(&svc_bnt_recover);
                                            let raw_tx = scan_txid_bnt.clone();
                                            ui.write().claiming = true;
                                            spawn(async move {
                                                let handle = svc.engine.runtime_handle().clone();
                                                let svc_bg = Arc::clone(&svc);
                                                let out = handle
                                                    .spawn(async move { svc_bg.recover_from_tx_async(&raw_tx).await })
                                                    .await
                                                    .unwrap_or_else(|e| Err(e.to_string()));
                                                ui.write().claiming = false;
                                                match out {
                                                    Ok(msg) => {
                                                        snapshot.set(svc.read_snapshot());
                                                        ui.write().bnt_status = Some(Ok(msg.clone()));
                                                        toast.set(Some(ToastNotice {
                                                            title: "Checked BNT/IPT inbox".into(),
                                                            body: Some(msg),
                                                            tone: "info",
                                                        }));
                                                    }
                                                    Err(e) => {
                                                        ui.write().bnt_status = Some(Err(e.clone()));
                                                        toast.set(Some(ToastNotice {
                                                            title: "Recovery failed".into(),
                                                            body: Some(e),
                                                            tone: "error",
                                                        }));
                                                    }
                                                }
                                            });
                                        },
                                        button::Label {
                                            if is_claiming { "Checking…" } else { "Check inbox & recover" }
                                        }
                                    }
                                    if can_resend_notice {
                                        button::Root {
                                            variant: button::ButtonVariant::Ghost,
                                            class: "btn btn-ghost",
                                            disabled: is_claiming,
                                            onclick: move |_| { crate::sound::click();
                                                let svc = Arc::clone(&svc_bnt_resend);
                                                let raw_tx = scan_txid_resend.clone();
                                                ui.write().claiming = true;
                                                spawn(async move {
                                                    let handle = svc.engine.runtime_handle().clone();
                                                    let svc_bg = Arc::clone(&svc);
                                                    let out = handle
                                                        .spawn(async move { svc_bg.resend_brc29_payment_notice_async(&raw_tx).await })
                                                        .await
                                                        .unwrap_or_else(|e| Err(e.to_string()));
                                                    ui.write().claiming = false;
                                                    match out {
                                                        Ok(msg) => {
                                                            snapshot.set(svc.read_snapshot());
                                                            ui.write().bnt_status = Some(Ok(msg.clone()));
                                                            toast.set(Some(ToastNotice {
                                                                title: "Notice resent".into(),
                                                                body: Some(msg),
                                                                tone: "success",
                                                            }));
                                                        }
                                                        Err(e) => {
                                                            ui.write().bnt_status = Some(Err(e.clone()));
                                                            toast.set(Some(ToastNotice {
                                                                title: "Resend failed".into(),
                                                                body: Some(e),
                                                                tone: "error",
                                                            }));
                                                        }
                                                    }
                                                });
                                            },
                                            button::Label {
                                                if is_claiming { "Working…" } else { "Resend notice" }
                                            }
                                        }
                                    }
                                }
                                if let Some(status) = current_bnt_status {
                                    match status {
                                        Ok(msg) => rsx! {
                                            p { class: "settings-row-desc", role: "status", "{msg}" }
                                        },
                                        Err(err) => rsx! {
                                            p { class: "settings-row-desc", role: "alert", "data-tone": "error", "{err}" }
                                        },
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

/// 1:1 port of `src/components/HistoryBackupPanel.tsx`.
#[component]
fn HistoryBackupPanel(
    profile: SessionSummary,
    mut snapshot: Signal<WalletSnapshot>,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut prefs = use_signal(|| services.load_history_backup_prefs());
    let mut url_input = use_signal(|| services.load_history_backup_prefs().base_url);
    let mut rev = use_signal(|| 0u64);
    let _ = *rev.read();

    let cur_prefs = prefs.read().clone();
    let active_endpoint = cur_prefs.effective_base_url().to_string();
    let cloud_enabled = cur_prefs.is_cloud_enabled();
    let using_handcash_cloud = active_endpoint == crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL;
    let (cloud_badge_label, cloud_badge_tone) = if !cloud_enabled {
        ("File-only".to_string(), "muted")
    } else if cur_prefs
        .last_error
        .as_deref()
        .is_some_and(|e| !e.trim().is_empty())
    {
        ("Upload failing".to_string(), "warn")
    } else if let Some(last_uploaded) = cur_prefs.last_uploaded_at {
        let age = crate::state::now_ms().saturating_sub(last_uploaded).max(0);
        if age > HISTORY_STALE_MS {
            (format!("Stale · {}", format_ago_ms(age)), "warn")
        } else {
            (format!("Synced · {}", format_ago_ms(age)), "ok")
        }
    } else {
        ("Not uploaded".to_string(), "warn")
    };
    let confirmed = services.is_history_backup_confirmed();
    let local_snapshots = services.list_local_brc39_archive();
    let id_prefix: String = profile.identity_key.chars().take(10).collect();
    let default_filename = format!("handcash-history-{id_prefix}.brc39");

    let svc_save_url = Arc::clone(&services);
    let svc_handcash_url = Arc::clone(&services);
    let svc_clear_url = Arc::clone(&services);
    let svc_download = Arc::clone(&services);
    let svc_import = Arc::clone(&services);
    let svc_confirm = Arc::clone(&services);
    let svc_cloud_restore = Arc::clone(&services);
    let svc_cloud_upload = Arc::clone(&services);
    let cloud_busy = use_hook(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let busy_restore = Arc::clone(&cloud_busy);
    let busy_upload = Arc::clone(&cloud_busy);
    let is_cloud_busy = cloud_busy.load(std::sync::atomic::Ordering::SeqCst);

    rsx! {
        div {
            class: "nav-section-body settings-scroll",
            "data-aeon-scope": "history-backup",
            "data-aeon-state": if confirmed { "confirmed" } else { "idle" },
            p { class: "settings-hint",
                "History backup saves your payment notes, contacts, and 1Sat item provenance in an encrypted BRC-39 bundle derived from your root key. Refreshing from the chain alone will not restore P2P notes."
            }

            section { class: "settings-group", "data-aeon-part": "history-host",
                h3 { class: "settings-group-title", "Cloud sync" }
                div { class: "history-host-card",
                    div { class: "history-host-head",
                        div { class: "history-host-meta",
                            span { class: "history-host-label", "Active endpoint" }
                            span { class: "history-host-endpoint mono",
                                if cloud_enabled {
                                    "{active_endpoint}"
                                } else {
                                    "Cloud requests off (local files only)"
                                }
                            }
                        }
                        span {
                            class: "history-host-badge",
                            "data-tone": cloud_badge_tone,
                            "{cloud_badge_label}"
                        }
                    }
                    div { class: "history-host-row",
                        input {
                            class: "field-input mono history-host-input",
                            placeholder: "https://your-brc39-host.example/history",
                            value: "{url_input}",
                            oninput: move |e| url_input.set(e.value()),
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost history-host-save",
                            onclick: move |_| { crate::sound::click();
                                let mut next_p = svc_save_url.load_history_backup_prefs();
                                next_p.base_url = url_input.read().trim().trim_end_matches('/').to_string();
                                next_p.service_identity_key = None;
                                svc_save_url.save_history_backup_prefs(&next_p);
                                let saved = svc_save_url.load_history_backup_prefs();
                                url_input.set(saved.base_url.clone());
                                prefs.set(saved);
                                toast.set(Some(ToastNotice {
                                    title: "History host updated".into(),
                                    body: None,
                                    tone: "success",
                                }));
                            },
                            button::Label { "Save URL" }
                        }
                    }
                    if !using_handcash_cloud || cloud_enabled {
                        div { class: "history-host-presets",
                            if !using_handcash_cloud {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost history-preset-btn",
                                    onclick: move |_| { crate::sound::click();
                                        let mut next_p = svc_handcash_url.load_history_backup_prefs();
                                        next_p.base_url = crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string();
                                        next_p.service_identity_key = Some(crate::service_directory::HANDCASH_SERVICE_ROOT_KEY.to_string());
                                        svc_handcash_url.save_history_backup_prefs(&next_p);
                                        let saved = svc_handcash_url.load_history_backup_prefs();
                                        url_input.set(saved.base_url.clone());
                                        prefs.set(saved);
                                        toast.set(Some(ToastNotice {
                                            title: "HandCash cloud backup enabled".into(),
                                            body: None,
                                            tone: "success",
                                        }));
                                    },
                                    button::Label { "Use HandCash cloud" }
                                }
                            }
                            if cloud_enabled {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost history-preset-btn",
                                    onclick: move |_| { crate::sound::click();
                                        let mut next_p = svc_clear_url.load_history_backup_prefs();
                                        next_p.base_url = String::new();
                                        next_p.service_identity_key = None;
                                        svc_clear_url.save_history_backup_prefs(&next_p);
                                        let saved = svc_clear_url.load_history_backup_prefs();
                                        url_input.set(saved.base_url.clone());
                                        prefs.set(saved);
                                        toast.set(Some(ToastNotice {
                                            title: "Switched to file-only backup".into(),
                                            body: Some("Cloud history requests are now disabled.".into()),
                                            tone: "info",
                                        }));
                                    },
                                    button::Label { "Switch to file-only" }
                                }
                            }
                        }
                    }
                }
                ul { class: "settings-list",
                    li {
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Leading {
                                span { class: "settings-row-icon", "data-tone": "default",
                                    crate::icons::CloudUploadIcon { size: 18 }
                                }
                            }
                            list_row::Label { "Upload to cloud" }
                            list_row::Description {
                                if cloud_enabled {
                                    "Encrypt and upload this account's history."
                                } else {
                                    "Enable a cloud endpoint above to upload."
                                }
                            }
                            list_row::Trailing {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost settings-action-btn",
                                    disabled: is_cloud_busy || !cloud_enabled,
                                    onclick: move |_| { crate::sound::click();
                                        if busy_upload.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                            return;
                                        }
                                        let next = *rev.read() + 1;
                                        rev.set(next);
                                        let svc = Arc::clone(&svc_cloud_upload);
                                        let busy = Arc::clone(&busy_upload);
                                        spawn(async move {
                                            let svc_bg = Arc::clone(&svc);
                                            let res = svc
                                                .engine
                                                .runtime_handle()
                                                .spawn(async move {
                                                    let bytes = svc_bg.create_brc39_backup_bytes_async().await?;
                                                    crate::native_services::upload_brc39_cloud(&svc_bg, &bytes, true, false).await
                                                })
                                                .await
                                                .unwrap_or_else(|e| Err(format!("Cloud upload task failed: {e}")));
                                            match res {
                                                Ok(msg) => {
                                                    svc.mark_history_backup_confirmed();
                                                    svc.host_log.append("info", "history-backup", &msg);
                                                    prefs.set(svc.load_history_backup_prefs());
                                                    toast.set(Some(ToastNotice {
                                                        title: "Cloud backup uploaded".into(),
                                                        body: Some(msg),
                                                        tone: "success",
                                                    }));
                                                }
                                                Err(e) => {
                                                    if let Some(s) = svc.current_session_summary() {
                                                        crate::native_services::record_history_backup_error(
                                                            &svc,
                                                            &s.chain,
                                                            &s.identity_key,
                                                            &e,
                                                        );
                                                    }
                                                    svc.host_log.append("warn", "history-backup", &format!("Cloud upload failed: {e}"));
                                                    prefs.set(svc.load_history_backup_prefs());
                                                    toast.set(Some(ToastNotice {
                                                        title: "Cloud upload failed".into(),
                                                        body: Some(e),
                                                        tone: "error",
                                                    }));
                                                }
                                            }
                                            busy.store(false, std::sync::atomic::Ordering::SeqCst);
                                            let next = *rev.read() + 1;
                                            rev.set(next);
                                        });
                                    },
                                    button::Label {
                                        if is_cloud_busy { "Syncing…" } else { "Upload" }
                                    }
                                }
                            }
                        }
                    }
                    li {
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Leading {
                                span { class: "settings-row-icon", "data-tone": "default",
                                    RefreshIcon { size: 18 }
                                }
                            }
                            list_row::Label { "Restore from cloud" }
                            list_row::Description {
                                if cloud_enabled {
                                    "Merge cloud history without dropping local records."
                                } else {
                                    "Enable a cloud endpoint above to restore."
                                }
                            }
                            list_row::Trailing {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost settings-action-btn",
                                    disabled: is_cloud_busy || !cloud_enabled,
                                    onclick: move |_| { crate::sound::click();
                                        if busy_restore.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                            return;
                                        }
                                        let next = *rev.read() + 1;
                                        rev.set(next);
                                        let svc = Arc::clone(&svc_cloud_restore);
                                        let busy = Arc::clone(&busy_restore);
                                        spawn(async move {
                                            let svc_bg = Arc::clone(&svc);
                                            let res = svc
                                                .engine
                                                .runtime_handle()
                                                .spawn(async move {
                                                    let bytes = crate::native_services::download_brc39_cloud(&svc_bg).await?;
                                                    svc_bg.restore_brc39_backup_bytes_async(&bytes, None).await
                                                })
                                                .await
                                                .unwrap_or_else(|e| Err(format!("Cloud restore task failed: {e}")));
                                            match res {
                                                Ok(msg) => {
                                                    snapshot.set(svc.read_snapshot());
                                                    toast.set(Some(ToastNotice {
                                                        title: "Cloud history merged".into(),
                                                        body: Some(msg),
                                                        tone: "success",
                                                    }));
                                                }
                                                Err(e) => toast.set(Some(ToastNotice {
                                                    title: "Cloud restore failed".into(),
                                                    body: Some(e),
                                                    tone: "error",
                                                })),
                                            }
                                            busy.store(false, std::sync::atomic::Ordering::SeqCst);
                                            let next = *rev.read() + 1;
                                            rev.set(next);
                                        });
                                    },
                                    button::Label {
                                        if is_cloud_busy { "Syncing…" } else { "Restore" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            section { class: "settings-group", "data-aeon-part": "history-actions",
                h3 { class: "settings-group-title", "Encrypted backup (.brc39)" }
                ul { class: "settings-list",
                    li {
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Leading {
                                span { class: "settings-row-icon", "data-tone": "default",
                                    DownloadIcon { size: 18 }
                                }
                            }
                            list_row::Label { "Download backup" }
                            list_row::Description { "Save an encrypted .brc39 bundle to this device." }
                            list_row::Trailing {
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary settings-action-btn",
                                    onclick: move |_| { crate::sound::click();
                                        match svc_download.create_brc39_backup_bytes() {
                                            Ok(bytes) => {
                                                let svc_download = Arc::clone(&svc_download);
                                                let default_filename = default_filename.clone();
                                                spawn(async move {
                                                    if let Some(path) = crate::platform::save_file_async(
                                                        &default_filename,
                                                        Some("BRC-39 History Backup"),
                                                        &["brc39"],
                                                    )
                                                    .await
                                                    {
                                                        match std::fs::write(&path, &bytes) {
                                                            Ok(()) => {
                                                                svc_download.mark_history_backup_confirmed();
                                                                let next = *rev.read() + 1;
                                                                rev.set(next);
                                                                toast.set(Some(ToastNotice {
                                                                    title: "History backup saved".into(),
                                                                    body: Some(path.display().to_string()),
                                                                    tone: "success",
                                                                }));
                                                            }
                                                            Err(e) => toast.set(Some(ToastNotice {
                                                                title: "Save failed".into(),
                                                                body: Some(e.to_string()),
                                                                tone: "error",
                                                            })),
                                                        }
                                                    } else {
                                                        let next = *rev.read() + 1;
                                                        rev.set(next);
                                                    }
                                                });
                                            }
                                            Err(e) => toast.set(Some(ToastNotice {
                                                title: "Export failed".into(),
                                                body: Some(e),
                                                tone: "error",
                                            })),
                                        }
                                    },
                                    DownloadIcon { size: 15 }
                                    button::Label { "Download" }
                                }
                            }
                        }
                    }
                    li {
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Leading {
                                span { class: "settings-row-icon", "data-tone": "default",
                                    FileIcon { size: 18 }
                                }
                            }
                            list_row::Label { "Import backup" }
                            list_row::Description { "Merge a .brc39 or .json file into this account." }
                            list_row::Trailing {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost settings-action-btn",
                                    onclick: move |_| { crate::sound::click();
                                        let svc_import = Arc::clone(&svc_import);
                                        spawn(async move {
                                            if let Some(path) = crate::platform::pick_file_async(
                                                Some("History Backup (.brc39 / .json)"),
                                                &["brc39", "json"],
                                            )
                                            .await
                                            {
                                                match std::fs::read(&path)
                                                    .map_err(|e| e.to_string())
                                                    .and_then(|bytes| svc_import.restore_brc39_backup_bytes(&bytes, None))
                                                {
                                                    Ok(msg) => {
                                                        snapshot.set(svc_import.read_snapshot());
                                                        let next = *rev.read() + 1;
                                                        rev.set(next);
                                                        toast.set(Some(ToastNotice {
                                                            title: "History merged".into(),
                                                            body: Some(msg),
                                                            tone: "success",
                                                        }));
                                                    }
                                                    Err(e) => toast.set(Some(ToastNotice {
                                                        title: "Restore failed".into(),
                                                        body: Some(e),
                                                        tone: "error",
                                                    })),
                                                }
                                            }
                                        });
                                    },
                                    button::Label { "Import" }
                                }
                            }
                        }
                    }
                    if !confirmed {
                        li {
                            list_row::Root { "data-aeon-layout": "control",
                                list_row::Leading {
                                    span { class: "settings-row-icon", "data-tone": "default",
                                        CheckIcon { size: 18 }
                                    }
                                }
                                list_row::Label { "Already backed up?" }
                                list_row::Description { "Confirm you saved a copy to clear the reminder." }
                                list_row::Trailing {
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost settings-action-btn",
                                        onclick: move |_| { crate::sound::click();
                                            svc_confirm.mark_history_backup_confirmed();
                                            let next = *rev.read() + 1;
                                            rev.set(next);
                                            toast.set(Some(ToastNotice {
                                                title: "History backup confirmed".into(),
                                                body: None,
                                                tone: "success",
                                            }));
                                            nav_child.set(None);
                                        },
                                        button::Label { "Mark saved" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            section { class: "settings-group", "data-aeon-part": "local-archive",
                h3 { class: "settings-group-title", "On-device snapshots ({local_snapshots.len()})" }
                if local_snapshots.is_empty() {
                    p { class: "settings-row-desc",
                        "No on-device snapshots yet. Downloading a backup or healing UTXOs writes a write-once snapshot to your local archive."
                    }
                } else {
                    ul { class: "settings-list",
                        for snap_entry in local_snapshots.iter() {
                            {
                                let sid = snap_entry.id.clone();
                                let sid_restore = snap_entry.id.clone();
                                let bytes_len = snap_entry.bytes;
                                let svc_rest = Arc::clone(&services);
                                rsx! {
                                    li { key: "{sid}",
                                        list_row::Root { "data-aeon-layout": "control",
                                            list_row::Leading {
                                                span { class: "settings-row-icon", "data-tone": "default",
                                                    FileIcon { size: 18 }
                                                }
                                            }
                                            list_row::Label { "{sid}" }
                                            list_row::Description { "{bytes_len} bytes · write-once archive" }
                                            list_row::Trailing {
                                                button::Root {
                                                    variant: button::ButtonVariant::Ghost,
                                                    class: "btn btn-ghost settings-action-btn",
                                                    onclick: move |_| { crate::sound::click();
                                                        match svc_rest.restore_local_brc39_snapshot(&sid_restore, None) {
                                                            Ok(msg) => {
                                                                snapshot.set(svc_rest.read_snapshot());
                                                                toast.set(Some(ToastNotice {
                                                                    title: "Snapshot merged".into(),
                                                                    body: Some(msg),
                                                                    tone: "success",
                                                                }));
                                                            }
                                                            Err(e) => toast.set(Some(ToastNotice {
                                                                title: "Restore failed".into(),
                                                                body: Some(e),
                                                                tone: "error",
                                                            })),
                                                        }
                                                    },
                                                    button::Label { "Restore" }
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

            SettingsFeatureAbout {
                tags: &["BRC-39", "BRC-38", "BRC-78"],
                copy: "History backups are encrypted with a secret derived from your root key and merged without dropping existing UTXOs or proven 1Sat items.",
            }
        }
    }
}

/// 1:1 port of `src/components/WipeWalletPanel.tsx`.
#[component]
fn WipeWalletPanel(
    snap: WalletSnapshot,
    mut snapshot: Signal<WalletSnapshot>,
    app_machine: AeonMachineHandle<AppMachine>,
    mut nav_child: Signal<Option<NavChild>>,
    toast: Signal<Option<ToastNotice>>,
) -> Element {
    let _ = toast;
    let services = use_context::<Arc<AppServices>>();
    let no_lock = services.is_no_device_lock();
    let wipe_chart = use_aeon_machine::<WipeMachine>();
    use_hook(move || {
        if no_lock {
            wipe_chart.send(WipeEvent::Verified { password: None });
        }
    });
    let gate_pw = use_signal(String::new);
    let mut gate_warning = use_signal(|| Option::<String>::None);
    let mut error_msg = use_signal(|| Option::<String>::None);

    let wipe_ctx = wipe_chart.context();
    let is_verified = wipe_ctx.unlocked;
    let recovery_acked = wipe_ctx.recovery_acknowledged;
    let confirm_val = wipe_ctx.confirm_text.clone();
    let typed_delete = confirm_val.trim() == "DELETE";
    let wipe_ready = typed_delete && recovery_acked;
    let pw_empty = gate_pw.read().trim().is_empty();
    let active_gate_warn = if is_verified {
        gate_warning
            .read()
            .clone()
            .or_else(|| services.check_wipe_history_gate().err())
    } else {
        None
    };
    let dock = crate::ui::chrome::WalletActionDock::try_use();
    let desired_dock = if !is_verified {
        crate::ui::chrome::DockSpec {
            aria_label: "Confirm password to wipe wallet",
            secondary: Some(crate::ui::chrome::DockActionSpec::new(
                "cancel",
                "Cancel",
                crate::ui::chrome::ActionTone::Secondary,
                crate::ui::chrome::ActionIcon::Close,
            )),
            primary: crate::ui::chrome::DockActionSpec::new(
                "verify",
                "Continue",
                crate::ui::chrome::ActionTone::Primary,
                crate::ui::chrome::ActionIcon::Check,
            )
            .disabled(pw_empty),
        }
    } else if active_gate_warn.is_some() {
        crate::ui::chrome::DockSpec::three(
            "Confirm wipe wallet",
            crate::ui::chrome::DockActionSpec::new(
                "cancel",
                "Cancel",
                crate::ui::chrome::ActionTone::Secondary,
                crate::ui::chrome::ActionIcon::Close,
            ),
            crate::ui::chrome::DockActionSpec::new(
                "force-wipe",
                "Wipe anyway",
                crate::ui::chrome::ActionTone::Danger,
                crate::ui::chrome::ActionIcon::Fire,
            )
            .short_label("Wipe")
            .disabled(!wipe_ready),
            crate::ui::chrome::DockActionSpec::new(
                "sync-wipe",
                "Snapshot and wipe",
                crate::ui::chrome::ActionTone::Danger,
                crate::ui::chrome::ActionIcon::Check,
            )
            .short_label("Backup & wipe")
            .disabled(!wipe_ready),
        )
    } else {
        crate::ui::chrome::DockSpec {
            aria_label: "Confirm wipe wallet",
            secondary: Some(crate::ui::chrome::DockActionSpec::new(
                "cancel",
                "Cancel",
                crate::ui::chrome::ActionTone::Secondary,
                crate::ui::chrome::ActionIcon::Close,
            )),
            primary: crate::ui::chrome::DockActionSpec::new(
                "wipe",
                "Wipe wallet",
                crate::ui::chrome::ActionTone::Danger,
                crate::ui::chrome::ActionIcon::Fire,
            )
            .short_label("Wipe")
            .disabled(!wipe_ready),
        }
    };

    let svc_verify = Arc::clone(&services);
    let svc_act = Arc::clone(&services);
    let bridge_online = snap.bridge_online;
    let dispatch_wipe = move |action_id: &'static str| match action_id {
        "cancel" => {
            if let Some(mut d) = dock {
                d.clear();
            }
            nav_child.set(None);
        }
        "verify" => {
            error_msg.set(None);
            let pw = gate_pw.peek().clone();
            match svc_act.verify_password(&pw) {
                Ok(()) => {
                    wipe_chart.send(WipeEvent::Verified { password: Some(pw) });
                    gate_warning.set(svc_act.check_wipe_history_gate().err());
                }
                Err(err) => error_msg.set(Some(err)),
            }
        }
        "sync-wipe" | "force-wipe" | "wipe" => {
            if !wipe_ready {
                error_msg.set(Some("Acknowledge your recovery backup and type DELETE to confirm.".into()));
                return;
            }
            error_msg.set(None);
            wipe_chart.send(WipeEvent::Submit);
            let gate = match action_id {
                "force-wipe" => {
                    let g = WipeHistoryGate {
                        kind: WipeHistoryGateKind::Overridden,
                        checked_at: crate::state::now_ms() as u64,
                    };
                    wipe_chart.send(WipeEvent::Blocked {
                        reason: "Proceeding without verified history snapshot".into(),
                        refusal: handcash_machines::wipe::WipeHistoryRefusal::Unconfirmed,
                    });
                    wipe_chart.send(WipeEvent::Override { gate: g });
                    g
                }
                _ => match svc_act.prepare_verified_wipe_gate() {
                    Ok(g) => {
                        if g.kind == WipeHistoryGateKind::Synced {
                            svc_act.mark_history_backup_confirmed();
                        }
                        wipe_chart.send(WipeEvent::Synced { gate: g });
                        g
                    }
                    Err(err) => {
                        wipe_chart.send(WipeEvent::Blocked {
                            reason: err.clone(),
                            refusal: handcash_machines::wipe::WipeHistoryRefusal::UploadFailed {
                                detail: err.clone(),
                            },
                        });
                        gate_warning.set(Some(err.clone()));
                        error_msg.set(Some(err));
                        return;
                    }
                },
            };
            let pw = gate_pw.peek().clone();
            let pw_opt = if no_lock { None } else { Some(pw.as_str()) };
            match svc_act.wipe_all_wallet_data_with_gate(pw_opt, Some(&gate), recovery_acked) {
                Ok(()) => {
                    wipe_chart.send(WipeEvent::Success);
                    snapshot.set(svc_act.read_snapshot());
                    if let Some(mut d) = dock {
                        d.clear();
                    }
                    nav_child.set(None);
                    app_machine.reset(());
                    app_machine.send(AppEvent::Bootstrapped {
                        has_vault: false,
                        version: APP_VERSION.to_string(),
                        orphaned_toolbox: false,
                    });
                    app_machine.send(AppEvent::Bridge {
                        online: bridge_online,
                    });
                }
                Err(e) => {
                    wipe_chart.send(WipeEvent::Fail { error: e.clone() });
                    error_msg.set(Some(e));
                }
            }
        }
        _ => {}
    };
    let on_wipe_action = crate::ui::chrome::use_wallet_action_dock(dock, Some(desired_dock.clone()), dispatch_wipe);

    if !is_verified {
        return rsx! {
            div {
                class: "settings-detail settings-detail-compact settings-scroll",
                "data-aeon-scope": "wipe-wallet",
                "data-aeon-state": "password-gate",
                form {
                    class: "confirm-password-gate",
                    onsubmit: move |e| {
                        e.prevent_default();
                        error_msg.set(None);
                        let pw = gate_pw.read().clone();
                        match svc_verify.verify_password(&pw) {
                            Ok(()) => {
                                wipe_chart.send(WipeEvent::Verified { password: Some(pw) });
                                gate_warning.set(svc_verify.check_wipe_history_gate().err());
                            }
                            Err(err) => error_msg.set(Some(err)),
                        }
                    },
                    div { class: "confirm-password-copy",
                        h3 { class: "confirm-password-title", "Confirm password to wipe wallet" }
                        p { class: "confirm-password-lede",
                            "Enter your HandCash password before removing this wallet from this device."
                        }
                    }
                    PasswordField {
                        id: "wipe-wallet-password",
                        label: "HandCash password",
                        placeholder: "Your password",
                        value: gate_pw,
                    }
                    if let Some(ref err) = *error_msg.read() {
                        p { class: "error", role: "alert", "{err}" }
                    }
                    if dock.is_none() {
                        crate::ui::chrome::WalletActionBarInline {
                            spec: desired_dock,
                            on_action: on_wipe_action,
                        }
                    }
                }
            }
        };
    }

    rsx! {
        div {
            class: "settings-detail settings-detail-compact settings-scroll",
            "data-aeon-scope": "wipe-wallet",
            "data-aeon-state": "confirm",
            div { class: "confirm-password-copy",
                h3 { class: "confirm-password-title", "Wipe wallet from this device" }
                p { class: "confirm-password-lede",
                    "This removes your vault keys and local SQLite databases from this computer. On-device write-once BRC-39 archive snapshots are preserved. Type DELETE to confirm."
                }
            }

            if let Some(ref warn) = active_gate_warn {
                div {
                    class: "settings-hint",
                    role: "alert",
                    "data-tone": "warn",
                    p { "{warn}" }
                }
            }

            label { class: "field settings-check-row",
                input {
                    r#type: "checkbox",
                    class: "settings-checkbox",
                    checked: recovery_acked,
                    onchange: move |e| {
                        error_msg.set(None);
                        wipe_chart.send(WipeEvent::AcknowledgeRecovery {
                            acknowledged: e.checked(),
                        });
                    },
                }
                span { "I have saved my recovery phrase or key slices and understand this cannot be undone." }
            }

            label { class: "field",
                span { "Type DELETE to confirm" }
                input {
                    class: "mono",
                    placeholder: "DELETE",
                    value: "{confirm_val}",
                    oninput: move |e| {
                        error_msg.set(None);
                        wipe_chart.send(WipeEvent::ChangeConfirm {
                            confirm_text: e.value(),
                        });
                    },
                }
            }

            if let Some(ref err) = *error_msg.read() {
                p { class: "error", role: "alert", "{err}" }
            }

            if dock.is_none() {
                crate::ui::chrome::WalletActionBarInline {
                    spec: desired_dock,
                    on_action: on_wipe_action,
                }
            }
        }
    }
}

/// 1:1 port of `src/components/settings/HandCashRecoveryPanel.tsx`.
#[component]
fn HandCashRecoveryPanel(
    profile: SessionSummary,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut rev = use_signal(|| 0u64);
    let _ = *rev.read();
    let local_label = AppServices::local_device_label();
    let peers = services.list_peer_devices();
    let saved_formats = services.saved_backup_formats();
    let phrase_saved = saved_formats.iter().any(|s| s == "phrase");
    let split_saved = saved_formats.iter().any(|s| s == "split");
    let key_saved = saved_formats.iter().any(|s| s == "key");

    rsx! {
        div {
            class: "nav-section-body settings-scroll",
            "data-aeon-scope": "handcash-recovery",
            p { class: "settings-hint",
                "Keep a second device signed in or save your recovery slices yourself. HandCash never holds your keys."
            }

            div { class: "actions", style: "margin-bottom: 12px;",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::DeviceHandoff))) },
                    DevicesIcon { size: 16 }
                    button::Label { "Back this up on another device" }
                }
            }

            section { class: "settings-group", "data-aeon-part": "devices",
                h3 { class: "settings-group-title", "Signed-in devices" }
                ul { class: "settings-list",
                    li {
                        list_row::Root { "data-aeon-layout": "control",
                            list_row::Leading {
                                span { class: "settings-row-icon", "data-tone": "default",
                                    DevicesIcon { size: 20 }
                                }
                            }
                            list_row::Label { "{local_label}" }
                            list_row::Description { "This device · Account #{profile.account_index}" }
                            list_row::Trailing {
                                span {
                                    class: "status-pill status-pill-compact",
                                    "data-tone": "ok",
                                    "Active"
                                }
                            }
                        }
                    }
                    for peer in peers.iter() {
                        {
                            let pid = peer.device_id.clone();
                            let pid_rm = peer.device_id.clone();
                            let plabel = peer.label.clone();
                            let pkey = truncate_mid(&peer.identity_key, 8);
                            let svc_rm = Arc::clone(&services);
                            rsx! {
                                li { key: "{pid}",
                                    list_row::Root { "data-aeon-layout": "control",
                                        list_row::Leading {
                                            span { class: "settings-row-icon", "data-tone": "default",
                                                DevicesIcon { size: 20 }
                                            }
                                        }
                                        list_row::Label { "{plabel}" }
                                        list_row::Description { "Linked device · {pkey}" }
                                        list_row::Trailing {
                                            button::Root {
                                                variant: button::ButtonVariant::Ghost,
                                                class: "btn btn-ghost settings-action-btn",
                                                onclick: move |_| { crate::sound::click();
                                                    svc_rm.remove_peer_device(&pid_rm);
                                                    let next = *rev.read() + 1;
                                                    rev.set(next);
                                                    toast.set(Some(ToastNotice {
                                                        title: "Device removed".into(),
                                                        body: None,
                                                        tone: "info",
                                                    }));
                                                },
                                                button::Label { "Remove" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    SettingsNavRow {
                        label: "Back up a different wallet",
                        description: "Pair or hand off over local network or QR",
                        icon: setting_icon(SettingSubpage::DeviceHandoff),
                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::DeviceHandoff))) },
                    }
                }
            }

            section { class: "settings-group", "data-aeon-part": "self-backup",
                h3 { class: "settings-group-title", "Save a backup yourself" }
                ul { class: "settings-list",
                    SettingsNavRow {
                        label: "3 key slices, any 2 restore it (Recommended)",
                        description: if split_saved { "Saved" } else { "Not saved" },
                        icon: setting_icon(SettingSubpage::Backup),
                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::Backup))) },
                    }
                    if profile.has_mnemonic {
                        SettingsNavRow {
                            label: "24-word recovery phrase",
                            description: if phrase_saved { "Saved" } else { "Not saved" },
                            icon: setting_icon(SettingSubpage::Backup),
                            onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::Backup))) },
                        }
                    }
                    SettingsNavRow {
                        label: "Emergency key",
                        description: if key_saved { "Saved" } else { "Not saved" },
                        icon: setting_icon(SettingSubpage::Backup),
                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::Backup))) },
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/DeviceHandoffPanel.tsx`.
#[component]
fn DeviceHandoffPanel(
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut show_qr = use_signal(|| false);
    let mut paste_code = use_signal(String::new);
    let mut rev = use_signal(|| 0u64);
    let _ = *rev.read();
    let peer_lease = use_hook(|| {
        Arc::new(std::sync::Mutex::new(
            Option::<handcash_shell::brc100_server::DevicePeerLease>::None,
        ))
    });
    let peer_lease_drop = Arc::clone(&peer_lease);
    use_drop(move || {
        if let Ok(mut slot) = peer_lease_drop.lock() {
            *slot = None;
        }
    });
    let peer_lease_show = Arc::clone(&peer_lease);
    let peer_lease_hide = Arc::clone(&peer_lease);
    let svc_show_qr = Arc::clone(&services);

    let pair_json = services.build_local_pair_qr_json();
    let qr_src = pair_json.as_ref().map(|j| crate::scan_login::render_qr_svg_data_uri(j));
    let qr_pixels = pair_json.as_ref().and_then(|j| crate::scan_login::render_qr_image_attr(j, 180));
    let peers = services.list_peer_devices();
    let svc_link = Arc::clone(&services);

    rsx! {
        div {
            class: "nav-section-body settings-scroll",
            "data-aeon-scope": "device-handoff",
            p { class: "settings-hint",
                "Pair a second device so each install holds its own account or backs up your wallet over an encrypted BRC-108 / BRC-246 link."
            }

            section { class: "settings-group", "data-aeon-part": "pair-qr",
                h3 { class: "settings-group-title", "This device's pairing code" }
                if !*show_qr.read() {
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        onclick: move |_| { crate::sound::click();
                            if let Ok(mut slot) = peer_lease_show.lock() {
                                if slot.is_none() {
                                    *slot = Some(svc_show_qr.brc100.acquire_device_peer_lease());
                                }
                            }
                            show_qr.set(true);
                        },
                        ScanQrIcon { size: 16 }
                        button::Label { "Show my code" }
                    }
                } else if let (Some(ref json_str), Some(ref src_str)) = (&pair_json, &qr_src) {
                    {
                        let copy_json = json_str.clone();
                        let pixels = qr_pixels.clone();
                        rsx! {
                            div { style: "display: flex; flex-direction: column; gap: 10px; align-items: flex-start;",
                                div {
                                    class: "qr-frame",
                                    style: "width: 180px; height: 180px; padding: 10px; background: #fff; border-radius: 12px;",
                                    img {
                                        src: "{src_str}",
                                        "aeon-image": pixels,
                                        width: "160",
                                        height: "160",
                                        style: "width: 100%; height: 100%; display: block;",
                                        alt: "Device pairing QR code",
                                        draggable: "false",
                                    }
                                }
                                div { class: "actions", style: "display: flex; gap: 8px;",
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost",
                                        onclick: move |_| { crate::sound::click();
                                            if crate::state::copy_secret_to_clipboard(&copy_json).is_ok() {
                                                toast.set(Some(ToastNotice {
                                                    title: "Pairing code copied".into(),
                                                    body: Some("Clipboard auto-clears in 60s.".into()),
                                                    tone: "success",
                                                }));
                                            }
                                        },
                                        CopyIcon { size: 15 }
                                        button::Label { "Copy code" }
                                    }
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost",
                                        onclick: move |_| { crate::sound::click();
                                            if let Ok(mut slot) = peer_lease_hide.lock() {
                                                *slot = None;
                                            }
                                            show_qr.set(false);
                                        },
                                        button::Label { "Hide" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            section { class: "settings-group", "data-aeon-part": "link-peer",
                h3 { class: "settings-group-title", "Link another device" }
                div { style: "display: flex; gap: 8px; align-items: center;",
                    input {
                        class: "mono",
                        style: "flex: 1;",
                        placeholder: "Paste device pairing JSON code",
                        value: "{paste_code}",
                        oninput: move |e| paste_code.set(e.value()),
                    }
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        disabled: paste_code.read().trim().is_empty(),
                        onclick: move |_| { crate::sound::click();
                            let raw = paste_code.read().clone();
                            match svc_link.link_peer_from_json(&raw) {
                                Ok(row) => {
                                    paste_code.set(String::new());
                                    let next = *rev.read() + 1;
                                    rev.set(next);
                                    toast.set(Some(ToastNotice {
                                        title: "Device linked".into(),
                                        body: Some(row.label),
                                        tone: "success",
                                    }));
                                }
                                Err(e) => toast.set(Some(ToastNotice {
                                    title: "Link failed".into(),
                                    body: Some(e),
                                    tone: "error",
                                })),
                            }
                        },
                        button::Label { "Link device" }
                    }
                }
            }

            if !peers.is_empty() {
                section { class: "settings-group", "data-aeon-part": "linked-devices",
                    h3 { class: "settings-group-title", "Linked devices ({peers.len()})" }
                    ul { class: "settings-list",
                        for peer in peers.iter() {
                            {
                                let pid = peer.device_id.clone();
                                let pid_rm = peer.device_id.clone();
                                let plabel = peer.label.clone();
                                let pkey = truncate_mid(&peer.identity_key, 8);
                                let svc_rm = Arc::clone(&services);
                                rsx! {
                                    li { key: "{pid}",
                                        list_row::Root { "data-aeon-layout": "control",
                                            list_row::Label { "{plabel}" }
                                            list_row::Description { "{pkey}" }
                                            list_row::Trailing {
                                                button::Root {
                                                    variant: button::ButtonVariant::Ghost,
                                                    class: "btn btn-ghost settings-action-btn",
                                                    onclick: move |_| { crate::sound::click();
                                                        svc_rm.remove_peer_device(&pid_rm);
                                                        let next = *rev.read() + 1;
                                                        rev.set(next);
                                                    },
                                                    button::Label { "Remove" }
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

            section { class: "settings-group", "data-aeon-part": "related",
                h3 { class: "settings-group-title", "Related" }
                ul { class: "settings-list",
                    SettingsNavRow {
                        label: "Key slices",
                        description: "Save 2-of-3 BRC-140 recovery slices",
                        icon: setting_icon(SettingSubpage::Backup),
                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::Backup))) },
                    }
                    SettingsNavRow {
                        label: "History backup",
                        description: "Download or restore an encrypted .brc39 bundle",
                        icon: setting_icon(SettingSubpage::HistoryBackup),
                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Setting(SettingSubpage::HistoryBackup))) },
                    }
                }
            }

            SettingsFeatureAbout {
                tags: &["BRC-108", "BRC-246", "BRC-249"],
                copy: "Devices share a vault by holding separate accounts and exchanging signed release requests directly over the vault link.",
            }
        }
    }
}

/// 1:1 port of `src/components/ChartAppsPanel.tsx`, `src/components/AppReview.tsx`, and `src/components/ChartAppView.tsx`.
#[component]
pub fn ChartAppsPanel(
    mut toast: Signal<Option<ToastNotice>>,
    #[props(default)] initial_app_id: Option<String>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let apps = use_hook(load_builtin_chart_apps);
    let initial_selected = initial_app_id
        .as_ref()
        .and_then(|id| apps.iter().find(|a| &a.id == id).cloned());
    let initial_verified = initial_selected.as_ref().is_some_and(|a| a.verified);
    let initial_state_val = initial_selected
        .as_ref()
        .map(|a| a.initial_state.clone())
        .unwrap_or_default();
    let chart_apps = use_aeon_machine_with::<ChartAppsMachine>(ChartAppsInput {
        app_id: initial_selected.as_ref().map(|a| a.id.clone()),
        verified: initial_verified,
    });
    let mut active_state = use_signal(move || initial_state_val);

    let chart_state = chart_apps.state();
    let chart_ctx = chart_apps.context();
    let selected_app = chart_ctx
        .app_id
        .as_deref()
        .and_then(|id| apps.iter().find(|a| a.id == id).cloned());

    if let Some(app) = selected_app {
        if chart_state == ChartAppsState::Reviewing {
            let author_id = app.author_identity_key.clone();
            let author_name = app.author_name.clone();
            let verified = app.verified;
            let effects = app.effects.clone();
            let initial = app.initial_state.clone();
            return rsx! {
                div {
                    class: "nav-child-panel",
                    "data-aeon-scope": "chart-app-review",
                    "data-aeon-state": "{chart_apps.state_attr()}",
                    style: "display: flex; flex-direction: column; gap: 12px;",
                    h3 { "{app.name}" }
                    p { class: "settings-row-desc", "{app.summary}" }
                    ul { class: "identity-list",
                        li { class: "identity-field",
                            span { class: "identity-field-label", "App ID" }
                            strong { class: "mono", "{app.id} (v{app.version})" }
                        }
                        li { class: "identity-field",
                            span { class: "identity-field-label", "Author" }
                            strong { class: "mono", "{author_name}" }
                        }
                        if !author_id.is_empty() {
                            li { class: "identity-field",
                                span { class: "identity-field-label", "Signed by" }
                                strong { class: "mono", "{truncate_mid(&author_id, 12)}" }
                            }
                        }
                        li { class: "identity-field",
                            span { class: "identity-field-label", "Signature" }
                            strong { class: "mono", if verified { "Verified (BRC-100)" } else { "Unverified" } }
                        }
                    }
                    if !effects.is_empty() {
                        div {
                            h4 { class: "settings-group-title", "Declared wallet effects" }
                            ul { class: "identity-list",
                                for (idx, (needs_approval, desc)) in effects.iter().enumerate() {
                                    li { key: "{idx}", class: "identity-field",
                                        span { class: "identity-field-label", "{desc}" }
                                        strong { class: "mono", if *needs_approval { "Requires approval" } else { "Read-only" } }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "actions", style: "display: flex; gap: 8px;",
                        button::Root {
                            variant: button::ButtonVariant::Solid,
                            class: "btn btn-primary",
                            disabled: !verified,
                            onclick: move |_| { crate::sound::click();
                                active_state.set(initial.clone());
                                chart_apps.send(ChartAppsEvent::Run);
                            },
                            button::Label { "Open app" }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click(); chart_apps.reset(ChartAppsInput::default()) },
                            button::Label { "Back to apps" }
                        }
                    }
                }
            };
        }

        let cur_state = active_state.read().clone();
        let app_id_review = app.id.clone();
        let app_verified = app.verified;
        let state_obj = app
            .raw_json
            .get("states")
            .and_then(|s| s.get(&cur_state));
        let transitions: Vec<(String, String, Option<serde_json::Value>)> = state_obj
            .and_then(|s| s.get("on"))
            .and_then(|o| o.as_object())
            .map(|map| {
                map.iter()
                    .filter_map(|(evt, target)| {
                        let t = target
                            .as_str()
                            .or_else(|| target.get("target").and_then(|v| v.as_str()))?;
                        let effect = target
                            .get("effect")
                            .or_else(|| target.get("walletEffect"))
                            .cloned()
                            .or_else(|| {
                                app.raw_json
                                    .get("states")
                                    .and_then(|s| s.get(t))
                                    .and_then(|st| st.get("effect").or_else(|| st.get("invoke")))
                                    .cloned()
                            });
                        Some((evt.clone(), t.to_string(), effect))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let chart_origin = format!("https://{}.chart.handcash.app", app.id);

        return rsx! {
            div {
                class: "nav-child-panel",
                "data-aeon-scope": "chart-app-view",
                "data-aeon-state": "{cur_state}",
                style: "display: flex; flex-direction: column; gap: 14px;",
                div { style: "display: flex; justify-content: space-between; align-items: center;",
                    div {
                        h3 { "{app.name}" }
                        p { class: "settings-row-desc mono", "State: {cur_state}" }
                    }
                    div { class: "actions", style: "display: flex; gap: 6px;",
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click();
                                chart_apps.reset(ChartAppsInput {
                                    app_id: Some(app_id_review.clone()),
                                    verified: app_verified,
                                });
                            },
                            button::Label { "Review" }
                        }
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click(); chart_apps.reset(ChartAppsInput::default()) },
                            button::Label { "Close" }
                        }
                    }
                }
                p { class: "settings-row-desc", "{app.summary}" }
                if !transitions.is_empty() {
                    div { class: "actions", style: "display: flex; gap: 8px; flex-wrap: wrap;",
                        for (evt, target, effect_opt) in transitions {
                            {
                                let next_target = target.clone();
                                let evt_label = evt.clone();
                                let evt_toast = evt.clone();
                                let svc_eff = Arc::clone(&services);
                                let orig_eff = chart_origin.clone();
                                rsx! {
                                    button::Root {
                                        key: "{evt_label}",
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary",
                                        onclick: move |_| { crate::sound::click();
                                            active_state.set(next_target.clone());
                                            if let Some(ref eff) = effect_opt {
                                                if let Some(method) = eff
                                                    .get("method")
                                                    .or_else(|| eff.get("brc100"))
                                                    .and_then(|v| v.as_str())
                                                {
                                                    let params = eff
                                                        .get("params")
                                                        .or_else(|| eff.get("args"))
                                                        .cloned()
                                                        .unwrap_or_else(|| serde_json::json!({}));
                                                    let svc = Arc::clone(&svc_eff);
                                                    let path = format!("/{}", method.trim_start_matches('/'));
                                                    let body = params.to_string();
                                                    let mut hdrs = std::collections::HashMap::new();
                                                    hdrs.insert("origin".to_string(), orig_eff.clone());
                                                    let mut t_sig = toast;
                                                    let m_label = method.to_string();
                                                    spawn(async move {
                                                        let rt = svc.engine.runtime_handle().clone();
                                                        let res = rt
                                                            .spawn_blocking(move || {
                                                                crate::brc100_native::handle_brc100_request_with_transport(
                                                                    &svc,
                                                                    "POST",
                                                                    &path,
                                                                    &hdrs,
                                                                    &body,
                                                                    crate::brc100_native::TransportClass::InApp,
                                                                )
                                                            })
                                                            .await;
                                                        match res {
                                                            Ok(reply) if reply.status == 200 => {
                                                                t_sig.set(Some(ToastNotice {
                                                                    title: format!("Executed {m_label}"),
                                                                    body: None,
                                                                    tone: "success",
                                                                }));
                                                            }
                                                            Ok(reply) => {
                                                                let msg = serde_json::from_str::<serde_json::Value>(&reply.body)
                                                                    .ok()
                                                                    .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                                                    .unwrap_or(reply.body);
                                                                t_sig.set(Some(ToastNotice {
                                                                    title: format!("{m_label} declined"),
                                                                    body: Some(msg),
                                                                    tone: "error",
                                                                }));
                                                            }
                                                            Err(e) => {
                                                                t_sig.set(Some(ToastNotice {
                                                                    title: format!("{m_label} failed"),
                                                                    body: Some(e.to_string()),
                                                                    tone: "error",
                                                                }));
                                                            }
                                                        }
                                                    });
                                                    return;
                                                }
                                            }
                                            toast.set(Some(ToastNotice {
                                                title: format!("Event: {evt_toast}"),
                                                body: None,
                                                tone: "info",
                                            }));
                                        },
                                        button::Label { "{evt_label} → {target}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };
    }

    rsx! {
            div {
                class: "nav-section-body settings-scroll",
                "data-aeon-scope": "chart-apps",
                "data-aeon-state": "{chart_apps.state_attr()}",
                p { class: "settings-hint",
                    "Chart apps are pure signed JSON statecharts. Every wallet action they request is declared up front and approved through your BRC-100 wallet."
                }
                section { class: "settings-group", "data-aeon-part": "builtin-apps",
                    h3 { class: "settings-group-title", "Verified apps ({apps.len()})" }
                    ul { class: "settings-list",
                        for app in apps.iter() {
                            {
                                let app_id_open = app.id.clone();
                                let app_id_review = app.id.clone();
                                let app_verified = app.verified;
                                let initial = app.initial_state.clone();
                                rsx! {
                                    li { key: "{app.id}",
                                        list_row::Root { "data-aeon-layout": "control",
                                            list_row::Leading {
                                                span { class: "settings-row-icon", "data-tone": "default",
                                                    AppsIcon { size: 20 }
                                                }
                                            }
                                            list_row::Label { "{app.name}" }
                                            list_row::Description { "{app.summary}" }
                                            list_row::Trailing {
                                                div { class: "actions", style: "display: flex; gap: 6px;",
                                                    button::Root {
                                                        variant: button::ButtonVariant::Ghost,
                                                        class: "btn btn-ghost settings-action-btn",
                                                        onclick: move |_| { crate::sound::click();
                                                            chart_apps.send(ChartAppsEvent::Open {
                                                                app_id: app_id_review.clone(),
                                                                verified: app_verified,
                                                            });
                                                        },
                                                        button::Label { "Review" }
                                                    }
                                                    button::Root {
                                                        variant: button::ButtonVariant::Solid,
                                                        class: "btn btn-primary settings-action-btn",
                                                        onclick: move |_| { crate::sound::click();
                                                            active_state.set(initial.clone());
                                                            chart_apps.send(ChartAppsEvent::Open {
                                                                app_id: app_id_open.clone(),
                                                                verified: app_verified,
                                                            });
                                                            chart_apps.send(ChartAppsEvent::Run);
                                                        },
                                                        button::Label { "Open" }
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

#[cfg(test)]
mod profile_image_tests {
    use super::sniff_profile_image_mime;

    #[test]
    fn sniffs_valid_image_magic_bytes() {
        assert_eq!(
            sniff_profile_image_mime(b"\x89PNG\r\n\x1a\nrest"),
            Some("image/png")
        );
        assert_eq!(
            sniff_profile_image_mime(b"\xFF\xD8\xFF\xE0rest"),
            Some("image/jpeg")
        );
        assert_eq!(
            sniff_profile_image_mime(b"RIFF\x10\x00\x00\x00WEBPextra"),
            Some("image/webp")
        );
    }

    #[test]
    fn rejects_invalid_or_spoofed_image_headers() {
        assert_eq!(sniff_profile_image_mime(b""), None);
        assert_eq!(sniff_profile_image_mime(b"<svg></svg>"), None);
        assert_eq!(sniff_profile_image_mime(b"RIFF\x00\x00\x00\x00WAVE"), None);
        assert_eq!(sniff_profile_image_mime(b"\x89PNG"), None);
        assert_eq!(sniff_profile_image_mime(b"\xFF\xD8"), None);
    }
}
