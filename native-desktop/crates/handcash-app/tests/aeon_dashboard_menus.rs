#![cfg(feature = "aeon")]

use aeon_dioxus::use_aeon_machine;
use aeon_native::{AeonNativeSession, NodeId};
use dioxus::{html::input_data::MouseButton, prelude::*};
use handcash_app::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use handcash_app::machines::{DisplayCurrency, FiatCode, NavChild, NavSection, ToastNotice};
use handcash_app::state::{AcceptedCoins, AppServices, FxRates, SessionSummary, WalletSnapshot};
use handcash_app::theme::{
    build_theme_override_css, AppearancePreference, HandCashThemeProvider, ResolvedTheme,
};
use handcash_app::ui::dashboard::Dashboard;
use handcash_machines::app::AppMachine;

fn sample_profile(account_index: u32, account_id: &str, handle: &str) -> SessionSummary {
    SessionSummary {
        handle: handle.to_string(),
        chain: "main".to_string(),
        address: format!("1TestAddr{account_index}"),
        identity_key: format!("02{:064x}", account_index + 1),
        account_id: account_id.to_string(),
        account_index,
        toolbox_db_name: format!("wallet_{account_index}"),
        generation: account_index as u64 + 1,
        has_mnemonic: true,
        derivation: "bip44".to_string(),
    }
}

#[component]
fn DashboardMenuHarness() -> Element {
    let mut profile = use_signal(|| sample_profile(0, "main:02account0", "acct0"));
    let app_machine = use_aeon_machine::<AppMachine>();
    let snapshot = use_signal(WalletSnapshot::default);
    let nav_section = use_signal(|| NavSection::Activity);
    let nav_child = use_signal(|| Option::<NavChild>::None);
    let currency = use_signal(|| DisplayCurrency::Usd);
    let fiat_code = use_signal(|| FiatCode::Usd);
    let fx_rates = use_signal(FxRates::default);
    let accepted_coins = use_signal(|| AcceptedCoins::Bitcoin);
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
                    style: "width: 1120px; height: 760px; display: flex; flex-direction: column;",
                    button {
                        id: "test-switch-account",
                        style: "height: 24px; width: 120px;",
                        onclick: move |_| {
                            profile.set(sample_profile(1, "main:03account1", "acct1"));
                        },
                        "Switch"
                    }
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

fn find_by_id(session: &AeonNativeSession, id: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("id") == Some(id))
        .map(|n| n.id)
}

