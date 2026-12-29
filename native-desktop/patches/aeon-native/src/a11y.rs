//! Native OS accessibility projection via AccessKit.
//!
//! Projects roles, states, labels, bounds, live regions, and relations directly from
//! `AeonTree` nodes, `[data-aeon-scope]` / `[data-aeon-part]` / `[data-aeon-state]`
//! statechart attributes, and explicit ARIA attributes per `ACCESSIBILITY.md` and `AGENTS.md`.

use std::collections::{HashMap, HashSet};

use accesskit::{
    Action, ActionData, ActionRequest, Affine, HasPopup, Invalid, Live, Node as AccessNode,
    NodeId as AccessNodeId, Rect as AccessRect, Role, ScrollUnit, Toggled, TreeId, TreeInfo,
    TreeUpdate,
};

use crate::style::Display;
use crate::tree::AeonTree;
use crate::types::{ComputedLayout, NodeData, NodeId, NodeKind, Rect};

/// Convert an `AeonTree` [`NodeId`] into an AccessKit [`AccessNodeId`].
#[inline]
pub const fn to_accesskit_id(id: NodeId) -> AccessNodeId {
    AccessNodeId(id.0 as u64)
}

/// Convert an AccessKit [`AccessNodeId`] back into an `AeonTree` [`NodeId`].
#[inline]
pub fn from_accesskit_id(id: AccessNodeId) -> Option<NodeId> {
    usize::try_from(id.0).ok().map(NodeId)
}

/// Semantic action decoded from an OS assistive-technology [`ActionRequest`].
#[derive(Debug, Clone, PartialEq)]
pub enum A11yAction {
    Focus(NodeId),
    Blur(NodeId),
    Click(NodeId),
    SetValue { target: NodeId, value: String },
    Scroll { target: NodeId, dx: f32, dy: f32 },
}

/// Decode an [`ActionRequest`] from AccessKit into an [`A11yAction`] targeting `AeonTree`.
pub fn translate_action_request(request: &ActionRequest) -> Option<A11yAction> {
    let target = from_accesskit_id(request.target_node)?;
    match request.action {
        Action::Focus => Some(A11yAction::Focus(target)),
        Action::Blur => Some(A11yAction::Blur(target)),
        Action::Click => Some(A11yAction::Click(target)),
        Action::SetValue => match &request.data {
            Some(ActionData::Value(value)) => Some(A11yAction::SetValue {
                target,
                value: value.to_string(),
            }),
            _ => None,
        },
        Action::ScrollUp | Action::ScrollDown | Action::ScrollLeft | Action::ScrollRight => {
            let step = match request.data {
                Some(ActionData::ScrollUnit(ScrollUnit::Page)) => 240.0,
                _ => 64.0,
            };
            let (dx, dy) = match request.action {
                Action::ScrollUp => (0.0, step),
                Action::ScrollDown => (0.0, -step),
                Action::ScrollLeft => (step, 0.0),
                Action::ScrollRight => (-step, 0.0),
                _ => (0.0, 0.0),
            };
            Some(A11yAction::Scroll { target, dx, dy })
        }
        _ => None,
    }
}

