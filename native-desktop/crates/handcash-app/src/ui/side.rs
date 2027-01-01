// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of `src/components/DashboardSideColumn.tsx`, `src/components/WhatIsBsvPanel.tsx`,
//! and `src/components/TickerCoinSelector.tsx`.

use crate::coin_market::{format_pct, sparkline_svg_path, ChartRange};
use crate::icons::{BsvLogoMark, CheckIcon, ExpandMoreIcon, TickerCoinMark};
use crate::machines::{DisplayCurrency, FiatCode, MarketCoin, NavChild, NavSection, ToastNotice};
use crate::state::{
    format_bsv, format_coin_short, format_fiat_value, AcceptedCoins, FxRates, HeldCoins,
    WalletSnapshot,
};
use crate::ui::activity::ActivityFeed;
use aeon_dioxus::use_aeon_machine_with;
use dioxus::prelude::*;
use handcash_machines::ticker::{TickerEvent, TickerInput, TickerMachine, TickerState};

fn clamp_toast_text(raw: &str, max_chars: usize) -> String {
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        match chars.next() {
            Some(c) => out.push(c),
            None => return compact,
        }
    }
    if chars.next().is_some() {
        if let Some(pos) = out.rfind(' ') {
            if pos > max_chars / 2 {
                out.truncate(pos);
            }
        }
        out.push('…');
    }
    out
}

fn coin_about_copy(coin: MarketCoin) -> (&'static str, &'static str) {
    match coin {
        MarketCoin::Bsv => (
            "What is BSV?",
            "Bitcoin SV restores the original Bitcoin protocol for instant peer-to-peer electronic cash and on-chain data at scale.",
        ),
        MarketCoin::Ltc => (
            "What is LTC?",
            "Litecoin is a peer-to-peer cryptocurrency with fast 2.5-minute block confirmation times and low transaction fees.",
        ),
        MarketCoin::Bch => (
            "What is BCH?",
            "Bitcoin Cash scales on-chain block capacity for fast, low-fee peer-to-peer payments worldwide.",
        ),
        MarketCoin::Btc => (
            "What is BTC?",
            "Bitcoin is a decentralized digital currency secured by proof-of-work consensus.",
        ),
        MarketCoin::Doge => (
            "What is DOGE?",
            "Dogecoin is an open-source peer-to-peer digital currency featuring fast blocks and low fees.",
        ),
        MarketCoin::ArcUsd => (
            "What is USDC?",
            "USD Coin (Arc) is a digital dollar token redeemable 1:1 for US dollars.",
        ),
        MarketCoin::Sol => (
            "What is Solana?",
            "Solana is a high-throughput blockchain for native SOL and SPL tokens, accessed directly via JSON-RPC.",
        ),
    }
}

