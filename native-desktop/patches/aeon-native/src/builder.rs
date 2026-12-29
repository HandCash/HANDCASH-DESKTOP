//! Plain Rust builder API for projecting state directly into [`AeonTree`] (zero Dioxus).

use crate::media::ImageAttr;
use crate::style::Style;
use crate::tree::AeonTree;
use crate::types::{NodeId, NodeKind};

/// Direct, VirtualDom-free builder over an [`AeonTree`] arena.
pub struct TreeBuilder<'a> {
    tree: &'a mut AeonTree,
}

impl<'a> TreeBuilder<'a> {
    /// Create a builder targeting `tree`.
    pub fn new(tree: &'a mut AeonTree) -> Self {
        Self { tree }
    }

    /// Root node ID of the underlying tree.
    pub fn root(&self) -> NodeId {
        self.tree.root
    }

    /// Borrow the underlying [`AeonTree`].
    pub fn tree(&self) -> &AeonTree {
        self.tree
    }

    /// Mutably borrow the underlying [`AeonTree`].
    pub fn tree_mut(&mut self) -> &mut AeonTree {
        self.tree
    }

    /// Allocate an element node with `tag` and append it to `parent`.
    pub fn el<'b>(&'b mut self, parent: NodeId, tag: &str) -> NodeBuilder<'b, 'a> {
        let id = self.tree.alloc(NodeKind::Element {
            tag: tag.to_string(),
        });
        self.tree.append_child(parent, id);
        NodeBuilder { builder: self, id }
    }

    pub fn div<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "div")
    }

    pub fn span<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "span")
    }

    pub fn p<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "p")
    }

    pub fn h1<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "h1")
    }

    pub fn h2<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "h2")
    }

    pub fn h3<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "h3")
    }

    pub fn button<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "button")
    }

    pub fn a<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "a")
    }

    pub fn input<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "input")
    }

    pub fn textarea<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "textarea")
    }

    pub fn label<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "label")
    }

    pub fn form<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "form")
    }

    pub fn img<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "img")
    }

    pub fn svg<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "svg")
    }

    pub fn ul<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "ul")
    }

    pub fn li<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "li")
    }

    pub fn nav<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "nav")
    }

    pub fn header<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "header")
    }

    pub fn main<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "main")
    }

    pub fn footer<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "footer")
    }

    pub fn section<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "section")
    }

    pub fn aside<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a> {
        self.el(parent, "aside")
    }

    /// Append a `<style>` element with CSS text directly into `parent`.
    pub fn style_sheet(&mut self, parent: NodeId, css: impl Into<String>) -> NodeId {
        let style_id = self.tree.alloc(NodeKind::Element {
            tag: "style".to_string(),
        });
        self.tree.append_child(parent, style_id);
        let text_id = self.tree.alloc(NodeKind::Text {
            content: css.into(),
        });
        self.tree.append_child(style_id, text_id);
        style_id
    }

    /// Inject the full built-in pure `[data-aeon-*]` theme and component stylesheets into `parent`.
    pub fn aeon_styles(&mut self, parent: NodeId) -> NodeId {
        self.style_sheet(parent, aeon_ui::aeon_css())
    }

    /// Inject a custom subset of pure `[data-aeon-*]` CSS layers into `parent`.
    pub fn aeon_styles_layers(&mut self, parent: NodeId, layers: aeon_ui::AeonStyleLayers) -> NodeId {
        self.style_sheet(parent, aeon_ui::aeon_css_layers(layers))
    }

    /// Allocate a full-viewport theme container (`data-aeon-theme` + `data-aeon-mode`) under `parent`.
    pub fn theme_root<'b>(&'b mut self, parent: NodeId, theme: aeon_ui::AeonTheme, mode: aeon_ui::AeonMode) -> NodeBuilder<'b, 'a> {
        self.div(parent)
            .attr("data-aeon-theme", theme.as_str())
            .attr("data-aeon-mode", mode.as_str())
            .inline_style("width: 100%; height: 100%;")
    }

    /// Append a text leaf node into `parent`.
    pub fn text(&mut self, parent: NodeId, content: impl Into<String>) -> NodeId {
        let id = self.tree.alloc(NodeKind::Text {
            content: content.into(),
        });
        self.tree.append_child(parent, id);
        id
    }
}

/// Fluent handle for configuring a freshly allocated [`AeonTree`] element.
pub struct NodeBuilder<'b, 'a> {
    builder: &'b mut TreeBuilder<'a>,
    id: NodeId,
}

impl<'b, 'a> NodeBuilder<'b, 'a> {
    /// Arena [`NodeId`] of this element.
    pub fn node_id(&self) -> NodeId {
        self.id
    }

    pub fn id(self, id: impl Into<String>) -> Self {
        self.attr("id", id)
    }

    pub fn class(self, class_name: impl Into<String>) -> Self {
        self.attr("class", class_name)
    }

