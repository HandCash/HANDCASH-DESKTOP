#![cfg(feature = "aeon")]

use aeon_native::{AeonNativeSession, NodeId};
use dioxus::{html::input_data::MouseButton, prelude::*};
use handcash_app::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use handcash_app::machines::{CollectionView, NavChild, NavSection};
use handcash_app::state::{AppServices, ItemDisplayMeta, WalletSnapshot};
use handcash_app::theme::{build_theme_override_css, HandCashThemeProvider, ResolvedTheme};
use handcash_app::ui::chrome::{DockSpec, DockTrigger, WalletActionBarNav};
use handcash_app::ui::collectables::InventoryPanel;
use handcash_storage::ItemCardRow;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

#[component]
fn ItemsSelectHarness(snap: WalletSnapshot) -> Element {
    let view = use_signal(|| CollectionView::Grid);
    let nav_child = use_signal(|| Option::<NavChild>::None);
    let selected = use_signal(BTreeSet::<String>::new);
    let dock_spec = use_signal(|| Option::<DockSpec>::None);
    let dock_trigger = use_signal(DockTrigger::default);
    let css = &*SCOPED_SHEETS;
    let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());
    let child_debug = format!("{:?}", nav_child.read());
    let selected_debug: Vec<String> = selected.read().iter().cloned().collect();
    let selected_csv = selected_debug.join(",");
    let active_dock = dock_spec.read().clone();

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
                    style: "width: 1120px; height: 760px; display: flex; flex-direction: column;",
                    div {
                        class: "wallet-nav-titlebar-pill",
                        "data-test-nav-child": "{child_debug}",
                        "data-test-selected": "{selected_csv}",
                        if let Some(spec) = active_dock {
                            WalletActionBarNav { spec, trigger: dock_trigger }
                        }
                    }
                    handcash_app::ui::primitives::WalletNavChromeProvider {
                        section: NavSection::Collectables,
                        child_active: false,
                        render_inline: true,
                        InventoryPanel {
                            chain: "main".to_string(),
                            snap,
                            view,
                            nav_child,
                            selected_outpoints_ext: Some(selected),
                            dock_spec: Some(dock_spec),
                            dock_trigger: Some(dock_trigger),
                        }
                    }
                }
            }
        }
    }
}

fn sample_snapshot() -> WalletSnapshot {
    let items = vec![
        ItemCardRow {
            outpoint: "alpha.0".into(),
            origin_outpoint: "alpha.0".into(),
            basket: "1sat".into(),
            name: "Alpha Fox".into(),
            mime: "image/png".into(),
            authenticity_status: "brc150".into(),
            authenticity_reason: None,
            verified_at_ms: Some(1),
            issuer_key: None,
            art_blob_hash: None,
            sort_key: 1,
        },
        ItemCardRow {
            outpoint: "beta.0".into(),
            origin_outpoint: "beta.0".into(),
            basket: "1sat".into(),
            name: "Beta Fox".into(),
            mime: "image/png".into(),
            authenticity_status: "brc150".into(),
            authenticity_reason: None,
            verified_at_ms: Some(1),
            issuer_key: None,
            art_blob_hash: None,
            sort_key: 2,
        },
        ItemCardRow {
            outpoint: "gamma.0".into(),
            origin_outpoint: "gamma.0".into(),
            basket: "1sat".into(),
            name: "Gamma Gem".into(),
            mime: "image/png".into(),
            authenticity_status: "unproven".into(),
            authenticity_reason: None,
            verified_at_ms: None,
            issuer_key: None,
            art_blob_hash: None,
            sort_key: 3,
        },
    ];
    let mut meta = HashMap::new();
    meta.insert(
        "alpha.0".into(),
        ItemDisplayMeta {
            app: Some("Fox Studio".into()),
            ..Default::default()
        },
    );
    meta.insert(
        "beta.0".into(),
        ItemDisplayMeta {
            app: Some("Fox Studio".into()),
            ..Default::default()
        },
    );
    let mut snap = WalletSnapshot::default();
    snap.items = Arc::new(items);
    snap.item_meta = Arc::new(meta);
    snap
}

fn find_by_title(session: &AeonNativeSession, title: &str) -> NodeId {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("title") == Some(title))
        .unwrap_or_else(|| panic!("missing node with title '{title}'"))
        .id
}

fn find_by_aria_label(session: &AeonNativeSession, label: &str) -> NodeId {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("aria-label") == Some(label))
        .unwrap_or_else(|| panic!("missing node with aria-label '{label}'"))
        .id
}

fn find_class(session: &AeonNativeSession, class: &str) -> NodeId {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.attr("class")
                .is_some_and(|c| c.split_whitespace().any(|tok| tok == class))
        })
        .unwrap_or_else(|| panic!("missing class '{class}'"))
        .id
}

fn click_node(session: &mut AeonNativeSession, id: NodeId) {
    let rect = session
        .layout
        .get(id)
        .unwrap_or_else(|| panic!("missing layout for {id:?}"))
        .abs_rect;
    assert!(
        rect.width > 1.0 && rect.height > 1.0,
        "node {id:?} has zero size: {rect:?}"
    );
    let x = rect.x + rect.width / 2.0;
    let y = rect.y + rect.height / 2.0;
    session.dispatch_pointer_down(x, y, MouseButton::Primary);
    assert!(
        session.dispatch_pointer_up(x, y, MouseButton::Primary),
        "click on {id:?} was not delivered"
    );
}

fn test_attr<'a>(session: &'a AeonNativeSession, attr: &str) -> &'a str {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find_map(|n| n.attr(attr))
        .unwrap_or_else(|| panic!("missing attr {attr}"))
}

