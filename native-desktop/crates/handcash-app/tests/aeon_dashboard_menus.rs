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
