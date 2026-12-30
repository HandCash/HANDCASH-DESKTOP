// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Rust replay half of the DOM parity harness. Port of `src/test/domParityNormalizer.ts`:
//! both the TS recorder fixtures and the dioxus-ssr output pass through `normalize_html`,
//! and the results must match exactly.

use std::collections::BTreeMap;

const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

const BOOLEAN_HTML_ATTRS: &[&str] = &[
    "checked", "disabled", "hidden", "multiple", "readonly", "required",
];

const BOOLEAN_DATA_ATTRS: &[&str] = &[
    "data-active",
    "data-activity-failed",
    "data-before-selected",
    "data-has-crumbs",
    "data-has-detail-actions",
    "data-hc",
    "data-highlight",
    "data-highlighted",
    "data-native",
    "data-permission",
    "data-ready",
    "data-selected",
];

const KEPT_EXACT_ATTRS: &[&str] = &[
    "accept",
    "alt",
    "class",
    "for",
    "id",
    "name",
    "placeholder",
    "role",
    "rows",
    "title",
    "type",
    "value",
];

#[derive(Debug, Clone, PartialEq)]
pub enum DomNode {
    El {
        tag: String,
        attrs: Vec<(String, String)>,
        children: Vec<DomNode>,
    },
    Text(String),
}

/// Case-insensitive replace for an ASCII lowercase `pat`, matching the TS `/gi` regexes.
fn replace_ci(s: &str, pat: &str, rep: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while let Some(pos) = lower[i..].find(pat) {
        out.push_str(&s[i..i + pos]);
        out.push_str(rep);
        i += pos + pat.len();
    }
    out.push_str(&s[i..]);
    out
}

fn decode_entities(raw: &str) -> String {
    let s = replace_ci(raw, "&#x27;", "'");
    let s = replace_ci(&s, "&apos;", "'");
    let s = replace_ci(&s, "&quot;", "\"");
    let s = replace_ci(&s, "&nbsp;", " ");
    let s = replace_ci(&s, "&lt;", "<");
    let s = replace_ci(&s, "&gt;", ">");
    replace_ci(&s, "&amp;", "&")
}

fn encode_attr(val: &str) -> String {
    val.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn encode_text(val: &str) -> String {
    val.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_attr(tag: &str, raw_name: &str, raw_val: Option<&str>) -> Option<(String, String)> {
    let name = raw_name.to_ascii_lowercase();
    let decoded = raw_val.map(decode_entities).unwrap_or_default();

    if BOOLEAN_HTML_ATTRS.contains(&name.as_str()) {
        if decoded == "false" {
            return None;
        }
        return Some((name, String::new()));
    }

    if name == "aria-hidden" {
        if decoded == "false" {
            return None;
        }
        return Some(("aria-hidden".into(), "true".into()));
    }

    if name.starts_with("aria-") {
        return Some((name, decoded.trim().to_string()));
    }

    if BOOLEAN_DATA_ATTRS.contains(&name.as_str()) {
        if decoded == "false" {
            return None;
        }
        return Some((name, String::new()));
    }

    if name.starts_with("data-") {
        return Some((name, decoded.trim().to_string()));
    }

    if name == "class" {
        let cls = collapse_ws(&decoded);
        if cls.is_empty() {
            return None;
        }
        return Some(("class".into(), cls));
    }

    if name == "value" && (tag == "textarea" || tag == "input") && decoded.is_empty() {
        return None;
    }

    if KEPT_EXACT_ATTRS.contains(&name.as_str()) {
        return Some((name, decoded));
    }

    None
}

/// Parses `name`, `name="v"`, `name='v'`, `name=v` pairs the way the TS attribute regex does.
fn parse_attrs(tag: &str, raw: &str) -> Vec<(String, String)> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    let mut i = 0;

    let skip_ws = |mut j: usize| {
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        j
    };

    while i < len {
        let c = bytes[i];
        if !(c.is_ascii_alphabetic() || c == b'_' || c == b':') {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < len
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':' | b'.'))
        {
            i += 1;
        }
        let name = &raw[start..i];

        let mut value: Option<&str> = None;
        let mut end = i;
        let j = skip_ws(i);
        if j < len && bytes[j] == b'=' {
            let k = skip_ws(j + 1);
            if k < len && bytes[k] == b'"' {
                if let Some(close) = raw[k + 1..].find('"') {
                    value = Some(&raw[k + 1..k + 1 + close]);
                    end = k + 1 + close + 1;
                }
            } else if k < len && bytes[k] == b'\'' {
                if let Some(close) = raw[k + 1..].find('\'') {
                    value = Some(&raw[k + 1..k + 1 + close]);
                    end = k + 1 + close + 1;
                }
            } else {
                let mut m = k;
                while m < len
                    && !(bytes[m].is_ascii_whitespace()
                        || matches!(bytes[m], b'"' | b'\'' | b'=' | b'<' | b'>' | b'`'))
                {
                    m += 1;
                }
                if m > k {
                    value = Some(&raw[k..m]);
                    end = m;
                }
            }
        }
        i = end;

        if let Some((k, v)) = normalize_attr(tag, name, value) {
            map.insert(k, v);
        }
    }

    map.into_iter().collect()
}

fn is_tag_start(bytes: &[u8], pos: usize) -> bool {
    pos + 1 < bytes.len() && bytes[pos] == b'<' && {
        let mut p = pos + 1;
        if bytes[p] == b'/' {
            p += 1;
        }
        p < bytes.len() && bytes[p].is_ascii_alphabetic()
    }
}

struct Frame {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<DomNode>,
    in_svg: bool,
}

fn fold_top(stack: &mut Vec<Frame>) {
    let frame = stack.pop().expect("frame");
    let node = DomNode::El {
        tag: if frame.in_svg {
            "svg".into()
        } else {
            frame.tag.clone()
        },
        attrs: frame.attrs,
        children: frame.children,
    };
    stack.last_mut().expect("root").children.push(node);
}

/// Port of `parseAndNormalizeHtml`.
pub fn parse_and_normalize_html(html: &str) -> Vec<DomNode> {
    let cleaned = strip_comments(html);
    let bytes = cleaned.as_bytes();
    let len = bytes.len();
    let mut stack = vec![Frame {
        tag: "__root__".into(),
        attrs: vec![],
        children: vec![],
        in_svg: false,
    }];
    let mut pos = 0;

    while pos < len {
        if bytes[pos] != b'<' {
            let end = cleaned[pos..].find('<').map(|k| pos + k).unwrap_or(len);
            let top = stack.last_mut().expect("root");
            if !top.in_svg {
                let collapsed = collapse_ws(&decode_entities(&cleaned[pos..end]));
                if !collapsed.is_empty() {
                    match top.children.last_mut() {
                        Some(DomNode::Text(prev)) => {
                            prev.push(' ');
                            prev.push_str(&collapsed);
                        }
                        _ => top.children.push(DomNode::Text(collapsed)),
                    }
                }
            }
            pos = end;
            continue;
        }

        if !is_tag_start(bytes, pos) {
            pos += 1;
            continue;
        }
        let Some(gt_rel) = cleaned[pos..].find('>') else {
            pos += 1;
            continue;
        };
        let gt = pos + gt_rel;

        let is_closing = bytes[pos + 1] == b'/';
        let name_start = if is_closing { pos + 2 } else { pos + 1 };
        let mut name_end = name_start;
        while name_end < gt && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'-')
        {
            name_end += 1;
        }
        let raw_tag = cleaned[name_start..name_end].to_ascii_lowercase();
        let self_closing_slash = gt > name_end && bytes[gt - 1] == b'/';
        let attr_chunk = &cleaned[name_end..if self_closing_slash { gt - 1 } else { gt }];
        let self_closing = self_closing_slash || VOID_TAGS.contains(&raw_tag.as_str());
        pos = gt + 1;

        if raw_tag == "link" {
            continue;
        }

        let top_in_svg = stack.last().expect("root").in_svg;
        let top_tag = stack.last().expect("root").tag.clone();

        if is_closing {
            if top_in_svg && raw_tag != top_tag {
                continue;
            }
            if let Some(i) = (1..stack.len()).rev().find(|&i| stack[i].tag == raw_tag) {
                while stack.len() > i {
                    fold_top(&mut stack);
                }
            }
            continue;
        }

        if top_in_svg {
            continue;
        }

        let mut attrs = parse_attrs(&raw_tag, attr_chunk);
        let mut effective_tag = raw_tag.clone();
        // AuthMeshBackground canvas (TS) and payment-mesh SVG (Rust) share data-aeon-part="mesh".
        if raw_tag == "canvas"
            && attrs
                .iter()
                .any(|(k, v)| k == "data-aeon-part" && v == "mesh")
        {
            effective_tag = "svg".into();
        }
        if effective_tag == "svg" {
            attrs.retain(|(k, _)| {
                k == "class"
                    || k == "id"
                    || k == "role"
                    || k.starts_with("aria-")
                    || k.starts_with("data-")
            });
        }

        if self_closing {
            stack.last_mut().expect("root").children.push(DomNode::El {
                tag: effective_tag,
                attrs,
                children: vec![],
            });
        } else {
            stack.push(Frame {
                tag: raw_tag,
                attrs,
                children: vec![],
                in_svg: effective_tag == "svg",
            });
        }
    }

    while stack.len() > 1 {
        fold_top(&mut stack);
    }
    stack.pop().expect("root").children
}

fn strip_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn format_node(node: &DomNode, depth: usize, lines: &mut Vec<String>) {
    let indent = "  ".repeat(depth);
    match node {
        DomNode::Text(t) => lines.push(format!("{indent}{}", encode_text(t))),
        DomNode::El {
            tag,
            attrs,
            children,
        } => {
            let attr_str: Vec<String> = attrs
                .iter()
                .map(|(k, v)| format!("{k}=\"{}\"", encode_attr(v)))
                .collect();
            let open = if attr_str.is_empty() {
                format!("<{tag}")
            } else {
                format!("<{tag} {}", attr_str.join(" "))
            };
            if children.is_empty() {
                lines.push(format!("{indent}{open}/>"));
            } else if children.len() == 1 {
                if let DomNode::Text(t) = &children[0] {
                    lines.push(format!("{indent}{open}>{}</{tag}>", encode_text(t)));
                    return;
                }
                lines.push(format!("{indent}{open}>"));
                format_node(&children[0], depth + 1, lines);
                lines.push(format!("{indent}</{tag}>"));
            } else {
                lines.push(format!("{indent}{open}>"));
                for child in children {
                    format_node(child, depth + 1, lines);
                }
                lines.push(format!("{indent}</{tag}>"));
            }
        }
    }
}

