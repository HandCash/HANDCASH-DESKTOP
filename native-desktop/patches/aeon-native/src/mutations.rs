//! `dioxus_core::WriteMutations` implementation for [`crate::tree::AeonTree`].

use dioxus_core::{AttributeValue, ElementId, Template, TemplateAttribute, TemplateNode, WriteMutations};

use crate::style::{Style, StyleAttr};
use crate::tree::AeonTree;
use crate::types::{NodeData, NodeId, NodeKind};

/// Bridges `dioxus_core::VirtualDom` mutations directly into an [`AeonTree`].
pub struct TreeMutationWriter<'a> {
    pub tree: &'a mut AeonTree,
    pub stack: Vec<NodeId>,
}

impl<'a> TreeMutationWriter<'a> {
    pub fn new(tree: &'a mut AeonTree) -> Self {
        Self {
            tree,
            stack: Vec::new(),
        }
    }

    fn mark_dirty(&mut self) {
        self.tree.dirty_layout = true;
        self.tree.dirty_paint = true;
    }

    fn pop_n(&mut self, m: usize) -> Vec<NodeId> {
        let split_at = self.stack.len().saturating_sub(m);
        self.stack.split_off(split_at)
    }

    fn instantiate_template_node(&mut self, tpl: &TemplateNode) -> NodeId {
        match tpl {
            TemplateNode::Element {
                tag,
                attrs,
                children,
                ..
            } => {
                let id = self.tree.alloc(NodeKind::Element {
                    tag: tag.to_string(),
                });
                if let Some(node) = self.tree.get_mut(id) {
                    for attr in *attrs {
                        if let TemplateAttribute::Static {
                            name,
                            value,
                            namespace,
                        } = attr
                        {
                            apply_string_attr(node, name, *namespace, value);
                        }
                    }
                }
                for child in *children {
                    let child_id = self.instantiate_template_node(child);
                    self.tree.append_child(id, child_id);
                }
                id
            }
            TemplateNode::Text { text } => self.tree.alloc(NodeKind::Text {
                content: text.to_string(),
            }),
            TemplateNode::Dynamic { .. } => self.tree.alloc(NodeKind::Placeholder),
        }
    }
}

fn is_html_boolean_attr(name: &str) -> bool {
    matches!(
        name,
        "disabled"
            | "hidden"
            | "checked"
            | "readonly"
            | "selected"
            | "open"
            | "required"
            | "multiple"
            | "autofocus"
            | "novalidate"
            | "inert"
    )
}

