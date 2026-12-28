#![cfg(feature = "aeon")]

use aeon_native::{AeonNativeSession, NodeId};
use dioxus::{html::input_data::MouseButton, prelude::*};
use handcash_app::coin_market::{
    cache_key, format_pct, sparkline_svg_path, stats_from_board_row, stats_from_market_chart,
    ChartRange,
};
use handcash_app::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use handcash_app::machines::{FiatCode, MarketCoin, ToastNotice};
use handcash_app::state::{AcceptedCoins, AppServices, FxRates, HeldCoins, BSV_USD_STORAGE_KEY};
use handcash_app::theme::{build_theme_override_css, HandCashThemeProvider, ResolvedTheme};
use handcash_app::ui::side::WhatIsBsvPanel;
use serde_json::json;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("hc-ticker-{tag}-{}-{nanos}", std::process::id()))
}

#[component]
fn TickerHarness(initial_coin: MarketCoin, fx_rates: FxRates, compact: bool) -> Element {
    let active_coin = use_signal(move || initial_coin);
    let toast = use_signal(|| Option::<ToastNotice>::None);
    let css = &*SCOPED_SHEETS;
    let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());

    rsx! {
        HandCashThemeProvider {
            mode: ResolvedTheme::dark_handcash().mode,
            style { "{css}" }
            style { "{theme}" }
            div {
                class: ROOT_CLASSES,
                "data-hc": "",
                "data-aeon-mode": "dark",
                "data-aeon-platform": PLATFORM,
                div {
                    class: if compact { "dashboard-main" } else { "dashboard-side" },
                    style: if compact {
                        "width: 380px; padding: 12px; display: flex; flex-direction: column;"
                    } else {
                        "width: 340px; padding: 16px; display: flex; flex-direction: column;"
                    },
                    WhatIsBsvPanel {
                        active_coin,
                        accepted_coins: AcceptedCoins::All,
                        bsv_sats: 150_000_000,
                        held: HeldCoins::default(),
                        fiat_code: FiatCode::Usd,
                        fx_rates,
                        toast,
                        compact,
                    }
                }
            }
        }
    }
}

fn find_by_class(session: &AeonNativeSession, class: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.attr("class")
                .is_some_and(|c| c.split_whitespace().any(|tok| tok == class))
        })
        .map(|n| n.id)
}

fn node_text(session: &AeonNativeSession, root: NodeId) -> String {
    let mut out = String::new();
    for n in session.tree.nodes.iter().flatten() {
        if n.id == root || session.tree.ancestors(n.id).contains(&root) {
            if let Some(t) = n.text() {
                out.push_str(t);
            }
        }
    }
    out
}

fn first_svg_path_d(session: &AeonNativeSession, svg_id: NodeId) -> Option<String> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.tag() == Some("path") && session.tree.ancestors(n.id).contains(&svg_id))
        .and_then(|n| n.attr("d").map(ToString::to_string))
}

fn click_center(session: &mut AeonNativeSession, id: NodeId) {
    let r = session.layout.get(id).expect("missing layout").abs_rect;
    assert!(
        r.width > 1.0 && r.height > 1.0,
        "node {id:?} has zero size: {r:?}"
    );
    let x = r.x + r.width / 2.0;
    let y = r.y + r.height / 2.0;
    session.dispatch_pointer_down(x, y, MouseButton::Primary);
    assert!(
        session.dispatch_pointer_up(x, y, MouseButton::Primary),
        "click on {id:?} was not delivered"
    );
}

