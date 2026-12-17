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

#[test]
fn bnt_nfts_render_as_cards_and_bnt_tokens_are_selectable_and_openable() {
    let dir = std::env::temp_dir().join(format!(
        "hc-aeon-bnt-inventory-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).expect("open test services");
    let mut snap = WalletSnapshot::default();
    let nft_id = "11".repeat(20);
    let tok_id = "22".repeat(20);
    snap.bnt_assets = Arc::new(vec![
        handcash_app::bnt_native::SnapshotBntAsset {
            asset_id: nft_id.clone(),
            kind: "item".into(),
            mode: "open".into(),
            sym: None,
            name: Some("Dragon Sword".into()),
            dec: 0,
            collection: None,
            issuers: Vec::new(),
            balance: "1".into(),
            locked: None,
            outputs: 1,
            authority: false,
            deploy: format!("{}_0", "a".repeat(64)),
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
        },
        handcash_app::bnt_native::SnapshotBntAsset {
            asset_id: tok_id.clone(),
            kind: "token".into(),
            mode: "open".into(),
            sym: Some("GOLD".into()),
            name: Some("Gold Coin".into()),
            dec: 2,
            collection: None,
            issuers: Vec::new(),
            balance: "25000".into(),
            locked: None,
            outputs: 1,
            authority: false,
            deploy: format!("{}_0", "b".repeat(64)),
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
        },
    ]);

    let dom = VirtualDom::new_with_props(ItemsSelectHarness, ItemsSelectHarnessProps { snap });
    dom.provide_root_context(Arc::clone(&services));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);

    // 1. BNT NFT renders as a proper card (`data-aeon-part="bnt-item-card"`) with non-zero layout.
    let nft_card = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-part") == Some("bnt-item-card"))
        .expect("BNT NFT must render as bnt-item-card")
        .id;
    let nft_rect = session.layout.get(nft_card).expect("nft layout").abs_rect;
    assert!(nft_rect.width >= 80.0 && nft_rect.height >= 80.0, "BNT NFT card collapsed: {nft_rect:?}");

    // 2. BNT token has a selectable checkbox that updates the bottom action dock.
    let tok_cb = find_by_aria_label(&session, "Select GOLD");
    click_node(&mut session, tok_cb);
    let send_btn = find_by_aria_label(&session, "Send (1)");
    assert_eq!(session.tree.get(send_btn).unwrap().attr("title"), Some("Send 1 collectables"));

    // 3. Clicking the BNT token opens BntAssetDetails immediately.
    let tok_btn = find_by_aria_label(&session, "GOLD, 250, BNT. Open");
    click_node(&mut session, tok_btn);
    assert_eq!(
        test_attr(&session, "data-test-nav-child"),
        format!("Some(BntAssetDetails(\"{tok_id}\"))")
    );

    // 4. Clicking the BNT NFT card opens BntAssetDetails for the NFT.
    let nft_main = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.attr("class")
                .is_some_and(|c| c.contains("collectable-main"))
        })
        .expect("BNT NFT card main button")
        .id;
    click_node(&mut session, nft_main);
    assert_eq!(
        test_attr(&session, "data-test-nav-child"),
        format!("Some(BntAssetDetails(\"{nft_id}\"))")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[component]
fn DetailsAndSendHarness(snap: WalletSnapshot, show_send: bool) -> Element {
    let nav_child = use_signal(|| Option::<NavChild>::None);
    let dock_spec = use_signal(|| Option::<DockSpec>::None);
    let dock_trigger = use_signal(DockTrigger::default);
    let toast = use_signal(|| Option::<handcash_app::machines::ToastNotice>::None);
    let css = &*SCOPED_SHEETS;
    let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());
    let mut fx = handcash_app::state::FxRates::default();
    fx.usd_per_bsv = 50.0;
    fx.per_bsv.insert("usd".into(), 50.0);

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
                    if show_send {
                        handcash_app::ui::send::SendPanel {
                            snap,
                            initial_recipient: Some("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".to_string()),
                            fiat_code: handcash_app::machines::FiatCode::Usd,
                            fx_rates: fx,
                            nav_child,
                            dock_spec,
                            dock_trigger,
                            toast,
                        }
                    } else {
                        handcash_app::ui::collectables::CollectableDetailsPanel {
                            outpoint: "alpha.0".to_string(),
                            chain: "main".to_string(),
                            snap,
                            nav_child,
                            dock_spec,
                            dock_trigger,
                            toast,
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn item_details_has_open_in_market_and_no_in_app_listing_and_send_defaults_to_usd() {
    let dir = std::env::temp_dir().join(format!(
        "hc-aeon-details-send-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).expect("open test services");
    let snap = sample_snapshot();

    // 1. CollectableDetailsPanel: has Open in Market button, icons, and zero in-app listing box.
    let dom = VirtualDom::new_with_props(
        DetailsAndSendHarness,
        DetailsAndSendHarnessProps { snap: snap.clone(), show_send: false },
    );
    dom.provide_root_context(Arc::clone(&services));
    let session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);

    let market_btn = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-part") == Some("open-in-market"))
        .expect("CollectableDetailsPanel must have Open in Market button")
        .id;
    let market_rect = session.layout.get(market_btn).expect("market btn layout").abs_rect;
    assert!(market_rect.width > 40.0 && market_rect.height > 18.0, "Open in Market button invalid layout: {market_rect:?}");

    let has_in_app_listing = session
        .tree
        .nodes
        .iter()
        .flatten()
        .any(|n| n.attr("data-aeon-part") == Some("market-offer"));
    assert!(!has_in_app_listing, "in-app listing box must be removed");

    // Hero media keeps 96x96 dimensions (not clobbered by .collectable-media width:100%).
    let hero_media = find_class(&session, "collectable-media-md");
    let media_rect = session.layout.get(hero_media).expect("hero media layout").abs_rect;
    assert!((media_rect.width - 96.0).abs() <= 2.0 && (media_rect.height - 96.0).abs() <= 2.0, "hero media should be 96x96, got {media_rect:?}");

    // 2. SendPanel defaults to USD (data-active on USD toggle).
    let dom_send = VirtualDom::new_with_props(
        DetailsAndSendHarness,
        DetailsAndSendHarnessProps { snap, show_send: true },
    );
    dom_send.provide_root_context(Arc::clone(&services));
    let send_session = AeonNativeSession::from_virtual_dom(dom_send, 1120.0, 760.0);
    let usd_active = send_session
        .tree
        .nodes
        .iter()
        .flatten()
        .any(|n| {
            n.attr("class").is_some_and(|c| c.contains("send-currency-opt"))
                && n.attr("data-active").is_some()
                && n.attr("aria-pressed") == Some("true")
        });
    assert!(usd_active, "SendPanel must default to USD active");

    // 3. NavChild::parent_section maps every child to its canonical TS parent section
    assert_eq!(
        NavChild::PaymentDetails("tx:1".into()).parent_section(),
        handcash_app::machines::NavSection::Activity
    );
    assert_eq!(
        NavChild::CollectableDetails("alpha.0".into()).parent_section(),
        handcash_app::machines::NavSection::Collectables
    );
    assert_eq!(
        NavChild::BntAssetDetails("nft-1".into()).parent_section(),
        handcash_app::machines::NavSection::Collectables
    );
    assert_eq!(
        NavChild::FriendDetails("f1".into()).parent_section(),
        handcash_app::machines::NavSection::Friends
    );
    assert_eq!(
        NavChild::AppDetails("app.io".into()).parent_section(),
        handcash_app::machines::NavSection::Apps
    );

    // 4. BntAssetDetailsPanel registers the unified Burn / Save image / Send item action bar
    #[derive(Clone, PartialEq)]
    struct BntDockHarnessProps {
        snap: WalletSnapshot,
    }
    #[component]
    fn BntDockHarness(props: BntDockHarnessProps) -> Element {
        let css = &*SCOPED_SHEETS;
        let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());
        let nav_child = use_signal(|| Some(NavChild::BntAssetDetails("bntnft_asset_1".to_string())));
        let dock_spec = use_signal(|| Option::<DockSpec>::None);
        let dock_trigger = use_signal(DockTrigger::default);
        let toast = use_signal(|| Option::<handcash_app::machines::ToastNotice>::None);
        let active_dock = dock_spec.read().clone();
        rsx! {
            style { "{css}" }
            style { "{theme}" }
            div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark", style: "width: 1120px; height: 760px; display: flex; flex-direction: column;",
                div { class: "wallet-nav-titlebar", "data-has-crumbs": "",
                    div { class: "wallet-nav-titlebar-pill",
                        if let Some(spec) = active_dock {
                            handcash_app::ui::chrome::WalletActionBarNav { spec, trigger: dock_trigger }
                        }
                    }
                }
                handcash_app::ui::collectables_extra::BntAssetDetailsPanel {
                    asset_id: "bntnft_asset_1".to_string(),
                    chain: "main".to_string(),
                    snap: props.snap.clone(),
                    nav_child,
                    dock_spec,
                    dock_trigger,
                    toast,
                }
            }
        }
    }
    let mut bnt_snap = sample_snapshot();
    let mut bnt_assets = (*bnt_snap.bnt_assets).clone();
    bnt_assets.push(handcash_app::bnt_native::SnapshotBntAsset {
        asset_id: "bntnft_asset_1".into(),
        kind: "item".into(),
        mode: "direct".into(),
        sym: None,
        name: Some("Cosmic Fox #1".into()),
        dec: 0,
        collection: Some("c1".repeat(32)),
        issuers: vec![],
        balance: "1".into(),
        locked: None,
        outputs: 1,
        authority: false,
        deploy: format!("{}_0", "d".repeat(64)),
        image_url: Some("data:image/png;base64,iVBORw0KGgo=".into()),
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
    });
    bnt_snap.bnt_assets = Arc::new(bnt_assets);
    let dom_bnt = VirtualDom::new_with_props(BntDockHarness, BntDockHarnessProps { snap: bnt_snap });
    dom_bnt.provide_root_context(Arc::clone(&services));
    let mut bnt_session = AeonNativeSession::from_virtual_dom(dom_bnt, 1120.0, 760.0);
    bnt_session.sync();
    let dock_buttons: Vec<String> = bnt_session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| n.attr("class").is_some_and(|c| c.contains("wallet-nav-tab")))
        .filter_map(|n| n.attr("aria-label").map(ToString::to_string))
        .collect();
    assert_eq!(dock_buttons, vec!["Burn item", "Save image", "Send item"]);

    // Verify all 3 docked action buttons have clean non-overlapping row rects in titlebar pill
    let dock_rects: Vec<aeon_native::Rect> = bnt_session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "wallet-nav-tab")))
        .filter_map(|n| bnt_session.layout.get(n.id).map(|l| l.abs_rect))
        .collect();
    assert_eq!(dock_rects.len(), 3);
    for r in &dock_rects {
        assert!(r.width >= 40.0 && r.height >= 20.0, "dock button collapsed: {r:?}");
    }
    assert!(dock_rects[0].x + dock_rects[0].width <= dock_rects[1].x + 0.5, "dock buttons 0/1 overlap: {dock_rects:?}");
    assert!(dock_rects[1].x + dock_rects[1].width <= dock_rects[2].x + 0.5, "dock buttons 1/2 overlap: {dock_rects:?}");

    let _ = std::fs::remove_dir_all(&dir);
}
