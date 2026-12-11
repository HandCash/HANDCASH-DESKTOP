// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of BRC-100 permission modals
//! (`ConnectPermissionModal` and `ActionPermissionModal`) with BRC-73 grant
//! duration selection, Auto-pay settings, and Escape dismissal.

use crate::brc100_native::PendingPermissionModal;
use crate::native_ui::{ActionRegistry, InputField, TreeAction};
use crate::ui::permissions::{
    human_action_copy, CONNECT_GRANTED_SCOPES, DEFAULT_AUTO_PAY_MAX_USD,
    DEFAULT_AUTO_PAY_WINDOW_HOURS, GRANT_DURATIONS,
};
use aeon_native::{NodeId, TreeBuilder};

#[derive(Debug, Clone)]
pub struct PermissionDraft {
    pub request_id: u64,
    pub auto_pay_enabled: bool,
    pub auto_pay_max_usd: String,
    pub auto_pay_window_hours: String,
}

impl Default for PermissionDraft {
    fn default() -> Self {
        Self {
            request_id: 0,
            auto_pay_enabled: false,
            auto_pay_max_usd: DEFAULT_AUTO_PAY_MAX_USD.to_string(),
            auto_pay_window_hours: DEFAULT_AUTO_PAY_WINDOW_HOURS.to_string(),
        }
    }
}

impl PermissionDraft {
    pub fn sync_for_modal(
        &mut self,
        modal: &PendingPermissionModal,
        services: Option<&crate::state::AppServices>,
    ) {
        let (id, origin) = match modal {
            PendingPermissionModal::Connect(v) => (v.id, v.origin.as_str()),
            PendingPermissionModal::Action(v) => (v.id, v.origin.as_str()),
        };
        if self.request_id == id {
            return;
        }
        self.request_id = id;
        if let Some(ap) = services
            .and_then(|svc| svc.get_auto_pay_settings(origin))
            .filter(|a| a.enabled)
        {
            self.auto_pay_enabled = true;
            self.auto_pay_max_usd = ap.max_usd.to_string();
            self.auto_pay_window_hours = ap.window_hours.to_string();
        } else {
            self.auto_pay_enabled = false;
            self.auto_pay_max_usd = DEFAULT_AUTO_PAY_MAX_USD.to_string();
            self.auto_pay_window_hours = DEFAULT_AUTO_PAY_WINDOW_HOURS.to_string();
        }
    }

    pub fn parsed_auto_pay(&self) -> Option<(f64, u32)> {
        if !self.auto_pay_enabled {
            return None;
        }
        let max_usd = self
            .auto_pay_max_usd
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(DEFAULT_AUTO_PAY_MAX_USD);
        let hrs = self
            .auto_pay_window_hours
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| *v > 0)
            .unwrap_or(DEFAULT_AUTO_PAY_WINDOW_HOURS);
        Some((max_usd, hrs))
    }
}