#[test]
fn what_is_bsv_never_renders_hardcoded_demo_stats_when_uncached() {
    let dir = temp_dir("uncached");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();

    let mut dom = VirtualDom::new_with_props(
        TickerHarness,
        TickerHarnessProps {
            initial_coin: MarketCoin::Bsv,
            fx_rates: FxRates::default(),
            compact: false,
        },
    );
    dom.provide_root_context(Arc::clone(&svc));
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);

    assert!(!html.contains("+2.4%"), "hardcoded BSV 24h demo pct leaked: {html}");
    assert!(!html.contains("$48.20"), "hardcoded BSV demo price leaked: {html}");
    assert!(!html.contains("M 0,54 L 35,48"), "hardcoded demo SVG path leaked: {html}");
    assert!(html.contains("— · 24h"), "missing neutral unpriced change label: {html}");
    assert!(!html.contains("bsv-spark-empty"), "empty sparkline placeholder should not render: {html}");
    assert!(!html.contains("bsv-spark"), "uncached ticker should not render sparkline: {html}");
    assert!(!html.contains("bsv-change is-up"), "unpriced change must not be styled is-up");
    assert!(!html.contains("bsv-change is-down"), "unpriced change must not be styled is-down");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_is_bsv_renders_real_cached_graph_and_pct_across_ranges_and_coins() {
    let dir = temp_dir("populated");
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let now = handcash_app::state::now_ms();

    // Seed realistic 30d hourly chart for BSV: down over 30d (-10%), up over 7d, up over 24h (+6%).
    let hour = 3_600_000.0;
    let start = (now as f64) - 720.0 * hour;
    let bsv_prices: Vec<serde_json::Value> = (0..=720)
        .map(|i| {
            let px = if i < 552 {
                17.0 - (i as f64 / 552.0) * 3.0 // 17 -> 14
            } else if i < 696 {
                14.0 + ((i - 552) as f64 / 144.0) * 0.4 // 14 -> 14.4
            } else {
                14.4 + ((i - 696) as f64 / 24.0) * 0.88 // 14.4 -> 15.28
            };
            json!([start + i as f64 * hour, px])
        })
        .collect();
    let bsv_stats = stats_from_market_chart(
        MarketCoin::Bsv,
        &json!({ "prices": bsv_prices }),
        None,
        Some(15.28),
        now,
    )
    .unwrap();
    svc.durable
        .set(cache_key(MarketCoin::Bsv), &bsv_stats.to_json_string(), false);

    // Seed falling DOGE board row (-10% over 24h).
    let doge_week = vec![0.055; 168];
    let doge_stats = stats_from_board_row(
        MarketCoin::Doge,
        &json!({
            "id": "dogecoin",
            "current_price": 0.0495,
            "price_change_percentage_24h_in_currency": -10.0,
            "price_change_percentage_7d_in_currency": -10.0,
            "price_change_percentage_30d_in_currency": -29.2,
            "sparkline_in_7d": { "price": doge_week }
        }),
        None,
        now,
    )
    .unwrap();
    svc.durable
        .set(cache_key(MarketCoin::Doge), &doge_stats.to_json_string(), false);

    let fx_payload = json!({
        "usdPerBsv": 15.28,
        "perBsv": { "usd": 15.28, "eur": 14.10 },
        "coinUsdPrices": { "doge": 0.0495, "arc-usd": 1.0 },
        "fetchedAt": now,
    });
    svc.durable
        .set(BSV_USD_STORAGE_KEY, &fx_payload.to_string(), false);
    svc.reload_fx_rates_from_durable();
    svc.reload_market_from_durable();

    let fx = svc.current_fx_rates();
    let dom = VirtualDom::new_with_props(
        TickerHarness,
        TickerHarnessProps {
            initial_coin: MarketCoin::Bsv,
            fx_rates: fx,
            compact: false,
        },
    );
    dom.provide_root_context(Arc::clone(&svc));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);

    // 1. BSV 24h: positive % matching derived series and exact SVG path
    let price_id = find_by_class(&session, "bsv-price").expect("bsv-price");
    assert_eq!(node_text(&session, price_id).trim(), "$15.28");
    let change_id = find_by_class(&session, "bsv-change").expect("bsv-change");
    let expected_24h = format!("{} · 24h", format_pct(bsv_stats.change_pct_for_range(ChartRange::H24)));
    assert_eq!(node_text(&session, change_id).trim(), expected_24h);
    assert!(session.tree.get(change_id).unwrap().attr("class").unwrap().contains("is-up"));

    let spark_id = find_by_class(&session, "bsv-spark").expect("bsv-spark");
    assert!(session.tree.get(spark_id).unwrap().attr("class").unwrap().contains("bsv-spark-up"));
    let d_24h = first_svg_path_d(&session, spark_id).expect("24h path d");
    assert_eq!(d_24h, sparkline_svg_path(bsv_stats.sparkline_for_range(ChartRange::H24)).unwrap());

    // Verify rendered bounds: sparkline has real area and sits below the change chip without overlap.
    let change_rect = session.layout.get(change_id).unwrap().abs_rect;
    let spark_rect = session.layout.get(spark_id).unwrap().abs_rect;
    assert!(spark_rect.width > 120.0 && spark_rect.height >= 60.0, "bad spark rect: {spark_rect:?}");
    assert!(change_rect.y + change_rect.height <= spark_rect.y + 1.0, "change overlaps sparkline");

    let dump_dir = std::env::var_os("HC_DUMP_TICKER_DIR").map(std::path::PathBuf::from);
    if let Some(ref out) = dump_dir {
        let _ = std::fs::create_dir_all(out);
        let _ = session.save_png(out.join("ticker-wide-bsv-24h.png"));
    }

    // 2. Click change chip -> 7D
    click_center(&mut session, change_id);
    let change_id_7d = find_by_class(&session, "bsv-change").expect("bsv-change 7d");
    let expected_7d = format!("{} · 7D", format_pct(bsv_stats.change_pct_for_range(ChartRange::D7)));
    assert_eq!(node_text(&session, change_id_7d).trim(), expected_7d);
    let spark_id_7d = find_by_class(&session, "bsv-spark").expect("bsv-spark 7d");
    let d_7d = first_svg_path_d(&session, spark_id_7d).expect("7d path d");
    assert_eq!(d_7d, sparkline_svg_path(bsv_stats.sparkline_for_range(ChartRange::D7)).unwrap());
    assert_ne!(d_7d, d_24h, "7D graph must differ from 24h graph");

    // 3. Click change chip again -> 1M (negative % and red down sparkline!)
    click_center(&mut session, change_id_7d);
    let change_id_30d = find_by_class(&session, "bsv-change").expect("bsv-change 30d");
    let expected_30d = format!("{} · 1M", format_pct(bsv_stats.change_pct_for_range(ChartRange::D30)));
    assert_eq!(node_text(&session, change_id_30d).trim(), expected_30d);
    assert!(session.tree.get(change_id_30d).unwrap().attr("class").unwrap().contains("is-down"));
    let spark_id_30d = find_by_class(&session, "bsv-spark").expect("bsv-spark 30d");
    assert!(session.tree.get(spark_id_30d).unwrap().attr("class").unwrap().contains("bsv-spark-down"));
    let d_30d = first_svg_path_d(&session, spark_id_30d).expect("30d path d");
    assert_eq!(d_30d, sparkline_svg_path(bsv_stats.sparkline_for_range(ChartRange::D30)).unwrap());
    assert_ne!(d_30d, d_7d, "1M graph must differ from 7D graph");
    if let Some(ref out) = dump_dir {
        let _ = session.save_png(out.join("ticker-wide-bsv-1m.png"));
    }

    // 4. Open the coin selector dropdown (currency selector), pick Dogecoin, and cycle back to 24h
    let trigger_id = find_by_class(&session, "bsv-asset-trigger").expect("coin trigger");
    click_center(&mut session, trigger_id);
    let doge_option = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("role") == Some("option") && node_text(&session, n.id).contains("Dogecoin"))
        .map(|n| n.id)
        .expect("Dogecoin option in TickerCoinSelectorPanel");
    click_center(&mut session, doge_option);
    let change_id_doge = find_by_class(&session, "bsv-change").expect("doge change");
    click_center(&mut session, change_id_doge); // 1M -> 24h
    let change_id_doge_24h = find_by_class(&session, "bsv-change").expect("doge 24h change");
    assert_eq!(node_text(&session, change_id_doge_24h).trim(), "-10.00% · 24h");
    assert!(session.tree.get(change_id_doge_24h).unwrap().attr("class").unwrap().contains("is-down"));
    let spark_doge = find_by_class(&session, "bsv-spark").expect("doge spark");
    assert_eq!(
        first_svg_path_d(&session, spark_doge).unwrap(),
        sparkline_svg_path(doge_stats.sparkline_for_range(ChartRange::H24)).unwrap()
    );
    let doge_spark_rect = session.layout.get(spark_doge).unwrap().abs_rect;
    assert!(doge_spark_rect.width > 120.0 && doge_spark_rect.height >= 60.0, "bad doge spark rect: {doge_spark_rect:?}");

    // 5. Switch to USDC (Arc USD) via carousel dot -> $1.00, 0.00%, centered flat line
    let usdc_dot = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("aria-label") == Some("Show USDC (Arc)"))
        .map(|n| n.id)
        .expect("USDC dot");
    click_center(&mut session, usdc_dot);
    let price_usdc = find_by_class(&session, "bsv-price").expect("usdc price");
    assert_eq!(node_text(&session, price_usdc).trim(), "$1.00");
    let change_usdc = find_by_class(&session, "bsv-change").expect("usdc change");
    assert_eq!(node_text(&session, change_usdc).trim(), "0.00% · 24h");
    let spark_usdc = find_by_class(&session, "bsv-spark").expect("usdc spark");
    assert!(first_svg_path_d(&session, spark_usdc).unwrap().contains(",36.0"));
    if let Some(ref out) = dump_dir {
        let _ = session.save_png(out.join("ticker-wide-usdc.png"));
    }

    // 6. Compact shell renders the same real series and cycles ranges on click
    let compact_dom = VirtualDom::new_with_props(
        TickerHarness,
        TickerHarnessProps {
            initial_coin: MarketCoin::Bsv,
            fx_rates: svc.current_fx_rates(),
            compact: true,
        },
    );
    compact_dom.provide_root_context(Arc::clone(&svc));
    let mut compact_session = AeonNativeSession::from_virtual_dom(compact_dom, 420.0, 260.0);
    let compact_change = find_by_class(&compact_session, "bsv-change").expect("compact change");
    assert_eq!(node_text(&compact_session, compact_change).trim(), expected_24h);
    let compact_spark = find_by_class(&compact_session, "bsv-spark").expect("compact spark");
    assert_eq!(first_svg_path_d(&compact_session, compact_spark).unwrap(), d_24h);
    let compact_spark_rect = compact_session.layout.get(compact_spark).unwrap().abs_rect;
    assert!(
        compact_spark_rect.width >= 40.0 && compact_spark_rect.height >= 16.0,
        "bad compact spark rect: {compact_spark_rect:?}"
    );
    if let Some(ref out) = dump_dir {
        let _ = compact_session.save_png(out.join("ticker-compact-bsv-24h.png"));
    }
    click_center(&mut compact_session, compact_change);
    let compact_change_7d = find_by_class(&compact_session, "bsv-change").expect("compact 7d");
    assert_eq!(node_text(&compact_session, compact_change_7d).trim(), expected_7d);

    let _ = std::fs::remove_dir_all(&dir);
}