    /// Apply Tailwind-v4-inspired utility classes (composes with `aeon_core::tokens` and
    /// interactive/statechart variants like `hover:`, `focus-visible:`, `active:`, `disabled:`,
    /// `checked:`, `state-open:`, `state-loading:`, `dark:`, `motion-reduce:`).
    ///
    /// Calling `.tw(...)` multiple times appends classes cleanly.
    pub fn tw(self, utilities: impl Into<String>) -> Self {
        let extra = utilities.into();
        if !extra.trim().is_empty() {
            if let Some(node) = self.builder.tree.get_mut(self.id) {
                match node.attrs.get_mut("data-aeon-tw") {
                    Some(existing) if !existing.is_empty() => {
                        existing.push(' ');
                        existing.push_str(&extra);
                    }
                    _ => {
                        node.attrs.insert("data-aeon-tw".into(), extra);
                    }
                }
            }
        }
        self
    }

    pub fn scope(self, scope: impl Into<String>) -> Self {
        self.attr("data-aeon-scope", scope)
    }

    pub fn part(self, part: impl Into<String>) -> Self {
        self.attr("data-aeon-part", part)
    }

    pub fn state(self, state: impl Into<String>) -> Self {
        self.attr("data-aeon-state", state)
    }

    /// Apply canonical [`aeon_core::AeonAttrs`] (`data-aeon-scope`, `data-aeon-part`, `data-aeon-state`, flags).
    pub fn aeon_attrs(self, attrs: &aeon_core::AeonAttrs) -> Self {
        self.attrs(attrs.to_pairs())
    }

    /// Apply canonical `data-aeon-scope`, `data-aeon-part`, and `data-aeon-state` attributes.
    pub fn aeon_part(self, scope: &'static str, part: &'static str, state: impl Into<String>) -> Self {
        let attrs = aeon_core::part_attrs(scope, part, aeon_core::AttrOptions::new().state(state));
        self.aeon_attrs(&attrs)
    }

    /// Apply canonical `data-aeon-part` attribute on a child inside a scoped root.
    pub fn aeon_part_only(self, part: &'static str) -> Self {
        let attrs = aeon_core::part_only_attrs(part, aeon_core::AttrOptions::new());
        self.aeon_attrs(&attrs)
    }

    pub fn role(self, role: impl Into<String>) -> Self {
        self.attr("role", role)
    }

    pub fn aria_label(self, label: impl Into<String>) -> Self {
        self.attr("aria-label", label)
    }

    pub fn aria_expanded(self, expanded: bool) -> Self {
        self.attr("aria-expanded", if expanded { "true" } else { "false" })
    }

    pub fn aria_modal(self, modal: bool) -> Self {
        self.attr("aria-modal", if modal { "true" } else { "false" })
    }

    /// Mark this container as an active modal focus trap (`aria-modal="true"` + `data-aeon-focus-trap="true"`).
    pub fn focus_trap(self) -> Self {
        self.attr("aria-modal", "true").attr("data-aeon-focus-trap", "true")
    }

    pub fn placeholder(self, text: impl Into<String>) -> Self {
        self.attr("placeholder", text)
    }

    pub fn disabled(self, disabled: bool) -> Self {
        if disabled {
            self.flag("disabled").flag("data-disabled")
        } else {
            self
        }
    }

    pub fn inline_style(self, style_css: impl Into<String>) -> Self {
        self.attr("style", style_css)
    }

    pub fn attr(self, key: impl Into<String>, value: impl Into<String>) -> Self {
        if let Some(node) = self.builder.tree.get_mut(self.id) {
            node.attrs.insert(key.into(), value.into());
        }
        self
    }

    pub fn attrs<K, V>(self, pairs: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        if let Some(node) = self.builder.tree.get_mut(self.id) {
            for (k, v) in pairs {
                node.attrs.insert(k.into(), v.into());
            }
        }
        self
    }

    /// Insert a boolean flag attribute (e.g. `disabled`, `readonly`, `checked`, `autofocus`).
    pub fn flag(self, key: impl Into<String>) -> Self {
        self.attr(key, "")
    }

    /// Mark this element as a native window drag region (`data-aeon-drag-region`).
    pub fn drag_region(self) -> Self {
        self.flag("data-aeon-drag-region")
    }

    pub fn typed_style(self, style: Style) -> Self {
        if let Some(node) = self.builder.tree.get_mut(self.id) {
            node.typed_style = Some(style);
        }
        self
    }

    pub fn image(self, image: ImageAttr) -> Self {
        if let Some(node) = self.builder.tree.get_mut(self.id) {
            node.image = Some(image);
        }
        self
    }

    pub fn input_value(self, value: impl Into<String>) -> Self {
        if let Some(node) = self.builder.tree.get_mut(self.id) {
            let v = value.into();
            node.caret_pos = v.len();
            node.input_value = v;
        }
        self
    }

    /// Register a native listener name (e.g. `click`, `input`, `keydown`, `submit`, `wheel`).
    pub fn listener(self, event_name: impl Into<String>) -> Self {
        if let Some(node) = self.builder.tree.get_mut(self.id) {
            node.listeners.insert(event_name.into());
        }
        self
    }

    /// Shorthand for `.listener("click")`.
    pub fn clickable(self) -> Self {
        self.listener("click")
    }

    pub fn text(self, content: impl Into<String>) -> Self {
        self.builder.text(self.id, content);
        self
    }

    pub fn children(self, f: impl FnOnce(&mut TreeBuilder<'a>, NodeId)) -> Self {
        f(self.builder, self.id);
        self
    }

    pub fn finish(self) -> NodeId {
        self.id
    }
}