fn find_by_class(session: &AeonNativeSession, class: &str) -> NodeId {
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

#[test]
fn account_and_fiat_menus_stay_open_after_account_switch() {
    let dir = std::env::temp_dir().join(format!(
        "hc-aeon-dashboard-menus-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).expect("open test services");
    let dom = VirtualDom::new(DashboardMenuHarness);
    dom.provide_root_context(services);
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);

    // Switch to a second account (changes display_profile.account_id).
    let switch_btn = find_by_id(&session, "test-switch-account").expect("switch button");
    click_node(&mut session, switch_btn);

    // Account menu must open and remain open after switching accounts.
    let account_trigger = find_by_class(&session, "wallet-hero-identity");
    click_node(&mut session, account_trigger);
    assert!(
        find_by_id(&session, "wallet-account-dropdown").is_some(),
        "wallet-account-dropdown should stay open after switching accounts"
    );

    // Fiat menu must also open and remain open, then toggle closed on a second click.
    let fiat_trigger = find_by_class(&session, "fiat-currency-trigger");
    click_node(&mut session, fiat_trigger);
    assert!(
        find_by_id(&session, "fiat-currency-dropdown").is_some(),
        "fiat-currency-dropdown should stay open after switching accounts"
    );

    let fiat_trigger_again = find_by_class(&session, "fiat-currency-trigger");
    click_node(&mut session, fiat_trigger_again);
    assert!(
        find_by_id(&session, "fiat-currency-dropdown").is_none(),
        "fiat-currency-dropdown should close on second click"
    );

    let _ = std::fs::remove_dir_all(dir);
}

fn collect_all_text(session: &AeonNativeSession, root: NodeId) -> String {
    let mut out = String::new();
    fn walk(tree: &aeon_native::AeonTree, id: NodeId, out: &mut String) {
        if let Some(node) = tree.get(id) {
            if let Some(t) = node.text() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(t);
            }
            for &child in &node.children {
                walk(tree, child, out);
            }
        }
    }
    walk(&session.tree, root, &mut out);
    out
}

#[test]
fn newly_created_account_appears_immediately_in_account_menu() {
    let dir = std::env::temp_dir().join(format!(
        "hc-aeon-create-account-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).expect("open test services");
    // File-only / offline mode exercises the synchronous local create path without hitting remote hosts.
    services.set_network_disabled(true);
    let (_a0, _) = services
        .create_vault("alice", "TestPass123!", "main")
        .expect("create vault");
    let dom = VirtualDom::new(handcash_app::ui::HandCashApp);
    dom.provide_root_context(services.clone());
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);

    // Open account menu
    let trigger = find_by_class(&session, "wallet-hero-identity");
    click_node(&mut session, trigger);
    let dropdown_before = find_by_id(&session, "wallet-account-dropdown").expect("dropdown open");
    let before_text = collect_all_text(&session, dropdown_before);
    assert_eq!(services.list_vault_accounts().len(), 1);
    assert!(before_text.contains("Primary"), "expected Primary, got: {before_text}");

    // Click '+ Add wallet'
    let create_btn = find_by_class(&session, "wallet-account-create");
    click_node(&mut session, create_btn);
    assert_eq!(services.list_vault_accounts().len(), 2);
    assert_eq!(services.read_snapshot().vault_accounts.len(), 2);

    // Reopen account menu if it closed
    if find_by_id(&session, "wallet-account-dropdown").is_none() {
        let trigger2 = find_by_class(&session, "wallet-hero-identity");
        click_node(&mut session, trigger2);
    }
    let dropdown_after = find_by_id(&session, "wallet-account-dropdown").expect("dropdown reopened");
    let after_text = collect_all_text(&session, dropdown_after);
    assert!(after_text.contains("Wallet 1"), "expected Wallet 1 in dropdown, got: {after_text}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn background_added_account_updates_snapshot_and_re_renders_open_menu() {
    let dir = std::env::temp_dir().join(format!(
        "hc-aeon-live-account-list-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).expect("open test services");
    services.set_network_disabled(true);
    let (_a0, _) = services
        .create_vault("alice", "TestPass123!", "main")
        .expect("create vault");
    let snap_before = services.read_snapshot();
    assert_eq!(snap_before.vault_accounts.len(), 1);

    let dom = VirtualDom::new(handcash_app::ui::HandCashApp);
    dom.provide_root_context(services.clone());
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);

    // Open the account switcher dropdown (only Primary is listed).
    let trigger = find_by_class(&session, "wallet-hero-identity");
    click_node(&mut session, trigger);
    let dropdown_before = find_by_id(&session, "wallet-account-dropdown").expect("dropdown open");
    let before_text = collect_all_text(&session, dropdown_before);
    assert!(!before_text.contains("Wallet 1"), "unexpected Wallet 1 before discovery: {before_text}");

    // Simulate a peer / background holding discovery adding Wallet 1 without clicking '+'.
    let (master_ik, ik1) = {
        let guard = services.session.lock().unwrap();
        let active = guard.as_ref().unwrap();
        (
            active.vault.record.identity_key.clone(),
            active.vault.master.account_identity_key(1).unwrap(),
        )
    };
    let store_key = format!("{}{master_ik}", handcash_app::state::VAULT_ACCOUNTS_PREFIX);
    let doc = serde_json::json!({
        "version": 1,
        "masterIdentityKey": master_ik,
        "activeIndex": 0,
        "accounts": [
            { "index": 0, "name": "Primary", "identityKey": master_ik, "holding": { "kind": "here", "seq": 1 } },
            { "index": 1, "name": "Wallet 1", "identityKey": ik1, "holding": { "kind": "elsewhere", "seq": 1, "deviceId": "dev-b" } }
        ]
    });
    assert!(services.durable.set(&store_key, &doc.to_string(), false));
    services.notify_snapshot_changed();

    // WalletSnapshot equality must detect the vault_accounts delta so HandCashApp does not drop it.
    let snap_after = services.read_snapshot();
    assert_ne!(snap_before, snap_after, "WalletSnapshot must differ when vault_accounts changes");
    assert_eq!(snap_after.vault_accounts.len(), 2);
    assert!(!snap_after.vault_accounts[1].held_here);

    // Re-open / re-query the dropdown: Wallet 1 must appear with 'On another device' without hitting '+'.
    let trigger_close = find_by_class(&session, "wallet-hero-identity");
    click_node(&mut session, trigger_close);
    let trigger_reopen = find_by_class(&session, "wallet-hero-identity");
    click_node(&mut session, trigger_reopen);
    let dropdown_after = find_by_id(&session, "wallet-account-dropdown").expect("dropdown open");
    let after_text = collect_all_text(&session, dropdown_after);
    assert!(after_text.contains("Wallet 1"), "expected Wallet 1 in dropdown, got: {after_text}");
    assert!(
        after_text.contains("On another device"),
        "expected 'On another device' subtitle, got: {after_text}"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn apps_focused_tile_panel_and_app_details_are_visible_across_viewports() {
    use handcash_app::state::ConnectedAppRecord;

    for &(vw, vh) in &[(1120.0_f32, 760.0_f32), (420.0_f32, 760.0_f32)] {
        let dir = std::env::temp_dir().join(format!(
            "hc-aeon-apps-panel-{}-{}-{}",
            vw as u32,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let services = AppServices::open_in(dir.clone(), false).expect("open test services");
        services.set_network_disabled(true);
        let (_a0, _) = services
            .create_vault("alice", "TestPass123!", "main")
            .expect("create vault");
        for (i, (origin, name)) in [
            ("https://brc-cloud.handcash.io", "BRC Cloud Conformance"),
            ("https://market.handcash.io", "HandCash Market"),
            ("https://app3.example.com", "App Three"),
            ("https://app4.example.com", "App Four"),
            ("https://app5.example.com", "App Five"),
            ("https://app6.example.com", "App Six"),
        ]
        .into_iter()
        .enumerate()
        {
            services
                .save_connected_app(ConnectedAppRecord {
                    origin: origin.into(),
                    name: name.into(),
                    connected_at: 1_700_000_000_000 + i as i64,
                    accept_incoming_funds: Some(i == 0),
                    expires_at: None,
                    origin_bound_in_app: false,
                })
                .expect("save connected app");
        }

        let dom = VirtualDom::new(handcash_app::ui::HandCashApp);
        dom.provide_root_context(services.clone());
        let mut session = AeonNativeSession::from_virtual_dom(dom, vw, vh);

        // Click the Apps tab.
        let apps_tab = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                n.tag() == Some("button")
                    && n.attr("role") == Some("tab")
                    && (n.attr("title") == Some("Connect")
                        || n.attr("aria-label") == Some("Connect")
                        || collect_all_text(&session, n.id).contains("Connect"))
                    && session
                        .layout
                        .get(n.id)
                        .is_some_and(|l| l.abs_rect.width > 10.0 && l.abs_rect.height > 10.0)
            })
            .unwrap_or_else(|| {
                let tabs: Vec<_> = session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .filter(|n| n.attr("role") == Some("tab"))
                    .map(|n| (n.id, n.attr("title"), collect_all_text(&session, n.id), session.layout.get(n.id).map(|l| l.abs_rect)))
                    .collect();
                panic!("[{vw}x{vh}] Apps tab not found; tabs={tabs:?}");
            })
            .id;
        click_node(&mut session, apps_tab);

        // Click the first peer app tile to focus/expand it.
        let peer_tile = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                n.attr("data-aeon-part") == Some("tile")
                    && n.attr("data-kind") == Some("peer")
                    && session
                        .layout
                        .get(n.id)
                        .is_some_and(|l| l.abs_rect.width > 10.0 && l.abs_rect.height > 10.0)
            })
            .expect("peer app tile")
            .id;
        click_node(&mut session, peer_tile);

        // Inspect focused cell, panel, body, label, and actions.
        let focused_cell = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                n.attr("data-aeon-part") == Some("cell")
                    && n.attr("data-aeon-state") == Some("focused")
            })
            .expect("focused app cell")
            .id;
        let panel = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("data-aeon-part") == Some("panel"))
            .expect("expanded app panel")
            .id;
        let body = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("data-aeon-part") == Some("body"))
            .expect("expanded app panel body")
            .id;
        let label = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("data-aeon-part") == Some("label"))
            .expect("expanded app panel label")
            .id;
        // When WalletActionDock is mounted (inside Dashboard), actions render in the nav dock
        // (`role="group" aria-label="App actions"`) instead of inline `data-aeon-part="actions"`.
        let actions = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                (n.attr("data-aeon-part") == Some("actions")
                    || (n.attr("role") == Some("group")
                        && n.attr("aria-label") == Some("App actions")))
                    && session
                        .layout
                        .get(n.id)
                        .is_some_and(|l| l.abs_rect.width > 0.0 && l.abs_rect.height > 0.0)
            })
            .expect("expanded app panel or docked App actions")
            .id;

        let cell_r = session.layout.get(focused_cell).unwrap().abs_rect;
        let panel_r = session.layout.get(panel).unwrap().abs_rect;
        let body_r = session.layout.get(body).unwrap().abs_rect;
        let label_r = session.layout.get(label).unwrap().abs_rect;
        let actions_r = session.layout.get(actions).unwrap().abs_rect;
        eprintln!(
            "[{vw}x{vh}] cell={cell_r:?} panel={panel_r:?} body={body_r:?} label={label_r:?} actions={actions_r:?}"
        );
        assert!(
            cell_r.width >= 200.0,
            "[{vw}x{vh}] focused cell must span 3 columns (~228px), got {cell_r:?}"
        );
        assert!(
            panel_r.width >= 200.0 && panel_r.height >= 64.0,
            "[{vw}x{vh}] expanded panel must fill focused cell, got {panel_r:?}"
        );
        assert!(
            body_r.width >= 100.0 && body_r.height >= 36.0,
            "[{vw}x{vh}] selected app panel body must be visible, got {body_r:?}"
        );
        assert!(
            label_r.width >= 80.0 && label_r.height >= 12.0,
            "[{vw}x{vh}] selected app label must be visible, got {label_r:?}"
        );
        assert!(
            actions_r.width >= 80.0 && actions_r.height >= 18.0,
            "[{vw}x{vh}] selected app action buttons must be visible, got {actions_r:?}"
        );
        // Body must sit strictly inside the panel bounds (not clipped out).
        assert!(
            body_r.x >= panel_r.x - 1.0
                && body_r.x + body_r.width <= panel_r.x + panel_r.width + 1.0
                && body_r.y >= panel_r.y - 1.0
                && body_r.y + body_r.height <= panel_r.y + panel_r.height + 1.0,
            "[{vw}x{vh}] body {body_r:?} clipped outside panel {panel_r:?}"
        );
        // Idle sibling cells must stay 72x72 and never overlap the focused 3-column cell.
        let idle_cells: Vec<_> = session
            .tree
            .nodes
            .iter()
            .flatten()
            .filter(|n| {
                n.attr("data-aeon-part") == Some("cell")
                    && n.attr("data-aeon-state") == Some("idle")
            })
            .filter_map(|n| session.layout.get(n.id).map(|l| l.abs_rect))
            .collect();
        assert!(!idle_cells.is_empty(), "[{vw}x{vh}] expected idle sibling cells");
        for r in &idle_cells {
            assert!(
                (r.width - 72.0).abs() <= 1.0 && (r.height - 72.0).abs() <= 1.0,
                "[{vw}x{vh}] idle cell must remain 72x72, got {r:?}"
            );
            let overlaps_focused = r.x < cell_r.x + cell_r.width - 1.0
                && r.x + r.width > cell_r.x + 1.0
                && r.y < cell_r.y + cell_r.height - 1.0
                && r.y + r.height > cell_r.y + 1.0;
            assert!(
                !overlaps_focused,
                "[{vw}x{vh}] idle cell {r:?} overlaps focused cell {cell_r:?}"
            );
        }

        // Click Manage button inside actions to open AppDetailsPanel.
        let manage_btn = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                n.tag() == Some("button")
                    && collect_all_text(&session, n.id).contains("Manage")
                    && session
                        .layout
                        .get(n.id)
                        .is_some_and(|l| l.abs_rect.width > 10.0 && l.abs_rect.height > 10.0)
            })
            .expect("Manage button in expanded panel")
            .id;
        click_node(&mut session, manage_btn);
        for _ in 0..4 {
            session.sync();
        }

        let details_title = find_by_id(&session, "app-details-title").expect("AppDetailsPanel title");
        let details_title_r = session.layout.get(details_title).unwrap().abs_rect;
        assert!(
            details_title_r.width >= 40.0 && details_title_r.height >= 12.0,
            "[{vw}x{vh}] AppDetailsPanel title must be visible, got {details_title_r:?}"
        );
        let details_root = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("data-aeon-scope") == Some("app-details"))
            .expect("app-details root")
            .id;
        let details_r = session.layout.get(details_root).unwrap().abs_rect;
        assert!(
            details_r.width >= 200.0 && details_r.height >= 100.0,
            "[{vw}x{vh}] AppDetailsPanel must have visible bounds, got {details_r:?}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn dashboard_preserves_child_dock_actions_after_effects_settle() {
    use handcash_app::state::{ConnectedAppRecord, ItemCardRow};
    use std::sync::Arc;

    let dir = std::env::temp_dir().join(format!(
        "hc-aeon-dock-persist-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let services = AppServices::open_in(dir.clone(), false).expect("open test services");
    services.set_network_disabled(true);
    let (_a0, _) = services
        .create_vault("alice", "TestPass123!", "main")
        .expect("create vault");
    services
        .save_connected_app(ConnectedAppRecord {
            origin: "https://market.handcash.io".into(),
            name: "HandCash Market".into(),
            connected_at: 1_700_000_000_000,
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        })
        .expect("save connected app");

    let op = format!("{:064x}.0", 1);
    let mut snap = WalletSnapshot::default();
    snap.items = Arc::new(vec![ItemCardRow {
        outpoint: op.clone(),
        origin_outpoint: op.clone(),
        basket: "1sat".into(),
        name: "Golden Ticket".into(),
        mime: "image/png".into(),
        authenticity_status: "brc150".into(),
        authenticity_reason: None,
        verified_at_ms: Some(0),
        issuer_key: None,
        art_blob_hash: None,
        sort_key: 1,
    }]);

    #[derive(Clone, PartialEq)]
    struct DockPersistProps {
        snap: WalletSnapshot,
        op: String,
    }

    #[component]
    fn DockPersistHarness(props: DockPersistProps) -> Element {
        let app_machine = use_aeon_machine::<AppMachine>();
        let snapshot = use_signal(|| props.snap.clone());
        let nav_section = use_signal(|| NavSection::Collectables);
        let mut nav_child = use_signal(|| Option::<NavChild>::None);
        let currency = use_signal(|| DisplayCurrency::Usd);
        let fiat_code = use_signal(|| FiatCode::Usd);
        let fx_rates = use_signal(FxRates::default);
        let accepted_coins = use_signal(|| AcceptedCoins::Bitcoin);
        let appearance = use_signal(|| AppearancePreference::Dark);
        let toast = use_signal(|| Option::<ToastNotice>::None);
        let fresh_mnemonic = use_signal(|| Option::<String>::None);
        let css = &*SCOPED_SHEETS;
        let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());
        let op_open = props.op.clone();
        let op_send = props.op.clone();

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
                        div { style: "display: flex; gap: 4px; height: 24px;",
                            button {
                                id: "open-item",
                                onclick: move |_| nav_child.set(Some(NavChild::CollectableDetails(op_open.clone()))),
                                "Open Item"
                            }
                            button {
                                id: "open-send",
                                onclick: move |_| nav_child.set(Some(NavChild::SendCollectable(op_send.clone()))),
                                "Open Send"
                            }
                            button {
                                id: "open-app",
                                onclick: move |_| nav_child.set(Some(NavChild::AppDetails("https://market.handcash.io".into()))),
                                "Open App"
                            }
                        }
                        Dashboard {
                            profile: sample_profile(0, "main:02account0", "acct0"),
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

    let dom = VirtualDom::new_with_props(DockPersistHarness, DockPersistProps { snap, op });
    dom.provide_root_context(services);
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);
    for _ in 0..4 {
        session.sync();
    }

    let has_group = |s: &AeonNativeSession, label: &str| -> bool {
        s.tree.nodes.iter().flatten().any(|n| {
            n.attr("role") == Some("group") && n.attr("aria-label") == Some(label)
        })
    };

    // 1. Open CollectableDetails: Burn / Send actions must stay mounted after effects settle.
    let open_item = find_by_id(&session, "open-item").expect("open-item button");
    click_node(&mut session, open_item);
    for _ in 0..6 {
        session.sync();
    }
    assert!(
        has_group(&session, "Collectable actions"),
        "CollectableDetails dock actions must survive Dashboard effects"
    );

    // 2. Switch directly to another docked child (SendCollectable): Cancel / Review must survive.
    let open_send = find_by_id(&session, "open-send").expect("open-send button");
    click_node(&mut session, open_send);
    for _ in 0..6 {
        session.sync();
    }
    assert!(
        has_group(&session, "Collectable send actions"),
        "SendCollectable dock actions must survive Dashboard effects"
    );

    // 3. Switch to AppDetails: Open / Disconnect actions must survive.
    let open_app = find_by_id(&session, "open-app").expect("open-app button");
    click_node(&mut session, open_app);
    for _ in 0..6 {
        session.sync();
    }
    assert!(
        has_group(&session, "App actions"),
        "AppDetails dock actions must survive Dashboard effects"
    );

    let _ = std::fs::remove_dir_all(dir);
}
