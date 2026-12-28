// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of `src/components/SendPanel.tsx` (`editing.destination` → `editing.amount` → `confirming` / `failure`),
//! with multi-coin support (BSV, LTC, BCH, BTC, DOGE, Arc USDC) and CTAs baked directly into
//! the `WalletNav` action bar via `WalletActionBarNav`.

use crate::machines::{
    classify_recipient, FiatCode, MarketCoin, NavChild, RecipientKind, SendUnit, ToastNotice,
};
use crate::multicoin::{
    coin_address_hint, coin_payment_eta, format_coin_units, parse_coin_decimal,
    validate_coin_address,
};
use crate::state::{
    format_bsv, format_coin_short, AcceptedCoins, AppServices, FxRates, WalletSnapshot,
};
use crate::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, DockSpec, DockTrigger};
use crate::ui::swaps::{NetworkAssetOption, NetworkPicker};
use aeon_dioxus::use_aeon_machine;
use dioxus::prelude::*;
use handcash_machines::send::{
    SendEdit, SendEditingState, SendEvent, SendMachine, SendState,
};
use std::sync::Arc;

pub(crate) fn parse_positive_fiat(raw: &str) -> Option<f64> {
    let mut s = raw.trim();
    if let Some(first) = s.chars().next() {
        if matches!(
            first,
            '$' | '€' | '£' | '¥' | '₹' | '₩' | '₽' | '₺' | '₴' | '₫' | '฿' | '₱' | '₦' | '₪' | '¢'
        ) {
            s = s[first.len_utf8()..].trim_start();
        }
    }
    let normalized = crate::multicoin::normalize_decimal_input(s)?;
    normalized
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
}

fn format_fiat_input(value: f64, code: FiatCode) -> String {
    if !value.is_finite() || value <= 0.0 {
        return String::new();
    }
    let s = if !code.has_decimals() {
        format!("{:.0}", value.round())
    } else {
        format!("{value:.2}")
    };
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

fn parse_amount_to_units(
    raw: &str,
    coin: MarketCoin,
    unit: SendUnit,
    fiat_code: FiatCode,
    fx_rates: &FxRates,
) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match unit {
        SendUnit::Fiat => {
            let fiat = parse_positive_fiat(raw)?;
            fx_rates.fiat_to_coin_units(coin, fiat, fiat_code)
        }
        SendUnit::Sats if coin == MarketCoin::Bsv => trimmed.parse::<u64>().ok().filter(|&v| v > 0),
        _ => parse_coin_decimal(coin, trimmed),
    }
}

fn format_units_for_unit(
    units: u64,
    coin: MarketCoin,
    unit: SendUnit,
    fiat_code: FiatCode,
    fx_rates: &FxRates,
) -> Option<String> {
    if units == 0 {
        return None;
    }
    match unit {
        SendUnit::Fiat => fx_rates
            .coin_fiat_value(coin, units, fiat_code)
            .map(|v| format_fiat_input(v, fiat_code)),
        SendUnit::Sats if coin == MarketCoin::Bsv => Some(units.to_string()),
        _ => Some(format_coin_units(coin, units as u128)),
    }
}

fn parse_send_coin_from_str(s: &str) -> MarketCoin {
    match s {
        "ltc" => MarketCoin::Ltc,
        "bch" => MarketCoin::Bch,
        "btc" => MarketCoin::Btc,
        "doge" => MarketCoin::Doge,
        "arc-usd" => MarketCoin::ArcUsd,
        _ => MarketCoin::Bsv,
    }
}