/// Build a complete AccessKit [`TreeUpdate`] snapshot from the current [`AeonTree`] and [`ComputedLayout`].
///
/// Hidden, inert, `display: none`, `visibility: hidden`, `aria-hidden="true"`, and placeholder
/// subtrees are excluded while preserving valid parent/child and relation references.
pub fn build_tree_update(
    tree: &AeonTree,
    layout: &ComputedLayout,
    window_title: &str,
    scale_factor: f32,
) -> TreeUpdate {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor as f64
    } else {
        1.0
    };

    let mut included = HashSet::new();
    let mut visible_children: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    let mut order = Vec::new();
    collect_visible_nodes(tree, layout, tree.root, &mut included, &mut visible_children, &mut order);

    let mut nodes = Vec::with_capacity(order.len());
    for id in order {
        let Some(node) = tree.get(id) else {
            continue;
        };
        let ak_node = build_access_node(
            tree,
            layout,
            node,
            visible_children.get(&id).map(Vec::as_slice).unwrap_or(&[]),
            &included,
            window_title,
            scale,
        );
        nodes.push((to_accesskit_id(id), ak_node));
    }

    let focus = tree
        .focused
        .filter(|id| included.contains(id))
        .map(to_accesskit_id)
        .unwrap_or_else(|| to_accesskit_id(tree.root));

    let mut info = TreeInfo::new(to_accesskit_id(tree.root));
    info.toolkit_name = Some("Aeon UI".to_string());
    info.toolkit_version = Some(env!("CARGO_PKG_VERSION").to_string());

    TreeUpdate {
        nodes,
        tree: Some(info),
        tree_id: TreeId::ROOT,
        focus,
    }
}

fn is_node_excluded(node: &NodeData, layout: &ComputedLayout, is_root: bool) -> bool {
    if is_root {
        return false;
    }
    if matches!(node.kind, NodeKind::Placeholder) {
        return true;
    }
    if node.attrs.contains_key("hidden")
        || node.attrs.contains_key("inert")
        || node
            .attr("aria-hidden")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if node
        .typed_style
        .as_ref()
        .is_some_and(|s| s.display == Display::None || s.visibility_hidden)
    {
        return true;
    }
    if let Some(c) = layout.get(node.id) {
        if c.style.display == Display::None || c.style.visibility_hidden {
            return true;
        }
    }
    false
}

fn collect_visible_nodes(
    tree: &AeonTree,
    layout: &ComputedLayout,
    id: NodeId,
    included: &mut HashSet<NodeId>,
    visible_children: &mut HashMap<NodeId, Vec<NodeId>>,
    order: &mut Vec<NodeId>,
) {
    let Some(node) = tree.get(id) else {
        return;
    };
    if is_node_excluded(node, layout, id == tree.root) {
        return;
    }
    if !included.insert(id) {
        return;
    }
    order.push(id);

    let mut children = Vec::new();
    for &child_id in &node.children {
        let Some(child) = tree.get(child_id) else {
            continue;
        };
        if is_node_excluded(child, layout, false) {
            continue;
        }
        children.push(child_id);
        collect_visible_nodes(tree, layout, child_id, included, visible_children, order);
    }
    visible_children.insert(id, children);
}

fn rect_to_accesskit(r: Rect) -> AccessRect {
    AccessRect {
        x0: r.x as f64,
        y0: r.y as f64,
        x1: (r.x + r.width.max(0.0)) as f64,
        y1: (r.y + r.height.max(0.0)) as f64,
    }
}

fn has_state_token(node: &NodeData, token: &str) -> bool {
    node.attr("data-aeon-state")
        .is_some_and(|s| s.split_whitespace().any(|t| t == token))
}

fn ancestor_with_scope_part<'a>(
    tree: &'a AeonTree,
    start: NodeId,
    scope: &str,
    part: &str,
) -> Option<&'a NodeData> {
    for anc_id in tree.ancestors(start).into_iter().skip(1) {
        let Some(anc) = tree.get(anc_id) else {
            continue;
        };
        if anc.attr("data-aeon-scope") == Some(scope) && anc.attr("data-aeon-part") == Some(part) {
            return Some(anc);
        }
    }
    None
}

fn find_descendant_part(
    tree: &AeonTree,
    root: NodeId,
    scope: &str,
    part: &str,
    included: &HashSet<NodeId>,
) -> Option<NodeId> {
    let mut stack = vec![root];
    while let Some(curr) = stack.pop() {
        if curr != root && included.contains(&curr) {
            if let Some(node) = tree.get(curr) {
                let scope_ok = node.attr("data-aeon-scope").is_none_or(|s| s == scope);
                if scope_ok && node.attr("data-aeon-part") == Some(part) {
                    return Some(curr);
                }
            }
        }
        if let Some(node) = tree.get(curr) {
            for &child in node.children.iter().rev() {
                if included.contains(&child) {
                    stack.push(child);
                }
            }
        }
    }
    None
}

