#![cfg(feature = "aeon")]

use aeon_native::AeonNativeSession;
use dioxus::prelude::*;
use handcash_app::bnt_native::SnapshotBntAsset;
use handcash_app::css_scope::SCOPED_SHEETS;
use handcash_app::machines::{FiatCode, MarketCoin, NavChild, ToastNotice};
use handcash_app::state::{AppServices, FxRates, WalletSnapshot};
use handcash_app::theme::{build_theme_override_css, ResolvedTheme};
use handcash_app::ui::app_browser::AppLaunchPanel;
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
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| {
            n.tag() == Some("button")
                && session.tree.ancestors(n.id).contains(&nav_tabs)
        })
        .filter_map(|n| n.attr("aria-label").map(ToString::to_string))
        .collect()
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

    // 5. SwapPanel docks Cancel | Browse swap offers | Enter an amount (zero inline footer)
    let s = run_case(&services, FlowCase::Swap, None);
    assert_eq!(docked_button_labels(&s), vec!["Cancel", "Browse swap offers", "Enter an amount"]);
    assert!(!has_inline_action_bar(&s));

    // 6. AppLaunchPanel docks Cancel | Open in-app | Open in browser
    let s = run_case(&services, FlowCase::AppLaunch, None);
    assert_eq!(docked_button_labels(&s), vec!["Cancel", "Open in-app", "Open in browser"]);
    assert!(!has_inline_action_bar(&s));

    // 7. AppDetailsPanel docks Disconnect | Open with zero duplicate inline bar
    let s = run_case(&services, FlowCase::AppDetails, None);
    assert_eq!(docked_button_labels(&s), vec!["Disconnect", "Open"]);
    assert!(!has_inline_action_bar(&s));

    // 8. ImportItemBrowser docks Back | Import selected
    let s = run_case(&services, FlowCase::ImportBrowser, None);
    assert_eq!(docked_button_labels(&s), vec!["Back", "Import selected"]);
    assert!(!has_inline_action_bar(&s));

    let _ = std::fs::remove_dir_all(&dir);
}
