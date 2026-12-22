// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Strictly modular & isolated Solana (SOL) & SPL UI components.
//!
//! Every component in this module is gated behind `LabFeature::Solana` so that
//! BSV, BRC-100, and other wallet surfaces are untouched when the lab flag is off.

use crate::machines::{FiatCode, NavChild, ToastNotice};
use crate::solana::{
    self, format_lamports, format_units, is_solana_address, is_valid_solana_rpc_url,
    parse_units_decimal, resolve_spl_token_meta, spl_mint_from_asset_id, SolanaRpcFormEvent,
    SolanaRpcFormMachine, SolanaRpcFormState, SolanaSendEvent, SolanaSendMachine, SolanaSendState,
    SolanaTokenHolding, DEFAULT_SOLANA_RPC_URL, SOLANA_PAYMENT_ETA, SOL_BASE_FEE_LAMPORTS,
    SOL_DECIMALS,
};
use crate::state::{format_fiat_value, AppServices, FxRates, SessionSummary};
use crate::ui::chrome::{
    use_wallet_action_dock, ActionIcon, ActionTone, DockActionSpec, DockSpec, DockTrigger,
    WalletActionBarInline, WalletActionDock,
};
use crate::ui::primitives::SettingsControlRow;
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::button;
use dioxus::prelude::*;
use std::sync::Arc;

const SOLANA_GLYPH_PATHS: [&str; 3] = [
    "M10.2 19.6a.9.9 0 01.64-.26h12.6a.45.45 0 01.32.77l-2.46 2.46a.9.9 0 01-.64.26H8.06a.45.45 0 01-.32-.77l2.46-2.46z",
    "M10.2 9.43a.9.9 0 01.64-.26h12.6a.45.45 0 01.32.77l-2.46 2.46a.9.9 0 01-.64.26H8.06a.45.45 0 01-.32-.77l2.46-2.46z",
    "M21.3 14.48a.9.9 0 00-.64-.26H8.06a.45.45 0 00-.32.77l2.46 2.46a.9.9 0 00.64.26h12.6a.45.45 0 00.32-.77l-2.46-2.46z",
];

const SOLANA_DISC_COLOR: &str = "#9945ff";

/// Solana 3-bar icon (disc + white glyphs, or symbol-only for the main balance hero).
#[component]
pub fn SolanaMark(
    #[props(default = 18)] size: u32,
    #[props(default = false)] symbol_only: bool,
) -> Element {
    rsx! {
        svg {
            view_box: "0 0 32 32",
            width: "{size}",
            height: "{size}",
            style: "display:block;flex-shrink:0;overflow:visible;",
            "aria-hidden": "true",
            "focusable": "false",
            "data-chain-mark": "sol",
            if !symbol_only {
                circle { cx: "16", cy: "16", r: "15.2", class: "chain-mark-disc", fill: "{SOLANA_DISC_COLOR}" }
            }
            for d in SOLANA_GLYPH_PATHS {
                path {
                    class: "chain-mark-glyph",
                    fill: if symbol_only { SOLANA_DISC_COLOR } else { "#ffffff" },
                    d: "{d}",
                }
            }
        }
    }
}

/// Colored monogram disc for an SPL token (`spl:<mint>`).
#[component]
pub fn SplTokenMark(mint: String, #[props(default = 18)] size: u32) -> Element {
    let (symbol, _name, _peg, accent) = resolve_spl_token_meta(&mint);
    let fill = accent.unwrap_or_else(|| SOLANA_DISC_COLOR.to_string());
    let letter = symbol.chars().next().unwrap_or('S').to_ascii_uppercase();
    rsx! {
        svg {
            view_box: "0 0 32 32",
            width: "{size}",
            height: "{size}",
            style: "display:block;flex-shrink:0;overflow:visible;",
            "aria-hidden": "true",
            "focusable": "false",
            "data-chain-mark": "spl",
            circle { cx: "16", cy: "16", r: "15.2", class: "chain-mark-disc", fill: "{fill}" }
            text {
                x: "16",
                y: "21",
                text_anchor: "middle",
                fill: "#ffffff",
                font_size: "14",
                font_weight: "700",
                "{letter}"
            }
        }
    }
}

