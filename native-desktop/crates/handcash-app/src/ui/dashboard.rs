// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of `src/components/Dashboard.tsx` and `src/components/WalletNav.tsx`,
//! with child-flow CTAs baked directly into `.wallet-nav-titlebar-tabs[data-permission=""]`
//! via `WalletActionBarNav`.

use crate::browser_tabs::BrowserTabsStore;
use crate::icons::{
    ActivityIcon, AppsIcon, BackIcon, ChainMark, CodeIcon, CoinGlyphIcon, CollectablesIcon,
    FilterIcon, FriendsIcon, IdentityIcon, MessagesIcon, PersonAddIcon, ReceiveIcon,
    SendIcon, SettingsIcon, SwapIcon, ViewGridIcon,
};
use crate::machines::{
    session_to_wallet_profile, DisplayCurrency, FiatCode, MarketCoin, NavChild, NavSection,
    PaymentFilters, ToastNotice,
};
use crate::state::{
    copy_to_clipboard, format_bsv, format_coin, format_fiat_value, AcceptedCoins, AppServices,
    FxRates, LabFeature, SessionSummary, WalletSnapshot,
};
use crate::theme::AppearancePreference;
use crate::ui::chrome::{WalletActionBarFooter, WalletActionBarNav};
use crate::ui::{
    activity, apps, chrome, collectables, collectables_extra, friends, panels, permissions,
    primitives, send, side,
};
use aeon_dioxus::{use_aeon_machine, AeonMachineHandle};
use aeon_ui::button;
use dioxus::prelude::*;
use handcash_machines::app::{AppEvent, AppMachine};
use handcash_machines::wallet_account_menu::{
    WalletAccountMenuEvent, WalletAccountMenuMachine, WalletAccountMenuState,
};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const fn nav_section_bit(section: NavSection) -> u8 {
    match section {
        NavSection::Activity => 1 << 0,
        NavSection::Apps => 1 << 1,
        NavSection::Collectables => 1 << 2,
        NavSection::Friends => 1 << 3,
        NavSection::Identity => 1 << 4,
        NavSection::Settings => 1 << 5,
    }
}

/// Per-tab search query signals kept isolated so typing in one section does
/// not re-render hidden keep-alive panels in other sections.
#[derive(Clone, Copy)]
struct SectionSearchSignals {
    collectables: Signal<String>,
    friends: Signal<String>,
    apps: Signal<String>,
}

impl SectionSearchSignals {
    fn new() -> Self {
        Self {
            collectables: Signal::new(String::new()),
            friends: Signal::new(String::new()),
            apps: Signal::new(String::new()),
        }
    }

    fn clear_all(&mut self) {
        if !self.collectables.peek().is_empty() {
            self.collectables.set(String::new());
        }
        if !self.friends.peek().is_empty() {
            self.friends.set(String::new());
        }
        if !self.apps.peek().is_empty() {
            self.apps.set(String::new());
        }
    }
}

/// Isolates `open_menu` subscription to the `.wallet-hero` wrapper so opening or
/// closing a dropdown never re-renders the full `Dashboard` and active tab panel.
#[component]
fn WalletHeroFrame(open_menu: Signal<Option<&'static str>>, children: Element) -> Element {
    let menu_open_attr = if matches!(*open_menu.read(), Some("account" | "fiat")) {
        Some("true")
    } else {
        None
    };
    rsx! {
        div {
            class: "panel wallet-hero",
            "data-aeon-scope": "wallet-hero",
            "data-aeon-shell": "wide",
            "data-menu-open": menu_open_attr,
            {children}
        }
    }
}

