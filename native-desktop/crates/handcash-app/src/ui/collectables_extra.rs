// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Phase 6 Collectables & Tokens extended components.
//! 1:1 port of:
//! - `src/components/FungibleTokenFace.tsx`
//! - `src/components/DeferredModelViewer.tsx`
//! - `src/components/AssetHistoryList.tsx`
//! - `src/components/CollectableSendingMark.tsx`
//! - `src/components/BntShelf.tsx`

use crate::icons::{
    CheckIcon, CloseIcon, CollectablesIcon, CopyIcon, FireIcon, LaunchIcon, ListingIcon, PayIcon,
    ReceiveIcon, SendIcon, VerifiedIcon,
};
use crate::machines::{NavChild, ToastNotice};
use crate::state::{copy_to_clipboard, truncate_mid, WalletSnapshot};
use crate::ui::primitives::{DeferredImage, LoadingSpinner};
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::{button, field};
use dioxus::prelude::*;
use handcash_machines::bnt_holdings::{
    parse_token_amount, BntAssetKind, BntAssetSummary, BntHoldingsEvent, BntHoldingsInput,
    BntHoldingsMachine, CacheState, CacheView,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use handcash_machines::model_viewer::{ModelViewerEvent, ModelViewerMachine, ModelViewerState};

pub const HANDCASH_MARKET_INVENTORY_URL: &str = "https://market.handcash.io/#/inventory";

/// 1:1 port of `src/components/FungibleTokenFace.tsx`.
#[component]
pub fn FungibleTokenFace(
    token_id: String,
    sym: String,
    #[props(default)] icon_url: Option<String>,
    size: u32,
    #[props(default)] class: Option<String>,
) -> Element {
    let _ = token_id;
    let icon_size = if size >= 120 { 36 } else if size <= 56 { 22 } else { 28 };
    let radius = if size >= 120 { 12 } else if size <= 56 { 6 } else { 10 };
    let cls = match class.as_deref() {
        Some(c) if !c.is_empty() => format!("fungible-avatar {c}"),
        _ => "fungible-avatar".to_string(),
    };
    let style = format!("--fungible-face: {size}px; --art-radius: {radius}px;");
    let state = if icon_url.is_some() { "icon" } else { "placeholder" };
    let is_local = icon_url
        .as_deref()
        .is_some_and(|u| u.starts_with("data:") || u.starts_with("blob:"));
    let fallback = rsx! {
        span { class: "collectable-media-fallback", aria_hidden: "true",
            CollectablesIcon { size: icon_size }
        }
    };
    rsx! {
        span { class: "{cls}", "data-aeon-state": "{state}", style: "{style}",
            if let Some(url) = icon_url {
                if is_local {
                    crate::ui::artwork::ArtworkImage {
                        class: "fungible-avatar-image".to_string(),
                        src: url,
                        alt: sym.clone(),
                        width: size,
                        height: size,
                    }
                } else {
                    DeferredImage {
                        class: Some("fungible-avatar-image".to_string()),
                        src: Some(url),
                        alt: sym,
                        width: Some(size),
                        height: Some(size),
                        fallback: Some(fallback),
                    }
                }
            } else {
                {fallback}
            }
        }
    }
}

/// 1:1 port of `src/components/DeferredModelViewer.tsx`.
/// Renders an orthographic native SVG wireframe preview plus Open externally action.
#[component]
pub fn DeferredModelViewer(
    src: String,
    alt: String,
    #[props(default)] on_open_external: Option<EventHandler<String>>,
) -> Element {
    let viewer = use_aeon_machine::<ModelViewerMachine>();
    let decoded = crate::native_media_auth::decode_glb_data_uri(&src)
        .map(|bytes| crate::native_media_auth::render_glb_wireframe_svg(&bytes, &alt));
    let has_valid_glb = matches!(&decoded, Some(Ok(_)));
    let err_msg = match &decoded {
        Some(Err(e)) => Some(e.clone()),
        None => Some("Interactive 3D preview requires inline GLB data or opening externally.".to_string()),
        Some(Ok(_)) => None,
    };
    if matches!(viewer.state(), ModelViewerState::Loading) {
        if has_valid_glb {
            viewer.send(ModelViewerEvent::Ready);
        } else if let Some(error) = err_msg.clone() {
            viewer.send(ModelViewerEvent::Fail { error });
        }
    }
    let open_src = src.clone();
    rsx! {
        div {
            class: "collectable-model-viewer",
            "data-aeon-scope": "model-viewer",
            "data-aeon-state": "ready",
            if let Some(Ok((summary, preview_svg))) = decoded {
                div { class: "collectable-model-preview", dangerous_inner_html: "{preview_svg}" }
                div { class: "collectable-model-fallback", role: "status",
                    strong { "{alt}" }
                    span { "glTF v{summary.version} · {summary.mesh_count} meshes · {summary.vertex_count} vertices" }
                    if let Some(cb) = on_open_external {
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| cb.call(open_src.clone()),
                            button::Label { "Open externally" }
                        }
                    }
                }
            } else {
                div { class: "collectable-model-fallback", role: "alert",
                    strong { "3D preview unavailable" }
                    span { "{viewer.context().error.clone().or_else(|| err_msg.clone()).unwrap_or_default()}" }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| viewer.send(ModelViewerEvent::Retry),
                            button::Label { "Try again" }
                        }
                        if let Some(cb) = on_open_external {
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: move |_| cb.call(open_src.clone()),
                                button::Label { "Open externally" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Timeline entry for `AssetHistoryList`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemHistoryEventView {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub when_label: Option<String>,
    pub contact_label: Option<String>,
    pub asset_name: Option<String>,
}

/// 1:1 port of `src/components/AssetHistoryList.tsx`.
#[component]
pub fn AssetHistoryList(
    events: Vec<ItemHistoryEventView>,
    #[props(default)] on_open_event: Option<EventHandler<String>>,
    #[props(default)] on_open_contact: Option<EventHandler<String>>,
    #[props(default)] on_open_asset: Option<EventHandler<String>>,
) -> Element {
    if events.is_empty() {
        return rsx! {};
    }
    rsx! {
        section {
            class: "item-history",
            "data-aeon-part": "history",
            "data-aeon-scope": "item-history",
            h4 { class: "field-static-label", "History" }
            ol { class: "item-history-list",
                for ev in events {
                    li { key: "{ev.id}", "data-aeon-state": "{ev.kind}",
                        span { class: "item-history-node",
                            span {
                                class: "history-action-badge",
                                "data-action": "{ev.kind}",
                                aria_label: "{ev.title}",
                                title: "{ev.title}",
                                {
                                    let k = ev.kind.to_ascii_lowercase();
                                    let t = ev.title.to_ascii_lowercase();
                                    if k.contains("burn") || t.contains("burn") {
                                        rsx! { FireIcon { size: 14 } }
                                    } else if k.contains("list") || t.contains("list") {
                                        rsx! { ListingIcon { size: 14 } }
                                    } else if k.contains("cancel") || t.contains("cancel") {
                                        rsx! { CloseIcon { size: 14 } }
                                    } else if k.contains("receiv") || k.contains("buy") || k.contains("purchas") || k.contains("mint") || t.contains("receiv") || t.contains("bought") {
                                        rsx! { ReceiveIcon { size: 14 } }
                                    } else if k.contains("spent") || k.contains("send") || k.contains("sent") || k.contains("sale") || t.contains("sent") {
                                        rsx! { SendIcon { size: 14 } }
                                    } else {
                                        rsx! { CollectablesIcon { size: 14 } }
                                    }
                                }
                            }
                        }
                        div { class: "item-history-copy",
                            if let Some(cb) = on_open_event {
                                {
                                    let ev_id = ev.id.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "payment-tx-id is-link",
                                            style: "text-align:left;font-weight:700;",
                                            title: "View transaction",
                                            onclick: move |_| cb.call(ev_id.clone()),
                                            "{ev.title}"
                                        }
                                    }
                                }
                            } else {
                                strong { "{ev.title}" }
                            }
                            span { "{ev.detail}" }
                            if ev.contact_label.is_some() || ev.asset_name.is_some() {
                                div { class: "item-history-links",
                                    if let Some(contact) = ev.contact_label.clone() {
                                        button {
                                            r#type: "button",
                                            class: "item-history-chip",
                                            title: "Open contact",
                                            onclick: move |_| {
                                                if let Some(cb) = on_open_contact {
                                                    cb.call(contact.clone());
                                                }
                                            },
                                            "{contact}"
                                        }
                                    }
                                    if let Some(asset) = ev.asset_name.clone() {
                                        button {
                                            r#type: "button",
                                            class: "item-history-chip",
                                            title: "Open asset",
                                            onclick: move |_| {
                                                if let Some(cb) = on_open_asset {
                                                    cb.call(asset.clone());
                                                }
                                            },
                                            "{asset}"
                                        }
                                    }
                                }
                            }
                            if let Some(when) = ev.when_label {
                                time { "{when}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

pub fn in_flight_action_for_verb(verb: &str) -> &'static str {
    let lower = verb.to_ascii_lowercase();
    if lower.starts_with("burn") {
        "burn"
    } else if lower.starts_with("list") {
        "list"
    } else if lower.starts_with("cancel") {
        "cancel"
    } else if lower.starts_with("buy") {
        "buy"
    } else {
        "send"
    }
}

/// 1:1 port of `src/components/CollectableSendingMark.tsx`.
#[component]
pub fn CollectableSendingMark(
    sending: bool,
    #[props(default = "Sending".to_string())] verb: String,
) -> Element {
    if !sending {
        return rsx! {};
    }
    let action = in_flight_action_for_verb(&verb);
    rsx! {
        span {
            class: "collectable-sending-mark",
            "data-action": "{action}",
            aria_live: "polite",
            aria_label: "{verb}",
            title: "{verb}",
            LoadingSpinner { size: "sm".to_string() }
            if action == "burn" {
                FireIcon { size: 14 }
            } else if action == "list" {
                ListingIcon { size: 14 }
            } else if action == "cancel" {
                CloseIcon { size: 14 }
            } else if action == "buy" {
                PayIcon { size: 14 }
            } else {
                SendIcon { size: 14 }
            }
        }
    }
}

/// 1:1 port of `CollectableListedMark` in `src/components/CollectableSendingMark.tsx`.
#[component]
pub fn CollectableListedMark(
    label: String,
    #[props(default = "listed".to_string())] mark: String,
) -> Element {
    rsx! {
        span {
            class: "collectable-listed-mark",
            "data-aeon-state": "{mark}",
            aria_label: "{label}",
            title: "{label}",
            "{label}"
        }
    }
}

/// Format base-unit token balances with decimal places and grouping (matching TS `formatTokenAmount`).
pub fn format_token_amount_str(raw: &str, dec: u8) -> String {
    let digits: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return "0".to_string();
    }
    let d = dec as usize;
    if d == 0 {
        return group_decimal_digits(trimmed);
    }
    let (whole_raw, frac_raw) = if trimmed.len() <= d {
        ("0".to_string(), format!("{}{trimmed}", "0".repeat(d - trimmed.len())))
    } else {
        let split = trimmed.len() - d;
        (trimmed[..split].to_string(), trimmed[split..].to_string())
    };
    let frac = frac_raw.trim_end_matches('0');
    let whole = group_decimal_digits(&whole_raw);
    if frac.is_empty() {
        whole
    } else {
        format!("{whole}.{frac}")
    }
}

fn group_decimal_digits(digits: &str) -> String {
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn bnt_supply_label_from_snapshot(a: &crate::bnt_native::SnapshotBntAsset) -> Option<String> {
    if a.kind == "item" {
        return None;
    }
    let lbl = a
        .sym
        .as_deref()
        .or(a.name.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(a.asset_id.as_str());
    match a.supply_policy.as_str() {
        "fixed" => Some("Fixed supply".to_string()),
        "open" => Some("Open supply, no cap".to_string()),
        "capped" => {
            let mut caps = Vec::new();
            if let Some(ref max) = a.supply_max {
                let max_fmt = format!("{} {lbl}", format_token_amount_str(max, a.dec));
                if let Some(ref issued_u) = a.supply_issued_units {
                    let iss_fmt = format!("{} {lbl}", format_token_amount_str(issued_u, a.dec));
                    caps.push(format!("{iss_fmt} of {max_fmt} minted"));
                } else {
                    caps.push(format!("capped at {max_fmt}"));
                }
            }
            if let Some(ref size) = a.supply_size {
                if let Some(ref issued_m) = a.supply_issued_members {
                    caps.push(format!("{issued_m} of {size} items"));
                } else {
                    caps.push(format!("up to {size} items"));
                }
            }
            if caps.is_empty() {
                Some("Capped supply".to_string())
            } else {
                Some(format!("Capped supply: {}", caps.join(", ")))
            }
        }
        _ => None,
    }
}

/// Convert a `SnapshotBntAsset` into a `BntAssetView` for `BntChip` / `TokenShelf` / `BntShelf`.
pub fn bnt_asset_view_from_snapshot(a: &crate::bnt_native::SnapshotBntAsset) -> BntAssetView {
    let amount_display = if a.kind == "item" {
        if a.collection.as_deref().is_some_and(|c| !c.trim().is_empty()) {
            "Collection item".to_string()
        } else {
            "Item".to_string()
        }
    } else {
        format_token_amount_str(&a.balance, a.dec)
    };
    BntAssetView {
        asset_id: a.asset_id.clone(),
        sym: a.sym.clone().unwrap_or_default(),
        name: a.name.clone().unwrap_or_default(),
        kind: a.kind.clone(),
        amount_display,
        supply_label: bnt_supply_label_from_snapshot(a),
        image_url: a.image_url.clone(),
    }
}

/// BNT asset summary for `BntShelf`, `TokenShelf`, and `BntChip`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BntAssetView {
    pub asset_id: String,
    pub sym: String,
    pub name: String,
    pub kind: String,
    pub amount_display: String,
    pub supply_label: Option<String>,
    pub image_url: Option<String>,
}

impl BntAssetView {
    pub fn display_label(&self) -> String {
        if !self.sym.is_empty() {
            self.sym.clone()
        } else if !self.name.is_empty() {
            self.name.clone()
        } else if self.asset_id.len() > 8 {
            format!("{}…", &self.asset_id[..8])
        } else {
            self.asset_id.clone()
        }
    }
}

/// 1:1 port of `BntChip` in `src/components/BntShelf.tsx`, with optional inventory selection.
#[component]
pub fn BntChip(
    asset: BntAssetView,
    #[props(default = "grid".to_string())] view: String,
    #[props(default)] composing: bool,
    #[props(default)] selected: bool,
    #[props(default)] on_select: Option<EventHandler<bool>>,
    on_open: EventHandler<String>,
) -> Element {
    let lbl = asset.display_label();
    let face_size = if view == "grid" { 72 } else { 56 };
    let title = match asset.supply_label.as_deref() {
        Some(s) => format!("{lbl} · BNT · {s}"),
        None => format!("{lbl} · BNT"),
    };
    let id = asset.asset_id.clone();
    let chip_cls = if selected {
        "token-chip is-selected"
    } else {
        "token-chip"
    };
    rsx! {
        li {
            class: "{chip_cls}",
            "data-aeon-part": "token",
            "data-aeon-state": if composing { "composing" } else if selected { "selected" } else { "idle" },
            "data-selected": if selected { Some("true") } else { None },
            if let Some(cb) = on_select {
                button {
                    r#type: "button",
                    role: "checkbox",
                    class: if selected {
                        "collect-select collect-select--token collectable-select-box is-selected"
                    } else {
                        "collect-select collect-select--token collectable-select-box"
                    },
                    aria_label: if selected { format!("Deselect {lbl}") } else { format!("Select {lbl}") },
                    aria_checked: if selected { "true" } else { "false" },
                    "data-state": if selected { "checked" } else { "unchecked" },
                    "data-checked": if selected { Some("") } else { None },
                    onclick: move |e| {
                        e.stop_propagation();
                        cb.call(!selected);
                    },
                    if selected {
                        CheckIcon { size: 12 }
                    }
                }
            }
            button {
                r#type: "button",
                class: "token-chip-main",
                title: "{title}",
                aria_label: "{lbl}, {asset.amount_display}, BNT. Open",
                onclick: move |_| on_open.call(id.clone()),
                span { class: "collectable-media collectable-media-sm collectable-media-token token-chip-face",
                    FungibleTokenFace {
                        token_id: asset.asset_id.clone(),
                        sym: lbl.clone(),
                        icon_url: asset.image_url.clone(),
                        size: face_size,
                    }
                }
                strong { class: "token-chip-sym", title: "{lbl}", "{lbl}" }
                span { class: "fungible-card-amount token-chip-amount", "{asset.amount_display}" }
            }
        }
    }
}

/// 1:1 port of `TokenShelf` in `src/components/BntShelf.tsx`.
#[component]
pub fn TokenShelf(
    assets: Vec<BntAssetView>,
    #[props(default = "grid".to_string())] view: String,
    #[props(default)] composing_id: Option<String>,
    #[props(default)] selected_ids: Option<BTreeSet<String>>,
    #[props(default)] on_toggle_select: Option<EventHandler<(String, bool)>>,
    #[props(default)] label: Option<String>,
    on_open: EventHandler<String>,
) -> Element {
    rsx! {
        ul {
            class: "token-strip",
            role: "list",
            aria_label: label.unwrap_or_default(),
            "data-aeon-part": "token-strip",
            "data-aeon-state": "{view}",
            for asset in assets {
                {
                    let aid_sel = asset.asset_id.clone();
                    let is_sel = selected_ids
                        .as_ref()
                        .is_some_and(|set| set.contains(&asset.asset_id));
                    let on_select = on_toggle_select.map(move |cb| {
                        let aid = aid_sel.clone();
                        EventHandler::new(move |on: bool| cb.call((aid.clone(), on)))
                    });
                    rsx! {
                        BntChip {
                            key: "{asset.asset_id}",
                            composing: composing_id.as_deref() == Some(asset.asset_id.as_str()),
                            selected: is_sel,
                            on_select,
                            asset,
                            view: view.clone(),
                            on_open,
                        }
                    }
                }
            }
        }
    }
}

fn resolve_bnt_recipient_key(
    services: &crate::state::AppServices,
    summary: &crate::state::SessionSummary,
    raw: &str,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a recipient $handle or identity key.".to_string());
    }
    let low = trimmed.to_ascii_lowercase();
    if low.len() == 66
        && (low.starts_with("02") || low.starts_with("03"))
        && low.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Ok(low);
    }
    let needle = low.trim_start_matches('$');
    let own_handle = summary
        .handle
        .trim()
        .trim_start_matches('$')
        .to_ascii_lowercase();
    if !own_handle.is_empty() && needle == own_handle {
        return Ok(summary.identity_key.to_ascii_lowercase());
    }
    if let Some(friend) = services.list_friends().into_iter().find(|f| {
        f.handle
            .as_deref()
            .map(|h| h.trim().trim_start_matches('$').to_ascii_lowercase())
            .is_some_and(|h| h == needle)
            || f.label.trim().trim_start_matches('$').to_ascii_lowercase() == needle
    }) {
        return Ok(friend.identity_key.trim().to_ascii_lowercase());
    }
    Err(format!(
        "Could not resolve recipient '{trimmed}'. Use a contact's $handle or a 66-hex identity key."
    ))
}

/// 1:1 port of `src/components/BntShelf.tsx`.
#[component]
pub fn BntShelf(
    assets: Vec<BntAssetView>,
    #[props(default)] all_assets: Vec<crate::bnt_native::SnapshotBntAsset>,
    #[props(default)] composing_ext: Option<Signal<Option<String>>>,
    #[props(default = "grid".to_string())] view: String,
    #[props(default)] error: Option<String>,
) -> Element {
    let services = try_use_context::<Arc<crate::state::AppServices>>();
    let holdings_chart = use_aeon_machine_with::<BntHoldingsMachine>(BntHoldingsInput {
        key: "bnt-shelf".to_string(),
    });
    let mut recipient = use_signal(String::new);
    let mut amount = use_signal(String::new);
    let action_chart = use_aeon_machine::<handcash_machines::async_action::AsyncActionMachine>();

    // Keep `BntHoldingsMachine` fed with all held BNT assets so it enters `ready.browsing`
    // and validates `Open { asset_id }` / `Close` transitions.
    let chart_summaries: Vec<BntAssetSummary> = if !all_assets.is_empty() {
        all_assets
            .iter()
            .map(|a| BntAssetSummary {
                asset_id: a.asset_id.clone(),
                kind: if a.kind == "item" {
                    BntAssetKind::Item
                } else {
                    BntAssetKind::Token
                },
                mode: a.mode.clone(),
                sym: a.sym.clone(),
                dec: a.dec,
                issuers: a.issuers.clone(),
                balance: a.balance.clone(),
                outputs: a.outputs,
                authority: a.authority,
                deploy: a.deploy.clone(),
            })
            .collect()
    } else {
        assets
            .iter()
            .map(|a| BntAssetSummary {
                asset_id: a.asset_id.clone(),
                kind: if a.kind == "item" {
                    BntAssetKind::Item
                } else {
                    BntAssetKind::Token
                },
                mode: "open".to_string(),
                sym: if a.sym.is_empty() { None } else { Some(a.sym.clone()) },
                dec: 0,
                issuers: Vec::new(),
                balance: a.amount_display.clone(),
                outputs: 1,
                authority: false,
                deploy: String::new(),
            })
            .collect()
    };
    if holdings_chart.context().assets != chart_summaries
        || holdings_chart.context().cache != CacheState::Ready
    {
        holdings_chart.send(BntHoldingsEvent::CacheUpdate {
            cache: "bntHoldings".to_string(),
            key: "bnt-shelf".to_string(),
            view: CacheView {
                state: if error.is_some() {
                    CacheState::Failed
                } else {
                    CacheState::Ready
                },
                data: Some(chart_summaries),
                error: error.clone(),
                loaded_at: Some(1),
            },
        });
    }

    // Synchronize external chip click (from issuer shelves) into the chart.
    if let Some(ext) = composing_ext {
        let desired = ext.read().clone();
        let current = holdings_chart.context().composing.clone();
        if desired != current {
            match desired {
                Some(id) => {
                    holdings_chart.send(BntHoldingsEvent::Open { asset_id: id });
                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Reset);
                }
                None => {
                    holdings_chart.send(BntHoldingsEvent::Close);
                }
            }
        }
    }

    let composing_id = holdings_chart.context().composing.clone();
    let open_snapshot = composing_id
        .as_deref()
        .and_then(|id| all_assets.iter().find(|a| a.asset_id == id).cloned());
    let open_asset = composing_id.as_deref().and_then(|id| {
        open_snapshot
            .as_ref()
            .map(bnt_asset_view_from_snapshot)
            .or_else(|| assets.iter().find(|a| a.asset_id == id).cloned())
    });
    if error.is_none() && open_asset.is_none() && assets.is_empty() {
        return rsx! {};
    }
    let state = if error.is_some() { "failed" } else { "ready" };
    rsx! {
        div { "data-aeon-scope": "bnt-holdings", "data-aeon-state": "{state}",
            if let Some(err) = error {
                div { class: "settings-row", "data-aeon-part": "failed",
                    span { class: "settings-row-desc", "BNT holdings could not be read: {err}" }
                }
            }
            if !assets.is_empty() {
                section {
                    class: "collect-tokens-section",
                    aria_label: "BNT assets without an issuer",
                    "data-aeon-part": "holdings",
                    h3 { class: "collect-section-title", "BNT assets without an issuer" }
                    TokenShelf {
                        assets,
                        view,
                        composing_id: composing_id.clone(),
                        on_open: move |id: String| {
                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Reset);
                            if let Some(mut ext) = composing_ext {
                                ext.set(Some(id.clone()));
                            }
                            holdings_chart.send(BntHoldingsEvent::Open { asset_id: id });
                        },
                    }
                }
            }
            if let Some(asset) = open_asset {
                {
                    let asset_id_send = asset.asset_id.clone();
                    let asset_id_burn = asset.asset_id.clone();
                    let asset_kind_send = asset.kind.clone();
                    let asset_kind_burn = asset.kind.clone();
                    let asset_dec = open_snapshot.as_ref().map(|s| s.dec).unwrap_or(0);
                    let asset_mode = open_snapshot
                        .as_ref()
                        .map(|s| s.mode.clone())
                        .unwrap_or_else(|| "open".to_string());
                    let svc_send = services.clone();
                    let svc_burn = services.clone();
                    let is_busy = matches!(
                        action_chart.state(),
                        handcash_machines::async_action::AsyncActionState::Busy
                    );
                    let msg = if is_busy {
                        action_chart.context().action.clone()
                    } else {
                        action_chart.context().error.clone()
                    };
                    rsx! {
                        div { class: "settings-form settings-form-compact", "data-aeon-part": "bnt-send", "data-aeon-state": "composing",
                            h4 { "Send {asset.display_label()}" }
                            if let Some(ref supply) = asset.supply_label {
                                p { class: "settings-row-desc", "data-aeon-part": "supply", "{supply}" }
                            }
                            field::Root { class: "field",
                                field::Label { r#for: "bnt-recipient", "To" }
                                input {
                                    id: "bnt-recipient",
                                    class: "input",
                                    value: "{recipient}",
                                    disabled: is_busy,
                                    placeholder: "$handle or identity key",
                                    oninput: move |e| recipient.set(e.value()),
                                }
                            }
                            if asset.kind != "item" {
                                field::Root { class: "field",
                                    field::Label { r#for: "bnt-amount", "Amount (you hold {asset.amount_display})" }
                                    input {
                                        id: "bnt-amount",
                                        class: "input",
                                        value: "{amount}",
                                        disabled: is_busy,
                                        placeholder: "0",
                                        oninput: move |e| amount.set(e.value()),
                                    }
                                }
                            }
                            if let Some(ref text) = msg {
                                p { class: "settings-row-desc", "{text}" }
                            }
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    disabled: is_busy,
                                    onclick: move |_| {
                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Reset);
                                        if let Some(mut ext) = composing_ext {
                                            ext.set(None);
                                        }
                                        holdings_chart.send(BntHoldingsEvent::Close);
                                    },
                                    button::Label { "Cancel" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    disabled: is_busy,
                                    onclick: move |_| {
                                        let Some(svc) = svc_burn.clone() else {
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                                                error: "Wallet service unavailable.".to_string(),
                                            });
                                            return;
                                        };
                                        let units = if asset_kind_burn == "item" {
                                            Some("1".to_string())
                                        } else {
                                            parse_token_amount(&amount.read(), asset_dec as u32)
                                        };
                                        let Some(units) = units else {
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                                                error: "Enter a valid positive amount to burn.".to_string(),
                                            });
                                            return;
                                        };
                                        let aid = asset_id_burn.clone();
                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start {
                                            action: "Burning…".to_string(),
                                        });
                                        spawn(async move {
                                            let svc_inner = Arc::clone(&svc);
                                            let res = svc
                                                .engine
                                                .runtime_handle()
                                                .spawn_blocking(move || {
                                                    let active = {
                                                        let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                                                        let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                                                        (a.summary.clone(), a.deriver.clone())
                                                    };
                                                    let reply = crate::bnt_native::burn_bnt_asset(
                                                        &svc_inner,
                                                        &active.0,
                                                        &active.1,
                                                        &serde_json::json!({ "assetId": aid, "amount": units }),
                                                        Some("handcash".to_string()),
                                                    );
                                                    if reply.status == 200 {
                                                        Ok(())
                                                    } else {
                                                        let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                                            .ok()
                                                            .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                                            .unwrap_or_else(|| reply.body.clone());
                                                        Err(desc)
                                                    }
                                                })
                                                .await
                                                .unwrap_or_else(|e| Err(format!("Burn task failed: {e}")));
                                            match res {
                                                Ok(()) => {
                                                    amount.set(String::new());
                                                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                    if let Some(mut ext) = composing_ext {
                                                        ext.set(None);
                                                    }
                                                    holdings_chart.send(BntHoldingsEvent::Close);
                                                }
                                                Err(err) => action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: err }),
                                            }
                                        });
                                    },
                                    button::Label { "Burn" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: is_busy,
                                    onclick: move |_| {
                                        let Some(svc) = svc_send.clone() else {
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                                                error: "Wallet service unavailable.".to_string(),
                                            });
                                            return;
                                        };
                                        let units = if asset_kind_send == "item" {
                                            Some("1".to_string())
                                        } else {
                                            parse_token_amount(&amount.read(), asset_dec as u32)
                                        };
                                        let Some(units) = units else {
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                                                error: "Enter a valid positive amount.".to_string(),
                                            });
                                            return;
                                        };
                                        let raw_rec = recipient.read().clone();
                                        let aid = asset_id_send.clone();
                                        let mode = asset_mode.clone();
                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start {
                                            action: "Sending…".to_string(),
                                        });
                                        spawn(async move {
                                            let svc_inner = Arc::clone(&svc);
                                            let res = svc
                                                .engine
                                                .runtime_handle()
                                                .spawn_blocking(move || {
                                                    let active = {
                                                        let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                                                        let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                                                        (a.summary.clone(), a.deriver.clone())
                                                    };
                                                    let recipient_key = resolve_bnt_recipient_key(&svc_inner, &active.0, &raw_rec)?;
                                                    let body = serde_json::json!({
                                                        "assetId": aid,
                                                        "recipient": recipient_key,
                                                        "amount": units,
                                                    });
                                                    let reply = if mode == "countersign" {
                                                        crate::bnt_native::transfer_countersigned_asset(
                                                            &svc_inner,
                                                            &active.0,
                                                            &active.1,
                                                            &body,
                                                            Some("handcash".to_string()),
                                                        )
                                                    } else {
                                                        crate::bnt_native::transfer_bnt_asset(
                                                            &svc_inner,
                                                            &active.0,
                                                            &active.1,
                                                            &body,
                                                            Some("handcash".to_string()),
                                                        )
                                                    };
                                                    if reply.status == 200 {
                                                        Ok(())
                                                    } else {
                                                        let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                                            .ok()
                                                            .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                                            .unwrap_or_else(|| reply.body.clone());
                                                        Err(desc)
                                                    }
                                                })
                                                .await
                                                .unwrap_or_else(|e| Err(format!("Transfer task failed: {e}")));
                                            match res {
                                                Ok(()) => {
                                                    recipient.set(String::new());
                                                    amount.set(String::new());
                                                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                    if let Some(mut ext) = composing_ext {
                                                        ext.set(None);
                                                    }
                                                    holdings_chart.send(BntHoldingsEvent::Close);
                                                }
                                                Err(err) => action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: err }),
                                            }
                                        });
                                    },
                                    button::Label { "Send" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn BntAssetDetailsPanel(
    asset_id: String,
    chain: String,
    snap: WalletSnapshot,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<crate::ui::chrome::DockSpec>>,
    dock_trigger: Signal<crate::ui::chrome::DockTrigger>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    use crate::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, DockSpec};
    let services = use_context::<Arc<crate::state::AppServices>>();
    let mut recipient = use_signal(String::new);
    let mut amount = use_signal(String::new);
    let action_chart = use_aeon_machine::<handcash_machines::async_action::AsyncActionMachine>();
    let last_seq = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(dock_trigger.read().seq)));

    let asset_opt = snap
        .bnt_assets
        .iter()
        .find(|a| a.asset_id.eq_ignore_ascii_case(&asset_id))
        .cloned();

    let is_busy = matches!(
        action_chart.state(),
        handcash_machines::async_action::AsyncActionState::Busy
    );

    let desired_dock = asset_opt.as_ref().map(|a| {
        let is_nft = a.kind == "item";
        let burn = DockActionSpec::new(
            "burn",
            if is_nft { "Burn item" } else { "Burn" },
            ActionTone::Danger,
            ActionIcon::Fire,
        )
        .short_label("Burn")
        .disabled(is_busy);
        let send = DockActionSpec::new(
            "send",
            if is_nft { "Send item" } else { "Send" },
            ActionTone::Primary,
            ActionIcon::Send,
        )
        .short_label("Send")
        .disabled(is_busy);
        if a.image_url.as_deref().is_some_and(|u| u.starts_with("data:")) {
            DockSpec::three(
                if is_nft { "Collectable actions" } else { "Token actions" },
                burn,
                DockActionSpec::new(
                    "save-image",
                    "Save image",
                    ActionTone::Secondary,
                    ActionIcon::Download,
                )
                .short_label("Save")
                .disabled(is_busy),
                send,
            )
        } else {
            DockSpec {
                aria_label: if is_nft { "Collectable actions" } else { "Token actions" },
                secondary: Some(burn),
                primary: send,
            }
        }
    });
    if *dock_spec.peek() != desired_dock {
        dock_spec.set(desired_dock);
    }

    {
        let asset_for_dock = asset_opt.clone();
        let svc_dock = Arc::clone(&services);
        let last_seq_eff = last_seq.clone();
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == last_seq_eff.get() {
                return;
            }
            last_seq_eff.set(trig.seq);
            let Some(ref a) = asset_for_dock else {
                return;
            };
            let is_nft = a.kind == "item";
            let lbl = bnt_asset_view_from_snapshot(a).display_label();
            match trig.action_id {
                "save-image" => {
                    if let Some(ref img) = a.image_url {
                        crate::ui::collectables::save_image(img.clone(), lbl, toast);
                    }
                }
                "burn" => {
                    let units = if is_nft {
                        Some("1".to_string())
                    } else {
                        parse_token_amount(&amount.read(), a.dec as u32)
                    };
                    let Some(units) = units else {
                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                            error: "Enter a valid positive amount above to burn.".to_string(),
                        });
                        return;
                    };
                    let svc = Arc::clone(&svc_dock);
                    let aid = a.asset_id.clone();
                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start {
                        action: "Burning…".to_string(),
                    });
                    spawn(async move {
                        let svc_inner = Arc::clone(&svc);
                        let res = svc
                            .engine
                            .runtime_handle()
                            .spawn_blocking(move || {
                                let active = {
                                    let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                                    let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                                    (a.summary.clone(), a.deriver.clone())
                                };
                                let reply = crate::bnt_native::burn_bnt_asset(
                                    &svc_inner,
                                    &active.0,
                                    &active.1,
                                    &serde_json::json!({ "assetId": aid, "amount": units }),
                                    Some("handcash".to_string()),
                                );
                                if reply.status == 200 {
                                    Ok(())
                                } else {
                                    let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                        .ok()
                                        .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                        .unwrap_or_else(|| reply.body.clone());
                                    Err(desc)
                                }
                            })
                            .await
                            .unwrap_or_else(|e| Err(format!("Burn task failed: {e}")));
                        match res {
                            Ok(()) => {
                                action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                toast.set(Some(ToastNotice {
                                    title: format!("Burned {lbl}"),
                                    body: None,
                                    tone: "success",
                                }));
                                nav_child.set(None);
                            }
                            Err(err) => action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: err }),
                        }
                    });
                }
                "send" => {
                    let raw_rec = recipient.read().trim().to_string();
                    if raw_rec.is_empty() {
                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                            error: "Enter a recipient ($handle or identity key) above to send.".to_string(),
                        });
                        return;
                    }
                    let units = if is_nft {
                        Some("1".to_string())
                    } else {
                        parse_token_amount(&amount.read(), a.dec as u32)
                    };
                    let Some(units) = units else {
                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                            error: "Enter a valid positive amount above to send.".to_string(),
                        });
                        return;
                    };
                    let svc = Arc::clone(&svc_dock);
                    let aid = a.asset_id.clone();
                    let mode = a.mode.clone();
                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start {
                        action: "Sending…".to_string(),
                    });
                    spawn(async move {
                        let svc_inner = Arc::clone(&svc);
                        let res = svc
                            .engine
                            .runtime_handle()
                            .spawn_blocking(move || {
                                let active = {
                                    let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                                    let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                                    (a.summary.clone(), a.deriver.clone())
                                };
                                let recipient_key = resolve_bnt_recipient_key(&svc_inner, &active.0, &raw_rec)?;
                                let body = serde_json::json!({
                                    "assetId": aid,
                                    "recipient": recipient_key,
                                    "amount": units,
                                });
                                let reply = if mode == "countersign" {
                                    crate::bnt_native::transfer_countersigned_asset(
                                        &svc_inner,
                                        &active.0,
                                        &active.1,
                                        &body,
                                        Some("handcash".to_string()),
                                    )
                                } else {
                                    crate::bnt_native::transfer_bnt_asset(
                                        &svc_inner,
                                        &active.0,
                                        &active.1,
                                        &body,
                                        Some("handcash".to_string()),
                                    )
                                };
                                if reply.status == 200 {
                                    Ok(())
                                } else {
                                    let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                        .ok()
                                        .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                        .unwrap_or_else(|| reply.body.clone());
                                    Err(desc)
                                }
                            })
                            .await
                            .unwrap_or_else(|e| Err(format!("Transfer task failed: {e}")));
                        match res {
                            Ok(()) => {
                                action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                toast.set(Some(ToastNotice {
                                    title: format!("Sent {lbl}"),
                                    body: None,
                                    tone: "success",
                                }));
                                nav_child.set(None);
                            }
                            Err(err) => action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: err }),
                        }
                    });
                }
                _ => {}
            }
        });
    }

    let Some(asset) = asset_opt else {
        return rsx! {
            div {
                class: "nav-child-panel collectable-details",
                "data-aeon-scope": "collectable-details",
                "data-aeon-state": "missing",
                crate::ui::EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 28 } }),
                    title: "Asset unavailable",
                    body: Some("This BNT asset is no longer in the wallet or could not be loaded.".into()),
                }
            }
        };
    };

    let view = bnt_asset_view_from_snapshot(&asset);
    let label = view.display_label();
    let is_item = asset.kind == "item";
    let is_ipt = asset.mode == "countersign";
    let kind_badge = match (is_item, is_ipt) {
        (true, true) => "IPT · Countersigned NFT",
        (true, false) => "Verified · BNT NFT",
        (false, true) => "IPT · Countersigned Token",
        (false, false) => "Verified · BNT Token",
    };
    let basket_name = match (is_item, is_ipt) {
        (true, true) => "iptnft",
        (true, false) => "bntnft",
        (false, true) => "iptft",
        (false, false) => "bntft",
    };
    let issuer_view = asset
        .issuers
        .first()
        .and_then(|k| handcash_engine::collectables::normalize_issuer(k))
        .map(|k| {
            let r = services.resolve_issuer_display(&chain, &k, None, true);
            crate::ui::collectables::IssuerView {
                identity_key: r.identity_key,
                label: r.label,
                state: r.state,
                profile_id: r.profile_id,
                image_url: r.image_url,
                issuer_attested: r.issuer_attested,
            }
        });

    let status_msg = if is_busy {
        action_chart.context().action.clone()
    } else {
        action_chart.context().error.clone()
    };

    let asset_id_copy = asset.asset_id.clone();
    let asset_id_meta = asset.asset_id.clone();
    let id_tag_meta = format!("{basket_name}:{}", asset.asset_id);
    let id_tag_display = truncate_mid(&id_tag_meta, 16);
    let deploy_meta = asset.deploy.clone();
    let col_meta = asset.collection.clone();
    let first_issuer_meta = asset.issuers.first().cloned();

    rsx! {
        div {
            class: "nav-child-panel collectable-details",
            "data-aeon-scope": "collectable-details",
            "data-aeon-state": "ready",

            div { class: "collectable-details-hero",
                div { class: "collectable-media collectable-media-md",
                    FungibleTokenFace {
                        token_id: asset.asset_id.clone(),
                        sym: label.clone(),
                        icon_url: asset.image_url.clone(),
                        size: 96,
                    }
                }
                div { class: "collectable-details-copy",
                    h3 { class: "collectable-details-name", "{label}" }
                    if let Some(iv) = issuer_view {
                        crate::ui::collectables::IssuerIdentityMark {
                            view: iv,
                            class: Some("detail-issuer-mark".to_string()),
                        }
                    }
                    p { class: "collectable-details-app",
                        if is_item {
                            "{view.amount_display}"
                        } else {
                            "Balance: {view.amount_display} {label}"
                        }
                    }
                    p { class: "collectable-authenticity collectable-authenticity-brc150",
                        VerifiedIcon { size: 14 }
                        span { "{kind_badge}" }
                    }
                    if let Some(ref supply) = view.supply_label {
                        p { class: "collectable-details-app", "{supply}" }
                    }
                    div { class: "collectable-details-media-actions",
                        button {
                            r#type: "button",
                            class: "btn btn-ghost btn-icon",
                            onclick: move |_| {
                                match copy_to_clipboard(&asset_id_copy) {
                                    Ok(()) => toast.set(Some(ToastNotice {
                                        title: "Asset ID copied".into(),
                                        body: Some(truncate_mid(&asset_id_copy, 12)),
                                        tone: "success",
                                    })),
                                    Err(e) => toast.set(Some(ToastNotice {
                                        title: "Copy failed".into(),
                                        body: Some(e),
                                        tone: "error",
                                    })),
                                }
                            },
                            CopyIcon { size: 14 }
                            span { "Copy ID" }
                        }
                        button {
                            r#type: "button",
                            class: "btn btn-ghost btn-icon",
                            "data-aeon-part": "open-in-market",
                            onclick: move |_| {
                                if let Err(e) = crate::state::open_external_url(HANDCASH_MARKET_INVENTORY_URL) {
                                    toast.set(Some(ToastNotice {
                                        title: "Could not open Market".into(),
                                        body: Some(e),
                                        tone: "error",
                                    }));
                                }
                            },
                            LaunchIcon { size: 14 }
                            span { "Open in Market" }
                        }
                    }
                }
            }

            div { class: "settings-form settings-form-compact", "data-aeon-part": "bnt-send", "data-aeon-state": "composing",
                h4 { class: "field-static-label", "Send or burn {label}" }
                field::Root { class: "field",
                    field::Label { r#for: "bnt-detail-recipient", "To" }
                    input {
                        id: "bnt-detail-recipient",
                        class: "input",
                        value: "{recipient}",
                        disabled: is_busy,
                        placeholder: "$handle or identity key",
                        oninput: move |e| recipient.set(e.value()),
                    }
                }
                if !is_item {
                    field::Root { class: "field",
                        field::Label { r#for: "bnt-detail-amount", "Amount (you hold {view.amount_display})" }
                        input {
                            id: "bnt-detail-amount",
                            class: "input",
                            value: "{amount}",
                            disabled: is_busy,
                            placeholder: "0",
                            oninput: move |e| amount.set(e.value()),
                        }
                    }
                }
                if let Some(ref text) = status_msg {
                    p { class: "settings-row-desc", "{text}" }
                }
            }

            AssetHistoryList {
                events: {
                    let now_ts = crate::state::now_ms();
                    let dep_tx = asset.deploy.split(['_', '.']).next().unwrap_or("");
                    snap.activity
                        .iter()
                        .filter(|row| {
                            let m = snap.activity_meta.get(&row.activity_id);
                            (!dep_tx.is_empty() && row.txid.as_deref() == Some(dep_tx))
                                || m.is_some_and(|x| {
                                    x.token_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&asset.asset_id))
                                        || x.item_origin.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&asset.asset_id))
                                })
                                || (!label.trim().is_empty() && row.title.contains(&label))
                        })
                        .take(25)
                        .map(|row| ItemHistoryEventView {
                            id: row.activity_id.clone(),
                            kind: row.kind.clone(),
                            title: crate::ui::activity::activity_row_title(row, snap.activity_meta.get(&row.activity_id)),
                            detail: row
                                .txid
                                .as_deref()
                                .map(|t| truncate_mid(t, 10))
                                .unwrap_or_default(),
                            when_label: Some(crate::ui::activity::format_activity_when(row.sort_ts_ms, now_ts)),
                            contact_label: row.counterparty.clone(),
                            asset_name: None,
                        })
                        .collect()
                },
                on_open_event: Some(EventHandler::new(move |aid: String| {
                    nav_child.set(Some(NavChild::PaymentDetails(aid)));
                })),
            }

            dl { class: "collectable-details-meta",
                dt { "Asset ID" }
                dd {
                    button {
                        r#type: "button",
                        class: "mono collectable-meta-copy",
                        title: "Click to copy asset ID\n{asset_id_meta}",
                        onclick: move |_| {
                            let _ = copy_to_clipboard(&asset_id_meta);
                            toast.set(Some(ToastNotice {
                                title: "Asset ID copied".into(),
                                body: Some(truncate_mid(&asset_id_meta, 12)),
                                tone: "success",
                            }));
                        },
                        span { class: "collectable-meta-copy-text", "{truncate_mid(&asset.asset_id, 14)}" }
                        CopyIcon { size: 12 }
                    }
                }
                dt { "Deploy" }
                dd {
                    button {
                        r#type: "button",
                        class: "mono collectable-meta-copy",
                        title: "Click to copy deploy\n{deploy_meta}",
                        onclick: move |_| {
                            let _ = copy_to_clipboard(&deploy_meta);
                            toast.set(Some(ToastNotice {
                                title: "Deploy copied".into(),
                                body: Some(truncate_mid(&deploy_meta, 12)),
                                tone: "success",
                            }));
                        },
                        span { class: "collectable-meta-copy-text", "{truncate_mid(&asset.deploy, 14)}" }
                        CopyIcon { size: 12 }
                    }
                }
                dt { "Basket" }
                dd { span { class: "mono", "{basket_name}" } }
                dt { "ID tag" }
                dd {
                    button {
                        r#type: "button",
                        class: "mono collectable-meta-copy",
                        title: "Click to copy ID tag\n{id_tag_meta}",
                        onclick: move |_| {
                            let _ = copy_to_clipboard(&id_tag_meta);
                            toast.set(Some(ToastNotice {
                                title: "ID tag copied".into(),
                                body: Some(truncate_mid(&id_tag_meta, 14)),
                                tone: "success",
                            }));
                        },
                        span { class: "collectable-meta-copy-text", "{id_tag_display}" }
                        CopyIcon { size: 12 }
                    }
                }
                if let Some(col) = col_meta {
                    {
                        let col_copy = col.clone();
                        let col_short = truncate_mid(&col, 14);
                        rsx! {
                            dt { "Collection" }
                            dd {
                                button {
                                    r#type: "button",
                                    class: "mono collectable-meta-copy",
                                    title: "Click to copy collection\n{col_copy}",
                                    onclick: move |_| {
                                        let _ = copy_to_clipboard(&col_copy);
                                        toast.set(Some(ToastNotice {
                                            title: "Collection copied".into(),
                                            body: Some(truncate_mid(&col_copy, 12)),
                                            tone: "success",
                                        }));
                                    },
                                    span { class: "collectable-meta-copy-text", "{col_short}" }
                                    CopyIcon { size: 12 }
                                }
                            }
                        }
                    }
                }
                if let Some(iss_k) = first_issuer_meta {
                    dt { "Issuer" }
                    dd {
                        button {
                            r#type: "button",
                            class: "mono collectable-meta-copy",
                            title: "Click to copy issuer key\n{iss_k}",
                            onclick: move |_| {
                                let _ = copy_to_clipboard(&iss_k);
                                toast.set(Some(ToastNotice {
                                    title: "Issuer copied".into(),
                                    body: Some(truncate_mid(&iss_k, 12)),
                                    tone: "success",
                                }));
                            },
                            span { class: "collectable-meta-copy-text", "{truncate_mid(&asset.issuers[0], 14)}" }
                            CopyIcon { size: 12 }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn IptAcceptRequestPanel(
    #[props(default)] sender: String,
    #[props(default)] request_id: Option<String>,
    #[props(default)] asset_label: String,
    #[props(default)] recipients: Vec<String>,
    #[props(default)] ef_hex: String,
    #[props(default)] on_cancel: Option<EventHandler<()>>,
) -> Element {
    use handcash_machines::ipt_accept_request::{
        IptAcceptRequest, IptAcceptRequestEvent, IptAcceptRequestMachine, IptAcceptRequestState,
        IptReservationResult,
    };
    let services = try_use_context::<Arc<crate::state::AppServices>>();
    let ipt_chart = use_aeon_machine::<IptAcceptRequestMachine>();
    let state_attr = ipt_chart.state().as_str();
    let err_msg = ipt_chart.context().error.as_ref().map(|e| e.message.clone());
    let busy = matches!(ipt_chart.state(), IptAcceptRequestState::Accepting | IptAcceptRequestState::Replaying);
    let is_held = matches!(ipt_chart.state(), IptAcceptRequestState::Held);
    let is_done = matches!(ipt_chart.state(), IptAcceptRequestState::Signed);
    let title_label = if asset_label.trim().is_empty() { "Issuer-accepted transfer".to_string() } else { asset_label.clone() };
    let sender_submit = sender.clone();
    let recipients_submit = recipients.clone();
    let ef_submit = ef_hex.clone();
    let req_id_fallback = request_id.clone().unwrap_or_else(|| "ipt-req".to_string());

    rsx! {
        section {
            class: "nav-child-panel ipt-accept-request",
            "data-aeon-scope": "ipt-accept-request",
            "data-aeon-state": "{state_attr}",
            h3 { "{title_label}" }
            if !sender.is_empty() {
                p { class: "settings-row-desc mono", "Sender: {sender}" }
            }
            if !recipients.is_empty() {
                p { class: "settings-row-desc", "Recipients: {recipients.len()}" }
            }
            if let Some(err) = err_msg {
                p { class: "error", role: "alert", "{err}" }
            }
            if is_done {
                p { class: "settings-hint", "Countersigned and ready to broadcast." }
            }
            div { class: "actions",
                if !is_done {
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        disabled: busy,
                        onclick: move |_| {
                            let ef_bytes = hex::decode(ef_submit.trim()).unwrap_or_default();
                            let req = IptAcceptRequest {
                                sender: sender_submit.clone(),
                                ef: ef_bytes.clone(),
                                recipients: recipients_submit.clone(),
                            };
                            if is_held {
                                ipt_chart.send(IptAcceptRequestEvent::Replay);
                            } else {
                                ipt_chart.send(IptAcceptRequestEvent::Submit { request: req });
                            }
                            let Some(svc) = services.clone() else {
                                ipt_chart.send(IptAcceptRequestEvent::AcceptError {
                                    message: "Wallet service unavailable.".into(),
                                    held: false,
                                });
                                return;
                            };
                            let req_id = req_id_fallback.clone();
                            let recip = recipients_submit.first().cloned().unwrap_or_default();
                            spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let active = {
                                        let guard = svc.session.lock().map_err(|_| ("Session locked.".to_string(), false))?;
                                        let a = guard.as_ref().ok_or_else(|| ("Unlock your wallet first.".to_string(), false))?;
                                        (a.summary.clone(), a.deriver.clone())
                                    };
                                    if ef_bytes.is_empty() {
                                        return Err(("Missing countersign proposal payload.".to_string(), false));
                                    }
                                    let body = serde_json::json!({
                                        "requestId": req_id,
                                        "recipient": recip,
                                        "efHex": hex::encode(&ef_bytes),
                                    });
                                    let reply = crate::bnt_native::transfer_countersigned_asset(
                                        &svc,
                                        &active.0,
                                        &active.1,
                                        &body,
                                        Some("handcash".to_string()),
                                    );
                                    if reply.status == 200 {
                                        Ok(IptReservationResult::Signed {
                                            request_id: req_id,
                                            signed_ef: ef_bytes,
                                        })
                                    } else {
                                        let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                            .ok()
                                            .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                            .unwrap_or(reply.body);
                                        Err((desc, reply.status == 423 || reply.status == 409))
                                    }
                                })
                                .await
                                .unwrap_or_else(|e| Err((format!("Countersign task failed: {e}"), false)));
                                match res {
                                    Ok(output) => ipt_chart.send(IptAcceptRequestEvent::AcceptDone { output }),
                                    Err((message, held)) => ipt_chart.send(IptAcceptRequestEvent::AcceptError { message, held }),
                                }
                            });
                        },
                        button::Label { if is_held { "Retry countersign" } else { "Accept & countersign" } }
                    }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    onclick: move |_| {
                        ipt_chart.send(IptAcceptRequestEvent::Cancel);
                        if let Some(cb) = on_cancel {
                            cb.call(());
                        }
                    },
                    button::Label { "Cancel" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sending_mark_action_classification_matches_ts() {
        assert_eq!(in_flight_action_for_verb("Sending"), "send");
        assert_eq!(in_flight_action_for_verb("Burning item"), "burn");
        assert_eq!(in_flight_action_for_verb("Listing on market"), "list");
        assert_eq!(in_flight_action_for_verb("Cancelling listing"), "cancel");
        assert_eq!(in_flight_action_for_verb("Buying item"), "buy");
    }

    #[test]
    fn ipt_accept_request_panel_ssr_binds_machine() {
        let mut dom = VirtualDom::new(|| {
            rsx! {
                IptAcceptRequestPanel {
                    sender: "02aabb".to_string(),
                    asset_label: "USDH".to_string(),
                    recipients: vec!["03ccdd".to_string()],
                }
            }
        });
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("data-aeon-scope=\"ipt-accept-request\""));
        assert!(html.contains("data-aeon-state=\"idle\""));
        assert!(html.contains("USDH"));
    }
}
