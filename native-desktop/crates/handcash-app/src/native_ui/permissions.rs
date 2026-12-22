// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of BRC-100 permission modals
//! (`ConnectPermissionModal` and `ActionPermissionModal`) with BRC-73 grant
//! duration selection, Auto-pay settings, and Escape dismissal.

use crate::brc100_native::PendingPermissionModal;
use crate::native_ui::{ActionRegistry, InputField, TreeAction};
use crate::ui_helpers::{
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

/// True only for plain payment action modals where enabling Auto-pay is safe and meaningful.
/// Never enabled on connect modals, signing/crypto/read/certificate/Solana prompts, `signAction`,
/// or any item/token transfer/mint prompt.
pub fn modal_allows_auto_pay(view: &crate::ui_helpers::PendingPromptView) -> bool {
    if view.kind == "connect" {
        return false;
    }
    if view.item_outpoint.is_some()
        || view.item_name.is_some()
        || view.token_id.is_some()
        || view.preview_kind.is_some()
    {
        return false;
    }
    match view.method.as_str() {
        "sendCoins" | "withdrawLtc" | "sendArcUsd" => view.amount_primary.is_some(),
        "createAction" => {
            view.amount_primary.is_some()
                && crate::ui_helpers::is_auto_payable_action(
                    Some(&view.kind),
                    &view.method,
                    Some(&view.title),
                )
        }
        _ => false,
    }
}

impl PermissionDraft {
    pub fn sync_for_modal(
        &mut self,
        modal: &PendingPermissionModal,
        services: Option<&crate::state::AppServices>,
    ) {
        let (id, origin, allow_auto_pay) = match modal {
            PendingPermissionModal::Connect(v) => (v.id, v.origin.as_str(), false),
            PendingPermissionModal::Action(v) => (v.id, v.origin.as_str(), modal_allows_auto_pay(v)),
        };
        if self.request_id == id {
            if !allow_auto_pay {
                self.auto_pay_enabled = false;
            }
            return;
        }
        self.request_id = id;
        if allow_auto_pay {
            if let Some(ap) = services
                .and_then(|svc| svc.get_auto_pay_settings(origin))
                .filter(|a| a.enabled)
            {
                self.auto_pay_enabled = true;
                self.auto_pay_max_usd = ap.max_usd.to_string();
                self.auto_pay_window_hours = ap.window_hours.to_string();
                return;
            }
        }
        self.auto_pay_enabled = false;
        self.auto_pay_max_usd = DEFAULT_AUTO_PAY_MAX_USD.to_string();
        self.auto_pay_window_hours = DEFAULT_AUTO_PAY_WINDOW_HOURS.to_string();
    }

    /// Parse enabled auto-pay limits strictly: invalid, zero, negative, non-finite,
    /// or out-of-range values return `None` instead of silently defaulting to `$10 / 24h`.
    pub fn parsed_auto_pay(&self) -> Option<(f64, u32)> {
        if !self.auto_pay_enabled {
            return None;
        }
        let max_usd = self
            .auto_pay_max_usd
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)?;
        let hrs = self
            .auto_pay_window_hours
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| *v >= 1 && *v <= 744)?;
        Some((max_usd, hrs))
    }

    /// True when the user enabled Auto-pay but entered invalid or zero limits.
    pub fn auto_pay_input_invalid(&self) -> bool {
        self.auto_pay_enabled && self.parsed_auto_pay().is_none()
    }
}

