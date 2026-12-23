#![cfg(feature = "aeon")]

use aeon_dioxus::use_aeon_machine;
use aeon_native::{AeonNativeSession, NodeId};
use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use handcash_app::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use handcash_app::machines::{DisplayCurrency, FiatCode, NavChild, NavSection, ToastNotice};
use handcash_app::state::{
    AcceptedCoins, AccountProfileView, ActivityDisplayMeta, AppServices, FxRates, SessionSummary,
    WalletSnapshot,
};
use handcash_app::theme::{
    build_theme_override_css, AppearancePreference, HandCashThemeProvider, ResolvedTheme,
};
use handcash_app::ui::dashboard::Dashboard;
use handcash_machines::app::AppMachine;
use handcash_storage::ActivityRow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

const TINY_PNG_DATA_URI: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn sample_profile() -> SessionSummary {
    SessionSummary {
        handle: "alice".into(),
        chain: "main".into(),
        address: "1TestAddr0".into(),
        identity_key: format!("02{:064x}", 1),
        account_id: "main:02account0".into(),
        account_index: 0,
        toolbox_db_name: "wallet_0".into(),
        generation: 1,
        has_mnemonic: true,
        derivation: "bip44".into(),
    }
}

fn large_activity_snapshot(count: usize) -> WalletSnapshot {
    let now = handcash_app::state::now_ms();
    let mut rows = Vec::with_capacity(count);
    let mut meta = HashMap::new();
    for i in 0..count {
        let id = format!("tx:row-{i}");
        let is_item = i % 5 == 0;
        rows.push(ActivityRow {
            activity_id: id.clone(),
            txid: Some(format!("{:064x}", i + 100)),
            kind: if i % 2 == 0 { "receive".into() } else { "send".into() },
            direction: if i % 2 == 0 { "in".into() } else { "out".into() },
            satoshis: if is_item {
                1
            } else if i % 2 == 0 {
                100_000 + (i as i64) * 1000
            } else {
                -(50_000 + (i as i64) * 500)
            },
            status: "confirmed".into(),
            title: if i % 3 == 0 {
                format!("Sent a very long description for transaction #{i} that overflows twenty eight chars")
            } else {
                format!("Payment #{i}")
            },
            counterparty: Some(format!("$peer{i}")),
            app_origin: None,
            sort_ts_ms: now - (((i + 1) as i64) * 3_600_000),
        });
        if is_item {
            meta.insert(
                id,
                ActivityDisplayMeta {
                    method: Some("receive-collectable".into()),
                    is_item: true,
                    item_name: Some(format!("Pixel Fox #{i}")),
                    item_app: Some("Pixel Foxes".into()),
                    item_image: Some(TINY_PNG_DATA_URI.into()),
                    item_proven: true,
                    ..Default::default()
                },
            );
        }
    }
    let mut snap = WalletSnapshot::default();
    snap.activity_total = rows.len() as u64;
    snap.activity = Arc::new(rows);
    snap.activity_meta = Arc::new(meta);
    snap.own_profile = Some(AccountProfileView {
        identity_key: format!("02{:064x}", 1),
        name: "Alice".into(),
        description: String::new(),
        image_data_url: Some(TINY_PNG_DATA_URI.into()),
    });
    snap
}

#[component]
fn PerfDashboardHarness(row_count: usize) -> Element {
    let profile = use_signal(sample_profile);
    let app_machine = use_aeon_machine::<AppMachine>();
    let snapshot = use_signal(move || large_activity_snapshot(row_count));
    let nav_section = use_signal(|| NavSection::Activity);
    let nav_child = use_signal(|| Option::<NavChild>::None);
    let currency = use_signal(|| DisplayCurrency::Usd);
    let fiat_code = use_signal(|| FiatCode::Usd);
    let fx_rates = use_signal(|| FxRates {
        usd_per_bsv: 50.0,
        ..Default::default()
    });
    let accepted_coins = use_signal(|| AcceptedCoins::All);
    let appearance = use_signal(|| AppearancePreference::Dark);
    let toast = use_signal(|| Option::<ToastNotice>::None);
    let fresh_mnemonic = use_signal(|| Option::<String>::None);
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
                    class: "app-shell",
                    "data-app-state": "ready",
                    style: "width: 1120px; height: 820px; display: flex; flex-direction: column;",
                    Dashboard {
                        profile: profile.read().clone(),
                        app_machine,
                        snapshot,
                        nav_section,
                        nav_child,
                        currency,
                        fiat_code,
                        fx_rates,
                        accepted_coins,
                        appearance,
                        toast,
                        fresh_mnemonic,
                    }
                }
            }
        }
    }
}

fn find_tab(session: &AeonNativeSession, title: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.attr("role") == Some("tab")
                && n.attr("title") == Some(title)
                && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 1.0 && l.abs_rect.height > 1.0)
        })
        .map(|n| n.id)
}

fn click_node(session: &mut AeonNativeSession, id: NodeId) {
    let r = session.layout.get(id).expect("clickable layout").abs_rect;
    let x = r.x + r.width * 0.5;
    let y = r.y + r.height * 0.5;
    session.dispatch_pointer_down(x, y, MouseButton::Primary);
    session.dispatch_pointer_up(x, y, MouseButton::Primary);
}