/// Port of `normalizeHtml`: the canonical text both sides are compared on.
pub fn normalize_html(html: &str) -> String {
    let mut lines = Vec::new();
    for node in parse_and_normalize_html(html) {
        format_node(&node, 0, &mut lines);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use dioxus::prelude::*;

    fn fixture(path: &str) -> String {
        let full = format!("{}/../../fixtures/ui/{path}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("missing fixture {full}: {e}"))
    }

    fn test_services() -> std::sync::Arc<crate::state::AppServices> {
        static SVC: std::sync::OnceLock<std::sync::Arc<crate::state::AppServices>> =
            std::sync::OnceLock::new();
        std::sync::Arc::clone(SVC.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!(
                "hc-parity-shared-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            crate::state::AppServices::open_in(dir, false).expect("open test AppServices")
        }))
    }

    fn render(app: fn() -> Element) -> String {
        let mut dom = VirtualDom::new(app);
        dom.provide_root_context(test_services());
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    fn post_wipe_auth() -> Element {
        let services = use_context::<std::sync::Arc<crate::state::AppServices>>();
        let auth_mode = use_signal(|| crate::machines::AuthFormMode::Unlock);
        let app_machine = aeon_dioxus::use_aeon_machine::<handcash_machines::app::AppMachine>();
        let snapshot = use_signal(|| services.read_snapshot());
        let fiat_code = use_signal(|| crate::machines::FiatCode::Usd);
        let fresh_mnemonic = use_signal(|| None::<String>);
        let toast = use_signal(|| None::<crate::machines::ToastNotice>);
        rsx! {
            crate::ui::auth::AuthFlow {
                is_locked: false,
                auth_mode, app_machine, snapshot, fiat_code, fresh_mnemonic, toast,
            }
        }
    }

    #[test]
    fn post_wipe_stale_unlock_mode_shows_onboarding_not_password_form() {
        let html = render(post_wipe_auth);
        assert!(html.contains("onboard-entry"), "wiped wallet must show onboarding: {html}");
        assert!(html.contains("Sign in"));
        assert!(html.contains("Create new wallet"));
        assert!(!html.contains("type=\"password\""));
    }

    fn assert_parity(path: &str, app: fn() -> Element) {
        let actual = normalize_html(&render(app));
        let expected = normalize_html(&fixture(path));
        assert_eq!(actual, expected, "DOM parity mismatch for {path}");
    }

    #[test]
    fn normalizer_drops_styles_comments_and_whitespace() {
        let out = normalize_html(
            "<!-- x --><div  style=\"color:red\" CLASS=\"  a   b \" data-hc=\"false\">\n  Hi &amp; bye\n</div>",
        );
        assert_eq!(out, "<div class=\"a b\">Hi &amp; bye</div>");
    }

    #[test]
    fn normalizer_collapses_svg_to_structural_attributes() {
        let out =
            normalize_html("<svg viewBox=\"0 0 1 1\" aria-hidden=\"true\"><path d=\"M0\"/></svg>");
        assert_eq!(out, "<svg aria-hidden=\"true\"/>");
    }

    fn empty_state_basic() -> Element {
        rsx! {
            crate::ui::EmptyState {
                title: "No activity yet".to_string(),
                body: Some("Sends, receives, connections, and other wallet actions show up here.".to_string()),
                icon: Some(rsx! { svg { "aria-hidden": "true" } }),
            }
        }
    }

    #[test]
    fn empty_state_basic_matches_ts_fixture() {
        assert_parity("empty-state/basic.html", empty_state_basic);
    }

    fn empty_state_with_action() -> Element {
        rsx! {
            crate::ui::EmptyState {
                title: "No friends yet".to_string(),
                body: Some("Add someone by $handle or wallet key.".to_string()),
                icon: Some(rsx! { svg { "aria-hidden": "true" } }),
                action: Some(rsx! {
                    aeon_ui::button::Root {
                        variant: aeon_ui::button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        aeon_ui::button::Label { "Add friend" }
                    }
                }),
            }
        }
    }

    #[test]
    fn empty_state_with_action_matches_ts_fixture() {
        assert_parity("empty-state/with-action.html", empty_state_with_action);
    }

    fn brand_logo_default() -> Element {
        rsx! {
            crate::ui::BrandLogo { size: 28, show_wordmark: true }
        }
    }

    #[test]
    fn brand_logo_default_matches_ts_fixture() {
        assert_parity("brand-logo/default.html", brand_logo_default);
    }

    fn app_toast_host_empty() -> Element {
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        rsx! {
            crate::ui::chrome::AppToastHost { toast }
        }
    }

    #[test]
    fn app_toast_host_empty_matches_ts_fixture() {
        assert_parity("app-toast-host/empty.html", app_toast_host_empty);
    }

    fn wallet_action_bar_nav() -> Element {
        use crate::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, DockSpec, DockTrigger};
        let trigger = use_signal(DockTrigger::default);
        let spec = DockSpec {
            aria_label: "Send actions",
            secondary: Some(DockActionSpec::new(
                "back",
                "Back",
                ActionTone::Secondary,
                ActionIcon::Back,
            )),
            primary: DockActionSpec::new("next", "Next", ActionTone::Primary, ActionIcon::Check),
        };
        rsx! {
            crate::ui::chrome::WalletActionBarFooter { spec, trigger }
        }
    }

    #[test]
    fn wallet_action_bar_nav_matches_ts_fixture() {
        assert_parity("wallet-action-bar/nav.html", wallet_action_bar_nav);
    }

    fn wallet_action_bar_nav_danger() -> Element {
        use crate::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, DockSpec, DockTrigger};
        let trigger = use_signal(DockTrigger::default);
        let spec = DockSpec {
            aria_label: "Confirm disconnect app",
            secondary: Some(DockActionSpec::new(
                "cancel",
                "Cancel",
                ActionTone::Secondary,
                ActionIcon::Close,
            )),
            primary: DockActionSpec::new(
                "disconnect",
                "Disconnect",
                ActionTone::Danger,
                ActionIcon::Close,
            ),
        };
        rsx! {
            crate::ui::chrome::WalletActionBarFooter { spec, trigger }
        }
    }

    #[test]
    fn wallet_action_bar_nav_danger_matches_ts_fixture() {
        assert_parity(
            "wallet-action-bar/nav-danger.html",
            wallet_action_bar_nav_danger,
        );
    }

    fn payment_filters_default() -> Element {
        let filters = use_signal(crate::machines::PaymentFilters::default);
        rsx! {
            crate::ui::activity::PaymentFiltersPanel {
                filters,
                origins: vec!["wallet".to_string()],
            }
        }
    }

    #[test]
    fn payment_filters_default_matches_ts_fixture() {
        assert_parity("payment-filters/default.html", payment_filters_default);
    }

    fn settings_wallet_health_row_ok() -> Element {
        use crate::icons::ActivityIcon;
        use crate::ui::panels::SettingsNavRow;
        rsx! {
            ul { class: "settings-list",
                SettingsNavRow {
                    label: "Wallet health",
                    description: "All 5 checks OK".to_string(),
                    icon: rsx! { ActivityIcon { size: 20 } },
                    onclick: move |_| {},
                }
            }
        }
    }

    #[test]
    fn settings_wallet_health_row_ok_matches_ts_fixture() {
        assert_parity(
            "settings-wallet-health-row/ok.html",
            settings_wallet_health_row_ok,
        );
    }

    fn settings_wallet_health_row_warn() -> Element {
        use crate::icons::ActivityIcon;
        use crate::ui::panels::{SettingsNavRow, WalletHealthAlertBadge};
        rsx! {
            ul { class: "settings-list",
                SettingsNavRow {
                    label: "Wallet health",
                    description: String::new(),
                    status: Some("1 of 5 checks degraded".to_string()),
                    status_tone: "warn",
                    icon: rsx! { ActivityIcon { size: 20 } },
                    onclick: move |_| {},
                    trailing_end: Some(rsx! { WalletHealthAlertBadge { tone: "warn" } }),
                }
            }
        }
    }

    #[test]
    fn settings_wallet_health_row_warn_matches_ts_fixture() {
        assert_parity(
            "settings-wallet-health-row/warn.html",
            settings_wallet_health_row_warn,
        );
    }

    fn fiat_currency_menu_closed() -> Element {
        let fiat_code = use_signal(|| crate::machines::FiatCode::Usd);
        let open_menu = use_signal(|| Option::<&'static str>::None);
        rsx! {
            crate::ui::chrome::FiatCurrencyMenu {
                fiat_code,
                amount_label: "$0.00".to_string(),
                open_menu,
            }
        }
    }

    #[test]
    fn fiat_currency_menu_closed_matches_ts_fixture() {
        assert_parity("fiat-currency-menu/closed.html", fiat_currency_menu_closed);
    }

    fn fiat_currency_panel_usd() -> Element {
        let fiat_code = use_signal(|| crate::machines::FiatCode::Usd);
        rsx! {
            crate::ui::chrome::FiatCurrencyPanel { fiat_code }
        }
    }

    #[test]
    fn fiat_currency_panel_usd_matches_ts_fixture() {
        assert_parity("fiat-currency-panel/usd.html", fiat_currency_panel_usd);
    }

    fn wallet_account_menu_closed() -> Element {
        let profile = crate::state::SessionSummary {
            handle: "alice".to_string(),
            identity_key: "032a32ac11bbbd6b333b19cafc986e2508be3621246d75224e234a0d1a2f15eb75"
                .to_string(),
            address: "1Mmd5LJCnFKpkSYkZHdruZBs27koQoRpDj".to_string(),
            chain: "main".to_string(),
            account_id: "acc-0".to_string(),
            account_index: 0,
            toolbox_db_name: "hc-test".to_string(),
            generation: 1,
            has_mnemonic: true,
            derivation: "brc157".to_string(),
        };
        let app_machine = aeon_dioxus::use_aeon_machine::<handcash_machines::app::AppMachine>();
        let _ = &profile;
        let snapshot = use_signal(crate::state::WalletSnapshot::default);
        let nav_section = use_signal(|| crate::machines::NavSection::Activity);
        let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        let open_menu = use_signal(|| Option::<&'static str>::None);
        rsx! {
            crate::ui::chrome::WalletAccountMenu {
                profile,
                app_machine,
                snapshot,
                nav_section,
                nav_child,
                toast,
                open_menu,
                identity_label: Some("$alice".to_string()),
                identity_copy: Some("$alice".to_string()),
            }
        }
    }

    #[cfg(feature = "aeon")]
    fn wallet_account_menu_open_native() -> Element {
        let services = use_context::<std::sync::Arc<crate::state::AppServices>>();
        let profile = services.current_session_summary().unwrap();
        let app_machine = aeon_dioxus::use_aeon_machine::<handcash_machines::app::AppMachine>();
        let snapshot = use_signal(crate::state::WalletSnapshot::default);
        let nav_section = use_signal(|| crate::machines::NavSection::Activity);
        let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        let open_menu = use_signal(|| Some("account"));
        let css = &*crate::css_scope::SCOPED_SHEETS;
        let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
        rsx! {
            style { "{css}" }
            style { "{theme}" }
            div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark",
                div { class: "dashboard",
                    div { class: "dashboard-main",
                        div { class: "panel wallet-hero", "data-menu-open": "true",
                            div { class: "connected-panel-head wallet-hero-head",
                                div { class: "wallet-nav-actions-pill wallet-hero-identity-chrome",
                                    crate::ui::chrome::WalletAccountMenu {
                                        profile, app_machine, snapshot, nav_section,
                                        nav_child, toast, open_menu,
                                    }
                                }
                            }
                            div { class: "wallet-hero-main", "Balance" }
                        }
                    }
                }
            }
        }
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn native_open_account_menu_has_visible_reachable_rows() {
        use aeon_native::{layout::LayoutEngine, mutations::TreeMutationWriter, tree::AeonTree};
        let dir = std::env::temp_dir().join(format!("hc-switcher-layout-{}", std::process::id()));
        let services = crate::state::AppServices::open_in(dir, false).unwrap();
        services.create_vault("test", "Strong-test-password-42!", "main").unwrap();
        for _ in 0..5 {
            services.create_vault_account().unwrap();
        }
        let mut dom = VirtualDom::new(wallet_account_menu_open_native);
        dom.provide_root_context(services);
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        let mut engine = LayoutEngine::new();
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
        let layout = engine.compute(&tree.nodes, tree.root, 1120.0, 760.0, &tokens);
        let options: Vec<_> = tree.nodes.iter().flatten()
            .filter(|n| n.attr("role") == Some("option")).map(|n| n.id).collect();
        assert_eq!(options.len(), 6);
        let dropdown = tree.nodes.iter().flatten()
            .find(|n| n.attr("id") == Some("wallet-account-dropdown")).unwrap();
        let rect = layout.get(dropdown.id).unwrap().abs_rect;
        assert!(rect.width >= 290.0 && rect.height > 100.0, "dropdown: {rect:?}");
        assert!(rect.x >= 0.0 && rect.x + rect.width <= 1120.0, "dropdown outside viewport: {rect:?}");
        assert!(rect.y >= 0.0 && rect.y + rect.height <= 760.0, "dropdown outside viewport: {rect:?}");
        let list = tree.nodes.iter().flatten()
            .find(|n| n.attr("class") == Some("wallet-account-list")).unwrap().id;
        let list_rect = layout.get(list).unwrap().abs_rect;
        let last = layout.get(*options.last().unwrap()).unwrap().abs_rect;
        let max_scroll = (last.y + last.height - list_rect.y - list_rect.height).max(0.0);
        assert!(max_scroll > 0.0, "six accounts should exercise the scroll viewport");
        for option in options {
            let initial = layout.get(option).unwrap().abs_rect;
            tree.nodes[list.0].as_mut().unwrap().scroll.scroll_y =
                (initial.y - list_rect.y).max(0.0).min(max_scroll);
            let scrolled = engine.compute(&tree.nodes, tree.root, 1120.0, 760.0, &tokens);
            let row = scrolled.get(option).unwrap().abs_rect;
            assert!(row.height >= 48.0, "collapsed account row: {row:?}");
            // The trailing profile-edit button shares the full-width row.
            assert!(row.width >= list_rect.width - 48.0, "narrow account option: {row:?}");
            let hit = aeon_native::hit_test(&tree.nodes, &scrolled, tree.root,
                row.x + row.width / 2.0, row.y + row.height / 2.0);
            let mut target = hit;
            while target.is_some() && target != Some(option) {
                target = tree.get(target.unwrap()).and_then(|node| node.parent);
            }
            assert_eq!(target, Some(option), "account row not reachable at {row:?}; hit={hit:?}");
        }
    }

    #[test]
    fn wallet_account_menu_closed_matches_ts_fixture() {
        assert_parity("wallet-account-menu/closed.html", wallet_account_menu_closed);
    }

    fn recent_activity_empty() -> Element {
        let nav_section = use_signal(|| crate::machines::NavSection::Activity);
        let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
        rsx! {
            crate::ui::activity::ActivityFeed {
                snap: crate::state::WalletSnapshot::default(),
                title: "Your activity".to_string(),
                embedded: false,
                show_view_all: false,
                currency: crate::machines::DisplayCurrency::Usd,
                fiat_code: crate::machines::FiatCode::Usd,
                fx_rates: crate::state::FxRates::default(),
                nav_section,
                nav_child,
            }
        }
    }

    #[test]
    fn recent_activity_empty_matches_ts_fixture() {
        assert_parity("recent-activity/empty.html", recent_activity_empty);
    }

    fn payment_details_not_found() -> Element {
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        rsx! {
            crate::ui::activity::PaymentDetailsPanel {
                entry_id: "missing-entry".to_string(),
                chain: "main".to_string(),
                snap: crate::state::WalletSnapshot::default(),
                currency: crate::machines::DisplayCurrency::Usd,
                fiat_code: crate::machines::FiatCode::Usd,
                fx_rates: crate::state::FxRates::default(),
                toast,
            }
        }
    }

    #[test]
    fn payment_details_not_found_matches_ts_fixture() {
        assert_parity("payment-details/not-found.html", payment_details_not_found);
    }

    fn friends_empty() -> Element {
        let view = use_signal(|| crate::machines::CollectionView::List);
        let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
        rsx! {
            crate::ui::friends::FriendsPanel {
                chain: "main".to_string(),
                view,
                nav_child,
            }
        }
    }

    #[test]
    fn friends_empty_matches_ts_fixture() {
        assert_parity("friends/empty.html", friends_empty);
    }

    fn add_friend_idle() -> Element {
        let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
        let dock_spec = use_signal(|| Option::<crate::ui::chrome::DockSpec>::None);
        let dock_trigger = use_signal(crate::ui::chrome::DockTrigger::default);
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        rsx! {
            crate::ui::friends::AddFriendPanel {
                nav_child,
                dock_spec,
                dock_trigger,
                toast,
            }
        }
    }

    #[test]
    fn add_friend_idle_matches_ts_fixture() {
        assert_parity("add-friend/idle.html", add_friend_idle);
    }

    fn friend_details_not_found() -> Element {
        let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
        let dock_spec = use_signal(|| Option::<crate::ui::chrome::DockSpec>::None);
        let dock_trigger = use_signal(crate::ui::chrome::DockTrigger::default);
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        rsx! {
            crate::ui::friends::FriendDetailsPanel {
                friend_id: "missing-friend".to_string(),
                chain: "main".to_string(),
                nav_child,
                dock_spec,
                dock_trigger,
                toast,
            }
        }
    }

    #[test]
    fn friend_details_not_found_matches_ts_fixture() {
        assert_parity("friend-details/not-found.html", friend_details_not_found);
    }

    fn connected_apps_empty() -> Element {
        let view = use_signal(|| crate::machines::CollectionView::List);
        let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
        rsx! {
            crate::ui::apps::ConnectedAppsPanel {
                snap: crate::state::WalletSnapshot::default(),
                view,
                nav_child,
            }
        }
    }

    #[test]
    fn connected_apps_empty_matches_ts_fixture() {
        assert_parity("connected-apps/empty.html", connected_apps_empty);
    }

    fn app_details_connected() -> Element {
        let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
        let dock_spec = use_signal(|| Option::<crate::ui::chrome::DockSpec>::None);
        let dock_trigger = use_signal(crate::ui::chrome::DockTrigger::default);
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        let app = crate::state::ConnectedAppRecord {
            origin: "https://market.handcash.io".to_string(),
            name: "HandCash Market".to_string(),
            connected_at: 1700000000000,
            accept_incoming_funds: None,
            expires_at: None,
            origin_bound_in_app: false,
        };
        rsx! {
            crate::ui::apps::AppDetailsPanel {
                origin: app.origin.clone(),
                nav_child,
                dock_spec,
                dock_trigger,
                toast,
                app_override: Some(app),
            }
        }
    }

    #[test]
    fn app_details_connected_matches_ts_fixture() {
        assert_parity("app-details/connected.html", app_details_connected);
    }

    fn settings_fiat_dropdown_closed() -> Element {
        let fiat_code = use_signal(|| crate::machines::FiatCode::Usd);
        rsx! {
            crate::ui::panels::SettingsFiatDropdown { fiat_code }
        }
    }

    #[test]
    fn settings_fiat_dropdown_closed_matches_ts_fixture() {
        assert_parity("settings-fiat-dropdown/closed.html", settings_fiat_dropdown_closed);
    }

    #[cfg(feature = "aeon")]
    fn settings_fiat_dropdown_open_native() -> Element {
        use handcash_machines::fiat_currency_menu::{
            FiatCurrencyMenuEvent, FiatCurrencyMenuMachine, FiatCurrencyMenuState,
        };
        let fiat_code = use_signal(|| crate::machines::FiatCode::Usd);
        let fiat_menu = aeon_dioxus::use_aeon_machine::<FiatCurrencyMenuMachine>();
        if matches!(fiat_menu.state(), FiatCurrencyMenuState::Closed) {
            fiat_menu.send(FiatCurrencyMenuEvent::Toggle);
        }
        let fiat_open = matches!(fiat_menu.state(), FiatCurrencyMenuState::Open);
        let css = &*crate::css_scope::SCOPED_SHEETS;
        let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
        rsx! {
            style { "{css}" }
            style { "{theme}" }
            div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark",
                div { class: "app-shell", style: "width: 720px; height: 640px; padding: 24px;",
                    section { class: "panel settings-panel", style: "width: 100%;",
                        ul { class: "settings-list", style: "width: 100%;",
                    li {
                        style: if fiat_open { "position: relative; z-index: 50;" } else { "position: relative;" },
                        aeon_ui::list_row::Root { "data-aeon-layout": "control",
                            aeon_ui::list_row::Leading { span { class: "settings-row-icon", "$" } }
                            aeon_ui::list_row::Label { "Currency" }
                            aeon_ui::list_row::Description { "Currency for balances and totals." }
                            aeon_ui::list_row::Trailing {
                                crate::ui::panels::SettingsFiatDropdown { fiat_code, menu: Some(fiat_menu) }
                            }
                        }
                    }
                    li {
                        style: "position: relative; height: 64px;",
                        button { id: "following-row-btn", style: "width: 100%; height: 64px;", "Sound effects" }
                    }
                }
                }
                }
            }
        }
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn native_settings_fiat_dropdown_hit_tests_above_following_rows() {
        use aeon_native::{layout::LayoutEngine, mutations::TreeMutationWriter, tree::AeonTree};
        let dir = std::env::temp_dir().join(format!("hc-settings-fiat-layout-{}", std::process::id()));
        let services = crate::state::AppServices::open_in(dir, false).unwrap();
        let mut dom = VirtualDom::new(settings_fiat_dropdown_open_native);
        dom.provide_root_context(services);
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        let mut engine = LayoutEngine::new();
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
        let layout = engine.compute(&tree.nodes, tree.root, 720.0, 640.0, &tokens);
        let trigger = tree.nodes.iter().flatten()
            .find(|n| n.attr("aria-controls") == Some("settings-fiat-dropdown")).unwrap();
        let dropdown = tree.nodes.iter().flatten()
            .find(|n| n.attr("id") == Some("settings-fiat-dropdown")).unwrap();
        let trig_rect = layout.get(trigger.id).unwrap().abs_rect;
        let drop_rect = layout.get(dropdown.id).unwrap().abs_rect;
        assert!(drop_rect.y >= trig_rect.y + trig_rect.height, "dropdown should sit below trigger: trig={trig_rect:?} drop={drop_rect:?}");
        assert!(drop_rect.x >= 0.0 && drop_rect.x + drop_rect.width <= 720.0, "dropdown outside viewport: {drop_rect:?}");
        let options: Vec<_> = tree.nodes.iter().flatten()
            .filter(|n| n.attr("role") == Some("option")).map(|n| n.id).collect();
        assert!(!options.is_empty());
        let first_opt = options[0];
        let opt_rect = layout.get(first_opt).unwrap().abs_rect;
        let hit = aeon_native::hit_test(&tree.nodes, &layout, tree.root,
            opt_rect.x + opt_rect.width / 2.0, opt_rect.y + opt_rect.height / 2.0);
        let mut target = hit;
        while target.is_some() && target != Some(first_opt) {
            target = tree.get(target.unwrap()).and_then(|node| node.parent);
        }
        assert_eq!(target, Some(first_opt), "settings fiat option occluded by following row: opt={opt_rect:?} hit={hit:?}");
    }

    fn settings_preferences_appearance_accept() -> Element {
        use crate::icons::{CoinGlyphIcon, DarkModeIcon, LightModeIcon, LtcGlyphIcon, MonitorIcon, PaletteIcon};
        use crate::state::AcceptedCoins;
        use crate::ui::primitives::{SettingsControlRow, SettingsIconToggle, SettingsIconToggleOption, SettingsSection};
        rsx! {
            SettingsSection {
                title: "Preferences".to_string(),
                part: "preferences",
                ul { class: "settings-list",
                    SettingsControlRow {
                        icon: Some(rsx! { PaletteIcon { size: 20 } }),
                        label: "Appearance".to_string(),
                        description: Some("Follows Omarchy or your system theme.".to_string()),
                        SettingsIconToggle {
                            aria_label: "Appearance".to_string(),
                            value: "system".to_string(),
                            on_change: move |_| {},
                            options: vec![
                                SettingsIconToggleOption {
                                    value: "system".to_string(),
                                    label: "System".to_string(),
                                    icon: rsx! { MonitorIcon { size: 16 } },
                                },
                                SettingsIconToggleOption {
                                    value: "dark".to_string(),
                                    label: "Dark".to_string(),
                                    icon: rsx! { DarkModeIcon { size: 16 } },
                                },
                                SettingsIconToggleOption {
                                    value: "light".to_string(),
                                    label: "Light".to_string(),
                                    icon: rsx! { LightModeIcon { size: 16 } },
                                },
                            ],
                        }
                    }
                    SettingsControlRow {
                        icon: Some(rsx! { CoinGlyphIcon { size: 20 } }),
                        label: "Accept".to_string(),
                        description: Some(format!("{}. {}", AcceptedCoins::Bitcoin.title(), AcceptedCoins::Bitcoin.description())),
                        SettingsIconToggle {
                            aria_label: "Accept".to_string(),
                            value: "bitcoin".to_string(),
                            on_change: move |_| {},
                            options: vec![
                                SettingsIconToggleOption {
                                    value: "bitcoin".to_string(),
                                    label: AcceptedCoins::Bitcoin.title().to_string(),
                                    icon: rsx! { CoinGlyphIcon { size: 16 } },
                                },
                                SettingsIconToggleOption {
                                    value: "all".to_string(),
                                    label: AcceptedCoins::All.title().to_string(),
                                    icon: rsx! {
                                        span { class: "accepted-coins-glyphs",
                                            CoinGlyphIcon { size: 12 }
                                            LtcGlyphIcon { size: 12 }
                                        }
                                    },
                                },
                            ],
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn settings_preferences_appearance_accept_matches_ts_fixture() {
        assert_parity(
            "settings-preferences/appearance-accept.html",
            settings_preferences_appearance_accept,
        );
    }

    fn auth_shell_onboard_entry() -> Element {
        rsx! {
            crate::ui::auth::AuthShell { state: "onboarding",
                crate::ui::auth::OnboardEntryPanel {
                    on_sign_in: move |_| {},
                    on_create: move |_| {},
                    on_migrate: move |_| {},
                }
            }
        }
    }

    #[test]
    fn auth_shell_onboard_entry_matches_ts_fixture() {
        assert_parity("auth-shell/onboard-entry.html", auth_shell_onboard_entry);
    }

    fn auth_create_idle() -> Element {
        let auth_mode = use_signal(|| crate::machines::AuthFormMode::Create);
        let app_machine = aeon_dioxus::use_aeon_machine::<handcash_machines::app::AppMachine>();
        let snapshot = use_signal(crate::state::WalletSnapshot::default);
        let fiat_code = use_signal(|| crate::machines::FiatCode::Usd);
        let fresh_mnemonic = use_signal(|| Option::<String>::None);
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        rsx! {
            crate::ui::auth::AuthFlow {
                is_locked: false,
                auth_mode,
                app_machine,
                snapshot,
                fiat_code,
                fresh_mnemonic,
                toast,
            }
        }
    }

    #[test]
    fn auth_create_idle_matches_ts_fixture() {
        assert_parity("auth-create/idle.html", auth_create_idle);
    }

    fn auth_restore_phrase_idle() -> Element {
        let auth_mode = use_signal(|| crate::machines::AuthFormMode::Phrase);
        let app_machine = aeon_dioxus::use_aeon_machine::<handcash_machines::app::AppMachine>();
        let snapshot = use_signal(crate::state::WalletSnapshot::default);
        let fiat_code = use_signal(|| crate::machines::FiatCode::Usd);
        let fresh_mnemonic = use_signal(|| Option::<String>::None);
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        rsx! {
            crate::ui::auth::AuthFlow {
                is_locked: false,
                auth_mode,
                app_machine,
                snapshot,
                fiat_code,
                fresh_mnemonic,
                toast,
            }
        }
    }

    #[test]
    fn auth_restore_phrase_idle_matches_ts_fixture() {
        assert_parity("auth-restore-phrase/idle.html", auth_restore_phrase_idle);
    }

    fn auth_unlock_idle() -> Element {
        let auth_mode = use_signal(|| crate::machines::AuthFormMode::Unlock);
        let app_machine = aeon_dioxus::use_aeon_machine::<handcash_machines::app::AppMachine>();
        let snapshot = use_signal(crate::state::WalletSnapshot::default);
        let fiat_code = use_signal(|| crate::machines::FiatCode::Usd);
        let fresh_mnemonic = use_signal(|| Option::<String>::None);
        let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
        rsx! {
            crate::ui::auth::AuthFlow {
                is_locked: true,
                auth_mode,
                app_machine,
                snapshot,
                fiat_code,
                fresh_mnemonic,
                toast,
            }
        }
    }

    #[test]
    fn auth_unlock_idle_matches_ts_fixture() {
        assert_parity("auth-unlock/idle.html", auth_unlock_idle);
    }

    fn create_keys_backup_phrase() -> Element {
        rsx! {
            crate::ui::auth::CreateKeysBackupPanel {
                mnemonic: "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond".to_string(),
            }
        }
    }

    #[test]
    fn create_keys_backup_phrase_matches_ts_fixture() {
        assert_parity("create-keys-backup/phrase.html", create_keys_backup_phrase);
    }

    fn onboard_accept_bitcoin() -> Element {
        rsx! {
            crate::ui::auth::OnboardAcceptPanel {
                initial_choice: Some(crate::state::AcceptedCoins::Bitcoin),
                bsv_ready: false,
            }
        }
    }

    #[test]
    fn onboard_accept_bitcoin_matches_ts_fixture() {
        assert_parity("onboard-accept/bitcoin.html", onboard_accept_bitcoin);
    }

    fn onboard_fiat_usd() -> Element {
        rsx! {
            crate::ui::auth::OnboardFiatPanel {
                initial_fiat: crate::machines::FiatCode::Usd,
            }
        }
    }

    #[test]
    fn onboard_fiat_usd_matches_ts_fixture() {
        assert_parity("onboard-fiat/usd.html", onboard_fiat_usd);
    }

    fn onboard_protect_none() -> Element {
        rsx! {
            crate::ui::auth::OnboardProtectPanel {
                none_allowed: true,
                default_mode: "none".to_string(),
            }
        }
    }

    #[test]
    fn onboard_protect_none_matches_ts_fixture() {
        assert_parity("onboard-protect/none.html", onboard_protect_none);
    }

    fn phase_3_to_10_surfaces_smoke() -> Element {
        use crate::ui::{
            app_browser::{AppBrowserPanel, AppBrowserTabSwitcher, AppLaunchMenu, AppLaunchPanel, AppsSearchBar, BrowserTabEntry},
            collectables_extra::{AssetHistoryList, BntAssetView, BntShelf, CollectableListedMark, CollectableSendingMark, DeferredModelViewer, FungibleTokenFace, ItemHistoryEventView},
            devices::{GoogleEmailRecoveryMethods, GoogleLoginPanel, QrScanner},
            import::{ImportItemBrowser, ImportPanel, ImportSecretForm, ImportSourceKind, ImportSourceView, ImportedSourceView},
            permissions::{ActionPermissionDialog, ConnectPermissionDialog, IdentityPublishReview, PendingPromptView, PermissionDetailsPanel},
            platform_extras::{CallDock, ScreenshotToast, UpdatePrompt},
            swaps::{CoinDepositDetails, NetworkPicker, SwapDetailPanel, SwapOffersPanel},
        };
        let connect_prompt = PendingPromptView {
            id: 1,
            kind: "connect".into(),
            origin: "https://market.handcash.io".into(),
            app_name: "HandCash Market".into(),
            method: "connect".into(),
            title: "Connect".into(),
            summary: "Connect wallet".into(),
            details: vec![],
            grant_duration: "week".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        };
        let mut action_prompt = connect_prompt.clone();
        action_prompt.kind = "action".into();
        action_prompt.method = "createAction".into();
        action_prompt.title = "Pay app".into();
        action_prompt.signing_required = true;
        rsx! {
            div {
                ConnectPermissionDialog { pending: Some(connect_prompt) }
                ActionPermissionDialog { pending: Some(action_prompt) }
                PermissionDetailsPanel { origin: "https://market.handcash.io".to_string(), scope_id: "identity".to_string() }
                IdentityPublishReview { stage: Some("reviewing".to_string()) }
                QrScanner { on_scan: move |_| {}, on_cancel: move |_| {} }
                GoogleLoginPanel { on_cancel: move |_| {} }
                GoogleEmailRecoveryMethods {}
                ImportPanel {}
                ImportSecretForm { kind: ImportSourceKind::HandCash, on_submit: move |_| {}, on_back: move |_| {} }
                ImportSourceView {
                    source: ImportedSourceView { id: "s1".to_string(), kind: ImportSourceKind::Phrase, label: "Old".to_string(), handle: None, cash_sats: 1000, item_count: 1, pending_sweep_items: 0, has_scan: true, scan_complete: true, last_sweep_summary: None },
                    on_open_items: move |_| {},
                    on_back: move |_| {},
                }
                ImportItemBrowser { source_label: "Old".to_string(), items: vec![], on_back: move |_| {} }
                FungibleTokenFace { token_id: "tok1".to_string(), sym: "TOK".to_string(), size: 72 }
                DeferredModelViewer { src: "https://example.com/m.glb".to_string(), alt: "Model".to_string() }
                AssetHistoryList { events: vec![ItemHistoryEventView { id: "e1".to_string(), kind: "received".to_string(), title: "Received".to_string(), detail: "From peer".to_string(), when_label: None, contact_label: None, asset_name: None }] }
                CollectableSendingMark { sending: true }
                CollectableListedMark { label: "Listed".to_string() }
                BntShelf { assets: vec![BntAssetView { asset_id: "a1".to_string(), sym: "BNT".to_string(), name: "Token".to_string(), kind: "ft".to_string(), amount_display: "10".to_string(), supply_label: None, image_url: None }] }
                AppLaunchMenu { url: "https://market.handcash.io".to_string(), origin: "https://market.handcash.io".to_string(), name: "Market".to_string() }
                AppLaunchPanel { origin: "https://market.handcash.io".to_string(), name: "Market".to_string(), url: "https://market.handcash.io".to_string() }
                AppsSearchBar { query: String::new(), on_query_change: move |_| {} }
                AppBrowserTabSwitcher { tabs: vec![BrowserTabEntry { origin: "https://market.handcash.io".to_string(), name: "Market".to_string(), url: "https://market.handcash.io".to_string(), preview_data_url: None }], on_select: move |_| {}, on_close: move |_| {}, on_done: move |_| {} }
                AppBrowserPanel { name: "Market".to_string(), origin: "https://market.handcash.io".to_string(), url: "https://market.handcash.io".to_string() }
                CoinDepositDetails { chain: "ltc".to_string(), title: "Received LTC".to_string(), when_label: "Today".to_string() }
                NetworkPicker { value: "bsv".to_string(), on_change: move |_| {} }
                SwapOffersPanel {}
                SwapDetailPanel {}
                UpdatePrompt { phase: "available".to_string(), available_version: Some("1.3.722".to_string()) }
                ScreenshotToast { copied_version: Some("1.3.722".to_string()) }
                CallDock { state: "active".to_string(), peer_label: "$alice".to_string(), status_label: "Connected".to_string(), elapsed_ms: 12_000, encrypted: true }
            }
        }
    }

    #[test]
    fn phase_3_to_10_surfaces_render_with_honest_gating() {
        let html = render(phase_3_to_10_surfaces_smoke);
        for expected in [
            "data-aeon-scope=\"connect-permission\"",
            "data-aeon-scope=\"action-permission\"",
            "data-aeon-scope=\"permission-details\"",
            "data-aeon-part=\"identity-publish-review\"",
            "data-aeon-scope=\"qr-scanner\"",
            "data-aeon-scope=\"google-login\"",
            "data-aeon-scope=\"handcash-recovery\"",
            "data-aeon-scope=\"legacy-import\"",
            "data-aeon-scope=\"model-viewer\"",
            "data-aeon-scope=\"item-history\"",
            "data-aeon-scope=\"bnt-holdings\"",
            "data-aeon-scope=\"app-browser\"",
            "data-aeon-scope=\"network-picker\"",
            "data-aeon-scope=\"swap-offers\"",
            "data-aeon-scope=\"swap-detail\"",
            "data-aeon-scope=\"app-update\"",
            "data-aeon-scope=\"call-dock\"",
            "data-aeon-state=\"ready\"",
        ] {
            assert!(html.contains(expected), "missing expected SSR marker: {expected}");
        }
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn native_all_dropdowns_interactive_e2e() {
        use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
        use crate::machines::{DisplayCurrency, FiatCode, NavChild, NavSection, ToastNotice};
        use crate::state::{AcceptedCoins, AppServices, FxRates, SessionSummary, WalletSnapshot};
        use crate::theme::{build_theme_override_css, AppearancePreference, HandCashThemeProvider, ResolvedTheme};
        use crate::ui::dashboard::Dashboard;
        use aeon_dioxus::use_aeon_machine;
        use aeon_native::{AeonNativeSession, NodeId};
        use dioxus::html::input_data::MouseButton;
        use handcash_machines::app::AppMachine;
        use std::sync::Arc;

        #[component]
        fn DropdownHarness(compact: bool) -> Element {
            let app_machine = use_aeon_machine::<AppMachine>();
            let snapshot = use_signal(WalletSnapshot::default);
            let nav_section = use_signal(|| NavSection::Activity);
            let nav_child = use_signal(|| Option::<NavChild>::None);
            let currency = use_signal(|| DisplayCurrency::Bsv);
            let fiat_code = use_signal(|| FiatCode::Usd);
            let fx_rates = use_signal(FxRates::default);
            let accepted_coins = use_signal(|| AcceptedCoins::Bitcoin);
            let appearance = use_signal(|| AppearancePreference::Dark);
            let toast = use_signal(|| Option::<ToastNotice>::None);
            let fresh_mnemonic = use_signal(|| Option::<String>::None);
            let profile = SessionSummary {
                handle: "$tester".into(),
                chain: "main".into(),
                address: "1TesterAddr".into(),
                identity_key: "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                account_id: "a0".into(),
                account_index: 0,
                toolbox_db_name: "test_db".into(),
                generation: 1,
                has_mnemonic: true,
                derivation: "brc42".into(),
            };
            let css = &*SCOPED_SHEETS;
            let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());
            let root_class = if compact {
                format!("{ROOT_CLASSES} layout-compact")
            } else {
                ROOT_CLASSES.to_string()
            };
            rsx! {
                HandCashThemeProvider {
                    mode: ResolvedTheme::dark_handcash().mode,
                    style { "{css}" }
                    style { "{theme}" }
                    div {
                        class: "{root_class}",
                        "data-hc": "",
                        "data-aeon-mode": "dark",
                        "data-aeon-platform": PLATFORM,
                        Dashboard {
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
                }
            }
        }

        fn find_by_class(session: &AeonNativeSession, class: &str) -> Option<NodeId> {
            session
                .tree
                .nodes
                .iter()
                .flatten()
                .find(|n| n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == class)))
                .map(|n| n.id)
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

        fn click_center(session: &mut AeonNativeSession, id: NodeId) {
            let rect = session.layout.get(id).expect("layout rect").abs_rect;
            assert!(rect.width > 1.0 && rect.height > 1.0, "zero-sized node {id:?}: {rect:?}");
            let x = rect.x + rect.width / 2.0;
            let y = rect.y + rect.height / 2.0;
            session.dispatch_pointer_down(x, y, MouseButton::Primary);
            assert!(session.dispatch_pointer_up(x, y, MouseButton::Primary), "click not delivered for {id:?}");
        }

        for (label, w, h, compact) in [("wide", 1120.0_f32, 820.0_f32, false), ("compact", 420.0_f32, 820.0_f32, true)] {
            let dir = std::env::temp_dir().join(format!(
                "hc-aeon-dropdowns-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let services: Arc<AppServices> = AppServices::open_in(dir.clone(), false).expect("open test services");
            let dom = VirtualDom::new_with_props(DropdownHarness, DropdownHarnessProps { compact });
            dom.provide_root_context(services);
            let mut session = AeonNativeSession::from_virtual_dom(dom, w, h);

            // Fiat currency trigger opens and closes dropdown.
            let fiat_trigger = find_by_class(&session, "fiat-currency-trigger")
                .unwrap_or_else(|| panic!("{label}: missing fiat-currency-trigger"));
            assert!(find_by_id(&session, "fiat-currency-dropdown").is_none(), "{label}: fiat dropdown initially closed");
            click_center(&mut session, fiat_trigger);
            assert!(find_by_id(&session, "fiat-currency-dropdown").is_some(), "{label}: fiat dropdown did not open");
            let fiat_trigger = find_by_class(&session, "fiat-currency-trigger").unwrap();
            click_center(&mut session, fiat_trigger);
            assert!(find_by_id(&session, "fiat-currency-dropdown").is_none(), "{label}: fiat dropdown did not close");

            // Wallet account identity trigger opens and closes dropdown.
            let acct_trigger = find_by_class(&session, "wallet-hero-identity")
                .unwrap_or_else(|| panic!("{label}: missing wallet-hero-identity"));
            assert!(find_by_id(&session, "wallet-account-dropdown").is_none(), "{label}: account dropdown initially closed");
            click_center(&mut session, acct_trigger);
            assert!(find_by_id(&session, "wallet-account-dropdown").is_some(), "{label}: account dropdown did not open");
            let acct_trigger = find_by_class(&session, "wallet-hero-identity").unwrap();
            click_center(&mut session, acct_trigger);
            assert!(find_by_id(&session, "wallet-account-dropdown").is_none(), "{label}: account dropdown did not close");

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(feature = "aeon")]
    #[tokio::test(flavor = "multi_thread")]
    async fn native_handcash_app_hero_dropdowns_interactive() {
        use crate::startup::{HandCashBootstrapApp, StartupHandle, StartupPhase};
        use crate::state::AppServices;
        use aeon_native::{AeonNativeSession, NodeId};
        use dioxus::html::input_data::MouseButton;
        use std::future::Future;
        use std::pin::pin;
        use std::task::{Context, Poll};

        tokio::task::block_in_place(|| {
            let dir = std::env::temp_dir().join(format!(
                "hc-aeon-full-dropdowns-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let services = AppServices::open_in(dir.clone(), false).expect("open test services");
            services
                .create_vault("dropdown-test", "DropdownTest123!", "main")
                .expect("create vault");
            let (tx, rx) = tokio::sync::watch::channel(StartupPhase::Loading {
                label: "Loading",
                step: 0,
                total: 3,
            });
            let dom = VirtualDom::new(HandCashBootstrapApp);
            dom.provide_root_context(StartupHandle { rx });
            let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);
            session.set_scale_factor(1.25);
            let _ = tx.send(StartupPhase::Ready(services));

            fn pump_work(session: &mut AeonNativeSession) {
                let waker = std::task::Waker::noop();
                let mut cx = Context::from_waker(waker);
                for _ in 0..8 {
                    let ready = {
                        let mut fut = pin!(session.dom.wait_for_work());
                        matches!(fut.as_mut().poll(&mut cx), Poll::Ready(()))
                    };
                    if !ready {
                        break;
                    }
                    session.sync();
                }
                if session.tree.dirty_layout {
                    session.relayout();
                }
                let _ = session.paint_scene();
            }
            pump_work(&mut session);

            fn find_by_class(session: &AeonNativeSession, class: &str) -> Option<NodeId> {
                session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == class)))
                    .map(|n| n.id)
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
            fn click_center(session: &mut AeonNativeSession, id: NodeId) {
                let rect = session.layout.get(id).expect("layout rect").abs_rect;
                let x = rect.x + rect.width / 2.0;
                let y = rect.y + rect.height / 2.0;
                session.dispatch_pointer_move(x, y);
                session.dispatch_pointer_down(x, y, MouseButton::Primary);
                assert!(session.dispatch_pointer_up(x, y, MouseButton::Primary), "click not delivered for {id:?}");
                pump_work(session);
            }

            fn dump_ancestors(session: &AeonNativeSession, label: &str, start: NodeId) {
                let mut cur = Some(start);
                let mut depth = 0;
                while let Some(id) = cur {
                    let n = session.tree.get(id).unwrap();
                    let c = session.layout.get(id).unwrap();
                    eprintln!(
                        "[{label} anc {depth}] {id:?} id={:?} class={:?} rect={:?} ov=({:?},{:?}) z={} op={}",
                        n.attr("id"),
                        n.attr("class"),
                        c.abs_rect,
                        c.style.overflow_x,
                        c.style.overflow_y,
                        c.style.z_index,
                        c.style.opacity
                    );
                    cur = n.parent;
                    depth += 1;
                }
            }
            let mut renderer = aeon_native::HeadlessRenderer::new().ok();

            let acct = find_by_class(&session, "wallet-hero-identity").expect("wallet-hero-identity");
            click_center(&mut session, acct);
            let acct_dd = find_by_id(&session, "wallet-account-dropdown");
            eprintln!("[bootstrap-app] acct_dd after click 1 = {acct_dd:?}");
            assert!(acct_dd.is_some(), "wallet-account-dropdown did not open in HandCashBootstrapApp");
            dump_ancestors(&session, "acct_dd", acct_dd.unwrap());
            let dd_layout = session.layout.get(acct_dd.unwrap()).unwrap();
            let dd_cx = dd_layout.abs_rect.x + dd_layout.abs_rect.width * 0.5;
            let dd_cy = dd_layout.abs_rect.y + dd_layout.abs_rect.height * 0.7;
            let dd_hit = session.hit_test(dd_cx, dd_cy);
            eprintln!("[bootstrap-app] acct_dd hit_test({dd_cx:.1},{dd_cy:.1}) = {dd_hit:?} class={:?}", dd_hit.and_then(|id| session.tree.get(id)).and_then(|n| n.attr("class")));
            if let Some(ref mut r) = renderer {
                if let Ok(bytes) = r.render_session_png(&mut session, Default::default()) { let _ = std::fs::write("/home/spider/Work/handcash/HANDCASH-DESKTOP/.alignity/renders/debug-acct-dd.png", bytes); }
            }

            let acct2 = find_by_class(&session, "wallet-hero-identity").unwrap();
            click_center(&mut session, acct2);
            assert!(find_by_id(&session, "wallet-account-dropdown").is_none(), "wallet-account-dropdown did not close");

            let fiat = find_by_class(&session, "fiat-currency-trigger").expect("fiat-currency-trigger");
            click_center(&mut session, fiat);
            let fiat_dd = find_by_id(&session, "fiat-currency-dropdown");
            eprintln!("[bootstrap-app] fiat_dd after click 1 = {fiat_dd:?}");
            assert!(fiat_dd.is_some(), "fiat-currency-dropdown did not open in HandCashBootstrapApp");
            dump_ancestors(&session, "fiat_dd", fiat_dd.unwrap());
            let fdd_layout = session.layout.get(fiat_dd.unwrap()).unwrap();
            let fdd_cx = fdd_layout.abs_rect.x + fdd_layout.abs_rect.width * 0.5;
            let fdd_cy = fdd_layout.abs_rect.y + fdd_layout.abs_rect.height * 0.5;
            let fdd_hit = session.hit_test(fdd_cx, fdd_cy);
            eprintln!("[bootstrap-app] fiat_dd hit_test({fdd_cx:.1},{fdd_cy:.1}) = {fdd_hit:?} class={:?}", fdd_hit.and_then(|id| session.tree.get(id)).and_then(|n| n.attr("class")));
            if let Some(ref mut r) = renderer {
                if let Ok(bytes) = r.render_session_png(&mut session, Default::default()) { let _ = std::fs::write("/home/spider/Work/handcash/HANDCASH-DESKTOP/.alignity/renders/debug-fiat-dd.png", bytes); }
            }

            // Click an actual currency option inside fiat dropdown (should close dropdown)
            let eur_opt = session.tree.nodes.iter().flatten().find(|n| {
                n.attr("class").is_some_and(|c| c.contains("wallet-account-option"))
                    && n.attr("aria-selected") != Some("true")
            }).map(|n| n.id).expect("non-selected fiat option");
            let eur_rect = session.layout.get(eur_opt).expect("eur_opt rect").abs_rect;
            let eur_hit = session.hit_test(eur_rect.x + eur_rect.width * 0.5, eur_rect.y + eur_rect.height * 0.5);
            eprintln!("[bootstrap-app] eur_opt={eur_opt:?} rect={eur_rect:?} hit={eur_hit:?}");
            click_center(&mut session, eur_opt);
            assert!(find_by_id(&session, "fiat-currency-dropdown").is_none(), "fiat-currency-dropdown did not close after picking option");

            // Compact viewport (500x800): test both dropdowns and picking an option
            session.set_viewport(500.0, 800.0);
            session.sync();
            pump_work(&mut session);

            let c_acct = find_by_class(&session, "wallet-hero-identity").expect("compact wallet-hero-identity");
            let c_acct_rect = session.layout.get(c_acct).expect("c_acct rect").abs_rect;
            eprintln!("[compact] acct trigger rect={c_acct_rect:?}");
            click_center(&mut session, c_acct);
            let c_acct_dd = find_by_id(&session, "wallet-account-dropdown");
            eprintln!("[compact] acct_dd = {c_acct_dd:?}");
            assert!(c_acct_dd.is_some(), "compact: wallet-account-dropdown did not open");
            dump_ancestors(&session, "compact_acct_dd", c_acct_dd.unwrap());
            let c_acct2 = find_by_class(&session, "wallet-hero-identity").unwrap();
            click_center(&mut session, c_acct2);
            assert!(find_by_id(&session, "wallet-account-dropdown").is_none(), "compact: wallet-account-dropdown did not close");

            let c_fiat = find_by_class(&session, "fiat-currency-trigger").expect("compact fiat-currency-trigger");
            let c_fiat_rect = session.layout.get(c_fiat).expect("c_fiat rect").abs_rect;
            eprintln!("[compact] fiat trigger rect={c_fiat_rect:?}");
            click_center(&mut session, c_fiat);
            let c_fiat_dd = find_by_id(&session, "fiat-currency-dropdown");
            eprintln!("[compact] fiat_dd = {c_fiat_dd:?}");
            assert!(c_fiat_dd.is_some(), "compact: fiat-currency-dropdown did not open");
            dump_ancestors(&session, "compact_fiat_dd", c_fiat_dd.unwrap());
            let c_fiat2 = find_by_class(&session, "fiat-currency-trigger").unwrap();
            click_center(&mut session, c_fiat2);
            assert!(find_by_id(&session, "fiat-currency-dropdown").is_none(), "compact: fiat-currency-dropdown did not close");

            // Also verify Send and Swap buttons open their child panels in both wide and compact layouts.
            for (mode_label, w, h) in [("wide", 1120.0_f32, 760.0_f32), ("compact", 650.0_f32, 760.0_f32)] {
                session.set_viewport(w, h);
                session.sync();
                pump_work(&mut session);

                // Click SEND
                let send_btn = session.tree.nodes.iter().flatten().find(|n| {
                    n.tag() == Some("button")
                        && n.attr("class").is_some_and(|c| c.contains("btn-icon") && !c.contains("wallet-action--swap"))
                        && session.tree.nodes.iter().flatten().any(|ch| {
                            ch.parent == Some(n.id) || ch.parent.and_then(|p| session.tree.get(p)).and_then(|p| p.parent) == Some(n.id)
                        })
                        && {
                            let mut stack = vec![n.id];
                            let mut has_send = false;
                            while let Some(cur) = stack.pop() {
                                if let Some(cn) = session.tree.get(cur) {
                                    if let aeon_native::NodeKind::Text { content: ref t } = cn.kind {
                                        if t.trim() == "SEND" { has_send = true; break; }
                                    }
                                    stack.extend(cn.children.iter().copied());
                                }
                            }
                            has_send
                        }
                }).map(|n| n.id).unwrap_or_else(|| panic!("{mode_label}: missing SEND button"));
                click_center(&mut session, send_btn);
                let has_send_crumb = session.tree.nodes.iter().flatten().any(|n| {
                    n.attr("class").is_some_and(|c| c.contains("nav-breadcrumb-current"))
                });
                assert!(has_send_crumb, "{mode_label}: SEND button did not open SendPanel");

                // Close via Back button
                let back_btn = session.tree.nodes.iter().flatten().find(|n| {
                    n.attr("aria-label") == Some("Back")
                }).map(|n| n.id).unwrap_or_else(|| panic!("{mode_label}: missing Back button after SEND"));
                click_center(&mut session, back_btn);

                // Click SWAP (if multi_coin enabled)
                if let Some(swap_btn) = find_by_class(&session, "wallet-action--swap") {
                    click_center(&mut session, swap_btn);
                    let has_swap_crumb = session.tree.nodes.iter().flatten().any(|n| {
                        n.attr("class").is_some_and(|c| c.contains("nav-breadcrumb-current"))
                    });
                    assert!(has_swap_crumb, "{mode_label}: SWAP button did not open SwapPanel");
                    let back_btn2 = session.tree.nodes.iter().flatten().find(|n| {
                        n.attr("aria-label") == Some("Back")
                    }).map(|n| n.id).unwrap_or_else(|| panic!("{mode_label}: missing Back button after SWAP"));
                    click_center(&mut session, back_btn2);
                }
            }

            // Verify seamless desktop-to-mobile responsive transition across desktop, boundary,
            // former mid-size dead zone (821-900px), and mobile widths: right column must stay
            // visible beside dashboard-main for all wide widths (>= 901px) and cleanly transition
            // to compact/mobile layout (compact ticker + bottom nav bar) for <= 900px.
            for (label, w, h, expect_wide) in [
                ("desktop-1120", 1120.0_f32, 760.0_f32, true),
                ("wide-edge-901", 901.0_f32, 760.0_f32, true),
                ("compact-edge-900", 900.0_f32, 760.0_f32, false),
                ("mid-860", 860.0_f32, 760.0_f32, false),
                ("mid-821", 821.0_f32, 760.0_f32, false),
                ("compact-820", 820.0_f32, 760.0_f32, false),
                ("mobile-420", 420.0_f32, 760.0_f32, false),
            ] {
                session.set_viewport(w, h);
                session.sync();
                pump_work(&mut session);

                let main_id = find_by_class(&session, "dashboard-main")
                    .unwrap_or_else(|| panic!("{label}: missing .dashboard-main"));
                let side_id = find_by_class(&session, "dashboard-side")
                    .unwrap_or_else(|| panic!("{label}: missing .dashboard-side"));
                let ticker_id = find_by_class(&session, "compact-only-ticker")
                    .unwrap_or_else(|| panic!("{label}: missing .compact-only-ticker"));
                let nav_bar_id = find_by_class(&session, "wallet-nav-bar")
                    .unwrap_or_else(|| panic!("{label}: missing .wallet-nav-bar"));
                let top_tabs_id = find_by_class(&session, "wallet-nav-titlebar-tabs")
                    .unwrap_or_else(|| panic!("{label}: missing .wallet-nav-titlebar-tabs"));

                let main_r = session.layout.get(main_id).expect("main rect").abs_rect;
                let side_r = session.layout.get(side_id).map(|l| l.abs_rect);
                let ticker_r = session.layout.get(ticker_id).map(|l| l.abs_rect);
                let bar_r = session.layout.get(nav_bar_id).map(|l| l.abs_rect);
                let tabs_r = session.layout.get(top_tabs_id).map(|l| l.abs_rect);

                if expect_wide {
                    let side_r = side_r.unwrap_or_else(|| {
                        panic!("{label}: right column (.dashboard-side) not laid out in wide mode: main={main_r:?}")
                    });
                    let tabs_r = tabs_r.unwrap_or_else(|| {
                        panic!("{label}: desktop top nav tabs not laid out in wide mode")
                    });
                    assert!(
                        side_r.width >= 200.0 && side_r.height >= 200.0,
                        "{label}: right column (.dashboard-side) disappeared in wide mode: side={side_r:?} main={main_r:?}"
                    );
                    assert!(
                        side_r.x >= main_r.x + main_r.width - 1.0 && side_r.x + side_r.width <= w + 2.0,
                        "{label}: right column must sit to the right of main within viewport: side={side_r:?} main={main_r:?}"
                    );
                    assert!(
                        tabs_r.width > 100.0 && tabs_r.height > 20.0,
                        "{label}: desktop top nav tabs missing in wide mode: tabs={tabs_r:?}"
                    );
                    assert!(
                        bar_r.is_none_or(|r| r.height <= 1.0),
                        "{label}: mobile bottom nav bar should be hidden in wide mode: bar={bar_r:?}"
                    );
                    assert!(
                        ticker_r.is_none_or(|r| r.height <= 1.0),
                        "{label}: compact ticker should be hidden in wide mode: ticker={ticker_r:?}"
                    );
                } else {
                    let ticker_r = ticker_r.unwrap_or_else(|| {
                        panic!("{label}: compact ticker not laid out in compact mode")
                    });
                    let bar_r = bar_r.unwrap_or_else(|| {
                        panic!("{label}: mobile bottom nav bar not laid out in compact mode")
                    });
                    assert!(
                        side_r.is_none_or(|r| r.width <= 1.0 || r.height <= 1.0),
                        "{label}: desktop right column should be hidden in compact mode: side={side_r:?}"
                    );
                    assert!(
                        ticker_r.width > 100.0 && ticker_r.height > 20.0,
                        "{label}: compact ticker should be visible in compact mode: ticker={ticker_r:?}"
                    );
                    assert!(
                        bar_r.width > 100.0 && bar_r.height >= 36.0,
                        "{label}: mobile bottom nav bar should be visible in compact mode: bar={bar_r:?}"
                    );
                    assert!(
                        tabs_r.is_none_or(|r| r.height <= 1.0),
                        "{label}: desktop top nav tabs should be hidden in compact mode: tabs={tabs_r:?}"
                    );
                }
            }

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn native_search_popover_and_recent_activity_width() {
        use crate::AppServices;
        use aeon_native::{AeonNativeSession, NodeId};
        use dioxus::html::input_data::MouseButton;
        use handcash_storage::ItemCardRow;
        use std::future::Future;
        use std::pin::pin;
        use std::sync::Arc;
        use std::task::{Context, Poll};

        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let dir = std::env::temp_dir().join(format!(
            "hc-aeon-search-recent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _phrase) = svc.create_vault("alice", "supersecret123", "main").unwrap();
        svc.add_friend("021111111111111111111111111111111111111111111111111111111111111111", Some("Bob"))
            .unwrap();
        let _ = svc
            .engine
            .runtime_handle()
            .block_on(svc.engine.upsert_item_with_art(
                &summary.account_id,
                summary.generation,
                ItemCardRow {
                    outpoint: "a".repeat(64) + ".0",
                    origin_outpoint: "b".repeat(64) + ".0",
                    basket: "1sat".into(),
                    name: "Alpha Fox #1".into(),
                    mime: "image/png".into(),
                    issuer_key: None,
                    authenticity_status: "brc150".into(),
                    authenticity_reason: None,
                    verified_at_ms: Some(1_700_000_000_000),
                    art_blob_hash: None,
                    sort_key: 1_700_000_000_000,
                },
                None,
            ));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dom = VirtualDom::new(crate::HandCashApp);
            dom.provide_root_context(Arc::clone(&svc));
            let mut session = AeonNativeSession::from_virtual_dom(dom, 1230.0, 815.0);
            fn pump(session: &mut AeonNativeSession) {
                let waker = std::task::Waker::noop();
                let mut cx = Context::from_waker(waker);
                for _ in 0..8 {
                    let ready = {
                        let mut fut = pin!(session.dom.wait_for_work());
                        matches!(fut.as_mut().poll(&mut cx), Poll::Ready(()))
                    };
                    if !ready {
                        break;
                    }
                    session.sync();
                    session.relayout();
                }
                session.relayout();
                let _ = session.paint_scene();
            }
            fn click_id(session: &mut AeonNativeSession, id: NodeId) {
                let r = session.layout.get(id).expect("layout rect").abs_rect;
                let x = r.x + r.width * 0.5;
                let y = r.y + r.height * 0.5;
                session.dispatch_pointer_move(x, y);
                session.dispatch_pointer_down(x, y, MouseButton::Primary);
                assert!(
                    session.dispatch_pointer_up(x, y, MouseButton::Primary),
                    "click not delivered for {id:?}"
                );
                pump(session);
            }
            pump(&mut session);

            let has_cls = |n: &aeon_native::NodeData, cls: &str| -> bool {
                n.attr("class")
                    .is_some_and(|c| c.split_whitespace().any(|tok| tok == cls))
            };
            let find_by_class = |s: &AeonNativeSession, cls: &str| -> Option<NodeId> {
                s.tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| has_cls(n, cls))
                    .map(|n| n.id)
            };

            // 1) Recent Activity side column must stay <= 320px wide and history-panel must stay within it.
            let side_id = find_by_class(&session, "dashboard-side").expect("dashboard-side");
            let hist_id = find_by_class(&session, "history-panel").expect("history-panel");
            let side_r = session.layout.get(side_id).expect("side rect").abs_rect;
            let hist_r = session.layout.get(hist_id).expect("hist rect").abs_rect;
            assert!(
                side_r.width >= 300.0 && side_r.width <= 322.0,
                "dashboard-side must be ~320px wide on desktop, got {side_r:?}"
            );
            assert!(
                hist_r.width <= side_r.width + 1.0 && hist_r.x + hist_r.width <= side_r.x + side_r.width + 1.0,
                "recent activity history-panel must stay within dashboard-side: hist={hist_r:?} side={side_r:?}"
            );

            // 2) Switch to Connect (Apps) and Friends: verify magnifying dropdown in titlebar and no inline search container.
            for (tab_title, search_id) in [
                ("Connect", "apps-search-input"),
                ("Friends", "friends-search-input"),
            ] {
                let tab_id = session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| {
                        n.tag() == Some("button")
                            && n.attr("role") == Some("tab")
                            && n.attr("title") == Some(tab_title)
                            && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 10.0)
                    })
                    .map(|n| n.id)
                    .unwrap_or_else(|| panic!("missing visible {tab_title} tab"));
                click_id(&mut session, tab_id);

                // No inline search input visible before opening the magnifying glass dropdown.
                let inline_input = session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| n.attr("id") == Some(search_id));
                assert!(
                    inline_input.is_none(),
                    "{tab_title}: search input must only live inside the closed magnifying dropdown, not inline"
                );

                // Magnifying glass trigger must be visible in the desktop titlebar.
                let titlebar_actions_id = find_by_class(&session, "wallet-nav-titlebar-actions")
                    .expect("missing .wallet-nav-titlebar-actions");
                let mut stack = vec![titlebar_actions_id];
                let mut trigger_id = None;
                while let Some(cur) = stack.pop() {
                    if let Some(n) = session.tree.get(cur) {
                        if n.tag() == Some("button")
                            && n.attr("data-aeon-part") == Some("trigger")
                            && n.attr("title") == Some("Search")
                        {
                            trigger_id = Some(n.id);
                            break;
                        }
                        stack.extend(n.children.iter().copied());
                    }
                }
                let trigger_id = trigger_id.unwrap_or_else(|| {
                    panic!("{tab_title}: missing visible magnifying search button in titlebar");
                });
                let trig_r = session.layout.get(trigger_id).unwrap().abs_rect;
                assert!(
                    trig_r.width >= 32.0 && trig_r.height >= 28.0,
                    "{tab_title}: magnifying search button squished: {trig_r:?}"
                );
                if let Some(svg_node) = session.tree.nodes.iter().flatten().find(|n| {
                    n.tag() == Some("svg") && session.tree.ancestors(n.id).contains(&trigger_id)
                }) {
                    let svg_r = session.layout.get(svg_node.id).unwrap().abs_rect;
                    assert!(
                        svg_r.width >= 15.0
                            && svg_r.height >= 15.0
                            && (svg_r.width - svg_r.height).abs() <= 1.0,
                        "{tab_title}: magnifying search svg distorted: {svg_r:?}"
                    );
                }
                click_id(&mut session, trigger_id);

                // Popover content must open directly below the magnifying trigger within viewport bounds.
                let content_id = find_by_class(&session, "panel-search-popover-content")
                    .unwrap_or_else(|| panic!("{tab_title}: clicking magnifying glass did not open search dropdown"));
                let cont_r = session.layout.get(content_id).expect("popover rect").abs_rect;
                assert!(
                    cont_r.width >= 240.0 && cont_r.height >= 40.0,
                    "{tab_title}: search dropdown collapsed: {cont_r:?}"
                );
                assert!(
                    cont_r.y >= trig_r.y + trig_r.height - 1.0,
                    "{tab_title}: search dropdown must open below trigger: cont={cont_r:?} trig={trig_r:?}"
                );
                assert!(
                    cont_r.x >= 0.0 && cont_r.x + cont_r.width <= 1230.0 + 1.0,
                    "{tab_title}: search dropdown offscreen horizontally: cont={cont_r:?}"
                );
                let opened_input = session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| n.attr("id") == Some(search_id));
                assert!(
                    opened_input.is_some(),
                    "{tab_title}: search input {search_id} missing inside opened dropdown"
                );

                // Clicking outside on the hero/dashboard closes the dropdown.
                session.dispatch_pointer_move(100.0, 140.0);
                session.dispatch_pointer_down(100.0, 140.0, MouseButton::Primary);
                let _ = session.dispatch_pointer_up(100.0, 140.0, MouseButton::Primary);
                pump(&mut session);
                assert!(
                    find_by_class(&session, "panel-search-popover-content").is_none(),
                    "{tab_title}: clicking outside did not close search dropdown"
                );
            }

            // 3) Collect tab must never render an inline .collectables-search-field container.
            let collect_tab_id = session
                .tree
                .nodes
                .iter()
                .flatten()
                .find(|n| {
                    n.tag() == Some("button")
                        && n.attr("role") == Some("tab")
                        && n.attr("title") == Some("Collect")
                        && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 10.0)
                })
                .map(|n| n.id)
                .expect("missing visible Collect tab");
            click_id(&mut session, collect_tab_id);
            assert!(
                find_by_class(&session, "collectables-search-field").is_none(),
                "Collect must not render an inline collectables-search-field container"
            );

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    #[cfg(feature = "aeon")]
    fn ticker_side_panel_keeps_fixed_height_when_choosing_coin() {
        use aeon_native::{AeonNativeSession, NodeId};
        use dioxus::html::input_data::MouseButton;
        use std::future::Future;
        use std::pin::pin;
        use std::sync::Arc;
        use std::task::{Context, Poll};

        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let dir = std::env::temp_dir().join(format!(
            "hc-aeon-ticker-fixed-height-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = crate::AppServices::open_in(dir.clone(), false).unwrap();
        let (_summary, _phrase) = svc.create_vault("alice", "supersecret123", "main").unwrap();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dom = VirtualDom::new(crate::HandCashApp);
            dom.provide_root_context(Arc::clone(&svc));
            let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 820.0);
            fn pump(session: &mut AeonNativeSession) {
                let waker = std::task::Waker::noop();
                let mut cx = Context::from_waker(waker);
                for _ in 0..8 {
                    let ready = {
                        let mut fut = pin!(session.dom.wait_for_work());
                        matches!(fut.as_mut().poll(&mut cx), Poll::Ready(()))
                    };
                    if !ready {
                        break;
                    }
                    session.sync();
                    session.relayout();
                }
                session.relayout();
                let _ = session.paint_scene();
            }
            fn click_id(session: &mut AeonNativeSession, id: NodeId) {
                let r = session.layout.get(id).expect("layout rect").abs_rect;
                let x = r.x + r.width * 0.5;
                let y = r.y + r.height * 0.5;
                session.dispatch_pointer_move(x, y);
                session.dispatch_pointer_down(x, y, MouseButton::Primary);
                let _ = session.dispatch_pointer_up(x, y, MouseButton::Primary);
                pump(session);
            }
            fn find_side_ticker(session: &AeonNativeSession) -> NodeId {
                session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| {
                        n.attr("data-aeon-scope") == Some("what-is-bsv")
                            && n.attr("data-aeon-shell") == Some("wide")
                    })
                    .map(|n| n.id)
                    .expect("missing wide what-is-bsv panel")
            }

            session.sync();
            pump(&mut session);

            for (label, w, h) in [
                ("wide-1120x700", 1120.0_f32, 700.0_f32),
                ("wide-1120x820", 1120.0_f32, 820.0_f32),
                ("wide-1120x960", 1120.0_f32, 960.0_f32),
            ] {
                session.set_viewport(w, h);
                session.sync();
                pump(&mut session);

                let ticker_id = find_side_ticker(&session);
                let before = session.layout.get(ticker_id).expect("ticker rect before").abs_rect;
                let parent_id = session.tree.ancestors(ticker_id).last().copied();
                eprintln!("{label} BEFORE parent={:?}", parent_id.and_then(|p| session.layout.get(p).map(|l| (p, l.abs_rect))));
                if let Some(p) = parent_id {
                    if let Some(pn) = session.tree.get(p) {
                        for &c in &pn.children {
                            let cls = session.tree.get(c).and_then(|n| n.attr("class"));
                            let r = session.layout.get(c).map(|l| l.abs_rect);
                            eprintln!("  sib {c:?} class={cls:?} rect={r:?}");
                        }
                    }
                }
                if let Some(tn) = session.tree.get(ticker_id) {
                    for &c in &tn.children {
                        let cls = session.tree.get(c).and_then(|n| n.attr("class"));
                        let scope = session.tree.get(c).and_then(|n| n.attr("data-aeon-scope"));
                        let r = session.layout.get(c).map(|l| l.abs_rect);
                        eprintln!("  child {c:?} class={cls:?} scope={scope:?} rect={r:?}");
                    }
                }
                let trigger_id = session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| {
                        n.attr("data-aeon-part") == Some("coin-trigger")
                            && session.tree.ancestors(n.id).contains(&ticker_id)
                    })
                    .map(|n| n.id)
                    .expect("missing coin-trigger in side ticker");
                click_id(&mut session, trigger_id);

                let ticker_id_after = find_side_ticker(&session);
                assert_eq!(
                    session.tree.get(ticker_id_after).and_then(|n| n.attr("data-aeon-state")),
                    Some("choosing"),
                    "{label}: clicking coin-trigger should enter choosing state"
                );
                let after = session.layout.get(ticker_id_after).expect("ticker rect after").abs_rect;
                let parent_after = session.tree.ancestors(ticker_id_after).last().copied();
                eprintln!("{label} AFTER parent={:?}", parent_after.and_then(|p| session.layout.get(p).map(|l| (p, l.abs_rect))));
                if let Some(p) = parent_after {
                    if let Some(pn) = session.tree.get(p) {
                        for &c in &pn.children {
                            let cls = session.tree.get(c).and_then(|n| n.attr("class"));
                            let r = session.layout.get(c).map(|l| l.abs_rect);
                            eprintln!("  sib {c:?} class={cls:?} rect={r:?}");
                        }
                    }
                }
                if let Some(tn) = session.tree.get(ticker_id_after) {
                    for &c in &tn.children {
                        let cls = session.tree.get(c).and_then(|n| n.attr("class"));
                        let scope = session.tree.get(c).and_then(|n| n.attr("data-aeon-scope"));
                        let r = session.layout.get(c).map(|l| l.abs_rect);
                        eprintln!("  child {c:?} class={cls:?} scope={scope:?} rect={r:?}");
                    }
                }
                eprintln!("{label}: before={before:?} after={after:?}");
                assert!(
                    (after.height - before.height).abs() <= 1.0,
                    "{label}: right currency section height changed when opening dropdown: before={} after={}",
                    before.height,
                    after.height
                );

                let first_opt = session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| n.attr("data-aeon-part") == Some("coin"))
                    .map(|n| n.id)
                    .expect("missing coin option in choosing state");
                click_id(&mut session, first_opt);
            }

            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}