pub fn project_permission_modal(
    builder: &mut TreeBuilder<'_>,
    parent: NodeId,
    modal: &PendingPermissionModal,
    draft: &PermissionDraft,
    connect_identity: Option<&crate::ui_helpers::ConnectIdentityInfo>,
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
                        let is_handle_card = view.preview_kind.as_deref() == Some("handle-card-3d");
                        b.div(dialog)
                            .class("permission-item-preview")
                            .attr("data-aeon-part", if is_handle_card { "handle-card-3d-preview" } else { "item-preview" })
                            .inline_style("padding:10px 12px;border-radius:10px;font-size:13px;display:flex;flex-direction:column;gap:8px;")
                            .children(|b, item| {
                                if is_handle_card {
                                    if let Some(img) = view
                                        .item_image_url
                                        .as_deref()
                                        .and_then(crate::handle_card_3d::decode_png_data_uri_to_image_attr)
                                    {
                                        b.img(item)
                                            .class("handle-card-preview-img")
                                            .attr("alt", item_name.clone())
                                            .inline_style("width:280px;height:175px;border-radius:10px;align-self:center;")
                                            .image(img);
                                    }
                                }
                                b.p(item)
                                    .inline_style("margin:0;font-weight:600;")
                                    .text(if is_handle_card {
                                        item_name.clone()
                                    } else {
                                        format!("Item: {item_name}")
                                    });
                                if is_handle_card {
                                    b.p(item)
                                        .inline_style("margin:0;font-size:11px;opacity:0.75;")
                                        .text("Live 3D card preview — GLB model and image are embedded on-chain in your minted handle IPT NFT.");
                                } else if let Some(ref op) = view.item_outpoint {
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
                        if let Some(id_info) = connect_identity {
                            b.div(dialog)
                                .class("connect-identity-card")
                                .attr("data-aeon-part", "connect-identity")
                                .inline_style("padding:8px 10px;border-radius:10px;display:flex;flex-direction:column;gap:2px;font-size:12px;")
                                .children(|b, box_node| {
                                    b.span(box_node)
                                        .inline_style("font-size:11px;opacity:0.75;")
                                        .text(id_info.heading_label());
                                    let mut primary = id_info.shared_name.clone();
                                    if let Some(ref h) = id_info.shared_handle {
                                        primary.push_str(&format!(" ({h})"));
                                    }
                                    primary.push_str(&format!(
                                        " · {}",
                                        crate::state::truncate_mid(&id_info.shared_key, 10)
                                    ));
                                    b.span(box_node)
                                        .inline_style("font-weight:600;")
                                        .text(primary);
                                    if !id_info.issuer_is_shared() {
                                        let issuer_line = if id_info.signs_issuance {
                                            format!(
                                                "Issuing as: {} · {}",
                                                id_info.issuer_name,
                                                crate::state::truncate_mid(&id_info.issuer_key, 8)
                                            )
                                        } else {
                                            format!("Issuing as: {} (unsigned)", id_info.issuer_name)
                                        };
                                        b.span(box_node)
                                            .inline_style("font-size:11px;opacity:0.8;")
                                            .text(issuer_line);
                                    }
                                });
                        }
                        if let Some(ref cap) = view.monthly_cap {
                            b.div(dialog)
                                .class("spending-cap-banner")
                                .inline_style("padding:10px 12px;border-radius:10px;display:flex;flex-direction:column;gap:2px;font-size:12px;")
                                .children(|b, box_node| {
                                    b.span(box_node)
                                        .inline_style("font-weight:600;")
                                        .text(format!("Monthly spending cap: {} sats (UTC calendar month)", cap.amount_sats));
                                    if !cap.label.trim().is_empty() {
                                        b.span(box_node)
                                            .inline_style("opacity:0.8;")
                                            .text(cap.label.clone());
                                    }
                                });
                        }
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
                    } else if modal_allows_auto_pay(view) {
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
                                    if draft.auto_pay_input_invalid() {
                                        b.p(ap)
                                            .class("form-error")
                                            .inline_style("margin:0;font-size:12px;color:#ef4444;")
                                            .text("Enter a positive USD cap and window (1–744 hours).");
                                    }
                                }
                            });
                    }

                    let approve_blocked =
                        !is_connect && modal_allows_auto_pay(view) && draft.auto_pay_input_invalid();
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

                            let mut allow_btn = b
                                .button(row)
                                .class("btn btn-primary")
                                .text(if is_connect { "Connect" } else { "Approve" });
                            if approve_blocked {
                                allow_btn = allow_btn.attr("disabled", "true");
                                allow_btn.finish();
                            } else {
                                let allow_id = allow_btn.clickable().finish();
                                actions.on_click(allow_id, TreeAction::ResolvePermission(req_id, true));
                            }
                        });
                });
        });
}

