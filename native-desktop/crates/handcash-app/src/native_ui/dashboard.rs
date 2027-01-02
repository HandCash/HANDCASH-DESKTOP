// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of the unlocked HandCash Dashboard:
//! titlebar, wallet hero, balance toggle, Send/Receive actions, 6-section nav stage
//! (`Activity`, `Apps`, `Collectables`, `Friends`, `Identity`, `Settings`), and side column.

use crate::machines::{DisplayCurrency, FiatCode, MarketCoin, NavChild, NavSection, ToastNotice};
use crate::multicoin::{coin_address_hint, format_coin_units};
use crate::native_ui::bootstrap::project_brand_header;
use crate::native_ui::panels::{
    project_burn_collectables, project_collectable_detail, project_collectables_section,
    project_dev_keys_panel, project_messages_panel, project_send_collectables,
    project_setting_subpage, project_settings_section, project_swap_detail, project_swap_offers,
    project_swap_panel, CollectablesState, DevKeysState, DevicesState, LegacyImportState,
    MessagesState, SettingsSubState, SwapDraft,
};
use crate::native_ui::{project_text_overflow, ActionRegistry, InputField, TreeAction};
use crate::state::{
    format_bsv, format_fiat_value, now_ms, AppServices, FxRates, LabFeature, SessionSummary,
    WalletSnapshot,
};
use crate::swap_service::{fill_offer, parse_swap_asset};
use crate::theme::AppearancePreference;
use aeon_native::{ImageAttr, NodeId, TreeBuilder};

#[derive(Default)]
pub struct SendDraft {
    pub machine: crate::native_ui::MachineHost<handcash_machines::send::SendMachine>,
    pub recipient: String,
    pub amount_sats: String,
    pub status: Option<String>,
    pub pending_units: Option<u64>,
    pub busy: bool,
}

#[derive(Clone)]
pub struct IdentityHandleDraft {
    pub input: String,
    pub busy: bool,
    pub status: Option<String>,
    pub error: Option<String>,
    pub preview_handle: Option<String>,
    pub preview_glb: Option<Vec<u8>>,
    pub preview_scene: Option<std::sync::Arc<crate::handle_card_3d::ParsedGlbScene>>,
    pub preview_image: Option<ImageAttr>,
    pub preview_yaw_deg: f32,
    pub preview_pitch_deg: f32,
    pub preview_zoom: f32,
    pub preview_dragging: bool,
    pub preview_drag_last_xy: Option<(f32, f32)>,
    pub preview_last_click_ms: Option<u64>,
    pub preview_loading: bool,
    pub preview_gen: u64,
    /// Pinned handle order for the current visit to the Identity page so
    /// clicking a handle card to set it as default does not jump cards in place.
    /// Cleared on fresh navigation / reload so the default handle loads first.
    pub pinned_card_order: Option<Vec<String>>,
}

impl std::fmt::Debug for IdentityHandleDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityHandleDraft")
            .field("input", &self.input)
            .field("busy", &self.busy)
            .field("status", &self.status)
            .field("error", &self.error)
            .field("preview_handle", &self.preview_handle)
            .field("preview_glb_len", &self.preview_glb.as_ref().map(Vec::len))
            .field("preview_scene_cached", &self.preview_scene.is_some())
            .field("preview_image_cached", &self.preview_image.is_some())
            .field("preview_yaw_deg", &self.preview_yaw_deg)
            .field("preview_pitch_deg", &self.preview_pitch_deg)
            .field("preview_zoom", &self.preview_zoom)
            .field("preview_dragging", &self.preview_dragging)
            .field("preview_drag_last_xy", &self.preview_drag_last_xy)
            .field("preview_last_click_ms", &self.preview_last_click_ms)
            .field("preview_loading", &self.preview_loading)
            .field("preview_gen", &self.preview_gen)
            .field("pinned_card_order", &self.pinned_card_order)
            .finish()
    }
}

impl Default for IdentityHandleDraft {
    fn default() -> Self {
        Self {
            input: String::new(),
            busy: false,
            status: None,
            error: None,
            preview_handle: None,
            preview_glb: None,
            preview_scene: None,
            preview_image: None,
            preview_yaw_deg: crate::handle_card_3d::DEFAULT_ORBIT_YAW_DEG,
            preview_pitch_deg: crate::handle_card_3d::DEFAULT_ORBIT_PITCH_DEG,
            preview_zoom: crate::handle_card_3d::DEFAULT_ORBIT_ZOOM,
            preview_dragging: false,
            preview_drag_last_xy: None,
            preview_last_click_ms: None,
            preview_loading: false,
            preview_gen: 0,
            pinned_card_order: None,
        }
    }
}

pub struct DashboardViewModel<'a> {
    pub services: &'a AppServices,
    pub profile: &'a SessionSummary,
    pub snap: &'a WalletSnapshot,
    pub fx: &'a FxRates,
    pub app_state: handcash_machines::app::AppState,
    pub nav_section: NavSection,
    pub nav_child: &'a Option<NavChild>,
    pub currency: DisplayCurrency,
    pub selected_coin: MarketCoin,
    pub fiat_code: FiatCode,
    pub appearance: AppearancePreference,
    pub send_draft: &'a SendDraft,
    pub identity_handle: &'a IdentityHandleDraft,
    pub swap: &'a SwapDraft,
    pub collectables: &'a CollectablesState,
    pub messages: &'a MessagesState,
    pub legacy_import: &'a LegacyImportState,
    pub devices: &'a DevicesState,
    pub dev_keys: &'a DevKeysState,
    pub settings_sub: &'a SettingsSubState,
    pub toast: &'a Option<ToastNotice>,
    pub notes_cache: &'a Option<crate::notes::OpenedNotes>,
    pub pending_delete_note_id: &'a Option<String>,
    pub logo: Option<ImageAttr>,
}

fn short_identity(profile: &SessionSummary) -> String {
    let ik = profile.identity_key.trim();
    let clean_handle = handcash_primitives::vault::sanitize_vault_handle(&profile.handle);
    if ik.len() > 16 {
        format!("{}…{}", &ik[..8], &ik[ik.len() - 6..])
    } else if !clean_handle.is_empty() {
        format!("${clean_handle}")
    } else {
        "Wallet".to_string()
    }
}

