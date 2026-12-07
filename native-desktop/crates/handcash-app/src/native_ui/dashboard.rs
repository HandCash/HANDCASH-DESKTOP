// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of the unlocked HandCash Dashboard:
//! titlebar, wallet hero, balance toggle, Send/Receive actions, 6-section nav stage
//! (`Activity`, `Apps`, `Collectables`, `Friends`, `Identity`, `Settings`), and side column.

use crate::machines::{DisplayCurrency, FiatCode, NavChild, NavSection, ToastNotice};
use crate::native_ui::bootstrap::project_brand_header;
use crate::native_ui::{ActionRegistry, InputField, TreeAction};
use crate::state::{format_bsv, AppServices, FxRates, SessionSummary, WalletSnapshot};
use crate::theme::AppearancePreference;
use aeon_native::{ImageAttr, NodeId, TreeBuilder};

#[derive(Debug, Clone, Default)]
pub struct SendDraft {
    pub recipient: String,
    pub amount_sats: String,
    pub status: Option<String>,
}

pub struct DashboardViewModel<'a> {
    pub services: &'a AppServices,
    pub profile: &'a SessionSummary,
    pub snap: &'a WalletSnapshot,
    pub fx: &'a FxRates,
    pub nav_section: NavSection,
    pub nav_child: &'a Option<NavChild>,
    pub currency: DisplayCurrency,
    pub fiat_code: FiatCode,
    pub appearance: AppearancePreference,
    pub send_draft: &'a SendDraft,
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
                            b.span(bar)
                                .class("status-pill")
                                .attr(
                                    "data-online",
                                    if vm.snap.bridge_online { "true" } else { "false" },
                                )
                                .text(if vm.snap.bridge_online {
                                    "Bridge online"
                                } else {
                                    "Offline"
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
                                            .inline_style("display:flex;align-items:center;justify-content:space-between;gap:12px;")
                                            .children(|b, head| {
                                                b.span(head)
                                                    .class("wallet-hero-identity")
                                                    .text(short_identity(vm.profile));
                                                b.span(head)
                                                    .class("wallet-hero-metric")
                                                    .text(fiat_label.clone());
                                            });
                                        b.div(hero)
                                            .class("wallet-hero-main")
                                            .inline_style("display:flex;flex-direction:column;gap:10px;")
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
                                                        for (idx, sec) in NavSection::ALL.into_iter().enumerate() {
                                                            let is_sel = !has_child && vm.nav_section == sec;
                                                            let before_sel = !has_child
                                                                && NavSection::ALL.get(idx + 1)
                                                                    == Some(&vm.nav_section);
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
                                    b.div(side)
                                        .class("toast-banner")
                                        .role("status")
                                        .inline_style("padding:10px 12px;border-radius:10px;background:rgba(34,197,94,0.14);font-size:13px;")
                                        .text(toast.title.clone());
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
                b.h2(panel).inline_style("margin:0;font-size:16px;").text("Receive");
                b.p(panel)
                    .inline_style("margin:0;font-size:13px;opacity:0.8;")
                    .text(format!("Address: {}", vm.profile.address));
                b.p(panel)
                    .inline_style("margin:0;font-size:12px;opacity:0.7;")
                    .text(format!("Identity: {}", vm.profile.identity_key));
            }
            NavChild::Send(_) => {
                b.h2(panel).inline_style("margin:0;font-size:16px;").text("Send BSV");
                let rec_id = b
                    .input(panel)
                    .class("field-input")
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
                    .attr("type", "text")
                    .attr("placeholder", "Amount (satoshis)")
                    .attr("aria-label", "Amount")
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
                b.ul(panel).class("history-list").children(|b, ul| {
                    for row in vm.snap.activity.iter().take(25) {
                        b.li(ul)
                            .class("history-row")
                            .text(format!("{} ({}) · {} sats", row.kind, row.direction, row.satoshis));
                    }
                });
            }
        }
        NavSection::Apps => {
            let apps = vm.services.list_connected_apps();
            b.h2(panel).inline_style("margin:0;font-size:16px;").text("Connected apps");
            if apps.is_empty() {
                b.p(panel)
                    .class("empty-state")
                    .inline_style("opacity:0.75;font-size:13px;")
                    .text("No connected apps yet.");
            } else {
                b.ul(panel).class("connected-app-list").children(|b, ul| {
                    for app in apps.iter().take(25) {
                        let label = if app.name.is_empty() {
                            app.origin.as_str()
                        } else {
                            app.name.as_str()
                        };
                        b.li(ul).class("connected-app-row").text(label);
                    }
                });
            }
        }
        NavSection::Collectables => {
            b.h2(panel)
                .inline_style("margin:0;font-size:16px;")
                .text(format!("Collectables ({})", vm.snap.items_total));
            if vm.snap.items.is_empty() {
                b.p(panel)
                    .class("empty-state")
                    .inline_style("opacity:0.75;font-size:13px;")
                    .text("No collectables yet.");
            } else {
                b.ul(panel).class("collectables-list").children(|b, ul| {
                    for item in vm.snap.items.iter().take(25) {
                        b.li(ul).text(item.name.clone());
                    }
                });
            }
        }
        NavSection::Friends => {
            let friends = vm.services.list_friends();
            b.h2(panel).inline_style("margin:0;font-size:16px;").text("Friends");
            if friends.is_empty() {
                b.p(panel)
                    .class("empty-state")
                    .inline_style("opacity:0.75;font-size:13px;")
                    .text("No friends yet.");
            } else {
                b.ul(panel).children(|b, ul| {
                    for f in friends.iter().take(25) {
                        b.li(ul).text(f.label.clone());
                    }
                });
            }
        }
        NavSection::Identity => {
            b.h2(panel).inline_style("margin:0;font-size:16px;").text("Identity");
            b.p(panel).text(format!("Handle: {}", vm.profile.handle));
            b.p(panel).text(format!("Identity key: {}", vm.profile.identity_key));
            b.p(panel).text(format!("Pay address: {}", vm.profile.address));
        }
        NavSection::Settings => {
            b.h2(panel).inline_style("margin:0;font-size:16px;").text("Settings");
            b.p(panel).text(format!("Display currency: {}", vm.fiat_code.iso()));
            b.p(panel).text(format!("Theme: {:?}", vm.appearance));
            let theme_btn = b
                .button(panel)
                .class("btn btn-ghost")
                .clickable()
                .text("Cycle theme")
                .finish();
            actions.on_click(theme_btn, TreeAction::CycleAppearance);
            let lock_btn = b
                .button(panel)
                .class("btn btn-ghost")
                .clickable()
                .text("Lock wallet")
                .finish();
            actions.on_click(lock_btn, TreeAction::LockWallet);
        }
    });
}
