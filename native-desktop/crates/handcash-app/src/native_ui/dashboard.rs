// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of the unlocked HandCash Dashboard:
//! titlebar, wallet hero, balance toggle, Send/Receive actions, 6-section nav stage
//! (`Activity`, `Apps`, `Collectables`, `Friends`, `Identity`, `Settings`), and side column.

use crate::machines::{DisplayCurrency, FiatCode, NavChild, NavSection, ToastNotice};
use crate::native_ui::bootstrap::project_brand_header;
use crate::native_ui::panels::{
    project_burn_collectables, project_collectable_detail, project_collectables_section,
    project_dev_keys_panel, project_messages_panel, project_send_collectables,
    project_setting_subpage, project_settings_section, project_swap_detail, project_swap_offers,
    project_swap_panel, CollectablesState, DevKeysState, DevicesState, LegacyImportState,
    MessagesState, SettingsSubState, SwapDraft,
};
use crate::native_ui::{project_text_overflow, ActionRegistry, InputField, TreeAction};
use crate::state::{format_bsv, now_ms, AppServices, FxRates, LabFeature, SessionSummary, WalletSnapshot};
use crate::theme::AppearancePreference;
use aeon_native::{ImageAttr, NodeId, TreeBuilder};

#[derive(Debug, Clone, Default)]
pub struct SendDraft {
    pub recipient: String,
    pub amount_sats: String,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct IdentityHandleDraft {
    pub input: String,
    pub busy: bool,
    pub status: Option<String>,
    pub error: Option<String>,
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
    pub logo: Option<ImageAttr>,
}

fn short_identity(profile: &SessionSummary) -> String {
    let ik = profile.identity_key.trim();
    if ik.len() > 16 {
        format!("{}…{}", &ik[..8], &ik[ik.len() - 6..])
    } else if !profile.handle.is_empty() {
        format!("${}", profile.handle)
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
    let fiat_label = vm
        .fx
        .format_sats(vm.snap.balance.displayed_sats, vm.fiat_code)
        .unwrap_or_else(|| format!("{}0.00", vm.fiat_code.symbol()));
    let primary_balance = match vm.currency {
        DisplayCurrency::Bsv => bsv_label.clone(),
        DisplayCurrency::Usd => fiat_label.clone(),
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
                            let status_label = if vm.snap.bridge_online {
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
                                                    .text(fiat_label.clone());
                                            });
                                        b.div(hero)
                                            .class("wallet-hero-main")
                                            .inline_style("display:flex;flex-direction:row;align-items:center;justify-content:space-between;gap:12px;width:100%;min-width:0;")
                                            .children(|b, main| {
                                                let bal_id = b
                                                    .button(main)
                                                    .class("balance-hero-btn")
                                                    .clickable()
                                                    .text(primary_balance.clone())
                                                    .finish();
                                                actions.on_click(bal_id, TreeAction::ToggleCurrency);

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
                                    });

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
                                        b.h3(card).inline_style("margin:0;font-size:14px;").text("Bitcoin SV");
                                        b.p(card)
                                            .inline_style("margin:0;font-size:13px;opacity:0.8;")
                                            .text(format!("Balance: {bsv_label}"));
                                        b.p(card)
                                            .inline_style("margin:0;font-size:13px;opacity:0.75;")
                                            .text(format!("Fiat ({}): {fiat_label}", vm.fiat_code.iso()));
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
                let recv_addr = vm
                    .services
                    .derive_account_coin_address(crate::machines::MarketCoin::Bsv)
                    .unwrap_or_else(|_| vm.profile.address.clone());
                b.h2(panel).inline_style("margin:0;font-size:16px;").text("Receive");
                b.p(panel)
                    .inline_style("margin:0;font-size:13px;opacity:0.8;")
                    .text(format!("Address: {recv_addr}"));
                b.p(panel)
                    .inline_style("margin:0;font-size:12px;opacity:0.7;")
                    .text(format!("Identity: {}", vm.profile.identity_key));
            }
            NavChild::Send(_) => {
                b.h2(panel).inline_style("margin:0;font-size:16px;").text("Send BSV");
                let rec_id = b
                    .input(panel)
                    .class("field-input")
                    .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                    .attr("type", "text")
                    .attr("placeholder", "Recipient handle, paymail, or address")
                    .attr("aria-label", "Recipient")
                    .input_value(vm.send_draft.recipient.clone())
                    .listener("input")
                    .finish();
                actions.on_input(rec_id, InputField::SendRecipient);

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
            if vm.snap.activity.is_empty() {
                b.p(panel)
                    .class("empty-state")
                    .inline_style("opacity:0.75;font-size:13px;")
                    .text("No activity yet.");
            } else {
                let now = now_ms();
                b.ul(panel).class("history-list").children(|b, ul| {
                    for row in vm.snap.activity.iter().take(25) {
                        let meta = vm.snap.activity_meta.get(&row.activity_id);
                        let subtitle = crate::ui::activity::activity_row_subtitle(row, meta);
                        let title = crate::ui::activity::activity_row_title(row, meta);
                        let amount_str = crate::ui::activity::signed_amount_label(
                            row,
                            meta,
                            vm.currency,
                            vm.fiat_code,
                            vm.fx,
                        );
                        let when_str = crate::ui::activity::activity_row_state_label(row, meta)
                            .unwrap_or_else(|| {
                                let w = crate::ui::activity::format_activity_when(row.sort_ts_ms, now);
                                if w != "—" { w } else { String::new() }
                            });
                        b.li(ul)
                            .scope("activity-row")
                            .state(&row.status)
                            .children(|b, li| {
                                b.div(li)
                                    .class("history-row")
                                    .inline_style("display:flex;flex-direction:row;align-items:center;justify-content:space-between;gap:12px;width:100%;min-width:0;box-sizing:border-box;")
                                    .children(|b, row_el| {
                                        b.div(row_el)
                                            .class("history-body history-progress-body")
                                            .inline_style("display:flex;flex-direction:column;flex:1 1 0;min-width:0;gap:2px;")
                                            .children(|b, body| {
                                                project_text_overflow(b, body, "history-title", &title, 28);
                                                if let Some(ref sub) = subtitle {
                                                    project_text_overflow(b, body, "history-when", sub, 32);
                                                }
                                            });
                                        b.div(row_el)
                                            .class("history-amount-block")
                                            .inline_style("display:flex;flex-direction:column;align-items:flex-end;flex-shrink:0;gap:2px;")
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
                            });
                    }
                });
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
                    .inline_style("display:grid;grid-template-columns:repeat(auto-fill, 72px);gap:6px;padding:12px;margin:0;list-style:none;width:100%;min-width:0;box-sizing:border-box;")
                    .children(|b, ul| {
                        for app in apps.iter().take(25) {
                            let label = if app.name.is_empty() {
                                app.origin.as_str()
                            } else {
                                app.name.as_str()
                            };
                            b.li(ul)
                                .attr("data-aeon-part", "cell")
                                .state("idle")
                                .inline_style("width:72px;height:72px;aspect-ratio:1 / 1;min-width:0;box-sizing:border-box;")
                                .children(|b, cell| {
                                    b.button(cell)
                                        .attr("data-aeon-part", "tile")
                                        .attr("data-kind", "peer")
                                        .attr("aria-label", label)
                                        .inline_style("width:100%;height:100%;min-width:72px;min-height:72px;aspect-ratio:1 / 1;display:flex;align-items:center;justify-content:center;padding:6px;box-sizing:border-box;")
                                        .clickable()
                                        .children(|b, tile| {
                                            project_text_overflow(b, tile, "app-launcher-tile-label", label, 8);
                                        });
                                });
                        }
                    });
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
            }
        }
        NavSection::Identity => {
            let claimed_handle = vm.services.claimed_handle_for(
                &vm.profile.chain,
                vm.profile.account_index,
                &vm.profile.identity_key,
            );
            let pending_purchases = crate::handle_market_native::list_pending_handle_purchases(
                vm.services,
                vm.profile,
            );
            let handle_display = claimed_handle
                .clone()
                .unwrap_or_else(|| "No handle claimed yet".to_string());
            let network_label = if vm.profile.chain == "main" {
                "Bitcoin SV Mainnet"
            } else {
                "Bitcoin SV Testnet"
            };
            b.h2(panel).inline_style("margin:0;font-size:16px;").text("Identity");
            b.p(panel).text(format!("Handle: {handle_display}"));
            b.p(panel).text(format!("Network: {network_label}"));
            b.p(panel).text(format!("Identity key: {}", vm.profile.identity_key));
            b.p(panel).text(format!("Pay address: {}", vm.profile.address));
            if claimed_handle.is_none() {
                b.div(panel)
                    .inline_style("display:flex;gap:8px;flex-wrap:wrap;margin-top:8px;")
                    .children(|b, row| {
                        let claim_btn = b
                            .button(row)
                            .class("btn btn-ghost")
                            .clickable()
                            .text("Claim existing handle")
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
                b.div(panel)
                    .class("panel")
                    .attr("data-aeon-part", "buy-handle")
                    .inline_style("display:flex;flex-direction:column;gap:8px;margin-top:12px;padding:12px;")
                    .children(|b, card| {
                        b.h3(card).inline_style("margin:0;font-size:14px;").text("Buy a handle");
                        b.p(card)
                            .class("muted")
                            .text("Priced by length on BRC-CLOUD (free tiers supported). Confirm the quote in the wallet prompt before paying.");
                        b.div(card)
                            .inline_style("display:flex;gap:8px;align-items:center;")
                            .children(|b, row| {
                                let input_id = b
                                    .input(row)
                                    .class("input")
                                    .attr("placeholder", "$yourhandle")
                                    .input_value(vm.identity_handle.input.clone())
                                    .finish();
                                actions.on_input(input_id, InputField::BuyHandle);
                                actions.on_submit(input_id, TreeAction::BuyHandleSubmit);
                                let buy_label = if vm.identity_handle.busy {
                                    "Buying…"
                                } else {
                                    "Buy handle"
                                };
                                let mut buy_btn = b.button(row).class("btn btn-primary");
                                if !vm.identity_handle.busy {
                                    buy_btn = buy_btn.clickable();
                                }
                                let buy_id = buy_btn.text(buy_label).finish();
                                if !vm.identity_handle.busy {
                                    actions.on_click(buy_id, TreeAction::BuyHandleSubmit);
                                }
                            });
                        if let Some(ref st) = vm.identity_handle.status {
                            b.p(card).class("muted").text(st.clone());
                        }
                        if let Some(ref err) = vm.identity_handle.error {
                            b.p(card).class("error").text(err.clone());
                        }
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