/// 1:1 port of `SolanaRpcSetting` in `src/components/settings/LabsPanel.tsx`.
/// Only mounted when `LabFeature::Solana` is enabled.
#[component]
pub fn SolanaRpcSetting() -> Element {
    let services = use_context::<Arc<AppServices>>();
    let form = use_aeon_machine_with::<SolanaRpcFormMachine>(solana::rpc_url(&services));
    let state = form.state();
    let ctx = form.context();
    let cur_saved = ctx.saved.clone();
    let cur_draft = ctx.draft.clone();
    let dirty = cur_draft.trim() != cur_saved;
    let is_custom = cur_saved != DEFAULT_SOLANA_RPC_URL;

    let svc_save = Arc::clone(&services);
    let svc_reset = Arc::clone(&services);

    rsx! {
        SettingsControlRow {
            label: "Solana RPC endpoint".to_string(),
            description: Some(
                "Direct JSON-RPC (never routed through HandCash). Point to your own node for maximum privacy."
                    .to_string(),
            ),
            div {
                class: "settings-inline-field",
                style: "display:flex;gap:6px;align-items:center;flex-wrap:wrap;",
                input {
                    r#type: "url",
                    aria_label: "Solana RPC endpoint",
                    value: "{cur_draft}",
                    placeholder: "{DEFAULT_SOLANA_RPC_URL}",
                    style: "min-width:220px;flex:1;",
                    oninput: move |e| form.send(SolanaRpcFormEvent::Edit(e.value())),
                }
                if dirty {
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        onclick: move |_| {
                            let next = form.peek_snapshot().context.draft.trim().to_string();
                            if !next.is_empty() && !is_valid_solana_rpc_url(&next) {
                                form.send(SolanaRpcFormEvent::Error(
                                    "Use https:// or http://localhost for a local Solana node."
                                        .to_string(),
                                ));
                                return;
                            }
                            match solana::set_rpc_url(&svc_save, &next) {
                                Ok(url) => form.send(SolanaRpcFormEvent::Saved {
                                    url,
                                    message: "Solana RPC saved.".to_string(),
                                }),
                                Err(e) => form.send(SolanaRpcFormEvent::Error(e)),
                            }
                        },
                        button::Label { "Save" }
                    }
                }
                if is_custom {
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        onclick: move |_| {
                            if let Ok(url) = solana::set_rpc_url(&svc_reset, "") {
                                form.send(SolanaRpcFormEvent::Saved {
                                    url,
                                    message: "Reset to default Solana RPC.".to_string(),
                                });
                            }
                        },
                        button::Label { "Reset" }
                    }
                }
            }
            if let Some(msg) = ctx.message {
                p {
                    class: if state == SolanaRpcFormState::Error {
                        "field-error"
                    } else {
                        "settings-row-desc"
                    },
                    style: "margin-top:4px;",
                    "{msg}"
                }
            }
        }
    }
}