/// 1:1 port of `src/components/Dashboard.tsx`.
#[component]
pub fn Dashboard(
    profile: SessionSummary,
    app_machine: AeonMachineHandle<AppMachine>,
    mut snapshot: Signal<WalletSnapshot>,
    mut nav_section: Signal<NavSection>,
    mut nav_child: Signal<Option<NavChild>>,
    mut currency: Signal<DisplayCurrency>,
    fiat_code: Signal<FiatCode>,
    fx_rates: Signal<FxRates>,
    accepted_coins: Signal<AcceptedCoins>,
    appearance: Signal<AppearancePreference>,
    mut toast: Signal<Option<ToastNotice>>,
    mut fresh_mnemonic: Signal<Option<String>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let account_chart = use_aeon_machine::<WalletAccountMenuMachine>();
    use_hook(|| {
        if let Some(saved_viewed) = services.persisted_viewed_account_index() {
            let signing_index = services
                .current_session_summary()
                .map(|s| s.account_index)
                .unwrap_or(profile.account_index);
            let exists = services
                .list_vault_accounts()
                .iter()
                .any(|a| a.index == saved_viewed);
            if saved_viewed != signing_index && exists {
                account_chart.send(WalletAccountMenuEvent::View {
                    account_index: Some(saved_viewed),
                });
            }
        }
    });
    let mut open_menu = use_signal(|| Option::<&'static str>::None);
    use_context_provider(|| chrome::OpenMenuSignal(open_menu));
    let mut active_coin = use_signal(MarketCoin::default);
    let action_dock = use_hook(chrome::WalletActionDock::new);
    let mut dock_spec = action_dock.spec;
    let dock_trigger = action_dock.trigger;
    use_context_provider(|| action_dock);
    let mut local_approval = permissions::use_local_approval_slot();
    use_context_provider(|| local_approval);
    let last_dock_child = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Option::<NavChild>::None)));
    let collection_view = use_signal(|| services.load_collection_view());
    let mut activity_filters_open = use_signal(|| false);
    let mut activity_filters = use_signal(PaymentFilters::default);
    let mut section_queries = use_hook(SectionSearchSignals::new);
    let mut collectables_query = section_queries.collectables;
    let mut friends_query = section_queries.friends;
    let mut apps_query = section_queries.apps;
    let mut browser_tabs = use_hook(|| Signal::new(BrowserTabsStore::new()));
    #[cfg(feature = "aeon-servo")]
    let servo_host = try_use_context::<crate::servo_browser::ServoBrowserHost>();
    use_effect(move || {
        if let Some(NavChild::AppBrowser { origin, name, url }) = nav_child.read().clone() {
            if !origin.trim().is_empty() || !url.trim().is_empty() {
                browser_tabs.write().open_tab(origin, name, url);
            }
        }
    });
    let mut selected_collectables = use_signal(BTreeSet::<String>::new);
    let mut selected_bnt = use_signal(BTreeSet::<String>::new);
    let mut apps_focused_tile = use_signal(|| Option::<String>::None);
    let mounted_sections = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(nav_section_bit(*nav_section.peek()))));
    let last_display_account =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(profile.account_id.clone())));
    let last_readonly_fetch =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Option::<u32>::None)));
    let taking_viewed = use_hook(|| Arc::new(AtomicBool::new(false)));
    let auto_lock_tracker = use_hook(|| {
        Arc::new(std::sync::Mutex::new(crate::state::AutoLockTracker::new(
            crate::state::now_ms() as u64,
        )))
    });
    let svc_autolock = Arc::clone(&services);
    let tracker_autolock = Arc::clone(&auto_lock_tracker);
    let mut nav_child_autolock = nav_child;
    use_hook(move || {
        let rt = svc_autolock.engine.runtime_handle().clone();
        spawn(async move {
            loop {
                if rt
                    .spawn(async { tokio::time::sleep(std::time::Duration::from_secs(15)).await })
                    .await
                    .is_err()
                {
                    break;
                }
                if svc_autolock.current_session_summary().is_none() {
                    break;
                }
                let now = crate::state::now_ms() as u64;
                let should_lock = tracker_autolock
                    .lock()
                    .ok()
                    .is_some_and(|t| t.should_lock(now, true, svc_autolock.should_auto_unlock()));
                if should_lock {
                    svc_autolock.lock();
                    nav_child_autolock.set(None);
                    app_machine.send(AppEvent::Lock);
                    break;
                }
            }
        });
    });

    let snap = snapshot.read().clone();
    let live_profile = services
        .current_session_summary()
        .unwrap_or_else(|| profile.clone());
    let viewed_index = account_chart
        .context()
        .viewed_account_index
        .filter(|&idx| {
            services.persisted_viewed_account_index() == Some(idx)
                && idx != live_profile.account_index
        });
    let viewed_profile = viewed_index.and_then(|idx| services.view_account_summary(idx));
    let is_viewing = viewed_profile.is_some();
    let display_profile = viewed_profile.unwrap_or_else(|| live_profile.clone());

    let active_held_here = !snap
        .vault_accounts
        .iter()
        .any(|r| r.index == live_profile.account_index && !r.held_here);
    let (display_snap, balance_known) = if is_viewing || !active_held_here {
        crate::native_services::read_viewed_account_snapshot_with_overlay(
            &services,
            &display_profile,
            &snap,
        )
    } else {
        (snap.clone(), snap.sync.balance_known)
    };
    // Keep per-account resets and read-only view fetches in effects rather than mutating
    // signals or spawning background work synchronously during render.
    {
        let svc_eff = Arc::clone(&services);
        let last_display_eff = std::rc::Rc::clone(&last_display_account);
        let last_fetch_eff = std::rc::Rc::clone(&last_readonly_fetch);
        let profile_fallback = profile.clone();
        use_effect(move || {
            let snap_now = snapshot.read();
            let viewed_now = account_chart.context().viewed_account_index;
            let live_now = svc_eff
                .current_session_summary()
                .unwrap_or_else(|| profile_fallback.clone());
            let valid_viewed = viewed_now.filter(|&idx| {
                svc_eff.persisted_viewed_account_index() == Some(idx)
                    && idx != live_now.account_index
            });
            let viewed_prof = valid_viewed.and_then(|idx| svc_eff.view_account_summary(idx));
            let viewing_now = viewed_prof.is_some();
            let disp_now = viewed_prof.unwrap_or_else(|| live_now.clone());
            let held_now = !snap_now
                .vault_accounts
                .iter()
                .any(|r| r.index == live_now.account_index && !r.held_here);

            if *last_display_eff.borrow() != disp_now.account_id {
                *last_display_eff.borrow_mut() = disp_now.account_id.clone();
                if !selected_collectables.peek().is_empty() {
                    selected_collectables.set(BTreeSet::new());
                }
                if !selected_bnt.peek().is_empty() {
                    selected_bnt.set(BTreeSet::new());
                }
                if apps_focused_tile.peek().is_some() {
                    apps_focused_tile.set(None);
                }
                if dock_spec.peek().is_some() {
                    dock_spec.set(None);
                }
                if *activity_filters_open.peek() {
                    activity_filters_open.set(false);
                }
                if activity_filters.peek().active_count() > 0 {
                    activity_filters.set(PaymentFilters::default());
                }
                section_queries.clear_all();
                if open_menu.peek().is_some() {
                    open_menu.set(None);
                }
            }

            if viewing_now || !held_now {
                let idx = disp_now.account_index;
                if *last_fetch_eff.borrow() != Some(idx) {
                    *last_fetch_eff.borrow_mut() = Some(idx);
                    crate::native_services::spawn_fetch_viewed_account_readonly_snapshot(
                        &svc_eff,
                        idx,
                        false,
                    );
                }
            } else if last_fetch_eff.borrow().is_some() {
                *last_fetch_eff.borrow_mut() = None;
            }
        });
    }
    let pending_perm = permissions::use_pending_permission();
    let local_approval_req = local_approval.request.read().clone();
    let perm_nav_bridge = permissions::use_permission_nav_bridge();
    let cur = *currency.read();
    let accepted_now = *accepted_coins.read();
    let multi_coin = accepted_now == AcceptedCoins::All;
    use_effect(move || {
        if *accepted_coins.read() != AcceptedCoins::All && *active_coin.peek() != MarketCoin::Bsv {
            active_coin.set(MarketCoin::Bsv);
        }
    });
    let solana_enabled = multi_coin;
    let selected_coin = if multi_coin {
        let c = *active_coin.read();
        if c == MarketCoin::Sol && !solana_enabled {
            MarketCoin::Bsv
        } else {
            c
        }
    } else {
        MarketCoin::Bsv
    };
    let active_child = nav_child.read().clone();
    let raw_section = *nav_section.read();
    let active_section = active_child
        .as_ref()
        .map(NavChild::parent_section)
        .unwrap_or(raw_section);
    let active_section_bit = nav_section_bit(active_section);
    let mounted_mask = mounted_sections.get() | active_section_bit;
    if mounted_mask != mounted_sections.get() {
        mounted_sections.set(mounted_mask);
    }

    // Collect's root selection dock (Cancel · Burn · Send) while 1Sat or BNT items/tokens are selected.
    let collect_selection_dock = active_child.is_none()
        && active_section == NavSection::Collectables
        && (!selected_collectables.read().is_empty() || !selected_bnt.read().is_empty());
    // Apps root selection dock (Cancel · [Manage] · Open) while an app tile is focused.
    let apps_selection_dock = active_child.is_none()
        && active_section == NavSection::Apps
        && apps_focused_tile.read().is_some();
    let dock_allowed = child_supports_dock_for(&active_child, active_section, !selected_collectables.peek().is_empty() || !selected_bnt.peek().is_empty(), apps_focused_tile.peek().is_some());
    {
        let last_dock_eff = std::rc::Rc::clone(&last_dock_child);
        use_effect(move || {
            let child_now = nav_child.read().clone();
            let raw_sec = *nav_section.read();
            let target_sec = child_now
                .as_ref()
                .map(NavChild::parent_section)
                .unwrap_or(raw_sec);
            if target_sec != raw_sec {
                nav_section.set(target_sec);
            }
            if *last_dock_eff.borrow() != child_now {
                *last_dock_eff.borrow_mut() = child_now.clone();
                if dock_spec.peek().is_some() {
                    dock_spec.set(None);
                }
            }
            let has_collect_sel =
                !selected_collectables.read().is_empty() || !selected_bnt.read().is_empty();
            let has_app_focus = apps_focused_tile.read().is_some();
            let allowed = child_supports_dock_for(&child_now, target_sec, has_collect_sel, has_app_focus);
            if !allowed && dock_spec.peek().is_some() {
                dock_spec.set(None);
            }
        });
    }
    let _ = (collect_selection_dock, apps_selection_dock);
    let active_dock = if dock_allowed {
        dock_spec.read().clone()
    } else {
        None
    };

    let bsv_text = format_bsv(display_snap.balance.displayed_sats);
    let bsv_num = if balance_known {
        bsv_text.trim_end_matches(" BSV")
    } else {
        "—"
    };
    let cur_fiat = *fiat_code.read();
    let fx = fx_rates.read().clone();
    let zero_fiat_label = format_fiat_value(0.0, cur_fiat);
    // TS `formatUsdFromSats`: "—" until a rate for the chosen currency is known.
    let bsv_fiat_label = if balance_known {
        fx.format_sats(display_snap.balance.displayed_sats, cur_fiat)
            .unwrap_or_else(|| "—".to_string())
    } else {
        "—".to_string()
    };
    let sol_lamports = if solana_enabled {
        crate::solana::read_cached_store(&services, &display_profile)
            .map(|s| s.lamports_u64())
            .unwrap_or(0)
    } else {
        0
    };
    // Portfolio total for the chrome pill (TS `usdLabel`): sum BSV + all held
    // non-BSV coins when every held coin has a known price; otherwise "—".
    let holds_other_coins =
        multi_coin && (display_snap.held_coins.any_held() || (solana_enabled && sol_lamports > 0));
    let portfolio_fiat_label = if !balance_known {
        "—".to_string()
    } else if holds_other_coins {
        let mut total_fiat = fx.coin_fiat_value(MarketCoin::Bsv, display_snap.balance.displayed_sats, cur_fiat);
        for coin in [MarketCoin::Ltc, MarketCoin::Bch, MarketCoin::Btc, MarketCoin::Doge, MarketCoin::ArcUsd] {
            let units = display_snap.held_coins.units(coin).unwrap_or(0);
            if units > 0 {
                match (total_fiat, fx.coin_fiat_value(coin, units, cur_fiat)) {
                    (Some(sum), Some(v)) => total_fiat = Some(sum + v),
                    _ => total_fiat = None,
                }
            }
        }
        if solana_enabled && sol_lamports > 0 {
            match (total_fiat, fx.coin_fiat_value(MarketCoin::Sol, sol_lamports, cur_fiat)) {
                (Some(sum), Some(v)) => total_fiat = Some(sum + v),
                _ => total_fiat = None,
            }
        }
        total_fiat
            .map(|v| format_fiat_value(v, cur_fiat))
            .unwrap_or_else(|| "—".to_string())
    } else {
        bsv_fiat_label.clone()
    };
    let held_units = if selected_coin == MarketCoin::Sol {
        sol_lamports
    } else {
        display_snap.held_coins.units(selected_coin).unwrap_or(0)
    };
    let active_coin_amount = if selected_coin == MarketCoin::Bsv {
        bsv_num.to_string()
    } else {
        format_coin(held_units, selected_coin.decimals())
    };
    let active_fiat_label = if selected_coin == MarketCoin::Bsv {
        bsv_fiat_label.clone()
    } else if held_units > 0 {
        fx.format_coin_fiat(selected_coin, held_units, cur_fiat)
            .unwrap_or_else(|| "—".to_string())
    } else {
        zero_fiat_label.clone()
    };
    let balance_toggle_title = if cur == DisplayCurrency::Usd {
        "Show in coins".to_string()
    } else {
        format!("Show in {}", cur_fiat.name())
    };
    let pending_ingestion_label: Option<String> = if selected_coin == MarketCoin::Bsv
        && display_snap.balance.pending_ingestion_sats > 0
    {
        let amt = match cur {
            DisplayCurrency::Bsv => format_bsv(display_snap.balance.pending_ingestion_sats),
            DisplayCurrency::Usd => fx
                .format_sats(display_snap.balance.pending_ingestion_sats, cur_fiat)
                .unwrap_or_else(|| format_bsv(display_snap.balance.pending_ingestion_sats)),
        };
        let count = display_snap.balance.pending_ingestion_count;
        if count > 1 {
            Some(format!("+{amt} pending ingestion ({count} outputs)"))
        } else {
            Some(format!("+{amt} pending ingestion"))
        }
    } else {
        None
    };
    let browser_foreground = matches!(active_child, Some(NavChild::AppBrowser { .. }));
    let browser_snapshot = browser_tabs.read().clone();
    let embedded_browser = browser_snapshot.active_tab().cloned();
    let browser_under_permission = pending_perm.is_some() && embedded_browser.is_some();
    let browser_visible = browser_foreground || browser_under_permission;
    let content_fullscreen = matches!(active_child, Some(NavChild::Messages(_)))
        || browser_foreground
        || browser_under_permission;
    let dashboard_class = match (content_fullscreen, browser_under_permission) {
        (true, true) => "dashboard dashboard--chat-fullscreen dashboard--browser-permission",
        (true, false) => "dashboard dashboard--chat-fullscreen",
        (false, true) => "dashboard dashboard--browser-permission",
        (false, false) => "dashboard",
    };
    let stage_child = if browser_foreground {
        None
    } else {
        active_child.clone()
    };
    let has_stage_child = stage_child.is_some();
    let open_tab_count = browser_snapshot.open_tab_count();
    let tab_switcher_open = browser_snapshot.tab_switcher_open && open_tab_count > 0;
    let has_crumbs_attr = if stage_child.is_some() {
        Some("")
    } else {
        None
    };
    let has_detail_actions_attr = if active_dock.is_some() {
        Some("")
    } else {
        None
    };
    let compact_nav_cta_attr = if let Some(ref modal) = pending_perm {
        let view = match modal {
            crate::brc100_native::PendingPermissionModal::Connect(v) => v,
            crate::brc100_native::PendingPermissionModal::Action(v) => v,
        };
        perm_nav_bridge
            .read()
            .dock
            .as_ref()
            .filter(|d| d.request_id == view.id)
            .map(|d| d.cta)
            .unwrap_or(Some("primary"))
    } else {
        active_dock.as_ref().and_then(|spec| spec.default_cta_attr())
    };
    let active_filter_count = activity_filters.read().active_count();

    let is_taking_viewed = taking_viewed.load(Ordering::Relaxed);
    let svc_send = Arc::clone(&services);
    let svc_swap = Arc::clone(&services);
    let tv_send = Arc::clone(&taking_viewed);
    let tv_swap = Arc::clone(&taking_viewed);

    let tracker_click = Arc::clone(&auto_lock_tracker);
    let tracker_key = Arc::clone(&auto_lock_tracker);
    let tracker_blur = Arc::clone(&auto_lock_tracker);
    let tracker_focus = Arc::clone(&auto_lock_tracker);
    let svc_focus_lock = Arc::clone(&services);
    let mut nav_child_focus_lock = nav_child;

    rsx! {
        section {
            class: dashboard_class,
            "data-aeon-scope": "dashboard",
            "data-aeon-state": "ready",
            tabindex: "-1",
            onpointerdown: move |_| {
                if let Ok(mut t) = tracker_click.lock() {
                    t.record_activity(crate::state::now_ms() as u64);
                }
            },
            onkeydown: move |_| {
                if let Ok(mut t) = tracker_key.lock() {
                    t.record_activity(crate::state::now_ms() as u64);
                }
            },
            onblur: move |_| {
                if let Ok(mut t) = tracker_blur.lock() {
                    t.set_visible(false, crate::state::now_ms() as u64);
                }
            },
            onfocus: move |_| {
                let now = crate::state::now_ms() as u64;
                let expired = tracker_focus
                    .lock()
                    .ok()
                    .is_some_and(|t| t.should_lock(now, svc_focus_lock.current_session_summary().is_some(), svc_focus_lock.should_auto_unlock()));
                if expired {
                    svc_focus_lock.lock();
                    nav_child_focus_lock.set(None);
                    app_machine.send(AppEvent::Lock);
                } else if let Ok(mut t) = tracker_focus.lock() {
                    t.set_visible(true, now);
                }
            },
            onclick: move |_| { crate::sound::click();
                if open_menu.peek().is_some() {
                    open_menu.set(None);
                }
            },

            div { class: "dashboard-main",
                // ── Wallet Hero Panel (`src/components/Dashboard.tsx` lines 751-869) ──
                WalletHeroFrame {
                    open_menu,

                    div { class: "connected-panel-head wallet-hero-head",
                        chrome::FiatCurrencyMenu {
                            fiat_code,
                            amount_label: portfolio_fiat_label.clone(),
                            open_menu,
                        }

                        div { class: "wallet-nav-actions-pill wallet-hero-identity-chrome",
                            chrome::WalletAccountMenu {
                                chart: account_chart,
                                profile: live_profile.clone(),
                                app_machine,
                                snapshot,
                                nav_section,
                                nav_child,
                                toast,
                                open_menu,
                            }
                        }
                    }

                    div { class: "wallet-hero-main",
                        div { class: "wallet-balance-block",
                            div { class: "wallet-balance-slot",
                                button {
                                    r#type: "button",
                                    class: "wallet-balance",
                                    "data-aeon-part": "balance",
                                    "data-aeon-state": cur.as_attr(),
                                    title: "{balance_toggle_title}",
                                    onclick: move |_| { crate::sound::click();
                                        let next = cur.toggle();
                                        currency.set(next);
                                    },
                                    span {
                                        class: if cur == DisplayCurrency::Bsv {
                                            "balance balance-primary balance-coin"
                                        } else {
                                            "balance balance-primary balance-fiat"
                                        },
                                        "data-chain": selected_coin.as_str(),
                                        span { class: "balance-unit-mark", aria_hidden: true,
                                            if selected_coin == MarketCoin::Bsv {
                                                CoinGlyphIcon { size: 22 }
                                            } else {
                                                ChainMark { coin: selected_coin.as_str(), size: 22, symbol_only: true }
                                            }
                                        }
                                        if display_snap.sync.syncing_balance
                                            && !balance_known
                                            && display_snap.balance.displayed_sats == 0
                                        {
                                            span {
                                                class: "balance-loading-placeholder",
                                                "data-aeon-state": "syncing",
                                                style: "opacity:0.45;",
                                                "--.--"
                                            }
                                        } else if cur == DisplayCurrency::Bsv {
                                            "{active_coin_amount}"
                                            if selected_coin != MarketCoin::Bsv {
                                                span { class: "sr-only", " {selected_coin.code()}" }
                                            }
                                        } else {
                                            "{active_fiat_label}"
                                        }
                                    }
                                    span { class: "sr-only", ". {balance_toggle_title}" }
                                }
                                if let Some(ref pending_lbl) = pending_ingestion_label {
                                    span {
                                        class: "wallet-hero-pending-ingestion",
                                        "data-aeon-part": "pending-ingestion-badge",
                                        style: "display:block;font-size:12px;opacity:0.85;margin-top:4px;",
                                        "{pending_lbl}"
                                    }
                                }
                            }
                        }

                        div { class: "actions wallet-actions",
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost btn-icon",
                                disabled: is_taking_viewed,
                                aria_pressed: matches!(active_child, Some(NavChild::Send(_))),
                                "data-aeon-state": if matches!(active_child, Some(NavChild::Send(_))) { "selected" } else { "idle" },
                                onclick: move |_| { crate::sound::click();
                                    start_spend_from_view(
                                        viewed_index,
                                        NavChild::Send(None),
                                        Arc::clone(&svc_send),
                                        snapshot,
                                        app_machine,
                                        account_chart,
                                        nav_child,
                                        toast,
                                        Arc::clone(&tv_send),
                                    );
                                },
                                SendIcon { size: 20 }
                                span { class: "wallet-action-label", "SEND" }
                            }
                            if multi_coin {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost btn-icon wallet-action--swap",
                                    disabled: is_taking_viewed,
                                    aria_pressed: matches!(active_child, Some(NavChild::Swap | NavChild::SwapOffers | NavChild::SwapDetail(_))),
                                    "data-aeon-state": if matches!(active_child, Some(NavChild::Swap | NavChild::SwapOffers | NavChild::SwapDetail(_))) { "selected" } else { "idle" },
                                    onclick: move |_| { crate::sound::click();
                                        start_spend_from_view(
                                            viewed_index,
                                            NavChild::Swap,
                                            Arc::clone(&svc_swap),
                                            snapshot,
                                            app_machine,
                                            account_chart,
                                            nav_child,
                                            toast,
                                            Arc::clone(&tv_swap),
                                        );
                                    },
                                    SwapIcon { size: 20 }
                                    span { class: "wallet-action-label", "SWAP" }
                                }
                            }
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost btn-icon",
                                aria_pressed: active_child == Some(NavChild::Receive),
                                "data-aeon-state": if active_child == Some(NavChild::Receive) { "selected" } else { "idle" },
                                onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Receive)) },
                                ReceiveIcon { size: 20 }
                                span { class: "wallet-action-label", "RECEIVE" }
                            }
                        }
                    }
                }

                // ── Fresh Recovery Phrase Banner (if just created) ──
                if let Some(ref phrase) = *fresh_mnemonic.read() {
                    div { class: "panel", style: "display: flex; flex-direction: column; gap: 10px;",
                        div { class: "connected-panel-head",
                            h2 { "Save your 24-word recovery phrase" }
                        }
                        p { class: "settings-row-desc",
                            "Write these 24 words down offline. HandCash cannot recover them for you."
                        }
                        div {
                            class: "mono",
                            style: "padding: 12px; border-radius: 10px; border: 1px solid var(--hc-border); background: var(--hc-field); line-height: 1.6; overflow-wrap: normal; word-break: normal;",
                            "{phrase}"
                        }
                        div { class: "actions",
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: {
                                    let p = phrase.clone();
                                    move |_| match copy_to_clipboard(&p) {
                                        Ok(()) => toast.set(Some(ToastNotice {
                                            title: "Copied".into(),
                                            body: Some("Recovery phrase copied.".into()),
                                            tone: "success",
                                        })),
                                        Err(e) => toast.set(Some(ToastNotice {
                                            title: "Copy failed".into(),
                                            body: Some(e),
                                            tone: "error",
                                        })),
                                    }
                                },
                                button::Label { "Copy phrase" }
                            }
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary",
                                onclick: move |_| { crate::sound::click(); fresh_mnemonic.set(None) },
                                button::Label { "I saved it" }
                            }
                        }
                    }
                }

                // ── Compact / Mobile Ticker Bar (`src/components/WhatIsBsvPanel.tsx`, middle row between hero and nav) ──
                div { class: "compact-only-ticker",
                    side::WhatIsBsvPanel {
                        active_coin,
                        accepted_coins: accepted_now,
                        bsv_sats: display_snap.balance.displayed_sats,
                        held: display_snap.held_coins,
                        fiat_code: cur_fiat,
                        fx_rates: fx.clone(),
                        toast,
                        compact: true,
                        on_open_in_main: move |_| nav_child.set(Some(NavChild::TickerCoins)),
                    }
                }

                // ── WalletNav Shell (`src/components/WalletNav.tsx`) ──
                section {
                    class: "wallet-nav-shell panel",
                    "data-aeon-scope": "wallet-nav",
                    "data-aeon-state": if browser_foreground { "apps.app-browser" } else { active_section.as_attr() },
                    "data-has-detail-actions": has_detail_actions_attr,

                    div { class: "wallet-nav",
                        // Desktop titlebar pill: section label on root views, or child breadcrumb (without root) on child views, then either docked CTAs OR section tabs
                        div {
                            class: "wallet-nav-titlebar",
                            "data-aeon-state": active_section.as_attr(),
                            "data-has-crumbs": has_crumbs_attr,
                            div {
                                class: "wallet-nav-titlebar-pill",
                                "data-has-crumbs": has_crumbs_attr,
                                if let Some(ref child) = stage_child {
                                    match child {
                                        NavChild::AppLaunch { origin, name, .. } => {
                                            let app_label = if !name.trim().is_empty() {
                                                name.clone()
                                            } else {
                                                services
                                                    .list_connected_apps()
                                                    .into_iter()
                                                    .find(|a| a.origin == *origin)
                                                    .map(|a| a.name)
                                                    .filter(|n| !n.trim().is_empty())
                                                    .unwrap_or_else(|| {
                                                        origin
                                                            .trim_start_matches("https://")
                                                            .trim_start_matches("http://")
                                                            .trim_end_matches('/')
                                                            .to_string()
                                                    })
                                            };
                                            rsx! {
                                                nav { class: "nav-breadcrumb wallet-nav-titlebar-crumbs", aria_label: "Breadcrumb",
                                                    span { class: "nav-breadcrumb-item", "{app_label}" }
                                                    span { class: "nav-breadcrumb-sep", aria_hidden: true, "/" }
                                                    span { class: "nav-breadcrumb-current", "Launch" }
                                                }
                                            }
                                        }
                                        NavChild::Permission { origin, scope_id } => {
                                            let app_label = services
                                                .list_connected_apps()
                                                .into_iter()
                                                .find(|a| a.origin == *origin)
                                                .map(|a| a.name)
                                                .filter(|n| !n.trim().is_empty())
                                                .unwrap_or_else(|| {
                                                    origin
                                                        .trim_start_matches("https://")
                                                        .trim_start_matches("http://")
                                                        .trim_end_matches('/')
                                                        .to_string()
                                                });
                                            let scope_label = permissions::get_permission_scope(scope_id)
                                                .map(|s| s.label)
                                                .unwrap_or("Permission");
                                            let orig_back = origin.clone();
                                            rsx! {
                                                nav { class: "nav-breadcrumb wallet-nav-titlebar-crumbs", aria_label: "Breadcrumb",
                                                    button {
                                                        r#type: "button",
                                                        class: "nav-breadcrumb-link",
                                                        onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::AppDetails(orig_back.clone()))) },
                                                        "{app_label}"
                                                    }
                                                    span { class: "nav-breadcrumb-sep", aria_hidden: true, "/" }
                                                    span { class: "nav-breadcrumb-current", "{scope_label}" }
                                                }
                                            }
                                        }
                                        _ => {
                                            let crumb_label: String = match child {
                                                NavChild::AppDetails(origin) => services
                                                    .list_connected_apps()
                                                    .into_iter()
                                                    .find(|a| a.origin == *origin)
                                                    .map(|a| a.name)
                                                    .filter(|n| !n.trim().is_empty())
                                                    .unwrap_or_else(|| {
                                                        origin
                                                            .trim_start_matches("https://")
                                                            .trim_start_matches("http://")
                                                            .trim_end_matches('/')
                                                            .to_string()
                                                    }),
                                                NavChild::CollectableDetails(op) => display_snap
                                                    .items
                                                    .iter()
                                                    .find(|i| i.outpoint == *op)
                                                    .map(|i| i.name.clone())
                                                    .filter(|n| !n.trim().is_empty())
                                                    .unwrap_or_else(|| "Item".to_string()),
                                                NavChild::BntAssetDetails(aid) => display_snap
                                                    .bnt_assets
                                                    .iter()
                                                    .find(|a| a.asset_id.eq_ignore_ascii_case(aid))
                                                    .map(|a| a.name.clone().or_else(|| a.sym.clone()).unwrap_or_else(|| "Asset".to_string()))
                                                    .filter(|n| !n.trim().is_empty())
                                                    .unwrap_or_else(|| "Asset".to_string()),
                                                NavChild::SendCollectables(ops) => format!("{} items · Send", ops.len()),
                                                NavChild::BurnCollectables(ops) => format!("{} items · Burn", ops.len()),
                                                _ => child.label().to_string(),
                                            };
                                            rsx! {
                                                nav { class: "nav-breadcrumb wallet-nav-titlebar-crumbs", aria_label: "Breadcrumb",
                                                    span { class: "nav-breadcrumb-current", "{crumb_label}" }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    span { class: "wallet-nav-titlebar-label",
                                        span { class: "wallet-nav-titlebar-label-text",
                                            "{active_section.label()}"
                                        }
                                        for sec in NavSection::ALL {
                                            span {
                                                class: "wallet-nav-titlebar-label-sizer",
                                                aria_hidden: true,
                                                "{sec.label()}"
                                            }
                                        }
                                    }
                                }
                                if let Some(spec) = active_dock.clone() {
                                    WalletActionBarNav {
                                        spec,
                                        trigger: dock_trigger,
                                    }
                                } else {
                                    div {
                                        class: "wallet-nav-titlebar-tabs",
                                        role: "tablist",
                                        aria_label: "Wallet sections",
                                        for (idx, sec) in NavSection::ALL.into_iter().enumerate() {
                                            button {
                                                r#type: "button",
                                                role: "tab",
                                                class: "wallet-nav-tab",
                                                title: "{sec.label()}",
                                                aria_selected: active_section == sec,
                                                "data-selected": if active_section == sec { Some("") } else { None },
                                                "data-before-selected": if NavSection::ALL.get(idx + 1) == Some(&active_section) { Some("") } else { None },
                                                onclick: move |_| { crate::sound::click();
                                                    if !selected_collectables.peek().is_empty() {
                                                        selected_collectables.set(BTreeSet::new());
                                                    }
                                                    if !selected_bnt.peek().is_empty() {
                                                        selected_bnt.set(BTreeSet::new());
                                                    }
                                                    if open_menu.peek().is_some() {
                                                        open_menu.set(None);
                                                    }
                                                    dock_spec.set(None);
                                                    if sec == NavSection::Apps && active_section == NavSection::Apps {
                                                        if browser_foreground {
                                                            nav_child.set(None);
                                                        } else if !has_stage_child {
                                                            if let Some(tab) = browser_tabs.write().focus_tab(None) {
                                                                nav_child.set(Some(NavChild::AppBrowser {
                                                                    origin: tab.origin,
                                                                    name: tab.name,
                                                                    url: tab.url,
                                                                }));
                                                            }
                                                        } else {
                                                            nav_child.set(None);
                                                        }
                                                    } else {
                                                        nav_section.set(sec);
                                                        nav_child.set(None);
                                                    }
                                                },
                                                match sec {
                                                    NavSection::Activity => rsx! { ActivityIcon { size: 18 } },
                                                    NavSection::Apps => rsx! { AppsIcon { size: 18 } },
                                                    NavSection::Collectables => rsx! { CollectablesIcon { size: 18 } },
                                                    NavSection::Friends => rsx! { FriendsIcon { size: 18 } },
                                                    NavSection::Identity => rsx! { IdentityIcon { size: 18 } },
                                                    NavSection::Settings => rsx! { SettingsIcon { size: 18 } },
                                                }
                                                span { class: "wallet-nav-tab-label", "{sec.label()}" }
                                                span { class: "wallet-nav-tab-label-short", "{sec.short_label()}" }
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "wallet-nav-titlebar-actions",
                                if stage_child.is_some() {
                                    div { class: "wallet-nav-actions-pill", "data-standalone": "",
                                        button {
                                            r#type: "button",
                                            class: "wallet-nav-chrome-btn",
                                            aria_label: "Back",
                                            title: "Back",
                                            onclick: move |_| { crate::sound::click();
                                                dock_spec.set(None);
                                                nav_child.set(None);
                                            },
                                            BackIcon { size: 18 }
                                        }
                                    }
                                } else if browser_foreground {
                                    // TS WalletNavChrome suppresses root section titlebar actions while browsing.
                                } else if active_section == NavSection::Activity {
                                    div { class: "wallet-nav-actions-pill", "data-standalone": "",
                                        button {
                                            r#type: "button",
                                            class: if *activity_filters_open.read() || active_filter_count > 0 {
                                                "wallet-nav-chrome-btn activity-filter-btn is-active"
                                            } else {
                                                "wallet-nav-chrome-btn activity-filter-btn"
                                            },
                                            aria_label: if active_filter_count > 0 {
                                                format!("Filter activity ({active_filter_count} active)")
                                            } else {
                                                "Filter activity".into()
                                            },
                                            aria_expanded: *activity_filters_open.read(),
                                            title: if active_filter_count > 0 {
                                                format!("Filters ({active_filter_count})")
                                            } else {
                                                "Filters".into()
                                            },
                                            "data-active": if *activity_filters_open.read() || active_filter_count > 0 { Some("true") } else { None },
                                            onclick: move |_| { crate::sound::click();
                                                let next = !*activity_filters_open.read();
                                                activity_filters_open.set(next);
                                            },
                                            FilterIcon { size: 16 }
                                            if active_filter_count > 0 {
                                                span { class: "wallet-nav-action-badge", "{active_filter_count}" }
                                            }
                                        }
                                    }
                                } else if active_section == NavSection::Collectables {
                                    div { class: "wallet-nav-actions-pill",
                                        if !display_snap.items.is_empty() {
                                            {
                                                let q = collectables_query.read().clone();
                                                let suggestions = collectables::search_suggestions(&display_snap, &q);
                                                rsx! {
                                                    primitives::PanelFilter {
                                                        id: "collectables-search-input".to_string(),
                                                        label: "Search collectables by name, trait or id".to_string(),
                                                        placeholder: "Name, trait or id".to_string(),
                                                        value: q,
                                                        on_value_change: move |next| collectables_query.set(next),
                                                        suggestions,
                                                        shown: display_snap.items.len(),
                                                        total: display_snap.items.len(),
                                                        menu_key: Some("titlebar-collectables-search"),
                                                    }
                                                }
                                            }
                                        }
                                        collectables::CollectionViewToggle { view: collection_view }
                                    }
                                } else if active_section == NavSection::Friends {
                                    {
                                        let friends_count = services.list_friends().len();
                                        rsx! {
                                            div { class: "wallet-nav-actions-pill",
                                                if friends_count > 0 {
                                                    primitives::PanelFilter {
                                                        id: "friends-search-input".to_string(),
                                                        label: "Search friends by name or wallet key".to_string(),
                                                        placeholder: "Name or wallet key".to_string(),
                                                        value: friends_query.read().clone(),
                                                        on_value_change: move |next| friends_query.set(next),
                                                        shown: friends_count,
                                                        total: friends_count,
                                                        menu_key: Some("titlebar-friends-search"),
                                                    }
                                                }
                                                if services.lab_enabled(LabFeature::P2pChatCalls) {
                                                button {
                                                    r#type: "button",
                                                    class: "wallet-nav-chrome-btn",
                                                    aria_label: "Open messages",
                                                    title: "Messages",
                                                    onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::Messages(None))) },
                                                    MessagesIcon { size: 16 }
                                                }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "wallet-nav-chrome-btn",
                                                    aria_label: "Add friend",
                                                    title: "Add friend",
                                                    onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::AddFriend)) },
                                                    PersonAddIcon { size: 16 }
                                                }
                                                collectables::CollectionViewToggle { view: collection_view }
                                            }
                                        }
                                    }
                                } else if active_section == NavSection::Apps {
                                    div { class: "wallet-nav-actions-pill",
                                        primitives::PanelFilter {
                                            id: "apps-search-input".to_string(),
                                            label: "Search apps or web address".to_string(),
                                            placeholder: "App or web address…".to_string(),
                                            value: apps_query.read().clone(),
                                            on_value_change: move |next| apps_query.set(next),
                                            shown: 0,
                                            total: 0,
                                            menu_key: Some("titlebar-apps-search"),
                                        }
                                        button::Root {
                                            variant: button::ButtonVariant::Ghost,
                                            class: "wallet-nav-chrome-btn connected-app-tabs-button",
                                            aria_label: format!(
                                                "Show {open_tab_count} open web {}",
                                                if open_tab_count == 1 { "page" } else { "pages" }
                                            ),
                                            title: "Open web pages",
                                            disabled: open_tab_count == 0,
                                            onclick: move |_| { crate::sound::click();
                                                browser_tabs.write().set_tab_switcher_open(true);
                                            },
                                            ViewGridIcon { size: 16 }
                                            span { "{open_tab_count}" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "wallet-nav-chrome-btn",
                                            aria_label: "Developer keys",
                                            title: "Developer keys",
                                            onclick: move |_| { crate::sound::click(); nav_child.set(Some(NavChild::DevKeys)) },
                                            CodeIcon { size: 16 }
                                        }
                                        collectables::CollectionViewToggle { view: collection_view }
                                    }
                                }
                            }
                        }

                        // Stage: either active child flow or active root section (compact inline permission overlays on <= 900px)
                        primitives::WalletNavChromeProvider {
                            section: active_section,
                            child_active: active_child.is_some(),
                            render_inline: true,
                            div {
                                class: "wallet-nav-stage",
                            "data-compact-permission": if pending_perm.is_some() || local_approval_req.is_some() { Some("") } else { None },
                            "data-chat": if matches!(active_child, Some(NavChild::Messages(_))) { Some("") } else { None },
                            "data-browser": if browser_visible { Some("") } else { None },
                            if let Some(ref modal) = pending_perm {
                                div { class: "compact-only-permission",
                                    match modal.clone() {
                                        crate::brc100_native::PendingPermissionModal::Connect(view) => {
                                            let request_id = view.id;
                                            let origin = view.origin.clone();
                                            let app_name = view.app_name.clone();
                                            let title = view.title.clone();
                                            rsx! {
                                                permissions::PermissionRequestPanel {
                                                    pending: view,
                                                    placement: "nav".to_string(),
                                                    on_duration_change: Some(EventHandler::new(move |dur| {
                                                        crate::brc100_native::set_pending_grant_duration(request_id, dur);
                                                    })),
                                                    on_allow: Some(Callback::new(move |choice| {
                                                        permissions::resolve_permission_allow(request_id, true, &origin, &app_name, &title, choice, Some(toast))
                                                    })),
                                                    on_deny: Some(Callback::new(move |_| {
                                                        crate::brc100_native::resolve_pending_permission(request_id, false)
                                                    })),
                                                    nav_bridge: Some(perm_nav_bridge),
                                                }
                                            }
                                        }
                                        crate::brc100_native::PendingPermissionModal::Action(view) => {
                                            let request_id = view.id;
                                            let origin = view.origin.clone();
                                            let app_name = view.app_name.clone();
                                            let title = view.title.clone();
                                            rsx! {
                                                permissions::PermissionRequestPanel {
                                                    pending: view,
                                                    placement: "nav".to_string(),
                                                    on_allow: Some(Callback::new(move |choice| {
                                                        permissions::resolve_permission_allow(request_id, false, &origin, &app_name, &title, choice, Some(toast))
                                                    })),
                                                    on_deny: Some(Callback::new(move |_| {
                                                        crate::brc100_native::resolve_pending_permission(request_id, false)
                                                    })),
                                                    nav_bridge: Some(perm_nav_bridge),
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if let Some(ref req) = local_approval_req {
                                {
                                    let req = req.clone();
                                    let req_id = req.id;
                                    rsx! {
                                        div { class: "compact-only-permission",
                                            permissions::LocalApprovalPanel {
                                                request: req,
                                                placement: "inline".to_string(),
                                                on_confirm: move |_| {
                                                    local_approval.decision.set(Some((req_id, true)));
                                                },
                                                on_cancel: move |_| {
                                                    local_approval.decision.set(Some((req_id, false)));
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                            // Mounted embedded browser tabs (TS `WalletNav.tsx` parked-tab host).
                            for tab in browser_snapshot.tabs.iter() {
                                {
                                    let tab_visible = browser_visible
                                        && embedded_browser.as_ref().is_some_and(|a| a.origin == tab.origin);
                                    let tab_origin = tab.origin.clone();
                                    let tab_name = tab.name.clone();
                                    let tab_entry_url = tab.entry_url.clone();
                                    let tab_surface_id = tab.surface_id.clone();
                                    #[cfg(feature = "aeon-servo")]
                                    let servo_close_tab = servo_host.clone();
                                    #[cfg(not(feature = "aeon-servo"))]
                                    let wv_close_tab = services.clone();
                                    rsx! {
                                        div {
                                            key: "browser-tab-{tab_origin}",
                                            class: if tab_visible {
                                                "wallet-nav-panel nav-child-stage nav-child-stage--browser"
                                            } else {
                                                "wallet-nav-panel nav-child-stage nav-child-stage--browser nav-child-stage--browser-parked"
                                            },
                                            aria_hidden: if tab_visible { None } else { Some("true") },
                                            "data-parked": if tab_visible { None } else { Some("") },
                                            inert: !tab_visible,
                                            div { class: "nav-child-body nav-child-body--browser",
                                                crate::ui::app_browser::AppBrowserPanel {
                                                    name: tab_name,
                                                    origin: tab_origin,
                                                    url: tab_entry_url,
                                                    surface_id: Some(tab_surface_id),
                                                    visible: tab_visible,
                                                    auto_launch_in_app: true,
                                                    on_navigated: Some(EventHandler::new(move |(o, u): (String, String)| {
                                                        browser_tabs.write().note_url(&o, u);
                                                    })),
                                                    on_preview: Some(EventHandler::new(move |(o, data_url): (String, String)| {
                                                        browser_tabs.write().set_preview(&o, data_url);
                                                    })),
                                                    on_open_external: Some(EventHandler::new(move |u: String| {
                                                        let _ = crate::state::open_external_url(&u);
                                                    })),
                                                    on_switch_tab: Some(EventHandler::new(move |(next_origin, next_name, next_url): (String, String, String)| {
                                                        browser_tabs.write().open_tab(next_origin.clone(), next_name.clone(), next_url.clone());
                                                        nav_section.set(NavSection::Apps);
                                                        nav_child.set(Some(NavChild::AppBrowser {
                                                            origin: next_origin,
                                                            name: next_name,
                                                            url: next_url,
                                                        }));
                                                    })),
                                                    on_close: Some(EventHandler::new(move |close_origin: String| {
                                                        #[cfg(feature = "aeon-servo")]
                                                        if let Some(ref host) = servo_close_tab {
                                                            host.close_tab(&crate::browser_tabs::surface_id_for_origin(&close_origin));
                                                        }
                                                        #[cfg(not(feature = "aeon-servo"))]
                                                        wv_close_tab.webview.close(&close_origin);
                                                        let next = browser_tabs.write().close_tab(&close_origin);
                                                        if let Some(tab) = next {
                                                            if matches!(*nav_child.peek(), Some(NavChild::AppBrowser { .. })) {
                                                                nav_child.set(Some(NavChild::AppBrowser {
                                                                    origin: tab.origin,
                                                                    name: tab.name,
                                                                    url: tab.url,
                                                                }));
                                                            }
                                                        } else if matches!(*nav_child.peek(), Some(NavChild::AppBrowser { .. })) {
                                                            nav_child.set(None);
                                                        }
                                                    })),
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if tab_switcher_open {
                                {
                                    #[cfg(not(feature = "aeon-servo"))]
                                    let wv_close_switcher = std::sync::Arc::clone(&services);
                                    rsx! {
                                        crate::ui::app_browser::AppBrowserTabSwitcher {
                                    tabs: browser_snapshot
                                        .tabs
                                        .iter()
                                        .map(|t| crate::ui::app_browser::BrowserTabEntry {
                                            origin: t.origin.clone(),
                                            name: t.name.clone(),
                                            url: t.url.clone(),
                                            preview_data_url: t.preview_data_url.clone(),
                                        })
                                        .collect(),
                                    active_origin: browser_snapshot.active_origin.clone(),
                                    on_select: move |sel_origin: String| {
                                        if let Some(tab) = browser_tabs.write().focus_tab(Some(&sel_origin)) {
                                            nav_section.set(NavSection::Apps);
                                            nav_child.set(Some(NavChild::AppBrowser {
                                                origin: tab.origin,
                                                name: tab.name,
                                                url: tab.url,
                                            }));
                                        }
                                    },
                                    on_close: move |close_origin: String| {
                                        #[cfg(feature = "aeon-servo")]
                                        if let Some(ref host) = servo_host {
                                            host.close_tab(&crate::browser_tabs::surface_id_for_origin(&close_origin));
                                        }
                                        #[cfg(not(feature = "aeon-servo"))]
                                        wv_close_switcher.webview.close(&close_origin);
                                        let next = browser_tabs.write().close_tab(&close_origin);
                                        if let Some(tab) = next {
                                            if matches!(*nav_child.peek(), Some(NavChild::AppBrowser { .. })) {
                                                nav_child.set(Some(NavChild::AppBrowser {
                                                    origin: tab.origin,
                                                    name: tab.name,
                                                    url: tab.url,
                                                }));
                                            }
                                        } else if matches!(*nav_child.peek(), Some(NavChild::AppBrowser { .. })) {
                                            nav_child.set(None);
                                        }
                                    },
                                    on_done: move |_| {
                                        browser_tabs.write().set_tab_switcher_open(false);
                                    },
                                        }
                                    }
                                }
                            }
                            if let Some(child) = stage_child.clone() {
                                div { class: "wallet-nav-panel nav-child-stage",
                                    div { class: "nav-child-body",
                                        match child {
                                            NavChild::Send(initial_recipient) => rsx! {
                                                if !is_viewing {
                                                    send::SendPanel {
                                                        snap: display_snap.clone(),
                                                        initial_recipient,
                                                        initial_coin: selected_coin,
                                                        accepted_coins: accepted_now,
                                                        fiat_code: cur_fiat,
                                                        fx_rates: fx.clone(),
                                                        nav_child,
                                                        dock_spec,
                                                        dock_trigger,
                                                        toast,
                                                    }
                                                }
                                            },
                                            NavChild::Receive => rsx! {
                                                panels::ReceivePanel {
                                                    profile: display_profile.clone(),
                                                    initial_coin: selected_coin,
                                                    accepted_coins: accepted_now,
                                                    toast,
                                                }
                                            },
                                            NavChild::Swap => rsx! {
                                                panels::SwapPanel {
                                                    snap: display_snap.clone(),
                                                    initial_from: selected_coin,
                                                    fiat_code: cur_fiat,
                                                    fx_rates: fx.clone(),
                                                    nav_child,
                                                    toast,
                                                }
                                            },
                                            NavChild::SwapOffers => rsx! {
                                                crate::ui::swaps::SwapOffersPanel {
                                                    on_done: move |_| nav_child.set(Some(NavChild::Swap)),
                                                }
                                            },
                                            NavChild::SwapDetail(swap_id) => {
                                                let view = crate::swap_settle::find_swap_view(&services, &swap_id)
                                                    .map(|v| crate::ui::swaps::SwapDetailView::from_swap_view(&v));
                                                rsx! {
                                                    crate::ui::swaps::SwapDetailPanel {
                                                        view,
                                                        on_swap_again: move |_| nav_child.set(Some(NavChild::Swap)),
                                                    }
                                                }
                                            },
                                            NavChild::Scan => rsx! {
                                                panels::ScanPanel {
                                                    nav_child,
                                                    toast,
                                                }
                                            },
                                            NavChild::PaymentDetails(entry_id) => rsx! {
                                                activity::PaymentDetailsPanel {
                                                    entry_id,
                                                    chain: display_profile.chain.clone(),
                                                    snap: display_snap.clone(),
                                                    currency: cur,
                                                    fiat_code: cur_fiat,
                                                    fx_rates: fx.clone(),
                                                    toast,
                                                    nav_child: Some(nav_child),
                                                }
                                            },
                                            NavChild::CollectableDetails(outpoint) => rsx! {
                                                collectables::CollectableDetailsPanel {
                                                    outpoint,
                                                    chain: display_profile.chain.clone(),
                                                    snap: display_snap.clone(),
                                                    nav_child,
                                                    dock_spec,
                                                    dock_trigger,
                                                    toast,
                                                }
                                            },
                                            NavChild::BntAssetDetails(asset_id) => rsx! {
                                                collectables_extra::BntAssetDetailsPanel {
                                                    asset_id,
                                                    chain: display_profile.chain.clone(),
                                                    snap: display_snap.clone(),
                                                    nav_child,
                                                    dock_spec,
                                                    dock_trigger,
                                                    toast,
                                                }
                                            },
                                            NavChild::SendCollectable(outpoint) => rsx! {
                                                if !is_viewing {
                                                    collectables::SendCollectablePanel {
                                                        key: "{outpoint}",
                                                        outpoints: vec![outpoint],
                                                        chain: display_profile.chain.clone(),
                                                        snap: display_snap.clone(),
                                                        nav_child,
                                                        dock_spec,
                                                        dock_trigger,
                                                        toast,
                                                    }
                                                }
                                            },
                                            NavChild::SendCollectables(outpoints) => {
                                                let panel_key = outpoints.join(",");
                                                rsx! {
                                                    if !is_viewing {
                                                        collectables::SendCollectablePanel {
                                                            key: "{panel_key}",
                                                            outpoints,
                                                            chain: display_profile.chain.clone(),
                                                            snap: display_snap.clone(),
                                                            nav_child,
                                                            dock_spec,
                                                            dock_trigger,
                                                            toast,
                                                        }
                                                    }
                                                }
                                            },
                                            NavChild::SendBnt(asset_id) => rsx! {
                                                if !is_viewing {
                                                    collectables_extra::SendBntPanel {
                                                        key: "{asset_id}",
                                                        asset_id,
                                                        chain: display_profile.chain.clone(),
                                                        snap: display_snap.clone(),
                                                        nav_child,
                                                        dock_spec,
                                                        dock_trigger,
                                                        toast,
                                                    }
                                                }
                                            },
                                            NavChild::BurnAsset(outpoint) => rsx! {
                                                if !is_viewing {
                                                    collectables::BurnAssetPanel {
                                                        key: "{outpoint}",
                                                        outpoints: vec![outpoint],
                                                        chain: display_profile.chain.clone(),
                                                        snap: display_snap.clone(),
                                                        nav_child,
                                                        dock_spec,
                                                        dock_trigger,
                                                        toast,
                                                    }
                                                }
                                            },
                                            NavChild::BurnCollectables(outpoints) => {
                                                let panel_key = outpoints.join(",");
                                                rsx! {
                                                    if !is_viewing {
                                                        collectables::BurnAssetPanel {
                                                            key: "{panel_key}",
                                                            outpoints,
                                                            chain: display_profile.chain.clone(),
                                                            snap: display_snap.clone(),
                                                            nav_child,
                                                            dock_spec,
                                                            dock_trigger,
                                                            toast,
                                                        }
                                                    }
                                                }
                                            },
                                            NavChild::BurnBnt(asset_id) => rsx! {
                                                if !is_viewing {
                                                    collectables_extra::BurnBntPanel {
                                                        key: "{asset_id}",
                                                        asset_id,
                                                        chain: display_profile.chain.clone(),
                                                        snap: display_snap.clone(),
                                                        nav_child,
                                                        dock_spec,
                                                        dock_trigger,
                                                        toast,
                                                    }
                                                }
                                            },
                                            NavChild::TickerCoins => rsx! {
                                                div { class: "nav-child-panel",
                                                    side::TickerCoinSelectorPanel {
                                                        current_coin: selected_coin,
                                                        bsv_sats: display_snap.balance.displayed_sats,
                                                        held: display_snap.held_coins,
                                                        fiat_code: cur_fiat,
                                                        fx_rates: fx.clone(),
                                                        on_pick: move |coin| {
                                                            active_coin.set(coin);
                                                            nav_child.set(None);
                                                        },
                                                    }
                                                }
                                            },
                                            NavChild::FiatCurrency => rsx! {
                                                chrome::FiatCurrencyPanel {
                                                    fiat_code,
                                                    on_picked: Some(EventHandler::new(move |_| nav_child.set(None))),
                                                }
                                            },
                                            NavChild::AddFriend => rsx! {
                                                friends::AddFriendPanel {
                                                    nav_child,
                                                    dock_spec,
                                                    dock_trigger,
                                                    toast,
                                                }
                                            },
                                            NavChild::FriendDetails(friend_id) => rsx! {
                                                friends::FriendDetailsPanel {
                                                    friend_id,
                                                    chain: profile.chain.clone(),
                                                    nav_child,
                                                    dock_spec,
                                                    dock_trigger,
                                                    toast,
                                                }
                                            },
                                            NavChild::Messages(peer_id) => rsx! {
                                                friends::MessagesPanel {
                                                    chain: profile.chain.clone(),
                                                    initial_peer_id: peer_id,
                                                    nav_child,
                                                    toast,
                                                }
                                            },
                                            NavChild::AppDetails(origin) => rsx! {
                                                apps::AppDetailsPanel {
                                                    origin,
                                                    nav_child,
                                                    dock_spec,
                                                    dock_trigger,
                                                    toast,
                                                }
                                            },
                                            NavChild::AppLaunch { origin, name, url } => {
                                                let orig_in = origin.clone();
                                                let name_in = name.clone();
                                                let prefer_in_app = crate::embedded_webview::is_in_app_browser_enabled(&services);
                                                rsx! {
                                                    crate::ui::app_browser::AppLaunchPanel {
                                                        origin,
                                                        name,
                                                        url,
                                                        in_app_available: true,
                                                        prefer_in_app,
                                                        on_open_external: Some(EventHandler::new(move |u: String| {
                                                            if let Err(e) = crate::state::open_external_url(&u) {
                                                                toast.set(Some(ToastNotice {
                                                                    title: "Couldn’t open app".into(),
                                                                    body: Some(e),
                                                                    tone: "error",
                                                                }));
                                                            } else {
                                                                nav_child.set(None);
                                                            }
                                                        })),
                                                        on_open_in_app: Some(EventHandler::new(move |u: String| {
                                                            nav_child.set(Some(NavChild::AppBrowser {
                                                                origin: orig_in.clone(),
                                                                name: name_in.clone(),
                                                                url: u,
                                                            }));
                                                        })),
                                                        on_cancel: Some(EventHandler::new(move |_| nav_child.set(None))),
                                                    }
                                                }
                                            }
                                            NavChild::AppBrowser { .. } => rsx! {},
                                            NavChild::Permission { origin, scope_id } => {
                                                let ap = services.get_auto_pay_settings(&origin).map(|r| crate::ui::permissions::AutoPayChoice {
                                                    enabled: r.enabled,
                                                    max_usd: r.max_usd,
                                                    window_hours: r.window_hours,
                                                });
                                                let accepts_incoming = services
                                                    .list_connected_apps()
                                                    .into_iter()
                                                    .find(|a| a.origin == origin)
                                                    .and_then(|a| a.accept_incoming_funds)
                                                    .unwrap_or(false);
                                                let svc_ap = Arc::clone(&services);
                                                let orig_ap = origin.clone();
                                                let svc_rec = Arc::clone(&services);
                                                let orig_rec = origin.clone();
                                                rsx! {
                                                    crate::ui::permissions::PermissionDetailsPanel {
                                                        origin,
                                                        scope_id,
                                                        auto_pay: ap,
                                                        accepts_incoming,
                                                        on_clear_auto_pay: Some(EventHandler::new(move |_| {
                                                            let _ = svc_ap.set_auto_pay_settings(&orig_ap, false, 10.0, 24);
                                                            toast.set(Some(ToastNotice {
                                                                title: "Auto-pay turned off".into(),
                                                                body: None,
                                                                tone: "success",
                                                            }));
                                                            nav_child.set(Some(NavChild::AppDetails(orig_ap.clone())));
                                                        })),
                                                        on_require_receive_approval: Some(EventHandler::new(move |_| {
                                                            let _ = svc_rec.set_connected_app_accept_incoming(&orig_rec, false);
                                                            toast.set(Some(ToastNotice {
                                                                title: "Receive approval required".into(),
                                                                body: None,
                                                                tone: "success",
                                                            }));
                                                            nav_child.set(Some(NavChild::AppDetails(orig_rec.clone())));
                                                        })),
                                                    }
                                                }
                                            }
                                            NavChild::Notes => rsx! {
                                                apps::NotesPanel { toast }
                                            },
                                            NavChild::DevKeys => rsx! {
                                                apps::DevKeysPanel {
                                                    toast,
                                                    nav_child,
                                                    currency,
                                                    fiat_code,
                                                    fx_rates,
                                                }
                                            },
                                            NavChild::ChartApp(app_id) => rsx! {
                                                panels::ChartAppsPanel {
                                                    toast,
                                                    initial_app_id: Some(app_id),
                                                }
                                            },
                                            NavChild::Setting(sub) => rsx! {
                                                panels::SettingSubpagePanel {
                                                    subpage: sub,
                                                    profile: display_profile.clone(),
                                                    snap: display_snap.clone(),
                                                    snapshot,
                                                    app_machine,
                                                    nav_child,
                                                    toast,
                                                }
                                            },
                                        }
                                    }
                                }
                            }
                            // Keep-alive section panels: visited tabs stay mounted after first visit
                            // and toggle visibility via `[hidden]` (matching `WalletNav.tsx`), avoiding
                            // DOM/component teardown on every tab switch or child Back navigation.
                            div {
                                class: "wallet-nav-panel",
                                hidden: stage_child.is_some() || browser_visible,
                                inert: stage_child.is_some() || browser_visible,
                                "aria-hidden": if stage_child.is_some() || browser_visible { Some("true") } else { None },
                                if (mounted_mask & nav_section_bit(NavSection::Activity)) != 0 {
                                    div {
                                        class: "wallet-nav-slot",
                                        hidden: active_section != NavSection::Activity,
                                        inert: active_section != NavSection::Activity,
                                        "aria-hidden": if active_section != NavSection::Activity { Some("true") } else { None },
                                        activity::ActivityFeed {
                                            snap: display_snap.clone(),
                                            title: "Activity",
                                            embedded: true,
                                            show_view_all: false,
                                            show_filters: true,
                                            filters_open_ext: Some(activity_filters_open),
                                            filters_ext: Some(activity_filters),
                                            currency: cur,
                                            fiat_code: cur_fiat,
                                            fx_rates: fx.clone(),
                                            nav_section,
                                            nav_child,
                                        }
                                    }
                                }
                                if (mounted_mask & nav_section_bit(NavSection::Apps)) != 0 {
                                    div {
                                        class: "wallet-nav-slot",
                                        hidden: active_section != NavSection::Apps,
                                        inert: active_section != NavSection::Apps,
                                        "aria-hidden": if active_section != NavSection::Apps { Some("true") } else { None },
                                        apps::ConnectedAppsPanel {
                                            snap: display_snap.clone(),
                                            view: collection_view,
                                            nav_child,
                                            query_ext: Some(apps_query),
                                            browser_tabs: Some(browser_tabs),
                                            is_visible: active_section == NavSection::Apps && active_child.is_none(),
                                            focused_tile_ext: Some(apps_focused_tile),
                                        }
                                    }
                                }
                                if (mounted_mask & nav_section_bit(NavSection::Collectables)) != 0 {
                                    div {
                                        class: "wallet-nav-slot",
                                        hidden: active_section != NavSection::Collectables,
                                        inert: active_section != NavSection::Collectables,
                                        "aria-hidden": if active_section != NavSection::Collectables { Some("true") } else { None },
                                        collectables::InventoryPanel {
                                            chain: display_profile.chain.clone(),
                                            snap: display_snap.clone(),
                                            view: collection_view,
                                            nav_child,
                                            query_ext: Some(collectables_query),
                                            selected_outpoints_ext: Some(selected_collectables),
                                            selected_bnt_ext: Some(selected_bnt),
                                            dock_spec: Some(dock_spec),
                                            dock_trigger: Some(dock_trigger),
                                            is_visible: active_section == NavSection::Collectables && active_child.is_none(),
                                        }
                                    }
                                }
                                if (mounted_mask & nav_section_bit(NavSection::Friends)) != 0 {
                                    div {
                                        class: "wallet-nav-slot",
                                        hidden: active_section != NavSection::Friends,
                                        inert: active_section != NavSection::Friends,
                                        "aria-hidden": if active_section != NavSection::Friends { Some("true") } else { None },
                                        friends::FriendsPanel {
                                            chain: display_profile.chain.clone(),
                                            view: collection_view,
                                            nav_child,
                                            query_ext: Some(friends_query),
                                            account_id: Some(display_profile.account_id.clone()),
                                            friends_rev: friends::current_friends_rev(),
                                            is_visible: active_section == NavSection::Friends && active_child.is_none(),
                                        }
                                    }
                                }
                                if (mounted_mask & nav_section_bit(NavSection::Identity)) != 0 {
                                    div {
                                        class: "wallet-nav-slot",
                                        hidden: active_section != NavSection::Identity,
                                        inert: active_section != NavSection::Identity,
                                        "aria-hidden": if active_section != NavSection::Identity { Some("true") } else { None },
                                        panels::IdentityPanel {
                                            profile: display_profile.clone(),
                                            snap: display_snap.clone(),
                                            toast,
                                        }
                                    }
                                }
                                if (mounted_mask & nav_section_bit(NavSection::Settings)) != 0 {
                                    div {
                                        class: "wallet-nav-slot",
                                        hidden: active_section != NavSection::Settings,
                                        inert: active_section != NavSection::Settings,
                                        "aria-hidden": if active_section != NavSection::Settings { Some("true") } else { None },
                                        panels::SettingsPanel {
                                            snap: display_snap.clone(),
                                            appearance,
                                            nav_child,
                                            fiat_code,
                                            accepted_coins,
                                        }
                                    }
                                }
                            }
                        }
                        }

                        // Bottom navigation / action bar for compact & mobile layouts (`src/components/WalletNav.tsx` lines 946-1003)
                        nav {
                            class: "wallet-nav-bar",
                            aria_label: if pending_perm.is_some() { "Permission decision" } else if active_dock.is_some() { "Wallet action" } else { "Wallet sections" },
                            "data-permission": if pending_perm.is_some() || active_dock.is_some() { Some("") } else { None },
                            "data-cta": compact_nav_cta_attr,
                            div {
                                class: "wallet-nav-bar-track",
                                role: if pending_perm.is_some() || active_dock.is_some() { "group" } else { "tablist" },
                                "data-permission": if pending_perm.is_some() || has_detail_actions_attr.is_some() { Some("") } else { None },
                                if let Some(ref modal) = pending_perm {
                                    permissions::CompactPermissionNavFooter {
                                        modal: modal.clone(),
                                        toast: Some(toast),
                                        nav_bridge: Some(perm_nav_bridge),
                                    }
                                } else if let Some(ref spec) = active_dock {
                                    WalletActionBarFooter {
                                        spec: spec.clone(),
                                        trigger: dock_trigger,
                                    }
                                } else {
                                    for (idx, sec) in NavSection::ALL.into_iter().enumerate() {
                                        button {
                                            r#type: "button",
                                            role: "tab",
                                            class: "wallet-nav-tab",
                                            title: "{sec.label()}",
                                            aria_selected: active_section == sec,
                                            "data-selected": if active_section == sec { Some("") } else { None },
                                            "data-before-selected": if NavSection::ALL.get(idx + 1) == Some(&active_section) { Some("") } else { None },
                                            onclick: move |_| { crate::sound::click();
                                                if !selected_collectables.peek().is_empty() {
                                                    selected_collectables.set(BTreeSet::new());
                                                }
                                                if !selected_bnt.peek().is_empty() {
                                                    selected_bnt.set(BTreeSet::new());
                                                }
                                                if dock_spec.peek().is_some() {
                                                    dock_spec.set(None);
                                                }
                                                if sec == NavSection::Apps && active_section == NavSection::Apps {
                                                    if browser_foreground {
                                                        if nav_child.peek().is_some() {
                                                            nav_child.set(None);
                                                        }
                                                    } else if !has_stage_child {
                                                        if let Some(tab) = browser_tabs.write().focus_tab(None) {
                                                            nav_child.set(Some(NavChild::AppBrowser {
                                                                origin: tab.origin,
                                                                name: tab.name,
                                                                url: tab.url,
                                                            }));
                                                        }
                                                    } else if nav_child.peek().is_some() {
                                                        nav_child.set(None);
                                                    }
                                                } else {
                                                    if *nav_section.peek() != sec {
                                                        nav_section.set(sec);
                                                    }
                                                    if nav_child.peek().is_some() {
                                                        nav_child.set(None);
                                                    }
                                                }
                                            },
                                            match sec {
                                                NavSection::Activity => rsx! { ActivityIcon { size: 18 } },
                                                NavSection::Apps => rsx! { AppsIcon { size: 18 } },
                                                NavSection::Collectables => rsx! { CollectablesIcon { size: 18 } },
                                                NavSection::Friends => rsx! { FriendsIcon { size: 18 } },
                                                NavSection::Identity => rsx! { IdentityIcon { size: 18 } },
                                                NavSection::Settings => rsx! { SettingsIcon { size: 18 } },
                                            }
                                            span { class: "wallet-nav-tab-label", "{sec.label()}" }
                                            span { class: "wallet-nav-tab-label-short", "{sec.short_label()}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

            }

            // ── Right Side Column (`src/components/DashboardSideColumn.tsx`) ──
            side::DashboardSideColumn {
                snap: display_snap,
                active_coin,
                accepted_coins: accepted_now,
                currency: cur,
                fiat_code: cur_fiat,
                fx_rates: fx,
                nav_section,
                nav_child,
                toast,
            }
        }
    }
}

/// Move an elsewhere-held viewed account quietly before opening a spend flow.
/// Fails closed: if move or switch fails, the active signing session stays untouched
/// and the spend panel does not open.
fn child_supports_dock_for(
    active_child: &Option<NavChild>,
    active_section: NavSection,
    has_collect_selection: bool,
    has_app_focus: bool,
) -> bool {
    let child_supports_dock = matches!(
        active_child,
        Some(
            NavChild::Send(_)
                | NavChild::Swap
                | NavChild::SwapOffers
                | NavChild::SwapDetail(_)
                | NavChild::CollectableDetails(_)
                | NavChild::BntAssetDetails(_)
                | NavChild::SendCollectable(_)
                | NavChild::SendCollectables(_)
                | NavChild::SendBnt(_)
                | NavChild::BurnAsset(_)
                | NavChild::BurnCollectables(_)
                | NavChild::BurnBnt(_)
                | NavChild::AddFriend
                | NavChild::FriendDetails(_)
                | NavChild::AppDetails(_)
                | NavChild::AppLaunch { .. }
                | NavChild::Notes
                | NavChild::Setting(
                    crate::machines::SettingSubpage::Import
                        | crate::machines::SettingSubpage::WipeWallet
                )
        )
    );
    let collect_selection_dock = active_child.is_none()
        && active_section == NavSection::Collectables
        && has_collect_selection;
    let apps_selection_dock =
        active_child.is_none() && active_section == NavSection::Apps && has_app_focus;
    child_supports_dock || collect_selection_dock || apps_selection_dock
}

#[allow(clippy::too_many_arguments)]
fn start_spend_from_view(
    viewed_index: Option<u32>,
    target: NavChild,
    services: Arc<AppServices>,
    mut snapshot: Signal<WalletSnapshot>,
    app_machine: AeonMachineHandle<AppMachine>,
    account_chart: AeonMachineHandle<WalletAccountMenuMachine>,
    mut nav_child: Signal<Option<NavChild>>,
    mut toast: Signal<Option<ToastNotice>>,
    taking_viewed: Arc<AtomicBool>,
) {
    let Some(idx) = viewed_index else {
        nav_child.set(Some(target));
        return;
    };
    if taking_viewed.swap(true, Ordering::SeqCst) {
        return;
    }
    spawn(async move {
        match services.take_viewed_account_for_spend(idx).await {
            Ok(next_profile) => {
                let expected_id = next_profile.account_id.clone();
                let expected_gen = next_profile.generation;
                let svc_snap = Arc::clone(&services);
                let next_prof_snap = next_profile.clone();
                let Ok(next_snap) = services
                    .engine
                    .runtime_handle()
                    .spawn_blocking(move || svc_snap.fast_switch_snapshot(&next_prof_snap))
                    .await
                else {
                    toast.set(Some(ToastNotice {
                        title: "Move wallet".into(),
                        body: Some("Snapshot task failed after switching wallet.".into()),
                        tone: "error",
                    }));
                    taking_viewed.store(false, Ordering::SeqCst);
                    return;
                };
                let still_current = services
                    .current_session_summary()
                    .is_some_and(|s| s.account_id == expected_id && s.generation == expected_gen);
                if !still_current {
                    taking_viewed.store(false, Ordering::SeqCst);
                    return;
                }
                let sats = next_snap.balance.displayed_sats;
                snapshot.set(next_snap);
                app_machine.send(AppEvent::AccountSwitched {
                    profile: session_to_wallet_profile(&next_profile),
                    balance_sats: sats,
                });
                account_chart.send(WalletAccountMenuEvent::View {
                    account_index: None,
                });
                nav_child.set(Some(target));
                services.spawn_post_switch_reconcile(expected_id, expected_gen);
            }
            Err(e) => {
                toast.set(Some(ToastNotice {
                    title: "Move wallet".into(),
                    body: Some(e),
                    tone: "error",
                }));
            }
        }
        taking_viewed.store(false, Ordering::SeqCst);
    });
}
