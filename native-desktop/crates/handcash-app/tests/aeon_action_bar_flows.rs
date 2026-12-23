#![cfg(feature = "aeon")]

use aeon_native::AeonNativeSession;
use dioxus::prelude::*;
use handcash_app::bnt_native::SnapshotBntAsset;
use handcash_app::css_scope::SCOPED_SHEETS;
use handcash_app::machines::{FiatCode, MarketCoin, NavChild, ToastNotice};
use handcash_app::state::{AppServices, FxRates, WalletSnapshot};
use handcash_app::theme::{build_theme_override_css, ResolvedTheme};
use handcash_app::ui::app_browser::{AppBrowserPanel, AppLaunchPanel};
use handcash_app::ui::apps::AppDetailsPanel;
use handcash_app::ui::chrome::{DockSpec, DockTrigger, WalletActionBarNav, WalletActionDock};
use handcash_app::ui::collectables_extra::{BntAssetDetailsPanel, BurnBntPanel, SendBntPanel};
use handcash_app::ui::import::{ImportBrowserItem, ImportItemBrowser};
use handcash_app::ui::send::SendPanel;
use handcash_app::ui::swaps::SwapPanel;
use std::sync::Arc;

fn temp_services(tag: &str) -> (std::path::PathBuf, Arc<AppServices>) {
    let dir = std::env::temp_dir().join(format!(
        "hc-action-bar-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).expect("open test services");
    (dir, services)
}

fn sample_bnt_snapshot() -> WalletSnapshot {
    let mut snap = WalletSnapshot::default();
    snap.balance.spendable_sats = 500_000;
    snap.balance.displayed_sats = 500_000;
    snap.bnt_assets = Arc::new(vec![SnapshotBntAsset {
        asset_id: "tok_action_bar_1".into(),
        kind: "token".into(),
        mode: "direct".into(),
        sym: Some("HCT".into()),
        name: Some("HandCash Test Token".into()),
        dec: 2,
        collection: None,
        issuers: vec![],
        balance: "10000".into(),
        locked: None,
        outputs: 1,
        authority: false,
        deploy: format!("{}_0", "aa".repeat(32)),
        image_url: None,
        supply_policy: "fixed".into(),
        supply_max: None,
        supply_size: None,
        supply_issued_units: None,
        supply_issued_members: None,
        ipt_phase: None,
        ipt_status: None,
        ipt_pending_count: 0,
        ipt_is_issuer: false,
        ipt_beacon_tip: None,
    }]);
    snap
}

fn docked_button_labels(session: &AeonNativeSession) -> Vec<String> {
    let nav_tabs = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.attr("class")
                .is_some_and(|c| c.contains("wallet-nav-titlebar-tabs"))
                && n.attr("data-permission").is_some()
        })
        .expect("docked WalletActionBarNav must render inside .wallet-nav-titlebar-tabs[data-permission]")
        .id;
    fn walk(tree: &aeon_native::AeonTree, id: aeon_native::NodeId, out: &mut Vec<String>) {
        if let Some(node) = tree.get(id) {
            if node.tag() == Some("button") {
                if let Some(label) = node.attr("aria-label") {
                    out.push(label.to_string());
                }
            }
            for &child in &node.children {
                walk(tree, child, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(&session.tree, nav_tabs, &mut out);
    out
}

fn has_inline_action_bar(session: &AeonNativeSession) -> bool {
    session.tree.nodes.iter().flatten().any(|n| {
        n.attr("class")
            .is_some_and(|c| c.contains("wallet-action-bar--inline") || c.contains("app-details-actions"))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlowCase {
    BsvSend,
    BntDetails,
    BntSend,
    BntBurn,
    Swap,
    AppLaunch,
    AppLaunchPreferInApp,
    AppLaunchExternalOnly,
    AppLaunchInvalidUrl,
    AppBrowserHome,
    AppDetails,
    ImportBrowser,
}

#[derive(Clone, PartialEq)]
struct FlowHarnessProps {
    case: FlowCase,
    snap: WalletSnapshot,
    fire_action: Option<&'static str>,
}

#[component]
fn FlowHarness(props: FlowHarnessProps) -> Element {
    let css = &*SCOPED_SHEETS;
    let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());
    let nav_child = use_signal(|| Option::<NavChild>::None);
    let dock_spec = use_signal(|| Option::<DockSpec>::None);
    let mut dock_trigger = use_signal(DockTrigger::default);
    let toast = use_signal(|| Option::<ToastNotice>::None);
    use_context_provider(|| WalletActionDock {
        spec: dock_spec,
        trigger: dock_trigger,
    });
    let fired = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(0u8)));
    if let Some(act) = props.fire_action {
        let step = fired.get();
        if step == 0 {
            fired.set(1);
        } else if step == 1 {
            fired.set(2);
            dock_trigger.set(DockTrigger { seq: 1, action_id: act });
        }
    }
    let active_dock = dock_spec.read().clone();
    let nav_debug = format!("{:?}", *nav_child.read());
    let mut fx = FxRates::default();
    fx.usd_per_bsv = 50.0;

    rsx! {
        style { "{css}" }
        style { "{theme}" }
        div {
            class: "hc-root",
            "data-hc": "",
            "data-aeon-mode": "dark",
            "data-nav-child": "{nav_debug}",
            style: "width: 1120px; height: 760px; display: flex; flex-direction: column;",
            div { class: "wallet-nav-titlebar", "data-has-crumbs": "",
                div { class: "wallet-nav-titlebar-pill",
                    if let Some(spec) = active_dock {
                        WalletActionBarNav { spec, trigger: dock_trigger }
                    }
                }
            }
            match props.case {
                FlowCase::BsvSend => rsx! {
                    SendPanel {
                        snap: props.snap.clone(),
                        fiat_code: FiatCode::Usd,
                        fx_rates: fx,
                        nav_child,
                        dock_spec,
                        dock_trigger,
                        toast,
                    }
                },
                FlowCase::BntDetails => rsx! {
                    BntAssetDetailsPanel {
                        asset_id: "tok_action_bar_1".to_string(),
                        chain: "main".to_string(),
                        snap: props.snap.clone(),
                        nav_child,
                        dock_spec,
                        dock_trigger,
                        toast,
                    }
                },
                FlowCase::BntSend => rsx! {
                    SendBntPanel {
                        asset_id: "tok_action_bar_1".to_string(),
                        chain: "main".to_string(),
                        snap: props.snap.clone(),
                        nav_child,
                        dock_spec,
                        dock_trigger,
                        toast,
                    }
                },
                FlowCase::BntBurn => rsx! {
                    BurnBntPanel {
                        asset_id: "tok_action_bar_1".to_string(),
                        chain: "main".to_string(),
                        snap: props.snap.clone(),
                        nav_child,
                        dock_spec,
                        dock_trigger,
                        toast,
                    }
                },
                FlowCase::Swap => rsx! {
                    SwapPanel {
                        snap: props.snap.clone(),
                        initial_from: MarketCoin::Bsv,
                        fiat_code: FiatCode::Usd,
                        fx_rates: fx,
                        nav_child,
                        toast,
                    }
                },
                FlowCase::AppLaunch => rsx! {
                    AppLaunchPanel {
                        origin: "https://market.handcash.io".to_string(),
                        name: "HandCash Market".to_string(),
                        url: "https://market.handcash.io".to_string(),
                        in_app_available: true,
                        on_open_external: Some(EventHandler::new(|_| {})),
                        on_open_in_app: Some(EventHandler::new(|_| {})),
                        on_cancel: Some(EventHandler::new(|_| {})),
                    }
                },
                FlowCase::AppLaunchPreferInApp => rsx! {
                    AppLaunchPanel {
                        origin: "https://market.handcash.io".to_string(),
                        name: "HandCash Market".to_string(),
                        url: "https://market.handcash.io".to_string(),
                        in_app_available: true,
                        prefer_in_app: true,
                        on_open_external: Some(EventHandler::new(|_| {})),
                        on_open_in_app: Some(EventHandler::new(|_| {})),
                        on_cancel: Some(EventHandler::new(|_| {})),
                    }
                },
                FlowCase::AppLaunchExternalOnly => rsx! {
                    AppLaunchPanel {
                        origin: "https://market.handcash.io".to_string(),
                        name: "HandCash Market".to_string(),
                        url: "https://market.handcash.io".to_string(),
                        in_app_available: false,
                        on_open_external: Some(EventHandler::new(|_| {})),
                        on_open_in_app: Some(EventHandler::new(|_| {})),
                        on_cancel: Some(EventHandler::new(|_| {})),
                    }
                },
                FlowCase::AppLaunchInvalidUrl => rsx! {
                    AppLaunchPanel {
                        origin: "javascript:alert(1)".to_string(),
                        name: "Bad App".to_string(),
                        url: "javascript:alert(1)".to_string(),
                        in_app_available: true,
                        on_open_external: Some(EventHandler::new(|_| {})),
                        on_open_in_app: Some(EventHandler::new(|_| {})),
                        on_cancel: Some(EventHandler::new(|_| {})),
                    }
                },
                FlowCase::AppBrowserHome => rsx! {
                    AppBrowserPanel {
                        name: "Browser".to_string(),
                        origin: String::new(),
                        url: String::new(),
                    }
                },
                FlowCase::AppDetails => rsx! {
                    AppDetailsPanel {
                        origin: "https://market.handcash.io".to_string(),
                        nav_child,
                        dock_spec,
                        dock_trigger,
                        toast,
                        app_override: Some(handcash_app::state::ConnectedAppRecord {
                            origin: "https://market.handcash.io".to_string(),
                            name: "HandCash Market".to_string(),
                            connected_at: 1,
                            expires_at: None,
                            accept_incoming_funds: Some(true),
                        }),
                    }
                },
                FlowCase::ImportBrowser => rsx! {
                    ImportItemBrowser {
                        source_label: "Legacy Wallet".to_string(),
                        items: vec![ImportBrowserItem {
                            outpoint: "abc.0".to_string(),
                            name: "Legacy Item".to_string(),
                            shelf_label: "Legacy".to_string(),
                        }],
                        on_import_items: Some(EventHandler::new(|_| {})),
                        on_back: move |_| {},
                    }
                },
            }
        }
    }
}

fn run_case(services: &Arc<AppServices>, case: FlowCase, fire_action: Option<&'static str>) -> AeonNativeSession {
    let dom = VirtualDom::new_with_props(
        FlowHarness,
        FlowHarnessProps {
            case,
            snap: sample_bnt_snapshot(),
            fire_action,
        },
    );
    dom.provide_root_context(Arc::clone(services));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);
    session.sync();
    session.sync();
    session.sync();
    session.sync();
    session
}

#[test]
fn all_wallet_activity_and_approval_flows_dock_into_unified_action_bar() {
    let (dir, services) = temp_services("all-flows");

    // 1. BSV Send docks Cancel | Continue
    let s = run_case(&services, FlowCase::BsvSend, None);
    assert_eq!(docked_button_labels(&s), vec!["Cancel", "Continue"]);
    assert!(!has_inline_action_bar(&s));

    // 2. BNT Details has NO inline send/burn form; clicking Burn routes to NavChild::BurnBnt
    let s = run_case(&services, FlowCase::BntDetails, Some("burn"));
    assert!(!has_inline_action_bar(&s));
    let has_inline_bnt_form = s.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-part") == Some("bnt-send"));
    assert!(!has_inline_bnt_form, "BntAssetDetailsPanel must not embed unconfirmed inline send/burn form");
    let nav_attr = s.tree.nodes.iter().flatten().find_map(|n| n.attr("data-nav-child").map(ToString::to_string)).unwrap_or_default();
    assert!(nav_attr.contains("BurnBnt(\"tok_action_bar_1\")"), "Burn CTA must route to BurnBnt flow, got {nav_attr}");

    // 3. BNT Send docks Cancel | Review
    let s = run_case(&services, FlowCase::BntSend, None);
    assert_eq!(docked_button_labels(&s), vec!["Cancel", "Review"]);
    assert!(!has_inline_action_bar(&s));

    // 4. BNT Burn docks Cancel | Review -> Back | Confirm burn with danger highlight
    let s = run_case(&services, FlowCase::BntBurn, Some("review"));
    assert_eq!(docked_button_labels(&s), vec!["Back", "Confirm burn"]);
    assert!(!has_inline_action_bar(&s));

    // 5. SwapPanel docks Cancel | Enter an amount by default when P2pAtomicSwaps lab flag is off (zero inline footer)
    let s = run_case(&services, FlowCase::Swap, None);
    let expected_swap_dock = if services.lab_enabled(handcash_app::state::LabFeature::P2pAtomicSwaps) {
        vec!["Cancel", "Browse swap offers", "Enter an amount"]
    } else {
        vec!["Cancel", "Enter an amount"]
    };
    assert_eq!(docked_button_labels(&s), expected_swap_dock);
    assert!(!has_inline_action_bar(&s));

    // 6. AppLaunchPanel docks Cancel | Open in-app | Open in browser (and promotes Open in-app when preferred)
    let s = run_case(&services, FlowCase::AppLaunch, None);
    assert_eq!(docked_button_labels(&s), vec!["Cancel", "Open in-app", "Open in browser"]);
    assert!(!has_inline_action_bar(&s));

    let s = run_case(&services, FlowCase::AppLaunchPreferInApp, None);
    assert_eq!(docked_button_labels(&s), vec!["Cancel", "Open in browser", "Open in-app"]);
    assert!(!has_inline_action_bar(&s));

    let s = run_case(&services, FlowCase::AppLaunchExternalOnly, None);
    assert_eq!(docked_button_labels(&s), vec!["Cancel", "Open in browser"]);
    assert!(!has_inline_action_bar(&s));

    let s = run_case(&services, FlowCase::AppLaunchInvalidUrl, None);
    assert_eq!(docked_button_labels(&s), vec!["Cancel", "Open in-app", "Open in browser"]);
    let disabled_labels: Vec<String> = s
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| n.tag() == Some("button") && n.attr("disabled").is_some())
        .filter_map(|n| n.attr("aria-label").map(ToString::to_string))
        .collect();
    assert_eq!(disabled_labels, vec!["Open in-app", "Open in browser"]);

    // 6b. AppBrowserPanel renders address bar + stage wrapper so notice never overlaps toolbar
    let s = run_case(&services, FlowCase::AppBrowserHome, None);
    let has_address_input = s.tree.nodes.iter().flatten().any(|n| {
        n.tag() == Some("input") && n.attr("aria-label") == Some("Web address")
    });
    let has_stage = s.tree.nodes.iter().flatten().any(|n| {
        n.attr("class").is_some_and(|c| c.contains("app-browser-stage"))
    });
    assert!(has_address_input, "AppBrowserPanel must render editable Web address input");
    assert!(has_stage, "AppBrowserPanel must wrap notice inside .app-browser-stage");

    // 7. AppDetailsPanel docks Disconnect | Open with zero duplicate inline bar, and Open routes to AppLaunch
    let s = run_case(&services, FlowCase::AppDetails, None);
    assert_eq!(docked_button_labels(&s), vec!["Disconnect", "Open"]);
    assert!(!has_inline_action_bar(&s));
    let s = run_case(&services, FlowCase::AppDetails, Some("open-app"));
    let nav_attr = s.tree.nodes.iter().flatten().find_map(|n| n.attr("data-nav-child").map(ToString::to_string)).unwrap_or_default();
    assert!(nav_attr.contains("AppLaunch") && nav_attr.contains("https://market.handcash.io"), "AppDetails Open CTA must route to NavChild::AppLaunch, got {nav_attr}");

    // 8. ImportItemBrowser docks Back | Import selected
    let s = run_case(&services, FlowCase::ImportBrowser, None);
    assert_eq!(docked_button_labels(&s), vec!["Back", "Import selected"]);
    assert!(!has_inline_action_bar(&s));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn friend_copy_row_and_settings_fiat_layout_regression() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let _guard = rt.enter();
    let (dir, services) = temp_services("friend-probe");
    let _ = services.create_vault("alice", "rsi-fixture-pass", "main").expect("create_vault");
    let _ = services.add_friend("$bob", Some("Bob Builder")).expect("add friend");
    let dom = VirtualDom::new(handcash_app::HandCashApp);
    dom.provide_root_context(Arc::clone(&services));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 420.0, 820.0);
    for _ in 0..4 { session.sync(); }
    let click = |s: &mut AeonNativeSession, pred: &dyn Fn(&aeon_native::NodeData) -> bool| {
        let id = s.tree.nodes.iter().flatten().find(|n| pred(n) && s.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 0.0 && l.abs_rect.height > 0.0)).map(|n| n.id).expect("click target");
        let r = s.layout.get(id).expect("rect").abs_rect;
        s.dispatch_pointer_down(r.x + r.width / 2.0, r.y + r.height / 2.0, dioxus::html::input_data::MouseButton::Primary);
        s.dispatch_pointer_up(r.x + r.width / 2.0, r.y + r.height / 2.0, dioxus::html::input_data::MouseButton::Primary);
        for _ in 0..4 { s.sync(); }
    };
    click(&mut session, &|n| (n.attr("aria-label") == Some("Friends") || n.attr("title") == Some("Friends")) && n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")));
    click(&mut session, &|n| n.attr("class").is_some_and(|c| c.contains("friend-grid-card")));
    let fd_id = session.tree.nodes.iter().flatten().find(|n| n.attr("data-aeon-scope") == Some("friend-details")).map(|n| n.id).expect("friend-details");
    let mut saw_shared = false;
    let mut saw_wallet_key = false;
    let mut saw_bio = false;
    for n in session.tree.nodes.iter().flatten() {
        if n.id != fd_id && !session.tree.ancestors(n.id).contains(&fd_id) { continue; }
        let txt = n.text().unwrap_or("");
        if txt.is_empty() { continue; }
        let r = session.layout.get(n.id).expect("text rect").abs_rect;
        if txt == "Shared identity" {
            assert!(r.width >= 40.0 && r.height >= 10.0, "Shared identity collapsed: {r:?}");
            saw_shared = true;
        }
        if txt == "Wallet key" {
            assert!(r.width >= 40.0 && r.height >= 10.0, "Wallet key collapsed: {r:?}");
            saw_wallet_key = true;
        }
        if txt.starts_with("Not shared with you") {
            assert!(r.width >= 120.0 && r.height >= 12.0 && r.height < 100.0, "bio collapsed/wrapped to 0px: {r:?}");
            saw_bio = true;
        }
    }
    assert!(saw_shared && saw_wallet_key && saw_bio, "missing friend-copy-row text nodes");

    // Click Back from FriendDetailsPanel to restore bottom nav bar, then open Settings
    click(&mut session, &|n| n.attr("aria-label").is_some_and(|a| a.starts_with("Back")));
    click(&mut session, &|n| (n.attr("aria-label") == Some("Settings") || n.attr("title") == Some("Settings")) && n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")));
    let flag_id = session.tree.nodes.iter().flatten().find(|n| n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == "settings-fiat-flag"))).map(|n| n.id).expect("settings-fiat-flag");
    let flag_r = session.layout.get(flag_id).expect("flag rect").abs_rect;
    assert!((flag_r.width - 20.0).abs() <= 2.0 && (flag_r.height - 20.0).abs() <= 2.0, "settings-fiat-flag stretched: {flag_r:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_launcher_grid_and_inline_action_bar_parity() {
    use handcash_app::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, WalletActionBarInline};
    // 1. Verify WalletActionBarInline danger tone uses `btn btn-danger` matching WalletActionBar.tsx
    fn inline_danger_view() -> Element {
        let spec = DockSpec {
            aria_label: "Confirm action",
            secondary: Some(DockActionSpec::new("cancel", "Cancel", ActionTone::Danger, ActionIcon::Close)),
            primary: DockActionSpec::new("ok", "Continue", ActionTone::Primary, ActionIcon::Check),
        };
        rsx! {
            WalletActionBarInline { spec, on_action: move |_| {} }
        }
    }
    let mut dom = VirtualDom::new(inline_danger_view);
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(html.contains("class=\"btn btn-danger\""), "Inline danger action must use btn btn-danger, got: {html}");
    assert!(!html.contains("btn-ghost btn-danger"), "Inline danger action must not include btn-ghost, got: {html}");

    // 2. Verify AppLauncherGrid double-tap on peer app opens AppLaunch with docked WalletActionBar + Launch breadcrumb
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let _guard = rt.enter();
    let (dir, services) = temp_services("app-launcher-flow");
    let _ = services.create_vault("alice", "rsi-fixture-pass", "main").expect("create_vault");
    let _ = services.save_connected_app(handcash_app::state::ConnectedAppRecord {
        origin: "https://market.handcash.io".to_string(),
        name: "HandCash Market".to_string(),
        connected_at: 1_700_000_000_000,
        expires_at: None,
        accept_incoming_funds: None,
    });
    let dom = VirtualDom::new(handcash_app::HandCashApp);
    dom.provide_root_context(Arc::clone(&services));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);
    for _ in 0..4 { session.sync(); }
    let click = |s: &mut AeonNativeSession, label: &str, pred: &dyn Fn(&aeon_native::NodeData) -> bool| {
        let id = s.tree.nodes.iter().flatten().find(|n| pred(n) && s.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 0.0 && l.abs_rect.height > 0.0)).map(|n| n.id).unwrap_or_else(|| panic!("click target not found: {label}"));
        let r = s.layout.get(id).expect("rect").abs_rect;
        s.dispatch_pointer_down(r.x + r.width / 2.0, r.y + r.height / 2.0, dioxus::html::input_data::MouseButton::Primary);
        s.dispatch_pointer_up(r.x + r.width / 2.0, r.y + r.height / 2.0, dioxus::html::input_data::MouseButton::Primary);
        for _ in 0..4 { s.sync(); }
    };
    // Navigate to Apps (Connect) tab
    click(&mut session, "Apps tab", &|n| (n.attr("aria-label") == Some("Connect") || n.attr("title") == Some("Connect")) && n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")));
    // Built-in chart apps must not appear in the Apps section; Notes and connected peer apps remain.
    for removed in ["Payment request", "Tip jar", "Split bill", "Send item", "Message box"] {
        assert!(
            !session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-part") == Some("tile") && n.attr("title") == Some(removed)),
            "Built-in chart app `{removed}` must not appear in Apps section"
        );
    }
    assert!(
        session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-part") == Some("tile") && n.attr("title") == Some("Notes")),
        "Notes tile must remain in Apps section"
    );
    // First tap focuses the peer app tile (opening the expanded panel & docking Cancel / Manage / Open); clicking Open launches AppLaunch
    click(&mut session, "HandCash Market tile", &|n| n.attr("data-aeon-part") == Some("tile") && n.attr("title") == Some("HandCash Market"));
    assert!(session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-part") == Some("panel")), "First tap on peer app tile must expand launcher panel");
    assert_eq!(docked_button_labels(&session), vec!["Cancel", "Manage", "Open"]);
    click(&mut session, "Open CTA", &|n| n.tag() == Some("button") && n.attr("aria-label") == Some("Open") && n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")));
    assert!(session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-scope") == Some("app-launch")), "Opening peer app must show AppLaunchPanel");
    assert_eq!(docked_button_labels(&session), vec!["Cancel", "Open in-app", "Open in browser"]);
    let has_launch_crumb = session.tree.nodes.iter().flatten().any(|n| n.text() == Some("Launch"));
    assert!(has_launch_crumb, "AppLaunch breadcrumb must display Launch");
    // Clicking Cancel in docked WalletActionBar dismisses AppLaunch
    click(&mut session, "Cancel CTA", &|n| n.tag() == Some("button") && n.attr("aria-label") == Some("Cancel") && n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")));
    assert!(!session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-scope") == Some("app-launch")), "Cancel in WalletActionBar must close AppLaunchPanel");

    // Focus Notes tile -> docks Cancel / Open Notes -> opens NotesPanel with docked New note -> editor docks Discard / Done
    click(&mut session, "Notes tile", &|n| n.attr("data-aeon-part") == Some("tile") && n.attr("title") == Some("Notes"));
    assert_eq!(docked_button_labels(&session), vec!["Cancel", "Open Notes"]);
    click(&mut session, "Open Notes CTA", &|n| n.tag() == Some("button") && n.attr("aria-label") == Some("Open Notes") && n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")));
    if !session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-scope") == Some("notes")) {
        let scopes: Vec<_> = session.tree.nodes.iter().flatten().filter_map(|n| n.attr("data-aeon-scope")).collect();
        panic!("Opening Notes must show NotesPanel; scopes={scopes:?}, docked={:?}", docked_button_labels(&session));
    }
    assert_eq!(docked_button_labels(&session), vec!["New note"]);
    assert!(!session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-part") == Some("new")), "Notes list must dock New note instead of rendering an inline button");
    click(&mut session, "New note CTA", &|n| n.tag() == Some("button") && n.attr("aria-label") == Some("New note") && n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")));
    assert_eq!(docked_button_labels(&session), vec!["Discard", "Done"]);
    assert!(!session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-part") == Some("done")), "Notes editor must dock Done instead of rendering an inline button");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_launcher_icons_stay_centered_when_sibling_is_open() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let _guard = rt.enter();
    let (dir, services) = temp_services("app-launcher-center");
    let _ = services.create_vault("alice", "rsi-fixture-pass", "main").expect("create_vault");
    for (origin, name) in [
        ("https://alpha.example", "Alpha"),
        ("https://indelible.one", "indelible.one"),
        ("https://doge.example", "Doge"),
        ("app://fallback-local", "Fallback"),
    ] {
        let _ = services.save_connected_app(handcash_app::state::ConnectedAppRecord {
            origin: origin.to_string(),
            name: name.to_string(),
            connected_at: 1_700_000_000_000,
            expires_at: None,
            accept_incoming_funds: None,
        });
    }
    let dom = VirtualDom::new(handcash_app::HandCashApp);
    dom.provide_root_context(Arc::clone(&services));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);
    for _ in 0..4 { session.sync(); }
    let click = |s: &mut AeonNativeSession, label: &str, pred: &dyn Fn(&aeon_native::NodeData) -> bool| {
        let id = s.tree.nodes.iter().flatten().find(|n| pred(n) && s.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 0.0 && l.abs_rect.height > 0.0)).map(|n| n.id).unwrap_or_else(|| panic!("click target not found: {label}"));
        let r = s.layout.get(id).expect("rect").abs_rect;
        s.dispatch_pointer_down(r.x + r.width / 2.0, r.y + r.height / 2.0, dioxus::html::input_data::MouseButton::Primary);
        s.dispatch_pointer_up(r.x + r.width / 2.0, r.y + r.height / 2.0, dioxus::html::input_data::MouseButton::Primary);
        for _ in 0..4 { s.sync(); }
    };
    click(&mut session, "Apps tab", &|n| (n.attr("aria-label") == Some("Connect") || n.attr("title") == Some("Connect")) && n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")));
    let dump = |s: &AeonNativeSession, phase: &str| {
        let mut offsets = Vec::new();
        for n in s.tree.nodes.iter().flatten() {
            if n.attr("data-aeon-part") == Some("tile") {
                let Some(tl) = s.layout.get(n.id) else { continue };
                let tr = tl.abs_rect;
                if tr.width <= 0.0 || tr.height <= 0.0 { continue; }
                for &cid in &n.children {
                    let Some(child) = s.tree.nodes.get(cid.0).and_then(|x| x.as_ref()) else { continue };
                    let Some(cl) = s.layout.get(cid) else { continue };
                    let cr = cl.abs_rect;
                    let dx = (cr.x + cr.width / 2.0) - (tr.x + tr.width / 2.0);
                    let dy = (cr.y + cr.height / 2.0) - (tr.y + tr.height / 2.0);
                    eprintln!("[{phase}] tile={:?} ({:.1},{:.1} {:.1}x{:.1}) disp={:?} jc={:?} ai={:?} bw={:?} child={:?} class={:?} ({:.1},{:.1} {:.1}x{:.1}) c_disp={:?} c_m={:?} c_ma={:?} dx={dx:.2} dy={dy:.2}",
                        n.attr("title"), tr.x, tr.y, tr.width, tr.height,
                        tl.style.display, tl.style.justify_content, tl.style.align_items, tl.style.border_widths,
                        child.tag(), child.attr("class"), cr.x, cr.y, cr.width, cr.height,
                        cl.style.display, cl.style.margin, cl.style.margin_auto);
                    offsets.push((n.attr("title").unwrap_or("").to_string(), dx, dy));
                }
            }
        }
        offsets
    };
    let _before = dump(&session, "before");
    click(&mut session, "indelible.one tile", &|n| n.attr("data-aeon-part") == Some("tile") && n.attr("title") == Some("indelible.one"));
    let after = dump(&session, "after");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!after.is_empty(), "expected collapsed tiles after focusing one");
    for (title, dx, dy) in after {
        assert!(dx.abs() <= 1.0 && dy.abs() <= 1.0, "tile `{title}` icon not centered when sibling is open: dx={dx:.2}, dy={dy:.2}");
    }
}

#[test]
fn accept_incoming_checkbox_reads_http_origin_toggles_icon_and_persists_before_allow() {
    let (dir, services) = temp_services("accept-incoming-checkbox");
    let origin = "http://localhost:4123";
    services.save_connected_app(handcash_app::state::ConnectedAppRecord {
        origin: origin.to_string(),
        name: "Local App".to_string(),
        connected_at: 1_700_000_000_000,
        expires_at: None,
        accept_incoming_funds: Some(true),
    }).expect("save connected app");
    #[derive(Clone)]
    struct SeenCell(Arc<std::sync::Mutex<Option<Option<bool>>>>);
    let seen = SeenCell(Arc::new(std::sync::Mutex::new(None)));
    #[component]
    fn Harness() -> Element {
        let svc = use_context::<Arc<AppServices>>();
        let seen = use_context::<SeenCell>();
        let pending = handcash_app::ui::permissions::PendingPromptView {
            id: 42, kind: "action".into(), origin: "http://localhost:4123".into(),
            app_name: "Local App".into(), method: "internalizeAction".into(),
            title: "Accept incoming funds".into(), summary: "Deposit 500 sats".into(),
            details: vec!["Incoming plain BSV payment".into()], grant_duration: "month".into(),
            amount_primary: Some("$0.02".into()), amount_secondary: Some("500 sats".into()),
            amount_label: None, amount_note: None, item_outpoint: None, token_id: None,
            item_name: None, item_image_url: None, preview_kind: None, monthly_cap: None,
            signing_required: false,
        };
        let on_allow = Callback::new(move |_| {
            let v = svc.find_connected_app_by_host("http://localhost:4123").and_then(|a| a.accept_incoming_funds);
            *seen.0.lock().unwrap() = Some(v);
            true
        });
        rsx! {
            style { "{build_theme_override_css(&ResolvedTheme::dark_handcash())}" }
            handcash_app::ui::permissions::PermissionRequestPanel { pending, placement: "inline".to_string(), on_allow: Some(on_allow) }
        }
    }
    let dom = VirtualDom::new(Harness);
    dom.provide_root_context(Arc::clone(&services));
    dom.provide_root_context(seen.clone());
    let mut s = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);
    for _ in 0..4 { s.sync(); }
    let state_of = |s: &AeonNativeSession| {
        let t = s.tree.nodes.iter().flatten().find(|n| n.attr("class").is_some_and(|c| c.contains("auto-pay-toggle"))).expect("toggle");
        let b = s.tree.nodes.iter().flatten().find(|n| n.attr("class").is_some_and(|c| c.contains("auto-pay-check"))).expect("check box");
        let svg = b.children.iter().any(|&c| s.tree.get(c).is_some_and(|n| n.tag() == Some("svg")));
        (t.attr("data-state").map(str::to_string), t.attr("aria-checked").map(str::to_string), svg)
    };
    assert_eq!(state_of(&s), (Some("checked".into()), Some("true".into()), true));
    let click_node = |s: &mut AeonNativeSession, id: aeon_native::NodeId| {
        let r = s.layout.get(id).expect("rect").abs_rect;
        s.dispatch_pointer_down(r.x + r.width / 2.0, r.y + r.height / 2.0, dioxus::html::input_data::MouseButton::Primary);
        s.dispatch_pointer_up(r.x + r.width / 2.0, r.y + r.height / 2.0, dioxus::html::input_data::MouseButton::Primary);
        for _ in 0..4 { s.sync(); }
    };
    let toggle_id = s.tree.nodes.iter().flatten().find(|n| n.attr("class").is_some_and(|c| c.contains("auto-pay-toggle"))).unwrap().id;
    click_node(&mut s, toggle_id);
    assert_eq!(state_of(&s), (Some("unchecked".into()), Some("false".into()), false));
    let has_text = |s: &AeonNativeSession, id: aeon_native::NodeId, target: &str| {
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            if let Some(n) = s.tree.get(cur) {
                if n.text().is_some_and(|t| t.trim() == target) { return true; }
                stack.extend(n.children.iter().copied());
            }
        }
        false
    };
    let approve_id = s.tree.nodes.iter().flatten().find(|n| n.tag() == Some("button") && (n.attr("aria-label") == Some("Approve") || has_text(&s, n.id, "Approve"))).expect("Approve button").id;
    click_node(&mut s, approve_id);
    assert_eq!(*seen.0.lock().unwrap(), Some(Some(false)));
    let _ = std::fs::remove_dir_all(&dir);
}