pub fn project_dashboard(
    builder: &mut TreeBuilder<'_>,
    shell_parent: NodeId,
    vm: DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let bsv_label = format_bsv(vm.snap.balance.displayed_sats);
    let bsv_fiat_label = vm
        .fx
        .format_sats(vm.snap.balance.displayed_sats, vm.fiat_code)
        .unwrap_or_else(|| "—".to_string());
    let sol_lamports = crate::solana::read_cached_store(vm.services, vm.profile)
        .map(|s| s.lamports_u64())
        .unwrap_or(0);
    let mut held_other_coins: Vec<(MarketCoin, u64)> = [
        MarketCoin::Ltc,
        MarketCoin::Bch,
        MarketCoin::Btc,
        MarketCoin::Doge,
        MarketCoin::ArcUsd,
    ]
    .into_iter()
    .filter_map(|c| {
        let u = vm.snap.held_coins.units(c).unwrap_or(0);
        (u > 0).then_some((c, u))
    })
    .collect();
    if sol_lamports > 0 {
        held_other_coins.push((MarketCoin::Sol, sol_lamports));
    }
    let portfolio_fiat_label = if held_other_coins.is_empty() {
        bsv_fiat_label.clone()
    } else {
        let mut total_fiat = vm
            .fx
            .coin_fiat_value(MarketCoin::Bsv, vm.snap.balance.displayed_sats, vm.fiat_code);
        for &(coin, units) in &held_other_coins {
            match (total_fiat, vm.fx.coin_fiat_value(coin, units, vm.fiat_code)) {
                (Some(sum), Some(v)) => total_fiat = Some(sum + v),
                _ => total_fiat = None,
            }
        }
        total_fiat
            .map(|v| format_fiat_value(v, vm.fiat_code))
            .unwrap_or_else(|| "—".to_string())
    };
    let mut offered_by_coin: std::collections::HashMap<MarketCoin, u128> =
        std::collections::HashMap::new();
    for offer in &vm.swap.live_offers {
        if !offer.offer.maker.eq_ignore_ascii_case(&vm.profile.identity_key) {
            continue;
        }
        let Some(give_coin) = parse_swap_asset(&offer.offer.give) else {
            continue;
        };
        let filled = vm
            .swap
            .offers_filled
            .get(&offer.offer.nonce)
            .copied()
            .unwrap_or(0);
        let max_g = offer.offer.max_get.parse::<u128>().unwrap_or(0);
        let room = max_g.saturating_sub(filled);
        if room == 0 {
            continue;
        }
        if let Some(give_units) = fill_offer(&offer.offer, room, filled) {
            if give_units > 0 {
                *offered_by_coin.entry(give_coin).or_insert(0) += give_units;
            }
        }
    }
    let format_locked_suffix = |coin: MarketCoin| -> String {
        offered_by_coin
            .get(&coin)
            .copied()
            .filter(|&u| u > 0)
            .map(|u| format!(" ({} locked)", format_coin_units(coin, u)))
            .unwrap_or_default()
    };
    let (active_coin_label, active_fiat_label) = if vm.selected_coin == MarketCoin::Bsv {
        (
            format!("{bsv_label}{}", format_locked_suffix(MarketCoin::Bsv)),
            bsv_fiat_label.clone(),
        )
    } else {
        let units = if vm.selected_coin == MarketCoin::Sol {
            sol_lamports
        } else {
            vm.snap.held_coins.units(vm.selected_coin).unwrap_or(0)
        };
        let amt = format!(
            "{} {}{}",
            format_coin_units(vm.selected_coin, units as u128),
            vm.selected_coin.code(),
            format_locked_suffix(vm.selected_coin)
        );
        let fiat = vm
            .fx
            .format_coin_fiat(vm.selected_coin, units, vm.fiat_code)
            .unwrap_or_else(|| format!("{}0.00", vm.fiat_code.symbol()));
        (amt, fiat)
    };
    let fiat_label = active_fiat_label.clone();
    let primary_balance = if vm.snap.sync.syncing_balance
        && !vm.snap.sync.balance_known
        && vm.snap.balance.displayed_sats == 0
    {
        "--.--".to_string()
    } else {
        match vm.currency {
            DisplayCurrency::Bsv => active_coin_label.clone(),
            DisplayCurrency::Usd => active_fiat_label.clone(),
        }
    };
    let pending_ingestion_label: Option<String> = if vm.selected_coin == MarketCoin::Bsv
        && vm.snap.balance.pending_ingestion_sats > 0
    {
        let amt = match vm.currency {
            DisplayCurrency::Bsv => format_bsv(vm.snap.balance.pending_ingestion_sats),
            DisplayCurrency::Usd => vm
                .fx
                .format_sats(vm.snap.balance.pending_ingestion_sats, vm.fiat_code)
                .unwrap_or_else(|| format_bsv(vm.snap.balance.pending_ingestion_sats)),
        };
        let count = vm.snap.balance.pending_ingestion_count;
        if count > 1 {
            Some(format!("+{amt} pending ingestion ({count} outputs)"))
        } else {
            Some(format!("+{amt} pending ingestion"))
        }
    } else {
        None
    };
    let has_child = vm.nav_child.is_some();

    builder
        .div(shell_parent)
        .class("app-shell")
        .attr("data-app-state", "ready")
        .children(|b, app_shell| {
            b.header(app_shell)
                .class("titlebar aeon-titlebar")
                .drag_region()
                .inline_style("display:flex;align-items:center;justify-content:space-between;padding:8px 16px;")
                .children(|b, header| {
                    project_brand_header(b, header, vm.logo.clone());
                    b.div(header)
                        .class("titlebar-actions")
                        .inline_style("display:flex;align-items:center;gap:8px;")
                        .children(|b, bar| {
                            let status_label = if vm.snap.sync.any_syncing() {
                                "Syncing…"
                            } else if vm.snap.bridge_online {
                                "Bridge online"
                            } else {
                                "Offline"
                            };
                            b.span(bar)
                                .class("status-pill")
                                .attr(
                                    "data-online",
                                    if vm.snap.bridge_online { "true" } else { "false" },
                                )
                                .children(|b, pill| {
                                    project_text_overflow(b, pill, "status-pill-label", status_label, 6);
                                });
                            let lock_id = b
                                .button(bar)
                                .class("btn btn-ghost")
                                .clickable()
                                .text("Lock")
                                .finish();
                            actions.on_click(lock_id, TreeAction::LockWallet);
                        });
                });

            b.main(app_shell).class("stage").children(|b, stage| {
                b.div(stage)
                    .class("dashboard")
                    .scope("dashboard")
                    .inline_style("display:flex;gap:16px;padding:0 16px 16px;flex:1;min-height:0;")
                    .children(|b, dash| {
                        b.div(dash)
                            .class("dashboard-main")
                            .inline_style("display:flex;flex-direction:column;gap:12px;flex:1;min-width:0;")
                            .children(|b, col| {
                                b.div(col)
                                    .class("panel wallet-hero")
                                    .scope("wallet-hero")
                                    .attr("data-aeon-shell", "wide")
                                    .children(|b, hero| {
                                        b.div(hero)
                                            .class("wallet-hero-head connected-panel-head")
                                            .inline_style("display:flex;align-items:center;justify-content:space-between;gap:12px;width:100%;min-width:0;")
                                            .children(|b, head| {
                                                let ident = short_identity(vm.profile);
                                                project_text_overflow(b, head, "wallet-hero-identity", &ident, 18);
                                                b.span(head)
                                                    .class("wallet-hero-metric")
                                                    .text(portfolio_fiat_label.clone());
                                            });
                                        b.div(hero)
                                            .class("wallet-hero-main")
                                            .inline_style("display:flex;flex-direction:row;align-items:center;justify-content:space-between;gap:12px;width:100%;min-width:0;")
                                            .children(|b, main| {
                                                b.div(main)
                                                    .inline_style("display:flex;flex-direction:column;align-items:flex-start;gap:4px;min-width:0;")
                                                    .children(|b, bal_col| {
                                                        let bal_id = b
                                                            .button(bal_col)
                                                            .class("balance-hero-btn")
                                                            .clickable()
                                                            .text(primary_balance.clone())
                                                            .finish();
                                                        actions.on_click(bal_id, TreeAction::ToggleCurrency);
                                                        if let Some(ref pending_lbl) = pending_ingestion_label {
                                                            b.span(bal_col)
                                                                .class("wallet-hero-pending-ingestion")
                                                                .attr("data-aeon-part", "pending-ingestion-badge")
                                                                .inline_style("font-size:12px;opacity:0.85;")
                                                                .text(pending_lbl.clone());
                                                        }
                                                    });

                                                b.div(main)
                                                    .class("actions wallet-actions")
                                                    .inline_style("display:flex;gap:8px;")
                                                    .children(|b, act| {
                                                        let send_id = b
                                                            .button(act)
                                                            .class("btn btn-ghost btn-icon")
                                                            .state(if matches!(vm.nav_child, Some(NavChild::Send(_))) {
                                                                "selected"
                                                            } else {
                                                                "idle"
                                                            })
                                                            .clickable()
                                                            .text("SEND")
                                                            .finish();
                                                        actions.on_click(
                                                            send_id,
                                                            TreeAction::OpenChild(NavChild::Send(None)),
                                                        );
                                                        let recv_id = b
                                                            .button(act)
                                                            .class("btn btn-ghost btn-icon")
                                                            .state(if *vm.nav_child == Some(NavChild::Receive) {
                                                                "selected"
                                                            } else {
                                                                "idle"
                                                            })
                                                            .clickable()
                                                            .text("RECEIVE")
                                                            .finish();
                                                        actions.on_click(
                                                            recv_id,
                                                            TreeAction::OpenChild(NavChild::Receive),
                                                        );
                                                        let swap_id = b
                                                            .button(act)
                                                            .class("btn btn-ghost btn-icon")
                                                            .state(if matches!(vm.nav_child, Some(NavChild::Swap | NavChild::SwapOffers | NavChild::SwapDetail(_))) {
                                                                "selected"
                                                            } else {
                                                                "idle"
                                                            })
                                                            .clickable()
                                                            .text("SWAP")
                                                            .finish();
                                                        actions.on_click(
                                                            swap_id,
                                                            TreeAction::OpenChild(NavChild::Swap),
                                                        );
                                                    });
                                            });
                                        if !held_other_coins.is_empty() || vm.selected_coin != MarketCoin::Bsv {
                                            b.div(hero)
                                                .class("coin-ticker-strip")
                                                .attr("data-aeon-part", "coin-ticker")
                                                .inline_style("display:flex;flex-wrap:wrap;gap:6px;width:100%;margin-top:6px;")
                                                .children(|b, strip| {
                                                    let bsv_pill = b
                                                        .button(strip)
                                                        .class("btn btn-ghost coin-pill")
                                                        .state(if vm.selected_coin == MarketCoin::Bsv {
                                                            "selected"
                                                        } else {
                                                            "idle"
                                                        })
                                                        .clickable()
                                                        .inline_style("padding:4px 10px;font-size:12px;")
                                                        .text(format!("BSV · {bsv_label}{}", format_locked_suffix(MarketCoin::Bsv)))
                                                        .finish();
                                                    actions.on_click(bsv_pill, TreeAction::SelectCoin(MarketCoin::Bsv));
                                                    for &(coin, units) in &held_other_coins {
                                                        let amt = format_coin_units(coin, units as u128);
                                                        let pill = b
                                                            .button(strip)
                                                            .class("btn btn-ghost coin-pill")
                                                            .state(if vm.selected_coin == coin {
                                                                "selected"
                                                            } else {
                                                                "idle"
                                                            })
                                                            .clickable()
                                                            .inline_style("padding:4px 10px;font-size:12px;")
                                                            .text(format!("{} · {amt}{}", coin.code(), format_locked_suffix(coin)))
                                                            .finish();
                                                        actions.on_click(pill, TreeAction::SelectCoin(coin));
                                                    }
                                                    if vm.selected_coin != MarketCoin::Bsv
                                                        && !held_other_coins.iter().any(|(c, _)| *c == vm.selected_coin)
                                                    {
                                                        let pill = b
                                                            .button(strip)
                                                            .class("btn btn-ghost coin-pill")
                                                            .state("selected")
                                                            .clickable()
                                                            .inline_style("padding:4px 10px;font-size:12px;")
                                                            .text(format!("{} · 0", vm.selected_coin.code()))
                                                            .finish();
                                                        actions.on_click(pill, TreeAction::SelectCoin(vm.selected_coin));
                                                    }
                                                });
                                        }
                                    });

                                if !matches!(vm.nav_child, Some(NavChild::Setting(crate::machines::SettingSubpage::Import))) {
                                    let sources = crate::legacy_import::list_sources_for_active(vm.services);
                                    let first_unscanned = sources.iter().find(|s| !s.has_scan);
                                    let first_incomplete = sources.iter().find(|s| s.has_scan && !s.scan_complete);
                                    let total_sats: u64 = sources.iter().map(|s| s.cash_sats()).sum();
                                    let total_items: usize = sources.iter().map(|s| s.item_count()).sum();
                                    let banner: Option<(String, &str, TreeAction)> = if let Some(src) = first_unscanned {
                                        Some((
                                            "Legacy wallet imported — scan to find coins and items.".to_string(),
                                            "Scan & sweep",
                                            TreeAction::OpenLegacyImportAndScan(src.id.clone()),
                                        ))
                                    } else if total_sats > 0 || total_items > 0 {
                                        let mut parts = Vec::new();
                                        if total_sats > 0 {
                                            parts.push(format!("{total_sats} sats"));
                                        }
                                        if total_items > 0 {
                                            parts.push(format!("{total_items} item(s)"));
                                        }
                                        Some((
                                            format!("Legacy wallet ready to sweep ({})", parts.join(" · ")),
                                            "Sweep funds",
                                            TreeAction::OpenChild(NavChild::Setting(crate::machines::SettingSubpage::Import)),
                                        ))
                                    } else if let Some(src) = first_incomplete {
                                        Some((
                                            "Legacy wallet scan incomplete — rescan to check remaining assets.".to_string(),
                                            "Rescan & sweep",
                                            TreeAction::OpenLegacyImportAndScan(src.id.clone()),
                                        ))
                                    } else {
                                        None
                                    };
                                    if let Some((text, btn_label, action)) = banner {
                                        b.div(col)
                                            .class("legacy-import-banner")
                                            .attr("data-aeon-part", "legacy-import-banner")
                                            .inline_style("display:flex;align-items:center;justify-content:space-between;gap:10px;padding:8px 12px;border-radius:10px;border:1px solid var(--hc-border,rgba(255,255,255,0.12));background:var(--hc-surface-2,rgba(255,255,255,0.04));")
                                            .children(|b, bar| {
                                                b.span(bar)
                                                    .inline_style("font-size:12px;opacity:0.9;")
                                                    .text(text);
                                                let act_id = b
                                                    .button(bar)
                                                    .class("btn btn-ghost")
                                                    .inline_style("padding:4px 10px;font-size:12px;flex-shrink:0;")
                                                    .clickable()
                                                    .text(btn_label)
                                                    .finish();
                                                actions.on_click(act_id, action);
                                            });
                                    }
                                }

                                b.section(col)
                                    .class("wallet-nav-shell panel")
                                    .scope("wallet-nav")
                                    .state(vm.nav_section.as_attr())
                                    .inline_style("display:flex;flex-direction:column;flex:1;min-height:0;")
                                    .children(|b, nav_shell| {
                                        b.div(nav_shell)
                                            .class("wallet-nav-titlebar")
                                            .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;padding:8px 12px;")
                                            .children(|b, tb| {
                                                b.div(tb)
                                                    .class("wallet-nav-titlebar-tabs")
                                                    .role("tablist")
                                                    .inline_style("display:flex;gap:4px;")
                                                    .children(|b, tabs| {
                                                        let effective_section = vm
                                                            .nav_child
                                                            .as_ref()
                                                            .map(NavChild::parent_section)
                                                            .unwrap_or(vm.nav_section);
                                                        for (idx, sec) in NavSection::ALL.into_iter().enumerate() {
                                                            let is_sel = effective_section == sec;
                                                            let before_sel = NavSection::ALL.get(idx + 1)
                                                                == Some(&effective_section);
                                                            let mut btn = b
                                                                .button(tabs)
                                                                .class("wallet-nav-tab")
                                                                .role("tab")
                                                                .attr(
                                                                    "aria-selected",
                                                                    if is_sel { "true" } else { "false" },
                                                                )
                                                                .clickable()
                                                                .text(sec.label());
                                                            if is_sel {
                                                                btn = btn.flag("data-selected");
                                                            }
                                                            if before_sel {
                                                                btn = btn.flag("data-before-selected");
                                                            }
                                                            let id = btn.finish();
                                                            actions.on_click(id, TreeAction::SelectSection(sec));
                                                        }
                                                    });
                                                if has_child {
                                                    let back_id = b
                                                        .button(tb)
                                                        .class("wallet-nav-chrome-btn")
                                                        .clickable()
                                                        .text("Back")
                                                        .finish();
                                                    actions.on_click(back_id, TreeAction::CloseChild);
                                                }
                                            });

                                        b.div(nav_shell)
                                            .class("wallet-nav-stage")
                                            .inline_style("flex:1;min-height:0;padding:12px;display:flex;flex-direction:column;gap:8px;")
                                            .children(|b, nav_stage| {
                                                if let Some(ref child) = vm.nav_child {
                                                    project_child(b, nav_stage, child, &vm, actions);
                                                } else {
                                                    project_section(b, nav_stage, &vm, actions);
                                                }
                                            });
                                    });
                            });

                        b.aside(dash)
                            .class("dashboard-side")
                            .scope("dashboard-side")
                            .inline_style("width:280px;display:flex;flex-direction:column;gap:12px;")
                            .children(|b, side| {
                                b.div(side)
                                    .class("panel")
                                    .scope("what-is-bsv")
                                    .inline_style("padding:14px;display:flex;flex-direction:column;gap:6px;")
                                    .children(|b, card| {
                                        b.h3(card)
                                            .inline_style("margin:0;font-size:14px;")
                                            .text(vm.selected_coin.name());
                                        b.p(card)
                                            .inline_style("margin:0;font-size:13px;opacity:0.8;")
                                            .text(format!("Balance: {active_coin_label}"));
                                        b.p(card)
                                            .inline_style("margin:0;font-size:13px;opacity:0.75;")
                                            .text(format!("Fiat ({}): {fiat_label}", vm.fiat_code.iso()));
                                        if !held_other_coins.is_empty() {
                                            b.div(card)
                                                .inline_style("display:flex;flex-direction:column;gap:4px;margin-top:6px;padding-top:6px;border-top:1px solid rgba(148,163,184,0.2);")
                                                .children(|b, list| {
                                                    b.span(list)
                                                        .inline_style("font-size:11px;font-weight:700;opacity:0.65;")
                                                        .text("Held coins");
                                                    for &(coin, units) in &held_other_coins {
                                                        let amt = format_coin_units(coin, units as u128);
                                                        let locked_suffix = format_locked_suffix(coin);
                                                        let line = match vm.fx.format_coin_fiat(coin, units, vm.fiat_code) {
                                                            Some(f) => format!("{}: {amt} {}{locked_suffix} ({f})", coin.code(), coin.code()),
                                                            None => format!("{}: {amt} {}{locked_suffix}", coin.code(), coin.code()),
                                                        };
                                                        b.p(list)
                                                            .inline_style("margin:0;font-size:12px;opacity:0.85;")
                                                            .text(line);
                                                    }
                                                });
                                        }
                                    });
                                if let Some(ref toast) = vm.toast {
                                    let tone = toast.normalized_tone();
                                    let bg = match tone {
                                        "error" => "rgba(220,38,38,0.22)",
                                        "neutral" => "rgba(148,163,184,0.18)",
                                        _ => "rgba(34,197,94,0.18)",
                                    };
                                    let toast_style = format!("padding:12px 14px;border-radius:10px;background:{bg};display:flex;flex-direction:column;gap:4px;text-align:center;");
                                    b.div(side)
                                        .class("toast-banner")
                                        .role("status")
                                        .attr("data-tone", tone)
                                        .inline_style(&toast_style)
                                        .children(|b, box_id| {
                                            b.span(box_id)
                                                .inline_style("font-size:14px;font-weight:800;")
                                                .text(toast.title.clone());
                                            if let Some(ref body) = toast.body {
                                                b.span(box_id)
                                                    .inline_style("font-size:12px;opacity:0.88;")
                                                    .text(body.clone());
                                            }
                                        });
                                }
                            });
                    });
            });
        });
}

