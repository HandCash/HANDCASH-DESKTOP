// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) deep panels:
//! - Swaps (`Swap`, `SwapOffers`, `SwapDetail`)
//! - Collectables multi-select / send / burn + BNT holdings shelf & composer
//! - P2P Messages (`Messages`)
//! - Legacy Import (`SettingSubpage::Import`)
//! - Devices (`SettingSubpage::DeviceHandoff`)
//! - Settings subpages (all `SettingSubpage` variants)

use crate::bnt_native::{list_bnt_assets, list_countersigned_assets};
use crate::brc100_native::pending_permission_diagnostics;
use crate::dev_keys::{
    dev_key_recoverable, dev_key_removable, dev_key_short_pubkey, dev_key_sign_label,
    dev_key_sign_note, dev_key_title, dev_key_wallet_note, dev_wallet_holdings, list_dev_keys,
    DevKeyView, DevWalletStatus,
};
use crate::legacy_import::{get_source_for_active, list_sources_for_active, MAX_ITEMS_PER_SWEEP_TX};
use crate::machines::{DisplayCurrency, MarketCoin, NavChild, SettingSubpage};
use crate::native_ui::MachineHost;
use handcash_machines::async_action::{AsyncActionMachine, AsyncActionState};
use handcash_machines::dev_keys_panel::{DevKeysPanelMachine, DevKeysPanelState};
use crate::native_ui::dashboard::DashboardViewModel;
use crate::native_ui::{project_text_overflow, ActionRegistry, InputField, TreeAction};
use crate::p2p_chat_calls::parse_chat_command;
use crate::state::{format_bsv, AppServices, LabFeature, APP_VERSION};
use crate::swap_service::{
    decimal_to_units, direct_claim_cost, fee_leg_of, fill_offer, fills_in_parts, offer_room,
    parse_swap_asset, swap_fee, taker_totals, units_to_decimal, RankedSwapRoute,
    SignedSwapOffer, SwapLegId, MAKER_FUND_WITHIN_S, MAKER_LOCK_S, TAKER_LOCK_S,
};
use crate::swap_settle::{find_swap_view, list_recent_swap_views};
use std::collections::HashMap;
use crate::ui_helpers::ImportSourceKind;
use aeon_native::{NodeId, TreeBuilder};
use handcash_primitives::brc140::{
    slice_set_label, Brc140IssuedSet, BRC140_DESTINATION_HINTS,
};
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct SwapDraft {
    pub from: MarketCoin,
    pub to: MarketCoin,
    pub amount: String,
    pub status: Option<String>,
    pub quoting: bool,
    pub quote_gen: u64,
    pub quoted_at_ms: Option<i64>,
    pub quoted_request: Option<(MarketCoin, MarketCoin, u128)>,
    pub ranked_routes: Vec<RankedSwapRoute>,
    pub picked: usize,
    pub reviewing: bool,
    pub executing: bool,
    pub no_route_draft: Option<handcash_machines::swap::SwapOfferDraft>,
    pub publishing_offer: bool,
    pub offers_loading: bool,
    pub offers_error: Option<String>,
    pub live_offers: Vec<SignedSwapOffer>,
    pub offers_filled: HashMap<String, u128>,
    pub maker_records: HashMap<String, crate::swap_service::MakerTrackRecord>,
    pub reviewing_offer_nonce: Option<String>,
    pub take_offer_amount: String,
    pub taking_offer: bool,
    pub cancelling_offer: bool,
}

impl Default for SwapDraft {
    fn default() -> Self {
        Self {
            from: MarketCoin::Bsv,
            to: MarketCoin::Ltc,
            amount: String::new(),
            status: None,
            quoting: false,
            quote_gen: 0,
            quoted_at_ms: None,
            quoted_request: None,
            ranked_routes: Vec::new(),
            picked: 0,
            reviewing: false,
            executing: false,
            no_route_draft: None,
            publishing_offer: false,
            offers_loading: false,
            offers_error: None,
            live_offers: Vec::new(),
            offers_filled: HashMap::new(),
            maker_records: HashMap::new(),
            reviewing_offer_nonce: None,
            take_offer_amount: String::new(),
            taking_offer: false,
            cancelling_offer: false,
        }
    }
}

impl SwapDraft {
    pub fn clear_quote(&mut self) {
        self.quoting = false;
        self.quote_gen = self.quote_gen.wrapping_add(1);
        self.quoted_at_ms = None;
        self.quoted_request = None;
        self.ranked_routes.clear();
        self.picked = 0;
        self.reviewing = false;
        self.executing = false;
        self.no_route_draft = None;
        self.status = None;
    }
}

