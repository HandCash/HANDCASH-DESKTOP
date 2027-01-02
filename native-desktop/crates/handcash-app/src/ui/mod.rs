// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 Pure-Rust Dioxus + Aeon UI port of HandCash Desktop (`src/App.tsx`,
//! `src/components/*`, `src/styles/handcash.css`, `src/styles/layout-compact.css`).

pub mod activity;
pub mod artwork;
pub mod app_browser;
pub mod apps;
pub mod auth;
pub mod chrome;
pub mod collectables;
pub mod collectables_extra;
pub mod dashboard;
pub mod devices;
pub mod friends;
pub mod import;
pub mod messages;
pub mod panels;
pub mod permissions;
pub mod platform_extras;
pub mod primitives;
pub mod send;
pub mod side;
pub mod solana;
pub mod support;
pub mod swaps;

use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use crate::icons::{HandCashBrandMark, LockIcon, ScanQrIcon};
use crate::machines::{
    app_state_to_wallet_session, resolve_wallet_status, session_to_wallet_profile, AuthFormMode,
    DisplayCurrency, NavChild, NavSection, ToastNotice,
};
use crate::state::AppServices;
use crate::theme::{cached_theme_override_css, read_resolved_theme, HandCashThemeProvider};
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::aeon_primitives::AsideState;
use aeon_ui::{app_shell, button};
use dioxus::prelude::*;
use handcash_machines::app::{AppEvent, AppMachine, AppState};
use handcash_machines::wallet_status::{
    WalletStatusEvent, WalletStatusInput, WalletStatusMachine,
};
use std::sync::Arc;