fn tree_contains_text(session: &AeonNativeSession, needle: &str) -> bool {
    session.tree.nodes.iter().flatten().any(|n| {
        n.text().is_some_and(|t| t.contains(needle))
    })
}

#[test]
fn measure_dashboard_hover_tab_scroll_and_friends_baseline() {
    handcash_app::theme::register_bundled_fonts();
    let dir = std::env::temp_dir().join(format!("hc-perf-diag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let svc = AppServices::open_in(dir.clone(), false).unwrap();
    let dom = VirtualDom::new_with_props(PerfDashboardHarness, PerfDashboardHarnessProps { row_count: 100 });
    dom.provide_root_context(Arc::clone(&svc));

    let t_boot = Instant::now();
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 820.0);
    let boot_ms = t_boot.elapsed().as_secs_f64() * 1000.0;
    let live_nodes = session.tree.nodes.iter().flatten().count();
    eprintln!("[PERF] boot(100 rows): {boot_ms:.2}ms, live_nodes={live_nodes}");

    // Find main activity list rect
    let list_id = session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == "history-list")))
        .filter_map(|n| session.layout.get(n.id).map(|l| (n.id, l.abs_rect)))
        .max_by(|a, b| a.1.width.total_cmp(&b.1.width))
        .expect("main history-list")
        .0;
    let lr = session.layout.get(list_id).unwrap().abs_rect;

    // 1. Hover across 20 vertical points on Activity rows (crossing titles, bodies, buttons)
    let t_hover = Instant::now();
    let mut hover_changes = 0usize;
    for i in 0..20 {
        let x = lr.x + 80.0 + ((i % 3) as f32) * 60.0;
        let y = lr.y + 18.0 + (i as f32) * 14.0;
        if session.dispatch_pointer_move(x, y).changed {
            hover_changes += 1;
        }
    }
    let hover_ms = t_hover.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[PERF] hover 20 moves ({hover_changes} changes): total={hover_ms:.2}ms, avg={:.2}ms/change",
        hover_ms / (hover_changes.max(1) as f64)
    );

    // 2. Scroll Activity list 20 wheel ticks
    let t_scroll = Instant::now();
    let mut scroll_ticks = 0usize;
    for _ in 0..20 {
        if session.dispatch_wheel(lr.x + 120.0, lr.y + 120.0, 0.0, -48.0) {
            scroll_ticks += 1;
        }
    }
    let scroll_ms = t_scroll.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[PERF] wheel scroll {scroll_ticks} ticks: total={scroll_ms:.2}ms, avg={:.2}ms/tick",
        scroll_ms / (scroll_ticks.max(1) as f64)
    );

    let tab_titles: Vec<String> = session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| {
            n.attr("role") == Some("tab")
                && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 1.0 && l.abs_rect.height > 1.0)
        })
        .filter_map(|n| n.attr("title").map(ToString::to_string))
        .collect();
    eprintln!("[PERF] tabs: {tab_titles:?}");

    // Print any active container_type != Normal nodes to confirm no hidden-tab containers remain
    let active_containers: Vec<(NodeId, Option<String>, Option<String>)> = session
        .layout
        .nodes
        .iter()
        .filter(|(_, c)| c.style.container_type != aeon_native::style::ContainerType::Normal)
        .map(|(&id, c)| {
            let cls = session.tree.get(id).and_then(|n| n.attr("class")).map(ToString::to_string);
            (id, cls, c.style.container_name.as_deref().map(ToString::to_string))
        })
        .collect();
    eprintln!("[PERF] active containers on Activity: {active_containers:?}");

    // 3. First-visit + warm keep-alive tab switches
    for round in ["cold", "warm"] {
        for tab in tab_titles.iter().skip(1).chain(tab_titles.iter().take(1)) {
            let tid = find_tab(&session, tab).unwrap_or_else(|| panic!("tab {tab} not found"));
            let r = session.layout.get(tid).expect("clickable layout").abs_rect;
            let x = r.x + r.width * 0.5;
            let y = r.y + r.height * 0.5;
            let t0 = Instant::now();
            session.dispatch_pointer_down(x, y, MouseButton::Primary);
            let down_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let t1 = Instant::now();
            session.dispatch_pointer_up(x, y, MouseButton::Primary);
            let up_ms = t1.elapsed().as_secs_f64() * 1000.0;
            let ms = down_ms + up_ms;
            let nodes_now = session.tree.nodes.iter().flatten().count();
            let ccount = session
                .layout
                .nodes
                .values()
                .filter(|c| c.style.container_type != aeon_native::style::ContainerType::Normal)
                .count();
            eprintln!("[PERF] tab switch ({round}) -> {tab}: {ms:.2}ms (down={down_ms:.2}ms, up={up_ms:.2}ms, nodes={nodes_now}, containers={ccount})");
        }
    }

    // 4. Hover across 20 points on Activity AFTER all tabs are keep-alive mounted
    let t_hover2 = Instant::now();
    let mut hover_changes2 = 0usize;
    for i in 0..20 {
        let x = lr.x + 80.0 + ((i % 3) as f32) * 60.0;
        let y = lr.y + 18.0 + (i as f32) * 14.0;
        if session.dispatch_pointer_move(x, y).changed {
            hover_changes2 += 1;
        }
    }
    let hover2_ms = t_hover2.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[PERF] hover Activity ({hover_changes2} changes): total={hover2_ms:.2}ms, avg={:.2}ms/change",
        hover2_ms / (hover_changes2.max(1) as f64)
    );

    // 4b. Hover across nav tabs (no TextOverflowCarousel)
    let tab_rects: Vec<(f32, f32)> = tab_titles
        .iter()
        .filter_map(|t| find_tab(&session, t))
        .filter_map(|id| session.layout.get(id).map(|l| (l.abs_rect.x + l.abs_rect.width * 0.5, l.abs_rect.y + l.abs_rect.height * 0.5)))
        .collect();
    let t_tab_hover = Instant::now();
    let mut tab_hover_changes = 0usize;
    for _ in 0..3 {
        for &(x, y) in &tab_rects {
            if session.dispatch_pointer_move(x, y).changed {
                tab_hover_changes += 1;
            }
        }
    }
    let tab_hover_ms = t_tab_hover.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[PERF] hover nav tabs ({tab_hover_changes} changes): total={tab_hover_ms:.2}ms, avg={:.2}ms/change",
        tab_hover_ms / (tab_hover_changes.max(1) as f64)
    );

    // 4c. Measure pure relayout vs pure paint_scene cost
    let t_relayout = Instant::now();
    session.relayout();
    let relayout_ms = t_relayout.elapsed().as_secs_f64() * 1000.0;
    let t_paint = Instant::now();
    session.tree.dirty_paint = true;
    let _ = session.paint_scene();
    let paint_ms = t_paint.elapsed().as_secs_f64() * 1000.0;
    eprintln!("[PERF] clean relayout={relayout_ms:.2}ms, paint_scene={paint_ms:.2}ms");

    // 5. Friends live update check while FriendsPanel is mounted (keep-alive)
    let friends_tab = find_tab(&session, "Friends").unwrap();
    click_node(&mut session, friends_tab);
    assert!(!tree_contains_text(&session, "Bob LiveTest"), "Bob should not exist before adding");

    // Simulate adding a friend (same path AddFriendPanel invokes) while FriendsPanel stays mounted
    let pk = format!("02{:064x}", 42);
    let added = handcash_app::ui::friends::add_verified_friend(&svc, &pk, Some("Bob LiveTest")).unwrap();
    // Navigate away and back (or trigger sync via returning from AddFriendPanel)
    let activity_tab = find_tab(&session, "Activity").unwrap();
    click_node(&mut session, activity_tab);
    let friends_tab2 = find_tab(&session, "Friends").unwrap();
    click_node(&mut session, friends_tab2);
    assert!(
        tree_contains_text(&session, "Bob LiveTest"),
        "FriendsPanel did not update after adding friend while keep-alive mounted"
    );

    // Rename friend and verify FriendsPanel updates
    svc.update_friend_label(&added.id, "Bob Renamed").unwrap();
    handcash_app::ui::friends::notify_friends_changed(&svc);
    let activity_tab2 = find_tab(&session, "Activity").unwrap();
    click_node(&mut session, activity_tab2);
    let friends_tab3 = find_tab(&session, "Friends").unwrap();
    click_node(&mut session, friends_tab3);
    assert!(
        tree_contains_text(&session, "Bob Renamed"),
        "FriendsPanel did not update after renaming friend"
    );

    // Remove friend and verify FriendsPanel removes it
    svc.remove_friend(&added.id).unwrap();
    handcash_app::ui::friends::notify_friends_changed(&svc);
    let activity_tab3 = find_tab(&session, "Activity").unwrap();
    click_node(&mut session, activity_tab3);
    let friends_tab4 = find_tab(&session, "Friends").unwrap();
    click_node(&mut session, friends_tab4);
    assert!(
        !tree_contains_text(&session, "Bob Renamed"),
        "FriendsPanel still showed removed friend"
    );
    eprintln!("[FRIENDS] add -> rename -> remove live keep-alive updates all verified!");
    // Responsiveness budgets (strict on optimized profiles; loose sanity ceiling in debug CI)
    let hover_avg = hover2_ms / (hover_changes2.max(1) as f64);
    let scroll_avg = scroll_ms / (scroll_ticks.max(1) as f64);
    let (hover_budget, scroll_budget) = if cfg!(debug_assertions) {
        (50.0, 20.0)
    } else {
        (8.0, 3.0)
    };
    assert!(
        hover_avg < hover_budget,
        "Activity hover avg exceeded {hover_budget:.0}ms budget: {hover_avg:.2}ms"
    );
    assert!(
        scroll_avg < scroll_budget,
        "Activity wheel scroll avg exceeded {scroll_budget:.0}ms budget: {scroll_avg:.2}ms"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