fn collect_visible_text(tree: &AeonTree, id: NodeId, included: &HashSet<NodeId>, out: &mut String) {
    let Some(node) = tree.get(id) else {
        return;
    };
    if let Some(text) = node.text() {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(trimmed);
        }
        return;
    }
    for &child in &node.children {
        if included.contains(&child) {
            collect_visible_text(tree, child, included, out);
        }
    }
}

fn resolve_id_refs(tree: &AeonTree, attr: &str, included: &HashSet<NodeId>) -> Vec<AccessNodeId> {
    attr.split_whitespace()
        .filter_map(|html_id| tree.find_by_id(html_id))
        .filter(|id| included.contains(id))
        .map(to_accesskit_id)
        .collect()
}

fn role_from_aria(role: &str) -> Option<Role> {
    match role.trim().to_ascii_lowercase().as_str() {
        "dialog" => Some(Role::Dialog),
        "alertdialog" => Some(Role::AlertDialog),
        "alert" => Some(Role::Alert),
        "status" => Some(Role::Status),
        "button" => Some(Role::Button),
        "checkbox" => Some(Role::CheckBox),
        "switch" => Some(Role::Switch),
        "radio" => Some(Role::RadioButton),
        "radiogroup" => Some(Role::RadioGroup),
        "menu" => Some(Role::Menu),
        "menubar" => Some(Role::MenuBar),
        "menuitem" => Some(Role::MenuItem),
        "menuitemcheckbox" => Some(Role::MenuItemCheckBox),
        "menuitemradio" => Some(Role::MenuItemRadio),
        "listbox" => Some(Role::ListBox),
        "option" => Some(Role::ListBoxOption),
        "combobox" => Some(Role::ComboBox),
        "tooltip" => Some(Role::Tooltip),
        "tablist" => Some(Role::TabList),
        "tab" => Some(Role::Tab),
        "tabpanel" => Some(Role::TabPanel),
        "slider" => Some(Role::Slider),
        "progressbar" => Some(Role::ProgressIndicator),
        "separator" => Some(Role::Splitter),
        "region" => Some(Role::Region),
        "group" => Some(Role::Group),
        "list" => Some(Role::List),
        "listitem" => Some(Role::ListItem),
        "navigation" => Some(Role::Navigation),
        "main" => Some(Role::Main),
        "banner" => Some(Role::Banner),
        "contentinfo" => Some(Role::ContentInfo),
        "complementary" => Some(Role::Complementary),
        "search" => Some(Role::Search),
        "form" => Some(Role::Form),
        "heading" => Some(Role::Heading),
        "img" => Some(Role::Image),
        "link" => Some(Role::Link),
        "textbox" => Some(Role::TextInput),
        "searchbox" => Some(Role::SearchInput),
        "toolbar" => Some(Role::Toolbar),
        "presentation" | "none" => Some(Role::GenericContainer),
        _ => None,
    }
}