#[component]
pub fn HandCashApp() -> Element {
    let services = use_context::<Arc<AppServices>>();
    use_hook(|| {
        crate::sound::set_sfx_enabled_global(services.sfx_enabled());
    });
    let mut shell_ui = use_signal(|| (read_resolved_theme(), false));
    let appearance = use_signal(|| services.load_appearance());
    let existing_vault = use_hook(|| services.load_vault_record());

    // Auto-unlock passwordless vaults (mirrors `src/App.tsx` + `src/wallet/deviceLockPrefs.ts`).
    let initial_session = use_hook(|| {
        let s = if let Some(s) = services.current_session_summary() {
            Some(s)
        } else if let Some(Ok(s)) = services.try_auto_unlock() {
            Some(s)
        } else {
            None
        };
        if s.is_some() {
            services.spawn_sync_identities_from_peers();
            services.spawn_recompose_if_empty(false);
            services.spawn_holding_service();
        }
        s
    });

    let mut snapshot = use_signal(|| services.read_snapshot());
    let app_machine = use_aeon_machine::<AppMachine>();
    use_hook(|| {
        let snap = snapshot.peek().clone();
        let has_vault = existing_vault.is_some();
        app_machine.send(AppEvent::Bridge {
            online: snap.bridge_online,
        });
        if let Some(err) = services.vault_open_error() {
            app_machine.send(AppEvent::Fail { error: err });
            return;
        }
        let orphaned_toolbox = !has_vault && services.has_orphaned_wallet_data();
        app_machine.send(AppEvent::Bootstrapped {
            has_vault,
            version: env!("CARGO_PKG_VERSION").to_string(),
            orphaned_toolbox,
        });
        if let Some(ref s) = initial_session {
            app_machine.send(AppEvent::Unlocked {
                profile: session_to_wallet_profile(s),
                balance_sats: snap.balance.displayed_sats,
            });
        }
    });

    let wallet_status = use_aeon_machine_with::<WalletStatusMachine>(WalletStatusInput {
        session: app_state_to_wallet_session(app_machine.peek_snapshot().value),
        network_online: true,
        bridge_online: snapshot.peek().bridge_online,
        ..Default::default()
    });

    let mut nav_section = use_signal(|| NavSection::Activity);
    let mut nav_child = use_signal(|| Option::<NavChild>::None);
    let currency = use_signal(|| DisplayCurrency::Usd);
    let fiat_code = use_signal(|| services.load_fiat_currency());
    let mut accepted_coins = use_signal(|| services.load_accepted_coins());
    let mut fx_rates = use_signal(|| services.current_fx_rates());
    let mut toast = use_signal(|| Option::<ToastNotice>::None);
    let mut fresh_mnemonic = use_signal(|| Option::<String>::None);

    // Auto-dismiss toasts on the exact TS schedule (`src/wallet/toast.ts`):
    // copied=4.5s, success=5.5s, neutral=10.5s, error=14s. A newer toast or
    // manual dismiss bumps `toast_gen` so an older timer never clears it.
    {
        let svc_toast = Arc::clone(&services);
        let toast_gen = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(0u64)));
        use_effect(move || {
            let current = toast.read().clone();
            let gen = toast_gen.get().wrapping_add(1);
            toast_gen.set(gen);
            if let Some(notice) = current {
                let title_lower = notice.title.to_ascii_lowercase();
                let is_copy_toast =
                    title_lower.starts_with("copied") || title_lower.ends_with("copied");
                if notice.tone == "error" {
                    crate::sound::play(crate::sound::WalletSound::Error);
                } else if notice.tone == "success" && !is_copy_toast {
                    crate::sound::play(crate::sound::WalletSound::Success);
                }
                let dur = std::time::Duration::from_millis(notice.duration_ms());
                let gen_ref = std::rc::Rc::clone(&toast_gen);
                let rt = svc_toast.engine.runtime_handle().clone();
                spawn(async move {
                    let _ = rt
                        .spawn(async move {
                            tokio::time::sleep(dur).await;
                        })
                        .await;
                    if gen_ref.get() == gen {
                        toast.set(None);
                    }
                });
            }
        });
    }

    let initial_auth_mode = if existing_vault.is_some() {
        AuthFormMode::Unlock
    } else {
        AuthFormMode::Entry
    };
    let mut auth_mode = use_signal(move || initial_auth_mode);

    // Keep WalletStatusMachine synchronized with AppMachine session transitions
    // and reload persisted accepted_coins when entering Ready (e.g. after onboarding).
    {
        let svc_acc = Arc::clone(&services);
        use_effect(move || {
            let st = app_machine.state();
            wallet_status.send(WalletStatusEvent::Session {
                session: app_state_to_wallet_session(st),
            });
            if st == AppState::Ready {
                if svc_acc.current_session_summary().is_none() {
                    auth_mode.set(if svc_acc.load_vault_record().is_some() {
                        AuthFormMode::Unlock
                    } else {
                        AuthFormMode::Entry
                    });
                    app_machine.send(AppEvent::Lock);
                    return;
                }
                let loaded = svc_acc.load_accepted_coins();
                if *accepted_coins.peek() != loaded {
                    accepted_coins.set(loaded);
                }
            }
        });
    }

    // Live FX rate & coin market board updates + initial background fetch + 5-min refresh.
    {
        let svc_fx = Arc::clone(&services);
        use_future(move || {
            let svc = Arc::clone(&svc_fx);
            async move {
                let mut rx = svc.subscribe_fx();
                let svc_fetch = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    svc_fetch.clone().refresh_fx_rates_async().await;
                    svc_fetch.clone().refresh_market_board_async(false).await;
                    let mut interval = tokio::time::interval(std::time::Duration::from_secs(300));
                    interval.tick().await;
                    loop {
                        interval.tick().await;
                        svc_fetch.clone().refresh_fx_rates_async().await;
                        svc_fetch.clone().refresh_market_board_async(false).await;
                    }
                });
                while rx.changed().await.is_ok() {
                    fx_rates.set(rx.borrow().clone());
                }
            }
        });
    }

    // Live reactive updates from WalletEngine push patches (0Hz when idle).
    // Offload `read_snapshot` to Tokio's blocking pool and coalesce rapid patch bursts
    // so SQLite reads + base64 art hydration never stall the UI thread.
    {
        let svc_patch = Arc::clone(&services);
        use_future(move || {
            let svc = Arc::clone(&svc_patch);
            async move {
                let mut rx = svc.subscribe_patches();
                while rx.changed().await.is_ok() {
                    // Coalesce rapid BRC-100 / engine write bursts into one snapshot rebuild.
                    let _ = svc
                        .engine
                        .runtime_handle()
                        .spawn(async {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        })
                        .await;
                    let _ = rx.borrow_and_update();
                    if crate::legacy_import::consume_pending_import_navigation() {
                        nav_section.set(NavSection::Settings);
                        nav_child.set(Some(NavChild::Setting(crate::machines::SettingSubpage::Import)));
                    }
                    let svc_bg = Arc::clone(&svc);
                    let Ok((gen_before, next)) = svc
                        .engine
                        .runtime_handle()
                        .spawn_blocking(move || {
                            let before = svc_bg
                                .current_session_summary()
                                .map(|s| (s.account_id, s.generation));
                            let snap = svc_bg.read_snapshot();
                            (before, snap)
                        })
                        .await
                    else {
                        continue;
                    };
                    let gen_after = svc
                        .current_session_summary()
                        .map(|s| (s.account_id, s.generation));
                    if gen_before != gen_after {
                        if gen_after.is_none()
                            && app_machine.peek_snapshot().value == AppState::Ready
                        {
                            auth_mode.set(if svc.load_vault_record().is_some() {
                                AuthFormMode::Unlock
                            } else {
                                AuthFormMode::Entry
                            });
                            app_machine.send(AppEvent::Lock);
                        }
                        continue;
                    }
                    let prev = snapshot.peek();
                    let prev_online = prev.bridge_online;
                    let prev_sats = prev.balance.displayed_sats;
                    let prev_syncing = prev.sync.any_syncing();
                    let changed = *prev != next;
                    drop(prev);
                    if !changed {
                        continue;
                    }
                    let sats = next.balance.displayed_sats;
                    let online = next.bridge_online;
                    let syncing = next.sync.any_syncing();
                    snapshot.set(next);
                    if syncing != prev_syncing {
                        wallet_status.send(WalletStatusEvent::SyncHealth {
                            health: handcash_machines::wallet_status::SyncHealth {
                                phase: if syncing {
                                    handcash_machines::wallet_status::SyncHealthPhase::Syncing
                                } else {
                                    handcash_machines::wallet_status::SyncHealthPhase::Ok
                                },
                                ..Default::default()
                            },
                        });
                    }
                    if app_machine.peek_snapshot().value == AppState::Ready
                        && svc.current_session_summary().is_none()
                    {
                        auth_mode.set(if svc.load_vault_record().is_some() {
                            AuthFormMode::Unlock
                        } else {
                            AuthFormMode::Entry
                        });
                        app_machine.send(AppEvent::Lock);
                    }
                    if online != prev_online {
                        app_machine.send(AppEvent::Bridge { online });
                        wallet_status.send(WalletStatusEvent::Bridge { online });
                    }
                    if sats != prev_sats {
                        app_machine.send(AppEvent::Refreshed { balance_sats: sats });
                    }
                }
            }
        });
    }

    // Live Omarchy theme updates.
    {
        let svc_theme = Arc::clone(&services);
        use_future(move || {
            let svc = Arc::clone(&svc_theme);
            async move {
                let mut rx = svc.subscribe_theme();
                while rx.changed().await.is_ok() {
                    shell_ui.write().0 = rx.borrow().clone();
                }
            }
        });
    }

    let resolved = shell_ui.read().0.with_preference(*appearance.read());
    let theme_override_css = cached_theme_override_css(&resolved);

    let app_state = app_machine.state();
    let app_ctx = app_machine.context();
    let app_state_attr = app_machine.state_attr();
    let status_state = wallet_status.state();
    let status_ctx = wallet_status.context();
    let status_view = resolve_wallet_status(status_state);
    let is_refreshing = status_ctx.refreshing;

    let svc_migration = Arc::clone(&services);
    use_effect(move || {
        if app_machine.state() == AppState::Ready && svc_migration.consume_cloud_migration_intent() {
            nav_section.set(NavSection::Settings);
            nav_child.set(Some(NavChild::Setting(crate::machines::SettingSubpage::Import)));
        }
    });

    let svc_sync = Arc::clone(&services);
    let svc_lock = Arc::clone(&services);

    rsx! {
        HandCashThemeProvider {
            mode: resolved.mode,
            if !cfg!(feature = "desktop") {
                link {
                    rel: "stylesheet",
                    href: "https://fonts.googleapis.com/css2?family=Archivo:wght@400;500;600;700&family=Syncopate:wght@700&display=swap",
                }
                style { "{SCOPED_SHEETS.as_str()}" }
            }
            style { "{theme_override_css}" }

            // Stands in for `<html>`, which Dioxus Native cannot tag (see `css_scope`).
            div {
                class: ROOT_CLASSES,
                "data-hc": "",
                "data-aeon-mode": resolved.mode.as_str(),
                "data-aeon-platform": PLATFORM,
                "data-omarchy-theme": resolved.omarchy_name.as_deref(),
            app_shell::Root {
                aside: AsideState::Collapsed,
                dock_visible: false,
                observe_layout_mode: false,
                class: "app-shell",
                "data-app-state": "{app_state_attr}",

                // ── Top Titlebar (`src/App.tsx` lines 399-436) ──
                app_shell::Header { class: "titlebar aeon-titlebar",
                    BrandLogo { size: 28, show_wordmark: true }

                    div { class: "titlebar-end", "data-aeon-no-drag": "",
                        // WalletStatusPill
                        if app_state == AppState::Ready {
                            button {
                                r#type: "button",
                                class: "status-pill status-pill-btn",
                                "data-aeon-scope": "wallet-status",
                                "data-aeon-no-drag": "",
                                "data-aeon-state": status_view.state_attr,
                                "data-tone": status_view.tone.as_str(),
                                title: "{status_view.detail}",
                                disabled: is_refreshing,
                                onclick: move |_| { crate::sound::click();
                                    wallet_status.send(WalletStatusEvent::Refresh);
                                    if !wallet_status.peek_snapshot().context.refreshing {
                                        return;
                                    }
                                    wallet_status.send(WalletStatusEvent::SyncHealth {
                                        health: handcash_machines::wallet_status::SyncHealth {
                                            phase: handcash_machines::wallet_status::SyncHealthPhase::Syncing,
                                            ..Default::default()
                                        },
                                    });
                                    let svc_sync = Arc::clone(&svc_sync);
                                    spawn(async move {
                                        let svc_bg = Arc::clone(&svc_sync);
                                        let res = svc_sync
                                            .engine
                                            .runtime_handle()
                                            .spawn(async move {
                                                let first = svc_bg.sync_now_async().await;
                                                match first {
                                                    Err(ref err)
                                                        if crate::health::is_transient_sync_error(
                                                            err,
                                                        ) =>
                                                    {
                                                        tokio::time::sleep(
                                                            std::time::Duration::from_millis(600),
                                                        )
                                                        .await;
                                                        svc_bg.sync_now_async().await
                                                    }
                                                    other => other,
                                                }
                                            })
                                            .await
                                            .unwrap_or_else(|e| Err(format!("Sync task failed: {e}")));
                                        match res {
                                            Ok(msg) => {
                                                let svc_snap = Arc::clone(&svc_sync);
                                                let Ok(next) = svc_sync
                                                    .engine
                                                    .runtime_handle()
                                                    .spawn_blocking(move || svc_snap.read_snapshot())
                                                    .await
                                                else {
                                                    wallet_status.send(WalletStatusEvent::RefreshDone);
                                                    return;
                                                };
                                                let sats = next.balance.displayed_sats;
                                                let online = next.bridge_online;
                                                snapshot.set(next);
                                                app_machine.send(AppEvent::Bridge { online });
                                                app_machine.send(AppEvent::Refreshed { balance_sats: sats });
                                                wallet_status.send(WalletStatusEvent::Bridge { online });
                                                wallet_status.send(WalletStatusEvent::SyncHealth {
                                                    health: handcash_machines::wallet_status::SyncHealth {
                                                        phase: handcash_machines::wallet_status::SyncHealthPhase::Ok,
                                                        ..Default::default()
                                                    },
                                                });
                                                toast.set(Some(ToastNotice {
                                                    title: "Synced".into(),
                                                    body: Some(msg),
                                                    tone: "success",
                                                }));
                                            }
                                            Err(e) if crate::health::is_transient_sync_error(&e) => {
                                                wallet_status.send(WalletStatusEvent::SyncHealth {
                                                    health: handcash_machines::wallet_status::SyncHealth {
                                                        phase: handcash_machines::wallet_status::SyncHealthPhase::Ok,
                                                        reason: Some(handcash_machines::wallet_status::SyncReason::Timeout),
                                                        ..Default::default()
                                                    },
                                                });
                                                toast.set(Some(ToastNotice {
                                                    title: "Network slow".into(),
                                                    body: Some(e),
                                                    tone: "warn",
                                                }));
                                            }
                                            Err(e) => {
                                                wallet_status.send(WalletStatusEvent::SyncHealth {
                                                    health: handcash_machines::wallet_status::SyncHealth {
                                                        phase: handcash_machines::wallet_status::SyncHealthPhase::Error,
                                                        ..Default::default()
                                                    },
                                                });
                                                toast.set(Some(ToastNotice {
                                                    title: "Refresh failed".into(),
                                                    body: Some(e),
                                                    tone: "error",
                                                }));
                                            }
                                        }
                                        wallet_status.send(WalletStatusEvent::RefreshDone);
                                    });
                                },
                                span { class: "status-dot", "data-tone": status_view.tone.as_str() }
                                span {
                                    class: "status-pill-sizer",
                                    aria_hidden: true,
                                    "Syncing"
                                }
                                primitives::TextOverflowCarousel {
                                    label: status_view.label.to_string(),
                                    class: "status-pill-label".to_string(),
                                    max_fit_chars: 7,
                                    animate_on_aeon: true,
                                }
                            }
                        } else {
                            div {
                                class: "status-pill",
                                "data-aeon-scope": "wallet-status",
                                "data-aeon-no-drag": "",
                                "data-aeon-state": status_view.state_attr,
                                "data-tone": status_view.tone.as_str(),
                                title: "{status_view.detail}",
                                span { class: "status-dot", "data-tone": status_view.tone.as_str() }
                                span {
                                    class: "status-pill-sizer",
                                    aria_hidden: true,
                                    "Syncing"
                                }
                                primitives::TextOverflowCarousel {
                                    label: status_view.label.to_string(),
                                    class: "status-pill-label".to_string(),
                                    max_fit_chars: 7,
                                    animate_on_aeon: true,
                                }
                            }
                        }

                        if app_state == AppState::Ready {
                            div { class: "titlebar-actions",
                                button {
                                    r#type: "button",
                                    class: "titlebar-action-btn",
                                    aria_label: "Scan QR code",
                                    title: "Scan QR code",
                                    onclick: move |_| { crate::sound::click();
                                        nav_child.set(Some(NavChild::Scan));
                                    },
                                    ScanQrIcon { size: 18 }
                                }
                                button {
                                    r#type: "button",
                                    class: "titlebar-action-btn",
                                    aria_label: "Lock wallet",
                                    title: "Lock wallet",
                                    onclick: move |_| { crate::sound::click();
                                        svc_lock.lock();
                                        snapshot.set(svc_lock.read_snapshot());
                                        toast.set(None);
                                        fresh_mnemonic.set(None);
                                        nav_child.set(None);
                                        nav_section.set(NavSection::Activity);
                                        auth_mode.set(AuthFormMode::Unlock);
                                        app_machine.send(AppEvent::Lock);
                                    },
                                    LockIcon { size: 18 }
                                }
                            }
                        }
                    }
                }

                // ── Main Stage (`src/App.tsx` lines 438-497) ──
                app_shell::Content { class: "stage",
                    match app_state {
                        AppState::Boot => rsx! {
                            auth::AuthShell { state: "loading",
                                section { class: "auth-screen", "data-aeon-state": "loading",
                                    div { class: "auth-copy",
                                        h1 { class: "auth-title", "Opening…" }
                                        p { class: "auth-lede", "Getting your wallet ready." }
                                    }
                                }
                            }
                        },
                        AppState::Failure => rsx! {
                            auth::AuthShell { state: "failure",
                                section { class: "auth-screen", "data-aeon-state": "failure",
                                    div { class: "auth-copy",
                                        h1 { class: "auth-title", "Something broke" }
                                        if let Some(ref err) = app_ctx.error {
                                            p { class: "error auth-error", "{err}" }
                                        }
                                    }
                                    button::Root {
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary auth-submit",
                                        onclick: {
                                            let svc_retry = Arc::clone(&services);
                                            move |_| {
                                                if let Some(err) = svc_retry.vault_open_error() {
                                                    app_machine.send(AppEvent::Fail { error: err });
                                                    return;
                                                }
                                                let has_vault = svc_retry.load_vault_record().is_some();
                                                let orphaned_toolbox = !has_vault && svc_retry.has_orphaned_wallet_data();
                                                app_machine.send(AppEvent::ClearError);
                                                app_machine.send(AppEvent::Bootstrapped {
                                                    has_vault,
                                                    version: env!("CARGO_PKG_VERSION").to_string(),
                                                    orphaned_toolbox,
                                                });
                                            }
                                        },
                                        button::Label { "Retry" }
                                    }
                                }
                            }
                        },
                        AppState::Onboarding | AppState::Locked => {
                            let auth_state: &'static str = if shell_ui.read().1 {
                                "keys-backup"
                            } else if app_state == AppState::Locked {
                                "locked"
                            } else {
                                "onboarding"
                            };
                            rsx! {
                                auth::AuthShell {
                                    state: auth_state,
                                    dark_mode: resolved.mode == aeon_ui::AeonMode::Dark,
                                    auth::AuthFlow {
                                        is_locked: app_state == AppState::Locked,
                                        auth_mode,
                                        app_machine,
                                        snapshot,
                                        fiat_code,
                                        fresh_mnemonic,
                                        toast,
                                        on_keys_backup: Some(EventHandler::new(move |v| {
                                            if shell_ui.peek().1 != v {
                                                shell_ui.write().1 = v;
                                            }
                                        })),
                                    }
                                }
                            }
                        }
                        AppState::Ready => {
                            if let Some(profile) = services.current_session_summary() {
                                rsx! {
                                    dashboard::Dashboard {
                                        profile,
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
                            } else {
                                rsx! {
                                    auth::AuthShell { state: "loading",
                                        section { class: "auth-screen", "data-aeon-state": "loading",
                                            div { class: "auth-copy",
                                                h1 { class: "auth-title", "Session locked" }
                                                p { class: "auth-lede", "Unlock your wallet to continue." }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                {
                    let live_call = crate::p2p_chat_calls::current_call_snapshot();
                    let call_peer_accept = live_call.peer_id.clone();
                    let call_peer_decline = live_call.peer_id.clone();
                    let call_peer_hangup = live_call.peer_id.clone();
                    let svc_accept = Arc::clone(&services);
                    let svc_decline = Arc::clone(&services);
                    let svc_hangup = Arc::clone(&services);
                    let elapsed = if live_call.state == "active" && live_call.started_at_ms > 0 {
                        crate::state::now_ms().saturating_sub(live_call.started_at_ms) as u64
                    } else {
                        0
                    };
                    let shot_ver = crate::p2p_chat_calls::current_screenshot_toast();
                    let svc_dl = Arc::clone(&services);
                    let svc_inst = Arc::clone(&services);
                    rsx! {
                        permissions::PermissionModalHost {
                            wallet_unlocked: app_state == AppState::Ready,
                            toast: Some(toast),
                        }
                        platform_extras::UpdatePrompt {
                            live_from_services: true,
                            on_download: move |_| {
                                let svc_bg = Arc::clone(&svc_dl);
                                spawn(async move {
                                    let _ = tokio::task::spawn_blocking(move || {
                                        svc_bg.updater.download();
                                    })
                                    .await;
                                });
                            },
                            on_install: move |_| {
                                let svc_bg = Arc::clone(&svc_inst);
                                spawn(async move {
                                    let res = tokio::task::spawn_blocking(move || {
                                        svc_bg.updater.install()
                                    })
                                    .await;
                                    if matches!(res, Ok(Ok(_))) {
                                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                                        std::process::exit(0);
                                    }
                                });
                            },
                        }
                        platform_extras::CallDock {
                            state: live_call.state,
                            peer_label: live_call.peer_label,
                            status_label: live_call.status_label,
                            elapsed_ms: elapsed,
                            muted: live_call.muted,
                            camera_on: live_call.camera_on,
                            encrypted: live_call.encrypted,
                            on_accept: move |_| {
                                let _ = crate::p2p_chat_calls::accept_live_call();
                                crate::p2p_chat_calls::dispatch_call_signal(Arc::clone(&svc_accept), call_peer_accept.clone(), "answer");
                            },
                            on_decline: move |_| {
                                let _ = crate::p2p_chat_calls::dismiss_live_call();
                                crate::p2p_chat_calls::dispatch_call_signal(Arc::clone(&svc_decline), call_peer_decline.clone(), "decline");
                            },
                            on_toggle_mute: move |_| { let _ = crate::p2p_chat_calls::toggle_call_mute(); },
                            on_toggle_camera: move |_| { let _ = crate::p2p_chat_calls::toggle_call_camera(); },
                            on_hang_up: move |_| {
                                let _ = crate::p2p_chat_calls::hang_up_live_call();
                                crate::p2p_chat_calls::dispatch_call_signal(Arc::clone(&svc_hangup), call_peer_hangup.clone(), "hangup");
                            },
                            on_dismiss: move |_| { let _ = crate::p2p_chat_calls::dismiss_live_call(); },
                        }
                        platform_extras::ScreenshotToast { copied_version: shot_ver }
                    }
                }
            }
            }
        }
    }
}

/// 1:1 port of `src/components/BrandLogo.tsx`.
#[component]
pub fn BrandLogo(
    #[props(default = 28)] size: u32,
    #[props(default = true)] show_wordmark: bool,
) -> Element {
    rsx! {
        div {
            class: "brand",
            "data-aeon-scope": "identity",
            "data-aeon-part": "root",
            span { class: "brand-mark-wrap",
                HandCashBrandMark { size }
            }
            if show_wordmark {
                div { class: "brand-wordmark",
                    div { class: "brand-name", "HandCash" }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/EmptyState.tsx`.
#[component]
pub fn EmptyState(
    title: String,
    #[props(default = None)] body: Option<String>,
    #[props(default = None)] icon: Option<Element>,
    #[props(default = None)] action: Option<Element>,
) -> Element {
    rsx! {
        div {
            class: "empty-state",
            "data-aeon-scope": "empty-state",
            role: "status",
            if let Some(ic) = icon {
                div { class: "empty-state-icon", "aria-hidden": "true", {ic} }
            }
            h3 { class: "empty-state-title", "{title}" }
            if let Some(b) = body {
                p { class: "empty-state-body", "{b}" }
            }
            if let Some(act) = action {
                div { class: "empty-state-action", {act} }
            }
        }
    }
}