pub fn project_permission_modal(
    builder: &mut TreeBuilder<'_>,
    parent: NodeId,
    modal: &PendingPermissionModal,
    draft: &PermissionDraft,
    actions: &mut ActionRegistry,
) {
    let (is_connect, view) = match modal {
        PendingPermissionModal::Connect(v) => (true, v),
        PendingPermissionModal::Action(v) => (false, v),
    };
    let req_id = view.id;
    let app_label = if view.app_name.trim().is_empty() {
        view.origin.as_str()
    } else {
        view.app_name.as_str()
    };
    let (heading, subtitle) = if is_connect {
        (
            format!("Connect to {app_label}"),
            "wants to connect to your HandCash wallet".to_string(),
        )
    } else {
        let (h, sub) = human_action_copy(
            &view.method,
            if view.title.is_empty() {
                None
            } else {
                Some(view.title.as_str())
            },
        );
        (h.to_string(), format!("{app_label} {sub}"))
    };

    builder
        .div(parent)
        .class("permission-backdrop")
        .scope(if is_connect {
            "connect-permission"
        } else {
            "action-permission"
        })
        .state("pending")
        .inline_style("position:fixed;inset:0;background:rgba(0,0,0,0.62);display:flex;align-items:center;justify-content:center;padding:20px;z-index:100;")
        .children(|b, backdrop| {
            b.div(backdrop)
                .class("panel modal permission-modal")
                .role("dialog")
                .attr("aria-modal", "true")
                .inline_style("width:420px;max-width:100%;padding:20px;display:flex;flex-direction:column;gap:12px;border-radius:16px;")
                .children(|b, dialog| {
                    b.h2(dialog)
                        .class("permission-request-title")
                        .inline_style("margin:0;font-size:18px;")
                        .text(heading);
                    b.p(dialog)
                        .inline_style("margin:0;font-size:13px;opacity:0.8;")
                        .text(subtitle);
                    b.p(dialog)
                        .inline_style("margin:0;font-size:12px;opacity:0.65;")
                        .text(format!("Origin: {}", view.origin));

                    if !view.summary.trim().is_empty() {
                        b.p(dialog)
                            .inline_style("margin:0;font-size:13px;")
                            .text(view.summary.clone());
                    }

                    if let Some(ref primary) = view.amount_primary {
                        b.div(dialog)
                            .class("action-amount")
                            .inline_style("padding:10px 12px;border-radius:10px;display:flex;flex-direction:column;gap:2px;")
                            .children(|b, amt| {
                                if let Some(ref lbl) = view.amount_label {
                                    b.span(amt)
                                        .inline_style("font-size:12px;opacity:0.75;")
                                        .text(lbl.clone());
                                }
                                b.span(amt)
                                    .inline_style("font-size:16px;font-weight:600;")
                                    .text(primary.clone());
                                if let Some(ref sec) = view.amount_secondary {
                                    b.span(amt)
                                        .inline_style("font-size:12px;opacity:0.75;")
                                        .text(sec.clone());
                                }
                                if let Some(ref note) = view.amount_note {
                                    b.span(amt)
                                        .inline_style("font-size:11px;opacity:0.65;")
                                        .text(note.clone());
                                }
                            });
                    }

                    if let Some(ref item_name) = view.item_name {
                        b.div(dialog)
                            .class("permission-item-preview")
                            .inline_style("padding:8px 10px;border-radius:8px;font-size:13px;")
                            .children(|b, item| {
                                b.p(item)
                                    .inline_style("margin:0;font-weight:600;")
                                    .text(format!("Item: {item_name}"));
                                if let Some(ref op) = view.item_outpoint {
                                    b.p(item)
                                        .inline_style("margin:0;font-size:11px;opacity:0.7;")
                                        .text(op.clone());
                                }
                            });
                    }

                    if !view.details.is_empty() {
                        b.ul(dialog)
                            .class("permission-meta")
                            .inline_style("margin:0;padding-left:16px;font-size:12px;opacity:0.85;")
                            .children(|b, ul| {
                                for line in view.details.iter().take(6) {
                                    b.li(ul).text(line.clone());
                                }
                            });
                    }

                    if is_connect {
                        b.div(dialog)
                            .class("scope-list scope-list-compact")
                            .inline_style("display:flex;flex-direction:column;gap:4px;")
                            .children(|b, list| {
                                for scope in CONNECT_GRANTED_SCOPES {
                                    b.p(list)
                                        .inline_style("margin:0;font-size:12px;opacity:0.85;")
                                        .text(format!("• {}", scope.label));
                                }
                            });

                        b.div(dialog)
                            .class("grant-duration-row")
                            .inline_style("display:flex;gap:6px;flex-wrap:wrap;")
                            .children(|b, row| {
                                for &(dur_id, dur_label) in GRANT_DURATIONS {
                                    let selected = view.grant_duration == dur_id;
                                    let mut btn = b
                                        .button(row)
                                        .class(if selected {
                                            "btn btn-primary"
                                        } else {
                                            "btn btn-ghost"
                                        })
                                        .clickable()
                                        .text(dur_label);
                                    if selected {
                                        btn = btn.flag("data-selected");
                                    }
                                    let id = btn.finish();
                                    actions.on_click(
                                        id,
                                        TreeAction::SetPermissionDuration(req_id, dur_id.to_string()),
                                    );
                                }
                            });
                    } else {
                        b.div(dialog)
                            .class("auto-pay")
                            .inline_style("display:flex;flex-direction:column;gap:6px;")
                            .children(|b, ap| {
                                let toggle_id = b
                                    .button(ap)
                                    .class("btn btn-ghost")
                                    .clickable()
                                    .text(if draft.auto_pay_enabled {
                                        format!("[x] Auto-pay from {app_label}")
                                    } else {
                                        format!("[ ] Auto-pay from {app_label}")
                                    })
                                    .finish();
                                actions.on_click(toggle_id, TreeAction::TogglePermissionAutoPay);

                                if draft.auto_pay_enabled {
                                    b.div(ap)
                                        .inline_style("display:flex;flex-direction:row;gap:8px;width:100%;min-width:0;box-sizing:border-box;")
                                        .children(|b, row| {
                                            let usd_id = b
                                                .input(row)
                                                .class("field-input")
                                                .inline_style("flex:1 1 0;min-width:0;max-width:100%;box-sizing:border-box;")
                                                .attr("type", "text")
                                                .attr("aria-label", "Auto-pay max USD")
                                                .attr("placeholder", "Max USD")
                                                .input_value(draft.auto_pay_max_usd.clone())
                                                .listener("input")
                                                .finish();
                                            actions.on_input(usd_id, InputField::PermAutoPayMaxUsd);

                                            let hrs_id = b
                                                .input(row)
                                                .class("field-input")
                                                .inline_style("flex:1 1 0;min-width:0;max-width:100%;box-sizing:border-box;")
                                                .attr("type", "text")
                                                .attr("aria-label", "Auto-pay window hours")
                                                .attr("placeholder", "Hours")
                                                .input_value(draft.auto_pay_window_hours.clone())
                                                .listener("input")
                                                .finish();
                                            actions.on_input(hrs_id, InputField::PermAutoPayHours);
                                        });
                                }
                            });
                    }

                    b.div(dialog)
                        .class("actions")
                        .inline_style("display:flex;justify-content:flex-end;gap:8px;margin-top:4px;")
                        .children(|b, row| {
                            let deny_id = b
                                .button(row)
                                .class("btn btn-ghost")
                                .clickable()
                                .text("Deny")
                                .finish();
                            actions.on_click(deny_id, TreeAction::ResolvePermission(req_id, false));

                            let allow_id = b
                                .button(row)
                                .class("btn btn-primary")
                                .clickable()
                                .text(if is_connect { "Connect" } else { "Approve" })
                                .finish();
                            actions.on_click(allow_id, TreeAction::ResolvePermission(req_id, true));
                        });
                });
        });
}