fn project_child(
    builder: &mut TreeBuilder<'_>,
    parent: NodeId,
    child: &NavChild,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    builder
        .div(parent)
        .class("wallet-nav-panel nav-child-stage")
        .children(|b, panel| match child {
            NavChild::Receive => {
                let recv_addr = if vm.selected_coin == MarketCoin::Sol {
                    vm.services
                        .active_root_secret()
                        .and_then(|root| crate::solana::solana_keypair_from_root(&root).ok())
                        .map(|kp| kp.address)
                        .unwrap_or_else(|| "Unlock wallet to derive Solana address.".to_string())
                } else {
                    vm.services
                        .derive_account_coin_address(vm.selected_coin)
                        .unwrap_or_else(|_| vm.profile.address.clone())
                };
                let recv_title = if vm.selected_coin == MarketCoin::Bsv {
                    "Receive".to_string()
                } else {
                    format!("Receive {}", vm.selected_coin.code())
                };
                b.h2(panel).inline_style("margin:0;font-size:16px;").text(recv_title);
                b.p(panel)
                    .inline_style("margin:0;font-size:13px;opacity:0.8;")
                    .text(format!("Address: {recv_addr}"));
                b.p(panel)
                    .inline_style("margin:0;font-size:12px;opacity:0.7;")
                    .text(format!("Identity: {}", vm.profile.identity_key));
            }
            NavChild::Send(_) => {
                use handcash_machines::send::SendState;
                let send_title = format!("Send {}", vm.selected_coin.code());
                let rec_placeholder = if vm.selected_coin == MarketCoin::Bsv {
                    "Recipient $handle, peerpay: URI, or address"
                } else {
                    coin_address_hint(vm.selected_coin)
                };
                let matched_dev_wallet = if vm.selected_coin == MarketCoin::Bsv {
                    crate::dev_keys::find_own_dev_wallet_by_recipient(
                        vm.services,
                        &vm.send_draft.recipient,
                    )
                } else {
                    None
                };
                let send_state = *vm.send_draft.machine.state();
                b.h2(panel)
                    .inline_style("margin:0;font-size:16px;")
                    .text(send_title);
                match send_state {
                    SendState::Confirming | SendState::Handoff => {
                        let to_trimmed = vm.send_draft.recipient.trim();
                        let primary_label = matched_dev_wallet
                            .as_ref()
                            .map(|d| d.label.clone())
                            .unwrap_or_else(|| {
                                crate::machines::classify_recipient(to_trimmed)
                                    .map(|k| k.display_label())
                                    .unwrap_or_else(|| to_trimmed.to_string())
                            });
                        b.div(panel)
                            .class("send-confirm-to")
                            .inline_style("display:flex;align-items:center;flex-wrap:wrap;gap:6px;")
                            .children(|b, row| {
                                b.span(row).text(format!("To: {primary_label}"));
                                if matched_dev_wallet.is_some() {
                                    b.span(row)
                                        .class("dev-wallet-badge")
                                        .attr("data-aeon-part", "dev-wallet-badge")
                                        .text("Dev wallet");
                                }
                            });
                        let secondary_key = matched_dev_wallet
                            .as_ref()
                            .map(|d| d.public_key.as_str())
                            .unwrap_or(to_trimmed);
                        if !secondary_key.is_empty() {
                            b.p(panel)
                                .class("mono send-confirm-address")
                                .inline_style("margin:0;font-size:12px;opacity:0.75;")
                                .text(secondary_key.to_string());
                        }
                        if let Some(ref status) = vm.send_draft.status {
                            b.p(panel)
                                .inline_style("margin:0;font-size:13px;opacity:0.85;")
                                .text(status.clone());
                        }
                        b.div(panel)
                            .inline_style("display:flex;gap:8px;")
                            .children(|b, row| {
                                let back_btn = b
                                    .button(row)
                                    .class("btn btn-ghost")
                                    .clickable()
                                    .text("Back")
                                    .finish();
                                if !vm.send_draft.busy {
                                    actions.on_click(back_btn, TreeAction::BackFromSend);
                                }
                                let confirm_btn = b
                                    .button(row)
                                    .class("btn btn-primary")
                                    .clickable()
                                    .text(if vm.send_draft.busy || matches!(send_state, SendState::Handoff) {
                                        "Sending…"
                                    } else {
                                        "Confirm send"
                                    })
                                    .finish();
                                if !vm.send_draft.busy && matches!(send_state, SendState::Confirming) {
                                    actions.on_click(confirm_btn, TreeAction::ConfirmSend);
                                }
                            });
                    }
                    _ => {
                        let rec_id = b
                            .input(panel)
                            .class("field-input")
                            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                            .attr("type", "text")
                            .attr("placeholder", rec_placeholder)
                            .attr("aria-label", "Recipient")
                            .input_value(vm.send_draft.recipient.clone())
                            .listener("input")
                            .finish();
                        actions.on_input(rec_id, InputField::SendRecipient);

                        if let Some(ref dev) = matched_dev_wallet {
                            b.div(panel)
                                .class("send-resolved")
                                .inline_style("display:flex;flex-direction:column;gap:2px;")
                                .children(|b, wrap| {
                                    b.div(wrap)
                                        .class("send-resolved-header")
                                        .inline_style("display:flex;align-items:center;flex-wrap:wrap;gap:6px;")
                                        .children(|b, hdr| {
                                            b.span(hdr).text(format!("Sending to {}", dev.label));
                                            b.span(hdr)
                                                .class("dev-wallet-badge")
                                                .attr("data-aeon-part", "dev-wallet-badge")
                                                .text("Dev wallet");
                                        });
                                    b.span(wrap)
                                        .class("mono send-resolved-key")
                                        .inline_style("font-size:12px;opacity:0.75;")
                                        .text(crate::state::truncate_mid(&dev.public_key, 10));
                                });
                        }

                        let amt_id = b
                            .input(panel)
                            .class("field-input")
                            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                            .attr("type", "text")
                            .attr("placeholder", format!("Amount ({})", vm.fiat_code.iso()))
                            .attr("aria-label", format!("Amount in {}", vm.fiat_code.iso()))
                            .input_value(vm.send_draft.amount_sats.clone())
                            .listener("input")
                            .finish();
                        actions.on_input(amt_id, InputField::SendAmount);

                        if let Some(ref status) = vm.send_draft.status {
                            b.p(panel)
                                .inline_style("margin:0;font-size:13px;opacity:0.85;")
                                .text(status.clone());
                        }
                        let submit_id = b
                            .button(panel)
                            .class("btn btn-primary")
                            .clickable()
                            .text("Review send")
                            .finish();
                        actions.on_click(submit_id, TreeAction::ReviewSend);
                    }
                }
            }
            NavChild::Swap => project_swap_panel(b, panel, vm, actions),
            NavChild::SwapOffers => {
                if vm.services.lab_enabled(LabFeature::P2pAtomicSwaps) {
                    project_swap_offers(b, panel, vm, actions);
                } else {
                    b.h2(panel).inline_style("margin:0;font-size:16px;").text("Swap offers book");
                    b.p(panel)
                        .inline_style("margin:0;font-size:13px;opacity:0.8;")
                        .text("Enable P2P atomic swaps in Settings → Labs to browse peer offers.");
                }
            }
            NavChild::SwapDetail(id) => project_swap_detail(b, panel, id, vm, actions),
            NavChild::CollectableDetails(op) => project_collectable_detail(b, panel, op, vm, actions),
            NavChild::SendCollectable(op) => {
                project_send_collectables(b, panel, std::slice::from_ref(op), vm, actions);
            }
            NavChild::SendCollectables(ops) => {
                project_send_collectables(b, panel, ops, vm, actions);
            }
            NavChild::BurnAsset(op) => {
                project_burn_collectables(b, panel, std::slice::from_ref(op), vm, actions);
            }
            NavChild::BurnCollectables(ops) => {
                project_burn_collectables(b, panel, ops, vm, actions);
            }
            NavChild::Messages(peer) => {
                if vm.services.lab_enabled(LabFeature::P2pChatCalls) {
                    project_messages_panel(b, panel, peer.as_deref(), vm, actions);
                } else {
                    b.h2(panel).inline_style("margin:0;font-size:16px;").text("Messages");
                    b.p(panel)
                        .inline_style("margin:0;font-size:13px;opacity:0.8;")
                        .text("Enable P2P chat & calls in Settings → Labs to use peer messaging.");
                }
            }
            NavChild::TickerCoins => {
                b.h2(panel).inline_style("margin:0;font-size:16px;").text("Coins");
                let sol_lamports = crate::solana::read_cached_store(vm.services, vm.profile)
                    .map(|s| s.lamports_u64())
                    .unwrap_or(0);
                let mut coins: Vec<MarketCoin> = MarketCoin::ALL.to_vec();
                coins.push(MarketCoin::Sol);
                for coin in coins {
                    let units = if coin == MarketCoin::Bsv {
                        vm.snap.balance.displayed_sats
                    } else if coin == MarketCoin::Sol {
                        sol_lamports
                    } else {
                        vm.snap.held_coins.units(coin).unwrap_or(0)
                    };
                    let amt = if coin == MarketCoin::Bsv {
                        format_bsv(units)
                    } else {
                        format!("{} {}", format_coin_units(coin, units as u128), coin.code())
                    };
                    let fiat = vm
                        .fx
                        .format_coin_fiat(coin, units, vm.fiat_code)
                        .unwrap_or_else(|| format!("{}0.00", vm.fiat_code.symbol()));
                    let active = vm.selected_coin == coin;
                    let btn = b
                        .button(panel)
                        .class(if active { "btn btn-primary" } else { "btn btn-ghost" })
                        .clickable()
                        .text(format!("{} · {amt} ({fiat})", coin.code()))
                        .finish();
                    actions.on_click(btn, TreeAction::SelectCoin(coin));
                }
            }
            NavChild::FiatCurrency => {
                b.h2(panel)
                    .inline_style("margin:0;font-size:16px;")
                    .text("Display currency");
                for code in FiatCode::ALL {
                    let active = vm.fiat_code == code;
                    let btn = b
                        .button(panel)
                        .class(if active { "btn btn-primary" } else { "btn btn-ghost" })
                        .clickable()
                        .text(format!("{} ({})", code.iso(), code.symbol()))
                        .finish();
                    actions.on_click(btn, TreeAction::SetFiatCode(code));
                }
            }
            NavChild::PaymentDetails(activity_id) => {
                b.h2(panel)
                    .inline_style("margin:0;font-size:16px;")
                    .text("Payment details");
                if let Some(row) = vm.snap.activity.iter().find(|r| r.activity_id == *activity_id) {
                    let meta = vm.snap.activity_meta.get(&row.activity_id);
                    let now = now_ms();
                    let title = crate::activity_display::activity_row_title(row, meta);
                    let status = crate::activity_display::activity_status_label(row, meta);
                    let amount = crate::activity_display::signed_amount_label(
                        row,
                        meta,
                        vm.currency,
                        vm.fiat_code,
                        vm.fx,
                    );
                    let when = crate::activity_display::format_activity_when(row.sort_ts_ms, now);
                    let mark = crate::activity_display::action_mark(row, meta);
                    b.p(panel).text(format!("Title: {title}"));
                    b.p(panel).text(format!("Status: {status}"));
                    if let Some(m) = mark {
                        b.p(panel)
                            .attr("data-aeon-part", "tx-action")
                            .text(format!("Action: {}", crate::activity_display::action_mark_label(m)));
                    }
                    if let Some(p_lbl) = crate::activity_display::pending_mark_label(row, mark) {
                        b.p(panel).text(format!("Progress: {p_lbl}"));
                    }
                    if let Some(bc) = meta.map(|m| m.batch_count).filter(|&c| c > 1) {
                        b.p(panel).text(format!("Batch: {bc} items"));
                    }
                    b.p(panel).text(format!("Amount: {amount}"));
                    b.p(panel).text(format!("When: {when}"));
                    b.p(panel).text(format!("Direction: {}", row.direction));
                    if let Some(id_info) = crate::ui_helpers::resolve_connect_identity(vm.services) {
                        let mut id_line = format!("Identity: {}", id_info.shared_name);
                        if let Some(ref h) = id_info.shared_handle {
                            id_line.push_str(&format!(" ({h})"));
                        }
                        id_line.push_str(&format!(
                            " · {}",
                            crate::state::truncate_mid(&id_info.shared_key, 10)
                        ));
                        b.p(panel)
                            .attr("data-aeon-part", "tx-identity")
                            .text(id_line);
                        if !id_info.issuer_is_shared() {
                            let issuer_line = if id_info.signs_issuance {
                                format!(
                                    "Issuer: {} · {}",
                                    id_info.issuer_name,
                                    crate::state::truncate_mid(&id_info.issuer_key, 10)
                                )
                            } else {
                                format!("Issuer: {} (unsigned)", id_info.issuer_name)
                            };
                            b.p(panel).text(issuer_line);
                        }
                    } else if let Some(ref prof) = vm.snap.own_profile {
                        let id_line = if !prof.identity_key.trim().is_empty() {
                            format!(
                                "Identity: {} · {}",
                                prof.name,
                                crate::state::truncate_mid(&prof.identity_key, 10)
                            )
                        } else {
                            format!("Identity: {}", prof.name)
                        };
                        b.p(panel)
                            .attr("data-aeon-part", "tx-identity")
                            .text(id_line);
                    }
                    if let Some(sender_name) = meta
                        .and_then(|m| m.sender_name.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        b.p(panel)
                            .attr("data-aeon-part", "tx-sender")
                            .text(format!("From: {sender_name}"));
                    }
                    if let Some(cp) = row
                        .counterparty
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let matched_dev = meta
                            .and_then(|m| {
                                m.dev_wallet_label
                                    .as_ref()
                                    .map(|lbl| (lbl.clone(), m.dev_wallet_pubkey.clone()))
                            })
                            .or_else(|| {
                                crate::dev_keys::find_own_dev_wallet_by_counterparty(vm.services, cp)
                                    .map(|d| (d.label, Some(d.public_key)))
                            });
                        if let Some((dev_label, dev_pk)) = matched_dev {
                            b.div(panel)
                                .inline_style("display:flex;align-items:center;flex-wrap:wrap;gap:6px;font-size:12px;")
                                .children(|b, row| {
                                    b.span(row).text(format!("Counterparty: {dev_label}"));
                                    b.span(row)
                                        .class("dev-wallet-badge")
                                        .attr("data-aeon-part", "dev-wallet-badge")
                                        .text("Dev wallet");
                                    if let Some(pk) = dev_pk {
                                        b.span(row)
                                            .class("mono")
                                            .inline_style("opacity:0.75;")
                                            .text(crate::state::truncate_mid(&pk, 10));
                                    }
                                });
                        } else {
                            b.p(panel)
                                .inline_style("font-size:12px;opacity:0.85;")
                                .text(format!("Counterparty: {cp}"));
                        }
                    }
                    if let Some(origin) = row
                        .app_origin
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let app_text = if crate::activity_display::is_wallet_origin(Some(origin)) {
                            "Wallet".to_string()
                        } else {
                            let app_label = crate::activity_display::activity_app_display_name(origin);
                            if app_label.eq_ignore_ascii_case(origin) {
                                app_label
                            } else {
                                format!("{app_label} ({origin})")
                            }
                        };
                        b.p(panel)
                            .attr("data-aeon-part", "tx-app")
                            .text(format!("App: {app_text}"));
                    }
                    if let Some(sub) = crate::activity_display::activity_row_subtitle(row, meta) {
                        b.p(panel).text(sub);
                    }
                    if let Some(ref txid) = row.txid {
                        b.p(panel).inline_style("font-size:12px;opacity:0.8;").text(format!("txid: {txid}"));
                        let outbound_notice = vm.services.outbound_notice_status_for_tx(txid);
                        if let Some(ref notice_row) = outbound_notice {
                            if !notice_row.is_void() {
                                b.p(panel)
                                    .attr("data-aeon-part", "tx-notice-status")
                                    .inline_style("font-size:12px;opacity:0.85;margin-top:4px;")
                                    .text(format!("Delivery: {}", notice_row.status_label()));
                            }
                        }
                        let can_resend_notice = vm.services.can_resend_outbound_notice_for_tx(txid);
                        let can_cpfp = crate::activity_display::activity_can_cpfp(row, meta);
                        let has_cpfp_anchor = can_cpfp && vm.services.can_cpfp_tx(txid);
                        let can_rebroadcast = crate::activity_display::activity_can_rebroadcast(row, meta);
                        if can_cpfp || can_rebroadcast || can_resend_notice {
                            let btn_row = b
                                .div(panel)
                                .inline_style("display:flex;flex-wrap:wrap;gap:8px;margin-top:8px;")
                                .finish();
                            if can_resend_notice {
                                let mut resend_btn = b
                                    .button(btn_row)
                                    .class("btn btn-primary")
                                    .attr("data-aeon-part", "tx-resend-notice-btn")
                                    .clickable()
                                    .text(if vm.settings_sub.resend_busy {
                                        "Resending…"
                                    } else {
                                        "Resend notice"
                                    });
                                if vm.settings_sub.resend_busy {
                                    resend_btn = resend_btn.attr("disabled", "true");
                                }
                                let resend_id = resend_btn.finish();
                                actions.on_click(resend_id, TreeAction::ResendBrc29Notice(txid.clone()));
                            }
                            if has_cpfp_anchor {
                                let cpfp_btn = b
                                    .button(btn_row)
                                    .class(if can_resend_notice { "btn btn-ghost" } else { "btn btn-primary" })
                                    .attr("data-aeon-part", "tx-cpfp-btn")
                                    .clickable()
                                    .text("Speed up (CPFP)")
                                    .finish();
                                actions.on_click(cpfp_btn, TreeAction::CpfpTx(txid.clone()));
                            }
                            if can_rebroadcast {
                                let retry_btn = b
                                    .button(btn_row)
                                    .class(if has_cpfp_anchor || can_resend_notice { "btn btn-ghost" } else { "btn btn-primary" })
                                    .attr("data-aeon-part", "tx-rebroadcast-btn")
                                    .clickable()
                                    .text("Retry broadcast now")
                                    .finish();
                                actions.on_click(retry_btn, TreeAction::RebroadcastTx(txid.clone()));
                            }
                            if can_resend_notice {
                                if let Some(ref msg) = vm.settings_sub.resend_status {
                                    b.p(panel)
                                        .inline_style("font-size:12px;opacity:0.8;margin-top:4px;")
                                        .text(msg.clone());
                                }
                            }
                            if can_cpfp && !has_cpfp_anchor {
                                b.p(panel)
                                    .inline_style("font-size:12px;opacity:0.75;")
                                    .text("No spendable wallet output was found on this transaction; only a party holding an unspent output can CPFP it.");
                            }
                        }
                    }
                } else {
                    b.p(panel)
                        .inline_style("opacity:0.75;font-size:13px;")
                        .text("Activity entry not found.");
                }
            }
            NavChild::FriendDetails(friend_id) => {
                b.h2(panel)
                    .inline_style("margin:0;font-size:16px;")
                    .text("Friend details");
                if let Some(f) = vm.services.list_friends().into_iter().find(|f| f.id == *friend_id) {
                    b.p(panel).text(format!("Name: {}", f.label));
                    if let Some(ref h) = f.handle {
                        b.p(panel).text(format!("Handle: {h}"));
                    }
                    b.p(panel)
                        .inline_style("font-size:12px;opacity:0.8;")
                        .text(format!("Identity: {}", f.identity_key));
                    if let Some(ref mb) = f.messagebox {
                        b.p(panel)
                            .inline_style("font-size:12px;opacity:0.8;")
                            .text(format!("Messagebox: {mb}"));
                    }
                    let send_target = f.handle.clone().unwrap_or_else(|| f.identity_key.clone());
                    let send_btn = b
                        .button(panel)
                        .class("btn btn-primary")
                        .clickable()
                        .text("Send")
                        .finish();
                    actions.on_click(send_btn, TreeAction::OpenChild(NavChild::Send(Some(send_target))));
                    if vm.services.lab_enabled(LabFeature::P2pChatCalls) {
                        let msg_btn = b
                            .button(panel)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Message")
                            .finish();
                        actions.on_click(msg_btn, TreeAction::OpenChild(NavChild::Messages(Some(f.id.clone()))));
                    }
                    let rm_btn = b
                        .button(panel)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Remove friend")
                        .finish();
                    actions.on_click(rm_btn, TreeAction::RemoveFriend(f.id));
                } else {
                    b.p(panel)
                        .inline_style("opacity:0.75;font-size:13px;")
                        .text("Friend not found.");
                }
            }
            NavChild::AppDetails(origin) => {
                b.h2(panel)
                    .inline_style("margin:0;font-size:16px;")
                    .text("Connected app");
                if let Some(app) = vm.services.list_connected_apps().into_iter().find(|a| a.origin == *origin) {
                    let name = if app.name.is_empty() {
                        app.origin.as_str()
                    } else {
                        app.name.as_str()
                    };
                    b.p(panel).text(format!("Name: {name}"));
                    b.p(panel)
                        .inline_style("font-size:12px;opacity:0.8;")
                        .text(format!("Origin: {}", app.origin));
                    let incoming = match app.accept_incoming_funds {
                        Some(true) => "Allowed",
                        Some(false) => "Blocked",
                        None => "Ask",
                    };
                    b.p(panel).text(format!("Incoming funds: {incoming}"));
                } else {
                    b.p(panel)
                        .inline_style("opacity:0.75;font-size:13px;")
                        .text("App not found.");
                }
            }
            NavChild::Notes => {
                b.h2(panel).inline_style("margin:0;font-size:16px;").text("Notes");
                let fallback;
                let opened = match vm.notes_cache {
                    Some(cached) => cached,
                    None => {
                        fallback = vm.services.open_notes();
                        &fallback
                    }
                };
                if let Some(ref err) = opened.error {
                    b.p(panel)
                        .class("form-error")
                        .inline_style("font-size:13px;")
                        .text(err.clone());
                }
                if opened.unreadable > 0 {
                    b.p(panel)
                        .inline_style("opacity:0.75;font-size:12px;")
                        .text(format!("{} note(s) could not be decrypted with this wallet.", opened.unreadable));
                }
                if opened.notes.is_empty() {
                    if opened.error.is_none() {
                        b.p(panel)
                            .class("empty-state")
                            .inline_style("opacity:0.75;font-size:13px;")
                            .text("No notes saved yet.");
                    }
                } else {
                    for note in &opened.notes {
                        let title = crate::state::note_title(&note.body);
                        b.p(panel).text(title);
                        if vm.pending_delete_note_id.as_deref() == Some(note.id.as_str()) {
                            b.div(panel)
                                .attr("data-aeon-part", "note-delete-confirm")
                                .children(|cb, row| {
                                    cb.span(row)
                                        .inline_style("font-size:12px;opacity:0.85;")
                                        .text("Delete this note?");
                                    let confirm_btn = cb
                                        .button(row)
                                        .class("btn btn-danger")
                                        .clickable()
                                        .text("Confirm delete")
                                        .finish();
                                    actions.on_click(confirm_btn, TreeAction::ConfirmDeleteNote(note.id.clone()));
                                    let cancel_btn = cb
                                        .button(row)
                                        .class("btn btn-ghost")
                                        .clickable()
                                        .text("Cancel")
                                        .finish();
                                    actions.on_click(cancel_btn, TreeAction::CancelDeleteNote);
                                });
                        } else {
                            let del_btn = b
                                .button(panel)
                                .class("btn btn-ghost")
                                .clickable()
                                .text("Delete")
                                .finish();
                            actions.on_click(del_btn, TreeAction::RequestDeleteNote(note.id.clone()));
                        }
                    }
                }
            }
            NavChild::DevKeys => project_dev_keys_panel(b, panel, vm, actions),
            NavChild::Setting(sub) => project_setting_subpage(b, panel, *sub, vm, actions),
            other => {
                b.h2(panel)
                    .inline_style("margin:0;font-size:16px;")
                    .text(other.label());
            }
        });
}