fn node_with_class_containing(session: &AeonNativeSession, needle: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("class").is_some_and(|c| c.contains(needle)))
        .map(|n| n.id)
}

#[test]
fn items_select_grid_list_shelf_and_dock_match_ts_parity() {
    let dir = std::env::temp_dir().join(format!(
        "hc-aeon-items-select-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).expect("open test services");
    let dom = VirtualDom::new_with_props(
        ItemsSelectHarness,
        ItemsSelectHarnessProps {
            snap: sample_snapshot(),
        },
    );
    dom.provide_root_context(services);
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);

    // Root scope uses view as data-aeon-state (matching TS `data-aeon-state={view}`).
    let scope = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-scope") == Some("collectables"))
        .expect("collectables scope");
    assert_eq!(scope.attr("data-aeon-state"), Some("grid"));

    // Expand the Fox Studio shelf.
    let trigger = find_class(&session, "collect-collection-trigger");
    click_node(&mut session, trigger);

    // 1. Click individual grid card checkbox (Select Alpha Fox).
    let alpha_cb = find_by_title(&session, "Select Alpha Fox");
    click_node(&mut session, alpha_cb);
    assert_eq!(test_attr(&session, "data-test-selected"), "alpha.0");

    // Checked label has data-state="checked" and data-checked="".
    let alpha_checked = find_by_title(&session, "Deselect Alpha Fox");
    let alpha_node = session.tree.get(alpha_checked).unwrap();
    assert_eq!(alpha_node.attr("data-state"), Some("checked"));
    assert_eq!(alpha_node.attr("data-checked"), Some(""));

    // Card has data-selected="true" for rewritten CSS highlight.
    let card_selected = session
        .tree
        .nodes
        .iter()
        .flatten()
        .any(|n| {
            n.attr("class").is_some_and(|c| c.contains("collectable-card"))
                && n.attr("data-selected") == Some("true")
        });
    assert!(card_selected, "selected grid card must emit data-selected=\"true\"");

    // Shelf is now partially selected (mixed/indeterminate) with "· 1 selected".
    let shelf = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("class") == Some("collect-collection"))
        .expect("shelf");
    assert_eq!(shelf.attr("data-selected"), Some("some"));
    let group_cb = find_by_title(&session, "Select Fox Studio");
    assert_eq!(
        session.tree.get(group_cb).unwrap().attr("data-state"),
        Some("indeterminate")
    );

    // Selection dock appears with Cancel (danger), Burn (1), Send (1).
    let cancel_btn = find_by_aria_label(&session, "Cancel");
    assert!(
        session
            .tree
            .get(cancel_btn)
            .unwrap()
            .attr("class")
            .unwrap_or("")
            .contains("wallet-nav-tab-danger"),
        "Cancel action in selection dock must use danger tone"
    );
    let burn_btn = find_by_aria_label(&session, "Burn (1)");
    assert_eq!(
        session.tree.get(burn_btn).unwrap().attr("title"),
        Some("Burn 1 collectables")
    );
    let send_btn = find_by_aria_label(&session, "Send (1)");
    assert_eq!(
        session.tree.get(send_btn).unwrap().attr("title"),
        Some("Send 1 collectables")
    );

    // 2. Click group checkbox while mixed -> selects all items in shelf.
    click_node(&mut session, group_cb);
    assert_eq!(test_attr(&session, "data-test-selected"), "alpha.0,beta.0");
    let group_checked = find_by_title(&session, "Deselect Fox Studio");
    assert_eq!(
        session.tree.get(group_checked).unwrap().attr("data-state"),
        Some("checked")
    );
    assert_eq!(
        session.tree.get(group_checked).unwrap().attr("data-checked"),
        Some("")
    );

    // 3. Click group checkbox again -> deselects all items in shelf and hides dock.
    click_node(&mut session, group_checked);
    assert_eq!(test_attr(&session, "data-test-selected"), "");
    assert!(
        node_with_class_containing(&session, "wallet-action-bar").is_none(),
        "dock must hide when selection is empty"
    );

    // 4. Switch to List view, select and deselect an ungrouped list row.
    let list_btn = find_by_aria_label(&session, "List view");
    click_node(&mut session, list_btn);
    let scope = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-scope") == Some("collectables"))
        .expect("collectables scope");
    assert_eq!(scope.attr("data-aeon-state"), Some("list"));

    let gamma_cb = find_by_title(&session, "Select Gamma Gem");
    click_node(&mut session, gamma_cb);
    assert_eq!(test_attr(&session, "data-test-selected"), "gamma.0");
    let row_selected = session
        .tree
        .nodes
        .iter()
        .flatten()
        .any(|n| {
            n.attr("class").is_some_and(|c| c.contains("collectable-row"))
                && n.attr("data-selected") == Some("true")
        });
    assert!(row_selected, "selected list row must emit data-selected=\"true\"");

    // 5. Select Fox Studio too, then click Send (3) in dock -> SendCollectables in visible order.
    let group_cb = find_by_title(&session, "Select Fox Studio");
    click_node(&mut session, group_cb);
    assert_eq!(
        test_attr(&session, "data-test-selected"),
        "alpha.0,beta.0,gamma.0"
    );
    let send_btn = find_by_aria_label(&session, "Send (3)");
    click_node(&mut session, send_btn);
    assert_eq!(
        test_attr(&session, "data-test-nav-child"),
        "Some(SendCollectables([\"alpha.0\", \"beta.0\", \"gamma.0\"]))"
    );

    // 6. Click Cancel in dock -> clears selection.
    let cancel_btn = find_by_aria_label(&session, "Cancel");
    click_node(&mut session, cancel_btn);
    assert_eq!(test_attr(&session, "data-test-selected"), "");

    let _ = std::fs::remove_dir_all(&dir);
}
