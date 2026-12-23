// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Phase 8 Swaps & Multi-Chain Coins UI components.
//! 1:1 port of:
//! - `src/components/SwapVisuals.tsx`
//! - `src/components/CoinDepositProgress.tsx`
//! - `src/components/CoinDepositDetails.tsx`
//! - `src/components/NetworkPicker.tsx`
//! - `src/components/SwapPanel.tsx` (wired to `handcash_machines::swap::SwapMachine`)
//! - `src/components/SwapOffersPanel.tsx` (wired to `handcash_machines::swap_offers::SwapOffersMachine`)
//! - `src/components/SwapDetailPanel.tsx`

use crate::icons::{CheckIcon, CoinGlyphIcon, FriendsIcon, SwapIcon, TickerCoinMark};
use crate::machines::{FiatCode, MarketCoin, NavChild, ToastNotice};
use crate::multicoin::{coin_picker_detail, format_coin_units, parse_coin_decimal};
use crate::state::{
    format_coin_short, now_ms, AcceptedCoins, AppServices, FxRates, LabFeature, WalletSnapshot,
};
use crate::swap_service::{
    browse_swap_offer_book, draft_offer_at_market, execute_custodial_swap, fetch_exolix_quote,
    format_maker_track_compact, format_maker_track_detail, parse_swap_asset,
    route_swap_with_records, swap_record_status_label, swap_record_tone, units_to_decimal,
    ExolixRefusal, MakerTrackRecord, RankedSwapRoute, SignedSwapOffer, SwapRecord,
    MAKER_FUND_WITHIN_S, MAKER_LOCK_S, TAKER_LOCK_S,
};
use crate::swap_settle::{
    cancel_own_swap_offer, list_recent_swap_views, own_taken_of, publish_own_swap_offer,
    take_swap_offer, SwapView,
};
use crate::ui::chrome::{
    use_wallet_action_dock, ActionIcon, ActionTone, DockActionSpec, DockSpec,
    WalletActionBarInline, WalletActionDock,
};
use crate::ui::EmptyState;
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::{button, select, status_banner};
use dioxus::prelude::*;
use handcash_machines::bnt_holdings::{CacheState, CacheView};
use handcash_machines::maker_track_record::{
    MakerTrackRecordEvent, MakerTrackRecordMachine, MakerTrackRecordSummary,
};
use handcash_machines::swap::{
    PublishedSwapOffer, SwapEffect, SwapEvent, SwapMachine, SwapQuote, SwapQuoteResult,
    SwapRefusal, SwapRequest, SwapRoute, SwapStart, SwapState,
};
use handcash_machines::HandCashChart;
use handcash_machines::swap_offers::{
    OfferBookPage as MachineOfferBookPage, SignedSwapOffer as MachineSignedOffer,
    SwapAsset as MachineSwapAsset, SwapOffersEvent, SwapOffersInput, SwapOffersMachine,
    SwapOffersState,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

pub fn swap_asset_ticker(asset: &str) -> &'static str {
    match asset {
        "bsv" => "BSV",
        "ltc" => "LTC",
        "bch" => "BCH",
        "btc" => "BTC",
        "doge" => "DOGE",
        "arc-usd" | "usdc" => "USDC",
        _ => "COIN",
    }
}

pub fn swap_asset_label(asset: &str) -> &'static str {
    match asset {
        "bsv" => "Bitcoin SV",
        "ltc" => "Litecoin",
        "bch" => "Bitcoin Cash",
        "btc" => "Bitcoin",
        "doge" => "Dogecoin",
        "arc-usd" | "usdc" => "USDC",
        _ => "Coin",
    }
}

pub fn swap_tone_label(tone: &str) -> &'static str {
    match tone {
        "done" => "Swapped",
        "moving" => "In progress",
        "refunded" => "Refunded",
        "stopped" | "failed" => "Stopped",
        _ => "Pending",
    }
}

fn coin_to_machine_asset(coin: MarketCoin) -> MachineSwapAsset {
    match coin {
        MarketCoin::Bsv => MachineSwapAsset::Bsv,
        MarketCoin::Ltc => MachineSwapAsset::Ltc,
        MarketCoin::Bch => MachineSwapAsset::Bch,
        MarketCoin::Btc => MachineSwapAsset::Btc,
        MarketCoin::Doge => MachineSwapAsset::Doge,
        MarketCoin::ArcUsd => MachineSwapAsset::ArcUsd,
        // Solana is excluded from swaps.
        MarketCoin::Sol => MachineSwapAsset::Bsv,
    }
}

fn machine_asset_to_coin(asset: MachineSwapAsset) -> MarketCoin {
    match asset {
        MachineSwapAsset::Bsv => MarketCoin::Bsv,
        MachineSwapAsset::Ltc => MarketCoin::Ltc,
        MachineSwapAsset::Bch => MarketCoin::Bch,
        MachineSwapAsset::Btc => MarketCoin::Btc,
        MachineSwapAsset::Doge => MarketCoin::Doge,
        MachineSwapAsset::ArcUsd => MarketCoin::ArcUsd,
    }
}

/// 1:1 port of `SwapPairMark` in `src/components/SwapVisuals.tsx`.
#[component]
pub fn SwapPairMark(
    from: String,
    to: String,
    #[props(default = 26)] size: u32,
) -> Element {
    let style = format!("--swap-pair-size: {size}px;");
    rsx! {
        span { "data-aeon-scope": "swap-pair", style: "{style}", aria_hidden: "true",
            span { "data-aeon-part": "coin", TickerCoinMark { coin: from, size } }
            span { "data-aeon-part": "coin", TickerCoinMark { coin: to, size } }
        }
    }
}

/// One leg for `SwapSummary`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapSummaryLeg {
    pub asset: String,
    pub amount: String,
    pub caption: String,
}

/// 1:1 port of `SwapSummary` in `src/components/SwapVisuals.tsx`.
#[component]
pub fn SwapSummary(pay: SwapSummaryLeg, receive: SwapSummaryLeg) -> Element {
    rsx! {
        div { "data-aeon-scope": "swap-summary",
            div { "data-aeon-part": "leg",
                TickerCoinMark { coin: pay.asset.clone(), size: 36 }
                span { "data-aeon-part": "caption", "{pay.caption}" }
                span { "data-aeon-part": "amount", "{pay.amount}" }
                span { "data-aeon-part": "ticker", "{swap_asset_ticker(&pay.asset)}" }
            }
            span { "data-aeon-part": "arrow", aria_hidden: "true",
                SwapIcon { size: 16 }
            }
            div { "data-aeon-part": "leg",
                TickerCoinMark { coin: receive.asset.clone(), size: 36 }
                span { "data-aeon-part": "caption", "{receive.caption}" }
                span { "data-aeon-part": "amount", "{receive.amount}" }
                span { "data-aeon-part": "ticker", "{swap_asset_ticker(&receive.asset)}" }
            }
        }
    }
}

/// 1:1 port of `SwapRouteBadge` in `src/components/SwapVisuals.tsx`.
#[component]
pub fn SwapRouteBadge(kind: String) -> Element {
    rsx! {
        span { "data-aeon-scope": "swap-route-badge", "data-route": "{kind}", aria_hidden: "true",
            if kind == "direct" {
                FriendsIcon { size: 18 }
            } else {
                SwapIcon { size: 18 }
            }
        }
    }
}

/// 1:1 port of `SwapStatusPill` in `src/components/SwapVisuals.tsx`.
#[component]
pub fn SwapStatusPill(tone: String) -> Element {
    rsx! {
        span { "data-aeon-scope": "swap-status", "data-tone": "{tone}",
            "{swap_tone_label(&tone)}"
        }
    }
}

/// 1:1 port of `depositShortCount` in `src/components/CoinDepositProgress.tsx`.
pub fn deposit_short_count(phase_kind: &str, counted: u32, needed: u32) -> Option<String> {
    if phase_kind == "movable" {
        return None;
    }
    Some(format!("{counted}/{needed}"))
}

/// 1:1 port of `ConfirmationBadge` in `src/components/CoinDepositProgress.tsx`.
#[component]
pub fn ConfirmationBadge(
    chain: String,
    state: String,
    counted: u32,
    needed: u32,
    label: String,
    #[props(default)] title: Option<String>,
) -> Element {
    let tip = title.unwrap_or_else(|| label.clone());
    let many = if needed > 10 { Some("") } else { None };
    rsx! {
        span {
            "data-aeon-scope": "coin-deposit",
            "data-aeon-state": "{state}",
            "data-aeon-part": "badge",
            "data-chain": "{chain}",
            span {
                "data-aeon-part": "pips",
                "data-aeon-state": "{state}",
                "data-many": many,
                role: "img",
                aria_label: "{label}",
                title: "{tip}",
                for i in 0..needed {
                    span {
                        key: "{i}",
                        "data-aeon-part": "pip",
                        "data-aeon-state": if i < counted { "counted" } else { "open" },
                    }
                }
            }
            if counted < needed {
                span { "data-aeon-part": "count", "{counted}/{needed}" }
            }
        }
    }
}

/// 1:1 port of `CoinDepositProgress` in `src/components/CoinDepositProgress.tsx`.
#[component]
pub fn CoinDepositProgress(
    chain: String,
    phase_kind: String,
    counted: u32,
    needed: u32,
    status_copy: String,
    source_copy: String,
    #[props(default)] amount_display: Option<String>,
    #[props(default)] estimate: Option<String>,
    #[props(default = true)] show_amount: bool,
) -> Element {
    rsx! {
        div {
            "data-aeon-scope": "coin-deposit",
            "data-aeon-state": "{phase_kind}",
            "data-aeon-part": "progress",
            "data-chain": "{chain}",
            div { "data-aeon-part": "headline",
                if show_amount {
                    if let Some(amt) = amount_display {
                        strong { "data-aeon-part": "amount", "{amt} {swap_asset_ticker(&chain)}" }
                    }
                }
                ConfirmationBadge {
                    chain: chain.clone(),
                    state: phase_kind.clone(),
                    counted,
                    needed,
                    label: status_copy.clone(),
                    title: Some(format!("{status_copy}\n{source_copy}")),
                }
            }
            p { "data-aeon-part": "status", "{status_copy}" }
            p { "data-aeon-part": "source", "{source_copy}" }
            if let Some(est) = estimate {
                p { "data-aeon-part": "estimate", "{est}" }
            }
        }
    }
}