fn project_section(
    builder: &mut TreeBuilder<'_>,
    parent: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    builder.div(parent).class("wallet-nav-panel").children(|b, panel| match vm.nav_section {
        NavSection::Activity => {
            b.h2(panel).inline_style("margin:0;font-size:16px;").text("Your activity");
            let migration_jobs = &vm.snap.migration_jobs;
            if vm.snap.activity.is_empty() && migration_jobs.is_empty() {
                if vm.snap.sync.syncing_activity {
                    b.div(panel)
                        .attr("data-aeon-part", "activity-skeleton")
                        .state("syncing")
                        .inline_style("display:flex;flex-direction:column;gap:8px;padding:8px 0;opacity:0.45;")
                        .children(|b, sk| {
                            for _ in 0..3 {
                                b.div(sk)
                                    .inline_style("height:40px;border-radius:10px;background:rgba(128,128,128,0.14);");
                            }
                        });
                } else {
                    b.p(panel)
                        .class("empty-state")
                        .inline_style("opacity:0.75;font-size:13px;")
                        .text("No activity yet.");
                }
            } else {
                let now = now_ms();
                let grouped_rows = crate::activity_display::group_bnt_mint_rows(
                    vm.snap.activity.iter().collect(),
                    &vm.snap.activity_meta,
                );
                let total_rows = grouped_rows.len();
                let visible_limit = 25usize;
                b.ul(panel).class("history-list").children(|b, ul| {
                    for job in migration_jobs.iter() {
                        let pct = job.percent.unwrap_or_else(|| {
                            if job.total_items > 0 {
                                ((job.swept_items.min(job.total_items) * 100) / job.total_items) as u8
                            } else {
                                0
                            }
                        });
                        let count_label = match job.phase.as_str() {
                            "done" => "Done".to_string(),
                            "paused" => "Paused".to_string(),
                            "error" => "Retry".to_string(),
                            _ if job.total_items > 0 => format!("{}/{}", job.swept_items, job.total_items),
                            _ => format!("{pct}%"),
                        };
                        let is_live = job.phase == "running" || job.phase == "waiting";
                        b.li(ul)
                            .scope("wallet-job")
                            .state(&job.phase)
                            .attr("data-aeon-part", "legacy-import")
                            .inline_style("display:flex;flex-direction:column;align-items:stretch;width:100%;min-width:0;box-sizing:border-box;")
                            .children(|b, li| {
                                b.div(li)
                                    .class("history-row")
                                    .inline_style("display:grid;grid-template-columns:minmax(0, 1fr) auto;align-items:center;gap:12px;width:100%;min-width:0;box-sizing:border-box;")
                                    .children(|b, row_el| {
                                        let open_id = b.div(row_el)
                                            .class("history-body history-progress-body")
                                            .clickable()
                                            .inline_style("display:flex;flex-direction:column;gap:4px;min-width:0;")
                                            .children(|b, body| {
                                                b.span(body)
                                                    .class("history-title")
                                                    .inline_style("font-size:13px;font-weight:600;")
                                                    .text(job.title.clone());
                                                b.div(body)
                                                    .class("history-progress-track")
                                                    .inline_style("width:100%;height:6px;border-radius:999px;background:var(--hc-surface-3, #23232c);overflow:hidden;")
                                                    .children(|b, track| {
                                                        b.div(track)
                                                            .class("history-progress-range")
                                                            .inline_style(format!("height:100%;border-radius:999px;background:var(--hc-accent, #38cb7c);width:{pct}%;"));
                                                    });
                                                b.span(body)
                                                    .class("history-when")
                                                    .inline_style("font-size:12px;opacity:0.75;")
                                                    .text(job.detail.clone());
                                            })
                                            .finish();
                                        actions.on_click(
                                            open_id,
                                            TreeAction::OpenLegacyMigrationJob(job.source_id.clone()),
                                        );
                                        b.div(row_el)
                                            .inline_style("display:flex;align-items:center;gap:8px;flex-shrink:0;")
                                            .children(|b, right| {
                                                b.span(right)
                                                    .class("history-amount history-amount-item")
                                                    .inline_style("font-size:12px;font-weight:600;opacity:0.9;")
                                                    .text(count_label);
                                                if is_live {
                                                    let pause_id = b
                                                        .button(right)
                                                        .class("btn btn-ghost")
                                                        .clickable()
                                                        .text("Pause")
                                                        .finish();
                                                    actions.on_click(
                                                        pause_id,
                                                        TreeAction::PauseLegacyItemSweep(job.source_id.clone()),
                                                    );
                                                } else {
                                                    let dismiss_id = b
                                                        .button(right)
                                                        .class("btn btn-ghost")
                                                        .clickable()
                                                        .text("Dismiss")
                                                        .finish();
                                                    actions.on_click(
                                                        dismiss_id,
                                                        TreeAction::DismissLegacyMigrationJob(job.source_id.clone()),
                                                    );
                                                }
                                            });
                                    });
                            });
                    }
                    for row in grouped_rows.into_iter().take(visible_limit) {
                        let meta = vm.snap.activity_meta.get(&row.activity_id);
                        let subtitle = crate::activity_display::activity_row_subtitle(row, meta);
                        let title = crate::activity_display::activity_row_title(row, meta);
                        let amount_str = crate::activity_display::signed_amount_label(
                            row,
                            meta,
                            vm.currency,
                            vm.fiat_code,
                            vm.fx,
                        );
                        let when_str = crate::activity_display::activity_row_state_label(row, meta)
                            .unwrap_or_else(|| {
                                let w = crate::activity_display::format_activity_when(row.sort_ts_ms, now);
                                if w != "—" { w } else { String::new() }
                            });
                        let swap_pair = crate::activity_display::activity_swap_pair(row, meta);
                        let item_img = meta.and_then(|m| m.item_image.as_deref()).filter(|s| !s.trim().is_empty());
                        let ext_app_label = row
                            .app_origin
                            .as_deref()
                            .filter(|o| !crate::activity_display::is_wallet_origin(Some(o)))
                            .map(crate::activity_display::activity_app_display_name);
                        let row_id = b.li(ul)
                            .scope("activity-row")
                            .state(&row.status)
                            .clickable()
                            .inline_style("display:flex;flex-direction:column;align-items:stretch;width:100%;min-width:0;box-sizing:border-box;")
                            .children(|b, li| {
                                b.div(li)
                                    .class("history-row")
                                    .inline_style("display:grid;grid-template-columns:auto minmax(0, 1fr) auto;align-items:center;justify-items:stretch;text-align:left;gap:12px;width:100%;min-width:0;box-sizing:border-box;")
                                    .children(|b, row_el| {
                                        b.div(row_el)
                                            .class("history-icon-cluster")
                                            .inline_style("position:relative;display:inline-flex;align-items:center;justify-content:center;flex-shrink:0;")
                                            .children(|b, icon_wrap| {
                                                if let Some((ref from_coin, ref to_coin)) = swap_pair {
                                                    b.span(icon_wrap)
                                                        .class("swap-pair-mark")
                                                        .inline_style("display:inline-flex;align-items:center;flex-shrink:0;min-width:48px;")
                                                        .children(|b, pair| {
                                                            b.span(pair)
                                                                .inline_style("display:inline-flex;align-items:center;justify-content:center;min-width:26px;height:26px;padding:0 5px;border-radius:999px;font-size:8px;font-weight:700;background:var(--hc-surface-3, #23232c);color:var(--hc-text, #f5f5f7);box-shadow:0 0 0 2px var(--hc-surface-2, var(--hc-surface));")
                                                                .text(from_coin.clone());
                                                            b.span(pair)
                                                                .inline_style("display:inline-flex;align-items:center;justify-content:center;min-width:26px;height:26px;padding:0 5px;border-radius:999px;font-size:8px;font-weight:700;background:var(--hc-surface-3, #2a2a35);color:var(--hc-text, #f5f5f7);margin-left:-8px;box-shadow:0 0 0 2px var(--hc-surface-2, var(--hc-surface));")
                                                                .text(to_coin.clone());
                                                        });
                                                } else if let Some(src) = item_img {
                                                    b.img(icon_wrap)
                                                        .attr("src", src)
                                                        .inline_style("width:32px;height:32px;border-radius:8px;object-fit:cover;flex-shrink:0;");
                                                } else {
                                                    let badge_text = if row.direction == "out" || row.satoshis < 0 {
                                                        "↑"
                                                    } else if row.satoshis > 0 {
                                                        "↓"
                                                    } else {
                                                        "•"
                                                    };
                                                    b.span(icon_wrap)
                                                        .inline_style("display:inline-flex;align-items:center;justify-content:center;width:32px;height:32px;border-radius:999px;font-size:13px;font-weight:600;background:var(--hc-surface-3, #23232c);color:var(--hc-text, #f5f5f7);flex-shrink:0;")
                                                        .text(badge_text);
                                                }
                                                if let Some(ref app_label) = ext_app_label {
                                                    let initial: String = app_label
                                                        .chars()
                                                        .next()
                                                        .map(|c| c.to_uppercase().collect())
                                                        .unwrap_or_else(|| "A".to_string());
                                                    b.span(icon_wrap)
                                                        .class("history-app-badge")
                                                        .attr("data-aeon-part", "activity-app-subscript")
                                                        .attr("title", app_label.clone())
                                                        .inline_style("position:absolute;left:-4px;bottom:-3px;width:16px;height:16px;border-radius:999px;overflow:hidden;display:inline-flex;align-items:center;justify-content:center;")
                                                        .children(|b, badge| {
                                                            b.div(badge)
                                                                .class("app-avatar app-avatar-xs app-avatar-embedded")
                                                                .attr("data-aeon-part", "avatar")
                                                                .attr("data-aeon-state", "fallback")
                                                                .inline_style("width:100%;height:100%;display:inline-flex;align-items:center;justify-content:center;border-radius:999px;")
                                                                .children(|b, av| {
                                                                    b.span(av)
                                                                        .class("app-avatar-fallback")
                                                                        .inline_style("font-size:8px;font-weight:700;")
                                                                        .text(initial);
                                                                });
                                                        });
                                                }
                                            });
                                        b.div(row_el)
                                            .class("history-body history-progress-body")
                                            .inline_style("display:flex;flex-direction:column;align-items:flex-start;text-align:left;width:100%;min-width:0;gap:2px;")
                                            .children(|b, body| {
                                                project_text_overflow(b, body, "history-title", &title, 28);
                                                if let Some(ref sub) = subtitle {
                                                    project_text_overflow(b, body, "history-when", sub, 32);
                                                }
                                            });
                                        b.div(row_el)
                                            .class("history-amount-block")
                                            .inline_style("display:flex;flex-direction:column;align-items:flex-end;justify-self:end;text-align:right;flex-shrink:0;gap:2px;")
                                            .children(|b, right| {
                                                if !amount_str.is_empty() {
                                                    b.span(right).class("history-amount").text(amount_str);
                                                }
                                                b.span(right)
                                                    .class("history-when")
                                                    .attr("data-aeon-part", "row-state")
                                                    .text(when_str);
                                            });
                                    });
                            })
                            .finish();
                        actions.on_click(
                            row_id,
                            TreeAction::OpenChild(NavChild::PaymentDetails(row.activity_id.clone())),
                        );
                    }
                });
                if total_rows > visible_limit {
                    b.p(panel)
                        .inline_style("margin:8px 0 0;opacity:0.65;font-size:12px;text-align:center;")
                        .text(format!("Showing {visible_limit} of {total_rows}"));
                }
            }
        }
        NavSection::Apps => {
            let apps = vm.services.list_connected_apps();
            b.div(panel)
                .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
                .children(|b, head| {
                    b.h2(head).inline_style("margin:0;font-size:16px;").text("Connected apps");
                    let dev_btn = b
                        .button(head)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Developer keys")
                        .finish();
                    actions.on_click(dev_btn, TreeAction::OpenChild(NavChild::DevKeys));
                });
            if apps.is_empty() {
                b.p(panel)
                    .class("empty-state")
                    .inline_style("opacity:0.75;font-size:13px;")
                    .text("No connected apps yet.");
            } else {
                b.ul(panel)
                    .scope("app-launcher")
                    .state("idle")
                    .inline_style("display:grid;grid-template-columns:repeat(auto-fill, 72px);gap:10px;padding:12px;margin:0;list-style:none;width:100%;min-width:0;align-items:start;justify-content:start;box-sizing:border-box;")
                    .children(|b, ul| {
                        for app in apps.iter().take(25) {
                            let label = if app.name.trim().is_empty() {
                                app.origin
                                    .trim_start_matches("https://")
                                    .trim_start_matches("http://")
                                    .trim_end_matches('/')
                            } else {
                                app.name.trim()
                            };
                            let seed = crate::app_identity_auth::parse_app_principal_key(&app.origin)
                                .unwrap_or_else(|| {
                                    app.origin
                                        .trim()
                                        .trim_start_matches("https://")
                                        .trim_start_matches("http://")
                                        .trim_end_matches('/')
                                        .to_string()
                                });
                            let fp = crate::ui_helpers::profile_fingerprint(&seed);
                            let (plate, ink) = crate::ui_helpers::identicon_colors(fp.hue);
                            let initial = label
                                .chars()
                                .next()
                                .map(|c| c.to_uppercase().collect::<String>())
                                .unwrap_or_else(|| "A".to_string());
                            b.li(ul)
                                .attr("data-aeon-part", "cell")
                                .state("idle")
                                .inline_style("width:72px;min-width:0;box-sizing:border-box;")
                                .children(|b, cell| {
                                    let tile_btn = b.button(cell)
                                        .attr("data-aeon-part", "tile")
                                        .attr("data-kind", "peer")
                                        .attr("aria-label", label)
                                        .inline_style("width:72px;height:72px;display:flex;align-items:center;justify-content:center;padding:0;box-sizing:border-box;background:transparent;border:0;border-radius:10px;")
                                        .clickable()
                                        .children(|b, tile| {
                                            b.div(tile)
                                                .class("app-launcher-icon-frame")
                                                .attr("aria-hidden", "true")
                                                .inline_style(format!(
                                                    "width:52px;height:52px;flex:0 0 52px;border-radius:12px;display:flex;align-items:center;justify-content:center;background:{plate};color:{ink};font-size:20px;font-weight:700;overflow:hidden;"
                                                ))
                                                .text(initial);
                                        })
                                        .finish();
                                    actions.on_click(
                                        tile_btn,
                                        TreeAction::OpenChild(NavChild::AppDetails(app.origin.clone())),
                                    );
                                });
                        }
                    });
                if apps.len() > 25 {
                    b.p(panel)
                        .inline_style("margin:8px 0 0;opacity:0.65;font-size:12px;text-align:center;")
                        .text(format!("Showing 25 of {}", apps.len()));
                }
            }
        }
        NavSection::Collectables => project_collectables_section(b, panel, vm, actions),
        NavSection::Friends => {
            let friends = vm.services.list_friends();
            let chat_enabled = vm.services.lab_enabled(LabFeature::P2pChatCalls);
            b.div(panel)
                .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
                .children(|b, head| {
                    b.h2(head).inline_style("margin:0;font-size:16px;").text("Friends");
                    if chat_enabled {
                        let msg_btn = b
                            .button(head)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Messages")
                            .finish();
                        actions.on_click(msg_btn, TreeAction::OpenChild(NavChild::Messages(None)));
                    }
                });
            if friends.is_empty() {
                b.p(panel)
                    .class("empty-state")
                    .inline_style("opacity:0.75;font-size:13px;")
                    .text("No friends yet.");
            } else {
                b.div(panel)
                    .inline_style("display:flex;flex-direction:column;gap:6px;")
                    .children(|b, list| {
                        for f in friends.iter().take(25) {
                            b.div(list)
                                .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;width:100%;min-width:0;")
                                .children(|b, row| {
                                    project_text_overflow(b, row, "friend-name", &f.label, 24);
                                    let det_btn = b
                                        .button(row)
                                        .class("btn btn-ghost")
                                        .clickable()
                                        .text("Details")
                                        .finish();
                                    actions.on_click(
                                        det_btn,
                                        TreeAction::OpenChild(NavChild::FriendDetails(f.id.clone())),
                                    );
                                    if chat_enabled {
                                        let chat_btn = b
                                            .button(row)
                                            .class("btn btn-ghost")
                                            .clickable()
                                            .text("Message")
                                            .finish();
                                        actions.on_click(
                                            chat_btn,
                                            TreeAction::OpenChild(NavChild::Messages(Some(f.id.clone()))),
                                        );
                                    }
                                });
                        }
                    });
                if friends.len() > 25 {
                    b.p(panel)
                        .inline_style("margin:8px 0 0;opacity:0.65;font-size:12px;text-align:center;")
                        .text(format!("Showing 25 of {}", friends.len()));
                }
            }
        }
        NavSection::Identity => {
            let mut identity_cards = vm.services.build_identity_cards(vm.profile);
            let claimed_handle_names: Vec<String> = identity_cards
                .iter()
                .filter(|c| c.kind == "handle")
                .filter_map(|c| c.handle.clone())
                .collect();
            if let Some(ref pinned) = vm.identity_handle.pinned_card_order {
                let mut key_cards = Vec::new();
                let mut handle_cards = Vec::new();
                for card in identity_cards {
                    if card.kind == "handle" {
                        handle_cards.push(card);
                    } else {
                        key_cards.push(card);
                    }
                }
                handle_cards.sort_by_key(|c| {
                    c.handle
                        .as_deref()
                        .and_then(|h| pinned.iter().position(|p| p.eq_ignore_ascii_case(h)))
                        .unwrap_or(usize::MAX)
                });
                key_cards.extend(handle_cards);
                identity_cards = key_cards;
            }
            let pending_purchases = crate::handle_market_native::list_pending_handle_purchases(
                vm.services,
                vm.profile,
            );
            let handle_display = if claimed_handle_names.is_empty() {
                "No handle claimed yet".to_string()
            } else {
                claimed_handle_names
                    .iter()
                    .map(|h| format!("${h}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let network_label = if vm.profile.chain == "main" {
                "Bitcoin SV Mainnet"
            } else {
                "Bitcoin SV Testnet"
            };
            b.h2(panel).inline_style("margin:0;font-size:16px;").text("Identity");
            b.div(panel)
                .class("id-deck")
                .attr("data-aeon-scope", "identity-cards")
                .attr("aria-label", "Identity cards")
                .inline_style("display:flex;gap:12px;flex-wrap:wrap;margin:10px 0;")
                .children(|b, deck| {
                    for card in identity_cards {
                        let has_ipt = card.ipt_asset_id.is_some();
                        let kind_label = if card.kind == "key" {
                            "KEY"
                        } else if has_ipt {
                            "IPT · BRC-169"
                        } else {
                            "BRC-169"
                        };
                        let own_str = if card.own { "true" } else { "false" };
                        let is_handle = card.kind == "handle";
                        let is_default = is_handle && card.is_default;
                        let card_class = if is_default {
                            "id-card is-selected"
                        } else {
                            "id-card"
                        };
                        let card_border = if is_default {
                            "2px solid #57ff97"
                        } else if is_handle {
                            "1px solid rgba(87,255,151,0.32)"
                        } else {
                            "1px solid rgba(255,255,255,0.14)"
                        };
                        let card_bg = if is_default {
                            "rgba(10,58,32,0.92)"
                        } else if is_handle {
                            "rgba(6,36,20,0.72)"
                        } else {
                            "rgba(16,20,24,0.72)"
                        };
                        let card_shadow = if is_default {
                            "box-shadow:0 0 0 1px rgba(87,255,151,0.32),0 6px 18px rgba(87,255,151,0.12);"
                        } else {
                            ""
                        };
                        let mut card_builder = b
                            .button(deck)
                            .class(card_class)
                            .attr("data-aeon-part", "card")
                            .attr("data-aeon-state", card.kind)
                            .attr("data-own", own_str);
                        if is_handle {
                            card_builder = card_builder
                                .attr("aria-selected", if is_default { "true" } else { "false" });
                            if is_default {
                                card_builder = card_builder.attr("data-selected", "true");
                            }
                        }
                        let card_id = card_builder
                            .clickable()
                            .inline_style(format!(
                                "display:flex;flex-direction:column;justify-content:space-between;gap:10px;min-width:220px;flex:1 1 220px;max-width:320px;padding:14px;border-radius:14px;border:{card_border};background:{card_bg};{card_shadow}text-align:left;"
                            ))
                            .children(|b, c| {
                                b.div(c)
                                    .class("id-card-top")
                                    .inline_style("display:flex;justify-content:space-between;align-items:center;gap:8px;width:100%;")
                                    .children(|b, top| {
                                        b.span(top)
                                            .class("id-card-title")
                                            .inline_style("font-size:15px;font-weight:700;")
                                            .text(card.title.clone());
                                        b.span(top)
                                            .class("id-card-kind")
                                            .inline_style("font-size:11px;opacity:0.75;letter-spacing:0.06em;")
                                            .text(kind_label);
                                    });
                                b.div(c)
                                    .class("id-card-number mono")
                                    .inline_style("font-size:11px;opacity:0.78;letter-spacing:0.04em;")
                                    .text(card.groups.join(" "));
                                if let Some(ref asset_id) = card.ipt_asset_id {
                                    let chars: Vec<char> = asset_id.chars().collect();
                                    let short_id = if chars.len() > 16 {
                                        let head: String = chars[..8].iter().collect();
                                        let tail: String = chars[chars.len() - 6..].iter().collect();
                                        format!("{head}…{tail}")
                                    } else {
                                        asset_id.clone()
                                    };
                                    b.div(c)
                                        .class("id-card-ipt-meta mono")
                                        .attr("data-aeon-part", "ipt-id")
                                        .inline_style("font-size:10px;opacity:0.78;color:#57ff97;")
                                        .text(format!("IPT {short_id}"));
                                }
                                b.div(c)
                                    .class("id-card-bottom")
                                    .inline_style("display:flex;justify-content:space-between;align-items:center;gap:8px;width:100%;")
                                    .children(|b, bot| {
                                        b.span(bot)
                                            .class("id-card-holder")
                                            .inline_style("font-size:11px;opacity:0.7;letter-spacing:0.08em;")
                                            .text(card.holder.clone());
                                        b.div(bot)
                                            .inline_style("display:flex;align-items:center;gap:6px;")
                                            .children(|b, badges| {
                                                if is_default {
                                                    b.span(badges)
                                                        .class("id-card-default-badge")
                                                        .inline_style("font-size:10px;font-weight:700;letter-spacing:0.06em;padding:2px 7px;border-radius:999px;background:#57ff97;color:#062414;")
                                                        .text("DEFAULT");
                                                }
                                                if has_ipt {
                                                    b.span(badges)
                                                        .class("id-card-mark id-card-mark-ipt")
                                                        .inline_style("font-size:11px;font-weight:600;color:#57ff97;")
                                                        .text("IPT");
                                                }
                                            });
                                    });
                            })
                            .finish();
                        if let Some(handle) = card.handle.clone().filter(|_| is_handle) {
                            actions.on_click(card_id, TreeAction::SelectDefaultHandle(handle));
                        } else {
                            actions.on_click(
                                card_id,
                                TreeAction::DevKeyCopyPubkey(card.identity_key),
                            );
                        }
                    }
                });
            b.p(panel).text(if claimed_handle_names.len() > 1 {
                format!("Handles: {handle_display}")
            } else {
                format!("Handle: {handle_display}")
            });
            b.p(panel).text(format!("Network: {network_label}"));
            b.p(panel).text(format!("Identity key: {}", vm.profile.identity_key));
            b.p(panel).text(format!("Pay address: {}", vm.profile.address));
            {
                let claim_label = if claimed_handle_names.is_empty() {
                    "Claim existing handle"
                } else {
                    "Claim another handle"
                };
                b.div(panel)
                    .inline_style("display:flex;gap:8px;flex-wrap:wrap;margin-top:8px;")
                    .children(|b, row| {
                        let claim_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text(claim_label)
                            .finish();
                        actions.on_click(claim_btn, TreeAction::ClaimExistingHandle);
                        let market_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Open Handle Market")
                            .finish();
                        actions.on_click(market_btn, TreeAction::OpenHandleMarket);
                    });
            }
            if !pending_purchases.is_empty() {
                let has_paid = pending_purchases
                    .iter()
                    .any(|p| p.state == handcash_engine::handle_market::HandlePurchaseState::Paid);
                b.div(panel)
                    .class("panel")
                    .attr("data-aeon-part", "pending-handle-purchases")
                    .inline_style("display:flex;flex-direction:column;gap:6px;margin-top:12px;padding:12px;")
                    .children(|b, box_el| {
                        b.h3(box_el)
                            .inline_style("margin:0;font-size:14px;")
                            .text("Pending handle purchases");
                        for purchase in &pending_purchases {
                            let line = match purchase.state {
                                handcash_engine::handle_market::HandlePurchaseState::Paid => format!(
                                    "${} — paid ({} sats), awaiting issuance",
                                    purchase.handle, purchase.price_sats
                                ),
                                handcash_engine::handle_market::HandlePurchaseState::RefundOwed => format!(
                                    "${} — refund owed for order {} ({})",
                                    purchase.handle,
                                    purchase.order_id,
                                    purchase.refund_reason.as_deref().unwrap_or("refused")
                                ),
                                handcash_engine::handle_market::HandlePurchaseState::Paying => format!(
                                    "${} — payment in progress (order {})",
                                    purchase.handle, purchase.order_id
                                ),
                            };
                            b.p(box_el).text(line);
                        }
                        if has_paid {
                            let mut resume_btn = b.button(box_el).class("btn btn-ghost");
                            if !vm.identity_handle.busy {
                                resume_btn = resume_btn.clickable();
                            }
                            let resume_id = resume_btn.text("Resume issuance").finish();
                            if !vm.identity_handle.busy {
                                actions.on_click(resume_id, TreeAction::ResumeHandlePurchases);
                            }
                        }
                    });
            }
        }
        NavSection::Settings => project_settings_section(b, panel, vm, actions),
    });
}