fn role_from_aeon_part(tree: &AeonTree, node: &NodeData) -> Option<Role> {
    let scope = node.attr("data-aeon-scope")?;
    let part = node.attr("data-aeon-part").unwrap_or("root");
    match (scope, part) {
        ("button", "root") => Some(Role::Button),
        ("button", "group") => Some(Role::Group),
        ("switch", "root") => {
            if node.is_focusable() || node.attr("data-aeon-state").is_some() {
                Some(Role::Switch)
            } else {
                Some(Role::Group)
            }
        }
        ("switch", "control") => {
            let parent_is_switch = ancestor_with_scope_part(tree, node.id, "switch", "root")
                .is_some_and(|p| p.is_focusable() || p.attr("data-aeon-state").is_some());
            if parent_is_switch && !node.is_focusable() {
                Some(Role::GenericContainer)
            } else {
                Some(Role::Switch)
            }
        }
        ("checkbox", "root") => {
            if node.is_focusable() || node.attr("data-aeon-state").is_some() {
                Some(Role::CheckBox)
            } else {
                Some(Role::Group)
            }
        }
        ("checkbox", "control") => {
            let parent_is_cb = ancestor_with_scope_part(tree, node.id, "checkbox", "root")
                .is_some_and(|p| p.is_focusable() || p.attr("data-aeon-state").is_some());
            if parent_is_cb && !node.is_focusable() {
                Some(Role::GenericContainer)
            } else {
                Some(Role::CheckBox)
            }
        }
        ("dialog", "content") => Some(Role::Dialog),
        ("dialog", "title") => Some(Role::Heading),
        ("dialog", "trigger" | "closeTrigger") => Some(Role::Button),
        ("prompt", "root") => Some(Role::AlertDialog),
        ("prompt", "primary" | "secondary") => Some(Role::Button),
        ("popover", "content") => Some(Role::Dialog),
        ("popover", "trigger" | "closeTrigger") => Some(Role::Button),
        ("menu", "content") => Some(Role::Menu),
        ("menu", "item") => Some(Role::MenuItem),
        ("menu", "trigger") => Some(Role::Button),
        ("menu", "separator") => Some(Role::Splitter),
        ("select", "trigger") => Some(Role::ComboBox),
        ("select", "content") => Some(Role::ListBox),
        ("select", "item") => Some(Role::ListBoxOption),
        ("combobox", "input") => Some(Role::ComboBox),
        ("combobox", "content") => Some(Role::ListBox),
        ("combobox", "item") => Some(Role::ListBoxOption),
        ("tooltip", "content") => Some(Role::Tooltip),
        ("toast", "viewport") => Some(Role::Region),
        ("toast", "root") => Some(Role::Status),
        ("toast", "closeTrigger") => Some(Role::Button),
        ("tabs", "list") => Some(Role::TabList),
        ("tabs", "trigger") => Some(Role::Tab),
        ("tabs", "content") => Some(Role::TabPanel),
        ("accordion", "itemTrigger") => Some(Role::Button),
        ("accordion", "itemContent") => Some(Role::Region),
        ("radioGroup", "root") | ("segmentGroup", "root") => Some(Role::RadioGroup),
        ("radioGroup", "item") | ("segmentGroup", "item") => Some(Role::RadioButton),
        ("slider", "thumb") | ("rangeSlider", "thumb") => Some(Role::Slider),
        ("progress", "root") => Some(Role::ProgressIndicator),
        ("statusBanner", "root") => {
            if has_state_token(node, "error") || has_state_token(node, "failure") {
                Some(Role::Alert)
            } else {
                Some(Role::Status)
            }
        }
        ("async", "readout") => Some(Role::Status),
        ("content", "pending" | "empty" | "success") => Some(Role::Status),
        ("content", "error") => Some(Role::Alert),
        ("field", "control") => {
            if node.is_password() {
                Some(Role::PasswordInput)
            } else {
                Some(Role::TextInput)
            }
        }
        ("field", "textarea") | ("textarea", "root") => Some(Role::MultilineTextInput),
        ("field", "label") => Some(Role::Label),
        ("field", "message") => Some(Role::Alert),
        ("nav", "root") | ("appNav", "rail") => Some(Role::Navigation),
        ("nav", "item") => Some(Role::Tab),
        ("avatar", "image") => Some(Role::Image),
        ("panel", "trigger")
        | ("clipboard", "trigger")
        | ("themeSwitcher", "modeBtn" | "themeTrigger")
        | ("fileUpload", "dropzone" | "clearTrigger") => Some(Role::Button),
        ("clipboard", "status") => Some(Role::Status),
        ("fileUpload", "rejectionMessage") => Some(Role::Alert),
        ("appShell", "header") => Some(Role::Banner),
        ("appShell", "content") => Some(Role::Main),
        ("appShell", "aside") => Some(Role::Complementary),
        ("appShell", "footer") => Some(Role::ContentInfo),
        ("scroll", "viewport") => Some(Role::ScrollView),
        ("separator", "root") => Some(Role::Splitter),
        ("pinInput", "root") => Some(Role::Group),
        ("pinInput", "input") => Some(Role::TextInput),
        _ => None,
    }
}