/// 1:1 port of `src/components/CoinDepositDetails.tsx`.
#[component]
pub fn CoinDepositDetails(
    chain: String,
    title: String,
    when_label: String,
    #[props(default)] txid: Option<String>,
    #[props(default)] vout: Option<u32>,
    #[props(default)] amount_display: Option<String>,
    #[props(default)] block_height: Option<u64>,
    #[props(default)] counted: u32,
    #[props(default = 6)] needed: u32,
) -> Element {
    let net_label = swap_asset_label(&chain);
    let ticker = swap_asset_ticker(&chain);
    let short_tx = txid.as_deref().map(|t| {
        if t.len() > 18 {
            format!("{}…{}", &t[..10], &t[t.len() - 6..])
        } else {
            t.to_string()
        }
    });
    let deposit_identity = try_use_context::<std::sync::Arc<crate::state::AppServices>>()
        .as_deref()
        .and_then(crate::ui_helpers::resolve_connect_identity);
    let is_confirming = txid.is_some() && counted < needed;
    rsx! {
        div {
            class: "nav-child-panel payment-details",
            "data-aeon-scope": "payment-details",
            "data-aeon-state": "coin-deposit",
            "data-chain": "{chain}",
            div { class: "payment-details-hero",
                div { class: "history-icon-wrap",
                    div { class: "history-icon", TickerCoinMark { coin: chain.clone(), size: 20 } }
                    if is_confirming {
                        span {
                            class: "history-pending-mark",
                            aria_live: "polite",
                            aria_label: "Confirming",
                            title: "Confirming",
                            crate::ui::primitives::LoadingSpinner { size: "sm" }
                        }
                    }
                    crate::ui::activity::HistoryActionMarkBadge { mark: "receive".to_string() }
                }
                div { class: "payment-details-copy",
                    div { class: "payment-details-title-row",
                        strong { class: "payment-details-title", "{title}" }
                    }
                    p { class: "history-when", "{when_label}" }
                }
            }
            if txid.is_some() {
                div { class: "app-details-section",
                    CoinDepositProgress {
                        chain: chain.clone(),
                        phase_kind: (if counted >= needed { "movable" } else { "confirming" }).to_string(),
                        counted,
                        needed,
                        status_copy: format!("{counted} of {needed} confirmations"),
                        source_copy: format!("{net_label} header chain"),
                        show_amount: false,
                    }
                }
            }
            div { class: "app-details-section",
                dl { class: "wallet-details",
                    if txid.is_none() {
                        div { class: "wallet-detail",
                            span { "Status" }
                            span { class: "wallet-detail-value", "Not tracked on this device" }
                        }
                    }
                    if let Some(amt) = amount_display {
                        div { class: "wallet-detail",
                            span { "Amount" }
                            span { class: "wallet-detail-value", "{amt} {ticker}" }
                        }
                    }
                    if let Some(stx) = short_tx {
                        div { class: "wallet-detail",
                            span { "{net_label} transaction" }
                            span { class: "wallet-detail-value mono", "{stx}:{vout.unwrap_or(0)}" }
                        }
                    }
                    div { class: "wallet-detail",
                        span { "Network" }
                        span { class: "wallet-detail-value", "{net_label}" }
                    }
                    if let Some(h) = block_height {
                        div { class: "wallet-detail",
                            span { "{net_label} block" }
                            span { class: "wallet-detail-value", "{h}" }
                        }
                    }
                    if let Some(ref id_info) = deposit_identity {
                        div { class: "wallet-detail",
                            span { "Identity" }
                            span { class: "wallet-detail-value",
                                span { class: "payment-details-identity-inline",
                                    span { "{id_info.shared_name}" }
                                    if let Some(ref h) = id_info.shared_handle {
                                        span { class: "connect-identity-key", "{h}" }
                                    }
                                    span {
                                        class: "mono connect-identity-key",
                                        title: "{id_info.shared_key}",
                                        "{crate::state::truncate_mid(&id_info.shared_key, 10)}"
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

/// Network option for `NetworkPicker`.
pub use crate::ui_helpers::NetworkAssetOption;

/// All 6 native coins enabled (matching `NETWORK_OPTIONS` in `src/components/NetworkPicker.tsx`).
pub fn default_network_options() -> Vec<NetworkAssetOption> {
    network_options_for(AcceptedCoins::All)
}

pub fn network_options_for(accepted: AcceptedCoins) -> Vec<NetworkAssetOption> {
    let coins: &[MarketCoin] = match accepted {
        AcceptedCoins::All => &MarketCoin::ALL,
        AcceptedCoins::Bitcoin => &[MarketCoin::Bsv],
    };
    coins
        .iter()
        .map(|&c| NetworkAssetOption {
            value: c.as_str().to_string(),
            name: c.name().to_string(),
            sym: c.code().to_string(),
            detail: Some(coin_picker_detail(c)),
            disabled: false,
        })
        .collect()
}

/// 1:1 port of `src/components/NetworkPicker.tsx`.
#[component]
pub fn NetworkPicker(
    value: String,
    on_change: EventHandler<String>,
    #[props(default)] options: Option<Vec<NetworkAssetOption>>,
    #[props(default = "Network".to_string())] label: String,
    #[props(default)] disabled: bool,
) -> Element {
    let opts = options.unwrap_or_else(default_network_options);
    let current = opts.iter().find(|o| o.value == value).or_else(|| opts.first()).cloned();
    rsx! {
        div { "data-aeon-scope": "network-picker", "data-aeon-state": "{value}",
            span { "data-aeon-part": "label", "{label}" }
            select::Root {
                value: Some(value.clone()),
                on_value_change: move |next: String| on_change.call(next),
                select::Trigger {
                    aria_disabled: if disabled { "true" } else { "false" },
                    if let Some(cur) = current {
                        span { "data-network-part": "mark", aria_hidden: "true", TickerCoinMark { coin: cur.value.clone(), size: 22 } }
                        span { "data-network-part": "name", "{cur.name}" }
                        span { "data-network-part": "sym", "{cur.sym}" }
                    }
                }
                select::Content {
                    for opt in opts {
                        select::Item { key: "{opt.value}", value: opt.value.clone(), disabled: opt.disabled,
                            span { "data-network-part": "mark", aria_hidden: "true", TickerCoinMark { coin: opt.value.clone(), size: 22 } }
                            span { "data-network-part": "name", "{opt.name}" }
                            if let Some(det) = opt.detail {
                                span { "data-network-part": "detail", "{det}" }
                            }
                            span { "data-network-part": "sym", "{opt.sym}" }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Full SwapPanel (`src/components/SwapPanel.tsx` wired to `SwapMachine`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct SwapFormDraft {
    from: MarketCoin,
    to: MarketCoin,
    amount: String,
    fiat_mode: bool,
    ranked_routes: Vec<RankedSwapRoute>,
    maker_records: HashMap<String, MakerTrackRecord>,
    quote_gen: u64,
}

impl Default for SwapFormDraft {
    fn default() -> Self {
        Self {
            from: MarketCoin::Bsv,
            to: MarketCoin::Ltc,
            amount: String::new(),
            fiat_mode: true,
            ranked_routes: Vec::new(),
            maker_records: HashMap::new(),
            quote_gen: 0,
        }
    }
}

fn held_for_coin(snap: &WalletSnapshot, coin: MarketCoin) -> u64 {
    if coin == MarketCoin::Bsv {
        snap.balance.spendable_sats
    } else {
        snap.held_coins.units(coin).unwrap_or(0)
    }
}

fn rate_text(from: MarketCoin, to: MarketCoin, pay: u128, receive: u128) -> String {
    if pay == 0 {
        return String::new();
    }
    let pf = (pay as f64) / 10f64.powi(from.decimals() as i32);
    let rf = (receive as f64) / 10f64.powi(to.decimals() as i32);
    if pf <= 0.0 {
        return String::new();
    }
    let rate = rf / pf;
    let fmt = if rate >= 100.0 {
        format!("{rate:.2}")
    } else if rate >= 1.0 {
        format!("{rate:.4}")
    } else {
        format!("{rate:.6}")
    };
    format!("1 {} = {} {}", from.code(), fmt, to.code())
}

/// 1:1 port of `src/components/SwapPanel.tsx` wired directly to `handcash_machines::swap::SwapMachine`.
#[component]
pub fn SwapPanel(
    snap: WalletSnapshot,
    #[props(default = MarketCoin::Bsv)] initial_from: MarketCoin,
    #[props(default = FiatCode::Usd)] fiat_code: FiatCode,
    #[props(default)] fx_rates: FxRates,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let swap_chart = use_aeon_machine::<SwapMachine>();
    let mut draft = use_signal(move || {
        let from = initial_from;
        let to = if from == MarketCoin::Bsv {
            MarketCoin::Ltc
        } else {
            MarketCoin::Bsv
        };
        SwapFormDraft {
            from,
            to,
            amount: String::new(),
            fiat_mode: true,
            ranked_routes: Vec::new(),
            maker_records: HashMap::new(),
            quote_gen: 0,
        }
    });

    let state = swap_chart.state();
    let ctx = swap_chart.context();
    let state_attr = swap_chart.state_attr();
    let d = draft.read().clone();
    let from = d.from;
    let to = d.to;
    let amount = d.amount.clone();
    let fiat_mode = d.fiat_mode;
    let from_fiat_rate = fx_rates.coin_fiat_rate(from, fiat_code);
    let pay_units = if fiat_mode {
        crate::ui::send::parse_positive_fiat(&amount)
            .and_then(|f| fx_rates.fiat_to_coin_units(from, f, fiat_code))
            .unwrap_or(0) as u128
    } else {
        parse_coin_decimal(from, &amount).unwrap_or(0) as u128
    };
    let held_from = held_for_coin(&snap, from) as u128;
    let held_to = held_for_coin(&snap, to) as u128;
    let est_deposit_fee = if matches!(
        from,
        MarketCoin::Ltc | MarketCoin::Btc | MarketCoin::Bch | MarketCoin::Doge
    ) {
        crate::swap_service::direct_claim_cost(from) as u128
    } else {
        0
    };
    let over_balance = pay_units > 0 && pay_units.saturating_add(est_deposit_fee) > held_from;

    let held_label = match fx_rates.format_coin_fiat(from, held_from as u64, fiat_code) {
        Some(f) => format!("Held {f} · {} {}", format_coin_units(from, held_from), from.code()),
        None => format!("Held {} {}", format_coin_units(from, held_from), from.code()),
    };

    let pay_secondary = if pay_units > 0 {
        if fiat_mode {
            Some(format!("{} {}", format_coin_units(from, pay_units), from.code()))
        } else {
            fx_rates.format_coin_fiat(from, pay_units as u64, fiat_code)
        }
    } else {
        None
    };

    let chosen_machine_route = ctx.route().cloned();
    let chosen_ranked = d.ranked_routes.get(ctx.picked).cloned();
    let get_fiat = chosen_machine_route
        .as_ref()
        .and_then(|r| fx_rates.format_coin_fiat(to, r.receive as u64, fiat_code));

    let p2p_swaps_enabled = services.lab_enabled(LabFeature::P2pAtomicSwaps);
    let offer_draft = if p2p_swaps_enabled && state == SwapState::Refused && pay_units > 0 && !over_balance {
        draft_offer_at_market(
            from,
            to,
            pay_units,
            Some(held_from),
            false,
            fx_rates.coin_price_usd(from),
            fx_rates.coin_price_usd(to),
        )
        .ok()
    } else {
        None
    };

    let recent_views = list_recent_swap_views(&services);

    let coin_options = |is_from: bool| -> Vec<NetworkAssetOption> {
        MarketCoin::ALL
            .iter()
            .map(|&c| {
                let u = held_for_coin(&snap, c);
                let detail = if is_from {
                    Some(if u > 0 {
                        format!("{} {}", format_coin_short(u, c.decimals()), c.code())
                    } else {
                        "0".to_string()
                    })
                } else {
                    None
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
    };

    // Step SwapMachine and consume emitted effects (`SwapEffect::ScheduleQuoteTtl`, `HC-S34-03`).
    let dispatch_chart = {
        let svc_ttl = Arc::clone(&services);
        move |event: SwapEvent| -> Vec<SwapEffect> {
            let current = swap_chart.peek_snapshot();
            let (next, effects) = SwapMachine::step(&current, event);
            if next != current {
                let mut sig = swap_chart.signal();
                sig.set(next);
            }
            for eff in &effects {
                if let SwapEffect::ScheduleQuoteTtl { delay_ms } = eff {
                    let delay_ms = *delay_ms;
                    let ttl_gen = draft.peek().quote_gen;
                    let svc_wait = Arc::clone(&svc_ttl);
                    spawn(async move {
                        let _ = svc_wait
                            .engine
                            .runtime_handle()
                            .spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            })
                            .await;
                        if draft.peek().quote_gen == ttl_gen {
                            let cur = swap_chart.peek_snapshot();
                            if matches!(cur.value, SwapState::Quoted | SwapState::Reviewing) {
                                let (expired, _) = SwapMachine::step(&cur, SwapEvent::QuoteExpired);
                                let mut sig = swap_chart.signal();
                                sig.set(expired);
                            }
                        }
                    });
                }
            }
            effects
        }
    };

    let trigger_quote = {
        let svc_q = Arc::clone(&services);
        let dispatch_q = dispatch_chart.clone();
        move |q_from: MarketCoin, q_to: MarketCoin, q_pay: u128| {
            if q_pay == 0 || q_from == q_to {
                return;
            }
            let req_gen = {
                let mut w = draft.write();
                w.quote_gen = w.quote_gen.wrapping_add(1);
                w.ranked_routes.clear();
                w.quote_gen
            };
            dispatch_q(SwapEvent::Quote {
                request: SwapRequest {
                    from: q_from.as_str().to_string(),
                    to: q_to.as_str().to_string(),
                    pay: q_pay,
                },
            });
            let svc = Arc::clone(&svc_q);
            let dispatch_done = dispatch_q.clone();
            spawn(async move {
                let now = now_ms();
                let self_ik = svc
                    .current_session_summary()
                    .map(|s| s.identity_key.to_ascii_lowercase());
                let own_takes = own_taken_of(&svc);
                let svc_rec = Arc::clone(&svc);
                let res = svc
                    .engine
                    .runtime_handle()
                    .spawn(async move {
                        let (book_res, exo_res) = tokio::join!(
                            browse_swap_offer_book(Some(q_to), Some(q_from), now),
                            fetch_exolix_quote(q_from, q_to, q_pay, now)
                        );
                        let mut book = book_res.unwrap_or_default();
                        for (nonce, taken) in own_takes {
                            let entry = book.filled.entry(nonce).or_insert(0);
                            if taken > *entry {
                                *entry = taken;
                            }
                        }
                        let makers: Vec<String> = book.offers.iter().map(|o| o.offer.maker.clone()).collect();
                        let (maker_records, _) =
                            crate::maker_track_record::load_verified_maker_track_records(&svc_rec, &makers)
                                .await;
                        let (exo_quote, exo_refusal) = match exo_res {
                            Ok(q) => (Some(q), None),
                            Err(r) => (None, Some(r)),
                        };
                        let ranked = route_swap_with_records(
                            q_from,
                            q_to,
                            q_pay,
                            &book.offers,
                            exo_quote.as_ref(),
                            now,
                            self_ik.as_deref(),
                            &book.filled,
                            &maker_records,
                        );
                        (ranked, exo_refusal, maker_records)
                    })
                    .await;
                // Ignore stale quote completions after any pair/amount edit (`HC-S39-01`).
                if draft.peek().quote_gen != req_gen {
                    return;
                }
                match res {
                    Ok((ranked, exo_refusal, maker_records)) => {
                        draft.write().maker_records.extend(maker_records);
                        if ranked.is_empty() {
                            let detail = match exo_refusal {
                                Some(ExolixRefusal::BelowMin { min }) => Some(format!(
                                    "Minimum for instant swap is {} {}.",
                                    units_to_decimal(q_from, min),
                                    q_from.code()
                                )),
                                Some(ExolixRefusal::AboveMax { max }) => Some(format!(
                                    "Maximum for instant swap is {} {}.",
                                    units_to_decimal(q_from, max),
                                    q_from.code()
                                )),
                                Some(ExolixRefusal::Unavailable { detail }) => Some(detail),
                                None => Some("No route available for this pair and amount.".into()),
                            };
                            draft.write().ranked_routes.clear();
                            dispatch_done(SwapEvent::QuoteDone {
                                result: SwapQuoteResult::Refused {
                                    refusal: SwapRefusal::NoRoute { detail },
                                },
                            });
                        } else {
                            let routes: Vec<SwapRoute> = ranked
                                .iter()
                                .map(|r| SwapRoute {
                                    kind: r.kind().to_string(),
                                    label: r.label(),
                                    receive: r.receive(),
                                })
                                .collect();
                            draft.write().ranked_routes = ranked;
                            dispatch_done(SwapEvent::QuoteDone {
                                result: SwapQuoteResult::Ok {
                                    quote: SwapQuote { routes },
                                },
                            });
                        }
                    }
                    Err(e) => {
                        dispatch_done(SwapEvent::QuoteError {
                            detail: format!("Quote task failed: {e}"),
                        });
                    }
                }
            });
        }
    };

    let view = match state {
        SwapState::Reviewing | SwapState::Swapping => "review",
        SwapState::Offering | SwapState::Publishing => "offer",
        SwapState::Published | SwapState::Done | SwapState::Failed => "result",
        _ => "form",
    };

    let dock = WalletActionDock::try_use();
    let is_swapping = state == SwapState::Swapping;
    let is_publishing = state == SwapState::Publishing;
    let desired_dock = match view {
        "review" => DockSpec {
            aria_label: "Confirm swap",
            secondary: Some(
                DockActionSpec::new("back", "Back", ActionTone::Secondary, ActionIcon::Back)
                    .disabled(is_swapping),
            ),
            primary: DockActionSpec::new(
                "confirm-swap",
                if is_swapping { "Swapping…" } else { "Confirm swap" },
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .short_label(if is_swapping { "Swapping…" } else { "Confirm" })
            .disabled(is_swapping),
        },
        "offer" => DockSpec {
            aria_label: "Publish swap offer",
            secondary: Some(
                DockActionSpec::new("back", "Back", ActionTone::Secondary, ActionIcon::Back)
                    .disabled(is_publishing),
            ),
            primary: DockActionSpec::new(
                "publish-offer",
                if is_publishing { "Publishing…" } else { "Publish offer" },
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .short_label(if is_publishing { "Publishing…" } else { "Publish" })
            .disabled(is_publishing),
        },
        "result" => {
            if state == SwapState::Published {
                DockSpec {
                    aria_label: "Swap offer published",
                    secondary: Some(
                        DockActionSpec::new("offers", "See offers", ActionTone::Secondary, ActionIcon::Swap)
                            .short_label("Offers"),
                    ),
                    primary: DockActionSpec::new("reset", "New swap", ActionTone::Primary, ActionIcon::Swap)
                        .short_label("New swap"),
                }
            } else {
                let is_done = state == SwapState::Done;
                DockSpec {
                    aria_label: if is_done { "Swap started" } else { "Swap failure actions" },
                    secondary: Some(DockActionSpec::new(
                        "cancel",
                        "Close",
                        if is_done { ActionTone::Secondary } else { ActionTone::Danger },
                        ActionIcon::Close,
                    )),
                    primary: DockActionSpec::new(
                        "reset",
                        if is_done { "New swap" } else { "Try again" },
                        ActionTone::Primary,
                        if is_done { ActionIcon::Swap } else { ActionIcon::Back },
                    ),
                }
            }
        }
        _ => {
            let primary = if pay_units == 0 {
                DockActionSpec::new("quote", "Enter an amount", ActionTone::Primary, ActionIcon::Check)
                    .short_label("Amount")
                    .disabled(true)
            } else if over_balance {
                DockActionSpec::new_owned(
                    "quote",
                    format!("Not enough {}", from.code()),
                    ActionTone::Primary,
                    ActionIcon::Check,
                )
                .short_label("Low bal")
                .disabled(true)
            } else if state == SwapState::Quoting {
                DockActionSpec::new("quote", "Finding the best price…", ActionTone::Primary, ActionIcon::Check)
                    .short_label("Quoting…")
                    .disabled(true)
            } else if state == SwapState::Quoted && chosen_machine_route.is_some() {
                DockActionSpec::new("review", "Review swap", ActionTone::Primary, ActionIcon::Check)
                    .short_label("Review")
            } else if state == SwapState::Refused && offer_draft.is_some() {
                DockActionSpec::new("offer", "Publish an offer", ActionTone::Primary, ActionIcon::Check)
                    .short_label("Offer")
            } else {
                DockActionSpec::new(
                    "quote",
                    if state == SwapState::Stale { "Get a new price" } else { "Get price" },
                    ActionTone::Primary,
                    ActionIcon::Check,
                )
                .short_label("Price")
            };
            if p2p_swaps_enabled {
                DockSpec::three(
                    "Swap actions",
                    DockActionSpec::new("cancel", "Cancel", ActionTone::Danger, ActionIcon::Close),
                    DockActionSpec::new("offers", "Browse swap offers", ActionTone::Secondary, ActionIcon::Swap)
                        .short_label("Offers"),
                    primary,
                )
            } else {
                DockSpec {
                    aria_label: "Swap actions",
                    secondary: Some(DockActionSpec::new("cancel", "Cancel", ActionTone::Danger, ActionIcon::Close)),
                    primary,
                }
            }
        }
    };

    let has_machine_route = chosen_machine_route.is_some();
    let dispatch_swap_action = {
        let svc_act = Arc::clone(&services);
        let ranked_act = chosen_ranked.clone();
        let route_recv = chosen_machine_route.as_ref().map(|r| r.receive).unwrap_or(0);
        let od_form = offer_draft.clone();
        let od_pub = ctx.draft.clone();
        let mut trig_q = trigger_quote.clone();
        let dispatch_act = dispatch_chart.clone();
        move |action_id: &'static str| match action_id {
            "cancel" => {
                if let Some(mut d) = dock {
                    d.clear();
                }
                nav_child.set(None);
            }
            "offers" => {
                if let Some(mut d) = dock {
                    d.clear();
                }
                nav_child.set(Some(NavChild::SwapOffers));
            }
            "quote" => {
                if pay_units > 0 && !over_balance {
                    trig_q(from, to, pay_units);
                }
            }
            "review" => {
                if state == SwapState::Quoted && has_machine_route {
                    dispatch_act(SwapEvent::Review);
                }
            }
            "offer" => {
                if let Some(ref od) = od_form {
                    dispatch_act(SwapEvent::Offer { draft: od.clone() });
                }
            }
            "back" => {
                if !is_swapping && !is_publishing {
                    dispatch_act(SwapEvent::Back);
                }
            }
            "reset" => {
                let mut w = draft.write();
                w.quote_gen = w.quote_gen.wrapping_add(1);
                w.ranked_routes.clear();
                drop(w);
                dispatch_act(SwapEvent::Reset);
            }
            "confirm-swap" => {
                if is_swapping {
                    return;
                }
                // Enforce chart Reviewing state & request match before confirming (`HC-S34-04`, `HC-S39-01`).
                let cur_snap = swap_chart.peek_snapshot();
                let expected_req = SwapRequest {
                    from: from.as_str().to_string(),
                    to: to.as_str().to_string(),
                    pay: pay_units,
                };
                if cur_snap.value != SwapState::Reviewing || cur_snap.context.request.as_ref() != Some(&expected_req) {
                    return;
                }
                let effects = dispatch_act(SwapEvent::Confirm);
                if !effects.iter().any(|e| matches!(e, SwapEffect::Execute { .. }))
                    || swap_chart.peek_snapshot().value != SwapState::Swapping
                {
                    return;
                }
                let svc = Arc::clone(&svc_act);
                let chosen_opt = ranked_act.clone();
                spawn(async move {
                    match chosen_opt {
                        Some(RankedSwapRoute::Exolix { quote, .. }) => {
                            let svc_run = Arc::clone(&svc);
                            let provider_hint = quote.provider.clone();
                            let rate_id = quote.rate_id.clone();
                            let ex_res = svc
                                .engine
                                .runtime_handle()
                                .spawn(async move {
                                    execute_custodial_swap(
                                        &svc_run,
                                        from,
                                        to,
                                        pay_units,
                                        route_recv,
                                        Some(provider_hint.as_str()),
                                        rate_id.as_deref(),
                                    )
                                    .await
                                })
                                .await
                                .unwrap_or_else(|e| Err(e.to_string()));
                            match ex_res {
                                Ok(rec) => {
                                    let via = rec.via.clone();
                                    let id = format!("{via}:{}", rec.id);
                                    swap_chart.send(SwapEvent::ExecuteDone {
                                        started: SwapStart { via, id },
                                    });
                                }
                                Err(message) => {
                                    swap_chart.send(SwapEvent::ExecuteError { reason: None, message });
                                }
                            }
                        }
                        Some(RankedSwapRoute::Direct { offer, lock, .. }) => {
                            let svc_run = Arc::clone(&svc);
                            let take_res = svc
                                .engine
                                .runtime_handle()
                                .spawn(async move {
                                    take_swap_offer(&svc_run, offer, lock, None).await
                                })
                                .await
                                .unwrap_or_else(|e| Err(e.to_string()));
                            match take_res {
                                Ok(rec) => {
                                    swap_chart.send(SwapEvent::ExecuteDone {
                                        started: SwapStart { via: "direct".into(), id: format!("direct:{}", rec.terms.swap_id) },
                                    });
                                }
                                Err(message) => {
                                    swap_chart.send(SwapEvent::ExecuteError { reason: None, message });
                                }
                            }
                        }
                        None => {
                            swap_chart.send(SwapEvent::ExecuteError {
                                reason: None,
                                message: "No swap route selected.".into(),
                            });
                        }
                    }
                });
            }
            "publish-offer" => {
                if is_publishing {
                    return;
                }
                let Some(draft_clone) = od_pub.clone() else { return; };
                let effects = dispatch_act(SwapEvent::Publish);
                if !effects.iter().any(|e| matches!(e, SwapEffect::Publish { .. }))
                    || swap_chart.peek_snapshot().value != SwapState::Publishing
                {
                    return;
                }
                let svc = Arc::clone(&svc_act);
                spawn(async move {
                    let svc_run = Arc::clone(&svc);
                    let res = svc
                        .engine
                        .runtime_handle()
                        .spawn(async move {
                            publish_own_swap_offer(&svc_run, &draft_clone).await
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                    match res {
                        Ok(signed) => {
                            toast.set(Some(ToastNotice {
                                title: "Offer published".into(),
                                body: Some("Listed for 24 hours.".into()),
                                tone: "success",
                            }));
                            swap_chart.send(SwapEvent::PublishDone {
                                published: PublishedSwapOffer { nonce: signed.offer.nonce },
                            });
                        }
                        Err(message) => {
                            swap_chart.send(SwapEvent::PublishError { message });
                        }
                    }
                });
            }
            _ => {}
        }
    };

    let on_swap_action = use_wallet_action_dock(dock, Some(desired_dock.clone()), dispatch_swap_action);

    rsx! {
        div {
            class: "nav-child-panel",
            "data-aeon-scope": "swap",
            "data-aeon-state": "{state_attr}",

            if view == "form" {
                div { "data-aeon-part": "pair",
                    section { "data-aeon-part": "leg", aria_label: "You pay",
                        div { "data-aeon-part": "leg-head",
                            span { "data-aeon-part": "leg-label", "You pay" }
                            span {
                                "data-aeon-part": "held",
                                "data-aeon-state": if over_balance { "over" } else { "ok" },
                                "{held_label}"
                            }
                        }
                        div { "data-aeon-part": "leg-row",
                            input {
                                "data-aeon-part": "amount",
                                placeholder: if fiat_mode { format!("{}0.00", fiat_code.symbol()) } else { "0.00".to_string() },
                                aria_label: if fiat_mode {
                                    format!("Amount in {} to pay", fiat_code.iso())
                                } else {
                                    format!("Amount of {} to pay", from.code())
                                },
                                value: "{amount}",
                                oninput: move |e| {
                                    let val = e.value();
                                    {
                                        let mut w = draft.write();
                                        w.amount = val;
                                        w.quote_gen = w.quote_gen.wrapping_add(1);
                                        w.ranked_routes.clear();
                                    }
                                    swap_chart.send(SwapEvent::Reset);
                                },
                            }
                            NetworkPicker {
                                label: String::new(),
                                value: from.as_str().to_string(),
                                options: Some(coin_options(true)),
                                on_change: move |next: String| {
                                    if let Some(c) = parse_swap_asset(&next) {
                                        {
                                            let mut w = draft.write();
                                            if c == w.to {
                                                w.to = w.from;
                                            }
                                            w.from = c;
                                            w.quote_gen = w.quote_gen.wrapping_add(1);
                                            w.ranked_routes.clear();
                                        }
                                        swap_chart.send(SwapEvent::Reset);
                                    }
                                },
                            }
                        }
                        div { style: "display:flex;align-items:center;justify-content:space-between;gap:8px;",
                            span { "data-aeon-part": "fiat",
                                if fiat_mode && from_fiat_rate.is_none() {
                                    "{fiat_code.iso()} rate unavailable — switch to {from.code()}"
                                } else if let Some(ref sec) = pay_secondary {
                                    "≈ {sec}"
                                } else {
                                    " "
                                }
                            }
                            {
                                let fx_fiat_btn = fx_rates.clone();
                                rsx! {
                                    div { class: "send-currency-toggle", role: "group", aria_label: "Swap amount currency",
                                        button {
                                            r#type: "button",
                                            class: "send-currency-opt",
                                            "data-active": if fiat_mode { Some("") } else { None },
                                            aria_pressed: fiat_mode,
                                            onclick: move |_| { crate::sound::click();
                                                let changed = {
                                                    let mut w = draft.write();
                                                    if !w.fiat_mode {
                                                        if pay_units > 0 {
                                                            if let Some(v) = fx_fiat_btn.coin_fiat_value(from, pay_units as u64, fiat_code) {
                                                                let s = format!("{v:.2}");
                                                                w.amount = s.trim_end_matches('0').trim_end_matches('.').to_string();
                                                            }
                                                        }
                                                        w.fiat_mode = true;
                                                        w.quote_gen = w.quote_gen.wrapping_add(1);
                                                        w.ranked_routes.clear();
                                                        true
                                                    } else {
                                                        false
                                                    }
                                                };
                                                if changed {
                                                    swap_chart.send(SwapEvent::Reset);
                                                }
                                            },
                                            "{fiat_code.iso()}"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "send-currency-opt",
                                            "data-active": if !fiat_mode { Some("") } else { None },
                                            aria_pressed: !fiat_mode,
                                            onclick: move |_| { crate::sound::click();
                                                let changed = {
                                                    let mut w = draft.write();
                                                    if w.fiat_mode {
                                                        if pay_units > 0 {
                                                            w.amount = format_coin_units(from, pay_units);
                                                        }
                                                        w.fiat_mode = false;
                                                        w.quote_gen = w.quote_gen.wrapping_add(1);
                                                        w.ranked_routes.clear();
                                                        true
                                                    } else {
                                                        false
                                                    }
                                                };
                                                if changed {
                                                    swap_chart.send(SwapEvent::Reset);
                                                }
                                            },
                                            "{from.code()}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        "data-aeon-part": "flip",
                        aria_label: "Swap direction",
                        disabled: held_to == 0,
                        onclick: move |_| { crate::sound::click();
                            {
                                let mut w = draft.write();
                                let old_from = w.from;
                                w.from = w.to;
                                w.to = old_from;
                                w.amount.clear();
                                w.quote_gen = w.quote_gen.wrapping_add(1);
                                w.ranked_routes.clear();
                            }
                            swap_chart.send(SwapEvent::Reset);
                        },
                        SwapIcon { size: 18 }
                    }

                    section { "data-aeon-part": "leg", aria_label: "You receive",
                        div { "data-aeon-part": "leg-head",
                            span { "data-aeon-part": "leg-label", "You receive" }
                        }
                        div { "data-aeon-part": "leg-row",
                            output {
                                "data-aeon-part": "receive",
                                "data-aeon-state": if chosen_machine_route.is_some() { "quoted" } else { "empty" },
                                aria_live: "polite",
                                if let Some(ref r) = chosen_machine_route {
                                    {units_to_decimal(to, r.receive)}
                                } else {
                                    "0.00"
                                }
                            }
                            NetworkPicker {
                                label: String::new(),
                                value: to.as_str().to_string(),
                                options: Some(coin_options(false)),
                                on_change: move |next: String| {
                                    if let Some(c) = parse_swap_asset(&next) {
                                        {
                                            let mut w = draft.write();
                                            if c == w.from {
                                                w.from = w.to;
                                            }
                                            w.to = c;
                                            w.quote_gen = w.quote_gen.wrapping_add(1);
                                            w.ranked_routes.clear();
                                        }
                                        swap_chart.send(SwapEvent::Reset);
                                    }
                                },
                            }
                        }
                        span { "data-aeon-part": "fiat",
                            if let Some(ref f) = get_fiat { "≈ {f}" } else { " " }
                        }
                    }
                }

                if state == SwapState::Quoted {
                    if let Some(ref q) = ctx.quote {
                        if q.routes.len() > 1 {
                            ul { "data-aeon-part": "routes", role: "radiogroup", aria_label: "Route",
                                for (idx, r) in q.routes.iter().enumerate() {
                                    {let selected = idx == ctx.picked;
                                    rsx! {
                                        li { key: "{idx}",
                                            button {
                                                r#type: "button",
                                                class: "settings-row",
                                                role: "radio",
                                                aria_checked: selected,
                                                "data-aeon-state": if selected { "selected" } else { "idle" },
                                                "data-route": "{r.kind}",
                                                onclick: move |_| { crate::sound::click(); swap_chart.send(SwapEvent::Pick { index: idx }) },
                                                SwapRouteBadge { kind: r.kind.clone() }
                                                div { class: "settings-row-copy",
                                                    strong { "{r.label}" }
                                                    span { class: "settings-row-desc",
                                                        if r.kind == "direct" { "Wallet to wallet · 0.33% fee" } else { "Fixed rate · custodial" }
                                                    }
                                                }
                                                span { class: "mono", {format!("{} {}", units_to_decimal(to, r.receive), to.code())} }
                                            }
                                        }
                                    }}
                                }
                            }
                        } else if let Some(ref r) = chosen_machine_route {
                            p { "data-aeon-part": "rate",
                                {format!("{} · via {}", rate_text(from, to, pay_units, r.receive), r.label)}
                            }
                        }
                    }
                }

                if state == SwapState::Refused {
                    if let Some(ref refu) = ctx.refusal {
                        {let msg = match refu {
                            SwapRefusal::BadRequest { detail } | SwapRefusal::Failed { detail } => detail.clone(),
                            SwapRefusal::NoRoute { detail } => detail
                                .clone()
                                .unwrap_or_else(|| "No route available for this amount.".into()),
                        };
                        rsx! {
                            status_banner::Root { tone: status_banner::StatusTone::Warning, status: Some("refused".into()),
                                status_banner::Copy {
                                    status_banner::Body {
                                        "{msg}"
                                        if offer_draft.is_some() {
                                            " You can publish this amount as an offer for another wallet to take."
                                        }
                                    }
                                }
                            }
                        }}
                    }
                }

                if dock.is_none() {
                    WalletActionBarInline {
                        spec: desired_dock.clone(),
                        on_action: on_swap_action,
                    }
                }
            }

            if view == "review" {
                if let Some(ref r) = chosen_machine_route {
                    {let is_direct = r.kind == "direct";
                    let fee_units = chosen_ranked.as_ref().map_or(0, RankedSwapRoute::fee);
                    rsx! {
                        section { "data-aeon-part": "review", aria_label: "Confirm swap",
                            SwapSummary {
                                pay: SwapSummaryLeg { asset: from.as_str().into(), amount: units_to_decimal(from, pay_units), caption: "You pay".into() },
                                receive: SwapSummaryLeg { asset: to.as_str().into(), amount: units_to_decimal(to, r.receive), caption: "You receive".into() },
                            }
                            dl { class: "wallet-details",
                                div { class: "wallet-detail",
                                    span { "Rate" }
                                    span { class: "wallet-detail-value",
                                        if is_direct {
                                            {format!("{}, signed by the maker", rate_text(from, to, pay_units, r.receive))}
                                        } else {
                                            {format!("{}, fixed for about a minute", rate_text(from, to, pay_units, r.receive))}
                                        }
                                    }
                                }
                                div { class: "wallet-detail",
                                    span { "Through" }
                                    span { class: "wallet-detail-value",
                                        if is_direct { "{r.label}" } else { "Exolix. If it cannot finish, it refunds this wallet." }
                                    }
                                }
                                if is_direct {
                                    div { class: "wallet-detail",
                                        span { "Fee" }
                                        span { class: "wallet-detail-value",
                                            if fee_units > 0 {
                                                {format!("0.33% success-only fee ({fee_units} units)")}
                                            } else {
                                                "None on a swap this small"
                                            }
                                        }
                                    }
                                    div { class: "wallet-detail",
                                        span { "Timing" }
                                        span { class: "wallet-detail-value",
                                            {format!("Maker has {}h to lock ({}h lock); your lock stands {}h.", MAKER_FUND_WITHIN_S / 3600, MAKER_LOCK_S / 3600, TAKER_LOCK_S / 3600)}
                                        }
                                    }
                                    if let Some(RankedSwapRoute::Direct { offer, .. }) = chosen_ranked.as_ref() {
                                        div { class: "wallet-detail",
                                            span { "Maker record" }
                                            span { class: "wallet-detail-value",
                                                {format_maker_track_detail(d.maker_records.get(&offer.offer.maker.to_ascii_lowercase()))}
                                            }
                                        }
                                    }
                                }
                            }
                            if is_direct {
                                status_banner::Root { tone: status_banner::StatusTone::Info, status: Some("trustless".into()),
                                    status_banner::Copy {
                                        status_banner::Title { "Both sides complete, or both are refunded" }
                                        status_banner::Body { "Coins are locked on their own chains, never held by anyone." }
                                    }
                                }
                            } else {
                                status_banner::Root { tone: status_banner::StatusTone::Warning, status: Some("custodial".into()),
                                    status_banner::Copy {
                                        status_banner::Title { "Exolix holds your coins while it swaps" }
                                        status_banner::Body { "From your deposit until its payout to this wallet. Your deposit's network fee is paid on top." }
                                    }
                                }
                            }
                            if dock.is_none() {
                                WalletActionBarInline {
                                    spec: desired_dock.clone(),
                                    on_action: on_swap_action,
                                }
                            }
                        }
                    }}
                }
            }

            if view == "offer" {
                if let Some(ref od) = ctx.draft {
                    {let publishing = state == SwapState::Publishing;
                    let allow_parts = od.min_want < od.want;
                    let can_split = od.part_want < od.want;
                    rsx! {
                        section { "data-aeon-part": "review", aria_label: "Publish swap offer",
                            SwapSummary {
                                pay: SwapSummaryLeg { asset: od.give.clone(), amount: units_to_decimal(from, od.pay), caption: "You give".into() },
                                receive: SwapSummaryLeg { asset: od.get.clone(), amount: units_to_decimal(to, od.want), caption: "You ask".into() },
                            }
                            dl { class: "wallet-details",
                                div { class: "wallet-detail",
                                    span { "Rate" }
                                    span { class: "wallet-detail-value", {format!("{}, market rate", rate_text(from, to, od.pay, od.want))} }
                                }
                                div { class: "wallet-detail",
                                    span { "Listed" }
                                    span { class: "wallet-detail-value",
                                        if allow_parts {
                                            {format!("For 24 hours, in parts of at least {} {}", units_to_decimal(to, od.min_want), to.code())}
                                        } else {
                                            "For 24 hours, whole. Cancel any time from Offers."
                                        }
                                    }
                                }
                            }
                            if can_split {
                                button {
                                    r#type: "button",
                                    class: "settings-row",
                                    disabled: publishing,
                                    onclick: move |_| { crate::sound::click(); swap_chart.send(SwapEvent::Parts { allow: !allow_parts }) },
                                    div { class: "settings-row-copy",
                                        strong { "Let takers fill part of it" }
                                        span { class: "settings-row-desc", if allow_parts { "Enabled" } else { "Whole offer only" } }
                                    }
                                }
                            }
                            status_banner::Root { tone: status_banner::StatusTone::Info, status: Some("offer".into()),
                                status_banner::Copy {
                                    status_banner::Title { "Publishing moves no coins" }
                                    status_banner::Body { "It signs your price for other wallets to see. Nothing leaves this wallet until a taker settles with you." }
                                }
                            }
                            if let Some(ref f) = ctx.failure {
                                p { class: "wallet-sync-note is-error", "{f.message}" }
                            }
                            if dock.is_none() {
                                WalletActionBarInline {
                                    spec: desired_dock.clone(),
                                    on_action: on_swap_action,
                                }
                            }
                        }
                    }}
                }
            }

            if view == "result" {
                if state == SwapState::Published {
                    status_banner::Root { tone: status_banner::StatusTone::Success, status: Some("published".into()),
                        status_banner::Copy {
                            status_banner::Title { "Offer published" }
                            status_banner::Body { "Listed for 24 hours. Nothing has left this wallet." }
                        }
                    }
                    if dock.is_none() {
                        WalletActionBarInline {
                            spec: desired_dock.clone(),
                            on_action: on_swap_action,
                        }
                    }
                } else {
                    {let is_done = state == SwapState::Done;
                    let body = if is_done {
                        ctx.started
                            .as_ref()
                            .map(|s| format!("Started via {} ({}). Progress shows below.", s.via, s.id))
                            .unwrap_or_else(|| "Progress shows below.".into())
                    } else {
                        ctx.failure
                            .as_ref()
                            .map(|f| f.message.clone())
                            .unwrap_or_else(|| "Swap could not be started.".into())
                    };
                    rsx! {
                        status_banner::Root {
                            tone: if is_done { status_banner::StatusTone::Success } else { status_banner::StatusTone::Danger },
                            status: Some(if is_done { "done" } else { "failed" }.into()),
                            status_banner::Copy {
                                status_banner::Title { if is_done { "Swap started" } else { "Swap not started" } }
                                status_banner::Body { "{body}" }
                            }
                        }
                        if dock.is_none() {
                            WalletActionBarInline {
                                spec: desired_dock.clone(),
                                on_action: on_swap_action,
                            }
                        }
                    }}
                }
            }

            if view != "review" && view != "offer" && !recent_views.is_empty() {
                section { "data-aeon-part": "history", aria_label: "Recent swaps",
                    span { "data-aeon-part": "leg-label", "Recent swaps" }
                    ul { class: "settings-list",
                        for rec in recent_views.iter().take(5) {
                            {let rec_id = rec.id.clone();
                            let tone = rec.tone.to_string();
                            let status_lbl = rec.status.clone();
                            let title = rec.title.clone();
                            rsx! {
                                li { key: "{rec.id}",
                                    button {
                                        r#type: "button",
                                        class: "settings-row",
                                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::SwapDetail(rec_id.clone()))) },
                                        SwapPairMark { from: rec.from.as_str().to_string(), to: rec.to.as_str().to_string(), size: 22 }
                                        div { class: "settings-row-copy",
                                            strong { "{title}" }
                                            span { class: "settings-row-desc", "{status_lbl}" }
                                        }
                                        SwapStatusPill { tone }
                                    }
                                }
                            }}
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SwapOffersPanel (`src/components/SwapOffersPanel.tsx` wired to `SwapOffersMachine`)
// ---------------------------------------------------------------------------

/// Direct swap offer row for `SwapOffersPanel` (kept for SSR parity & static previews).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapOfferView {
    pub id: String,
    pub from_asset: String,
    pub to_asset: String,
    pub pay_amount: String,
    pub receive_amount: String,
    pub maker_label: String,
}

/// 1:1 port of `src/components/SwapOffersPanel.tsx` wired to `handcash_machines::swap_offers::SwapOffersMachine`.
#[component]
pub fn SwapOffersPanel(
    #[props(default)] offers: Vec<SwapOfferView>,
    #[props(default)] on_done: Option<EventHandler<()>>,
) -> Element {
    let services = try_use_context::<Arc<AppServices>>();
    let self_key = services
        .as_ref()
        .and_then(|s| s.current_session_summary())
        .map(|s| s.identity_key.to_ascii_lowercase());
    let chart = use_aeon_machine_with::<SwapOffersMachine>(SwapOffersInput {
        self_key: self_key.clone(),
        key: "swap-offers".into(),
    });
    let track_chart = use_aeon_machine::<MakerTrackRecordMachine>();
    let signed_offers_ref = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Vec::<SignedSwapOffer>::new())));
    let signed_offers_write = signed_offers_ref.clone();
    let offer_maker_records_ref = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(HashMap::<String, MakerTrackRecord>::new())));
    let offer_maker_records_write = offer_maker_records_ref.clone();

    // Load live offer book from BRC-CLOUD when mounted with AppServices and no static preview offers.
    if offers.is_empty() {
        if let Some(svc_opt) = services.clone().filter(|s| s.lab_enabled(LabFeature::P2pAtomicSwaps)) {
            let signed_offers_write = signed_offers_write.clone();
            let offer_maker_records_write = offer_maker_records_write.clone();
            use_future(move || {
                let svc = Arc::clone(&svc_opt);
                let signed_offers_write = signed_offers_write.clone();
                let offer_maker_records_write = offer_maker_records_write.clone();
                async move {
                    let now = now_ms();
                    let own_takes = own_taken_of(&svc);
                    let svc_rec = Arc::clone(&svc);
                    let res = svc
                        .engine
                        .runtime_handle()
                        .spawn(async move {
                            let page = browse_swap_offer_book(None, None, now).await?;
                            let makers: Vec<String> = page.offers.iter().map(|o| o.offer.maker.clone()).collect();
                            let (records, degraded) = crate::maker_track_record::load_verified_maker_track_records(&svc_rec, &makers).await;
                            Ok::<_, String>((page, makers, records, degraded))
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                    match res {
                        Ok((mut page, makers, records, degraded)) => {
                            track_chart.send(MakerTrackRecordEvent::Load { makers });
                            let summaries: BTreeMap<String, MakerTrackRecordSummary> = records
                                .iter()
                                .map(|(k, r)| {
                                    (
                                        k.clone(),
                                        MakerTrackRecordSummary {
                                            maker: r.maker.clone(),
                                            fills: r.fills,
                                            misses: r.misses,
                                            declines: r.declines,
                                            refunded: r.refunded,
                                            distinct_takers: r.distinct_takers,
                                            fill_time_median_sec: r.fill_time_median_sec,
                                            fill_time_p90_sec: r.fill_time_p90_sec,
                                            settle_time_median_sec: r.settle_time_median_sec,
                                            settle_time_p90_sec: r.settle_time_p90_sec,
                                            suppression_detected: r.suppression_detected,
                                            settled_evidence: r.evidence_class == "settled",
                                            compact_label: format_maker_track_compact(Some(r)),
                                            warning: if r.suppression_detected {
                                                Some("Unreported misses detected".into())
                                            } else {
                                                None
                                            },
                                        },
                                    )
                                })
                                .collect();
                            offer_maker_records_write.borrow_mut().extend(records);
                            track_chart.send(MakerTrackRecordEvent::LoadDone {
                                records: summaries,
                                degraded,
                            });
                            for (nonce, taken) in own_takes {
                                let entry = page.filled.entry(nonce).or_insert(0);
                                if taken > *entry {
                                    *entry = taken;
                                }
                            }
                            *signed_offers_write.borrow_mut() = page.offers.clone();
                            let mut mapped_offers = Vec::new();
                            for s in page.offers {
                                let (Some(g), Some(t)) = (
                                    parse_swap_asset(&s.offer.give),
                                    parse_swap_asset(&s.offer.get),
                                ) else {
                                    continue;
                                };
                                let (Ok(pg), Ok(pt), Ok(min_g), Ok(max_g)) = (
                                    s.offer.price.give.parse::<u128>(),
                                    s.offer.price.get.parse::<u128>(),
                                    s.offer.min_get.parse::<u128>(),
                                    s.offer.max_get.parse::<u128>(),
                                ) else {
                                    continue;
                                };
                                mapped_offers.push(MachineSignedOffer {
                                    v: s.offer.v,
                                    maker: s.offer.maker,
                                    give: coin_to_machine_asset(g),
                                    get: coin_to_machine_asset(t),
                                    price_give: pg,
                                    price_get: pt,
                                    min_get: min_g,
                                    max_get: max_g,
                                    created_at: s.offer.created_at.max(0) as u64,
                                    expires_at: s.offer.expires_at.max(0) as u64,
                                    nonce: s.offer.nonce,
                                    sig: s.sig,
                                });
                            }
                            let filled: BTreeMap<String, u128> = page.filled.into_iter().collect();
                            chart.send(SwapOffersEvent::CacheUpdate {
                                cache: "swap-offers".into(),
                                key: "swap-offers".into(),
                                view: CacheView {
                                    state: CacheState::Ready,
                                    data: Some(MachineOfferBookPage {
                                        id: now.max(1) as u64,
                                        offers: mapped_offers,
                                        filled,
                                    }),
                                    error: None,
                                    loaded_at: Some(now.max(1) as u64),
                                },
                            });
                        }
                        Err(err) => {
                            chart.send(SwapOffersEvent::CacheUpdate {
                                cache: "swap-offers".into(),
                                key: "swap-offers".into(),
                                view: CacheView {
                                    state: CacheState::Failed,
                                    data: None,
                                    error: Some(err),
                                    loaded_at: None,
                                },
                            });
                        }
                    }
                }
            });
        }
    }

    let st = chart.state();
    let ctx = chart.context();
    let state_attr = chart.state_attr();
    let dock = WalletActionDock::try_use();
    let reviewed_offer = if matches!(st, SwapOffersState::Reviewing | SwapOffersState::Taking) {
        ctx.reviewed().cloned()
    } else {
        None
    };
    let reviewed_pay_u = reviewed_offer.as_ref().map(|offer| {
        let filled = ctx.filled.get(&offer.nonce).copied().unwrap_or(0);
        let room = offer.max_get.saturating_sub(filled);
        ctx.pay.unwrap_or(room)
    });
    let offer_dock_spec = reviewed_offer.as_ref().map(|_| {
        let taking = st == SwapOffersState::Taking;
        DockSpec {
            aria_label: "Confirm swap offer",
            secondary: Some(
                DockActionSpec::new("back", "Back", ActionTone::Secondary, ActionIcon::Back)
                    .disabled(taking),
            ),
            primary: DockActionSpec::new(
                "confirm-take",
                if taking { "Taking…" } else { "Confirm swap" },
                ActionTone::Primary,
                ActionIcon::Check,
            )
            .short_label(if taking { "Taking…" } else { "Confirm" })
            .disabled(taking),
        }
    });
    let dispatch_offer_action = {
        let svc_take = services.clone();
        let offer_opt = reviewed_offer.clone();
        let signed_offers_read = signed_offers_ref.clone();
        move |action_id: &'static str| match action_id {
            "back" => {
                if st != SwapOffersState::Taking {
                    chart.send(SwapOffersEvent::Back);
                }
            }
            "confirm-take" => {
                if st == SwapOffersState::Taking {
                    return;
                }
                let (Some(ref offer), Some(pay_u)) = (offer_opt.as_ref(), reviewed_pay_u) else {
                    return;
                };
                chart.send(SwapOffersEvent::Confirm { now_ms: now_ms().max(0) as u64 });
                let Some(ref svc) = svc_take else {
                    if let Some(cb) = on_done {
                        cb.call(());
                    }
                    return;
                };
                let Some(signed) = signed_offers_read
                    .borrow()
                    .iter()
                    .find(|o| o.offer.nonce == offer.nonce)
                    .cloned()
                else {
                    chart.send(SwapOffersEvent::TakeError {
                        error: "Offer no longer available.".into(),
                    });
                    return;
                };
                let svc_run = Arc::clone(svc);
                spawn(async move {
                    let res = svc_run
                        .engine
                        .runtime_handle()
                        .spawn({
                            let s = Arc::clone(&svc_run);
                            async move { take_swap_offer(&s, signed, pay_u, None).await }
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                    match res {
                        Ok(_) => {
                            chart.send(SwapOffersEvent::TakeDone);
                            if let Some(mut d) = dock {
                                d.clear();
                            }
                            if let Some(cb) = on_done {
                                cb.call(());
                            }
                        }
                        Err(error) => {
                            chart.send(SwapOffersEvent::TakeError { error });
                        }
                    }
                });
            }
            _ => {}
        }
    };
    let on_offer_action = use_wallet_action_dock(dock, offer_dock_spec.clone(), dispatch_offer_action);

    if let Some(offer) = reviewed_offer {
        {
            let from_coin = machine_asset_to_coin(offer.get);
            let to_coin = machine_asset_to_coin(offer.give);
            let filled = ctx.filled.get(&offer.nonce).copied().unwrap_or(0);
            let room = offer.max_get.saturating_sub(filled);
            let pay_u = reviewed_pay_u.unwrap_or(room);
            let recv_opt = handcash_machines::swap_offers::fill_offer(&offer, pay_u, filled);
            let recv_u = recv_opt.unwrap_or(0);
            let can_partial = offer.min_get < offer.max_get;
            return rsx! {
                section {
                    class: "nav-child-panel",
                    "data-aeon-scope": "swap-offers",
                    "data-aeon-state": "{state_attr}",
                    SwapSummary {
                        pay: SwapSummaryLeg { asset: from_coin.as_str().into(), amount: units_to_decimal(from_coin, pay_u), caption: "You pay".into() },
                        receive: SwapSummaryLeg { asset: to_coin.as_str().into(), amount: units_to_decimal(to_coin, recv_u), caption: "You get".into() },
                    }
                    if can_partial {
                        div { class: "form-field",
                            label { class: "field-label", {format!("Amount to fill ({} – {} {})", units_to_decimal(from_coin, offer.min_get), units_to_decimal(from_coin, room), from_coin.code())} }
                            input {
                                class: "field-input",
                                r#type: "text",
                                value: "{units_to_decimal(from_coin, pay_u)}",
                                oninput: move |ev| {
                                    let parsed = crate::swap_service::decimal_to_units(from_coin, ev.value().trim());
                                    chart.send(SwapOffersEvent::Amount { pay: parsed });
                                },
                            }
                        }
                    }
                    if let Some(ref err) = ctx.failure {
                        status_banner::Root { tone: status_banner::StatusTone::Danger, status: Some("error".to_string()),
                            status_banner::Copy {
                                status_banner::Title { "Could not confirm swap" }
                                status_banner::Body { "{err}" }
                            }
                        }
                    }
                    status_banner::Root { tone: status_banner::StatusTone::Info, status: Some("trustless".to_string()),
                        status_banner::Copy {
                            status_banner::Title { "Both sides complete, or both are refunded" }
                            status_banner::Body {
                                {
                                    let _track_state = track_chart.state();
                                    format_maker_track_detail(offer_maker_records_ref.borrow().get(&offer.maker.to_ascii_lowercase()))
                                }
                                " Coins are locked on their own chains, never held by anyone."
                            }
                        }
                    }
                    if dock.is_none() {
                        if let Some(spec) = offer_dock_spec {
                            WalletActionBarInline {
                                spec,
                                on_action: on_offer_action,
                            }
                        }
                    }
                }
            };
        }
    }

    let live_offers = ctx.offers.clone();
    let show_static = !offers.is_empty();

    rsx! {
        section {
            class: "nav-child-panel",
            "data-aeon-scope": "swap-offers",
            "data-aeon-state": "{state_attr}",
            if show_static {
                ul { class: "settings-list",
                    for offer in offers {
                        li { key: "{offer.id}",
                            div { class: "settings-row",
                                SwapPairMark { from: offer.from_asset.clone(), to: offer.to_asset.clone(), size: 22 }
                                div { class: "settings-row-copy",
                                    strong { "{offer.pay_amount} {swap_asset_ticker(&offer.from_asset)} → {offer.receive_amount} {swap_asset_ticker(&offer.to_asset)}" }
                                    span { class: "settings-row-desc", "{offer.maker_label}" }
                                }
                            }
                        }
                    }
                }
            } else if live_offers.is_empty() {
                EmptyState {
                    icon: rsx! { SwapIcon { size: 28 } },
                    title: (if st == SwapOffersState::Loading { "Loading swap offers…" } else { "No direct swap offers" }).to_string(),
                    body: Some(if let Some(ref err) = ctx.failure {
                        err.clone()
                    } else {
                        "No open peer offers match right now.".to_string()
                    }),
                }
            } else {
                ul { class: "settings-list",
                    for offer in live_offers {
                        {let from_coin = machine_asset_to_coin(offer.get);
                        let to_coin = machine_asset_to_coin(offer.give);
                        let is_own = self_key
                            .as_deref()
                            .map(|me| offer.maker.eq_ignore_ascii_case(me))
                            .unwrap_or(false);
                        let filled = ctx.filled.get(&offer.nonce).copied().unwrap_or(0);
                        let max_pay = offer.max_get.saturating_sub(filled);
                        let recv = handcash_machines::swap_offers::fill_offer(&offer, max_pay, filled).unwrap_or(0);
                        let nonce_take = offer.nonce.clone();
                        let nonce_cancel = offer.nonce.clone();
                        let svc_cancel = services.clone();
                        rsx! {
                            li { key: "{offer.nonce}",
                                div { class: "settings-row",
                                    SwapPairMark { from: from_coin.as_str().to_string(), to: to_coin.as_str().to_string(), size: 22 }
                                    div { class: "settings-row-copy",
                                        strong { {format!("{} {} → {} {}", units_to_decimal(from_coin, max_pay), from_coin.code(), units_to_decimal(to_coin, recv), to_coin.code())} }
                                        span { class: "settings-row-desc",
                                            if is_own {
                                                "Your standing offer"
                                            } else {
                                                {
                                                    let _track_state = track_chart.state();
                                                    format_maker_track_compact(offer_maker_records_ref.borrow().get(&offer.maker.to_ascii_lowercase()))
                                                }
                                            }
                                        }
                                    }
                                    if is_own {
                                        button::Root {
                                            variant: button::ButtonVariant::Ghost,
                                            class: "btn btn-ghost",
                                            disabled: st == SwapOffersState::Cancelling,
                                            onclick: move |_| { crate::sound::click();
                                                let nonce = nonce_cancel.clone();
                                                chart.send(SwapOffersEvent::Cancel { nonce: nonce.clone() });
                                                if let Some(ref svc) = svc_cancel {
                                                    let svc = Arc::clone(svc);
                                                    spawn(async move {
                                                        let svc_run = Arc::clone(&svc);
                                                        let res = svc
                                                            .engine
                                                            .runtime_handle()
                                                            .spawn(async move { cancel_own_swap_offer(&svc_run, &nonce).await })
                                                            .await
                                                            .unwrap_or_else(|e| Err(e.to_string()));
                                                        match res {
                                                            Ok(()) => chart.send(SwapOffersEvent::CancelDone),
                                                            Err(error) => chart.send(SwapOffersEvent::CancelError { error }),
                                                        }
                                                    });
                                                }
                                            },
                                            button::Label { "Cancel" }
                                        }
                                    } else {
                                        button::Root {
                                            variant: button::ButtonVariant::Solid,
                                            class: "btn btn-primary",
                                            onclick: move |_| chart.send(SwapOffersEvent::Review {
                                                nonce: nonce_take.clone(),
                                                now_ms: now_ms().max(0) as u64,
                                            }),
                                            button::Label { "Take" }
                                        }
                                    }
                                }
                            }
                        }}
                    }
                }
            }
        }
    }
}

/// Direct swap detail view model for `SwapDetailPanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapDetailView {
    pub id: String,
    pub title: String,
    pub route: String,
    pub tone: String,
    pub status: String,
    pub created_label: String,
    pub from_asset: String,
    pub to_asset: String,
    pub pay_amount: String,
    pub receive_amount: String,
    pub steps: Vec<(String, String, String, Option<String>)>,
}

impl SwapDetailView {
    pub fn from_swap_view(v: &SwapView) -> Self {
        let mut steps: Vec<(String, String, String, Option<String>)> = v
            .legs
            .iter()
            .map(|l| (l.role.into(), l.label.into(), "done".into(), Some(l.txid.clone())))
            .collect();
        if let Some((coin, have, need)) = v.confirming {
            steps.push((
                "confirming".into(),
                format!("Confirming {} lock ({have}/{need})", coin.code()),
                "active".into(),
                None,
            ));
        }
        if steps.is_empty() {
            steps.push((
                "status".into(),
                v.status.clone(),
                if v.tone == "done" { "done" } else if v.tone == "stopped" { "failed" } else { "active" }.into(),
                None,
            ));
        }
        Self {
            id: v.id.clone(),
            title: v.title.clone(),
            route: v.route.into(),
            tone: v.tone.into(),
            status: v.status.clone(),
            created_label: format!("Swap #{}", &v.id[..v.id.len().min(16)]),
            from_asset: v.from.as_str().into(),
            to_asset: v.to.as_str().into(),
            pay_amount: units_to_decimal(v.from, v.pay),
            receive_amount: units_to_decimal(v.to, v.receive),
            steps,
        }
    }

    pub fn from_record(rec: &SwapRecord) -> Self {
        let from_c = parse_swap_asset(&rec.from).unwrap_or(MarketCoin::Bsv);
        let to_c = parse_swap_asset(&rec.to).unwrap_or(MarketCoin::Ltc);
        let pay_u = rec.pay.parse::<u128>().unwrap_or(0);
        let recv_u = rec.receive.parse::<u128>().unwrap_or(0);
        let tone = swap_record_tone(&rec.status, &rec.stage).to_string();
        let status = swap_record_status_label(&rec.status, &rec.stage).to_string();
        let mut steps = vec![
            (
                "created".into(),
                "Swap created".into(),
                "done".into(),
                None,
            ),
            (
                "deposit".into(),
                format!("Deposit {}", from_c.code()),
                if rec.txid.is_some() { "done" } else { "active" }.into(),
                rec.txid.clone(),
            ),
            (
                "payout".into(),
                format!("Receive {}", to_c.code()),
                if tone == "done" { "done" } else { "pending" }.into(),
                rec.payout_txid.clone(),
            ),
        ];
        if let Some(ref err) = rec.error {
            steps.push(("error".into(), err.clone(), "failed".into(), None));
        }
        Self {
            id: rec.id.clone(),
            title: format!("{} → {}", from_c.code(), to_c.code()),
            route: rec.via.clone(),
            tone,
            status,
            created_label: format!("Swap #{}", &rec.id[..rec.id.len().min(12)]),
            from_asset: rec.from.clone(),
            to_asset: rec.to.clone(),
            pay_amount: units_to_decimal(from_c, pay_u),
            receive_amount: units_to_decimal(to_c, recv_u),
            steps,
        }
    }
}

/// 1:1 port of `src/components/SwapDetailPanel.tsx`.
#[component]
pub fn SwapDetailPanel(
    #[props(default)] view: Option<SwapDetailView>,
    #[props(default)] on_swap_again: Option<EventHandler<()>>,
) -> Element {
    let Some(v) = view else {
        return rsx! {
            div { class: "nav-child-panel", "data-aeon-scope": "swap-detail", "data-aeon-state": "missing",
                EmptyState {
                    icon: rsx! { SwapIcon { size: 28 } },
                    title: "Swap not found".to_string(),
                    body: Some("This swap is not recorded on this device.".to_string()),
                }
            }
        };
    };
    let route_label = if v.route == "direct" { "Wallet to wallet" } else { "Exolix" };
    let swap_identity = try_use_context::<std::sync::Arc<crate::state::AppServices>>()
        .as_deref()
        .and_then(crate::ui_helpers::resolve_connect_identity);
    let swap_pending = matches!(v.tone.as_str(), "pending" | "active" | "progress" | "sending");
    let swap_failed = v.tone == "failed";
    rsx! {
        div {
            class: "nav-child-panel payment-details",
            "data-aeon-scope": "swap-detail",
            "data-aeon-state": "{v.tone}",
            "data-route": "{v.route}",
            div { class: "payment-details-hero",
                div { class: "history-icon-wrap",
                    SwapPairMark { from: v.from_asset.clone(), to: v.to_asset.clone(), size: 22 }
                    if swap_pending {
                        span {
                            class: "history-pending-mark",
                            aria_live: "polite",
                            aria_label: "In progress",
                            title: "In progress",
                            crate::ui::primitives::LoadingSpinner { size: "sm" }
                        }
                    }
                    if swap_failed {
                        crate::ui::activity::HistoryActionMarkBadge { mark: "failed".to_string() }
                    }
                }
                div { class: "payment-details-copy",
                    div { class: "payment-details-title-row",
                        strong { class: "payment-details-title", "{v.title}" }
                        SwapStatusPill { tone: v.tone.clone() }
                    }
                    p { class: "history-when", "{v.created_label}" }
                }
            }
            div { class: "app-details-section",
                SwapSummary {
                    pay: SwapSummaryLeg { asset: v.from_asset.clone(), amount: v.pay_amount.clone(), caption: "You pay".into() },
                    receive: SwapSummaryLeg { asset: v.to_asset.clone(), amount: v.receive_amount.clone(), caption: "You get".into() },
                }
            }
            if !v.steps.is_empty() {
                ol { class: "app-details-section", "data-aeon-scope": "swap-steps",
                    for (key, label, st, tx) in v.steps.iter() {
                        li { key: "{key}", "data-aeon-state": "{st}",
                            span { "data-aeon-part": "marker", aria_hidden: "true",
                                if st == "done" {
                                    CheckIcon { size: 14 }
                                } else {
                                    CoinGlyphIcon { size: 16 }
                                }
                            }
                            span { "data-aeon-part": "label", "{label}" }
                            if let Some(txid) = tx {
                                {
                                    let short = if txid.len() > 12 {
                                        format!("{}…{}", &txid[..6], &txid[txid.len() - 4..])
                                    } else {
                                        txid.clone()
                                    };
                                    rsx! {
                                        span { class: "payment-details-woc mono", title: "{txid}", "{short}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "app-details-section",
                dl { class: "wallet-details",
                    div { class: "wallet-detail",
                        span { "Status" }
                        span { class: "wallet-detail-value", "{v.status}" }
                    }
                    div { class: "wallet-detail",
                        span { "Route" }
                        span { class: "wallet-detail-value", "data-aeon-part": "route",
                            SwapRouteBadge { kind: v.route.clone() }
                            "{route_label}"
                        }
                    }
                    if let Some(ref id_info) = swap_identity {
                        div { class: "wallet-detail",
                            span { "Identity" }
                            span { class: "wallet-detail-value",
                                span { class: "payment-details-identity-inline",
                                    span { "{id_info.shared_name}" }
                                    if let Some(ref h) = id_info.shared_handle {
                                        span { class: "connect-identity-key", "{h}" }
                                    }
                                    span {
                                        class: "mono connect-identity-key",
                                        title: "{id_info.shared_key}",
                                        "{crate::state::truncate_mid(&id_info.shared_key, 10)}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            button::Root {
                variant: button::ButtonVariant::Ghost,
                class: "btn btn-ghost",
                onclick: move |_| { crate::sound::click();
                    if let Some(cb) = on_swap_again { cb.call(()); }
                },
                button::Label { "Swap again" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_helpers_and_deposit_count_match_ts() {
        assert_eq!(swap_asset_ticker("bsv"), "BSV");
        assert_eq!(swap_asset_ticker("ltc"), "LTC");
        assert_eq!(swap_asset_ticker("doge"), "DOGE");
        assert_eq!(swap_asset_ticker("arc-usd"), "USDC");
        assert_eq!(swap_tone_label("done"), "Swapped");
        assert_eq!(swap_tone_label("moving"), "In progress");
        assert_eq!(deposit_short_count("movable", 6, 6), None);
        assert_eq!(deposit_short_count("confirming", 3, 6), Some("3/6".to_string()));
        assert_eq!(network_options_for(AcceptedCoins::Bitcoin).len(), 1);
        assert_eq!(network_options_for(AcceptedCoins::All).len(), 6);
        assert!(network_options_for(AcceptedCoins::All).iter().all(|o| !o.disabled));
    }
}