/// 1:1 port of `src/components/DashboardSideColumn.tsx`.
#[component]
pub fn DashboardSideColumn(
    snap: WalletSnapshot,
    active_coin: Signal<MarketCoin>,
    #[props(default = AcceptedCoins::All)] accepted_coins: AcceptedCoins,
    currency: DisplayCurrency,
    fiat_code: FiatCode,
    fx_rates: FxRates,
    nav_section: Signal<NavSection>,
    nav_child: Signal<Option<NavChild>>,
    toast: Signal<Option<ToastNotice>>,
) -> Element {
    let pending_perm = crate::ui::permissions::use_pending_permission();
    let local_approval = try_use_context::<crate::ui::permissions::LocalApprovalSlot>();
    let local_req = local_approval.and_then(|slot| slot.request.read().clone());
    let side_state = if pending_perm.is_some() || local_req.is_some() {
        "permission"
    } else {
        "idle"
    };
    rsx! {
        aside {
            class: "dashboard-side",
            "data-aeon-scope": "dashboard-side",
            "data-aeon-state": side_state,
            if let Some(modal) = pending_perm {
                section {
                    class: "panel permission-side-panel",
                    aria_label: "Permission request",
                    match modal {
                        crate::brc100_native::PendingPermissionModal::Connect(view) => {
                            let request_id = view.id;
                            let origin = view.origin.clone();
                            let app_name = view.app_name.clone();
                            let title = view.title.clone();
                            rsx! {
                                crate::ui::permissions::PermissionRequestPanel {
                                    pending: view,
                                    placement: "inline".to_string(),
                                    on_duration_change: Some(EventHandler::new(move |dur| {
                                        crate::brc100_native::set_pending_grant_duration(request_id, dur);
                                    })),
                                    on_allow: Some(Callback::new(move |choice| {
                                        crate::ui::permissions::resolve_permission_allow(
                                            request_id,
                                            true,
                                            &origin,
                                            &app_name,
                                            &title,
                                            choice,
                                            Some(toast),
                                        )
                                    })),
                                    on_deny: Some(Callback::new(move |_| {
                                        crate::brc100_native::resolve_pending_permission(request_id, false)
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
                                crate::ui::permissions::PermissionRequestPanel {
                                    pending: view,
                                    placement: "inline".to_string(),
                                    on_allow: Some(Callback::new(move |choice| {
                                        crate::ui::permissions::resolve_permission_allow(
                                            request_id,
                                            false,
                                            &origin,
                                            &app_name,
                                            &title,
                                            choice,
                                            Some(toast),
                                        )
                                    })),
                                    on_deny: Some(Callback::new(move |_| {
                                        crate::brc100_native::resolve_pending_permission(request_id, false)
                                    })),
                                }
                            }
                        }
                    }
                }
            } else if let Some(req) = local_req {
                {
                    let req_id = req.id;
                    rsx! {
                        section {
                            class: "panel permission-side-panel",
                            aria_label: "Wallet confirmation",
                            crate::ui::permissions::LocalApprovalPanel {
                                request: req,
                                placement: "inline".to_string(),
                                on_confirm: move |_| {
                                    if let Some(mut slot) = local_approval {
                                        slot.decision.set(Some((req_id, true)));
                                    }
                                },
                                on_cancel: move |_| {
                                    if let Some(mut slot) = local_approval {
                                        slot.decision.set(Some((req_id, false)));
                                    }
                                },
                            }
                        }
                    }
                }
            } else {
                WhatIsBsvPanel {
                    active_coin,
                    accepted_coins,
                    bsv_sats: snap.balance.displayed_sats,
                    held: snap.held_coins,
                    fiat_code,
                    fx_rates: fx_rates.clone(),
                    toast,
                    compact: false,
                }
                ActivityFeed {
                    snap,
                    title: "Your activity",
                    embedded: false,
                    show_view_all: true,
                    show_filters: false,
                    currency,
                    fiat_code,
                    fx_rates,
                    nav_section,
                    nav_child,
                }
            }
        }
    }
}

/// Standalone coin chooser list (`src/components/TickerCoinSelector.tsx`),
/// rendered inline inside `WhatIsBsvPanel` on wide shells and inside
/// `NavChild::TickerCoins` in `WalletNav` on compact shells.
#[component]
pub fn TickerCoinSelectorPanel(
    current_coin: MarketCoin,
    bsv_sats: u64,
    #[props(default)] held: HeldCoins,
    fiat_code: FiatCode,
    fx_rates: FxRates,
    on_pick: EventHandler<MarketCoin>,
) -> Element {
    let services = try_use_context::<std::sync::Arc<crate::state::AppServices>>();
    {
        let svc_board = services.clone();
        use_hook(move || {
            if let Some(svc) = svc_board {
                let svc_bg = std::sync::Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    svc_bg.refresh_market_board_async(false).await;
                });
            }
        });
    }
    let solana_enabled = true;
    let visible_coins = crate::solana::visible_market_coins(solana_enabled);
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
    let bsv_fiat_held = fx_rates
        .format_sats(bsv_sats, fiat_code)
        .unwrap_or_else(|| format_fiat_value(0.0, fiat_code));

    rsx! {
        div {
            class: "ticker-coins-panel",
            "data-aeon-scope": "ticker-coins",
            ul {
                class: "ticker-coins-list",
                "data-aeon-part": "list",
                role: "listbox",
                aria_label: "Choose coin",
                for coin in visible_coins {
                    {
                        let selected = coin == current_coin;
                        let held_desc = if coin == MarketCoin::Bsv {
                            format!("{} {} · {}", bsv_amount, coin.code(), bsv_fiat_held)
                        } else {
                            let units_opt = if coin == MarketCoin::Sol {
                                (sol_lamports > 0).then_some(sol_lamports)
                            } else {
                                held.units(coin).filter(|u| *u > 0)
                            };
                            match units_opt {
                                Some(u) => {
                                    let amt = format_coin_short(u, coin.decimals());
                                    if let Some(fiat) = fx_rates.format_coin_fiat(coin, u, fiat_code) {
                                        format!("{} {} · {}", amt, coin.code(), fiat)
                                    } else {
                                        format!("{} {}", amt, coin.code())
                                    }
                                }
                                None => coin.code().to_string(),
                            }
                        };
                        rsx! {
                            li { key: "{coin.as_str()}",
                                button {
                                    r#type: "button",
                                    role: "option",
                                    aria_selected: selected,
                                    "data-aeon-part": "coin",
                                    "data-aeon-state": if selected { "selected" } else { "idle" },
                                    onclick: move |_| { crate::sound::click(); on_pick.call(coin) },
                                    span { class: "ticker-coin-option-mark", aria_hidden: true,
                                        if coin == MarketCoin::Bsv {
                                            BsvLogoMark { size: 22 }
                                        } else {
                                            TickerCoinMark { coin: coin.as_str(), size: 22 }
                                        }
                                    }
                                    span { "data-aeon-part": "copy",
                                        strong { "data-aeon-part": "label", "{coin.name()}" }
                                        span { "data-aeon-part": "description", "{held_desc}" }
                                    }
                                    if selected {
                                        CheckIcon { size: 15, class: "wallet-account-option-check" }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TickerPanelView {
    about_open: bool,
    chart_range: ChartRange,
}

impl Default for TickerPanelView {
    fn default() -> Self {
        Self {
            about_open: false,
            chart_range: ChartRange::H24,
        }
    }
}

/// 1:1 port of `src/components/WhatIsBsvPanel.tsx` + attached `src/components/TickerCoinSelector.tsx`.
/// Supports both desktop (`compact = false`, `data-aeon-shell="wide"`) and mobile (`compact = true`, `data-aeon-shell="compact"`).
#[component]
pub fn WhatIsBsvPanel(
    mut active_coin: Signal<MarketCoin>,
    #[props(default = AcceptedCoins::All)] accepted_coins: AcceptedCoins,
    bsv_sats: u64,
    #[props(default)] held: HeldCoins,
    fiat_code: FiatCode,
    fx_rates: FxRates,
    mut toast: Signal<Option<ToastNotice>>,
    #[props(default = false)] compact: bool,
    #[props(default)] on_open_in_main: Option<EventHandler<()>>,
) -> Element {
    let mut panel_view = use_signal(TickerPanelView::default);
    let ticker = use_aeon_machine_with::<TickerMachine>(TickerInput {
        compact_shell: compact,
    });

    let services_side = try_use_context::<std::sync::Arc<crate::state::AppServices>>();
    let mut market_board = use_signal(|| {
        services_side
            .as_ref()
            .map(|svc| svc.current_market_board())
            .unwrap_or_default()
    });
    {
        let svc_sub = services_side.clone();
        use_future(move || {
            let svc_opt = svc_sub.clone();
            async move {
                let Some(svc) = svc_opt else {
                    return;
                };
                let mut rx = svc.subscribe_market();
                let latest = rx.borrow_and_update().clone();
                if *market_board.peek() != latest {
                    market_board.set(latest);
                }
                while rx.changed().await.is_ok() {
                    market_board.set(rx.borrow().clone());
                }
            }
        });
    }
    let solana_enabled = true;
    let visible_coins = crate::solana::visible_market_coins(solana_enabled);
    let multi_coin = accepted_coins == AcceptedCoins::All;
    let view = *panel_view.read();
    let is_about = view.about_open;
    let is_choosing = multi_coin && matches!(ticker.state(), TickerState::Choosing);
    let cur_range = view.chart_range;
    let current_coin = if multi_coin {
        let c = *active_coin.read();
        if c == MarketCoin::Sol && !solana_enabled {
            MarketCoin::Bsv
        } else {
            c
        }
    } else {
        MarketCoin::Bsv
    };
    {
        let svc_eff = services_side.clone();
        use_effect(move || {
            let raw_coin = *active_coin.read();
            let range = panel_view.read().chart_range;
            let Some(ref svc) = svc_eff else {
                return;
            };
            let coin = if accepted_coins == AcceptedCoins::All {
                raw_coin
            } else {
                MarketCoin::Bsv
            };
            let board = svc.current_market_board();
            let now = crate::state::now_ms();
            let missing_range = board
                .get(coin)
                .map(|s| s.sparkline_for_range(range).len() < 2)
                .unwrap_or(true);
            let need_board = !board.is_board_fresh(&[coin], now);
            let need_30d = range == ChartRange::D30
                && (missing_range || board.needs_30d_chart(coin, now));
            if need_board || need_30d {
                let svc_bg = std::sync::Arc::clone(svc);
                svc.engine.runtime_handle().spawn(async move {
                    if need_board {
                        svc_bg.clone().refresh_market_board_async(false).await;
                    }
                    if need_30d {
                        svc_bg.refresh_coin_market_chart_async(coin, missing_range).await;
                    }
                });
            }
        });
    }
    let active_toast = toast.read().clone();

    let market_snap = market_board.read();
    let coin_stats = market_snap.get(current_coin);
    let spark_values = coin_stats
        .map(|s| s.sparkline_for_range(cur_range))
        .unwrap_or(&[]);
    let change_pct = coin_stats.and_then(|s| s.change_pct_for_range(cur_range));
    let is_up = coin_stats.map(|s| s.is_up(cur_range)).unwrap_or(true);
    let pct_label = format_pct(change_pct);
    let change_class = match change_pct {
        None => "bsv-change",
        Some(_) if is_up => "bsv-change is-up",
        Some(_) => "bsv-change is-down",
    };
    let spark_path = sparkline_svg_path(spark_values);
    let range_label = cur_range.label();
    let price_label = coin_stats
        .filter(|s| s.price_usd.is_finite() && s.price_usd > 0.0)
        .and_then(|s| {
            fx_rates
                .fiat_per_usd(fiat_code)
                .map(|mult| format_fiat_value(s.price_usd * mult, fiat_code))
        })
        .or_else(|| fx_rates.format_coin_price(current_coin, fiat_code))
        .or_else(|| {
            (fiat_code == FiatCode::Usd)
                .then(|| {
                    coin_stats
                        .filter(|s| s.price_usd.is_finite() && s.price_usd > 0.0)
                        .map(|s| format_fiat_value(s.price_usd, FiatCode::Usd))
                })
                .flatten()
        })
        .unwrap_or_else(|| "—".to_string());

    let (about_title, about_body) = coin_about_copy(current_coin);

    let state_attr = if let Some(ref t) = active_toast {
        match t.normalized_tone() {
            "error" => "toast-error",
            "neutral" => "toast-neutral",
            _ => "toast-success",
        }
    } else if is_choosing {
        "choosing"
    } else {
        "idle"
    };

    let shell_attr = if compact { "compact" } else { "wide" };

    rsx! {
        aside {
            class: if compact { "panel what-is-bsv what-is-bsv--compact" } else { "panel what-is-bsv" },
            "data-aeon-scope": "what-is-bsv",
            "data-aeon-shell": shell_attr,
            "data-aeon-state": state_attr,

            if is_choosing {
                TickerCoinSelectorPanel {
                    current_coin,
                    bsv_sats,
                    held,
                    fiat_code,
                    fx_rates: fx_rates.clone(),
                    on_pick: move |coin| {
                        active_coin.set(coin);
                        ticker.send(TickerEvent::Pick {
                            coin: coin.as_str().to_string(),
                        });
                    },
                }
            } else if compact {
                // ── Mobile / Compact horizontal ticker bar (`data-aeon-shell="compact"`) ──
                div { class: "bsv-carousel-frame",
                    div { class: "bsv-carousel", role: "region", aria_label: "Coin prices",
                        div {
                            class: "bsv-market-body bsv-slide bsv-slide--compact",
                            "data-coin": current_coin.as_str(),
                            onclick: move |_| { crate::sound::click();
                                if multi_coin {
                                    ticker.send(TickerEvent::Choose);
                                    if let Some(cb) = on_open_in_main {
                                        cb.call(());
                                    }
                                }
                            },

                            div { class: "bsv-asset-row",
                                if multi_coin {
                                    button {
                                        r#type: "button",
                                        class: "bsv-asset-trigger",
                                        "data-aeon-part": "coin-trigger",
                                        aria_haspopup: "listbox",
                                        title: "Choose the coin shown here",
                                        onclick: move |evt| { crate::sound::click();
                                            evt.stop_propagation();
                                            ticker.send(TickerEvent::Choose);
                                            if let Some(cb) = on_open_in_main {
                                                cb.call(());
                                            }
                                        },
                                        span { class: "bsv-logo-btn", aria_hidden: true,
                                            if current_coin == MarketCoin::Bsv {
                                                span { class: "bsv-logo-stack",
                                                    BsvLogoMark { size: 32 }
                                                }
                                            } else {
                                                TickerCoinMark { coin: current_coin.as_str(), size: 32 }
                                            }
                                        }
                                        div { class: "bsv-asset-text",
                                            span { "data-aeon-part": "coin-name",
                                                strong { "{current_coin.name()}" }
                                                span { "data-aeon-part": "caret", aria_hidden: true,
                                                    ExpandMoreIcon { size: 16 }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    div {
                                        class: "bsv-asset-trigger bsv-asset-trigger--static",
                                        "data-aeon-part": "coin-trigger",
                                        "data-static": "true",
                                        span { class: "bsv-logo-btn", aria_hidden: true,
                                            if current_coin == MarketCoin::Bsv {
                                                span { class: "bsv-logo-stack",
                                                    BsvLogoMark { size: 32 }
                                                }
                                            } else {
                                                TickerCoinMark { coin: current_coin.as_str(), size: 32 }
                                            }
                                        }
                                        div { class: "bsv-asset-text",
                                            span { "data-aeon-part": "coin-name",
                                                strong { "{current_coin.name()}" }
                                            }
                                        }
                                    }
                                }
                            }

                            if let Some(ref d) = spark_path {
                                svg {
                                    class: if is_up { "bsv-spark bsv-spark-up bsv-spark--compact" } else { "bsv-spark bsv-spark-down bsv-spark--compact" },
                                    view_box: "0 0 280 72",
                                    preserve_aspect_ratio: "none",
                                    path {
                                        d: "{d}",
                                        fill: "none",
                                        stroke: "currentColor",
                                        stroke_width: "3",
                                        stroke_linecap: "round",
                                        stroke_linejoin: "round",
                                    }
                                }
                            }

                            div { class: "bsv-compact-quote",
                                strong { class: "bsv-price", "{price_label}" }
                                button {
                                    r#type: "button",
                                    class: "{change_class}",
                                    title: "Click to cycle 24h → 7D → 1M",
                                    onclick: move |evt| { crate::sound::click();
                                        evt.stop_propagation();
                                        let mut cur = *panel_view.read();
                                        cur.chart_range = cur.chart_range.next();
                                        panel_view.set(cur);
                                    },
                                    "{pct_label} · {range_label}"
                                }
                            }
                        }
                    }
                    if multi_coin {
                        div { class: "bsv-carousel-dots", "data-aeon-part": "dots",
                            for coin in visible_coins.clone() {
                                button {
                                    key: "{coin.as_str()}",
                                    r#type: "button",
                                    aria_label: "Show {coin.name()}",
                                    aria_current: if coin == current_coin { Some("true") } else { None },
                                    onclick: move |evt| { crate::sound::click();
                                        evt.stop_propagation();
                                        active_coin.set(coin);
                                    },
                                }
                            }
                        }
                    }
                }
            } else {
                // ── Desktop ticker card (`data-aeon-shell="wide"`) ──
                div { class: "bsv-carousel-frame",
                    div { class: "bsv-carousel", role: "region", aria_label: "Coin prices",
                        div { class: "bsv-market-body bsv-slide", "data-coin": current_coin.as_str(),
                            div { class: "bsv-asset-row",
                                if multi_coin {
                                    button {
                                        r#type: "button",
                                        class: "bsv-asset-trigger",
                                        "data-aeon-part": "coin-trigger",
                                        aria_haspopup: "listbox",
                                        aria_label: "{current_coin.name()}. Choose the coin shown here",
                                        title: "Choose the coin shown here",
                                        onclick: move |_| { crate::sound::click();
                                            ticker.send(TickerEvent::Choose);
                                        },
                                        span { class: "bsv-logo-btn", aria_hidden: true,
                                            if current_coin == MarketCoin::Bsv {
                                                span { class: "bsv-logo-stack",
                                                    BsvLogoMark { size: 32 }
                                                }
                                            } else {
                                                TickerCoinMark { coin: current_coin.as_str(), size: 32 }
                                            }
                                        }
                                        div { class: "bsv-asset-text",
                                            span { "data-aeon-part": "coin-name",
                                                strong { "{current_coin.name()}" }
                                                span { "data-aeon-part": "caret", aria_hidden: true,
                                                    ExpandMoreIcon { size: 16 }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    div {
                                        class: "bsv-asset-trigger bsv-asset-trigger--static",
                                        "data-aeon-part": "coin-trigger",
                                        "data-static": "true",
                                        span { class: "bsv-logo-btn", aria_hidden: true,
                                            if current_coin == MarketCoin::Bsv {
                                                span { class: "bsv-logo-stack",
                                                    BsvLogoMark { size: 32 }
                                                }
                                            } else {
                                                TickerCoinMark { coin: current_coin.as_str(), size: 32 }
                                            }
                                        }
                                        div { class: "bsv-asset-text",
                                            span { "data-aeon-part": "coin-name",
                                                strong { "{current_coin.name()}" }
                                            }
                                        }
                                    }
                                }
                            }

                            strong { class: "bsv-price", "{price_label}" }

                            div {
                                class: "bsv-stage",
                                "data-aeon-part": "stage",
                                "data-aeon-state": if is_about { "about" } else { "chart" },
                                div { class: "bsv-stage-panel bsv-stage-chart", aria_hidden: is_about,
                                    button {
                                        r#type: "button",
                                        class: "{change_class}",
                                        title: "Click to cycle 24h → 7D → 1M",
                                        onclick: move |_| { crate::sound::click();
                                            let mut cur = *panel_view.read();
                                            cur.chart_range = cur.chart_range.next();
                                            panel_view.set(cur);
                                        },
                                        "{pct_label} · {range_label}"
                                    }
                                    if let Some(ref d) = spark_path {
                                        svg {
                                            class: if is_up { "bsv-spark bsv-spark-up" } else { "bsv-spark bsv-spark-down" },
                                            view_box: "0 0 280 72",
                                            preserve_aspect_ratio: "none",
                                            path {
                                                d: "{d}",
                                                fill: "none",
                                                stroke: "currentColor",
                                                stroke_width: "2.5",
                                                stroke_linecap: "round",
                                                stroke_linejoin: "round",
                                            }
                                        }
                                    }
                                }
                                div { class: "bsv-stage-panel bsv-stage-about", aria_hidden: !is_about,
                                    p { class: "what-is-bsv-lede", "{about_body}" }
                                }
                            }

                            div { class: "bsv-about",
                                div { class: if is_about { "bsv-about-item is-open" } else { "bsv-about-item" },
                                    button {
                                        r#type: "button",
                                        class: if is_about { "bsv-about-trigger is-open" } else { "bsv-about-trigger" },
                                        onclick: move |_| { crate::sound::click();
                                            let mut cur = *panel_view.read();
                                            cur.about_open = !cur.about_open;
                                            panel_view.set(cur);
                                        },
                                        "{about_title}"
                                        span { class: "bsv-about-indicator",
                                            ExpandMoreIcon { size: 18 }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if multi_coin {
                        div { class: "bsv-carousel-dots", "data-aeon-part": "dots",
                            for coin in visible_coins {
                                button {
                                    key: "{coin.as_str()}",
                                    r#type: "button",
                                    aria_label: "Show {coin.name()}",
                                    aria_current: if coin == current_coin { Some("true") } else { None },
                                    onclick: move |_| { crate::sound::click(); active_coin.set(coin) },
                                }
                            }
                        }
                    }
                }
            }

            if let Some(t) = active_toast {
                {
                    let tone = t.normalized_tone();
                    let body_text = t.body.as_deref().map(|b| {
                        let limit = if compact { 68 } else { 116 };
                        clamp_toast_text(b, limit)
                    });
                    rsx! {
                        button {
                            r#type: "button",
                            class: "bsv-toast-cover",
                            "data-aeon-part": "toast-cover",
                            "data-tone": tone,
                            title: "Dismiss",
                            onclick: move |_| { crate::sound::click(); toast.set(None) },
                            strong { class: "bsv-toast-title", "{t.title}" }
                            if let Some(b) = body_text {
                                span { class: "bsv-toast-body", "{b}" }
                            }
                        }
                    }
                }
            }
        }
    }
}