fn role_from_tag(node: &NodeData) -> Role {
    match &node.kind {
        NodeKind::Root => Role::Window,
        NodeKind::Text { .. } => Role::Label,
        NodeKind::Placeholder => Role::GenericContainer,
        NodeKind::Element { tag } => match tag.as_str() {
            "button" => Role::Button,
            "a" => Role::Link,
            "input" => match node
                .attr("type")
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("checkbox") => Role::CheckBox,
                Some("radio") => Role::RadioButton,
                Some("password") => Role::PasswordInput,
                Some("search") => Role::SearchInput,
                Some("number") => Role::NumberInput,
                Some("range") => Role::Slider,
                Some("submit" | "button" | "reset") => Role::Button,
                _ => Role::TextInput,
            },
            "textarea" => Role::MultilineTextInput,
            "label" => Role::Label,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Role::Heading,
            "p" => Role::Paragraph,
            "img" => Role::Image,
            "nav" => Role::Navigation,
            "main" => Role::Main,
            "header" => Role::Banner,
            "footer" => Role::ContentInfo,
            "aside" => Role::Complementary,
            "form" => Role::Form,
            "ul" | "ol" => Role::List,
            "li" => Role::ListItem,
            "hr" => Role::Splitter,
            _ => Role::GenericContainer,
        },
    }
}

/// Resolve the AccessKit [`Role`] for a single `AeonTree` node.
pub fn resolve_role(tree: &AeonTree, node: &NodeData) -> Role {
    if matches!(node.kind, NodeKind::Root) {
        return Role::Window;
    }
    if matches!(node.kind, NodeKind::Text { .. }) {
        return Role::Label;
    }
    if let Some(aria_role) = node.attr("role").and_then(role_from_aria) {
        return aria_role;
    }
    if let Some(aeon_role) = role_from_aeon_part(tree, node) {
        return aeon_role;
    }
    role_from_tag(node)
}

fn role_wants_descendant_label(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::Link
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::ComboBox
            | Role::Heading
            | Role::Tooltip
    )
}

fn role_is_clickable(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::Link
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::ComboBox
    )
}