/// Unified `aeon-native` confirmation dialog reusing the exact `ActionPermissionModal` shell.
#[allow(clippy::too_many_arguments)]
pub fn project_confirm_permission_modal(
    builder: &mut TreeBuilder<'_>,
    parent: NodeId,
    app_label: &str,
    title: String,
    body: String,
    cancel_label: String,
    confirm_label: String,
    danger: bool,
    state_attr: &'static str,
    on_cancel: TreeAction,
    on_confirm: TreeAction,
    actions: &mut ActionRegistry,
) {
    builder
        .div(parent)
        .class("permission-backdrop")
        .scope("action-permission")
        .state(state_attr)
        .inline_style("position:fixed;inset:0;background:rgba(0,0,0,0.62);display:flex;align-items:center;justify-content:center;padding:20px;z-index:100;")
        .children(|b, backdrop| {
            b.div(backdrop)
                .class("panel modal permission-modal")
                .role("dialog")
                .attr("aria-modal", "true")
                .attr("data-aeon-part", "async-action-confirm")
                .state(state_attr)
                .inline_style("width:420px;max-width:100%;padding:20px;display:flex;flex-direction:column;gap:12px;border-radius:16px;")
                .children(|b, dialog| {
                    b.h2(dialog)
                        .class("permission-request-title")
                        .attr("data-aeon-part", "title")
                        .inline_style("margin:0;font-size:18px;")
                        .text(title);
                    b.p(dialog)
                        .inline_style("margin:0;font-size:13px;opacity:0.8;")
                        .text(app_label.to_string());
                    b.p(dialog)
                        .inline_style("margin:0;font-size:13px;")
                        .text(body);
                    b.div(dialog)
                        .class("actions")
                        .inline_style("display:flex;justify-content:flex-end;gap:8px;margin-top:4px;")
                        .children(|b, row| {
                            let cancel_id = b
                                .button(row)
                                .class("btn btn-ghost")
                                .clickable()
                                .text(cancel_label)
                                .finish();
                            actions.on_click(cancel_id, on_cancel);
                            let ok_id = b
                                .button(row)
                                .class(if danger { "btn btn-danger" } else { "btn btn-primary" })
                                .clickable()
                                .text(confirm_label)
                                .finish();
                            actions.on_click(ok_id, on_confirm);
                        });
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_helpers::PendingPromptView;
    use aeon_native::AeonTree;

    fn sample_action_view(method: &str, title: &str, amount_primary: Option<&str>) -> PendingPromptView {
        PendingPromptView {
            id: 42,
            kind: "action".into(),
            origin: "https://shop.example".into(),
            app_name: "Shop".into(),
            method: method.into(),
            title: title.into(),
            summary: "Test summary".into(),
            details: vec![],
            grant_duration: "session".into(),
            amount_primary: amount_primary.map(ToString::to_string),
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: true,
        }
    }

    fn tree_has_text(tree: &AeonTree, needle: &str) -> bool {
        tree.nodes.iter().flatten().any(|n| {
            matches!(&n.kind, aeon_native::NodeKind::Text { content } if content.contains(needle))
        })
    }

    #[test]
    fn invalid_or_zero_auto_pay_inputs_are_rejected_without_defaulting() {
        for (usd, hrs) in [
            ("0", "24"),
            ("-5", "24"),
            ("NaN", "24"),
            ("inf", "24"),
            ("abc", "24"),
            ("", "24"),
            ("5", "0"),
            ("5", "-1"),
            ("5", "745"),
            ("5", "abc"),
        ] {
            let draft = PermissionDraft {
                request_id: 1,
                auto_pay_enabled: true,
                auto_pay_max_usd: usd.into(),
                auto_pay_window_hours: hrs.into(),
            };
            assert_eq!(
                draft.parsed_auto_pay(),
                None,
                "must reject invalid auto-pay input ({usd}, {hrs}) instead of defaulting"
            );
            assert!(draft.auto_pay_input_invalid());
        }

        let valid = PermissionDraft {
            request_id: 1,
            auto_pay_enabled: true,
            auto_pay_max_usd: "2.5".into(),
            auto_pay_window_hours: "12".into(),
        };
        assert_eq!(valid.parsed_auto_pay(), Some((2.5, 12)));
        assert!(!valid.auto_pay_input_invalid());
    }

    #[test]
    fn auto_pay_toggle_is_omitted_for_non_payment_prompts_and_item_actions() {
        for (method, title, amount) in [
            ("createSignature", "Sign data", None),
            ("encrypt", "Encrypt data", None),
            ("decrypt", "Decrypt data", None),
            ("listOutputs", "View Ordinals", None),
            ("getBalance", "View BSV balance", None),
            ("internalizeAction", "Accept incoming funds", Some("$1.00")),
            ("signAction", "Sign transaction", Some("$1.00")),
            ("solana:signMessage", "Sign Solana message", None),
            ("createAction", "Send item", Some("$0.01")),
            ("createAction", "Create transaction", None),
        ] {
            let view = sample_action_view(method, title, amount);
            assert!(!modal_allows_auto_pay(&view), "unexpected auto-pay for {method}/{title}");
            let modal = PendingPermissionModal::Action(view);
            let draft = PermissionDraft::default();
            let mut tree = AeonTree::new();
            let root = tree.root;
            let mut actions = ActionRegistry::default();
            {
                let mut b = TreeBuilder::new(&mut tree);
                project_permission_modal(&mut b, root, &modal, &draft, None, &mut actions);
            }
            assert!(
                !tree_has_text(&tree, "Auto-pay from"),
                "non-payment prompt {method}/{title} must not render auto-pay toggle"
            );
        }

        // Plain payment prompts still render auto-pay toggle, and invalid input blocks Approve.
        for (method, title, amount) in [
            ("createAction", "Pay app", Some("$1.00")),
            ("sendCoins", "Send LTC", Some("$1.00")),
            ("withdrawLtc", "Withdraw Litecoin", Some("$1.00")),
            ("sendArcUsd", "Send Arc USDC", Some("$1.00")),
        ] {
            let view = sample_action_view(method, title, amount);
            assert!(modal_allows_auto_pay(&view), "expected auto-pay for {method}/{title}");
        }

        let pay_modal = PendingPermissionModal::Action(sample_action_view("createAction", "Pay app", Some("$1.00")));
        let invalid_draft = PermissionDraft {
            request_id: 42,
            auto_pay_enabled: true,
            auto_pay_max_usd: "0".into(),
            auto_pay_window_hours: "24".into(),
        };
        let mut tree = AeonTree::new();
        let root = tree.root;
        let mut actions = ActionRegistry::default();
        {
            let mut b = TreeBuilder::new(&mut tree);
            project_permission_modal(&mut b, root, &pay_modal, &invalid_draft, None, &mut actions);
        }
        assert!(tree_has_text(&tree, "Auto-pay from"));
        assert!(tree_has_text(&tree, "Enter a positive USD cap"));
        let approve_disabled = tree.nodes.iter().flatten().any(|n| {
            matches!(&n.kind, aeon_native::NodeKind::Element { tag } if tag == "button")
                && n.attr("disabled") == Some("true")
                && !n.listeners.iter().any(|l| l == "click")
        });
        assert!(approve_disabled, "Approve must be disabled when auto-pay input is invalid");
    }

    #[test]
    fn connect_modal_displays_shared_and_issuer_identity() {
        let mut connect_view = sample_action_view("connect", "Connect to Demo", None);
        connect_view.kind = "connect".into();
        let modal = PendingPermissionModal::Connect(connect_view);
        let draft = PermissionDraft::default();
        let id_info = crate::ui_helpers::ConnectIdentityInfo {
            shared_name: "Alice".into(),
            shared_handle: Some("$alice".into()),
            shared_key: format!("02{}", "aa".repeat(32)),
            shared_avatar: None,
            issuer_name: "Studio Issuer".into(),
            issuer_key: format!("03{}", "bb".repeat(32)),
            signs_issuance: true,
        };
        let mut tree = AeonTree::new();
        let root = tree.root;
        let mut actions = ActionRegistry::default();
        {
            let mut b = TreeBuilder::new(&mut tree);
            project_permission_modal(&mut b, root, &modal, &draft, Some(&id_info), &mut actions);
        }
        assert!(tree_has_text(&tree, "Sharing identity"));
        assert!(tree_has_text(&tree, "Alice ($alice)"));
        assert!(tree_has_text(&tree, "Issuing as: Studio Issuer"));
    }
}