/// Isolated Solana / SPL body for `ReceivePanel`.
/// Only mounted when `LabFeature::Solana` is enabled and `asset_id` is `sol` or `spl:<mint>`.
#[component]
pub fn SolanaReceiveBody(
    profile: SessionSummary,
    asset_id: String,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    // Trigger a non-blocking Solana balance refresh whenever the user opens Solana Receive.
    {
        let svc_bg = Arc::clone(&services);
        use_hook(move || {
            if solana::is_enabled(&svc_bg) {
                let svc_run = Arc::clone(&svc_bg);
                svc_bg.engine.runtime_handle().spawn(async move {
                    let _ = solana::refresh_wallet_async(svc_run).await;
                });
            }
        });
    }

    let address = solana::active_address(&services).unwrap_or_default();
    let spl_mint = spl_mint_from_asset_id(&asset_id);
    let (title_sym, subtitle) = if let Some(mint) = spl_mint {
        let (sym, _name, _peg, _accent) = resolve_spl_token_meta(mint);
        (
            sym.clone(),
            format!("{sym} on Solana · receives SOL and Solana tokens"),
        )
    } else {
        (
            "SOL".to_string(),
            "Solana address · receives SOL and SPL tokens".to_string(),
        )
    };

    let qr_src = crate::scan_login::render_qr_svg_data_uri(&address);
    let qr_pixels = crate::scan_login::render_qr_image_attr(&address, 200);
    let val_qr = address.clone();
    let val_addr = address.clone();
    let val_btn = address.clone();
    let sym_copy = title_sym.clone();
    let _ = profile;

    rsx! {
        div { class: "receive-layout",
            header { class: "receive-panel-intro",
                h3 { class: "receive-panel-title", "Receive {title_sym}" }
            }

            div { class: "receive-qr", "data-aeon-part": "media",
                button {
                    r#type: "button",
                    class: "qr-frame receive-qr-frame",
                    title: "Click to copy",
                    onclick: move |_| match crate::state::copy_to_clipboard(&val_qr) {
                        Ok(()) => toast.set(Some(ToastNotice {
                            title: "Copied".into(),
                            body: Some(format!("{sym_copy} receive address copied.")),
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
                        alt: "Receive {title_sym} QR code",
                        draggable: "false",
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
                        onclick: move |_| match crate::state::copy_to_clipboard(&val_addr) {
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
                        "{address}"
                    }
                }
                p { class: "receive-eta-row", "data-native": "",
                    span { class: "receive-eta-label", "Arrival" }
                    strong { class: "receive-eta-value", "{SOLANA_PAYMENT_ETA} · {title_sym}" }
                }
            }

            div { class: "actions receive-actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    onclick: move |_| match crate::state::copy_to_clipboard(&val_btn) {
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
                    button::Label { "Copy address" }
                }
            }
        }
    }
}

/// Isolated Solana / SPL send form for `SendPanel`.
/// Completely separate from BSV `SendMachine` and UTXO/ArcUSD sends.
#[component]
pub fn SolanaSendBody(
    profile: SessionSummary,
    asset_id: String,
    fiat_code: FiatCode,
    fx_rates: FxRates,
    mut nav_child: Signal<Option<NavChild>>,
    #[props(default)] dock_spec: Option<Signal<Option<DockSpec>>>,
    #[props(default)] dock_trigger: Option<Signal<DockTrigger>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let send_chart = use_aeon_machine::<SolanaSendMachine>();

    // Refresh Solana balances on mount when lab is on.
    {
        let svc_bg = Arc::clone(&services);
        use_hook(move || {
            if solana::is_enabled(&svc_bg) {
                let svc_run = Arc::clone(&svc_bg);
                svc_bg.engine.runtime_handle().spawn(async move {
                    let _ = solana::refresh_wallet_async(svc_run).await;
                });
            }
        });
    }

    let store = solana::read_cached_store(&services, &profile).unwrap_or_default();
    let spl_mint = spl_mint_from_asset_id(&asset_id).map(str::to_string);
    let spl_token: Option<SolanaTokenHolding> = spl_mint
        .as_deref()
        .and_then(|m| store.tokens.iter().find(|t| t.mint == m).cloned());

    let (ticker, decimals, available_units) = if let Some(ref tok) = spl_token {
        (tok.symbol.clone(), tok.decimals as u32, tok.amount_u64())
    } else {
        ("SOL".to_string(), SOL_DECIMALS, store.lamports_u64())
    };

    let send_state = send_chart.state();
    let send_ctx = send_chart.context();
    let cur_recipient = send_ctx.recipient.clone();
    let cur_amount = send_ctx.amount.clone();
    let is_busy = send_state == SolanaSendState::Sending;
    let recipient_ok = is_solana_address(cur_recipient.trim());
    let unit_fiat_rate: Option<f64> = if let Some(ref tok) = spl_token {
        tok.usd_peg
            .and_then(|peg| fx_rates.fiat_per_usd(fiat_code).map(|m| peg * m))
            .filter(|r| r.is_finite() && *r > 0.0)
    } else {
        fx_rates.coin_fiat_rate(crate::machines::MarketCoin::Sol, fiat_code)
    };
    let use_fiat = send_ctx.fiat_mode;
    let parsed_units: Option<u64> = if use_fiat {
        let cleaned = cur_amount
            .trim()
            .trim_start_matches(|c: char| !c.is_ascii_digit() && c != '.' && c != ',');
        let fiat_val = crate::multicoin::normalize_decimal_input(cleaned)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0);
        match (fiat_val, unit_fiat_rate) {
            (Some(f), Some(rate)) => {
                let scale = 10f64.powi(decimals as i32);
                let u = ((f / rate) * scale).round();
                if u.is_finite() && u >= 1.0 && u <= u64::MAX as f64 {
                    Some(u as u64)
                } else {
                    None
                }
            }
            _ => None,
        }
    } else {
        parse_units_decimal(&cur_amount, decimals)
    };
    let can_send = !is_busy
        && recipient_ok
        && parsed_units.is_some_and(|u| u > 0 && u <= available_units);

    let avail_coin = if spl_token.is_some() {
        format!("{} {ticker}", format_units(available_units as u128, decimals))
    } else {
        format!("{} SOL", format_lamports(available_units))
    };
    let avail_display = match unit_fiat_rate {
        Some(rate) => {
            let fiat_avail = (available_units as f64 / 10f64.powi(decimals as i32)) * rate;
            format!("{} · {avail_coin}", format_fiat_value(fiat_avail, fiat_code))
        }
        None => avail_coin,
    };
    let fee_hint = if let Some(est) = send_ctx.spl_fee.clone() {
        if est.needs_ata_creation {
            format!(
                "Plus ~{} SOL (network fee + recipient token account rent). Can't be undone.",
                format_lamports(est.fee_lamports + est.ata_rent_lamports)
            )
        } else {
            format!("Plus ~{} SOL network fee. Can't be undone.", format_lamports(est.fee_lamports))
        }
    } else {
        format!("Plus ~{} SOL network fee. Can't be undone.", format_lamports(SOL_BASE_FEE_LAMPORTS))
    };

    let secondary_preview = parsed_units.and_then(|u| {
        if use_fiat {
            Some(if spl_token.is_some() {
                format!("{} {ticker}", format_units(u as u128, decimals))
            } else {
                format!("{} SOL", format_lamports(u))
            })
        } else {
            unit_fiat_rate.map(|rate| {
                let fiat_val = (u as f64 / 10f64.powi(decimals as i32)) * rate;
                format_fiat_value(fiat_val, fiat_code)
            })
        }
    });

    let svc_fee = Arc::clone(&services);
    let tok_for_fee = spl_token.clone();
    let svc_send = Arc::clone(&services);
    let tok_for_send = spl_token.clone();
    let ticker_for_send = ticker.clone();
    let max_units = if spl_token.is_some() {
        available_units
    } else {
        available_units.saturating_sub(SOL_BASE_FEE_LAMPORTS)
    };

    let dock = dock_spec
        .zip(dock_trigger)
        .map(|(spec, trigger)| WalletActionDock { spec, trigger })
        .or_else(WalletActionDock::try_use);

    let desired_dock = match send_state {
        SolanaSendState::Editing => DockSpec {
            aria_label: "Send actions",
            secondary: Some(DockActionSpec::new(
                "cancel",
                "Cancel",
                ActionTone::Danger,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new(
                "review",
                "Review",
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .disabled(!can_send),
        },
        SolanaSendState::Confirming => DockSpec {
            aria_label: "Confirm transaction",
            secondary: Some(DockActionSpec::new(
                "back",
                "Back",
                ActionTone::Secondary,
                ActionIcon::Back,
            )),
            primary: DockActionSpec::new(
                "confirm",
                "Confirm",
                ActionTone::Primary,
                ActionIcon::Check,
            ),
        },
        SolanaSendState::Sending => DockSpec {
            aria_label: "Confirm transaction",
            secondary: Some(
                DockActionSpec::new("back", "Back", ActionTone::Secondary, ActionIcon::Back)
                    .disabled(true),
            ),
            primary: DockActionSpec::new(
                "confirm",
                "Sending…",
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .disabled(true),
        },
        SolanaSendState::Failure => DockSpec {
            aria_label: "Send failure actions",
            secondary: Some(DockActionSpec::new(
                "cancel",
                "Close",
                ActionTone::Danger,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new("back", "Edit", ActionTone::Secondary, ActionIcon::Back),
        },
    };

    let primary_amount_display = parsed_units
        .map(|u| {
            if use_fiat {
                unit_fiat_rate
                    .map(|rate| format_fiat_value((u as f64 / 10f64.powi(decimals as i32)) * rate, fiat_code))
                    .unwrap_or_else(|| format!("{} {ticker}", format_units(u as u128, decimals)))
            } else if spl_token.is_some() {
                format!("{} {ticker}", format_units(u as u128, decimals))
            } else {
                format!("{} SOL", format_lamports(u))
            }
        })
        .unwrap_or_else(|| format!("0 {ticker}"));

    let dispatch_action = {
        let svc_act = Arc::clone(&svc_send);
        let tok_act = tok_for_send.clone();
        let sym_act = ticker_for_send.clone();
        move |action_id: &'static str| match action_id {
            "cancel" => {
                if let Some(mut d) = dock {
                    d.clear();
                }
                send_chart.send(SolanaSendEvent::Reset);
                nav_child.set(None);
            }
            "review" => {
                if can_send {
                    send_chart.send(SolanaSendEvent::Review);
                }
            }
            "back" => {
                send_chart.send(SolanaSendEvent::Back);
            }
            "confirm" => {
                if send_chart.peek_snapshot().value != SolanaSendState::Confirming {
                    return;
                }
                let snap_ctx = send_chart.peek_snapshot().context;
                let Some(units) = parsed_units else {
                    send_chart.send(SolanaSendEvent::Fail("Invalid send amount.".into()));
                    return;
                };
                let to = snap_ctx.recipient.trim().to_string();
                let svc = Arc::clone(&svc_act);
                let tok = tok_act.clone();
                let sym = sym_act.clone();
                send_chart.send(SolanaSendEvent::Submit);
                spawn(async move {
                    let svc_bg = Arc::clone(&svc);
                    let res = svc
                        .engine
                        .runtime_handle()
                        .spawn(async move {
                            if let Some(t) = tok {
                                solana::send_spl_async(
                                    svc_bg,
                                    &to,
                                    &t.mint,
                                    units,
                                    t.decimals,
                                    &t.token_program,
                                )
                                .await
                            } else {
                                solana::send_sol_async(svc_bg, &to, units).await
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("Send task failed: {e}")));
                    match res {
                        Ok(sent) => {
                            toast.set(Some(ToastNotice {
                                title: format!("Sent {sym}"),
                                body: Some(format!("Tx: {}", &sent.signature[..sent.signature.len().min(16)])),
                                tone: "success",
                            }));
                            send_chart.send(SolanaSendEvent::Reset);
                            if let Some(mut d) = dock {
                                d.clear();
                            }
                            nav_child.set(None);
                        }
                        Err(e) => send_chart.send(SolanaSendEvent::Fail(e)),
                    }
                });
            }
            _ => {}
        }
    };

    let on_dock_action = use_wallet_action_dock(dock, Some(desired_dock.clone()), dispatch_action);

    if matches!(send_state, SolanaSendState::Confirming | SolanaSendState::Sending) {
        return rsx! {
            div {
                class: "send-stage send-stage-confirm solana-send-form",
                "data-aeon-scope": "solana-send",
                "data-aeon-state": send_chart.state_attr(),
                div { class: "send-layout send-layout-confirm",
                    div { class: "send-amount-hero",
                        p { class: "send-eyebrow", "You're sending" }
                        p { class: "send-confirm-amount", "{primary_amount_display}" }
                        if let Some(ref sec) = secondary_preview {
                            div { class: "send-amount-note",
                                span { class: "send-amount-secondary", "≈ {sec}" }
                            }
                        }
                        p { class: "send-eta-row", "data-ready": "",
                            span { class: "send-eta-label", "{ticker}" }
                            strong { class: "send-eta-value", "{fee_hint}" }
                        }
                    }
                    div { class: "send-side",
                        p { class: "send-confirm-to",
                            "to "
                            strong { "{cur_recipient.trim()}" }
                        }
                        p { class: "send-confirm-note", "data-aeon-state": if is_busy { "sending" } else { "ready" },
                            if is_busy {
                                "Signing and broadcasting on Solana…"
                            } else {
                                "Ready to sign and broadcast on the Solana network."
                            }
                        }
                    }
                }
                if dock.is_none() {
                    WalletActionBarInline {
                        spec: desired_dock,
                        on_action: on_dock_action,
                    }
                }
            }
        };
    }

    if send_state == SolanaSendState::Failure {
        let err = send_ctx.error.as_deref().unwrap_or("Couldn't send on Solana.");
        return rsx! {
            div {
                class: "send-stage send-stage-failure solana-send-form",
                "data-aeon-scope": "solana-send",
                "data-aeon-state": send_chart.state_attr(),
                div { class: "send-stage-body send-stage-body-center",
                    p { class: "send-status-title", "Couldn't send" }
                    p { class: "error send-failure-error", "{err}" }
                }
                if dock.is_none() {
                    WalletActionBarInline {
                        spec: desired_dock,
                        on_action: on_dock_action,
                    }
                }
            }
        };
    }

    rsx! {
        div {
            class: "send-form solana-send-form",
            "data-aeon-scope": "solana-send",
            "data-aeon-state": send_chart.state_attr(),
            div { class: "field",
                label { "Recipient Solana address" }
                input {
                    r#type: "text",
                    value: "{cur_recipient}",
                    placeholder: "Solana address (base58)",
                    disabled: is_busy,
                    oninput: move |e| {
                        let val = e.value();
                        send_chart.send(SolanaSendEvent::EditRecipient(val.clone()));
                        if let Some(ref tok) = tok_for_fee {
                            if is_solana_address(val.trim()) {
                                let svc = Arc::clone(&svc_fee);
                                let to = val.trim().to_string();
                                let mint = tok.mint.clone();
                                let prog = tok.token_program.clone();
                                spawn(async move {
                                    let svc_bg = Arc::clone(&svc);
                                    let res = svc
                                        .engine
                                        .runtime_handle()
                                        .spawn(async move {
                                            solana::estimate_spl_send_fee_async(svc_bg, &to, &mint, &prog).await
                                        })
                                        .await
                                        .ok()
                                        .and_then(|r| r.ok());
                                    send_chart.send(SolanaSendEvent::SetSplFee(res));
                                });
                            }
                        }
                    },
                }
                if !cur_recipient.trim().is_empty() && !recipient_ok {
                    p { class: "field-error", "Not a valid Solana address." }
                }
            }

            div { class: "field",
                div { style: "display:flex;justify-content:space-between;align-items:center;gap:8px;",
                    label {
                        if use_fiat {
                            "Amount ({fiat_code.iso()})"
                        } else {
                            "Amount ({ticker})"
                        }
                    }
                    div { class: "send-currency-toggle", role: "group", aria_label: "Amount currency",
                        button {
                            r#type: "button",
                            class: "send-currency-opt",
                            "data-active": if use_fiat { Some("") } else { None },
                            aria_pressed: use_fiat,
                            onclick: move |_| {
                                if !send_chart.peek_snapshot().context.fiat_mode {
                                    if let (Some(u), Some(rate)) = (parsed_units, unit_fiat_rate) {
                                        let val = (u as f64 / 10f64.powi(decimals as i32)) * rate;
                                        let s = format!("{val:.2}");
                                        let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
                                        send_chart.send(SolanaSendEvent::EditAmount(s));
                                    }
                                    send_chart.send(SolanaSendEvent::SetFiatMode(true));
                                }
                            },
                            "{fiat_code.iso()}"
                        }
                        button {
                            r#type: "button",
                            class: "send-currency-opt",
                            "data-active": if !use_fiat { Some("") } else { None },
                            aria_pressed: !use_fiat,
                            onclick: move |_| {
                                if send_chart.peek_snapshot().context.fiat_mode {
                                    if let Some(u) = parsed_units {
                                        send_chart.send(SolanaSendEvent::EditAmount(
                                            format_units(u as u128, decimals),
                                        ));
                                    }
                                    send_chart.send(SolanaSendEvent::SetFiatMode(false));
                                }
                            },
                            "{ticker}"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "link-btn",
                        disabled: is_busy || max_units == 0,
                        onclick: move |_| {
                            if send_chart.peek_snapshot().context.fiat_mode {
                                if let Some(rate) = unit_fiat_rate {
                                    let val = (max_units as f64 / 10f64.powi(decimals as i32)) * rate;
                                    let s = format!("{val:.2}");
                                    let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
                                    send_chart.send(SolanaSendEvent::EditAmount(s));
                                    return;
                                }
                            }
                            send_chart.send(SolanaSendEvent::EditAmount(
                                format_units(max_units as u128, decimals),
                            ));
                        },
                        "Max: {avail_display}"
                    }
                }
                input {
                    r#type: "text",
                    value: "{cur_amount}",
                    placeholder: if use_fiat { "0.00" } else { "0.0" },
                    disabled: is_busy,
                    oninput: move |e| send_chart.send(SolanaSendEvent::EditAmount(e.value())),
                }
                if use_fiat && unit_fiat_rate.is_none() {
                    p { class: "field-error", "{fiat_code.iso()} rate unavailable — switch to {ticker}" }
                } else if let Some(sec) = secondary_preview {
                    p { class: "field-hint", "≈ {sec}" }
                }
            }

            p { class: "field-hint", "{fee_hint}" }

            if let Some(err) = send_ctx.error {
                p { class: "field-error", "{err}" }
            }

            if dock.is_none() {
                WalletActionBarInline {
                    spec: desired_dock,
                    on_action: on_dock_action,
                }
            }
        }
    }
}