fn build_access_node(
    tree: &AeonTree,
    layout: &ComputedLayout,
    node: &NodeData,
    children: &[NodeId],
    included: &HashSet<NodeId>,
    window_title: &str,
    scale: f64,
) -> AccessNode {
    let role = resolve_role(tree, node);
    let mut ak = AccessNode::new(role);

    // Root window transform & title.
    if matches!(node.kind, NodeKind::Root) {
        if (scale - 1.0).abs() > f64::EPSILON {
            ak.set_transform(Affine::scale(scale));
        }
        if !window_title.is_empty() {
            ak.set_label(window_title);
        }
    }

    // Bounds in logical coordinates (root transform applies HiDPI scale).
    if let Some(computed) = layout.get(node.id) {
        ak.set_bounds(rect_to_accesskit(computed.abs_rect));
    }

    // Children.
    if !children.is_empty() {
        ak.set_children(
            children
                .iter()
                .copied()
                .map(to_accesskit_id)
                .collect::<Vec<_>>(),
        );
    }

    // Text leaf value.
    if let Some(text) = node.text() {
        ak.set_value(text);
        return ak;
    }

    // Heading level from h1..h6 or aria-level.
    if role == Role::Heading {
        let level = node
            .attr("aria-level")
            .and_then(|v| v.parse::<usize>().ok())
            .or_else(|| match node.tag() {
                Some("h1") => Some(1),
                Some("h2") => Some(2),
                Some("h3") => Some(3),
                Some("h4") => Some(4),
                Some("h5") => Some(5),
                Some("h6") => Some(6),
                _ => None,
            });
        if let Some(level) = level {
            ak.set_level(level);
        }
    }

    // Relations: aria-labelledby, aria-describedby, aria-activedescendant, aria-controls.
    let mut has_labelled_by = false;
    if let Some(ids) = node.attr("aria-labelledby") {
        let refs = resolve_id_refs(tree, ids, included);
        if !refs.is_empty() {
            ak.set_labelled_by(refs);
            has_labelled_by = true;
        }
    }
    let mut has_described_by = false;
    if let Some(ids) = node.attr("aria-describedby") {
        let refs = resolve_id_refs(tree, ids, included);
        if !refs.is_empty() {
            ak.set_described_by(refs);
            has_described_by = true;
        }
    }
    if let Some(active_id) = node.attr("aria-activedescendant") {
        if let Some(target) = tree.find_by_id(active_id).filter(|id| included.contains(id)) {
            ak.set_active_descendant(to_accesskit_id(target));
        }
    }
    if let Some(controls) = node.attr("aria-controls") {
        let refs = resolve_id_refs(tree, controls, included);
        if !refs.is_empty() {
            ak.set_controls(refs);
        }
    }

    // Implicit Aeon compound-part relations (dialog, toast, field) when ARIA IDs are omitted.
    let scope = node.attr("data-aeon-scope");
    let part = node.attr("data-aeon-part");
    if matches!((scope, part), (Some("dialog"), Some("content")) | (Some("toast"), Some("root"))) {
        let s = scope.unwrap();
        if !has_labelled_by {
            if let Some(title_id) = find_descendant_part(tree, node.id, s, "title", included) {
                ak.set_labelled_by(vec![to_accesskit_id(title_id)]);
                has_labelled_by = true;
            }
        }
        if !has_described_by {
            if let Some(desc_id) = find_descendant_part(tree, node.id, s, "description", included) {
                ak.set_described_by(vec![to_accesskit_id(desc_id)]);
                has_described_by = true;
            }
        }
    }
    if matches!((scope, part), (Some("field"), Some("control" | "textarea"))) {
        if let Some(field_root) = ancestor_with_scope_part(tree, node.id, "field", "root") {
            if !has_labelled_by {
                if let Some(lbl) = find_descendant_part(tree, field_root.id, "field", "label", included) {
                    ak.set_labelled_by(vec![to_accesskit_id(lbl)]);
                    has_labelled_by = true;
                }
            }
            if !has_described_by {
                let mut desc = Vec::new();
                if let Some(msg) = find_descendant_part(tree, field_root.id, "field", "message", included) {
                    desc.push(to_accesskit_id(msg));
                }
                if let Some(hint) = find_descendant_part(tree, field_root.id, "field", "hint", included) {
                    desc.push(to_accesskit_id(hint));
                }
                if !desc.is_empty() {
                    ak.set_described_by(desc);
                    has_described_by = true;
                }
            }
        }
    }
    let _ = has_described_by;

    // Accessible label: aria-label > alt > title > descendant text for interactive controls.
    if !matches!(node.kind, NodeKind::Root) {
        if let Some(label) = node
            .attr("aria-label")
            .or_else(|| node.attr("alt"))
            .or_else(|| node.attr("title"))
            .filter(|s| !s.is_empty())
        {
            ak.set_label(label);
        } else if !has_labelled_by && role_wants_descendant_label(role) {
            let mut text = String::new();
            collect_visible_text(tree, node.id, included, &mut text);
            if !text.is_empty() {
                ak.set_label(text);
            }
        }
    }

    // Disabled state (HTML disabled, data-disabled, aria-disabled, data-aeon-state="disabled").
    if node.is_disabled() || has_state_token(node, "disabled") {
        ak.set_disabled();
    }

    // Read-only state.
    if node.is_read_only() {
        ak.set_read_only();
    }

    // Busy state (aria-busy or pending/loading/loadingMore/refreshing statechart snapshot).
    let field_root = if scope == Some("field") {
        ancestor_with_scope_part(tree, node.id, "field", "root")
    } else {
        None
    };
    let is_busy = node
        .attr("aria-busy")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || has_state_token(node, "pending")
        || has_state_token(node, "loading")
        || has_state_token(node, "loadingMore")
        || has_state_token(node, "refreshing")
        || field_root.is_some_and(|fr| has_state_token(fr, "pending"));
    if is_busy {
        ak.set_busy();
    }

    // Invalid state (aria-invalid, data-aeon-validation="invalid", or data-aeon-state="invalid").
    let is_invalid = node
        .attr("aria-invalid")
        .is_some_and(|v| !v.eq_ignore_ascii_case("false") && !v.is_empty())
        || has_state_token(node, "invalid")
        || node.attr("data-aeon-validation") == Some("invalid")
        || field_root.is_some_and(|fr| {
            has_state_token(fr, "invalid") || fr.attr("data-aeon-validation") == Some("invalid")
        });
    if is_invalid {
        ak.set_invalid(Invalid::True);
    }

    // Toggled state (checkbox, switch, pressed button).
    let toggled = match node.attr("aria-checked") {
        Some(v) if v.eq_ignore_ascii_case("true") => Some(Toggled::True),
        Some(v) if v.eq_ignore_ascii_case("mixed") => Some(Toggled::Mixed),
        Some(v) if v.eq_ignore_ascii_case("false") => Some(Toggled::False),
        _ => match node.attr("aria-pressed") {
            Some(v) if v.eq_ignore_ascii_case("true") => Some(Toggled::True),
            Some(v) if v.eq_ignore_ascii_case("mixed") => Some(Toggled::Mixed),
            Some(v) if v.eq_ignore_ascii_case("false") => Some(Toggled::False),
            _ if matches!(role, Role::CheckBox | Role::Switch | Role::MenuItemCheckBox) => {
                if has_state_token(node, "indeterminate") {
                    Some(Toggled::Mixed)
                } else if has_state_token(node, "checked") || node.attrs.contains_key("checked") {
                    Some(Toggled::True)
                } else {
                    Some(Toggled::False)
                }
            }
            _ => None,
        },
    };
    if let Some(toggled) = toggled {
        ak.set_toggled(toggled);
    }

    // Selected state (tabs, listbox options, radios, nav items).
    let selected = match node.attr("aria-selected") {
        Some(v) if v.eq_ignore_ascii_case("true") => Some(true),
        Some(v) if v.eq_ignore_ascii_case("false") => Some(false),
        _ if node
            .attr("aria-current")
            .is_some_and(|v| !v.eq_ignore_ascii_case("false") && !v.is_empty()) =>
        {
            Some(true)
        }
        _ if matches!(role, Role::Tab | Role::ListBoxOption | Role::RadioButton) => {
            if has_state_token(node, "selected") || has_state_token(node, "active") || has_state_token(node, "checked") {
                Some(true)
            } else if has_state_token(node, "inactive") || has_state_token(node, "unchecked") {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(selected) = selected {
        ak.set_selected(selected);
    }

    // Expanded state (triggers, disclosures, panels, accordions, comboboxes).
    let expanded = match node.attr("aria-expanded") {
        Some(v) if v.eq_ignore_ascii_case("true") => Some(true),
        Some(v) if v.eq_ignore_ascii_case("false") => Some(false),
        _ if matches!(part, Some("trigger" | "itemTrigger" | "input")) => {
            let panel_root = if scope == Some("panel") {
                ancestor_with_scope_part(tree, node.id, "panel", "root")
            } else {
                None
            };
            if has_state_token(node, "open")
                || has_state_token(node, "expanded")
                || panel_root.is_some_and(|p| has_state_token(p, "expanded"))
            {
                Some(true)
            } else if has_state_token(node, "closed")
                || has_state_token(node, "collapsed")
                || panel_root.is_some_and(|p| has_state_token(p, "collapsed"))
            {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(expanded) = expanded {
        ak.set_expanded(expanded);
    }

    // Modal dialogs.
    if node
        .attr("aria-modal")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || node
            .attr("data-aeon-focus-trap")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || role == Role::AlertDialog
    {
        ak.set_modal();
    }

    // Live regions.
    let live = match node.attr("aria-live").map(str::to_ascii_lowercase).as_deref() {
        Some("assertive") => Some(Live::Assertive),
        Some("polite") => Some(Live::Polite),
        Some("off") => Some(Live::Off),
        _ => match role {
            Role::Alert => Some(Live::Assertive),
            Role::Status => Some(Live::Polite),
            _ => None,
        },
    };
    if let Some(live) = live {
        ak.set_live(live);
    }

    // HasPopup.
    let has_popup = match node.attr("aria-haspopup").map(str::to_ascii_lowercase).as_deref() {
        Some("menu" | "true") => Some(HasPopup::Menu),
        Some("listbox") => Some(HasPopup::Listbox),
        Some("dialog") => Some(HasPopup::Dialog),
        Some("tree") => Some(HasPopup::Tree),
        Some("grid") => Some(HasPopup::Grid),
        _ => match (scope, part) {
            (Some("menu"), Some("trigger")) => Some(HasPopup::Menu),
            (Some("select"), Some("trigger")) => Some(HasPopup::Listbox),
            (Some("dialog" | "popover"), Some("trigger")) => Some(HasPopup::Dialog),
            _ => None,
        },
    };
    if let Some(popup) = has_popup {
        ak.set_has_popup(popup);
    }

    // Numeric values (sliders, progress bars, number inputs).
    if let Some(v) = node.attr("aria-valuenow").and_then(|s| s.parse::<f64>().ok()) {
        ak.set_numeric_value(v);
    }
    if let Some(v) = node.attr("aria-valuemin").and_then(|s| s.parse::<f64>().ok()) {
        ak.set_min_numeric_value(v);
    }
    if let Some(v) = node.attr("aria-valuemax").and_then(|s| s.parse::<f64>().ok()) {
        ak.set_max_numeric_value(v);
    }
    if let Some(vt) = node.attr("aria-valuetext") {
        ak.set_value(vt);
    }

    // Text inputs: expose masked display value (never leak raw passwords) and placeholder.
    if node.is_text_input() {
        let display = node.input_display_value();
        if !display.is_empty() {
            ak.set_value(display.as_ref());
        }
        if let Some(ph) = node.attr("placeholder").filter(|s| !s.is_empty()) {
            ak.set_placeholder(ph);
        }
    }

    // Scrollable containers.
    let max_x = node.scroll.max_scroll_x();
    let max_y = node.scroll.max_scroll_y();
    if max_x > 0.0 || max_y > 0.0 {
        ak.set_scroll_x(node.scroll.scroll_x as f64);
        ak.set_scroll_x_min(0.0);
        ak.set_scroll_x_max(max_x as f64);
        ak.set_scroll_y(node.scroll.scroll_y as f64);
        ak.set_scroll_y_min(0.0);
        ak.set_scroll_y_max(max_y as f64);
        if max_y > 0.0 {
            ak.add_action(Action::ScrollUp);
            ak.add_action(Action::ScrollDown);
        }
        if max_x > 0.0 {
            ak.add_action(Action::ScrollLeft);
            ak.add_action(Action::ScrollRight);
        }
    }

    // Supported actions.
    if !node.is_disabled() && !has_state_token(node, "disabled") {
        if node.is_focusable() {
            ak.add_action(Action::Focus);
        }
        if role_is_clickable(role) || node.listeners.contains("click") {
            ak.add_action(Action::Click);
        }
        if node.is_text_input() && !node.is_read_only() {
            ak.add_action(Action::SetValue);
        }
    }

    ak
}