/// 1:1 port of `src/components/SendPanel.tsx` with multi-coin NetworkPicker, multi-stage statechart & WalletNav-docked CTAs.
#[component]
pub fn SendPanel(
    snap: WalletSnapshot,
    #[props(default = None)] initial_recipient: Option<String>,
    #[props(default = MarketCoin::Bsv)] initial_coin: MarketCoin,
    #[props(default = AcceptedCoins::All)] accepted_coins: AcceptedCoins,
    #[props(default = FiatCode::Usd)] fiat_code: FiatCode,
    #[props(default)] fx_rates: FxRates,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<DockSpec>>,
    dock_trigger: Signal<DockTrigger>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let solana_enabled = true;
    let send_chart = use_aeon_machine::<SendMachine>();
    let initial_rec = initial_recipient.unwrap_or_default();
    let initial_dev_wallet = if !initial_rec.is_empty() {
        crate::dev_keys::find_own_dev_wallet_by_recipient(&services, &initial_rec)
    } else {
        None
    };
    let is_initial_dev_wallet = initial_dev_wallet.is_some();
    let initial_dev_pk = initial_dev_wallet.map(|d| d.public_key);
    let mut solana_asset = use_signal(move || {
        if !is_initial_dev_wallet
            && accepted_coins == AcceptedCoins::All
            && solana_enabled
            && initial_coin == MarketCoin::Sol
        {
            Some("sol".to_string())
        } else {
            None
        }
    });
    let mut ui_draft = use_signal(move || {
        let start_coin = if is_initial_dev_wallet {
            MarketCoin::Bsv
        } else if accepted_coins == AcceptedCoins::All && initial_coin != MarketCoin::Sol {
            initial_coin
        } else {
            MarketCoin::Bsv
        };
        (start_coin, SendUnit::Fiat, 0u64, 0u64, dock_trigger.peek().seq, None::<u64>, false)
    });
    let initial_chain = services
        .current_session_summary()
        .map(|s| s.chain)
        .unwrap_or_else(|| "main".to_string());
    use_hook(|| {
        if !initial_rec.is_empty() {
            send_chart.send(SendEvent::Edit(SendEdit {
                to: Some(initial_rec.clone()),
                payee_identity_key: initial_dev_pk.map(Some),
                ..Default::default()
            }));
            let initial_ok = match classify_recipient(&initial_rec) {
                Some(RecipientKind::P2pkhAddress(addr)) => {
                    crate::state::validate_bsv_p2pkh_for_chain(&addr, &initial_chain).is_ok()
                }
                Some(_) => true,
                None => false,
            };
            if initial_ok {
                send_chart.send(SendEvent::Next);
            }
        }
    });

    let (draft_coin, current_unit, draft_fee, draft_total, _, _, show_contacts) = *ui_draft.read();
    let coin = if accepted_coins == AcceptedCoins::All {
        draft_coin
    } else {
        MarketCoin::Bsv
    };
    let is_bsv = coin == MarketCoin::Bsv;
    let current_state = send_chart.state();
    let current_ctx = send_chart.context();
    let state_attr = send_chart.state_attr();
    let raw_recipient = current_ctx.to.clone();

    let active_chain = services
        .current_session_summary()
        .map(|s| s.chain)
        .unwrap_or_else(|| "main".to_string());
    let parsed_bsv_recipient = if is_bsv {
        classify_recipient(&raw_recipient)
    } else {
        None
    };
    let bsv_network_error = if let Some(RecipientKind::P2pkhAddress(ref addr)) = parsed_bsv_recipient {
        crate::state::validate_bsv_p2pkh_for_chain(addr, &active_chain).err()
    } else {
        None
    };
    let validated_other_addr = if !is_bsv && !raw_recipient.trim().is_empty() {
        validate_coin_address(coin, &raw_recipient)
    } else {
        Err(String::new())
    };
    let recipient_valid = if is_bsv {
        parsed_bsv_recipient.is_some() && bsv_network_error.is_none()
    } else {
        validated_other_addr.is_ok()
    };
    let recipient_non_empty = !raw_recipient.trim().is_empty();
    let recipient_invalid = recipient_non_empty && !recipient_valid;
    let matching_friends = if is_bsv
        && matches!(current_state, SendState::Editing(SendEditingState::Destination))
        && (raw_recipient.trim().starts_with('$')
            || raw_recipient.trim().starts_with('@')
            || parsed_bsv_recipient.is_none())
    {
        let friends = services.list_friends();
        crate::ui_helpers::match_send_friends(
            &friends,
            &raw_recipient,
            show_contacts,
            5,
        )
    } else {
        Vec::new()
    };
    let recipient_error_msg = if is_bsv {
        bsv_network_error.unwrap_or_else(|| {
            "Not a valid BSV address, peerpay: URI, $handle, @handle, or wallet key.".to_string()
        })
    } else {
        validated_other_addr
            .as_ref()
            .err()
            .cloned()
            .unwrap_or_else(|| format!("Not a valid {} address.", coin.name()))
    };

    let raw_amount = current_ctx.amount.clone();
    let fx_fresh_for_send = fx_rates.is_fresh_for_send(crate::state::now_ms());
    let fiat_rate_available = fx_fresh_for_send && fx_rates.coin_fiat_rate(coin, fiat_code).is_some();
    let _fiat_rate_stale = current_unit == SendUnit::Fiat
        && fx_rates.coin_fiat_rate(coin, fiat_code).is_some()
        && !fx_fresh_for_send;
    let parsed_units = if current_unit == SendUnit::Fiat && !fx_fresh_for_send {
        None
    } else {
        parse_amount_to_units(&raw_amount, coin, current_unit, fiat_code, &fx_rates)
    };
    let held_units = if is_bsv {
        snap.balance.spendable_sats
    } else {
        snap.held_coins.units(coin).unwrap_or(0)
    };
    let est_fee_units = if is_bsv {
        let payment = handcash_bitcoin::tx::TxOutput {
            satoshis: parsed_units.unwrap_or(0),
            locking_script: vec![0u8; 25],
        };
        let change = handcash_bitcoin::tx::TxOutput {
            satoshis: 0,
            locking_script: vec![0u8; 25],
        };
        handcash_bitcoin::signer::estimate_p2pkh_fee(
            1,
            &[payment, change],
            handcash_engine::send::DEFAULT_SAT_PER_KB,
        )
    } else {
        crate::swap_service::direct_claim_cost(coin) as u64
    };
    let over_held = parsed_units
        .map(|u| u.saturating_add(est_fee_units) > held_units)
        .unwrap_or(false);

    let avail_fiat = fx_rates.format_coin_fiat(coin, held_units, fiat_code);
    let avail_coin = if is_bsv {
        format_bsv(held_units)
    } else {
        format!("{} {}", format_coin_units(coin, held_units as u128), coin.code())
    };
    let avail_label = match avail_fiat {
        Some(f) => format!("{f} · {avail_coin}"),
        None => avail_coin,
    };

    let matched_dev_wallet = if is_bsv {
        crate::dev_keys::find_own_dev_wallet_by_recipient(&services, &raw_recipient)
    } else {
        None
    };

    let recipient_label = if let Some(ref dev) = matched_dev_wallet {
        dev.label.clone()
    } else if is_bsv {
        parsed_bsv_recipient
            .as_ref()
            .map(RecipientKind::display_label)
            .unwrap_or_else(|| raw_recipient.trim().to_string())
    } else {
        validated_other_addr
            .as_ref()
            .ok()
            .cloned()
            .unwrap_or_else(|| raw_recipient.trim().to_string())
    };

    let secondary_amount = parsed_units.and_then(|u| match current_unit {
        SendUnit::Fiat => Some(if is_bsv {
            format_bsv(u)
        } else {
            format!("{} {}", format_coin_units(coin, u as u128), coin.code())
        }),
        SendUnit::Bsv | SendUnit::Sats => fx_rates
            .format_coin_fiat(coin, u, fiat_code)
            .or_else(|| {
                if is_bsv {
                    Some(match current_unit {
                        SendUnit::Sats => format_bsv(u),
                        _ => format!("{u} sats"),
                    })
                } else {
                    None
                }
            }),
    });

    let primary_amount_label = parsed_units
        .map(|u| match current_unit {
            SendUnit::Fiat => fx_rates
                .format_coin_fiat(coin, u, fiat_code)
                .unwrap_or_else(|| format!("{} {}", format_coin_units(coin, u as u128), coin.code())),
            SendUnit::Sats if is_bsv => format!("{u} sats"),
            _ if is_bsv => format_bsv(u),
            _ => format!("{} {}", format_coin_units(coin, u as u128), coin.code()),
        })
        .unwrap_or_else(|| {
            if current_unit == SendUnit::Fiat {
                format!("{}0.00", fiat_code.symbol())
            } else {
                format!("0 {}", coin.code())
            }
        });

    let eta_text = format!("{} · {}", coin_payment_eta(coin), coin.code());

    let mut picker_options: Vec<NetworkAssetOption> = if accepted_coins == AcceptedCoins::All {
        MarketCoin::ALL
            .iter()
            .map(|&c| {
                let u = if c == MarketCoin::Bsv {
                    snap.balance.spendable_sats
                } else {
                    snap.held_coins.units(c).unwrap_or(0)
                };
                let detail = if u > 0 {
                    Some(format!("{} {}", format_coin_short(u, c.decimals()), c.code()))
                } else {
                    Some("0".to_string())
                };
                NetworkAssetOption {
                    value: c.as_str().to_string(),
                    name: c.name().to_string(),
                    sym: c.code().to_string(),
                    detail,
                    disabled: false,
                }
            })
            .collect()
    } else {
        vec![NetworkAssetOption {
            value: "bsv".into(),
            name: "Bitcoin SV".into(),
            sym: "BSV".into(),
            detail: Some(format_bsv(snap.balance.spendable_sats)),
            disabled: false,
        }]
    };
    let session_summary = services.current_session_summary();
    if accepted_coins == AcceptedCoins::All && solana_enabled {
        picker_options.extend(crate::solana::network_options(&services, session_summary.as_ref()));
    }

    let active_solana_asset = if accepted_coins == AcceptedCoins::All && solana_enabled {
        solana_asset.read().clone()
    } else {
        None
    };

    let desired_dock = match current_state {
        SendState::Editing(SendEditingState::Destination) => DockSpec {
            aria_label: "Send actions",
            secondary: Some(DockActionSpec::new(
                "cancel",
                "Cancel",
                ActionTone::Danger,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new(
                "continue",
                "Continue",
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .disabled(!recipient_valid),
        },
        SendState::Editing(SendEditingState::Amount(_)) => DockSpec {
            aria_label: "Send actions",
            secondary: Some(DockActionSpec::new(
                "back",
                "Back",
                ActionTone::Secondary,
                ActionIcon::Back,
            )),
            primary: DockActionSpec::new(
                "review",
                "Review",
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .disabled(parsed_units.is_none() || over_held),
        },
        SendState::Confirming => DockSpec {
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
        SendState::Handoff => DockSpec {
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
        SendState::Failure => DockSpec {
            aria_label: "Send failure actions",
            secondary: Some(DockActionSpec::new(
                "cancel",
                "Close",
                ActionTone::Danger,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new("edit", "Edit", ActionTone::Secondary, ActionIcon::Back),
        },
    };
    if active_solana_asset.is_none() && *dock_spec.peek() != Some(desired_dock.clone()) {
        dock_spec.set(Some(desired_dock));
    }

    {
        let svc_review = Arc::clone(&services);
        let fx_review = fx_rates.clone();
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == ui_draft.peek().4 {
                return;
            }
            ui_draft.write().4 = trig.seq;
            if solana_asset.peek().is_some() {
                return;
            }
            let cur_coin = ui_draft.peek().0;
            match trig.action_id {
                "cancel" => {
                    dock_spec.set(None);
                    nav_child.set(None);
                }
                "continue" => {
                    let rec = send_chart.peek_snapshot().context.to;
                    let chain = svc_review
                        .current_session_summary()
                        .map(|s| s.chain)
                        .unwrap_or_else(|| "main".to_string());
                    let ok = if cur_coin == MarketCoin::Bsv {
                        match classify_recipient(&rec) {
                            Some(RecipientKind::P2pkhAddress(addr)) => {
                                crate::state::validate_bsv_p2pkh_for_chain(&addr, &chain).is_ok()
                            }
                            Some(_) => true,
                            None => false,
                        }
                    } else {
                        validate_coin_address(cur_coin, &rec).is_ok()
                    };
                    if ok {
                        send_chart.send(SendEvent::Next);
                    }
                }
                "back" | "edit" => send_chart.send(SendEvent::Back),
                "review" => {
                    let ctx = send_chart.peek_snapshot().context;
                    let cur_u = ui_draft.peek().1;
                    if cur_u == SendUnit::Fiat && !fx_review.is_fresh_for_send(crate::state::now_ms()) {
                        send_chart.send(SendEvent::Review);
                        send_chart.send(SendEvent::Fail {
                            error: "Exchange rate is stale. Refresh rates or switch to coin units before sending.".into(),
                        });
                        return;
                    }
                    let units_opt = parse_amount_to_units(&ctx.amount, cur_coin, cur_u, fiat_code, &fx_review);
                    let Some(units) = units_opt else {
                        return;
                    };
                    if cur_coin == MarketCoin::Bsv {
                        match classify_recipient(&ctx.to) {
                            Some(RecipientKind::P2pkhAddress(addr)) => {
                                match svc_review.preview_send(&addr, units) {
                                    Ok((total, fee)) => {
                                        let mut w = ui_draft.write();
                                        w.2 = fee;
                                        w.3 = total;
                                        send_chart.send(SendEvent::Review);
                                    }
                                    Err(error) => {
                                        send_chart.send(SendEvent::Review);
                                        send_chart.send(SendEvent::Fail { error });
                                    }
                                }
                            }
                            Some(_) => {
                                let payment = handcash_bitcoin::tx::TxOutput {
                                    satoshis: units,
                                    locking_script: vec![0u8; 25],
                                };
                                let change = handcash_bitcoin::tx::TxOutput {
                                    satoshis: 0,
                                    locking_script: vec![0u8; 25],
                                };
                                let fee = handcash_bitcoin::signer::estimate_p2pkh_fee(
                                    1,
                                    &[payment, change],
                                    handcash_engine::send::DEFAULT_SAT_PER_KB,
                                );
                                let total = units.saturating_add(fee);
                                let held = svc_review.read_snapshot().balance.spendable_sats;
                                if total > held {
                                    send_chart.send(SendEvent::Review);
                                    send_chart.send(SendEvent::Fail {
                                        error: format!(
                                            "Not enough BSV (need {total} sats including the {fee} sat fee, have {held})."
                                        ),
                                    });
                                } else {
                                    let mut w = ui_draft.write();
                                    w.2 = fee;
                                    w.3 = total;
                                    send_chart.send(SendEvent::Review);
                                }
                            }
                            None => {
                                send_chart.send(SendEvent::Review);
                                send_chart.send(SendEvent::Fail {
                                    error: "Invalid recipient.".into(),
                                });
                            }
                        }
                    } else {
                        match svc_review.preview_coin_send(cur_coin, &ctx.to, units) {
                            Ok((total, fee)) => {
                                let mut w = ui_draft.write();
                                w.2 = fee;
                                w.3 = total;
                                send_chart.send(SendEvent::Review);
                            }
                            Err(error) => {
                                send_chart.send(SendEvent::Review);
                                send_chart.send(SendEvent::Fail { error });
                            }
                        }
                    }
                }
                "confirm" => {
                    let ctx = send_chart.peek_snapshot().context;
                    let cur_u = ui_draft.peek().1;
                    if cur_u == SendUnit::Fiat && !fx_review.is_fresh_for_send(crate::state::now_ms()) {
                        send_chart.send(SendEvent::Fail {
                            error: "Exchange rate is stale. Refresh rates or switch to coin units before sending.".into(),
                        });
                        return;
                    }
                    let units_opt = parse_amount_to_units(&ctx.amount, cur_coin, cur_u, fiat_code, &fx_review);
                    let Some(units) = units_opt else {
                        send_chart.send(SendEvent::Fail {
                            error: "Invalid send amount.".into(),
                        });
                        return;
                    };
                    send_chart.send(SendEvent::Confirm);
                    let svc = Arc::clone(&svc_review);
                    let to = ctx.to.clone();
                    let memo = ctx.friend_label.clone().unwrap_or_default();
                    let dev_wallet_toast_label = if cur_coin == MarketCoin::Bsv {
                        crate::dev_keys::find_own_dev_wallet_by_recipient(&svc, &to)
                            .map(|d| d.label)
                    } else {
                        None
                    };
                    if cur_coin == MarketCoin::Bsv {
                        spawn(async move {
                            let svc_bg = Arc::clone(&svc);
                            let res = svc
                                .engine
                                .runtime_handle()
                                .spawn(async move { svc_bg.send_bsv_async(&to, units, &memo).await })
                                .await
                                .unwrap_or_else(|e| Err(format!("Send task failed: {e}")));
                            match res {
                                Ok(txid) => {
                                    let short_txid = if txid.len() > 16 {
                                        format!("{}…{}", &txid[..8], &txid[txid.len() - 6..])
                                    } else {
                                        txid
                                    };
                                    let title = match dev_wallet_toast_label {
                                        Some(label) => format!("Sent to {label}"),
                                        None => "Sent BSV".into(),
                                    };
                                    toast.set(Some(ToastNotice {
                                        title,
                                        body: Some(format!("Transaction {short_txid}")),
                                        tone: "success",
                                    }));
                                    dock_spec.set(None);
                                    nav_child.set(None);
                                }
                                Err(error) => {
                                    send_chart.send(SendEvent::Fail { error });
                                }
                            }
                        });
                    } else {
                        match svc.execute_coin_send(cur_coin, &to, units) {
                            Ok(msg) => {
                                toast.set(Some(ToastNotice {
                                    title: format!("Sent {}", cur_coin.code()),
                                    body: Some(msg),
                                    tone: "success",
                                }));
                                dock_spec.set(None);
                                nav_child.set(None);
                            }
                            Err(error) => {
                                send_chart.send(SendEvent::Fail { error });
                            }
                        }
                    }
                }
                _ => {}
            }
        });
    }

    if let Some(asset_id) = active_solana_asset {
        return rsx! {
            div {
                class: "nav-child-panel send-panel",
                "data-aeon-scope": "send",
                "data-chain": asset_id.as_str(),
                NetworkPicker {
                    label: "Coin".to_string(),
                    value: asset_id.clone(),
                    options: Some(picker_options),
                    on_change: move |next: String| {
                        if crate::solana::is_solana_asset_id(&next) {
                            solana_asset.set(Some(next));
                        } else {
                            solana_asset.set(None);
                            let next_coin = parse_send_coin_from_str(&next);
                            ui_draft.write().0 = next_coin;
                            send_chart.send(SendEvent::Reset);
                        }
                    },
                }
                if let Some(profile) = session_summary.clone() {
                    crate::ui::solana::SolanaSendBody {
                        profile,
                        asset_id: asset_id.clone(),
                        fiat_code,
                        fx_rates,
                        nav_child,
                        dock_spec: Some(dock_spec),
                        dock_trigger: Some(dock_trigger),
                        toast,
                    }
                }
            }
        };
    }

    rsx! {
        div {
            class: "nav-child-panel send-panel",
            "data-aeon-scope": "send",
            "data-aeon-state": "{state_attr}",
            "data-chain": coin.as_str(),

            if accepted_coins == AcceptedCoins::All && matches!(current_state, SendState::Editing(_)) {
                NetworkPicker {
                    label: "Coin".to_string(),
                    value: coin.as_str().to_string(),
                    options: Some(picker_options),
                    on_change: move |next: String| {
                        if solana_enabled && crate::solana::is_solana_asset_id(&next) {
                            solana_asset.set(Some(next));
                            return;
                        }
                        let next_coin = parse_send_coin_from_str(&next);
                        if next_coin != ui_draft.peek().0 {
                            let mut w = ui_draft.write();
                            w.0 = next_coin;
                            if w.1 == SendUnit::Sats && next_coin != MarketCoin::Bsv {
                                w.1 = SendUnit::Fiat;
                            }
                            w.5 = None;
                            send_chart.send(SendEvent::Reset);
                        }
                    },
                }
            }

            match current_state {
                SendState::Editing(SendEditingState::Destination) => rsx! {
                    div { class: "send-stage send-stage-edit",
                        div { class: "send-layout",
                            header { class: "send-panel-intro",
                                h3 { class: "send-panel-title", "Send {coin.code()}" }
                            }
                            div { class: "send-side",
                                div { class: "field friend-recipient-field send-to-field",
                                    label { r#for: "send-to", "To" }
                                    div { class: "send-to-input",
                                        input {
                                            id: "send-to",
                                            placeholder: coin_address_hint(coin),
                                            autocomplete: "off",
                                            spellcheck: false,
                                            value: "{raw_recipient}",
                                            onfocus: move |_| {
                                                if is_bsv {
                                                    ui_draft.write().6 = true;
                                                }
                                            },
                                            onclick: move |_| { crate::sound::click();
                                                if is_bsv {
                                                    ui_draft.write().6 = true;
                                                }
                                            },
                                            oninput: move |e| send_chart.send(SendEvent::Edit(SendEdit {
                                                to: Some(e.value()),
                                                friend_label: Some(None),
                                                payee_identity_key: Some(None),
                                                ..Default::default()
                                            })),
                                            onkeydown: move |e: KeyboardEvent| {
                                                if e.key() == Key::Enter && recipient_valid {
                                                    send_chart.send(SendEvent::Next);
                                                }
                                            },
                                        }
                                    }
                                    if recipient_invalid && matching_friends.is_empty() {
                                        p { class: "wallet-sync-note is-error", role: "alert",
                                            "{recipient_error_msg}"
                                        }
                                    }
                                    if recipient_valid {
                                        if let Some(ref dev) = matched_dev_wallet {
                                            div { class: "send-resolved", aria_live: "polite",
                                                span { class: "send-resolved-header",
                                                    "Sending to "
                                                    strong { "{dev.label}" }
                                                    span {
                                                        class: "dev-wallet-badge",
                                                        "data-aeon-part": "dev-wallet-badge",
                                                        "Dev wallet"
                                                    }
                                                }
                                                span {
                                                    class: "mono send-resolved-key",
                                                    title: "{dev.public_key}",
                                                    "{crate::state::truncate_mid(&dev.public_key, 10)}"
                                                }
                                            }
                                        } else {
                                            p { class: "send-resolved", aria_live: "polite",
                                                "Sending to "
                                                strong { "{recipient_label}" }
                                            }
                                        }
                                    }
                                    if !matching_friends.is_empty() {
                                        ul { class: "friend-suggest-list send-friend-suggest", role: "listbox",
                                            for friend in matching_friends {
                                                {
                                                    let target = crate::ui_helpers::send_friend_target(&friend);
                                                    let subtitle = crate::ui_helpers::send_friend_subtitle(&friend);
                                                    let flabel = friend.label.clone();
                                                    let fik = friend.identity_key.clone();
                                                    rsx! {
                                                        li { key: "{friend.id}",
                                                            button {
                                                                r#type: "button",
                                                                class: "friend-suggest-item",
                                                                onclick: move |_| { crate::sound::click();
                                                                    ui_draft.write().6 = false;
                                                                    send_chart.send(SendEvent::Edit(SendEdit {
                                                                        to: Some(target.clone()),
                                                                        friend_label: Some(Some(flabel.clone())),
                                                                        payee_identity_key: Some(Some(fik.clone())),
                                                                        ..Default::default()
                                                                    }));
                                                                },
                                                                span { class: "friend-suggest-copy",
                                                                    strong { "{friend.label}" }
                                                                    span { class: "mono", "{subtitle}" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                p { class: "send-eta-row", "data-ready": "",
                                    span { class: "send-eta-label", "Arrival" }
                                    strong { class: "send-eta-value", "{eta_text}" }
                                }
                            }
                        }
                    }
                },

                SendState::Editing(SendEditingState::Amount(_)) => {
                    let currency_attr = match current_unit {
                        SendUnit::Fiat => "usd",
                        SendUnit::Bsv => "bsv",
                        SendUnit::Sats => "sats",
                    };
                    rsx! {
                    div { class: "send-stage send-stage-edit",
                        div { class: "send-layout",
                            header { class: "send-panel-intro",
                                h3 { class: "send-panel-title", "Send {coin.code()}" }
                            }
                            div { class: "send-amount-hero", "data-currency": "{currency_attr}",
                                label { r#for: "send-amount", class: "send-amount-label", "Amount" }
                                div { class: "send-amount-row",
                                    span { class: "send-amount-prefix", aria_hidden: true,
                                        match current_unit {
                                            SendUnit::Fiat => fiat_code.symbol(),
                                            SendUnit::Sats if is_bsv => "sats",
                                            _ => coin.code(),
                                        }
                                    }
                                    input {
                                        id: "send-amount",
                                        class: "send-amount-input",
                                        placeholder: "0",
                                        value: "{raw_amount}",
                                        oninput: {
                                            let fx_in = fx_rates.clone();
                                            move |e: FormEvent| {
                                                let v = e.value();
                                                ui_draft.write().5 = parse_amount_to_units(&v, coin, current_unit, fiat_code, &fx_in);
                                                send_chart.send(SendEvent::Edit(SendEdit {
                                                    amount: Some(v),
                                                    ..Default::default()
                                                }));
                                            }
                                        },
                                    }
                                }
                                {
                                    let fx_to_fiat = fx_rates.clone();
                                    let fx_to_coin = fx_rates.clone();
                                    let fx_to_sats = fx_rates.clone();
                                    rsx! {
                                        div { class: "send-currency-toggle", role: "group", aria_label: "Amount currency",
                                            button {
                                                r#type: "button",
                                                class: "send-currency-opt",
                                                "data-active": if current_unit == SendUnit::Fiat { Some("") } else { None },
                                                aria_pressed: current_unit == SendUnit::Fiat,
                                                onclick: move |_| { crate::sound::click();
                                                    if current_unit != SendUnit::Fiat {
                                                        let cur_val = send_chart.peek_snapshot().context.amount;
                                                        let u_opt = ui_draft.peek().5.or_else(|| parse_amount_to_units(&cur_val, coin, current_unit, fiat_code, &fx_to_fiat));
                                                        if let Some(u) = u_opt {
                                                            ui_draft.write().5 = Some(u);
                                                            if let Some(formatted) = format_units_for_unit(u, coin, SendUnit::Fiat, fiat_code, &fx_to_fiat) {
                                                                send_chart.send(SendEvent::Edit(SendEdit {
                                                                    amount: Some(formatted),
                                                                    ..Default::default()
                                                                }));
                                                            }
                                                        }
                                                        ui_draft.write().1 = SendUnit::Fiat;
                                                    }
                                                },
                                                "{fiat_code.iso()}"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "send-currency-opt",
                                                "data-active": if current_unit == SendUnit::Bsv { Some("") } else { None },
                                                aria_pressed: current_unit == SendUnit::Bsv,
                                                onclick: move |_| { crate::sound::click();
                                                    if current_unit != SendUnit::Bsv {
                                                        let cur_val = send_chart.peek_snapshot().context.amount;
                                                        let u_opt = ui_draft.peek().5.or_else(|| parse_amount_to_units(&cur_val, coin, current_unit, fiat_code, &fx_to_coin));
                                                        if let Some(u) = u_opt {
                                                            ui_draft.write().5 = Some(u);
                                                            if let Some(formatted) = format_units_for_unit(u, coin, SendUnit::Bsv, fiat_code, &fx_to_coin) {
                                                                send_chart.send(SendEvent::Edit(SendEdit {
                                                                    amount: Some(formatted),
                                                                    ..Default::default()
                                                                }));
                                                            }
                                                        }
                                                        ui_draft.write().1 = SendUnit::Bsv;
                                                    }
                                                },
                                                "{coin.code()}"
                                            }
                                            if is_bsv {
                                                button {
                                                    r#type: "button",
                                                    class: "send-currency-opt",
                                                    "data-active": if current_unit == SendUnit::Sats { Some("") } else { None },
                                                    aria_pressed: current_unit == SendUnit::Sats,
                                                    onclick: move |_| { crate::sound::click();
                                                        if current_unit != SendUnit::Sats {
                                                            let cur_val = send_chart.peek_snapshot().context.amount;
                                                            let u_opt = ui_draft.peek().5.or_else(|| parse_amount_to_units(&cur_val, coin, current_unit, fiat_code, &fx_to_sats));
                                                            if let Some(u) = u_opt {
                                                                ui_draft.write().5 = Some(u);
                                                                if let Some(formatted) = format_units_for_unit(u, coin, SendUnit::Sats, fiat_code, &fx_to_sats) {
                                                                    send_chart.send(SendEvent::Edit(SendEdit {
                                                                        amount: Some(formatted),
                                                                        ..Default::default()
                                                                    }));
                                                                }
                                                            }
                                                            ui_draft.write().1 = SendUnit::Sats;
                                                        }
                                                    },
                                                    "SATS"
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "send-amount-note", aria_live: "polite",
                                    if current_unit == SendUnit::Fiat && !fiat_rate_available {
                                        span { class: "send-amount-warning",
                                            "{fiat_code.iso()} rate unavailable — switch to {coin.code()} or refresh"
                                        }
                                    } else if over_held {
                                        span { class: "send-amount-warning",
                                            "More than this wallet can send"
                                        }
                                    } else if let Some(ref sec) = secondary_amount {
                                        span { class: "send-amount-secondary", "≈ {sec}" }
                                    }
                                }
                                p { class: "send-available",
                                    "Available {avail_label}"
                                }
                            }

                            div { class: "send-side",
                                if let Some(ref dev) = matched_dev_wallet {
                                    div { class: "send-resolved",
                                        span { class: "send-resolved-header",
                                            "Sending to "
                                            strong { "{dev.label}" }
                                            span {
                                                class: "dev-wallet-badge",
                                                "data-aeon-part": "dev-wallet-badge",
                                                "Dev wallet"
                                            }
                                        }
                                        span {
                                            class: "mono send-resolved-key",
                                            title: "{dev.public_key}",
                                            "{crate::state::truncate_mid(&dev.public_key, 10)}"
                                        }
                                    }
                                } else {
                                    p { class: "send-resolved",
                                        "Sending to "
                                        strong { "{recipient_label}" }
                                    }
                                }
                                p { class: "send-eta-row", "data-ready": "",
                                    span { class: "send-eta-label", "Arrival" }
                                    strong { class: "send-eta-value", "{eta_text}" }
                                }
                            }
                        }
                    }
                    }
                },

                SendState::Confirming | SendState::Handoff => {
                    let fee = draft_fee;
                    let total = draft_total;
                    let target_raw = if is_bsv {
                        parsed_bsv_recipient
                            .as_ref()
                            .map(RecipientKind::raw_value)
                            .unwrap_or_else(|| raw_recipient.clone())
                    } else {
                        recipient_label.clone()
                    };
                    let fee_summary = if is_bsv {
                        match fx_rates.format_sats(total, fiat_code) {
                            Some(total_fiat) => format!("Est. fee {fee} sat · Total {total_fiat} ({})", format_bsv(total)),
                            None => format!("Est. fee {fee} sat · Total {total} sats"),
                        }
                    } else {
                        match fx_rates.format_coin_fiat(coin, total, fiat_code) {
                            Some(total_fiat) => format!("Est. fee {} {} · Total {total_fiat}", format_coin_units(coin, fee as u128), coin.code()),
                            None => format!("Est. fee {} {} · Total {} {}", format_coin_units(coin, fee as u128), coin.code(), format_coin_units(coin, total as u128), coin.code()),
                        }
                    };

                    rsx! {
                        div { class: "send-stage send-stage-confirm",
                            div { class: "send-layout send-layout-confirm",
                                div { class: "send-amount-hero",
                                    p { class: "send-eyebrow", "You're sending" }
                                    p { class: "send-confirm-amount", "{primary_amount_label}" }
                                    if let Some(ref sec) = secondary_amount {
                                        div { class: "send-amount-note",
                                            span { class: "send-amount-secondary", "≈ {sec}" }
                                        }
                                    }
                                    p { class: "send-eta-row", "data-ready": "",
                                        span { class: "send-eta-label", "{coin.code()}" }
                                        strong { class: "send-eta-value", "{fee_summary}" }
                                    }
                                }
                                div { class: "send-side",
                                    p { class: "send-confirm-to",
                                        span { class: "send-resolved-header",
                                            "to "
                                            strong { "{recipient_label}" }
                                            if matched_dev_wallet.is_some() {
                                                span {
                                                    class: "dev-wallet-badge",
                                                    "data-aeon-part": "dev-wallet-badge",
                                                    "Dev wallet"
                                                }
                                            }
                                        }
                                    }
                                    p { class: "mono send-confirm-address", title: "{target_raw}", "{target_raw}" }
                                    p {
                                        class: "send-confirm-note",
                                        "data-aeon-state": "ready",
                                        if matched_dev_wallet.as_ref().is_some_and(|d| d.has_wallet) {
                                            "Ready to sign, broadcast via Arcade, and credit your dev wallet."
                                        } else if is_bsv {
                                            "Ready to sign and broadcast via Arcade."
                                        } else {
                                            "Ready to sign and broadcast on the {coin.name()} network."
                                        }
                                    }
                                }
                            }
                        }
                    }
                },

                SendState::Failure => {
                    let err = current_ctx.error.as_deref().unwrap_or("Couldn't prepare send");
                    rsx! {
                        div { class: "send-stage send-stage-failure",
                            div { class: "send-stage-body send-stage-body-center",
                                p { class: "send-status-title", "Couldn't send" }
                                p { class: "error send-failure-error", "{err}" }
                            }
                        }
                    }
                }
            }
        }
    }
}