fn upsert_inline_style_prop(existing: Option<&str>, prop: &str, value: Option<&str>) -> String {
    let mut decls: Vec<(String, String)> = Vec::new();
    if let Some(raw) = existing {
        for part in raw.split(';') {
            let Some((k, v)) = part.split_once(':') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() && k != prop {
                decls.push((k.to_string(), v.to_string()));
            }
        }
    }
    if let Some(v) = value {
        decls.push((prop.to_string(), v.to_string()));
    }
    decls
        .into_iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn apply_string_attr(node: &mut NodeData, name: &str, ns: Option<&str>, value: &str) {
    if ns == Some("style") {
        let next = upsert_inline_style_prop(node.attr("style"), name, Some(value));
        if next.is_empty() {
            node.attrs.remove("style");
        } else {
            node.attrs.insert("style".to_string(), next);
        }
        return;
    }
    node.attrs.insert(name.to_string(), value.to_string());
    if name == "value" && node.is_text_input() && node.input_value != value {
        let was_at_end = node.caret_pos >= node.input_value.len();
        node.input_value = value.to_string();
        if was_at_end {
            node.caret_pos = node.input_value.len();
        } else {
            let mut pos = node.caret_pos.min(node.input_value.len());
            while pos > 0 && !node.input_value.is_char_boundary(pos) {
                pos -= 1;
            }
            node.caret_pos = pos;
        }
    }
}

impl WriteMutations for TreeMutationWriter<'_> {
    fn append_children(&mut self, id: ElementId, m: usize) {
        let nodes = self.pop_n(m);
        if let Some(parent) = self.tree.node_by_dioxus_id(id) {
            for child in nodes {
                self.tree.append_child(parent, child);
            }
        }
        self.mark_dirty();
    }

    fn assign_node_id(&mut self, path: &'static [u8], id: ElementId) {
        let Some(&top) = self.stack.last() else {
            return;
        };
        if let Some(target) = self.tree.resolve_path(top, path) {
            self.tree.bind_dioxus_id(target, id);
        }
        self.mark_dirty();
    }

    fn create_placeholder(&mut self, id: ElementId) {
        let node_id = self.tree.alloc(NodeKind::Placeholder);
        self.tree.bind_dioxus_id(node_id, id);
        self.stack.push(node_id);
        self.mark_dirty();
    }

    fn create_text_node(&mut self, value: &str, id: ElementId) {
        let node_id = self.tree.alloc(NodeKind::Text {
            content: value.to_string(),
        });
        self.tree.bind_dioxus_id(node_id, id);
        self.stack.push(node_id);
        self.mark_dirty();
    }

    fn load_template(&mut self, template: Template, index: usize, id: ElementId) {
        let Some(root_tpl) = template.roots.get(index) else {
            let fallback = self.tree.alloc(NodeKind::Placeholder);
            self.tree.bind_dioxus_id(fallback, id);
            self.stack.push(fallback);
            self.mark_dirty();
            return;
        };
        let node_id = self.instantiate_template_node(root_tpl);
        self.tree.bind_dioxus_id(node_id, id);
        self.stack.push(node_id);
        self.mark_dirty();
    }

    fn replace_node_with(&mut self, id: ElementId, m: usize) {
        let nodes = self.pop_n(m);
        if let Some(target) = self.tree.node_by_dioxus_id(id) {
            self.tree.replace_node(target, &nodes);
        }
        self.mark_dirty();
    }

    fn replace_placeholder_with_nodes(&mut self, path: &'static [u8], m: usize) {
        let nodes = self.pop_n(m);
        let Some(&top) = self.stack.last() else {
            return;
        };
        if let Some(target) = self.tree.resolve_path(top, path) {
            self.tree.replace_node(target, &nodes);
        }
        self.mark_dirty();
    }

    fn insert_nodes_after(&mut self, id: ElementId, m: usize) {
        let nodes = self.pop_n(m);
        if let Some(mut anchor) = self.tree.node_by_dioxus_id(id) {
            for node in nodes {
                self.tree.insert_after(anchor, node);
                anchor = node;
            }
        }
        self.mark_dirty();
    }

    fn insert_nodes_before(&mut self, id: ElementId, m: usize) {
        let nodes = self.pop_n(m);
        if let Some(target) = self.tree.node_by_dioxus_id(id) {
            for node in nodes {
                self.tree.insert_before(target, node);
            }
        }
        self.mark_dirty();
    }

    fn set_attribute(
        &mut self,
        name: &'static str,
        ns: Option<&'static str>,
        value: &AttributeValue,
        id: ElementId,
    ) {
        let Some(node_id) = self.tree.node_by_dioxus_id(id) else {
            return;
        };
        let Some(node) = self.tree.get_mut(node_id) else {
            return;
        };

        match value {
            AttributeValue::Text(s) => apply_string_attr(node, name, ns, s),
            AttributeValue::Float(f) => {
                let s = f.to_string();
                apply_string_attr(node, name, ns, &s);
            }
            AttributeValue::Int(i) => {
                let s = i.to_string();
                apply_string_attr(node, name, ns, &s);
            }
            AttributeValue::Bool(b) => {
                if ns.is_none() && is_html_boolean_attr(name) {
                    if *b {
                        node.attrs.insert(name.to_string(), "true".to_string());
                    } else {
                        node.attrs.remove(name);
                    }
                } else {
                    let s = if *b { "true" } else { "false" };
                    apply_string_attr(node, name, ns, s);
                }
            }
            AttributeValue::None => {
                if ns == Some("style") {
                    let next = upsert_inline_style_prop(node.attr("style"), name, None);
                    if next.is_empty() {
                        node.attrs.remove("style");
                    } else {
                        node.attrs.insert("style".to_string(), next);
                    }
                } else {
                    node.attrs.remove(name);
                    if name == "style" || name == "aeon-style" {
                        node.typed_style = None;
                    }
                    if name == "aeon-image" {
                        node.image = None;
                    }
                    if name == "value" && node.is_text_input() {
                        node.input_value.clear();
                        node.caret_pos = 0;
                    }
                }
            }
            AttributeValue::Any(any) => {
                if name == "aeon-image" {
                    node.image = any.as_any().downcast_ref::<crate::media::ImageAttr>().cloned();
                } else if let Some(style_attr) = any.as_any().downcast_ref::<StyleAttr>() {
                    node.typed_style = Some(style_attr.0.clone());
                } else if let Some(style) = any.as_any().downcast_ref::<Style>() {
                    node.typed_style = Some(style.clone());
                }
            }
            AttributeValue::Listener(_) => {}
        }

        self.mark_dirty();
    }

    fn set_node_text(&mut self, value: &str, id: ElementId) {
        if let Some(node_id) = self.tree.node_by_dioxus_id(id) {
            if self.tree.is_text_node_selected(node_id) {
                self.tree.clear_document_selection();
            }
            if let Some(node) = self.tree.get_mut(node_id) {
                if let NodeKind::Text { content } = &mut node.kind {
                    *content = value.to_string();
                }
            }
        }
        self.mark_dirty();
    }

    fn create_event_listener(&mut self, name: &'static str, id: ElementId) {
        if let Some(node_id) = self.tree.node_by_dioxus_id(id) {
            if let Some(node) = self.tree.get_mut(node_id) {
                node.listeners.insert(name.to_string());
            }
        }
        self.mark_dirty();
    }

    fn remove_event_listener(&mut self, name: &'static str, id: ElementId) {
        if let Some(node_id) = self.tree.node_by_dioxus_id(id) {
            if let Some(node) = self.tree.get_mut(node_id) {
                node.listeners.remove(name);
            }
        }
        self.mark_dirty();
    }

    fn remove_node(&mut self, id: ElementId) {
        if let Some(node_id) = self.tree.node_by_dioxus_id(id) {
            self.tree.remove_subtree(node_id);
        }
        self.mark_dirty();
    }

    fn push_root(&mut self, id: ElementId) {
        if let Some(node_id) = self.tree.node_by_dioxus_id(id) {
            self.stack.push(node_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use aeon_dioxus::{button, switch, tabs};
    use aeon_primitives::ButtonLifecycleState;
    use dioxus::prelude::*;
    use dioxus_core::{Attribute, AttributeValue, VirtualDom};

    use super::*;
    use crate::style::{Color, FlexDirection, Length};

    fn collect_text(tree: &AeonTree, id: NodeId) -> String {
        let Some(node) = tree.get(id) else {
            return String::new();
        };
        match &node.kind {
            NodeKind::Text { content } => content.clone(),
            _ => node
                .children
                .iter()
                .map(|&c| collect_text(tree, c))
                .collect(),
        }
    }

    fn find_all<F: Fn(&NodeData) -> bool>(tree: &AeonTree, id: NodeId, pred: &F, out: &mut Vec<NodeId>) {
        let Some(node) = tree.get(id) else {
            return;
        };
        if pred(node) {
            out.push(id);
        }
        for &child in &node.children {
            find_all(tree, child, pred, out);
        }
    }

    fn find_first<F: Fn(&NodeData) -> bool>(tree: &AeonTree, pred: F) -> Option<NodeId> {
        let mut out = Vec::new();
        find_all(tree, tree.root, &pred, &mut out);
        out.into_iter().next()
    }

    #[test]
    fn static_template_mount_and_tree_queries() {
        fn app() -> Element {
            rsx! {
                div {
                    id: "outer",
                    "data-aeon-scope": "panel",
                    button { "Click me" }
                    input { r#type: "text", value: "hello" }
                }
            }
        }

        let mut dom = VirtualDom::new(app);
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));

        let outer = find_first(&tree, |n| n.attr("id") == Some("outer")).expect("outer div");
        assert_eq!(tree.get(outer).unwrap().tag(), Some("div"));
        assert_eq!(tree.get(outer).unwrap().attr("data-aeon-scope"), Some("panel"));
        assert_eq!(collect_text(&tree, tree.root), "Click me");

        let input = find_first(&tree, |n| n.tag() == Some("input")).expect("input");
        assert_eq!(tree.get(input).unwrap().input_value, "hello");

        let btn = find_first(&tree, |n| n.tag() == Some("button")).expect("button");
        assert_eq!(tree.ancestors(btn), vec![btn, outer, tree.root]);
        assert_eq!(tree.focusable_order(), vec![btn, input]);

        tree.set_focus(Some(input));
        assert_eq!(tree.focused, Some(input));
        assert!(tree.get(input).unwrap().focused);
        tree.set_hover(Some(btn));
        assert_eq!(tree.hovered, Some(btn));
        assert!(tree.get(btn).unwrap().hovered);
        tree.set_active(Some(btn));
        assert_eq!(tree.active, Some(btn));
        assert!(tree.get(btn).unwrap().active);
    }

    #[test]
    fn dynamic_text_and_attribute_updates() {
        #[derive(Clone, PartialEq, Props)]
        struct AppProps {
            slot: Rc<RefCell<Option<Signal<String>>>>,
        }

        fn app(props: AppProps) -> Element {
            let label = use_signal(|| "initial".to_string());
            *props.slot.borrow_mut() = Some(label);
            rsx! {
                div {
                    span { "{label}" }
                    input { value: "{label}" }
                }
            }
        }

        let slot = Rc::new(RefCell::new(None));
        let mut dom = VirtualDom::new_with_props(app, AppProps { slot: slot.clone() });
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        assert_eq!(collect_text(&tree, tree.root), "initial");
        let input = find_first(&tree, |n| n.tag() == Some("input")).unwrap();
        assert_eq!(tree.get(input).unwrap().input_value, "initial");

        tree.dirty_layout = false;
        tree.dirty_paint = false;
        let mut sig = slot.borrow().unwrap();
        dom.in_runtime(|| sig.set("updated".to_string()));
        dom.render_immediate(&mut TreeMutationWriter::new(&mut tree));

        assert!(tree.dirty_layout && tree.dirty_paint);
        assert_eq!(collect_text(&tree, tree.root), "updated");
        assert_eq!(tree.get(input).unwrap().input_value, "updated");
    }

    #[test]
    fn keyed_list_diffing_insert_reorder_and_remove() {
        #[derive(Clone, PartialEq, Props)]
        struct ListProps {
            slot: Rc<RefCell<Option<Signal<Vec<&'static str>>>>>,
        }

        fn app(props: ListProps) -> Element {
            let items = use_signal(|| vec!["a", "b", "c"]);
            *props.slot.borrow_mut() = Some(items);
            rsx! {
                ul {
                    for item in items.read().iter().copied() {
                        li { key: "{item}", "{item}" }
                    }
                }
            }
        }

        let slot = Rc::new(RefCell::new(None));
        let mut dom = VirtualDom::new_with_props(app, ListProps { slot: slot.clone() });
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        assert_eq!(collect_text(&tree, tree.root), "abc");

        let mut sig = slot.borrow().unwrap();
        // Reorder + insert
        dom.in_runtime(|| sig.set(vec!["c", "a", "d", "b"]));
        dom.render_immediate(&mut TreeMutationWriter::new(&mut tree));
        assert_eq!(collect_text(&tree, tree.root), "cadb");

        // Remove
        dom.in_runtime(|| sig.set(vec!["d"]));
        dom.render_immediate(&mut TreeMutationWriter::new(&mut tree));
        assert_eq!(collect_text(&tree, tree.root), "d");

        // Empty
        dom.in_runtime(|| sig.set(vec![]));
        dom.render_immediate(&mut TreeMutationWriter::new(&mut tree));
        assert_eq!(collect_text(&tree, tree.root), "");
    }

    #[test]
    fn conditionals_mount_replace_and_unmount() {
        #[derive(Clone, PartialEq, Props)]
        struct CondProps {
            slot: Rc<RefCell<Option<Signal<bool>>>>,
        }

        fn app(props: CondProps) -> Element {
            let show = use_signal(|| false);
            *props.slot.borrow_mut() = Some(show);
            rsx! {
                div {
                    if show() {
                        p { "Visible" }
                    } else {
                        span { "Hidden" }
                    }
                }
            }
        }

        let slot = Rc::new(RefCell::new(None));
        let mut dom = VirtualDom::new_with_props(app, CondProps { slot: slot.clone() });
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        assert_eq!(collect_text(&tree, tree.root), "Hidden");
        assert!(find_first(&tree, |n| n.tag() == Some("span")).is_some());
        assert!(find_first(&tree, |n| n.tag() == Some("p")).is_none());

        let mut sig = slot.borrow().unwrap();
        dom.in_runtime(|| sig.set(true));
        dom.render_immediate(&mut TreeMutationWriter::new(&mut tree));
        assert_eq!(collect_text(&tree, tree.root), "Visible");
        assert!(find_first(&tree, |n| n.tag() == Some("p")).is_some());
        assert!(find_first(&tree, |n| n.tag() == Some("span")).is_none());
    }

    #[test]
    fn typed_style_attr_and_removal() {
        #[derive(Clone, PartialEq, Props)]
        struct StyleProps {
            slot: Rc<RefCell<Option<Signal<bool>>>>,
        }

        fn app(props: StyleProps) -> Element {
            let active = use_signal(|| true);
            *props.slot.borrow_mut() = Some(active);
            let attrs = if active() {
                vec![Attribute::new(
                    "style",
                    StyleAttr(Style::new().row().gap(12.0).w(240.0).bg(Color::hex(0x112233)))
                        .into_attr_value(),
                    None,
                    false,
                )]
            } else {
                vec![Attribute::new("style", AttributeValue::None, None, false)]
            };
            rsx! {
                div { id: "styled", ..attrs, "Box" }
            }
        }

        let slot = Rc::new(RefCell::new(None));
        let mut dom = VirtualDom::new_with_props(app, StyleProps { slot: slot.clone() });
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));

        let styled = find_first(&tree, |n| n.attr("id") == Some("styled")).unwrap();
        let st = tree.get(styled).unwrap().typed_style.as_ref().expect("typed_style");
        assert_eq!(st.flex_direction, FlexDirection::Row);
        assert_eq!(st.gap_x, 12.0);
        assert_eq!(st.width, Length::Px(240.0));
        assert_eq!(st.background, Some(Color::hex(0x112233)));

        // Clearing style removes typed_style
        let mut sig = slot.borrow().unwrap();
        dom.in_runtime(|| sig.set(false));
        dom.render_immediate(&mut TreeMutationWriter::new(&mut tree));
        assert!(tree.get(styled).unwrap().typed_style.is_none());
    }

    #[test]
    fn aeon_dioxus_components_mount_with_scopes_states_and_listeners() {
        fn app() -> Element {
            rsx! {
                div {
                    button::Root {
                        status: ButtonLifecycleState::Idle,
                        onclick: move |_| {},
                        "Save"
                    }
                    switch::Root {
                        default_checked: true,
                        switch::Control {
                            switch::Thumb {}
                        }
                        switch::Label { "Notifications" }
                    }
                    tabs::Root {
                        default_value: "general".to_string(),
                        tabs::List {
                            tabs::Trigger { value: "general".to_string(), "General" }
                            tabs::Trigger { value: "security".to_string(), "Security" }
                        }
                        tabs::Content { value: "general".to_string(), "General panel" }
                        tabs::Content { value: "security".to_string(), "Security panel" }
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(app);
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));

        let btn = find_first(&tree, |n| {
            n.attr("data-aeon-scope") == Some("button")
                && n.attr("data-aeon-part") == Some("root")
        })
        .expect("button::Root");
        let btn_node = tree.get(btn).unwrap();
        assert_eq!(btn_node.attr("data-aeon-state"), Some("idle"));
        assert!(!btn_node.is_disabled());
        assert!(btn_node.listeners.contains("click"));

        let sw = find_first(&tree, |n| {
            n.attr("data-aeon-scope") == Some("switch")
                && n.attr("data-aeon-part") == Some("root")
        })
        .expect("switch::Root");
        assert_eq!(tree.get(sw).unwrap().attr("data-aeon-state"), Some("checked idle"));

        let mut triggers = Vec::new();
        find_all(
            &tree,
            tree.root,
            &|n| {
                n.attr("data-aeon-scope") == Some("tabs")
                    && n.attr("data-aeon-part") == Some("trigger")
            },
            &mut triggers,
        );
        assert_eq!(triggers.len(), 2);
        assert_eq!(tree.get(triggers[0]).unwrap().attr("data-aeon-state"), Some("selected"));
        assert_eq!(tree.get(triggers[1]).unwrap().attr("data-aeon-state"), Some("unselected"));
    }

    #[test]
    fn tree_scroll_ancestor_and_subtree_removal() {
        let mut tree = AeonTree::new();
        let scroller = tree.alloc(NodeKind::Element { tag: "div".into() });
        tree.get_mut(scroller).unwrap().typed_style = Some(Style::new().scroll_y());
        let inner = tree.alloc(NodeKind::Element { tag: "div".into() });
        let leaf = tree.alloc(NodeKind::Element { tag: "button".into() });
        tree.append_child(tree.root, scroller);
        tree.append_child(scroller, inner);
        tree.append_child(inner, leaf);

        assert_eq!(tree.find_scroll_ancestor(leaf), Some(scroller));
        assert_eq!(tree.resolve_path(tree.root, &[0, 0, 0]), Some(leaf));

        tree.set_focus(Some(leaf));
        tree.set_hover(Some(inner));
        tree.set_active(Some(leaf));
        tree.remove_subtree(inner);

        assert!(tree.get(inner).is_none());
        assert!(tree.get(leaf).is_none());
        assert_eq!(tree.focused, None);
        assert_eq!(tree.hovered, None);
        assert_eq!(tree.active, None);
        assert!(tree.get(scroller).unwrap().children.is_empty());
    }
}