#[derive(Debug, Clone, Default)]
pub struct CollectablesState {
    pub search: String,
    pub open_shelf: Option<String>,
    pub select_mode: bool,
    pub selected: BTreeSet<String>,
    pub send_recipient: String,
    pub send_reviewing: bool,
    pub send_busy: bool,
    pub send_status: Option<String>,
    pub burn_confirm: String,
    pub burn_status: Option<String>,
    pub bnt_composing_id: Option<String>,
    pub bnt_recipient: String,
    pub bnt_amount: String,
    pub bnt_busy: bool,
    pub bnt_status: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MessagesTab {
    #[default]
    Messages,
    Files,
    Payments,
}

#[derive(Debug, Clone, Default)]
pub struct MessagesState {
    pub active_peer_id: Option<String>,
    pub tab: MessagesTab,
    pub draft: String,
    pub status: Option<String>,
}

const NATIVE_IMPORT_PAGE_SIZE: usize = 60;

#[derive(Debug, Clone)]
pub struct LegacyImportState {
    pub kind: ImportSourceKind,
    pub primary: String,
    pub secondary: String,
    pub label: String,
    pub status: Option<String>,
    pub browsing_source_id: Option<String>,
    pub item_search: String,
    pub item_page: usize,
    pub selected_items: BTreeSet<String>,
    pub pending_fee_confirm: Option<(String, Vec<String>, u64)>,
    pub pending_coin_sweep_confirm: Option<(String, String, u64)>,
    pub busy: bool,
}

impl Default for LegacyImportState {
    fn default() -> Self {
        Self {
            kind: ImportSourceKind::HandCash,
            primary: String::new(),
            secondary: String::new(),
            label: String::new(),
            status: None,
            browsing_source_id: None,
            item_search: String::new(),
            item_page: 0,
            selected_items: BTreeSet::new(),
            pending_fee_confirm: None,
            pending_coin_sweep_confirm: None,
            busy: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DevicesState {
    pub pair_input: String,
    pub status: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsBackupKind {
    #[default]
    Split,
    Phrase,
    Key,
}

#[derive(Clone, Default)]
pub struct SettingsSubState {
    pub backup_kind: SettingsBackupKind,
    pub reveal_secret: bool,
    pub reveal_password_draft: String,
    pub reveal_error: Option<String>,
    pub brc140_set: Option<Brc140IssuedSet>,
    pub saved_slices: BTreeSet<usize>,
    pub expanded_slice: Option<usize>,
    pub secret_copied: bool,
    pub backup_status: Option<String>,
    pub history_url_draft: String,
    pub history_status: Option<String>,
    pub history_upload_busy: bool,
    pub history_local_busy: bool,
    pub recover_tx_input: String,
    pub recover_busy: bool,
    pub recover_status: Option<String>,
    pub resend_busy: bool,
    pub resend_status: Option<String>,
    pub wipe_confirm_input: String,
    pub wipe_recovery_acknowledged: bool,
    pub wipe_status: Option<String>,
    pub heal_busy: bool,
    pub heal_status: Option<String>,
    pub solana_rpc_draft: String,
    pub solana_rpc_status: Option<String>,
    pub service_wallet_storage_draft: String,
    pub service_messagebox_draft: String,
    pub service_overlay_draft: String,
    pub service_status: Option<String>,
    pub device_auth_password_draft: String,
    pub device_auth_busy: bool,
    pub device_auth_status: Option<String>,
}

impl std::fmt::Debug for SettingsSubState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsSubState")
            .field("backup_kind", &self.backup_kind)
            .field("reveal_secret", &self.reveal_secret)
            .field("reveal_password_draft", &"[REDACTED]")
            .field("reveal_error", &self.reveal_error)
            .field("history_url_draft", &self.history_url_draft)
            .field("history_status", &self.history_status)
            .field("history_upload_busy", &self.history_upload_busy)
            .field("history_local_busy", &self.history_local_busy)
            .field("recover_tx_input", &self.recover_tx_input)
            .field("recover_busy", &self.recover_busy)
            .field("recover_status", &self.recover_status)
            .field("resend_busy", &self.resend_busy)
            .field("resend_status", &self.resend_status)
            .field("wipe_confirm_input", &self.wipe_confirm_input)
            .field("wipe_recovery_acknowledged", &self.wipe_recovery_acknowledged)
            .field("wipe_status", &self.wipe_status)
            .field("heal_busy", &self.heal_busy)
            .field("heal_status", &self.heal_status)
            .field("solana_rpc_draft", &self.solana_rpc_draft)
            .field("solana_rpc_status", &self.solana_rpc_status)
            .finish()
    }
}

impl SettingsSubState {
    pub fn clear_reveal(&mut self) {
        self.reveal_secret = false;
        self.reveal_password_draft.clear();
        self.reveal_error = None;
        self.brc140_set = None;
        self.saved_slices.clear();
        self.expanded_slice = Some(0);
        self.secret_copied = false;
    }
}

#[derive(Debug, Clone)]
pub struct BntHoldingSummary {
    pub asset_id: String,
    pub label: String,
    pub kind: String,
    pub mode: String,
    pub dec: u8,
    pub balance: String,
    pub policy: String,
    pub ipt_phase: Option<String>,
    pub ipt_status: Option<String>,
    pub ipt_pending_count: usize,
    pub ipt_is_issuer: bool,
    pub ipt_beacon_tip: Option<String>,
}

pub fn read_bnt_holdings(vm: &DashboardViewModel<'_>) -> Vec<BntHoldingSummary> {
    let _ = (list_bnt_assets, list_countersigned_assets);
    vm.snap
        .bnt_assets
        .iter()
        .map(|a| {
            let label = a
                .sym
                .as_deref()
                .or(a.name.as_deref())
                .unwrap_or(a.asset_id.as_str())
                .to_string();
            let balance = if a.kind == "item" {
                "1".to_string()
            } else {
                crate::ui_helpers::format_token_amount_str(&a.balance, a.dec)
            };
            BntHoldingSummary {
                asset_id: a.asset_id.clone(),
                label,
                kind: a.kind.clone(),
                mode: a.mode.clone(),
                dec: a.dec,
                balance,
                policy: a.supply_policy.clone(),
                ipt_phase: a.ipt_phase.clone(),
                ipt_status: a.ipt_status.clone(),
                ipt_pending_count: a.ipt_pending_count,
                ipt_is_issuer: a.ipt_is_issuer,
                ipt_beacon_tip: a.ipt_beacon_tip.clone(),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Collectables (multi-select, send, burn) + BNT Shelf
// ---------------------------------------------------------------------------

struct PanelCollectablesCacheEntry {
    items_arc: std::sync::Arc<Vec<handcash_storage::ItemCardRow>>,
    items_total: u64,
    meta_arc: std::sync::Arc<HashMap<String, crate::state::ItemDisplayMeta>>,
    art_arc: std::sync::Arc<HashMap<String, std::sync::Arc<str>>>,
    query: String,
    unscanned_count: u64,
    filtered_empty: bool,
    grouped: std::sync::Arc<handcash_engine::collectables::Grouped>,
    by_outpoint: std::sync::Arc<HashMap<String, usize>>,
}

static PANEL_COLLECTABLES_CACHE:
    std::sync::OnceLock<std::sync::Mutex<Option<PanelCollectablesCacheEntry>>> =
    std::sync::OnceLock::new();

fn cached_panel_collectables(
    snap: &crate::state::WalletSnapshot,
    q: &str,
) -> (
    u64,
    bool,
    std::sync::Arc<handcash_engine::collectables::Grouped>,
    std::sync::Arc<HashMap<String, usize>>,
) {
    let lock = PANEL_COLLECTABLES_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(e) = guard.as_ref() {
            if std::sync::Arc::ptr_eq(&e.items_arc, &snap.items)
                && e.items_total == snap.items_total
                && std::sync::Arc::ptr_eq(&e.meta_arc, &snap.item_meta)
                && std::sync::Arc::ptr_eq(&e.art_arc, &snap.item_art)
                && e.query == q
            {
                return (
                    e.unscanned_count,
                    e.filtered_empty,
                    std::sync::Arc::clone(&e.grouped),
                    std::sync::Arc::clone(&e.by_outpoint),
                );
            }
        }
    }

    let unscanned_count = crate::ui_helpers::pending_scan_count_for_snapshot(snap);
    let mut by_outpoint = HashMap::new();
    let mut projected = Vec::new();
    for (idx, it) in snap.items.iter().enumerate() {
        if !crate::ui_helpers::is_item_ready_for_display(it, snap) {
            continue;
        }
        if !q.is_empty() && !it.name.to_ascii_lowercase().contains(q) {
            continue;
        }
        by_outpoint.insert(it.outpoint.clone(), idx);
        let meta = snap.item_meta.get(&it.outpoint);
        projected.push(handcash_engine::collectables::Item {
            outpoint: it.outpoint.clone(),
            origin: it.origin_outpoint.clone(),
            name: it.name.clone(),
            issuer: it.issuer_key.clone().unwrap_or_default(),
            issuer_attested: meta.is_some_and(|m| m.issuer_attested),
            bap_id: meta.and_then(|m| m.bap_id.clone()).unwrap_or_default(),
            collection_id: meta
                .and_then(|m| m.collection_id.clone())
                .unwrap_or_default(),
            app: meta.and_then(|m| m.app.clone()).unwrap_or_default(),
            signer: meta.and_then(|m| m.signer.clone()).unwrap_or_default(),
            proven: crate::ui_helpers::authenticity_display(&it.authenticity_status).1 == "brc150",
            ..handcash_engine::collectables::Item::default()
        });
    }
    let filtered_empty = projected.is_empty();
    let grouped = std::sync::Arc::new(if filtered_empty {
        handcash_engine::collectables::Grouped {
            issuers: Vec::new(),
            ungrouped: Vec::new(),
            ungrouped_bnt: Vec::new(),
        }
    } else {
        handcash_engine::collectables::group(&projected, &[])
    });
    let by_outpoint = std::sync::Arc::new(by_outpoint);

    if let Ok(mut guard) = lock.lock() {
        *guard = Some(PanelCollectablesCacheEntry {
            items_arc: std::sync::Arc::clone(&snap.items),
            items_total: snap.items_total,
            meta_arc: std::sync::Arc::clone(&snap.item_meta),
            art_arc: std::sync::Arc::clone(&snap.item_art),
            query: q.to_string(),
            unscanned_count,
            filtered_empty,
            grouped: std::sync::Arc::clone(&grouped),
            by_outpoint: std::sync::Arc::clone(&by_outpoint),
        });
    }

    (unscanned_count, filtered_empty, grouped, by_outpoint)
}

pub fn project_collectables_section(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let st = vm.collectables;
    let q = st.search.trim().to_ascii_lowercase();
    let (unscanned_count, filtered_empty, grouped, by_outpoint) =
        cached_panel_collectables(vm.snap, &q);

    builder
        .div(panel)
        .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
        .children(|b, head| {
            b.div(head)
                .inline_style("display:flex;align-items:center;gap:8px;min-width:0;")
                .children(|b, title_row| {
                    b.h2(title_row)
                        .inline_style("margin:0;font-size:16px;")
                        .text(format!("Collectables ({})", vm.snap.items_total));
                    if unscanned_count > 0 {
                        b.span(title_row)
                            .class("collectables-pending-scan-counter")
                            .attr("data-aeon-part", "collectables-pending-scan-counter")
                            .inline_style("font-size:12px;opacity:0.75;")
                            .text(format!("{unscanned_count} pending scan"));
                    }
                });
            let sel_btn = b
                .button(head)
                .class("btn btn-ghost")
                .clickable()
                .text(if st.select_mode { "Done selecting" } else { "Select" })
                .finish();
            actions.on_click(sel_btn, TreeAction::ToggleCollectSelectMode);
        });

    let search_id = builder
        .input(panel)
        .class("field-input")
        .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
        .attr("type", "text")
        .attr("placeholder", "Search collectables…")
        .attr("aria-label", "Search collectables")
        .input_value(st.search.clone())
        .listener("input")
        .finish();
    actions.on_input(search_id, InputField::CollectSearch);

    if st.select_mode {
        let count = st.selected.len();
        builder
            .div(panel)
            .class("collect-bulk-bar")
            .inline_style("display:flex;align-items:center;gap:8px;padding:8px 10px;border-radius:10px;")
            .children(|b, bar| {
                b.span(bar)
                    .inline_style("font-size:13px;")
                    .text(format!("{count} selected"));
                if count > 0 {
                    let send_id = b
                        .button(bar)
                        .class("btn btn-primary")
                        .clickable()
                        .text("Send selected")
                        .finish();
                    actions.on_click(send_id, TreeAction::OpenSendSelectedCollectables);
                    let burn_id = b
                        .button(bar)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Burn selected")
                        .finish();
                    actions.on_click(burn_id, TreeAction::OpenBurnSelectedCollectables);
                    let clear_id = b
                        .button(bar)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Clear")
                        .finish();
                    actions.on_click(clear_id, TreeAction::ClearCollectSelection);
                }
            });
    }

    if filtered_empty {
        builder
            .p(panel)
            .class("empty-state")
            .inline_style("opacity:0.75;font-size:13px;")
            .text(if vm.snap.items.is_empty() {
                "No collectables yet.".to_string()
            } else if q.is_empty() && unscanned_count > 0 {
                format!("{unscanned_count} collectables pending scan…")
            } else if q.is_empty() {
                "No collectables yet.".to_string()
            } else {
                "No collectables match that search.".to_string()
            });
    } else {
        let render_item_grid = |b: &mut TreeBuilder<'_>, parent: NodeId, outpoints: &[String], actions: &mut ActionRegistry| {
            b.div(parent)
                .class("collection-grid collectables-grid")
                .inline_style("display:grid;grid-template-columns:repeat(auto-fill, minmax(136px, 1fr));gap:10px;width:100%;min-width:0;box-sizing:border-box;")
                .children(|b, list| {
                    for op in outpoints.iter().take(40) {
                        let Some(&idx) = by_outpoint.get(op.as_str()) else {
                            continue;
                        };
                        let Some(item) = vm.snap.items.get(idx) else {
                            continue;
                        };
                        let is_sel = st.selected.contains(&item.outpoint);
                        let badge = if crate::ui_helpers::authenticity_display(&item.authenticity_status).1 == "brc150" {
                            "proven"
                        } else {
                            "unproven"
                        };
                        let label = if st.select_mode {
                            format!("{} {} ({badge})", if is_sel { "[x]" } else { "[ ]" }, item.name)
                        } else {
                            format!("{} ({badge})", item.name)
                        };
                        let row_id = b
                            .button(list)
                            .class(if is_sel { "btn btn-primary collectable-card" } else { "btn btn-ghost collectable-card" })
                            .inline_style("width:100%;min-width:0;box-sizing:border-box;overflow:hidden;")
                            .clickable()
                            .children(|b, btn| {
                                project_text_overflow(b, btn, "collection-grid-name", &label, 18);
                            })
                            .finish();
                        if st.select_mode {
                            actions.on_click(row_id, TreeAction::ToggleCollectItem(item.outpoint.clone()));
                        } else {
                            actions.on_click(
                                row_id,
                                TreeAction::OpenChild(NavChild::CollectableDetails(item.outpoint.clone())),
                            );
                        }
                    }
                });
        };

        builder
            .section(panel)
            .class("collect-items-section")
            .attr("aria-label", "Issuers and items")
            .children(|b, sec| {
                if !grouped.issuers.is_empty() {
                    b.div(sec)
                        .class("collect-collections")
                        .children(|b, cols| {
                            for shelf in &grouped.issuers {
                                let open = st.open_shelf.as_deref() == Some(shelf.issuer.key.as_str());
                                let shelf_key = shelf.issuer.key.clone();
                                let shelf_label = shelf.issuer.label.clone();
                                let shelf_meta = shelf.quantity_label.clone();
                                let indicator = if open { "▾" } else { "▸" };
                                b.div(cols)
                                    .class("collect-collection")
                                    .attr("data-state", if open { "open" } else { "closed" })
                                    .children(|b, card| {
                                        b.div(card)
                                            .class("collect-collection-head")
                                            .children(|b, head| {
                                                let trigger = b
                                                    .button(head)
                                                    .class("collect-collection-trigger")
                                                    .attr("type", "button")
                                                    .attr("aria-expanded", if open { "true" } else { "false" })
                                                    .clickable()
                                                    .children(|b, btn| {
                                                        b.span(btn)
                                                            .class("collect-collection-body")
                                                            .children(|b, body| {
                                                                b.span(body)
                                                                    .class("collect-collection-name")
                                                                    .children(|b, name| {
                                                                        b.span(name)
                                                                            .class("collect-collection-name-text")
                                                                            .text(shelf_label.clone());
                                                                    });
                                                                b.span(body)
                                                                    .class("collect-collection-meta")
                                                                    .text(shelf_meta.clone());
                                                            });
                                                        b.span(btn)
                                                            .class("collect-collection-indicator")
                                                            .attr("aria-hidden", "true")
                                                            .text(indicator);
                                                    })
                                                    .finish();
                                                actions.on_click(trigger, TreeAction::ToggleCollectShelf(shelf_key));
                                            });
                                        if open {
                                            b.div(card)
                                                .class("collect-collection-body-content")
                                                .children(|b, content| {
                                                    for col in &shelf.collections {
                                                        let col_label = col.label.clone();
                                                        b.section(content)
                                                            .class("collect-nested-collection")
                                                            .children(|b, nsec| {
                                                                b.h3(nsec)
                                                                    .class("collect-section-title collect-nested-title")
                                                                    .text(col_label);
                                                                render_item_grid(b, nsec, &col.items, actions);
                                                            });
                                                    }
                                                    if !shelf.loose.is_empty() {
                                                        b.section(content)
                                                            .class("collect-nested-collection")
                                                            .children(|b, nsec| {
                                                                if !shelf.collections.is_empty() {
                                                                    b.h3(nsec)
                                                                        .class("collect-section-title collect-nested-title")
                                                                        .text("Uncollected");
                                                                }
                                                                render_item_grid(b, nsec, &shelf.loose, actions);
                                                            });
                                                    }
                                                });
                                        }
                                    });
                            }
                        });
                }
                if !grouped.ungrouped.is_empty() {
                    if !grouped.issuers.is_empty() {
                        b.h3(sec)
                            .class("collect-section-title")
                            .text("No issuer");
                    }
                    render_item_grid(b, sec, &grouped.ungrouped, actions);
                }
            });
    }

    project_bnt_shelf(builder, panel, vm, actions);
}

fn project_bnt_shelf(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let holdings = read_bnt_holdings(vm);
    let st = vm.collectables;
    builder
        .section(panel)
        .scope("bnt-holdings")
        .inline_style("margin-top:8px;padding-top:8px;display:flex;flex-direction:column;gap:6px;")
        .children(|b, sec| {
            b.h3(sec)
                .inline_style("margin:0;font-size:14px;")
                .text(format!("BNT Assets ({})", holdings.len()));
            if holdings.is_empty() {
                b.p(sec)
                    .inline_style("margin:0;font-size:12px;opacity:0.7;")
                    .text("No BNT tokens or items held yet.");
            } else {
                for asset in &holdings {
                    let row_label = if asset.mode == "countersign" {
                        let status_badge = match (asset.ipt_status.as_deref(), asset.ipt_pending_count) {
                            (Some("proposal-pending"), n) if n > 0 => format!("proposal-pending ({n})"),
                            (Some(s), _) => s.to_string(),
                            (None, _) => "issuer-accepted".to_string(),
                        };
                        let phase_badge = asset.ipt_phase.as_deref().unwrap_or("unknown");
                        format!(
                            "[IPT] {} · {} · {} · beacon: {}",
                            asset.label, asset.balance, status_badge, phase_badge
                        )
                    } else {
                        format!(
                            "{} · {} ({} · {} · {})",
                            asset.label, asset.balance, asset.kind, asset.mode, asset.policy
                        )
                    };
                    let id_btn = b
                        .button(sec)
                        .class("btn btn-ghost")
                        .clickable()
                        .text(row_label)
                        .finish();
                    actions.on_click(id_btn, TreeAction::OpenBntComposer(asset.asset_id.clone()));
                }
            }
            if let Some(ref open_id) = st.bnt_composing_id {
                let open_asset = holdings.iter().find(|a| &a.asset_id == open_id);
                let open_label = open_asset
                    .map(|a| a.label.as_str())
                    .unwrap_or(open_id.as_str());
                let is_ipt = open_asset.is_some_and(|a| a.mode == "countersign");
                b.div(sec)
                    .class("settings-form")
                    .inline_style("padding:10px;border-radius:10px;display:flex;flex-direction:column;gap:6px;")
                    .children(|b, form| {
                        b.h2(form)
                            .inline_style("margin:0;font-size:13px;")
                            .text(if is_ipt {
                                format!("Transfer IPT: {open_label}")
                            } else {
                                format!("Transfer BNT: {open_label}")
                            });
                        if let Some(a) = open_asset.filter(|a| a.mode == "countersign") {
                            let status_s = a.ipt_status.as_deref().unwrap_or("issuer-accepted");
                            let phase_s = a.ipt_phase.as_deref().unwrap_or("unknown");
                            let role_s = if a.ipt_is_issuer { "Issuer" } else { "Holder" };
                            let tip_s = a
                                .ipt_beacon_tip
                                .as_deref()
                                .map(|t| if t.len() > 14 { format!("{}…{}", &t[..8], &t[t.len() - 4..]) } else { t.to_string() })
                                .unwrap_or_else(|| "—".to_string());
                            b.p(form)
                                .inline_style("margin:0;font-size:11px;opacity:0.8;")
                                .text(format!(
                                    "IPT ({role_s}) · status: {status_s} · beacon: {phase_s} ({tip_s}) · pending: {}",
                                    a.ipt_pending_count
                                ));
                        }
                        let rec_id = b
                            .input(form)
                            .class("field-input")
                            .attr("type", "text")
                            .attr("placeholder", "$handle or identity key")
                            .attr("aria-label", "BNT recipient")
                            .input_value(st.bnt_recipient.clone())
                            .listener("input")
                            .finish();
                        actions.on_input(rec_id, InputField::BntRecipient);
                        let amt_id = b
                            .input(form)
                            .class("field-input")
                            .attr("type", "text")
                            .attr("placeholder", "Amount")
                            .attr("aria-label", "BNT amount")
                            .input_value(st.bnt_amount.clone())
                            .listener("input")
                            .finish();
                        actions.on_input(amt_id, InputField::BntAmount);
                        if let Some(ref msg) = st.bnt_status {
                            b.p(form)
                                .inline_style("margin:0;font-size:12px;opacity:0.85;")
                                .text(msg.clone());
                        }
                        b.div(form)
                            .inline_style("display:flex;flex-wrap:wrap;gap:6px;")
                            .children(|b, row| {
                                let cancel_id = b
                                    .button(row)
                                    .class("btn btn-ghost")
                                    .clickable()
                                    .text("Cancel")
                                    .finish();
                                actions.on_click(cancel_id, TreeAction::CloseBntComposer);
                                let send_label = if st.bnt_busy {
                                    "Working…"
                                } else if is_ipt {
                                    "Send IPT"
                                } else {
                                    "Send BNT"
                                };
                                let send_id = b
                                    .button(row)
                                    .class("btn btn-primary")
                                    .clickable()
                                    .text(send_label)
                                    .finish();
                                actions.on_click(send_id, TreeAction::ReviewBntSend);
                                if let Some(a) = open_asset.filter(|a| {
                                    a.mode == "countersign"
                                        && a.ipt_is_issuer
                                        && a.ipt_phase.as_deref() != Some("released")
                                }) {
                                    let renew_id = b
                                        .button(row)
                                        .class("btn btn-ghost")
                                        .clickable()
                                        .text("Renew beacon")
                                        .finish();
                                    actions.on_click(renew_id, TreeAction::RenewIptBeacon(a.asset_id.clone()));
                                    let retire_id = b
                                        .button(row)
                                        .class("btn btn-ghost")
                                        .clickable()
                                        .text("Retire IPT")
                                        .finish();
                                    actions.on_click(retire_id, TreeAction::RetireIptAsset(a.asset_id.clone()));
                                }
                            });
                    });
            }
        });
}

pub fn project_collectable_detail(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    outpoint: &str,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let item = vm.snap.items.iter().find(|i| i.outpoint == outpoint);
    builder
        .h2(panel)
        .inline_style("margin:0;font-size:16px;")
        .text(item.map(|i| i.name.as_str()).unwrap_or("Collectable"));
    if let Some(it) = item {
        let status = if it.authenticity_status == "brc150" {
            "Verified · 1sat"
        } else {
            "Unproven (indexer metadata only)"
        };
        let id_tag = format!("origin:{}", it.origin_outpoint.replace('.', "_"));
        builder
            .p(panel)
            .inline_style("margin:0;font-size:13px;opacity:0.85;")
            .text(format!("Authenticity: {status}"));
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.75;")
            .text(format!("ID tag: {id_tag}"));
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.75;")
            .text(format!("Outpoint: {}", it.outpoint));
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.75;")
            .text(format!("Origin: {}", it.origin_outpoint));
        builder
            .div(panel)
            .inline_style("display:flex;gap:8px;margin-top:6px;")
            .children(|b, row| {
                let s_id = b
                    .button(row)
                    .class("btn btn-primary")
                    .clickable()
                    .text("Send item")
                    .finish();
                actions.on_click(
                    s_id,
                    TreeAction::OpenChild(NavChild::SendCollectable(it.outpoint.clone())),
                );
                let m_id = b
                    .button(row)
                    .class("btn btn-ghost")
                    .clickable()
                    .text("Open in Market")
                    .finish();
                actions.on_click(m_id, TreeAction::OpenInMarket);
                let b_id = b
                    .button(row)
                    .class("btn btn-ghost")
                    .clickable()
                    .text("Burn item")
                    .finish();
                actions.on_click(
                    b_id,
                    TreeAction::OpenChild(NavChild::BurnAsset(it.outpoint.clone())),
                );
            });
    } else {
        builder
            .p(panel)
            .inline_style("opacity:0.75;font-size:13px;")
            .text("Collectable not found in local state.");
    }
}

pub fn project_send_collectables(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    outpoints: &[String],
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let st = vm.collectables;
    builder
        .h2(panel)
        .inline_style("margin:0;font-size:16px;")
        .text(if outpoints.len() == 1 {
            "Send collectable".to_string()
        } else {
            format!("Send {} collectables", outpoints.len())
        });
    builder
        .ul(panel)
        .inline_style("margin:0;padding-left:16px;font-size:12px;")
        .children(|b, ul| {
            for op in outpoints.iter().take(12) {
                let name = vm
                    .snap
                    .items
                    .iter()
                    .find(|i| &i.outpoint == op)
                    .map(|i| i.name.as_str())
                    .unwrap_or(op.as_str());
                b.li(ul).text(name);
            }
        });
    let rec_id = builder
        .input(panel)
        .class("field-input")
        .attr("type", "text")
        .attr("placeholder", "Recipient $handle or identity key")
        .attr("aria-label", "Collectable recipient")
        .input_value(st.send_recipient.clone())
        .listener("input")
        .finish();
    actions.on_input(rec_id, InputField::CollectSendRecipient);
    if let Some(ref msg) = st.send_status {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:13px;opacity:0.85;")
            .text(msg.clone());
    }
    if st.send_reviewing {
        builder
            .div(panel)
            .inline_style("display:flex;gap:8px;")
            .children(|b, row| {
                let back_btn = b
                    .button(row)
                    .class("btn btn-ghost")
                    .clickable()
                    .text("Edit recipient")
                    .finish();
                actions.on_click(back_btn, TreeAction::BackFromSendCollectables);
                let confirm_btn = b
                    .button(row)
                    .class("btn btn-primary")
                    .clickable()
                    .text(if st.send_busy { "Sending…" } else { "Confirm item send" })
                    .finish();
                if !st.send_busy {
                    actions.on_click(
                        confirm_btn,
                        TreeAction::ConfirmSendCollectables(outpoints.to_vec()),
                    );
                }
            });
    } else {
        let btn = builder
            .button(panel)
            .class("btn btn-primary")
            .clickable()
            .text("Review item send")
            .finish();
        actions.on_click(btn, TreeAction::ReviewSendCollectables(outpoints.to_vec()));
    }
}

pub fn project_burn_collectables(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    outpoints: &[String],
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let st = vm.collectables;
    builder
        .h2(panel)
        .inline_style("margin:0;font-size:16px;")
        .text(if outpoints.len() == 1 {
            "Burn collectable".to_string()
        } else {
            format!("Burn {} collectables", outpoints.len())
        });
    builder
        .p(panel)
        .inline_style("margin:0;font-size:13px;opacity:0.85;")
        .text("Burning permanently destroys these items. Type BURN to confirm.");
    let conf_id = builder
        .input(panel)
        .class("field-input")
        .attr("type", "text")
        .attr("placeholder", "Type BURN")
        .attr("aria-label", "Confirm burn")
        .input_value(st.burn_confirm.clone())
        .listener("input")
        .finish();
    actions.on_input(conf_id, InputField::CollectBurnConfirm);
    if let Some(ref msg) = st.burn_status {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:13px;opacity:0.85;")
            .text(msg.clone());
    }
    let btn = builder
        .button(panel)
        .class("btn btn-primary")
        .clickable()
        .text("Confirm burn")
        .finish();
    actions.on_click(btn, TreeAction::ConfirmBurnCollectables(outpoints.to_vec()));
}

// ---------------------------------------------------------------------------
// Swaps (`Swap`, `SwapOffers`, `SwapDetail`)
// ---------------------------------------------------------------------------

pub fn project_swap_panel(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let draft = vm.swap;
    let recent_views = list_recent_swap_views(vm.services);
    builder
        .div(panel)
        .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
        .children(|b, head| {
            b.h2(head)
                .inline_style("margin:0;font-size:16px;")
                .text("Swap coins");
            b.div(head)
                .inline_style("display:flex;gap:6px;")
                .children(|b, btns| {
                    let refresh_btn = b
                        .button(btns)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Refresh")
                        .finish();
                    actions.on_click(refresh_btn, TreeAction::RefreshSwapStatus);
                    if vm.services.lab_enabled(LabFeature::P2pAtomicSwaps) {
                        let offers_btn = b
                            .button(btns)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Offers book")
                            .finish();
                        actions.on_click(offers_btn, TreeAction::OpenChild(NavChild::SwapOffers));
                    }
                });
        });

    if draft.reviewing {
        if let Some(route) = draft.ranked_routes.get(draft.picked) {
            let is_direct = route.kind() == "direct";
            builder
                .p(panel)
                .inline_style("margin:0;font-size:14px;font-weight:600;")
                .text(format!(
                    "Pay {} {} -> Receive {} {}",
                    units_to_decimal(draft.from, route.pay()),
                    draft.from.code(),
                    units_to_decimal(draft.to, route.receive()),
                    draft.to.code()
                ));
            builder
                .p(panel)
                .inline_style("margin:0;font-size:12px;opacity:0.85;")
                .text(if is_direct {
                    format!(
                        "Route: {} (Wallet to wallet HTLC · 0.33% success-only fee · locks {}h/{}h, maker funds within {}h)",
                        route.label(),
                        TAKER_LOCK_S / 3600,
                        MAKER_LOCK_S / 3600,
                        MAKER_FUND_WITHIN_S / 3600
                    )
                } else {
                    "Route: Exolix fixed-rate (custodial while swapping; refunds this wallet on failure).".into()
                });
            if let RankedSwapRoute::Direct { offer, .. } = route {
                let maker_rec = draft.maker_records.get(&offer.offer.maker.to_ascii_lowercase());
                builder
                    .p(panel)
                    .inline_style("margin:0;font-size:12px;opacity:0.88;")
                    .text(crate::swap_service::format_maker_track_detail(maker_rec));
            }
            if let Some(ref msg) = draft.status {
                builder
                    .p(panel)
                    .inline_style("margin:0;font-size:13px;opacity:0.85;")
                    .text(msg.clone());
            }
            builder
                .div(panel)
                .inline_style("display:flex;gap:8px;")
                .children(|b, row| {
                    let back_btn = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_btn, TreeAction::BackFromSwapReview);
                    let confirm_btn = b
                        .button(row)
                        .class("btn btn-primary")
                        .clickable()
                        .text(if draft.executing { "Swapping…" } else { "Confirm swap" })
                        .finish();
                    if !draft.executing {
                        actions.on_click(confirm_btn, TreeAction::ConfirmSwap);
                    }
                });
            return;
        }
    }

    builder
        .div(panel)
        .inline_style("display:flex;align-items:center;gap:6px;flex-wrap:wrap;")
        .children(|b, row| {
            b.span(row)
                .inline_style("font-size:12px;opacity:0.75;")
                .text("From:");
            for coin in MarketCoin::ALL {
                let sel = draft.from == coin;
                let id = b
                    .button(row)
                    .class(if sel { "btn btn-primary" } else { "btn btn-ghost" })
                    .clickable()
                    .text(coin.sym())
                    .finish();
                actions.on_click(id, TreeAction::SetSwapFrom(coin));
            }
            let flip_id = b
                .button(row)
                .class("btn btn-ghost")
                .clickable()
                .text("Flip pair")
                .finish();
            actions.on_click(flip_id, TreeAction::FlipSwapPair);
        });

    builder
        .div(panel)
        .inline_style("display:flex;align-items:center;gap:6px;flex-wrap:wrap;")
        .children(|b, row| {
            b.span(row)
                .inline_style("font-size:12px;opacity:0.75;")
                .text("To:");
            for coin in MarketCoin::ALL {
                if coin == draft.from {
                    continue;
                }
                let sel = draft.to == coin;
                let id = b
                    .button(row)
                    .class(if sel { "btn btn-primary" } else { "btn btn-ghost" })
                    .clickable()
                    .text(coin.sym())
                    .finish();
                actions.on_click(id, TreeAction::SetSwapTo(coin));
            }
        });

    let amt_id = builder
        .input(panel)
        .class("field-input")
        .attr("type", "text")
        .attr("placeholder", "Amount to swap")
        .attr("aria-label", "Swap amount")
        .input_value(draft.amount.clone())
        .listener("input")
        .finish();
    actions.on_input(amt_id, InputField::SwapAmount);

    if let Some(picked) = draft.ranked_routes.get(draft.picked) {
        let fee_note = match picked {
            RankedSwapRoute::Direct { fee, .. } => {
                if *fee == 0 {
                    "Direct fee: 0 (below floor)".to_string()
                } else {
                    let fee_coin = if fee_leg_of(draft.to, draft.from) == SwapLegId::Taker {
                        draft.from
                    } else {
                        draft.to
                    };
                    format!(
                        "Direct fee: {} {}",
                        units_to_decimal(fee_coin, *fee),
                        fee_coin.code()
                    )
                }
            }
            RankedSwapRoute::Exolix { .. } => "Exolix fixed rate (0 HandCash fee)".to_string(),
        };
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.8;")
            .text(format!(
                "Pair: {} -> {} · {fee_note}",
                draft.from.sym(),
                draft.to.sym()
            ));
    } else if let Some(units) = decimal_to_units(draft.from, &draft.amount).filter(|&u| u > 0) {
        let fee_note = if fee_leg_of(draft.to, draft.from) == SwapLegId::Taker {
            match swap_fee(draft.to, draft.from, units, 0) {
                Some(f) => format!(
                    "Est. direct fee: {} {}",
                    units_to_decimal(draft.from, f.amount),
                    draft.from.code()
                ),
                None => "Est. direct fee: 0 (below floor)".to_string(),
            }
        } else {
            "Direct fee: 0.33% on payout leg (0 on custodial)".to_string()
        };
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.8;")
            .text(format!(
                "Pair: {} -> {} · {fee_note}",
                draft.from.sym(),
                draft.to.sym()
            ));
    }

    if !draft.ranked_routes.is_empty() {
        builder
            .div(panel)
            .inline_style("display:flex;flex-direction:column;gap:4px;")
            .children(|b, list| {
                for (idx, r) in draft.ranked_routes.iter().enumerate() {
                    let sel = idx == draft.picked;
                    let label = format!(
                        "{} · {} {} ({})",
                        r.label(),
                        units_to_decimal(draft.to, r.receive()),
                        draft.to.code(),
                        if r.kind() == "direct" { "P2P HTLC" } else { "Exolix fixed" }
                    );
                    let btn = b
                        .button(list)
                        .class(if sel { "btn btn-primary" } else { "btn btn-ghost" })
                        .clickable()
                        .text(label)
                        .finish();
                    actions.on_click(btn, TreeAction::PickSwapRoute(idx));
                }
            });
    }

    if let Some(ref msg) = draft.status {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:13px;opacity:0.85;")
            .text(msg.clone());
    }

    builder
        .div(panel)
        .inline_style("display:flex;gap:8px;flex-wrap:wrap;")
        .children(|b, row| {
            let quote_btn = b
                .button(row)
                .class(if draft.ranked_routes.is_empty() { "btn btn-primary" } else { "btn btn-ghost" })
                .clickable()
                .text(if draft.quoting { "Finding best price…" } else { "Get price" })
                .finish();
            if !draft.quoting {
                actions.on_click(quote_btn, TreeAction::GetSwapQuote);
            }
            if !draft.ranked_routes.is_empty() {
                let review_btn = b
                    .button(row)
                    .class("btn btn-primary")
                    .clickable()
                    .text("Review swap")
                    .finish();
                actions.on_click(review_btn, TreeAction::ReviewSwap);
            }
        });

    if vm.services.lab_enabled(LabFeature::P2pAtomicSwaps) {
    if let Some(ref od) = draft.no_route_draft {
        let allow_parts = od.min_want < od.want;
        let can_split = od.part_want < od.want;
        builder
            .p(panel)
            .inline_style("margin:4px 0 0;font-size:12px;opacity:0.85;")
            .text(format!(
                "No instant route: publish standing offer {} {} -> {} {} (24h, {}).",
                units_to_decimal(draft.from, od.pay),
                draft.from.code(),
                units_to_decimal(draft.to, od.want),
                draft.to.code(),
                if allow_parts { "partial fills on" } else { "whole only" }
            ));
        builder
            .div(panel)
            .inline_style("display:flex;gap:8px;")
            .children(|b, row| {
                if can_split {
                    let parts_btn = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text(if allow_parts { "Whole only" } else { "Allow partial fills" })
                        .finish();
                    actions.on_click(parts_btn, TreeAction::ToggleOfferParts);
                }
                let pub_btn = b
                    .button(row)
                    .class("btn btn-primary")
                    .clickable()
                    .text(if draft.publishing_offer { "Publishing…" } else { "Publish offer" })
                    .finish();
                if !draft.publishing_offer {
                    actions.on_click(pub_btn, TreeAction::PublishSwapOffer);
                }
            });
    }
    }

    builder
        .h3(panel)
        .inline_style("margin:8px 0 0;font-size:14px;")
        .text(format!("Recent swaps ({})", recent_views.len()));
    if recent_views.is_empty() {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.7;")
            .text("No swaps yet.");
    } else {
        for rec in recent_views.iter().take(12) {
            let label = format!(
                "{} · {} ({})",
                rec.title,
                rec.status,
                if rec.route == "direct" { "P2P" } else { "Exolix" }
            );
            let row_id = builder
                .button(panel)
                .class("btn btn-ghost")
                .clickable()
                .text(label)
                .finish();
            actions.on_click(
                row_id,
                TreeAction::OpenChild(NavChild::SwapDetail(rec.id.clone())),
            );
        }
    }
}

pub fn project_swap_offers(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let draft = vm.swap;
    let self_ik = vm.profile.identity_key.to_ascii_lowercase();
    builder
        .div(panel)
        .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
        .children(|b, head| {
            b.h2(head)
                .inline_style("margin:0;font-size:16px;")
                .text("Swap offers book");
            b.div(head)
                .inline_style("display:flex;gap:6px;")
                .children(|b, btns| {
                    let refresh_btn = b
                        .button(btns)
                        .class("btn btn-ghost")
                        .clickable()
                        .text(if draft.offers_loading { "Loading…" } else { "Refresh" })
                        .finish();
                    if !draft.offers_loading {
                        actions.on_click(refresh_btn, TreeAction::LoadSwapOffers);
                    }
                    let back_swap = b
                        .button(btns)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back to Swap")
                        .finish();
                    actions.on_click(back_swap, TreeAction::OpenChild(NavChild::Swap));
                });
        });

    if let Some(ref err) = draft.offers_error {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.85;")
            .text(err.clone());
    }
    if let Some(ref msg) = draft.status {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.85;")
            .text(msg.clone());
    }

    if let Some(ref nonce) = draft.reviewing_offer_nonce {
        if let Some(offer) = draft.live_offers.iter().find(|o| &o.offer.nonce == nonce) {
            let from_c = parse_swap_asset(&offer.offer.get).unwrap_or(MarketCoin::Bsv);
            let to_c = parse_swap_asset(&offer.offer.give).unwrap_or(MarketCoin::Ltc);
            let filled = draft.offers_filled.get(nonce).copied().unwrap_or(0);
            let (min_g, room) = offer_room(&offer.offer, filled).unwrap_or((0, 0));
            let partial = fills_in_parts(&offer.offer);
            let lock = if partial {
                decimal_to_units(from_c, draft.take_offer_amount.trim()).unwrap_or(room)
            } else {
                room
            };
            let gross = fill_offer(&offer.offer, lock, filled);
            let fee = gross.and_then(|g| swap_fee(to_c, from_c, lock, g));
            let (pays, net_recv, fee_amt) = gross
                .map(|g| taker_totals(lock, g, fee))
                .unwrap_or((lock, 0, 0));
            let claim_cost = direct_claim_cost(to_c);
            let too_small = gross.is_some() && net_recv <= claim_cost;
            let can_confirm = !draft.taking_offer && gross.is_some() && !too_small;
            builder
                .p(panel)
                .inline_style("margin:4px 0;font-size:14px;font-weight:600;")
                .text(if gross.is_some() {
                    format!(
                        "Take offer: {} {} -> {} {}",
                        units_to_decimal(from_c, pays),
                        from_c.code(),
                        units_to_decimal(to_c, net_recv),
                        to_c.code()
                    )
                } else {
                    format!(
                        "Enter an amount between {} and {} {}",
                        units_to_decimal(from_c, min_g),
                        units_to_decimal(from_c, room),
                        from_c.code()
                    )
                });
            if too_small {
                builder
                    .p(panel)
                    .inline_style("margin:0;font-size:12px;opacity:0.9;")
                    .text(format!(
                        "Too small — net receive must exceed {} {} claim cost.",
                        units_to_decimal(to_c, claim_cost),
                        to_c.code()
                    ));
            }
            if partial {
                builder
                    .p(panel)
                    .inline_style("margin:0;font-size:12px;opacity:0.8;")
                    .text(format!(
                        "Partial fill allowed ({} to {} {})",
                        units_to_decimal(from_c, min_g),
                        units_to_decimal(from_c, room),
                        from_c.code()
                    ));
                let take_amt_id = builder
                    .input(panel)
                    .class("field-input")
                    .attr("type", "text")
                    .attr("placeholder", format!("Amount ({})", from_c.code()))
                    .attr("aria-label", "Offer take amount")
                    .input_value(draft.take_offer_amount.clone())
                    .listener("input")
                    .finish();
                actions.on_input(take_amt_id, InputField::SwapTakeAmount);
            }
            if fee_amt > 0 {
                let fee_coin = if fee_leg_of(to_c, from_c) == SwapLegId::Taker { from_c } else { to_c };
                builder
                    .p(panel)
                    .inline_style("margin:0;font-size:12px;opacity:0.8;")
                    .text(format!(
                        "Success-only direct fee: {} {}",
                        units_to_decimal(fee_coin, fee_amt),
                        fee_coin.code()
                    ));
            }
            builder
                .p(panel)
                .inline_style("margin:0;font-size:12px;opacity:0.88;")
                .text(crate::swap_service::format_maker_track_detail(
                    draft.maker_records.get(&offer.offer.maker.to_ascii_lowercase()),
                ));
            builder
                .p(panel)
                .inline_style("margin:0;font-size:12px;opacity:0.8;")
                .text("Both sides lock on their own chains (HTLC) — nobody holds your coins.");
            builder
                .div(panel)
                .inline_style("display:flex;gap:8px;")
                .children(|b, row| {
                    let back = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back, TreeAction::CancelPeerOfferReview);
                    let mut confirm_b = b
                        .button(row)
                        .class(if can_confirm || draft.taking_offer { "btn btn-primary" } else { "btn btn-ghost" })
                        .text(if draft.taking_offer { "Taking…" } else if too_small { "Too small" } else { "Confirm take" });
                    if can_confirm {
                        confirm_b = confirm_b.clickable();
                    } else {
                        confirm_b = confirm_b.attr("disabled", "disabled");
                    }
                    let confirm = confirm_b.finish();
                    if can_confirm {
                        actions.on_click(confirm, TreeAction::ConfirmTakePeerOffer(nonce.clone()));
                    }
                });
            return;
        }
    }

    if draft.live_offers.is_empty() {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:13px;opacity:0.8;")
            .text(if draft.offers_loading {
                "Loading verified offers from BRC-CLOUD…"
            } else {
                "No open peer offers right now. Click Refresh to check again."
            });
    } else {
        for offer in &draft.live_offers {
            let from_c = parse_swap_asset(&offer.offer.get).unwrap_or(MarketCoin::Bsv);
            let to_c = parse_swap_asset(&offer.offer.give).unwrap_or(MarketCoin::Ltc);
            let filled = draft.offers_filled.get(&offer.offer.nonce).copied().unwrap_or(0);
            let max_g = offer.offer.max_get.parse::<u128>().unwrap_or(0);
            let pay = max_g.saturating_sub(filled);
            let gross = fill_offer(&offer.offer, pay, filled);
            let fee = gross.and_then(|g| swap_fee(to_c, from_c, pay, g));
            let (_, net_recv, _) = gross
                .map(|g| taker_totals(pay, g, fee))
                .unwrap_or((pay, 0, 0));
            let recv = gross.unwrap_or(0);
            let is_own = offer.offer.maker.eq_ignore_ascii_case(&self_ik);
            let too_small = !is_own && net_recv <= direct_claim_cost(to_c);
            let track_note = if is_own {
                "Your offer (Cancel)".to_string()
            } else if too_small {
                "Too small".to_string()
            } else {
                let compact = crate::swap_service::format_maker_track_compact(
                    draft.maker_records.get(&offer.offer.maker.to_ascii_lowercase()),
                );
                format!("{compact} · Take offer")
            };
            let label = format!(
                "{} {} -> {} {} · {}",
                units_to_decimal(from_c, pay),
                from_c.code(),
                units_to_decimal(to_c, recv),
                to_c.code(),
                track_note
            );
            let mut row_b = builder
                .button(panel)
                .class(if is_own || too_small { "btn btn-ghost" } else { "btn btn-primary" })
                .text(label);
            if too_small {
                row_b = row_b.attr("disabled", "disabled");
            } else {
                row_b = row_b.clickable();
            }
            let row = row_b.finish();
            if is_own {
                if !draft.cancelling_offer {
                    actions.on_click(row, TreeAction::CancelOwnSwapOffer(offer.offer.nonce.clone()));
                }
            } else if !too_small {
                actions.on_click(row, TreeAction::ReviewPeerOffer(offer.offer.nonce.clone()));
            }
        }
    }
}

pub fn project_swap_detail(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    swap_id: &str,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let view = find_swap_view(vm.services, swap_id);
    builder
        .div(panel)
        .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
        .children(|b, head| {
            b.h2(head)
                .inline_style("margin:0;font-size:16px;")
                .text("Swap details");
            b.div(head)
                .inline_style("display:flex;gap:6px;")
                .children(|b, btns| {
                    let refresh_btn = b
                        .button(btns)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Refresh status")
                        .finish();
                    actions.on_click(refresh_btn, TreeAction::RefreshSwapStatus);
                    let again_btn = b
                        .button(btns)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back to Swap")
                        .finish();
                    actions.on_click(again_btn, TreeAction::OpenChild(NavChild::Swap));
                });
        });
    if let Some(v) = view {
        builder.p(panel).text(format!("ID: {}", v.id));
        builder.p(panel).text(format!("{}", v.title));
        builder.p(panel).text(format!(
            "Route: {}",
            if v.route == "direct" { "Wallet to wallet (HTLC)" } else { "Exolix" }
        ));
        builder.p(panel).text(format!("Status: {} ({})", v.status, v.tone));
        if let Some((coin, have, need)) = v.confirming {
            builder.p(panel).text(format!("Confirmations: {have}/{need} on {}", coin.code()));
        }
        if let Some(ref dep) = v.deposit_address {
            builder.p(panel).text(format!("Deposit address: {dep}"));
        }
        if let Some(ref pay_addr) = v.payout_address {
            builder.p(panel).text(format!("Payout address: {pay_addr}"));
        }
        for leg in &v.legs {
            builder.p(panel).text(format!("{} ({}): {}", leg.label, leg.asset.code(), leg.txid));
        }
    } else {
        builder.p(panel).text("Swap record not found.");
    }
}

// ---------------------------------------------------------------------------
// P2P Messages
// ---------------------------------------------------------------------------

pub fn project_messages_panel(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    initial_peer: Option<&str>,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let friends = vm.services.list_friends();
    let active_id = vm
        .messages
        .active_peer_id
        .as_deref()
        .or(initial_peer)
        .or_else(|| friends.first().map(|f| f.id.as_str()));

    builder
        .h2(panel)
        .inline_style("margin:0;font-size:16px;")
        .text("P2P Messages");

    if friends.is_empty() {
        builder
            .p(panel)
            .inline_style("opacity:0.75;font-size:13px;")
            .text("Add a friend to start encrypted BRC-33 peer messaging.");
        return;
    }

    builder
        .div(panel)
        .inline_style("display:flex;gap:12px;flex:1;min-height:0;")
        .children(|b, split| {
            b.div(split)
                .inline_style("width:180px;display:flex;flex-direction:column;gap:4px;")
                .children(|b, sidebar| {
                    for f in &friends {
                        let is_sel = active_id == Some(f.id.as_str());
                        let id = b
                            .button(sidebar)
                            .class(if is_sel { "btn btn-primary" } else { "btn btn-ghost" })
                            .clickable()
                            .text(f.label.clone())
                            .finish();
                        actions.on_click(id, TreeAction::SelectChatPeer(f.id.clone()));
                    }
                });

            b.div(split)
                .inline_style("flex:1;display:flex;flex-direction:column;gap:8px;min-width:0;")
                .children(|b, thread| {
                    b.div(thread)
                        .inline_style("display:flex;gap:6px;")
                        .children(|b, tabs| {
                            for (tab, lbl) in [
                                (MessagesTab::Messages, "Messages"),
                                (MessagesTab::Files, "Files"),
                                (MessagesTab::Payments, "Payments"),
                            ] {
                                let sel = vm.messages.tab == tab;
                                let id = b
                                    .button(tabs)
                                    .class(if sel { "btn btn-primary" } else { "btn btn-ghost" })
                                    .clickable()
                                    .text(lbl)
                                    .finish();
                                actions.on_click(id, TreeAction::SetMessagesTab(tab));
                            }
                        });

                    if let Some(peer_id) = active_id {
                        let msgs = vm.services.list_chat_messages(peer_id);
                        let visible: Vec<_> = msgs
                            .iter()
                            .filter(|m| match vm.messages.tab {
                                MessagesTab::Messages => true,
                                MessagesTab::Files => m.attachment.is_some(),
                                MessagesTab::Payments => parse_chat_command(&m.text).is_some(),
                            })
                            .collect();
                        if visible.is_empty() {
                            b.p(thread)
                                .inline_style("opacity:0.75;font-size:13px;")
                                .text("No messages in this view yet.");
                        } else {
                            b.ul(thread)
                                .inline_style("margin:0;padding-left:16px;display:flex;flex-direction:column;gap:4px;")
                                .children(|b, ul| {
                                    for m in visible.iter().rev().take(25).rev() {
                                        let dir = if m.direction == "out" { "You" } else { "Peer" };
                                        b.li(ul).text(format!("{dir}: {}", m.text));
                                    }
                                });
                        }

                        b.div(thread)
                            .inline_style("display:flex;flex-direction:row;align-items:center;gap:8px;width:100%;min-width:0;box-sizing:border-box;")
                            .children(|b, composer| {
                                let input_id = b
                                    .input(composer)
                                    .class("field-input")
                                    .inline_style("flex:1 1 0;min-width:0;max-width:100%;box-sizing:border-box;")
                                    .attr("type", "text")
                                    .attr("placeholder", "Write a message or /pay <sats>…")
                                    .attr("aria-label", "Message text")
                                    .input_value(vm.messages.draft.clone())
                                    .listener("input")
                                    .finish();
                                actions.on_input(input_id, InputField::ChatDraft);

                                let send_id = b
                                    .button(composer)
                                    .class("btn btn-primary")
                                    .inline_style("flex-shrink:0;")
                                    .clickable()
                                    .text("Send message")
                                    .finish();
                                actions.on_click(send_id, TreeAction::SendChatMessage(peer_id.to_string()));
                            });

                        if let Some(ref msg) = vm.messages.status {
                            b.p(thread)
                                .inline_style("margin:0;font-size:12px;opacity:0.8;")
                                .text(msg.clone());
                        }
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Legacy Import (`SettingSubpage::Import`)
// ---------------------------------------------------------------------------

pub fn project_legacy_import_panel(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let st = vm.legacy_import;

    if let Some(ref browse_id) = st.browsing_source_id {
        let Some(src) = get_source_for_active(vm.services, browse_id) else {
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Imported items");
            builder
                .p(panel)
                .inline_style("margin:0;font-size:13px;opacity:0.8;")
                .text("Imported source not found.");
            let back_id = builder
                .button(panel)
                .class("btn btn-ghost")
                .clickable()
                .text("Back")
                .finish();
            actions.on_click(back_id, TreeAction::CloseLegacyItemBrowser);
            return;
        };

        let (_, total) = src.browser_items_page(&st.item_search, 0, 0);
        let page_count = total.max(1).div_ceil(NATIVE_IMPORT_PAGE_SIZE);
        let page = st.item_page.min(page_count.saturating_sub(1));
        let start = page.saturating_mul(NATIVE_IMPORT_PAGE_SIZE);
        let (visible, _) =
            src.browser_items_page(&st.item_search, start, NATIVE_IMPORT_PAGE_SIZE);
        let end = (start + visible.len()).min(total);
        let page_outpoints: Vec<String> = visible.iter().map(|it| it.outpoint.clone()).collect();
        let selected_count = st.selected_items.len();
        let count_label = if total > MAX_ITEMS_PER_SWEEP_TX {
            format!("{total} items · {MAX_ITEMS_PER_SWEEP_TX}/tx")
        } else {
            format!("{total} items")
        };

        builder
            .div(panel)
            .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
            .children(|b, head| {
                b.div(head)
                    .inline_style("display:flex;flex-direction:column;gap:2px;")
                    .children(|b, col| {
                        b.h2(col)
                            .inline_style("margin:0;font-size:16px;")
                            .text(src.label.clone());
                        b.span(col)
                            .inline_style("font-size:12px;opacity:0.75;")
                            .text(count_label.clone());
                    });
                let back_id = b
                    .button(head)
                    .class("btn btn-ghost")
                    .clickable()
                    .text("Back")
                    .finish();
                actions.on_click(back_id, TreeAction::CloseLegacyItemBrowser);
            });

        let search_id = builder
            .input(panel)
            .class("field-input")
            .attr("type", "text")
            .attr("placeholder", "Search by outpoint or address")
            .attr("aria-label", "Search imported items")
            .input_value(st.item_search.clone())
            .listener("input")
            .finish();
        actions.on_input(search_id, InputField::ImportItemSearch);

        let live_job = vm
            .snap
            .migration_jobs
            .iter()
            .find(|j| j.source_id == src.id);
        let job_running = live_job
            .is_some_and(|j| j.phase == "running" || j.phase == "waiting");

        if let Some(job) = live_job {
            let pct = job.percent.unwrap_or_else(|| {
                if job.total_items > 0 {
                    ((job.swept_items.min(job.total_items) * 100) / job.total_items) as u8
                } else {
                    0
                }
            });
            builder
                .div(panel)
                .inline_style("display:flex;flex-direction:column;gap:4px;")
                .children(|b, box_el| {
                    b.p(box_el)
                        .inline_style("margin:0;font-size:13px;opacity:0.9;")
                        .text(format!("{} ({pct}%)", job.detail));
                    b.div(box_el)
                        .class("history-progress-track")
                        .inline_style("width:100%;height:6px;border-radius:999px;background:var(--hc-surface-3, #23232c);overflow:hidden;")
                        .children(|b, track| {
                            b.div(track)
                                .class("history-progress-range")
                                .inline_style(format!("height:100%;border-radius:999px;background:var(--hc-accent, #38cb7c);width:{pct}%;"));
                        });
                });
        }
        if let Some(ref msg) = st.status {
            builder
                .p(panel)
                .inline_style("margin:0;font-size:13px;opacity:0.85;")
                .text(msg.clone());
        }

        if let Some((ref confirm_sid, ref confirm_ops, confirm_sats)) = st.pending_fee_confirm {
            if confirm_sid == &src.id {
                builder
                    .div(panel)
                    .inline_style("display:flex;flex-direction:column;gap:8px;padding:10px 12px;border-radius:10px;border:1px solid var(--hc-warn, #e5a93b);background:rgba(229,169,59,0.1);")
                    .children(|b, box_el| {
                        b.p(box_el)
                            .inline_style("margin:0;font-size:13px;font-weight:600;")
                            .text(format!("Pay ~{confirm_sats} sats from your main wallet?"));
                        b.p(box_el)
                            .inline_style("margin:0;font-size:12px;opacity:0.85;")
                            .text(format!(
                                "This legacy wallet does not have enough BSV to cover network fees for {} item(s). Confirm to send up to {confirm_sats} sats from your main wallet to fund the sweep.",
                                confirm_ops.len()
                            ));
                        b.div(box_el)
                            .inline_style("display:flex;gap:8px;flex-wrap:wrap;")
                            .children(|b, row| {
                                let ok_id = b
                                    .button(row)
                                    .class("btn btn-primary")
                                    .clickable()
                                    .text("Pay fee & import")
                                    .finish();
                                actions.on_click(ok_id, TreeAction::ConfirmLegacyFeeFunding);
                                let cancel_id = b
                                    .button(row)
                                    .class("btn btn-ghost")
                                    .clickable()
                                    .text("Cancel")
                                    .finish();
                                actions.on_click(cancel_id, TreeAction::CancelLegacyFeeFunding);
                            });
                    });
            }
        }

        builder
            .div(panel)
            .inline_style("display:flex;align-items:center;gap:6px;flex-wrap:wrap;")
            .children(|b, bar| {
                if !visible.is_empty() {
                    let sp_id = b
                        .button(bar)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Select page")
                        .finish();
                    actions.on_click(sp_id, TreeAction::SelectLegacyItemsPage(page_outpoints));

                    let sa_id = b
                        .button(bar)
                        .class("btn btn-ghost")
                        .clickable()
                        .text(format!("Select all ({total})"))
                        .finish();
                    actions.on_click(sa_id, TreeAction::SelectAllLegacyItems(src.id.clone()));
                }
                if selected_count > 0 {
                    let clr_id = b
                        .button(bar)
                        .class("btn btn-ghost")
                        .clickable()
                        .text(format!("Clear ({selected_count})"))
                        .finish();
                    actions.on_click(clr_id, TreeAction::ClearLegacyItemSelection);
                }
                let import_label = if selected_count > 0 {
                    format!("Import selected ({selected_count})")
                } else {
                    "Import selected".to_string()
                };
                let can_import = selected_count > 0 && !st.busy && !job_running;
                let mut imp_btn = b
                    .button(bar)
                    .class(if can_import { "btn btn-primary" } else { "btn btn-ghost" })
                    .text(import_label);
                if can_import {
                    imp_btn = imp_btn.clickable();
                }
                let imp_id = imp_btn.finish();
                if can_import {
                    actions.on_click(imp_id, TreeAction::ImportSelectedLegacyItems(src.id.clone()));
                }
                if job_running {
                    let pause_id = b
                        .button(bar)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Pause")
                        .finish();
                    actions.on_click(pause_id, TreeAction::PauseLegacyItemSweep(src.id.clone()));
                } else if live_job.is_some() {
                    let dismiss_id = b
                        .button(bar)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Dismiss")
                        .finish();
                    actions.on_click(
                        dismiss_id,
                        TreeAction::DismissLegacyMigrationJob(src.id.clone()),
                    );
                }
            });

        if visible.is_empty() {
            builder
                .p(panel)
                .inline_style("margin:4px 0 0;font-size:13px;opacity:0.75;")
                .text(if st.item_search.trim().is_empty() {
                    "No items left."
                } else {
                    "No items match that search."
                });
        } else {
            builder
                .div(panel)
                .inline_style("display:flex;flex-direction:column;gap:4px;")
                .children(|b, list| {
                    for item in visible {
                        let op = item.outpoint.clone();
                        let is_sel = st.selected_items.contains(&op);
                        let row_label = format!(
                            "{} {} · {}",
                            if is_sel { "[x]" } else { "[ ]" },
                            item.name,
                            item.shelf_label
                        );
                        let row_id = b
                            .button(list)
                            .class(if is_sel { "btn btn-primary" } else { "btn btn-ghost" })
                            .attr("data-selected", if is_sel { "true" } else { "false" })
                            .inline_style("justify-content:flex-start;text-align:left;width:100%;")
                            .clickable()
                            .text(row_label)
                            .finish();
                        actions.on_click(row_id, TreeAction::ToggleLegacyItem(op));
                    }
                });
            if page_count > 1 {
                let page_label = format!(
                    "Page {} of {} ({}–{} of {total})",
                    page + 1,
                    page_count,
                    start + 1,
                    end
                );
                builder
                    .div(panel)
                    .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;margin-top:6px;")
                    .children(|b, pager| {
                        let mut prev_btn = b.button(pager).class("btn btn-ghost").text("Previous");
                        if page > 0 {
                            prev_btn = prev_btn.clickable();
                        }
                        let prev_id = prev_btn.finish();
                        if page > 0 {
                            actions.on_click(
                                prev_id,
                                TreeAction::SetLegacyItemPage(page.saturating_sub(1)),
                            );
                        }
                        b.span(pager)
                            .inline_style("font-size:12px;opacity:0.75;")
                            .text(page_label);
                        let mut next_btn = b.button(pager).class("btn btn-ghost").text("Next");
                        if page + 1 < page_count {
                            next_btn = next_btn.clickable();
                        }
                        let next_id = next_btn.finish();
                        if page + 1 < page_count {
                            actions.on_click(next_id, TreeAction::SetLegacyItemPage(page + 1));
                        }
                    });
            }
        }
        return;
    }

    let sources = list_sources_for_active(vm.services);

    builder
        .h2(panel)
        .inline_style("margin:0;font-size:16px;")
        .text("Import legacy wallet");
    builder
        .div(panel)
        .inline_style("display:flex;gap:6px;flex-wrap:wrap;")
        .children(|b, row| {
            for &kind in ImportSourceKind::ALL {
                let sel = st.kind == kind;
                let id = b
                    .button(row)
                    .class(if sel { "btn btn-primary" } else { "btn btn-ghost" })
                    .clickable()
                    .text(kind.label())
                    .finish();
                actions.on_click(id, TreeAction::SetImportKind(kind));
            }
        });
    builder
        .p(panel)
        .inline_style("margin:0;font-size:12px;opacity:0.75;")
        .text(st.kind.hint());

    let primary_placeholder = match st.kind {
        ImportSourceKind::HandCash => "First HandCash xprv key (or paste both)",
        ImportSourceKind::HandCashSsss => "12-word legacy HandCash phrase (or 32-char hex share)",
        ImportSourceKind::Twetch => "12-word Twetch recovery phrase",
        ImportSourceKind::Yours => "Yours backup JSON",
        ImportSourceKind::Phrase => "12 or 24-word recovery phrase",
        ImportSourceKind::Wif => "One or more WIF private keys",
    };
    let p_id = builder
        .input(panel)
        .class("field-input")
        .attr("type", "password")
        .attr("placeholder", primary_placeholder)
        .attr("aria-label", "Import secret")
        .input_value(st.primary.clone())
        .listener("input")
        .finish();
    actions.on_input(p_id, InputField::ImportPrimary);

    if matches!(st.kind, ImportSourceKind::HandCash | ImportSourceKind::HandCashSsss) {
        let secondary_placeholder = if st.kind == ImportSourceKind::HandCashSsss {
            "Extra cloud share from support (12 words or 32-char hex)"
        } else {
            "Second HandCash xprv key"
        };
        let s_id = builder
            .input(panel)
            .class("field-input")
            .attr("type", "password")
            .attr("placeholder", secondary_placeholder)
            .attr("aria-label", "Import second key")
            .input_value(st.secondary.clone())
            .listener("input")
            .finish();
        actions.on_input(s_id, InputField::ImportSecondary);
    }

    let lbl_id = builder
        .input(panel)
        .class("field-input")
        .attr("type", "text")
        .attr("placeholder", "Optional label")
        .attr("aria-label", "Import label")
        .input_value(st.label.clone())
        .listener("input")
        .finish();
    actions.on_input(lbl_id, InputField::ImportLabel);

    if let Some(ref msg) = st.status {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:13px;opacity:0.85;")
            .text(msg.clone());
    }

    builder
        .div(panel)
        .inline_style("display:flex;align-items:center;gap:8px;flex-wrap:wrap;")
        .children(|b, row| {
            let submit_id = b
                .button(row)
                .class("btn btn-primary")
                .clickable()
                .text("Import source")
                .finish();
            actions.on_click(submit_id, TreeAction::SubmitLegacyImport);

            if crate::platform::IS_DESKTOP {
                let login_id = b
                    .button(row)
                    .class("btn btn-ghost")
                    .clickable()
                    .text("Sign in to handcash.io")
                    .finish();
                actions.on_click(login_id, TreeAction::OpenLegacyMigrateLogin);
            }
        });

    if let Some((ref _confirm_sid, ref confirm_label, confirm_sats)) = st.pending_coin_sweep_confirm {
        builder
            .div(panel)
            .attr("data-aeon-part", "coin-sweep-confirm")
            .inline_style("display:flex;flex-direction:column;gap:8px;padding:10px 12px;border-radius:10px;border:1px solid var(--hc-accent, #38cb7c);background:rgba(56,203,124,0.08);")
            .children(|b, box_el| {
                b.p(box_el)
                    .inline_style("margin:0;font-size:13px;font-weight:600;")
                    .text(format!("Import {confirm_sats} sats from '{confirm_label}'?"));
                b.p(box_el)
                    .inline_style("margin:0;font-size:12px;opacity:0.85;")
                    .text("Sweeps all spendable BSV from this legacy wallet into your active HandCash Desktop wallet.");
                b.div(box_el)
                    .inline_style("display:flex;gap:8px;flex-wrap:wrap;")
                    .children(|b, row| {
                        let mut ok_btn = b
                            .button(row)
                            .class("btn btn-primary")
                            .text(if st.busy { "Sweeping…" } else { "Confirm import" });
                        if !st.busy {
                            ok_btn = ok_btn.clickable();
                        }
                        let ok_id = ok_btn.finish();
                        if !st.busy {
                            actions.on_click(ok_id, TreeAction::ConfirmLegacyCoinSweep);
                        }
                        let cancel_id = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Cancel")
                            .finish();
                        actions.on_click(cancel_id, TreeAction::CancelLegacyCoinSweep);
                    });
            });
    }

    builder
        .h3(panel)
        .inline_style("margin:8px 0 0;font-size:14px;")
        .text(format!("Imported sources ({})", sources.len()));
    for src in sources {
        let cash_sats = src.cash_sats();
        let item_count = src.item_count();
        let scan_label = if st.busy {
            "Scanning..."
        } else if src.has_scan {
            "Rescan"
        } else {
            "Scan"
        };
        builder
            .div(panel)
            .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;")
            .children(|b, row| {
                b.span(row).text(format!(
                    "{} ({}) · {} sats · {} items",
                    src.label,
                    src.kind.label(),
                    cash_sats,
                    item_count
                ));
                b.div(row)
                    .inline_style("display:flex;align-items:center;gap:6px;flex-wrap:wrap;")
                    .children(|b, btns| {
                        if cash_sats > 0 {
                            let mut sweep_btn = b
                                .button(btns)
                                .class("btn btn-primary")
                                .text(if st.busy { "Sweeping…" } else { "Import coins" });
                            if !st.busy {
                                sweep_btn = sweep_btn.clickable();
                            }
                            let sweep_id = sweep_btn.finish();
                            if !st.busy {
                                actions.on_click(
                                    sweep_id,
                                    TreeAction::RequestLegacyCoinSweep(src.id.clone()),
                                );
                            }
                        }
                        if item_count > 0 {
                            let browse_id = b
                                .button(btns)
                                .class(if cash_sats > 0 { "btn btn-ghost" } else { "btn btn-primary" })
                                .clickable()
                                .text(format!("Browse items ({item_count})"))
                                .finish();
                            actions.on_click(
                                browse_id,
                                TreeAction::OpenLegacyItemBrowser(src.id.clone()),
                            );
                        }
                        let mut scan_btn = b
                            .button(btns)
                            .class(if !src.has_scan { "btn btn-primary" } else { "btn btn-ghost" })
                            .text(scan_label);
                        if !st.busy {
                            scan_btn = scan_btn.clickable();
                        }
                        let scan_id = scan_btn.finish();
                        if !st.busy {
                            actions.on_click(scan_id, TreeAction::ScanLegacySource(src.id.clone()));
                        }
                        let mut rm_btn = b.button(btns).class("btn btn-ghost").text("Remove");
                        if !st.busy {
                            rm_btn = rm_btn.clickable();
                        }
                        let rm_id = rm_btn.finish();
                        if !st.busy {
                            actions.on_click(rm_id, TreeAction::RemoveLegacySource(src.id.clone()));
                        }
                    });
            });
    }
}

// ---------------------------------------------------------------------------
// Devices (`SettingSubpage::DeviceHandoff`)
// ---------------------------------------------------------------------------

pub fn project_devices_panel(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let local_id = vm.services.get_or_create_device_id();
    let local_label = AppServices::local_device_label();
    let peers = vm.services.list_peer_devices();
    let pair_json = vm.services.build_local_pair_qr_json().unwrap_or_default();

    builder
        .h2(panel)
        .inline_style("margin:0;font-size:16px;")
        .text("Devices & pairing");
    builder
        .p(panel)
        .inline_style("margin:0;font-size:13px;")
        .text(format!("This device: {local_label} ({local_id})"));
    if !pair_json.is_empty() {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:11px;opacity:0.7;")
            .text(format!("Pair payload ready ({} bytes)", pair_json.len()));
    }

    let pair_in = builder
        .input(panel)
        .class("field-input")
        .attr("type", "text")
        .attr("placeholder", "Paste peer device QR JSON…")
        .attr("aria-label", "Peer pair JSON")
        .input_value(vm.devices.pair_input.clone())
        .listener("input")
        .finish();
    actions.on_input(pair_in, InputField::DevicePairJson);

    if let Some(ref msg) = vm.devices.status {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:13px;opacity:0.85;")
            .text(msg.clone());
    }

    let link_id = builder
        .button(panel)
        .class("btn btn-primary")
        .clickable()
        .text("Link device")
        .finish();
    actions.on_click(link_id, TreeAction::LinkPeerDevice);

    builder
        .h3(panel)
        .inline_style("margin:8px 0 0;font-size:14px;")
        .text(format!("Paired devices ({})", peers.len()));
    if peers.is_empty() {
        builder
            .p(panel)
            .inline_style("margin:0;font-size:12px;opacity:0.7;")
            .text("No paired devices yet.");
    } else {
        for peer in peers {
            builder
                .div(panel)
                .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
                .children(|b, row| {
                    b.span(row).text(format!(
                        "{} ({}) · {}",
                        peer.label,
                        peer.platform,
                        if peer.online { "online" } else { "offline" }
                    ));
                    let rm_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Unlink")
                        .finish();
                    actions.on_click(rm_id, TreeAction::RemovePeerDevice(peer.device_id));
                });
        }
    }
}

// ---------------------------------------------------------------------------
// Settings Main Menu & Subpages
// ---------------------------------------------------------------------------

pub fn project_settings_section(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let panel = builder
        .div(panel)
        .class("nav-child-body")
        .inline_style("flex:1 1 0;min-height:0;overflow-y:auto;overflow-x:hidden;display:flex;flex-direction:column;gap:8px;")
        .finish();
    builder
        .h2(panel)
        .inline_style("margin:0;font-size:16px;")
        .text("Settings");

    let cloud_history_backed_up = vm.services.is_history_backup_confirmed();
    let multi_device_synced = !vm.services.list_peer_devices().is_empty();
    let single_location_backup = !cloud_history_backed_up && !multi_device_synced;
    let keys_backup_deferred = vm.services.is_keys_backup_deferred();
    let keys_backup_missing = keys_backup_deferred || !vm.services.is_keys_backup_confirmed();
    const WARN_STYLE: &str = "display:flex;flex-direction:column;gap:8px;padding:12px 14px;border-radius:10px;border:1px solid rgba(239,68,68,0.65);background:rgba(239,68,68,0.14);color:var(--hc-text,#f5f5f7);width:100%;min-width:0;box-sizing:border-box;";

    if single_location_backup {
        builder
            .div(panel)
            .role("alert")
            .attr("data-aeon-part", "settings-warning-single-location")
            .inline_style(WARN_STYLE)
            .children(|b, alert| {
                b.p(alert)
                    .inline_style("margin:0;font-size:13px;line-height:1.4;color:#fca5a5;")
                    .text("Your funds and history are only backed up in a single location. Enable cloud backup or sync with another device.");
                b.div(alert)
                    .inline_style("display:flex;gap:8px;flex-wrap:wrap;")
                    .children(|b, row| {
                        let cloud_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Back up to cloud")
                            .finish();
                        actions.on_click(
                            cloud_btn,
                            TreeAction::OpenChild(NavChild::Setting(SettingSubpage::HistoryBackup)),
                        );
                        let devices_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Pair another device")
                            .finish();
                        actions.on_click(
                            devices_btn,
                            TreeAction::OpenChild(NavChild::Setting(SettingSubpage::DeviceHandoff)),
                        );
                    });
            });
    }

    if keys_backup_missing {
        builder
            .div(panel)
            .role("alert")
            .attr("data-aeon-part", "settings-warning-keys-skipped")
            .inline_style(WARN_STYLE)
            .children(|b, alert| {
                b.p(alert)
                    .inline_style("margin:0;font-size:13px;line-height:1.4;color:#fca5a5;")
                    .text(if keys_backup_deferred {
                        "You skipped backing up your keys. Save your key slices (recommended) or 24-word phrase now to avoid losing access to your wallet."
                    } else {
                        "Your recovery backup is not confirmed on this device. Save your key slices (recommended) or 24-word phrase to avoid losing access to your wallet."
                    });
                let backup_btn = b
                    .button(alert)
                    .class("btn btn-ghost")
                    .inline_style("align-self:flex-start;")
                    .clickable()
                    .text("Back up keys now")
                    .finish();
                actions.on_click(
                    backup_btn,
                    TreeAction::OpenChild(NavChild::Setting(SettingSubpage::Backup)),
                );
            });
    }

    builder
        .div(panel)
        .inline_style("display:flex;gap:8px;flex-wrap:wrap;")
        .children(|b, row| {
            let fiat_btn = b
                .button(row)
                .class("btn btn-ghost")
                .clickable()
                .text(format!("Currency: {}", vm.fiat_code.iso()))
                .finish();
            actions.on_click(fiat_btn, TreeAction::CycleFiatCode);

            let theme_btn = b
                .button(row)
                .class("btn btn-ghost")
                .clickable()
                .text(format!("Theme: {:?}", vm.appearance))
                .finish();
            actions.on_click(theme_btn, TreeAction::CycleAppearance);

            let sfx_on = vm.services.sfx_enabled();
            let sfx_btn = b
                .button(row)
                .class("btn btn-ghost")
                .clickable()
                .text(if sfx_on { "Sound: On" } else { "Sound: Off" })
                .finish();
            actions.on_click(sfx_btn, TreeAction::ToggleSfx);

            if vm.services.lab_enabled(LabFeature::InAppBrowser) {
                let in_app_on = crate::embedded_webview::is_in_app_browser_enabled(vm.services);
                let browser_btn = b
                    .button(row)
                    .class("btn btn-ghost")
                    .clickable()
                    .text(if in_app_on { "Browser: In-app" } else { "Browser: System" })
                    .finish();
                actions.on_click(browser_btn, TreeAction::ToggleInAppBrowser);
            }
        });

    let dev_tools_on = vm.services.lab_enabled(LabFeature::DeveloperTools);
    let cycle_account_on = vm.services.lab_enabled(LabFeature::VaultRotation);
    let groups: &[(&str, &[SettingSubpage])] = &[
        (
            "Services",
            &[SettingSubpage::Services],
        ),
        (
            "Vault & security",
            &[
                SettingSubpage::Backup,
                SettingSubpage::HistoryBackup,
                SettingSubpage::DeviceHandoff,
                SettingSubpage::Unlock,
            ],
        ),
        (
            "Account cycling",
            &[SettingSubpage::VaultRotation],
        ),
        (
            "Recovery & import",
            &[
                SettingSubpage::Import,
                SettingSubpage::HandCashRecovery,
                SettingSubpage::RecoverTx,
            ],
        ),
        (
            "System & support",
            &[
                SettingSubpage::WalletHealth,
                SettingSubpage::Support,
                SettingSubpage::Logs,
                SettingSubpage::Updates,
                SettingSubpage::About,
            ],
        ),
        (
            "Experimental & developer",
            &[
                SettingSubpage::Labs,
                SettingSubpage::ChartApps,
                SettingSubpage::Statecharts,
            ],
        ),
        ("Danger zone", &[SettingSubpage::WipeWallet]),
    ];

    for &(heading, items) in groups {
        if heading == "Account cycling" && !cycle_account_on {
            continue;
        }
        builder
            .div(panel)
            .inline_style("display:flex;flex-direction:column;gap:6px;margin-top:8px;")
            .children(|b, section| {
                b.h3(section)
                    .inline_style("margin:0;font-size:12px;font-weight:600;text-transform:uppercase;letter-spacing:0.04em;opacity:0.7;")
                    .text(heading);
                b.div(section)
                    .inline_style("display:flex;flex-wrap:wrap;gap:6px;")
                    .children(|b, grid| {
                        for &sub in items {
                            if !dev_tools_on
                                && matches!(
                                    sub,
                                    SettingSubpage::ChartApps | SettingSubpage::Statecharts
                                )
                            {
                                continue;
                            }
                            let id = b
                                .button(grid)
                                .class("btn btn-ghost")
                                .inline_style("white-space:normal;max-width:100%;")
                                .clickable()
                                .text(sub.label())
                                .finish();
                            actions.on_click(id, TreeAction::OpenChild(NavChild::Setting(sub)));
                        }
                    });
            });
    }

    let lock_btn = builder
        .button(panel)
        .class("btn btn-ghost")
        .clickable()
        .text("Lock wallet")
        .finish();
    actions.on_click(lock_btn, TreeAction::LockWallet);
}

const BUNDLED_CHANGELOG: &str = include_str!("../../../../../CHANGELOG.md");

struct ChangelogEntry<'a> {
    heading: &'a str,
    lines: Vec<&'a str>,
}

fn parse_changelog_entries(src: &str, max_entries: usize) -> Vec<ChangelogEntry<'_>> {
    let mut out = Vec::new();
    let mut current: Option<ChangelogEntry<'_>> = None;
    for raw in src.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("## ") {
            if let Some(entry) = current.take() {
                out.push(entry);
                if out.len() >= max_entries {
                    return out;
                }
            }
            current = Some(ChangelogEntry {
                heading: rest.trim(),
                lines: Vec::new(),
            });
        } else if let Some(ref mut entry) = current {
            if !line.is_empty() {
                entry.lines.push(line);
            }
        }
    }
    if let Some(entry) = current {
        if out.len() < max_entries {
            out.push(entry);
        }
    }
    out
}

pub fn project_updates_panel(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let status = vm.services.updater.status();
    let phase = status.get("phase").and_then(|v| v.as_str()).unwrap_or("idle");
    let mode = status.get("mode").and_then(|v| v.as_str()).unwrap_or("default");
    let avail_ver = status.get("availableVersion").and_then(|v| v.as_str());
    let percent = status.get("percent").and_then(|v| v.as_u64());
    let error = status.get("error").and_then(|v| v.as_str());
    let can_install = status.get("canInstall").and_then(|v| v.as_bool()).unwrap_or(false);

    builder
        .h2(panel)
        .inline_style("margin:0;font-size:16px;")
        .text("Updates");
    builder
        .p(panel)
        .inline_style("margin:0;font-size:13px;opacity:0.86;")
        .text(format!("Installed version: v{APP_VERSION}"));

    let status_line = match phase {
        "checking" => "Checking for updates…".to_string(),
        "available" => format!(
            "Update available: v{}",
            avail_ver.unwrap_or("new")
        ),
        "downloading" => format!(
            "Downloading v{}… {}%",
            avail_ver.unwrap_or("update"),
            percent.unwrap_or(0)
        ),
        "ready" if can_install => format!(
            "v{} is ready to install.",
            avail_ver.unwrap_or("update")
        ),
        "installing" => "Installing update and restarting…".to_string(),
        "not-available" => "You are up to date (or no signed manifest is published yet).".to_string(),
        "error" => format!("Update error: {}", error.unwrap_or("Check failed")),
        _ => "Check for a newer release or review the changelog below.".to_string(),
    };

    builder
        .div(panel)
        .inline_style("padding:12px 14px;border-radius:12px;border:1px solid var(--hc-border, rgba(255,255,255,0.12));display:flex;flex-direction:column;gap:10px;")
        .children(|b, card| {
            b.p(card)
                .inline_style("margin:0;font-size:13px;line-height:1.45;")
                .text(status_line);
            if let Some(err) = error.filter(|_| phase != "error") {
                b.p(card)
                    .inline_style("margin:0;font-size:12px;opacity:0.75;")
                    .text(err);
            }
            b.div(card)
                .inline_style("display:flex;flex-wrap:wrap;gap:8px;")
                .children(|b, row| {
                    let check_btn = b
                        .button(row)
                        .class("btn btn-primary")
                        .clickable()
                        .text(if phase == "checking" {
                            "Checking…"
                        } else {
                            "Check for updates"
                        })
                        .finish();
                    if phase != "checking" && phase != "downloading" && phase != "installing" {
                        actions.on_click(check_btn, TreeAction::UpdateCheck);
                    }

                    if phase == "available" {
                        let dl_btn = b
                            .button(row)
                            .class("btn btn-primary")
                            .clickable()
                            .text("Download update")
                            .finish();
                        actions.on_click(dl_btn, TreeAction::UpdateDownload);
                    }

                    if phase == "ready" && can_install {
                        let inst_btn = b
                            .button(row)
                            .class("btn btn-primary")
                            .clickable()
                            .text("Restart to update")
                            .finish();
                        actions.on_click(inst_btn, TreeAction::UpdateInstall);
                    }
                });
            b.div(card)
                .inline_style("display:flex;flex-wrap:wrap;gap:6px;align-items:center;")
                .children(|b, row| {
                    b.span(row)
                        .inline_style("font-size:12px;opacity:0.75;margin-right:4px;")
                        .text("Update mode:");
                    for (val, label) in [("default", "Automatic"), ("manual", "Manual"), ("none", "Off")] {
                        let active = mode == val;
                        let btn = b
                            .button(row)
                            .class(if active { "btn btn-primary" } else { "btn btn-ghost" })
                            .clickable()
                            .text(label)
                            .finish();
                        actions.on_click(btn, TreeAction::UpdateSetMode(val.to_string()));
                    }
                });
        });

    builder
        .h3(panel)
        .inline_style("margin:8px 0 0 0;font-size:14px;")
        .text("Changelog");
    let entries = parse_changelog_entries(BUNDLED_CHANGELOG, 8);
    builder
        .div(panel)
        .inline_style("display:flex;flex-direction:column;gap:8px;")
        .children(|b, list| {
            for entry in entries {
                b.div(list)
                    .inline_style("padding:10px 12px;border-radius:10px;border:1px solid var(--hc-border, rgba(255,255,255,0.10));display:flex;flex-direction:column;gap:4px;")
                    .children(|b, box_node| {
                        b.p(box_node)
                            .inline_style("margin:0;font-size:13px;font-weight:600;")
                            .text(entry.heading);
                        for line in entry.lines.iter().take(6) {
                            let cleaned = line.trim_start_matches("### ").trim_start_matches("- ");
                            b.p(box_node)
                                .inline_style("margin:0;font-size:12px;line-height:1.4;opacity:0.84;")
                                .text(cleaned);
                        }
                    });
            }
        });
}

pub fn project_setting_subpage(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    sub: SettingSubpage,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    match sub {
        SettingSubpage::Import => project_legacy_import_panel(builder, panel, vm, actions),
        SettingSubpage::DeviceHandoff => project_devices_panel(builder, panel, vm, actions),
        SettingSubpage::Backup => {
            let kind = vm.settings_sub.backup_kind;
            let has_phrase = vm
                .services
                .current_session_summary()
                .is_none_or(|s| s.has_mnemonic);
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Recovery backup");
            let confirmed = vm.services.is_keys_backup_confirmed();
            builder.p(panel).text(if confirmed {
                "Status: Marked confirmed on this device (not externally verified)."
            } else {
                "Status: Not confirmed — save your key slices or 24-word phrase."
            });
            builder
                .div(panel)
                .class("auth-mode-switch")
                .role("tablist")
                .attr("aria-label", "Recovery formats")
                .children(|b, tabs| {
                    for (tab_kind, tab_label, disabled) in [
                        (SettingsBackupKind::Split, "Key slices", false),
                        (SettingsBackupKind::Phrase, "24-word phrase", !has_phrase),
                        (SettingsBackupKind::Key, "Emergency key", false),
                    ] {
                        let selected = kind == tab_kind;
                        let mut tab = b
                            .button(tabs)
                            .class("auth-mode-tab")
                            .role("tab")
                            .attr("aria-selected", if selected { "true" } else { "false" })
                            .attr("data-aeon-state", if selected { "selected" } else { "idle" });
                        if disabled {
                            tab = tab.attr("aria-disabled", "true");
                        } else {
                            tab = tab.clickable();
                        }
                        let tab_id = tab.text(tab_label).finish();
                        if !disabled {
                            actions.on_click(tab_id, TreeAction::SetSettingsBackupKind(tab_kind));
                        }
                    }
                });
            match kind {
                SettingsBackupKind::Split => {
                    builder
                        .div(panel)
                        .class("onboard-option-head")
                        .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
                        .children(|b, head| {
                            b.span(head)
                                .class("settings-row-desc")
                                .inline_style("margin:0;")
                                .text("Save any 2 of 3 slices in separate accounts or apps you control. No single slice exposes your wallet.");
                            b.span(head)
                                .class("onboard-recommended-badge")
                                .text("Recommended");
                        });
                }
                SettingsBackupKind::Phrase => {
                    builder
                        .p(panel)
                        .class("settings-row-desc")
                        .inline_style("margin:0;")
                        .text("Write down these 24 words offline. Anyone with this phrase controls your funds — key slices are recommended instead.");
                }
                SettingsBackupKind::Key => {
                    builder
                        .p(panel)
                        .class("settings-row-desc")
                        .inline_style("margin:0;")
                        .text("64-character emergency root key for advanced offline recovery.");
                }
            }
            if let Some(ref status) = vm.settings_sub.backup_status {
                builder
                    .p(panel)
                    .class("settings-row-desc")
                    .attr("role", "status")
                    .text(status.clone());
            }
            if !vm.settings_sub.reveal_secret && !vm.services.is_no_device_lock() {
                let pw_in = builder
                    .input(panel)
                    .class("field-input")
                    .attr("type", "password")
                    .attr("placeholder", "Confirm wallet password")
                    .attr("aria-label", "Wallet password")
                    .input_value(vm.settings_sub.reveal_password_draft.clone())
                    .listener("input")
                    .finish();
                actions.on_input(pw_in, InputField::BackupRevealPassword);
            }
            if let Some(ref err) = vm.settings_sub.reveal_error {
                builder
                    .div(panel)
                    .class("auth-error")
                    .role("alert")
                    .text(err.clone());
            }
            let rev_label = match (vm.settings_sub.reveal_secret, kind) {
                (true, SettingsBackupKind::Split) => "Hide key slices",
                (false, SettingsBackupKind::Split) => "Reveal key slices",
                (true, SettingsBackupKind::Phrase) => "Hide recovery phrase",
                (false, SettingsBackupKind::Phrase) => "Reveal recovery phrase",
                (true, SettingsBackupKind::Key) => "Hide emergency key",
                (false, SettingsBackupKind::Key) => "Reveal emergency key",
            };
            let rev_btn = builder
                .button(panel)
                .class(if vm.settings_sub.reveal_secret {
                    "btn btn-ghost"
                } else {
                    "btn btn-primary"
                })
                .clickable()
                .text(rev_label)
                .finish();
            actions.on_click(rev_btn, TreeAction::ToggleRevealSecret);
            if vm.settings_sub.reveal_secret {
                match kind {
                    SettingsBackupKind::Split => {
                        if let Some(ref set) = vm.settings_sub.brc140_set {
                            let saved_count = vm.settings_sub.saved_slices.len();
                            let threshold = set.threshold.max(1);
                            let total = set.shares.len();
                            let pct = ((saved_count.min(threshold) * 100) / threshold).min(100);
                            let issued_label = slice_set_label(set.issued_at);
                            builder
                                .div(panel)
                                .class("key-slice-progress-block")
                                .children(|b, prog| {
                                    b.p(prog)
                                        .class("settings-row-desc")
                                        .inline_style("margin:0;")
                                        .text(if saved_count >= threshold {
                                            format!("Ready — {saved_count} of {total} slices confirmed saved")
                                        } else {
                                            format!("{saved_count} of {threshold} required slices confirmed saved")
                                        });
                                    b.div(prog)
                                        .class("key-slice-progress-track")
                                        .role("progressbar")
                                        .attr("aria-valuenow", saved_count.min(threshold).to_string())
                                        .attr("aria-valuemin", "0")
                                        .attr("aria-valuemax", threshold.to_string())
                                        .children(|b, track| {
                                            b.div(track)
                                                .class("key-slice-progress-fill")
                                                .inline_style(format!("width:{pct}%;"));
                                        });
                                    b.p(prog)
                                        .class("settings-row-desc")
                                        .inline_style("margin:0;font-size:11px;")
                                        .text(format!("{issued_label} · Integrity {} · any {threshold} of {total} restore your wallet", set.integrity));
                                });
                            for (index, share) in set.shares.iter().enumerate() {
                                let saved = vm.settings_sub.saved_slices.contains(&index);
                                let expanded = vm.settings_sub.expanded_slice == Some(index);
                                let destination = BRC140_DESTINATION_HINTS
                                    .get(index)
                                    .copied()
                                    .unwrap_or("Separate account or device");
                                builder
                                    .div(panel)
                                    .class("key-slice-card")
                                    .attr("data-aeon-state", if saved { "saved" } else { "pending" })
                                    .children(|b, card| {
                                        let header_btn = b
                                            .button(card)
                                            .class("key-slice-header")
                                            .attr("aria-expanded", if expanded { "true" } else { "false" })
                                            .clickable()
                                            .children(|b, btn| {
                                                b.span(btn)
                                                    .class("key-slice-title")
                                                    .text(format!("Slice {} · {destination}", index + 1));
                                                b.span(btn)
                                                    .class("onboard-service-badge")
                                                    .text(if saved { "Confirmed" } else { "Open" });
                                            })
                                            .finish();
                                        actions.on_click(header_btn, TreeAction::ToggleSettingsSliceExpand(index));
                                        if expanded {
                                            b.div(card).class("key-slice-code").text(share.clone());
                                            b.div(card)
                                                .class("actions")
                                                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:8px;width:100%;")
                                                .children(|b, row| {
                                                    let copy_id = b
                                                        .button(row)
                                                        .class("btn btn-secondary")
                                                        .inline_style("flex:1 1 auto;")
                                                        .clickable()
                                                        .text("Copy slice")
                                                        .finish();
                                                    actions.on_click(copy_id, TreeAction::CopySettingsSlice(index));
                                                    let confirm_id = b
                                                        .button(row)
                                                        .class(if saved { "btn btn-ghost" } else { "btn btn-primary" })
                                                        .inline_style("flex:1 1 auto;")
                                                        .clickable()
                                                        .text(if saved { "Saved — confirmed" } else { "I saved this slice" })
                                                        .finish();
                                                    actions.on_click(confirm_id, TreeAction::ConfirmSettingsSlice(index));
                                                });
                                        }
                                    });
                            }
                            let rotate_id = builder
                                .button(panel)
                                .class("btn btn-ghost")
                                .clickable()
                                .text("Replace slice set")
                                .finish();
                            actions.on_click(rotate_id, TreeAction::RotateSettingsSlices);
                            let done_id = builder
                                .button(panel)
                                .class("btn btn-primary")
                                .clickable()
                                .text("Done — slices saved")
                                .finish();
                            actions.on_click(done_id, TreeAction::ConfirmSettingsBackup);
                        }
                    }
                    SettingsBackupKind::Phrase => {
                        if let Some(phrase) = vm.services.current_mnemonic() {
                            let words: Vec<&str> = phrase.split_whitespace().collect();
                            builder
                                .ul(panel)
                                .class("recovery-phrase-grid")
                                .attr("data-words", words.len().to_string())
                                .children(|b, grid| {
                                    for (idx, word) in words.iter().enumerate() {
                                        b.li(grid).children(|b, cell| {
                                            b.span(cell)
                                                .class("recovery-phrase-index")
                                                .text(format!("{}", idx + 1));
                                            b.span(cell)
                                                .class("recovery-phrase-word")
                                                .text(*word);
                                        });
                                    }
                                });
                            let copy_id = builder
                                .button(panel)
                                .class("btn btn-secondary")
                                .clickable()
                                .text(if vm.settings_sub.secret_copied {
                                    "Copied (auto-clears in 60s)"
                                } else {
                                    "Copy phrase"
                                })
                                .finish();
                            actions.on_click(copy_id, TreeAction::CopySettingsSecret);
                            let done_id = builder
                                .button(panel)
                                .class("btn btn-primary")
                                .clickable()
                                .text("I've saved my phrase")
                                .finish();
                            actions.on_click(done_id, TreeAction::ConfirmSettingsBackup);
                        } else {
                            builder
                                .p(panel)
                                .inline_style("font-size:12px;opacity:0.9;")
                                .text("Root-key vault (no mnemonic phrase).");
                        }
                    }
                    SettingsBackupKind::Key => {
                        let key = vm
                            .services
                            .current_root_key_hex()
                            .unwrap_or_else(|| "Unavailable.".to_string());
                        builder
                            .div(panel)
                            .class("key-slice-code")
                            .text(key);
                        let copy_id = builder
                            .button(panel)
                            .class("btn btn-secondary")
                            .clickable()
                            .text(if vm.settings_sub.secret_copied {
                                "Copied (auto-clears in 60s)"
                            } else {
                                "Copy key"
                            })
                            .finish();
                        actions.on_click(copy_id, TreeAction::CopySettingsSecret);
                        let done_id = builder
                            .button(panel)
                            .class("btn btn-primary")
                            .clickable()
                            .text("I've saved my key")
                            .finish();
                        actions.on_click(done_id, TreeAction::ConfirmSettingsBackup);
                    }
                }
            }
        }
        SettingSubpage::HistoryBackup => {
            let prefs = vm.services.load_history_backup_prefs();
            let archives = vm.services.list_local_brc39_archive();
            let cloud_enabled = prefs.is_cloud_enabled();
            let confirmed = vm.services.is_history_backup_confirmed();
            let busy = vm.settings_sub.history_upload_busy || vm.settings_sub.history_local_busy;
            let state_attr = if busy {
                "busy"
            } else if confirmed {
                "confirmed"
            } else if !cloud_enabled {
                "file-only"
            } else {
                "idle"
            };
            let cloud_status_line = if !cloud_enabled {
                "Cloud status: File-only (disabled)".to_string()
            } else if let Some(err) = prefs.last_error.as_deref().filter(|e| !e.trim().is_empty()) {
                format!("Cloud status: Upload failing ({err})")
            } else if let Some(ts) = prefs.last_uploaded_at {
                let age_ms = crate::state::now_ms().saturating_sub(ts).max(0);
                let age_mins = age_ms / 60_000;
                if age_mins < 1 {
                    "Cloud status: Synced (just now)".to_string()
                } else if age_mins < 60 {
                    format!("Cloud status: Synced ({age_mins}m ago)")
                } else {
                    format!("Cloud status: Synced ({}h ago)", age_mins / 60)
                }
            } else {
                "Cloud status: Not uploaded".to_string()
            };
            const SECTION_STYLE: &str = "display:flex;flex-direction:column;gap:8px;margin-top:4px;padding:12px;border-radius:10px;border:1px solid var(--hc-border,rgba(255,255,255,0.12));background:var(--hc-surface-soft,rgba(255,255,255,0.03));width:100%;min-width:0;box-sizing:border-box;";
            const HEADING_STYLE: &str = "margin:0;font-size:12px;font-weight:600;text-transform:uppercase;letter-spacing:0.04em;opacity:0.72;";
            const ROW_STYLE: &str = "display:flex;flex-wrap:wrap;gap:8px;align-items:center;width:100%;min-width:0;";
            builder
                .div(panel)
                .scope("history-backup")
                .state(state_attr)
                .inline_style("display:flex;flex-direction:column;gap:12px;width:100%;min-width:0;")
                .children(|builder, body| {
                    builder
                        .h2(body)
                        .inline_style("margin:0;font-size:16px;")
                        .text("History backup (BRC-39)");
                    builder
                        .p(body)
                        .class("settings-row-desc")
                        .inline_style("margin:0;")
                        .text("Encrypted history bundles save your payment notes, contacts, and 1Sat provenance sealed to your wallet root key. Restoring always merges into this account.");
                    if let Some(ref msg) = vm.settings_sub.history_status {
                        builder
                            .p(body)
                            .class("settings-row-desc")
                            .attr("role", "status")
                            .inline_style("margin:0;")
                            .text(msg.clone());
                    }
                    builder
                        .div(body)
                        .attr("data-aeon-part", "local-backup")
                        .inline_style(SECTION_STYLE)
                        .children(|b, sec| {
                            b.h3(sec).inline_style(HEADING_STYLE).text("Local backup (.brc39)");
                            b.p(sec)
                                .class("settings-row-desc")
                                .inline_style("margin:0;")
                                .text("Save an encrypted backup file on this device or import a .brc39 / .json file without replacing existing records.");
                            b.div(sec).inline_style(ROW_STYLE).children(|b, row| {
                                let mut export_btn = b
                                    .button(row)
                                    .class("btn btn-primary")
                                    .text(if vm.settings_sub.history_local_busy {
                                        "Working…"
                                    } else {
                                        "Save local backup"
                                    });
                                if busy {
                                    export_btn = export_btn.attr("aria-disabled", "true");
                                } else {
                                    export_btn = export_btn.clickable();
                                }
                                let export_id = export_btn.finish();
                                if !busy {
                                    actions.on_click(export_id, TreeAction::ExportHistoryBackupLocal);
                                }
                                let mut import_btn = b
                                    .button(row)
                                    .class("btn btn-secondary")
                                    .text("Import backup file");
                                if busy {
                                    import_btn = import_btn.attr("aria-disabled", "true");
                                } else {
                                    import_btn = import_btn.clickable();
                                }
                                let import_id = import_btn.finish();
                                if !busy {
                                    actions.on_click(import_id, TreeAction::ImportHistoryBackupLocal);
                                }
                                if !confirmed {
                                    let confirm_id = b
                                        .button(row)
                                        .class("btn btn-ghost")
                                        .clickable()
                                        .text("Mark backup saved")
                                        .finish();
                                    actions.on_click(confirm_id, TreeAction::ConfirmHistoryBackupSaved);
                                }
                            });
                        });
                    builder
                        .div(body)
                        .attr("data-aeon-part", "history-host")
                        .inline_style(SECTION_STYLE)
                        .children(|b, sec| {
                            b.h3(sec).inline_style(HEADING_STYLE).text("Cloud backup");
                            b.p(sec)
                                .inline_style("margin:0;font-size:13px;")
                                .text(if prefs.base_url.is_empty() {
                                    "Mode: File-only (no cloud backup)".to_string()
                                } else {
                                    format!("Configured URL: {}", prefs.base_url)
                                });
                            b.p(sec)
                                .class("settings-row-desc")
                                .inline_style("margin:0;")
                                .text(cloud_status_line);
                            b.div(sec).inline_style(ROW_STYLE).children(|b, row| {
                                if cloud_enabled {
                                    let mut upload_btn = b
                                        .button(row)
                                        .class("btn btn-primary")
                                        .text(if vm.settings_sub.history_upload_busy {
                                            "Uploading…"
                                        } else {
                                            "Upload to cloud now"
                                        });
                                    if busy {
                                        upload_btn = upload_btn.attr("aria-disabled", "true");
                                    } else {
                                        upload_btn = upload_btn.clickable();
                                    }
                                    let upload_id = upload_btn.finish();
                                    if !busy {
                                        actions.on_click(upload_id, TreeAction::UploadHistoryBackupNow);
                                    }
                                    let mut restore_btn = b
                                        .button(row)
                                        .class("btn btn-secondary")
                                        .text("Restore from cloud");
                                    if busy {
                                        restore_btn = restore_btn.attr("aria-disabled", "true");
                                    } else {
                                        restore_btn = restore_btn.clickable();
                                    }
                                    let restore_id = restore_btn.finish();
                                    if !busy {
                                        actions.on_click(restore_id, TreeAction::RestoreHistoryBackupFromCloud);
                                    }
                                }
                                let file_only_btn = b
                                    .button(row)
                                    .class(if prefs.base_url.is_empty() {
                                        "btn btn-primary"
                                    } else {
                                        "btn btn-ghost"
                                    })
                                    .clickable()
                                    .text("File-only (no cloud)")
                                    .finish();
                                actions.on_click(file_only_btn, TreeAction::SetHistoryBackupFileOnly);
                                let cloud_btn = b
                                    .button(row)
                                    .class(if prefs.base_url == crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL {
                                        "btn btn-primary"
                                    } else {
                                        "btn btn-ghost"
                                    })
                                    .clickable()
                                    .text("Use HandCash cloud")
                                    .finish();
                                actions.on_click(cloud_btn, TreeAction::SetHistoryBackupCloudDefault);
                            });
                            let url_in = b
                                .input(sec)
                                .class("field-input")
                                .attr("type", "text")
                                .attr("placeholder", "Custom history backup URL")
                                .attr("aria-label", "History backup URL")
                                .input_value(vm.settings_sub.history_url_draft.clone())
                                .listener("input")
                                .finish();
                            actions.on_input(url_in, InputField::HistoryBackupUrl);
                            let save_id = b
                                .button(sec)
                                .class("btn btn-ghost")
                                .inline_style("align-self:flex-start;")
                                .clickable()
                                .text("Save backup URL")
                                .finish();
                            actions.on_click(save_id, TreeAction::SaveHistoryBackupUrl);
                        });
                    builder
                        .div(body)
                        .attr("data-aeon-part", "local-archive")
                        .inline_style(SECTION_STYLE)
                        .children(|b, sec| {
                            b.h3(sec).inline_style(HEADING_STYLE).text("On-device snapshots");
                            b.p(sec)
                                .class("settings-row-desc")
                                .inline_style("margin:0;")
                                .text(format!("Local BRC-39 snapshots: {}", archives.len()));
                            if archives.is_empty() {
                                b.p(sec)
                                    .class("settings-row-desc")
                                    .inline_style("margin:0;font-size:12px;")
                                    .text("No on-device snapshots yet. Saving a local backup or healing UTXOs writes a write-once snapshot to your local archive.");
                            } else {
                                for entry in &archives {
                                    let sid = entry.id.clone();
                                    let bytes_len = entry.bytes;
                                    b.div(sec)
                                        .inline_style("display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:8px;padding:8px 10px;border-radius:8px;border:1px solid var(--hc-border,rgba(255,255,255,0.08));width:100%;min-width:0;box-sizing:border-box;")
                                        .children(|b, row| {
                                            b.div(row)
                                                .inline_style("display:flex;flex-direction:column;gap:2px;min-width:0;flex:1 1 auto;")
                                                .children(|b, meta| {
                                                    b.span(meta)
                                                        .inline_style("font-size:12px;font-weight:600;word-break:break-all;")
                                                        .text(sid.clone());
                                                    b.span(meta)
                                                        .class("settings-row-desc")
                                                        .inline_style("margin:0;font-size:11px;")
                                                        .text(format!("{bytes_len} bytes · write-once archive"));
                                                });
                                            let mut snap_btn = b
                                                .button(row)
                                                .class("btn btn-ghost")
                                                .text("Restore");
                                            if busy {
                                                snap_btn = snap_btn.attr("aria-disabled", "true");
                                            } else {
                                                snap_btn = snap_btn.clickable();
                                            }
                                            let snap_id = snap_btn.finish();
                                            if !busy {
                                                actions.on_click(snap_id, TreeAction::RestoreLocalHistorySnapshot(sid));
                                            }
                                        });
                                }
                            }
                        });
                });
        }
        SettingSubpage::HandCashRecovery => {
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("HandCash Recovery");
            builder.p(panel).text("Recover a legacy HandCash 2-key wallet via Import.");
            let go_import = builder
                .button(panel)
                .class("btn btn-primary")
                .clickable()
                .text("Open legacy import")
                .finish();
            actions.on_click(
                go_import,
                TreeAction::OpenChild(NavChild::Setting(SettingSubpage::Import)),
            );
        }
        SettingSubpage::Unlock => {
            let mode = vm
                .services
                .device_lock_mode()
                .unwrap_or_else(|| "password".to_string());
            let dev_status = vm.services.device_auth_status();
            let dev_label = dev_status
                .biometry_label
                .as_deref()
                .unwrap_or("Device unlock");
            let vault_has_device = vm.services.vault_has_device_factor();
            let vault_has_password = vm.services.vault_has_password_factor();
            let no_lock = vm.services.is_no_device_lock();
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Unlock & device lock");
            builder.p(panel).text(format!("Lock mode: {mode}"));
            if dev_status.available {
                let hw = if dev_status.strongbox_backed {
                    "StrongBox"
                } else if dev_status.hardware_backed {
                    "Hardware keystore"
                } else {
                    "OS keystore"
                };
                builder.p(panel).text(format!(
                    "{dev_label}: {} ({hw})",
                    if vault_has_device && dev_status.enrolled {
                        "enabled"
                    } else {
                        "available"
                    }
                ));
                if let Some(ref msg) = vm.settings_sub.device_auth_status {
                    builder.p(panel).text(msg.clone());
                }
                if vault_has_device && dev_status.enrolled {
                    if vault_has_password {
                        let mut disable_b = builder
                            .button(panel)
                            .class("btn btn-ghost");
                        if !vm.settings_sub.device_auth_busy {
                            disable_b = disable_b.clickable();
                        }
                        let disable_btn = disable_b
                            .text(if vm.settings_sub.device_auth_busy {
                                "Updating…"
                            } else {
                                "Disable device unlock"
                            })
                            .finish();
                        if !vm.settings_sub.device_auth_busy {
                            actions.on_click(disable_btn, TreeAction::DisableDeviceUnlock);
                        }
                    }
                } else {
                    if !no_lock {
                        builder.div(panel).class("auth-field").children(|b, field| {
                            b.label(field)
                                .attr("for", "settings-device-auth-password")
                                .text("Current wallet password");
                            let pw_id = b
                                .input(field)
                                .class("field-input")
                                .attr("id", "settings-device-auth-password")
                                .attr("type", "password")
                                .attr("placeholder", "Enter wallet password to enable")
                                .attr("aria-label", "Current wallet password")
                                .input_value(vm.settings_sub.device_auth_password_draft.clone())
                                .listener("input")
                                .listener("submit")
                                .finish();
                            actions.on_input(pw_id, InputField::SettingsDeviceAuthPassword);
                            actions.on_submit(pw_id, TreeAction::EnableDeviceUnlock);
                        });
                    }
                    let mut enable_b = builder
                        .button(panel)
                        .class("btn btn-primary");
                    if !vm.settings_sub.device_auth_busy {
                        enable_b = enable_b.clickable();
                    }
                    let enable_btn = enable_b
                        .text(if vm.settings_sub.device_auth_busy {
                            "Confirm on device…"
                        } else {
                            "Enable device unlock"
                        })
                        .finish();
                    if !vm.settings_sub.device_auth_busy {
                        actions.on_click(enable_btn, TreeAction::EnableDeviceUnlock);
                    }
                }
            }
            let lock_btn = builder
                .button(panel)
                .class("btn btn-ghost")
                .clickable()
                .text("Lock wallet now")
                .finish();
            actions.on_click(lock_btn, TreeAction::LockWallet);
        }
        SettingSubpage::Services => project_services_panel(builder, panel, vm, actions),
        SettingSubpage::VaultRotation => project_vault_rotation_panel(builder, panel, vm, actions),
        SettingSubpage::WalletHealth => {
            let health = vm.services.dependency_health();
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Wallet health");
            builder.p(panel).text(health.summary.clone());
            builder.p(panel).text(format!(
                "Balance: {} · Bridge: {}",
                format_bsv(vm.snap.balance.displayed_sats),
                if vm.snap.bridge_online { "online" } else { "offline" }
            ));
            let refresh_btn = builder
                .button(panel)
                .class("btn btn-ghost")
                .clickable()
                .text("Refresh")
                .finish();
            actions.on_click(refresh_btn, TreeAction::RefreshDependencyHealth);
            for probe in &health.probes {
                builder.p(panel).text(format!(
                    "{} — {} ({})",
                    probe.label,
                    probe.status.label(),
                    probe.detail
                ));
            }
            builder
                .h3(panel)
                .inline_style("margin:12px 0 4px;font-size:14px;")
                .text("Local recovery");
            if let Some(ref msg) = vm.settings_sub.heal_status {
                builder.p(panel).text(msg.clone());
            } else {
                builder
                    .p(panel)
                    .text("Reconciles UTXOs, scans receive addresses, and ingests pending BRC-29 payments.");
            }
            let heal_btn = builder
                .button(panel)
                .class("btn btn-primary")
                .attr("data-aeon-part", "heal-action")
                .clickable()
                .text(if vm.settings_sub.heal_busy {
                    "Healing…"
                } else {
                    "Heal"
                })
                .finish();
            if !vm.settings_sub.heal_busy {
                actions.on_click(heal_btn, TreeAction::HealWalletUtxos);
            }
        }
        SettingSubpage::Support => {
            let diag = pending_permission_diagnostics();
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Support & diagnostics");
            builder.p(panel).text(format!("App version: {APP_VERSION}"));
            builder.p(panel).text(format!(
                "Pending BRC-100 prompts: active={}, queued={}",
                if diag.active.is_some() { 1 } else { 0 },
                diag.queued.len()
            ));
        }
        SettingSubpage::RecoverTx => {
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Recover from transaction");
            builder
                .p(panel)
                .text("Scans a transaction for BSV payments to your receive addresses, 1Sat items, and same-vault BRC-29 transfers. For external peer BRC-29 payments, ask the sender to resend the payment notice.");
            let in_id = builder
                .input(panel)
                .class("field-input")
                .attr("type", "text")
                .attr("placeholder", "Transaction ID (64 hex chars)")
                .attr("aria-label", "Recovery txid")
                .input_value(vm.settings_sub.recover_tx_input.clone())
                .listener("input")
                .finish();
            actions.on_input(in_id, InputField::RecoverTxId);
            if let Some(ref msg) = vm.settings_sub.recover_status {
                builder.p(panel).text(msg.clone());
            }
            let mut btn = builder
                .button(panel)
                .class("btn btn-primary")
                .clickable()
                .text(if vm.settings_sub.recover_busy {
                    "Recovering…"
                } else {
                    "Recover transaction"
                });
            if vm.settings_sub.recover_busy {
                btn = btn.attr("disabled", "true");
            }
            let btn_id = btn.finish();
            actions.on_click(btn_id, TreeAction::CheckRecoverTx);

            let notices = vm.services.list_outbound_asset_notices();
            if !notices.is_empty() {
                builder
                    .h3(panel)
                    .inline_style("margin:16px 0 6px;font-size:14px;")
                    .text("Payment notices");
                builder
                    .p(panel)
                    .text("Retry a missing payment, item, token, or coin notice without paying again. PeerPay needs the original transaction proof.");
                if let Some(ref msg) = vm.settings_sub.resend_status {
                    builder.p(panel).text(msg.clone());
                }
                for notice in notices.into_iter().take(12) {
                    let row = builder
                        .div(panel)
                        .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;padding:6px 0;")
                        .finish();
                    let short_tx = if notice.txid.len() > 14 {
                        format!("{}…{}", &notice.txid[..8], &notice.txid[notice.txid.len() - 6..])
                    } else {
                        notice.txid.clone()
                    };
                    let status = if notice.status == "inbox_only" {
                        "HandCash inbox only".to_string()
                    } else {
                        notice.status_label().to_string()
                    };
                    builder.span(row).text(format!(
                        "{} · {} · {}",
                        notice.label, short_tx, status
                    ));
                    let mut resend_btn = builder
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text(if vm.settings_sub.resend_busy {
                            "Sending…"
                        } else {
                            "Resend notice"
                        });
                    if vm.settings_sub.resend_busy {
                        resend_btn = resend_btn.attr("disabled", "true");
                    }
                    let resend_id = resend_btn.finish();
                    actions.on_click(resend_id, TreeAction::ResendBrc29Notice(notice.txid));
                }
            }
        }
        SettingSubpage::Logs => {
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Session logs");
            builder
                .p(panel)
                .text("Logs are privacy-scrubbed (pseudonymised hex ids, redacted amounts, no identity keys).");
        }
        SettingSubpage::ChartApps => {
            if !vm.services.lab_enabled(LabFeature::DeveloperTools) {
                builder
                    .h2(panel)
                    .inline_style("margin:0;font-size:16px;")
                    .text("Signed chart apps");
                builder
                    .p(panel)
                    .text("Enable Developer tools in Settings → Labs to inspect signed chart apps.");
                return;
            }
            let apps = crate::state::load_builtin_chart_apps();
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text(format!("Signed chart apps ({})", apps.len()));
            for app in apps {
                builder
                    .p(panel)
                    .text(format!("{} ({})", app.name, app.id));
            }
        }
        SettingSubpage::Labs => {
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Labs");
            builder
                .p(panel)
                .inline_style("margin:0;font-size:12px;opacity:0.75;")
                .text("Experimental features; off by default, on this device only.");
            for feat in LabFeature::ALL {
                let on = vm.services.lab_enabled(feat);
                let btn = builder
                    .button(panel)
                    .class(if on { "btn btn-primary" } else { "btn btn-ghost" })
                    .clickable()
                    .text(format!("{} {}", if on { "[x]" } else { "[ ]" }, feat.title()))
                    .finish();
                actions.on_click(btn, TreeAction::ToggleLab(feat));
                builder
                    .p(panel)
                    .inline_style("margin:0 0 6px 0;font-size:12px;opacity:0.72;")
                    .text(feat.description());
                if feat == LabFeature::Solana {
                    let saved_url = crate::solana::rpc_url(vm.services);
                    let draft = if vm.settings_sub.solana_rpc_draft.is_empty() {
                        saved_url.clone()
                    } else {
                        vm.settings_sub.solana_rpc_draft.clone()
                    };
                    let rpc_input = builder
                        .input(panel)
                        .class("field-input")
                        .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                        .attr("type", "url")
                        .attr("placeholder", crate::solana::DEFAULT_SOLANA_RPC_URL)
                        .attr("aria-label", "Solana RPC endpoint")
                        .input_value(draft)
                        .listener("input")
                        .finish();
                    actions.on_input(rpc_input, InputField::SolanaRpcUrl);
                    let save_btn = builder
                        .button(panel)
                        .class("btn btn-primary")
                        .clickable()
                        .text("Save Solana RPC")
                        .finish();
                    actions.on_click(save_btn, TreeAction::SaveSolanaRpcUrl);
                    if saved_url != crate::solana::DEFAULT_SOLANA_RPC_URL {
                        let reset_btn = builder
                            .button(panel)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Reset Solana RPC")
                            .finish();
                        actions.on_click(reset_btn, TreeAction::ResetSolanaRpcUrl);
                    }
                    if let Some(ref status) = vm.settings_sub.solana_rpc_status {
                        builder
                            .p(panel)
                            .inline_style("margin:0;font-size:12px;opacity:0.85;")
                            .text(status.clone());
                    }
                } else if on && feat == LabFeature::ArcUsdc {
                    let ledger_line = match crate::arc_usd::list_arc_usdc_wrap_claims(vm.services) {
                        Ok(val) => {
                            let spendable = val
                                .get("spendable")
                                .and_then(|v| v.as_str())
                                .and_then(|s| s.parse::<u128>().ok())
                                .unwrap_or(0);
                            let claims = val
                                .get("claims")
                                .and_then(|v| v.as_array())
                                .map(|a| a.len())
                                .unwrap_or(0);
                            format!(
                                "Arc USDC wrap ledger: {} USDC spendable ({} claim(s))",
                                crate::arc_usd::format_usdc_atoms(spendable),
                                claims
                            )
                        }
                        Err(err) => format!("Arc USDC wrap ledger: {err}"),
                    };
                    builder
                        .p(panel)
                        .inline_style("margin:0 0 6px 0;font-size:12px;opacity:0.82;")
                        .text(ledger_line);
                } else if on && feat == LabFeature::LocalHandCashHosts {
                    let note = if cfg!(debug_assertions) || cfg!(feature = "dev-origins") {
                        "Localhost origins are active for local testing (debug/dev-origins build)."
                    } else {
                        "Localhost origins remain blocked in release builds without dev-origins."
                    };
                    builder
                        .p(panel)
                        .inline_style("margin:0 0 6px 0;font-size:12px;opacity:0.82;")
                        .text(note);
                }
            }
        }
        SettingSubpage::Updates => project_updates_panel(builder, panel, vm, actions),
        SettingSubpage::About => {
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("About HandCash");
            builder.p(panel).text(format!("Version: {APP_VERSION}"));
            builder
                .p(panel)
                .text("Renderer: aeon-native (pure Rust AeonTree · Taffy + Parley + Vello)");
            builder
                .p(panel)
                .text(format!("BRC-100 bridge: {}", vm.snap.bridge_http_url));
        }
        SettingSubpage::Statecharts => {
            if !vm.services.lab_enabled(LabFeature::DeveloperTools) {
                builder
                    .h2(panel)
                    .inline_style("margin:0;font-size:16px;")
                    .text("Live statecharts");
                builder
                    .p(panel)
                    .text("Enable Developer tools in Settings → Labs to inspect live statecharts.");
                return;
            }
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Live statecharts");
            builder
                .p(panel)
                .text(format!("App: {:?}", vm.app_state));
            builder
                .p(panel)
                .text(format!("Section: {:?}", vm.nav_section));
            builder
                .p(panel)
                .text(format!("Child: {:?}", vm.nav_child));
        }
        SettingSubpage::WipeWallet => {
            builder
                .h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text("Wipe wallet");
            let gate_msg = match vm.services.check_wipe_history_gate() {
                Ok(msg) => format!("History gate: {msg}"),
                Err(err) => format!("History gate warning: {err}"),
            };
            builder.p(panel).text(gate_msg);
            let ack_label = if vm.settings_sub.wipe_recovery_acknowledged {
                "[x] I have saved my recovery phrase or key slices"
            } else {
                "[ ] I have saved my recovery phrase or key slices"
            };
            let ack_btn = builder
                .button(panel)
                .class("btn btn-ghost")
                .clickable()
                .text(ack_label)
                .finish();
            actions.on_click(ack_btn, TreeAction::ToggleWipeRecoveryAck);
            let in_id = builder
                .input(panel)
                .class("field-input")
                .attr("type", "text")
                .attr("placeholder", "Type WIPE to confirm")
                .attr("aria-label", "Confirm wipe")
                .input_value(vm.settings_sub.wipe_confirm_input.clone())
                .listener("input")
                .finish();
            actions.on_input(in_id, InputField::WipeConfirm);
            if let Some(ref msg) = vm.settings_sub.wipe_status {
                builder.p(panel).text(msg.clone());
            }
            let btn = builder
                .button(panel)
                .class("btn btn-ghost")
                .clickable()
                .text("Check wipe readiness")
                .finish();
            actions.on_click(btn, TreeAction::CheckWipeReadiness);
        }
    }
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// Services (`SettingSubpage::Services`)
// ---------------------------------------------------------------------------

pub fn project_services_panel(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    const CARD_STYLE: &str = "display:flex;flex-direction:column;gap:12px;padding:14px 16px;border-radius:12px;border:1px solid var(--hc-border,rgba(148,163,184,0.2));background:var(--hc-surface-2,rgba(255,255,255,0.03));width:100%;min-width:0;box-sizing:border-box;";
    const ROW_STYLE: &str = "display:flex;align-items:center;justify-content:space-between;gap:12px;padding:10px 0;border-top:1px solid var(--hc-border,rgba(148,163,184,0.14));min-width:0;";

    let history_prefs = vm.services.load_history_backup_prefs();
    let history_url = history_prefs.effective_base_url();
    let history_is_file_only = history_url.is_empty();
    let history_service_key = history_prefs
        .service_identity_key
        .as_deref()
        .map(str::trim)
        .filter(|k| crate::service_directory::is_compressed_pubkey_hex(k))
        .map(str::to_ascii_lowercase);
    let history_is_handcash = !history_is_file_only
        && (crate::service_directory::KNOWN_HANDCASH_BACKUP_ORIGINS
            .iter()
            .any(|origin| history_url.eq_ignore_ascii_case(origin))
            || history_service_key.as_deref().is_some_and(|k| {
                crate::service_directory::HANDCASH_PINNED_ROOT_KEYS
                    .iter()
                    .any(|r| r.eq_ignore_ascii_case(k))
            }));
    let history_display_url = if history_is_file_only {
        "File-only (no cloud URL)".to_string()
    } else {
        crate::service_directory::resolve_history_backup_url(vm.services, history_url)
    };

    let chain = if vm.profile.chain.eq_ignore_ascii_case("test") { "test" } else { "main" };
    let storage_identity = crate::service_directory::default_handcash_wallet_storage_identity_key(chain);
    let storage_url = if chain == "main" {
        crate::service_directory::BOOTSTRAP_WALLET_STORAGE_URL_MAIN
    } else {
        crate::service_directory::BOOTSTRAP_WALLET_STORAGE_URL_TEST
    };
    let ws_override = crate::service_directory::configured_wallet_storage_override(vm.services);
    let ws_is_handcash = ws_override.is_none();
    let ws_display_url = if ws_is_handcash {
        let res = crate::service_directory::resolve_wallet_storage_endpoint(
            vm.services,
            Some(storage_identity),
            Some(storage_url),
            chain,
        );
        if res.url.is_empty() { storage_url.to_string() } else { res.url }
    } else if let Some(ref custom) = ws_override {
        if crate::service_directory::is_compressed_pubkey_hex(custom) {
            let res = crate::service_directory::resolve_wallet_storage_endpoint(
                vm.services,
                Some(custom),
                None,
                chain,
            );
            if res.url.is_empty() { "Resolves via services directory".to_string() } else { res.url }
        } else {
            custom.clone()
        }
    } else {
        storage_url.to_string()
    };
    let ws_draft = if vm.settings_sub.service_wallet_storage_draft.is_empty() {
        ws_override.clone().unwrap_or_else(|| storage_identity.to_string())
    } else {
        vm.settings_sub.service_wallet_storage_draft.clone()
    };

    let mb_override = crate::service_directory::configured_messagebox_provider(vm.services);
    let messagebox_url = crate::messagebox::default_messagebox_base(vm.services);
    let mb_is_handcash = mb_override.is_none();
    let root_identity = crate::service_directory::HANDCASH_SERVICE_ROOT_KEY;
    let mb_draft = if vm.settings_sub.service_messagebox_draft.is_empty() {
        mb_override.clone().unwrap_or_else(|| root_identity.to_string())
    } else {
        vm.settings_sub.service_messagebox_draft.clone()
    };

    let overlay_url = crate::service_directory::configured_services_overlay_url(vm.services);
    let ov_is_handcash = overlay_url == crate::service_directory::DEFAULT_SERVICES_OVERLAY_URL;
    let ov_draft = if vm.settings_sub.service_overlay_draft.is_empty() {
        if ov_is_handcash {
            root_identity.to_string()
        } else {
            overlay_url.clone()
        }
    } else {
        vm.settings_sub.service_overlay_draft.clone()
    };

    builder
        .div(panel)
        .class("nav-section-body settings-detail settings-scroll")
        .scope("services")
        .inline_style("display:flex;flex-direction:column;gap:14px;width:100%;min-width:0;box-sizing:border-box;")
        .children(|b, root| {
            b.div(root)
                .attr("data-aeon-part", "header")
                .inline_style("display:flex;flex-direction:column;gap:4px;min-width:0;width:100%;")
                .children(|b, hdr| {
                    b.h2(hdr)
                        .attr("data-aeon-part", "title")
                        .inline_style("margin:0;font-size:18px;font-weight:700;line-height:1.25;color:var(--hc-text,#f5f5f7);")
                        .text("Services");
                    b.p(hdr)
                        .attr("data-aeon-part", "explainer")
                        .inline_style("margin:0;font-size:12px;line-height:1.45;opacity:0.74;white-space:normal;")
                        .text("Connected wallet services use verified HandCash identity keys and handcash.io/services endpoints by default.");
                });

            b.div(root)
                .attr("data-aeon-part", "services-change-warning")
                .inline_style("display:flex;flex-direction:column;gap:4px;padding:10px 12px;border-radius:10px;border:1px solid rgba(245,158,11,0.45);background:rgba(245,158,11,0.12);width:100%;min-width:0;box-sizing:border-box;")
                .children(|b, warn| {
                    b.span(warn)
                        .inline_style("font-size:12px;font-weight:700;color:#f59e0b;line-height:1.3;")
                        .text("Warning: changing service providers");
                    b.span(warn)
                        .inline_style("font-size:11px;line-height:1.45;color:var(--hc-text,#f5f5f7);opacity:0.86;white-space:normal;")
                        .text("Only override these if you run or trust your own BRC-100 infrastructure. Misconfigured or untrusted endpoints can break history sync, peer messaging, and payments, or expose metadata. Keep the verified HandCash identities unless you know what you are doing.");
                });

            if let Some(ref status) = vm.settings_sub.service_status {
                b.p(root)
                    .inline_style("margin:0;font-size:12px;opacity:0.9;")
                    .text(status.clone());
            }

            b.div(root)
                .attr("data-aeon-part", "services-card")
                .inline_style(CARD_STYLE)
                .children(|b, card| {
                    // 1. History backup
                    b.div(card).inline_style("display:flex;align-items:center;justify-content:space-between;gap:12px;padding:4px 0 10px 0;min-width:0;").children(|b, row| {
                        b.div(row).inline_style("display:flex;flex-direction:column;gap:4px;min-width:0;flex:1;").children(|b, copy| {
                            b.div(copy).inline_style("display:flex;align-items:center;gap:6px;flex-wrap:wrap;").children(|b, tr| {
                                b.span(tr).inline_style("font-size:13px;font-weight:600;color:var(--hc-text,#f5f5f7);").text("History backup");
                                if !history_is_handcash && !history_is_file_only {
                                    b.span(tr).inline_style(vault_badge_style("warn")).text("Custom");
                                }
                            });
                            b.span(copy).inline_style("font-size:11px;line-height:1.35;opacity:0.68;").text("Encrypted wallet history snapshots");
                            b.div(copy).inline_style("display:flex;align-items:center;gap:8px;flex-wrap:wrap;min-width:0;").children(|b, meta| {
                                if history_is_handcash {
                                    project_profile_bubble(b, meta, root_identity, Some("HandCash"), true, vm.logo.clone());
                                } else if let Some(ref custom_id) = history_service_key {
                                    project_profile_bubble(b, meta, custom_id, None, false, None);
                                }
                                b.span(meta).inline_style("font-size:11px;font-family:monospace;opacity:0.78;").text(history_display_url.clone());
                            });
                            if history_is_handcash {
                                b.span(copy).inline_style("font-size:11px;font-family:monospace;opacity:0.68;word-break:break-all;").text(root_identity);
                            } else if let Some(ref custom_id) = history_service_key {
                                b.span(copy).inline_style("font-size:11px;font-family:monospace;opacity:0.68;word-break:break-all;").text(custom_id.clone());
                            }
                        });
                        let btn = b.button(row).class("btn btn-ghost").clickable().text("Configure").finish();
                        actions.on_click(btn, TreeAction::OpenChild(NavChild::Setting(SettingSubpage::HistoryBackup)));
                    });

                    // 2. Wallet storage
                    b.div(card).inline_style(ROW_STYLE).children(|b, row| {
                        b.div(row).inline_style("display:flex;flex-direction:column;gap:6px;min-width:0;flex:1;").children(|b, copy| {
                            b.div(copy).inline_style("display:flex;align-items:center;gap:6px;flex-wrap:wrap;").children(|b, tr| {
                                b.span(tr).inline_style("font-size:13px;font-weight:600;color:var(--hc-text,#f5f5f7);").text("Wallet storage");
                                if !ws_is_handcash {
                                    b.span(tr).inline_style(vault_badge_style("warn")).text("Custom");
                                }
                            });
                            b.span(copy).inline_style("font-size:11px;line-height:1.35;opacity:0.68;").text("Synced transaction and basket storage (BRC-52 verified HandCash root or custom URL)");
                            b.div(copy).inline_style("display:flex;align-items:center;gap:8px;flex-wrap:wrap;min-width:0;").children(|b, meta| {
                                if ws_is_handcash {
                                    project_profile_bubble(b, meta, storage_identity, Some("HandCash"), true, vm.logo.clone());
                                } else if let Some(ref custom) = ws_override {
                                    if crate::service_directory::is_compressed_pubkey_hex(custom) {
                                        project_profile_bubble(b, meta, custom, None, false, None);
                                    }
                                }
                                b.span(meta).inline_style("font-size:11px;font-family:monospace;opacity:0.78;").text(ws_display_url.clone());
                            });
                            let inp = b.input(copy).class("field-input").inline_style("width:100%;min-width:0;box-sizing:border-box;").attr("type", "text").attr("placeholder", "Identity pubkey (02/03…) or https://handcash.io/services/v1/wallet-storage").input_value(ws_draft.clone()).listener("input").finish();
                            actions.on_input(inp, InputField::ServiceWalletStorage);
                            b.div(copy).inline_style("display:flex;gap:8px;flex-wrap:wrap;").children(|b, btns| {
                                let save = b.button(btns).class("btn btn-primary").clickable().text("Save").finish();
                                actions.on_click(save, TreeAction::SaveServiceWalletStorage);
                                if !ws_is_handcash {
                                    let reset = b.button(btns).class("btn btn-ghost").clickable().text("Use HandCash").finish();
                                    actions.on_click(reset, TreeAction::ResetServiceWalletStorage);
                                }
                            });
                        });
                    });

                    // 3. Messagebox
                    b.div(card).inline_style(ROW_STYLE).children(|b, row| {
                        b.div(row).inline_style("display:flex;flex-direction:column;gap:6px;min-width:0;flex:1;").children(|b, copy| {
                            b.div(copy).inline_style("display:flex;align-items:center;gap:6px;flex-wrap:wrap;").children(|b, tr| {
                                b.span(tr).inline_style("font-size:13px;font-weight:600;color:var(--hc-text,#f5f5f7);").text("Messagebox");
                                if !mb_is_handcash {
                                    b.span(tr).inline_style(vault_badge_style("warn")).text("Custom");
                                }
                            });
                            b.span(copy).inline_style("font-size:11px;line-height:1.35;opacity:0.68;").text("Peer notifications and device-to-device signals (identity key or HTTPS URL)");
                            b.div(copy).inline_style("display:flex;align-items:center;gap:8px;flex-wrap:wrap;min-width:0;").children(|b, meta| {
                                if mb_is_handcash {
                                    project_profile_bubble(b, meta, root_identity, Some("HandCash"), true, vm.logo.clone());
                                } else if let Some(ref custom) = mb_override {
                                    if crate::service_directory::is_compressed_pubkey_hex(custom) {
                                        project_profile_bubble(b, meta, custom, None, false, None);
                                    }
                                }
                                b.span(meta).inline_style("font-size:11px;font-family:monospace;opacity:0.78;").text(messagebox_url.clone());
                            });
                            let inp = b.input(copy).class("field-input").inline_style("width:100%;min-width:0;box-sizing:border-box;").attr("type", "text").attr("placeholder", "Identity pubkey (02/03…) or https://handcash.io/services/v1/messagebox").input_value(mb_draft.clone()).listener("input").finish();
                            actions.on_input(inp, InputField::ServiceMessagebox);
                            b.div(copy).inline_style("display:flex;gap:8px;flex-wrap:wrap;").children(|b, btns| {
                                let save = b.button(btns).class("btn btn-primary").clickable().text("Save").finish();
                                actions.on_click(save, TreeAction::SaveServiceMessagebox);
                                if !mb_is_handcash {
                                    let reset = b.button(btns).class("btn btn-ghost").clickable().text("Use HandCash").finish();
                                    actions.on_click(reset, TreeAction::ResetServiceMessagebox);
                                }
                            });
                        });
                    });

                    // 4. Services directory
                    b.div(card).inline_style(ROW_STYLE).children(|b, row| {
                        b.div(row).inline_style("display:flex;flex-direction:column;gap:6px;min-width:0;flex:1;").children(|b, copy| {
                            b.div(copy).inline_style("display:flex;align-items:center;gap:6px;flex-wrap:wrap;").children(|b, tr| {
                                b.span(tr).inline_style("font-size:13px;font-weight:600;color:var(--hc-text,#f5f5f7);").text("Services directory");
                                if !ov_is_handcash {
                                    b.span(tr).inline_style(vault_badge_style("warn")).text("Custom");
                                }
                            });
                            b.span(copy).inline_style("font-size:11px;line-height:1.35;opacity:0.68;").text("Maps service identity keys to HTTPS endpoints");
                            b.div(copy).inline_style("display:flex;align-items:center;gap:8px;flex-wrap:wrap;min-width:0;").children(|b, meta| {
                                if ov_is_handcash {
                                    project_profile_bubble(b, meta, root_identity, Some("HandCash"), true, vm.logo.clone());
                                }
                                b.span(meta).inline_style("font-size:11px;font-family:monospace;opacity:0.78;").text(overlay_url.clone());
                            });
                            let inp = b.input(copy).class("field-input").inline_style("width:100%;min-width:0;box-sizing:border-box;").attr("type", "text").attr("placeholder", "Identity pubkey (02/03…) or https://handcash.io/services").input_value(ov_draft.clone()).listener("input").finish();
                            actions.on_input(inp, InputField::ServiceOverlay);
                            b.div(copy).inline_style("display:flex;gap:8px;flex-wrap:wrap;").children(|b, btns| {
                                let save = b.button(btns).class("btn btn-primary").clickable().text("Save").finish();
                                actions.on_click(save, TreeAction::SaveServiceOverlay);
                                if !ov_is_handcash {
                                    let reset = b.button(btns).class("btn btn-ghost").clickable().text("Use HandCash").finish();
                                    actions.on_click(reset, TreeAction::ResetServiceOverlay);
                                }
                            });
                        });
                    });
                });
        });
}

// ---------------------------------------------------------------------------
// Vault Rotation & Transfers (`SettingSubpage::VaultRotation`)
// ---------------------------------------------------------------------------

fn project_profile_bubble(
    b: &mut TreeBuilder<'_>,
    parent: NodeId,
    identity_key: &str,
    label: Option<&str>,
    verified: bool,
    logo: Option<aeon_native::ImageAttr>,
) {
    let fp = crate::ui_helpers::profile_fingerprint(identity_key);
    let (plate, ink) = crate::ui_helpers::identicon_colors(fp.hue);
    let pill_style = if verified {
        "display:inline-flex;align-items:center;gap:5px;padding:2px 8px 2px 2px;border-radius:999px;background:rgba(34,197,94,0.10);border:1px solid rgba(34,197,94,0.28);max-width:100%;min-width:0;flex-shrink:0;"
    } else {
        "display:inline-flex;align-items:center;gap:5px;padding:2px 8px 2px 2px;border-radius:999px;background:var(--hc-sunken,rgba(148,163,184,0.14));border:1px solid var(--hc-border,rgba(148,163,184,0.24));max-width:100%;min-width:0;flex-shrink:0;"
    };
    let title = match (label, verified) {
        (Some(lbl), true) => format!("{lbl} · Profile ID {identity_key} · Verified by HandCash."),
        (Some(lbl), false) => format!("{lbl} · Profile ID {identity_key}"),
        (None, _) => format!("Profile ID {identity_key}"),
    };
    b.div(parent)
        .class("identity-pill")
        .attr("data-aeon-part", "issuer")
        .attr("data-aeon-state", if verified { "listed" } else { "key" })
        .attr("data-has-lead", "")
        .attr("title", title)
        .inline_style(pill_style)
        .children(|b, pill| {
            if let Some(img) = logo {
                b.div(pill)
                    .class("identity-pill-lead")
                    .attr("aria-hidden", "true")
                    .inline_style("width:16px;height:16px;border-radius:999px;overflow:hidden;display:flex;align-items:center;justify-content:center;flex-shrink:0;")
                    .children(|b, lead| {
                        b.img(lead)
                            .class("identity-pill-image")
                            .attr("alt", label.unwrap_or("HandCash"))
                            .inline_style("width:16px;height:16px;border-radius:999px;")
                            .image(img);
                    });
            } else {
                b.div(pill)
                    .class("identity-pill-lead")
                    .attr("data-aeon-part", "profile-identicon")
                    .attr("aria-hidden", "true")
                    .inline_style(format!(
                        "width:16px;height:16px;border-radius:999px;overflow:hidden;padding:3px;box-sizing:border-box;background:{plate};display:flex;flex-direction:column;flex-shrink:0;"
                    ))
                    .children(|b, grid| {
                        for row in 0..5 {
                            b.div(grid)
                                .inline_style("display:flex;flex-direction:row;width:10px;height:2px;flex-shrink:0;")
                                .children(|b, r| {
                                    for col in 0..5 {
                                        let bg = if fp.cells[row * 5 + col] {
                                            ink.as_str()
                                        } else {
                                            "transparent"
                                        };
                                        b.div(r).inline_style(format!(
                                            "width:2px;height:2px;background:{bg};flex-shrink:0;"
                                        ));
                                    }
                                });
                        }
                    });
            }
            if let Some(lbl) = label {
                b.span(pill)
                    .class("identity-pill-label")
                    .inline_style("font-size:11px;font-weight:600;color:var(--hc-text,#f5f5f7);line-height:1.2;")
                    .text(lbl);
            }
            if verified {
                b.span(pill)
                    .class("issuer-trust-badge")
                    .attr("data-aeon-part", "issuer-trust")
                    .attr("data-aeon-state", "listed")
                    .attr("aria-label", "Verified by HandCash")
                    .inline_style("display:inline-flex;align-items:center;justify-content:center;width:13px;height:13px;border-radius:999px;background:var(--hc-accent,#22c55e);color:#06120a;font-size:9px;font-weight:800;line-height:1;flex-shrink:0;")
                    .text("✓");
            }
            let id_style = if label.is_some() || verified {
                "font-size:11px;font-family:monospace;opacity:0.82;color:var(--hc-text,#f5f5f7);line-height:1.2;padding-left:5px;border-left:1px solid rgba(34,197,94,0.22);"
            } else {
                "font-size:11px;font-family:monospace;opacity:0.82;color:var(--hc-text,#f5f5f7);line-height:1.2;"
            };
            b.span(pill)
                .class("identity-pill-id mono")
                .inline_style(id_style)
                .text(fp.short);
        });
}

fn vault_badge_style(tone: &str) -> &'static str {
    match tone {
        "ok" => "display:inline-flex;align-items:center;padding:3px 9px;border-radius:999px;font-size:11px;font-weight:600;line-height:1.2;background:rgba(34,197,94,0.14);color:var(--hc-accent,#22c55e);border:1px solid rgba(34,197,94,0.28);flex-shrink:0;",
        "warn" => "display:inline-flex;align-items:center;padding:3px 9px;border-radius:999px;font-size:11px;font-weight:600;line-height:1.2;background:rgba(245,158,11,0.14);color:#f59e0b;border:1px solid rgba(245,158,11,0.3);flex-shrink:0;",
        "danger" => "display:inline-flex;align-items:center;padding:3px 9px;border-radius:999px;font-size:11px;font-weight:600;line-height:1.2;background:rgba(239,68,68,0.14);color:var(--hc-danger,#ef4444);border:1px solid rgba(239,68,68,0.3);flex-shrink:0;",
        _ => "display:inline-flex;align-items:center;padding:3px 9px;border-radius:999px;font-size:11px;font-weight:600;line-height:1.2;background:var(--hc-sunken,rgba(148,163,184,0.12));color:var(--hc-muted,rgba(245,245,247,0.72));border:1px solid var(--hc-border,rgba(148,163,184,0.22));flex-shrink:0;",
    }
}

fn vault_short_key(ik: &str) -> String {
    let trimmed = ik.trim();
    if trimmed.len() > 16 {
        format!("{}…{}", &trimmed[..8], &trimmed[trimmed.len() - 6..])
    } else {
        trimmed.to_string()
    }
}

fn project_vault_prereq_row(
    b: &mut TreeBuilder<'_>,
    parent: NodeId,
    label: &str,
    detail: &str,
    badge_text: &str,
    badge_tone: &str,
) {
    b.div(parent)
        .inline_style("display:flex;align-items:center;justify-content:space-between;gap:12px;padding:8px 0;border-top:1px solid var(--hc-border,rgba(148,163,184,0.14));min-width:0;")
        .children(|b, row| {
            b.div(row)
                .inline_style("display:flex;flex-direction:column;gap:2px;min-width:0;flex:1;")
                .children(|b, copy| {
                    b.span(copy)
                        .inline_style("font-size:12px;font-weight:600;color:var(--hc-text,#f5f5f7);line-height:1.3;")
                        .text(label);
                    b.span(copy)
                        .inline_style("font-size:11px;line-height:1.35;opacity:0.68;")
                        .text(detail);
                });
            b.span(row)
                .inline_style(vault_badge_style(badge_tone))
                .text(badge_text);
        });
}

pub fn project_vault_rotation_panel(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    if !vm.services.lab_enabled(LabFeature::VaultRotation) {
        builder
            .h2(panel)
            .inline_style("margin:0;font-size:16px;")
            .text("Cycle account");
        builder
            .p(panel)
            .text("Cycle account (vault key rotation) is high-risk and disabled by default. Enable it in Settings → Labs to inspect it.");
        return;
    }
    const CARD_STYLE: &str = "display:flex;flex-direction:column;gap:12px;padding:14px 16px;border-radius:12px;border:1px solid var(--hc-border,rgba(148,163,184,0.2));background:var(--hc-surface-2,rgba(255,255,255,0.03));width:100%;min-width:0;box-sizing:border-box;";
    const CARD_HEAD_STYLE: &str = "display:flex;align-items:center;justify-content:space-between;gap:10px;flex-wrap:wrap;min-width:0;";
    const CARD_TITLE_STYLE: &str = "margin:0;font-size:14px;font-weight:600;line-height:1.3;color:var(--hc-text,#f5f5f7);white-space:normal;overflow-wrap:break-word;";
    const EMPTY_BOX_STYLE: &str = "display:flex;flex-direction:column;gap:4px;padding:12px 14px;border-radius:10px;border:1px solid var(--hc-border,rgba(148,163,184,0.16));background:var(--hc-sunken-soft,rgba(0,0,0,0.14));width:100%;min-width:0;box-sizing:border-box;";

    let journal = crate::vault_rotation::read_vault_migration_journal(vm.services);
    let retired = crate::vault_rotation::list_retired_vault_keys(vm.services);
    let active_retired = crate::vault_rotation::is_vault_retired(vm.services, &vm.profile.identity_key);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let pending_transfers =
        crate::vault_rotation::try_list_pending_incoming_transfers(vm.services, now_ms);

    builder
        .div(panel)
        .class("nav-section-body settings-detail settings-scroll")
        .scope("vault-rotation")
        .inline_style("display:flex;flex-direction:column;gap:14px;width:100%;min-width:0;box-sizing:border-box;")
        .children(|b, root| {
            // Header (never truncates)
            b.div(root)
                .attr("data-aeon-part", "header")
                .inline_style("display:flex;flex-direction:column;gap:4px;min-width:0;width:100%;")
                .children(|b, hdr| {
                    b.h2(hdr)
                        .attr("data-aeon-part", "title")
                        .inline_style("margin:0;font-size:18px;font-weight:700;line-height:1.25;color:var(--hc-text,#f5f5f7);white-space:normal;overflow-wrap:break-word;")
                        .text("Vault rotation");
                    b.p(hdr)
                        .attr("data-aeon-part", "explainer")
                        .inline_style("margin:0;font-size:12px;line-height:1.45;opacity:0.74;white-space:normal;")
                        .text("Move your wallet to a new root key while keeping your previous vault read-only. Currently unavailable while the automated sweep flow is being finished.");
                });

            // Card 1: Root key rotation
            b.div(root)
                .attr("data-aeon-part", "rotation-card")
                .inline_style(CARD_STYLE)
                .children(|b, card| {
                    let (badge_label, badge_tone) = match journal.as_ref() {
                        Some(j)
                            if j.state.phase
                                != handcash_machines::vault_migration::VaultRotationPhase::Idle =>
                        {
                            if j.state.is_paused() {
                                ("Paused", "warn")
                            } else if j.state.phase
                                == handcash_machines::vault_migration::VaultRotationPhase::Promoted
                            {
                                ("Promoted", "ok")
                            } else if j.state.phase
                                == handcash_machines::vault_migration::VaultRotationPhase::Aborted
                            {
                                ("Aborted", "muted")
                            } else {
                                (j.state.phase.label(), "ok")
                            }
                        }
                        _ if active_retired => ("Read-only", "danger"),
                        _ => ("Unavailable", "muted"),
                    };

                    b.div(card).inline_style(CARD_HEAD_STYLE).children(|b, head| {
                        b.h3(head).inline_style(CARD_TITLE_STYLE).text("Root key rotation");
                        b.span(head)
                            .inline_style(vault_badge_style(badge_tone))
                            .text(badge_label);
                    });

                    if let Some(j) = journal.as_ref().filter(|j| {
                        j.state.phase
                            != handcash_machines::vault_migration::VaultRotationPhase::Idle
                    }) {
                        let phase_line = if let Some(reason) = j.state.pause_reason {
                            format!(
                                "Phase: {} (paused: {}) · {} journaled sweep item(s)",
                                j.state.phase.label(),
                                reason.as_str(),
                                j.items.len()
                            )
                        } else {
                            format!(
                                "Phase: {} · {} journaled sweep item(s)",
                                j.state.phase.label(),
                                j.items.len()
                            )
                        };
                        b.p(card)
                            .inline_style("margin:0;font-size:13px;line-height:1.45;opacity:0.9;")
                            .text(phase_line);

                        if let Some(err) = j.state.error.as_deref() {
                            b.div(card)
                                .inline_style("padding:10px 12px;border-radius:10px;border:1px solid rgba(239,68,68,0.3);background:rgba(239,68,68,0.1);font-size:12px;line-height:1.4;color:var(--hc-danger,#ef4444);")
                                .text(format!("Note: {err}"));
                        }

                        if !j.uneconomical_outpoints.is_empty() {
                            b.p(card)
                                .inline_style("margin:0;font-size:12px;line-height:1.4;opacity:0.78;")
                                .text(format!(
                                    "Dust / uneconomical UTXOs left on retired vault: {}",
                                    j.uneconomical_outpoints.len()
                                ));
                        }

                        if !j.state.is_terminal() {
                            b.div(card)
                                .inline_style("display:flex;gap:8px;flex-wrap:wrap;padding-top:2px;")
                                .children(|b, row| {
                                    if j.state.is_paused() {
                                        let resume_btn = b
                                            .button(row)
                                            .class("btn btn-primary")
                                            .clickable()
                                            .text("Resume rotation")
                                            .finish();
                                        actions.on_click(resume_btn, TreeAction::VaultRotationResume);
                                    } else if j.state.phase.is_pausable() {
                                        let pause_btn = b
                                            .button(row)
                                            .class("btn btn-ghost")
                                            .clickable()
                                            .text("Pause")
                                            .finish();
                                        actions.on_click(pause_btn, TreeAction::VaultRotationPause);
                                    }
                                    let abort_btn = b
                                        .button(row)
                                        .class("btn btn-danger")
                                        .clickable()
                                        .text("Abort rotation")
                                        .finish();
                                    actions.on_click(abort_btn, TreeAction::VaultRotationAbort);
                                });
                        }
                    } else {
                        b.p(card)
                            .inline_style("margin:0;font-size:13px;line-height:1.45;opacity:0.84;")
                            .text("Starting a new vault rotation is temporarily disabled. When enabled, it will move your accounts to a new root key and keep your previous vault read-only for audit and recovery.");

                        b.div(card)
                            .inline_style("display:flex;flex-direction:column;width:100%;min-width:0;")
                            .children(|b, list| {
                                project_vault_prereq_row(
                                    b,
                                    list,
                                    "Active vault",
                                    if active_retired {
                                        "This vault is retired (read-only) and cannot sign or spend."
                                    } else {
                                        "Active vault can sign and spend normally."
                                    },
                                    if active_retired { "Retired" } else { "Writable" },
                                    if active_retired { "danger" } else { "ok" },
                                );
                                project_vault_prereq_row(
                                    b,
                                    list,
                                    "Automated sweep wizard",
                                    "Disabled for now while sweep execution and promotion are being finished.",
                                    "Unavailable",
                                    "muted",
                                );
                            });
                    }
                });

            // Card 2: Retired vaults (read-only) — shown only when at least one exists
            if !retired.is_empty() {
            b.div(root)
                .attr("data-aeon-part", "retired-vaults-card")
                .inline_style(CARD_STYLE)
                .children(|b, card| {
                    let count_text = retired.len().to_string();
                    b.div(card).inline_style(CARD_HEAD_STYLE).children(|b, head| {
                        b.h3(head)
                            .inline_style(CARD_TITLE_STYLE)
                            .text("Retired vaults (read-only)");
                        b.span(head)
                            .inline_style(vault_badge_style("muted"))
                            .text(count_text);
                    });

                    if retired.is_empty() {
                        b.div(card)
                            .attr("data-aeon-part", "empty")
                            .inline_style(EMPTY_BOX_STYLE)
                            .children(|b, empty| {
                                b.span(empty)
                                    .inline_style("font-size:13px;font-weight:600;color:var(--hc-text,#f5f5f7);")
                                    .text("No retired vaults on this device");
                                b.span(empty)
                                    .inline_style("font-size:12px;line-height:1.4;opacity:0.7;")
                                    .text("Completed rotations keep your previous vault here read-only for audit and recovery. Retired vaults are never auto-wiped and cannot spend or sign.");
                            });
                    } else {
                        b.div(card)
                            .inline_style("display:flex;flex-direction:column;gap:8px;width:100%;min-width:0;")
                            .children(|b, list| {
                                for ik in &retired {
                                    let short = vault_short_key(ik);
                                    b.div(list)
                                        .inline_style("display:flex;align-items:center;justify-content:space-between;gap:10px;padding:10px 12px;border-radius:10px;border:1px solid var(--hc-border,rgba(148,163,184,0.16));background:var(--hc-sunken-soft,rgba(0,0,0,0.14));")
                                        .children(|b, row| {
                                            b.div(row)
                                                .inline_style("display:flex;flex-direction:column;gap:2px;min-width:0;")
                                                .children(|b, copy| {
                                                    b.span(copy)
                                                        .inline_style("font-size:12px;font-weight:600;font-family:monospace;color:var(--hc-text,#f5f5f7);")
                                                        .text(short);
                                                    b.span(copy)
                                                        .inline_style("font-size:11px;opacity:0.68;")
                                                        .text("Kept for audit · cannot spend or sign");
                                                });
                                            b.span(row)
                                                .inline_style(vault_badge_style("muted"))
                                                .text("Read-only");
                                        });
                                }
                            });
                    }
                });
            }

            // Card 3: Pending incoming account transfers
            b.div(root)
                .attr("data-aeon-part", "pending-transfers-card")
                .inline_style(CARD_STYLE)
                .children(|b, card| {
                    let (count_text, count_tone) = match &pending_transfers {
                        Ok(list) if !list.is_empty() => (list.len().to_string(), "warn"),
                        Ok(_) => ("0".to_string(), "muted"),
                        Err(_) => ("Error".to_string(), "danger"),
                    };
                    b.div(card).inline_style(CARD_HEAD_STYLE).children(|b, head| {
                        b.h3(head)
                            .inline_style(CARD_TITLE_STYLE)
                            .text("Pending incoming account transfers");
                        b.span(head)
                            .inline_style(vault_badge_style(count_tone))
                            .text(count_text);
                    });

                    match pending_transfers {
                        Err(err) => {
                            b.div(card)
                                .inline_style("padding:10px 12px;border-radius:10px;border:1px solid rgba(239,68,68,0.3);background:rgba(239,68,68,0.1);font-size:12px;line-height:1.4;color:var(--hc-danger,#ef4444);")
                                .text(err);
                        }
                        Ok(pending) if pending.is_empty() => {
                            b.div(card)
                                .attr("data-aeon-part", "empty")
                                .inline_style(EMPTY_BOX_STYLE)
                                .children(|b, empty| {
                                    b.span(empty)
                                        .inline_style("font-size:13px;font-weight:600;color:var(--hc-text,#f5f5f7);")
                                        .text("No pending incoming transfers");
                                    b.span(empty)
                                        .inline_style("font-size:12px;line-height:1.4;opacity:0.7;")
                                        .text("Account transfers sent by another identity wait here for your explicit Accept or Decline decision. They never auto-activate.");
                                });
                        }
                        Ok(pending) => {
                            b.div(card)
                                .inline_style("display:flex;flex-direction:column;gap:8px;width:100%;min-width:0;")
                                .children(|b, list| {
                                    for offer in pending {
                                        let from_short = vault_short_key(&offer.from_identity_key);
                                        let summary = offer
                                            .asset_summary
                                            .as_deref()
                                            .unwrap_or("No asset summary provided");
                                        b.div(list)
                                            .attr("data-aeon-part", "transfer-offer")
                                            .inline_style("display:flex;flex-direction:column;gap:10px;padding:12px 14px;border-radius:10px;border:1px solid var(--hc-border,rgba(148,163,184,0.22));background:var(--hc-sunken-soft,rgba(0,0,0,0.14));")
                                            .children(|b, offer_card| {
                                                b.div(offer_card)
                                                    .inline_style(CARD_HEAD_STYLE)
                                                    .children(|b, oh| {
                                                        b.span(oh)
                                                            .inline_style("font-size:13px;font-weight:600;color:var(--hc-text,#f5f5f7);")
                                                            .text(offer.account_name.clone());
                                                        b.span(oh)
                                                            .inline_style(vault_badge_style("warn"))
                                                            .text("Pending approval");
                                                    });
                                                b.p(offer_card)
                                                    .inline_style("margin:0;font-size:12px;line-height:1.4;opacity:0.78;")
                                                    .text(format!("From {from_short} · {summary}"));
                                                b.div(offer_card)
                                                    .inline_style("display:flex;gap:8px;flex-wrap:wrap;")
                                                    .children(|b2, row| {
                                                        let accept_id = b2
                                                            .button(row)
                                                            .class("btn btn-primary")
                                                            .clickable()
                                                            .text("Accept")
                                                            .finish();
                                                        actions.on_click(
                                                            accept_id,
                                                            TreeAction::DecideIncomingTransfer {
                                                                transfer_id: offer.transfer_id.clone(),
                                                                accept: true,
                                                            },
                                                        );
                                                        let decline_id = b2
                                                            .button(row)
                                                            .class("btn btn-ghost")
                                                            .clickable()
                                                            .text("Decline")
                                                            .finish();
                                                        actions.on_click(
                                                            decline_id,
                                                            TreeAction::DecideIncomingTransfer {
                                                                transfer_id: offer.transfer_id.clone(),
                                                                accept: false,
                                                            },
                                                        );
                                                    });
                                            });
                                    }
                                });
                        }
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Developer Keys (`NavChild::DevKeys`)
// ---------------------------------------------------------------------------

const DEV_KEY_MASKED_SECRET: &str = "••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevKeysPendingAction {
    CopyConfig(u32),
    CopyPrivateKey(u32),
    RevealPrivateKey(u32),
    RevokeCert(u32),
    Recover(u32),
    Remove(u32),
    RemoveLegacyStub(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevKeysRenameTarget {
    Key(u32),
    LegacyStub(String),
}

pub struct DevKeysState {
    pub panel_machine: MachineHost<DevKeysPanelMachine>,
    pub action_machine: MachineHost<AsyncActionMachine>,
    pub pending_action: Option<DevKeysPendingAction>,
    pub renaming_target: Option<DevKeysRenameTarget>,
    pub rename_draft: String,
    pub copied_target: Option<String>,
    pub copied_gen: u64,
}

impl Default for DevKeysState {
    fn default() -> Self {
        Self {
            panel_machine: MachineHost::default(),
            action_machine: MachineHost::default(),
            pending_action: None,
            renaming_target: None,
            rename_draft: String::new(),
            copied_target: None,
            copied_gen: 0,
        }
    }
}

impl DevKeysState {
    pub fn action_state_attr(&self) -> &'static str {
        match self.action_machine.state() {
            AsyncActionState::Idle => "idle",
            AsyncActionState::Confirming => "confirming",
            AsyncActionState::Busy => "busy",
            AsyncActionState::Failure => "failure",
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.action_machine.state(), AsyncActionState::Busy)
    }

    pub fn running_action(&self, name: &str) -> bool {
        self.is_busy() && self.action_machine.context().action.as_deref() == Some(name)
    }

    pub fn cert_key(&self) -> Option<u32> {
        if *self.panel_machine.state() == DevKeysPanelState::Inspecting {
            self.panel_machine.context().cert_key
        } else {
            None
        }
    }

    pub fn revealed_key(&self) -> Option<u32> {
        self.panel_machine.context().revealed_key
    }

    /// Clear revealed secrets, stale confirmation modals, and transient drafts
    /// when navigating away, locking, or pressing Escape.
    pub fn clear_ephemeral(&mut self) {
        self.panel_machine.send(handcash_machines::dev_keys_panel::DevKeysPanelEvent::HideReveal);
        if *self.panel_machine.state() == DevKeysPanelState::Inspecting {
            self.panel_machine.send(handcash_machines::dev_keys_panel::DevKeysPanelEvent::CloseCert);
        }
        self.pending_action = None;
        self.renaming_target = None;
        self.rename_draft.clear();
        if matches!(self.action_machine.state(), AsyncActionState::Confirming) {
            self.action_machine.send(handcash_machines::async_action::AsyncActionEvent::Cancel);
        }
        self.copied_target = None;
        self.copied_gen = self.copied_gen.wrapping_add(1);
    }
}

fn format_dev_primary(sats: u64, vm: &DashboardViewModel<'_>) -> String {
    match vm.currency {
        DisplayCurrency::Bsv => format_bsv(sats),
        DisplayCurrency::Usd => vm
            .fx
            .format_sats(sats, vm.fiat_code)
            .unwrap_or_else(|| format!("{sats} sats")),
    }
}

pub fn project_dev_keys_panel(
    builder: &mut TreeBuilder<'_>,
    panel: NodeId,
    vm: &DashboardViewModel<'_>,
    actions: &mut ActionRegistry,
) {
    let keys: Vec<DevKeyView> = list_dev_keys(vm.services)
        .into_iter()
        .filter(|k| {
            let is_revoked = k.certificate.as_ref().is_some_and(|c| !c.active);
            if !is_revoked {
                return true;
            }
            // Keep a revoked key visible unless storage confirms it is completely empty.
            match k.wallet.as_ref() {
                None => false,
                Some(w) => match &w.status {
                    DevWalletStatus::Ready { summary } => {
                        summary.money > 0 || summary.items > 0 || summary.tokens > 0
                    }
                    DevWalletStatus::Loading
                    | DevWalletStatus::Settling { .. }
                    | DevWalletStatus::Unreachable { .. } => true,
                },
            }
        })
        .collect();
    let panel_state = vm.dev_keys.panel_machine.state().as_str();
    let action_state = vm.dev_keys.action_state_attr();
    let inspect_key = vm.dev_keys.cert_key();
    let revealed_key = vm.dev_keys.revealed_key();
    let busy = vm.dev_keys.is_busy();
    let now = crate::state::now_ms();

    builder
        .div(panel)
        .class("nav-section-body settings-detail settings-scroll")
        .scope("dev-keys")
        .state(panel_state)
        .children(|b, root| {
            b.div(root)
                .attr("data-aeon-part", "header")
                .children(|b, hdr| {
                    b.div(hdr)
                        .attr("data-aeon-part", "header-copy")
                        .children(|b, copy| {
                            b.h2(copy)
                                .attr("data-aeon-part", "title")
                                .text("Developer keys");
                            b.p(copy)
                                .attr("data-aeon-part", "explainer")
                                .text("Isolated server wallets with revocable BRC-52 certificates. Servers spend only what you fund and never see your identity key.");
                        });
                    b.div(hdr)
                        .attr("data-aeon-part", "header-actions")
                        .children(|b, hdr_actions| {
                            let create_hdr = b
                                .button(hdr_actions)
                                .class("btn btn-primary")
                                .clickable()
                                .text(if vm.dev_keys.running_action("create") {
                                    "Creating…"
                                } else {
                                    "New key"
                                })
                                .finish();
                            if !busy {
                                actions.on_click(create_hdr, TreeAction::DevKeyCreate);
                            }
                        });
                });

            if keys.is_empty() {
                b.div(root)
                    .class("empty-state")
                    .attr("data-aeon-part", "empty")
                    .children(|b, empty| {
                        b.h3(empty).text("No developer keys yet");
                        b.p(empty)
                            .text("Create a server key to provision an isolated wallet, a revocable BRC-52 certificate, and a ready-to-paste .env config.");
                        let create_btn = b
                            .button(empty)
                            .class("btn btn-primary")
                            .clickable()
                            .text(if vm.dev_keys.running_action("create") {
                                "Creating…"
                            } else {
                                "Create developer key"
                            })
                            .finish();
                        if !busy {
                            actions.on_click(create_btn, TreeAction::DevKeyCreate);
                        }
                    });
            } else {
                let wallet_statuses: Vec<&DevWalletStatus> = keys
                    .iter()
                    .filter_map(|k| k.wallet.as_ref().map(|w| &w.status))
                    .collect();
                let active_certs = keys
                    .iter()
                    .filter(|k| k.certificate.as_ref().is_some_and(|c| c.active))
                    .count();
                let held_list: Vec<Option<&crate::dev_keys::DevWalletSummary>> = wallet_statuses
                    .iter()
                    .map(|s| dev_wallet_holdings(s))
                    .collect();
                let reading = wallet_statuses
                    .iter()
                    .enumerate()
                    .any(|(i, s)| held_list[i].is_none() && !matches!(s, DevWalletStatus::Unreachable { .. }));
                let unreachable = held_list.iter().filter(|h| h.is_none()).count();
                let total_money: u64 = held_list
                    .iter()
                    .filter_map(|h| h.map(|s| s.money))
                    .sum();
                let held_text = if reading {
                    "Reading…".to_string()
                } else if unreachable == wallet_statuses.len() && !wallet_statuses.is_empty() {
                    "—".to_string()
                } else {
                    format_dev_primary(total_money, vm)
                };

                b.div(root)
                    .class("dev-wallet-metrics")
                    .attr("data-aeon-part", "overview")
                    .children(|b, strip| {
                        b.div(strip).attr("data-aeon-part", "chip").children(|b, chip| {
                            b.span(chip).attr("data-aeon-part", "value").text(keys.len().to_string());
                            b.span(chip).attr("data-aeon-part", "label").text(format!(
                                "{} · {} {}",
                                if keys.len() == 1 { "Key" } else { "Keys" },
                                wallet_statuses.len(),
                                if wallet_statuses.len() == 1 { "wallet" } else { "wallets" }
                            ));
                        });
                        b.div(strip).attr("data-aeon-part", "chip").children(|b, chip| {
                            b.span(chip).attr("data-aeon-part", "value").text(active_certs.to_string());
                            b.span(chip).attr("data-aeon-part", "label").text(if active_certs == 1 {
                                "Active cert"
                            } else {
                                "Active certs"
                            });
                        });
                        b.div(strip).attr("data-aeon-part", "chip").children(|b, chip| {
                            b.span(chip).attr("data-aeon-part", "value").text(held_text);
                            b.span(chip).attr("data-aeon-part", "label").text("Held by servers");
                        });
                    });

                b.ul(root)
                    .attr("data-aeon-part", "keys")
                    .state(action_state)
                    .children(|b, ul| {
                        for key in &keys {
                            project_dev_key_card(
                                b,
                                ul,
                                key,
                                vm,
                                inspect_key,
                                revealed_key,
                                busy,
                                now,
                                actions,
                            );
                        }
                    });
            }

            if let Some(ref confirm) = vm.dev_keys.action_machine.context().confirm {
                crate::native_ui::permissions::project_confirm_permission_modal(
                    b,
                    root,
                    "Developer keys",
                    confirm.title.clone(),
                    confirm.body.clone(),
                    confirm.cancel_label.clone().unwrap_or_else(|| "Cancel".into()),
                    confirm.confirm_label.clone(),
                    confirm.danger,
                    action_state,
                    TreeAction::DevKeyCancelConfirm,
                    TreeAction::DevKeyConfirmAction,
                    actions,
                );
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn project_dev_key_card(
    b: &mut TreeBuilder<'_>,
    ul: NodeId,
    key: &DevKeyView,
    vm: &DashboardViewModel<'_>,
    inspect_key: Option<u32>,
    revealed_key: Option<u32>,
    busy: bool,
    now: i64,
    actions: &mut ActionRegistry,
) {
    let card_state = match &key.wallet {
        Some(w) => match w.status {
            DevWalletStatus::Loading => "loading",
            DevWalletStatus::Ready { .. } => "ready",
            DevWalletStatus::Settling { .. } => "settling",
            DevWalletStatus::Unreachable { .. } => "unreachable",
        },
        None => "sign-only",
    };
    let wallet_badge = key.wallet.as_ref().map(|w| match w.status {
        DevWalletStatus::Loading => ("Syncing", "loading"),
        DevWalletStatus::Ready { .. } => ("Active", "active"),
        DevWalletStatus::Settling { .. } => ("Settling", "settling"),
        DevWalletStatus::Unreachable { .. } => ("Unreachable", "unreachable"),
    });
    let title = dev_key_title(key);
    let has_custom_label = key.legacy_stub.is_none() && key.label.is_some();
    let is_renaming = match (&vm.dev_keys.renaming_target, &key.legacy_stub) {
        (Some(DevKeysRenameTarget::LegacyStub(id)), Some(stub)) => id == &stub.id,
        (Some(DevKeysRenameTarget::Key(n)), None) => *n == key.n,
        _ => false,
    };
    let sign_badge = dev_key_sign_label(key);
    let created_str = if key.created_at > 0 {
        Some(crate::state::format_relative_time(key.created_at, now))
    } else {
        None
    };
    let is_revealed = revealed_key == Some(key.n) && key.legacy_stub.is_none();
    let copied_target = vm.dev_keys.copied_target.as_deref();
    let priv_target = format!("priv:{}", key.n);
    let env_target = format!("env:{}", key.n);
    let priv_copied = copied_target == Some(priv_target.as_str());
    let env_copied = copied_target == Some(env_target.as_str());

    b.li(ul)
        .attr("data-aeon-part", "key")
        .state(card_state)
        .children(|b, li| {
            b.div(li)
                .attr("data-aeon-part", "key-head")
                .children(|b, head| {
                    b.div(head)
                        .attr("data-aeon-part", "key-title")
                        .children(|b, left| {
                            if is_renaming {
                                b.div(left)
                                    .attr("data-aeon-part", "key-rename")
                                    .children(|b, ren| {
                                        let input_id = b
                                            .input(ren)
                                            .attr("type", "text")
                                            .attr("placeholder", if key.legacy_stub.is_some() { "Key label" } else { "Optional label (blank resets)" })
                                            .attr("aria-label", format!("Rename {title}"))
                                            .input_value(vm.dev_keys.rename_draft.clone())
                                            .finish();
                                        actions.on_input(input_id, InputField::DevKeyLabel);
                                        actions.on_submit(input_id, TreeAction::DevKeySaveRename);
                                        let save_btn = b
                                            .button(ren)
                                            .class("btn btn-primary")
                                            .clickable()
                                            .text("Save")
                                            .finish();
                                        actions.on_click(save_btn, TreeAction::DevKeySaveRename);
                                        let cancel_btn = b
                                            .button(ren)
                                            .class("btn btn-ghost")
                                            .clickable()
                                            .text("Cancel")
                                            .finish();
                                        actions.on_click(cancel_btn, TreeAction::DevKeyCancelRename);
                                    });
                            } else {
                                b.h3(left).text(title.clone());
                            }
                            if has_custom_label || created_str.is_some() {
                                b.div(left)
                                    .attr("data-aeon-part", "key-meta")
                                    .children(|b, meta| {
                                        if has_custom_label {
                                            b.span(meta).text(format!("Key {}", key.n));
                                        }
                                        if let Some(ref created) = created_str {
                                            b.span(meta).text(created.clone());
                                        }
                                    });
                            }
                        });
                    b.div(head)
                        .attr("data-aeon-part", "capabilities")
                        .children(|b, caps| {
                            if let Some((label, st)) = wallet_badge {
                                b.span(caps)
                                    .attr("data-aeon-part", "capability")
                                    .state(st)
                                    .text(label);
                            }
                            if let Some(ref s) = sign_badge {
                                b.span(caps)
                                    .attr("data-aeon-part", "capability")
                                    .state("signing")
                                    .text(s.clone());
                            }
                            if let Some(ref cert) = key.certificate {
                                b.span(caps)
                                    .attr("data-aeon-part", "capability")
                                    .state(if cert.active { "certificate" } else { "revoked" })
                                    .text(if cert.active { "BRC-52" } else { "Revoked" });
                            }
                            if key.legacy_stub.is_some() {
                                b.span(caps).attr("data-aeon-part", "capability").text("Legacy");
                            }
                        });
                });

            if let Some(ref wallet) = key.wallet {
                let held = dev_wallet_holdings(&wallet.status);
                let bal_text = match held {
                    Some(s) => format_dev_primary(s.money, vm),
                    None => match wallet.status {
                        DevWalletStatus::Settling { funding, .. } if funding > 0 => {
                            format_dev_primary(funding, vm)
                        }
                        DevWalletStatus::Unreachable { .. } => "—".into(),
                        _ => "…".into(),
                    },
                };
                let items_text = held.map(|s| s.items.to_string()).unwrap_or_else(|| "—".into());
                let tokens_text = held.map(|s| s.tokens.to_string()).unwrap_or_else(|| "—".into());
                b.div(li).class("dev-wallet-metrics").children(|b, strip| {
                    b.div(strip).attr("data-aeon-part", "chip").children(|b, chip| {
                        b.span(chip).attr("data-aeon-part", "value").text(bal_text);
                        b.span(chip).attr("data-aeon-part", "label").text("Balance");
                    });
                    b.div(strip).attr("data-aeon-part", "chip").children(|b, chip| {
                        b.span(chip).attr("data-aeon-part", "value").text(items_text);
                        b.span(chip).attr("data-aeon-part", "label").text("Items");
                    });
                    b.div(strip).attr("data-aeon-part", "chip").children(|b, chip| {
                        b.span(chip).attr("data-aeon-part", "value").text(tokens_text);
                        b.span(chip).attr("data-aeon-part", "label").text("Tokens");
                    });
                });
                b.p(li)
                    .attr("data-aeon-part", "key-note")
                    .state(wallet.status.kind_str())
                    .text(dev_key_wallet_note(&wallet.status, &wallet.storage_host));
            } else if key.legacy_stub.is_some() {
                b.p(li)
                    .attr("data-aeon-part", "key-note")
                    .text("Legacy developer key record preserved from earlier Rust build.");
            } else {
                b.p(li)
                    .attr("data-aeon-part", "key-note")
                    .text(dev_key_sign_note(key));
            }

            if let Some(ref pk) = key.public_key {
                let pub_target = format!("pub:{pk}");
                let pub_copied = copied_target == Some(pub_target.as_str());
                let pk_dom_id = if let Some(ref stub) = key.legacy_stub {
                    format!("dev-key-pubkey-stub-{}", stub.id)
                } else {
                    format!("dev-key-pubkey-{}", key.n)
                };
                b.div(li)
                    .attr("data-aeon-part", "credentials")
                    .children(|b, creds| {
                        b.div(creds)
                            .attr("data-aeon-part", "credential-row")
                            .children(|b, row| {
                                b.div(row)
                                    .attr("data-aeon-part", "credential-head")
                                    .children(|b, head| {
                                        b.span(head)
                                            .attr("data-aeon-part", "credential-label")
                                            .text("Public key");
                                        b.div(head)
                                            .attr("data-aeon-part", "credential-actions")
                                            .children(|b, act| {
                                                let copy_pub = b
                                                    .button(act)
                                                    .attr("data-aeon-part", "credential-btn")
                                                    .state(if pub_copied { "copied" } else { "idle" })
                                                    .clickable()
                                                    .text(if pub_copied { "Copied" } else { "Copy" })
                                                    .finish();
                                                actions.on_click(copy_pub, TreeAction::DevKeyCopyPubkey(pk.clone()));
                                            });
                                    });
                                b.input(row)
                                    .attr("id", pk_dom_id)
                                    .attr("type", "text")
                                    .attr("readonly", "")
                                    .attr("data-aeon-part", "credential-value")
                                    .attr("aria-label", format!("{title} public key"))
                                    .input_value(pk.clone())
                                    .finish();
                            });

                        if key.legacy_stub.is_none() {
                            let revealed_secret = is_revealed
                                .then(|| crate::dev_keys::export_dev_key_private_key(vm.services, key.n).ok())
                                .flatten();
                            let showing_secret = revealed_secret.is_some();
                            let secret_val = revealed_secret
                                .unwrap_or_else(|| DEV_KEY_MASKED_SECRET.to_string());
                            b.div(creds)
                                .attr("data-aeon-part", "credential-row")
                                .children(|b, row| {
                                    b.div(row)
                                        .attr("data-aeon-part", "credential-head")
                                        .children(|b, head| {
                                            b.span(head)
                                                .attr("data-aeon-part", "credential-label")
                                                .text("SERVER_PRIVATE_KEY");
                                            b.div(head)
                                                .attr("data-aeon-part", "credential-actions")
                                                .children(|b, act| {
                                                    let rev_btn = b
                                                        .button(act)
                                                        .attr("data-aeon-part", "credential-btn")
                                                        .clickable()
                                                        .text(if showing_secret { "Hide" } else { "Reveal" })
                                                        .finish();
                                                    actions.on_click(rev_btn, TreeAction::DevKeyToggleReveal(key.n));
                                                    let copy_sk = b
                                                        .button(act)
                                                        .attr("data-aeon-part", "credential-btn")
                                                        .state(if priv_copied { "copied" } else { "idle" })
                                                        .clickable()
                                                        .text(if priv_copied { "Copied" } else { "Copy key" })
                                                        .finish();
                                                    if !busy {
                                                        actions.on_click(copy_sk, TreeAction::DevKeyCopyPrivateKey(key.n));
                                                    }
                                                });
                                        });
                                    b.input(row)
                                        .attr("id", format!("dev-key-secret-{}", key.n))
                                        .attr("type", if showing_secret { "text" } else { "password" })
                                        .attr("readonly", "")
                                        .attr("data-aeon-part", "credential-value")
                                        .state(if showing_secret { "revealed" } else { "masked" })
                                        .attr("aria-label", format!("Key {} SERVER_PRIVATE_KEY", key.n))
                                        .input_value(secret_val)
                                        .finish();
                                });
                        }
                    });
            }

            if let Some(ref cert) = key.certificate {
                let cert_expanded = inspect_key == Some(key.n) && key.legacy_stub.is_none();
                let cert_state = if cert.active { "active" } else { "revoked" };
                b.div(li)
                    .attr("data-aeon-part", "cert")
                    .state(cert_state)
                    .children(|b, cert_box| {
                        b.div(cert_box)
                            .attr("data-aeon-part", "cert-bar")
                            .children(|b, bar| {
                                b.div(bar)
                                    .attr("data-aeon-part", "cert-summary")
                                    .children(|b, sum| {
                                        b.span(sum).attr("data-aeon-part", "cert-dot").state(cert_state);
                                        b.span(sum).attr("data-aeon-part", "cert-title").text("BRC-52 certificate");
                                        b.span(sum)
                                            .attr("data-aeon-part", "cert-status")
                                            .state(cert_state)
                                            .text(if cert.active { "Active" } else { "Revoked" });
                                    });
                                let toggle_btn = b
                                    .button(bar)
                                    .attr("data-aeon-part", "cert-toggle")
                                    .clickable()
                                    .text(if cert_expanded { "Hide details" } else { "Certificate details" })
                                    .finish();
                                actions.on_click(toggle_btn, TreeAction::DevKeyToggleCert(key.n));
                            });
                        if cert_expanded {
                            b.p(cert_box)
                                .attr("data-aeon-part", "cert-details")
                                .text(format!(
                                    "Serial: {} · Certifier: {} · Scope: Isolated server wallet",
                                    dev_key_short_pubkey(&cert.serial_number),
                                    dev_key_short_pubkey(&cert.certifier)
                                ));
                        }
                    });
            }
            if key.wallet.is_some() && key.sign.as_ref().is_some_and(|s| s.active) && key.public_key.is_some() {
                b.p(li)
                    .attr("data-aeon-part", "key-note")
                    .state("sign-risk")
                    .text(dev_key_sign_note(key));
            }

            b.div(li)
                .attr("data-aeon-part", "key-actions")
                .children(|b, row| {
                    if let Some(ref stub) = key.legacy_stub {
                        if !is_renaming {
                            let ren_btn = b
                                .button(row)
                                .class("btn btn-ghost")
                                .clickable()
                                .text("Rename")
                                .finish();
                            actions.on_click(ren_btn, TreeAction::DevKeyStartRenameLegacyStub(stub.id.clone()));
                        }
                        let copy_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Copy key")
                            .finish();
                        actions.on_click(copy_btn, TreeAction::DevKeyCopyPubkey(stub.public_key.clone()));
                        let rm_btn = b
                            .button(row)
                            .class("btn btn-danger")
                            .clickable()
                            .text("Remove")
                            .finish();
                        if !busy {
                            actions.on_click(rm_btn, TreeAction::DevKeyRequestRemoveLegacyStub(stub.id.clone()));
                        }
                        return;
                    }

                    if !is_renaming {
                        let ren_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Rename")
                            .finish();
                        if !busy {
                            actions.on_click(ren_btn, TreeAction::DevKeyStartRename(key.n));
                        }
                    }

                    let copy_btn = b
                        .button(row)
                        .class(if key.wallet.is_some() { "btn btn-ghost" } else { "btn btn-primary" })
                        .state(if env_copied { "copied" } else { "idle" })
                        .clickable()
                        .text(if env_copied {
                            "Copied"
                        } else if vm.dev_keys.running_action("copy") {
                            "Copying…"
                        } else {
                            "Copy .env"
                        })
                        .finish();
                    if key.public_key.is_some() && !busy {
                        actions.on_click(copy_btn, TreeAction::DevKeyCopyEnv(key.n));
                    }
                    if key.wallet.is_some() {
                        let fund_btn = b
                            .button(row)
                            .class("btn btn-primary")
                            .clickable()
                            .text("Fund")
                            .finish();
                        if key.public_key.is_some() && !busy {
                            actions.on_click(fund_btn, TreeAction::DevKeyStartFund(key.n));
                        }
                    }
                    if key.certificate.as_ref().is_some_and(|c| c.active) {
                        let rev_btn = b
                            .button(row)
                            .class("btn btn-danger")
                            .attr("data-aeon-part", "revoke")
                            .clickable()
                            .text(if vm.dev_keys.running_action("revoke") { "Revoking…" } else { "Revoke" })
                            .finish();
                        if !busy {
                            actions.on_click(rev_btn, TreeAction::DevKeyRequestRevokeCert(key.n));
                        }
                    }
                    if dev_key_recoverable(key) {
                        let rec_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text(if vm.dev_keys.running_action("recover") { "Recovering…" } else { "Recover" })
                            .finish();
                        if key.public_key.is_some() && !busy {
                            actions.on_click(rec_btn, TreeAction::DevKeyRequestRecover(key.n));
                        }
                    }
                    if let Some(ref wallet) = key.wallet {
                        let ref_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text(if wallet.refreshing { "Refreshing…" } else { "Refresh" })
                            .finish();
                        if key.public_key.is_some() && !busy && !wallet.refreshing {
                            actions.on_click(ref_btn, TreeAction::DevKeyRefresh(key.n));
                        }
                    }
                    if dev_key_removable(key) {
                        let rm_btn = b
                            .button(row)
                            .class("btn btn-danger")
                            .attr("data-aeon-part", "remove")
                            .clickable()
                            .text(if vm.dev_keys.running_action("remove") { "Removing…" } else { "Remove" })
                            .finish();
                        if !busy {
                            actions.on_click(rm_btn, TreeAction::DevKeyRequestRemove(key.n));
                        }
                    }
                });
        });
}
