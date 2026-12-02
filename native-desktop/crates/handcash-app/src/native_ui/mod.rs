// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree` + `LayoutEngine` + `VelloPainter`) and
//! `aeon-primitives` (`Statechart` / `Actor`) UI foundation — zero Dioxus,
//! zero `VirtualDom`, zero `aeon-dioxus`.
//!
//! Architecture (`UI = f(statechart)`):
//! 1. State lives in pure [`MachineHost`] wrapping [`aeon_primitives::Actor`].
//!    No-op transitions return `false` and never dirty the tree.
//! 2. Screens project snapshots directly into [`aeon_native::AeonTree`] via
//!    [`TreeBuilder`], attaching `[data-aeon-*]` attributes, typed [`Style`],
//!    predecoded [`ImageAttr`], and typed action bindings.
//! 3. [`NativeTreeSession`] owns layout, hit-testing, paint-only hover updates,
//!    and scene painting with zero VirtualDom diffing overhead.

pub mod bootstrap;

use aeon_native::{
    active_theme_from_nodes, hit_test, tokens_for, AeonMode, AeonTheme, AeonTree, ComputedLayout,
    ComputedNode, ImageAttr, LayoutEngine, NodeData, NodeId, NodeKind, Style, ThemeTokens,
    VelloPainter,
};
use aeon_primitives::{Actor, Snapshot, Statechart};
use std::collections::HashMap;

/// Pure Rust statechart host replacing `aeon_dioxus::use_aeon_machine`.
///
/// Wraps [`aeon_primitives::Actor`] directly and reports whether a transition
/// actually changed the snapshot so no-op events never trigger tree rebuilds.
#[derive(Debug, Clone)]
pub struct MachineHost<M: Statechart> {
    actor: Actor<M>,
}

impl<M: Statechart> Default for MachineHost<M> {
    fn default() -> Self {
        Self::new(M::Input::default())
    }
}

impl<M: Statechart> MachineHost<M> {
    pub fn new(input: M::Input) -> Self {
        Self {
            actor: Actor::new(input),
        }
    }

    pub fn snapshot(&self) -> &Snapshot<M::State, M::Context> {
        self.actor.snapshot()
    }

    pub fn state(&self) -> &M::State {
        self.actor.state()
    }

    pub fn context(&self) -> &M::Context {
        self.actor.context()
    }

    pub fn state_attr(&self) -> String {
        self.actor.state_attr()
    }

    /// Dispatch an event to the statechart. Returns `true` only if the snapshot
    /// changed (enforcing the zero-work invariant for no-op transitions).
    pub fn send(&mut self, event: M::Event) -> bool {
        let before = self.actor.snapshot().clone();
        let after = self.actor.send(event);
        *after != before
    }

    pub fn reset(&mut self, input: M::Input) -> bool {
        let before = self.actor.snapshot().clone();
        let after = self.actor.reset(input);
        *after != before
    }
}

/// Direct, zero-Dioxus builder over [`aeon_native::AeonTree`].
pub struct TreeBuilder<'a, A> {
    tree: &'a mut AeonTree,
    click_actions: &'a mut HashMap<NodeId, A>,
    input_actions: &'a mut HashMap<NodeId, A>,
}

impl<'a, A> TreeBuilder<'a, A> {
    pub fn new(
        tree: &'a mut AeonTree,
        click_actions: &'a mut HashMap<NodeId, A>,
        input_actions: &'a mut HashMap<NodeId, A>,
    ) -> Self {
        Self {
            tree,
            click_actions,
            input_actions,
        }
    }

    pub fn el<'b>(&'b mut self, parent: NodeId, tag: &str) -> NodeBuilder<'b, 'a, A> {
        let id = self.tree.alloc(NodeKind::Element {
            tag: tag.to_string(),
        });
        self.tree.append_child(parent, id);
        NodeBuilder { builder: self, id }
    }

    pub fn div<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a, A> {
        self.el(parent, "div")
    }

    pub fn span<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a, A> {
        self.el(parent, "span")
    }

    pub fn p<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a, A> {
        self.el(parent, "p")
    }

    pub fn h1<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a, A> {
        self.el(parent, "h1")
    }

    pub fn h2<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a, A> {
        self.el(parent, "h2")
    }

    pub fn button<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a, A> {
        self.el(parent, "button")
    }

    pub fn img<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a, A> {
        self.el(parent, "img")
    }

    pub fn input<'b>(&'b mut self, parent: NodeId) -> NodeBuilder<'b, 'a, A> {
        self.el(parent, "input")
    }

    /// Append a `<style>` element with CSS text directly into the tree.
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

    pub fn text(&mut self, parent: NodeId, content: impl Into<String>) -> NodeId {
        let id = self.tree.alloc(NodeKind::Text {
            content: content.into(),
        });
        self.tree.append_child(parent, id);
        id
    }
}

/// Fluent handle for configuring a freshly allocated [`AeonTree`] element.
pub struct NodeBuilder<'b, 'a, A> {
    builder: &'b mut TreeBuilder<'a, A>,
    id: NodeId,
}

impl<'b, 'a, A> NodeBuilder<'b, 'a, A> {
    pub fn id(self, id: impl Into<String>) -> Self {
        self.attr("id", id)
    }

    pub fn class(self, class_name: impl Into<String>) -> Self {
        self.attr("class", class_name)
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

    pub fn role(self, role: impl Into<String>) -> Self {
        self.attr("role", role)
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

    pub fn on_click(self, action: A) -> Self {
        if let Some(node) = self.builder.tree.get_mut(self.id) {
            node.listeners.insert("click".to_string());
        }
        self.builder.click_actions.insert(self.id, action);
        self
    }

    pub fn on_input(self, action: A) -> Self {
        if let Some(node) = self.builder.tree.get_mut(self.id) {
            node.listeners.insert("input".to_string());
        }
        self.builder.input_actions.insert(self.id, action);
        self
    }

    pub fn text(self, content: impl Into<String>) -> Self {
        self.builder.text(self.id, content);
        self
    }

    pub fn children(self, f: impl FnOnce(&mut TreeBuilder<'a, A>, NodeId)) -> Self {
        f(self.builder, self.id);
        self
    }

    pub fn finish(self) -> NodeId {
        self.id
    }
}

/// Pure `aeon-native` session driving [`AeonTree`] -> [`LayoutEngine`] -> [`VelloPainter`]
/// directly with zero Dioxus `VirtualDom`.
pub struct NativeTreeSession<A> {
    pub tree: AeonTree,
    pub layout_engine: LayoutEngine,
    pub layout: ComputedLayout,
    pub painter: VelloPainter,
    pub theme: AeonTheme,
    pub mode: AeonMode,
    pub tokens: ThemeTokens,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub scale_factor: f32,
    click_actions: HashMap<NodeId, A>,
    input_actions: HashMap<NodeId, A>,
}

impl<A> NativeTreeSession<A> {
    pub fn new(viewport_width: f32, viewport_height: f32) -> Self {
        let tree = AeonTree::new();
        let theme = AeonTheme::default();
        let mode = AeonMode::Dark;
        let tokens = tokens_for(theme, mode);
        Self {
            tree,
            layout_engine: LayoutEngine::new(),
            layout: ComputedLayout::default(),
            painter: VelloPainter::new(),
            theme,
            mode,
            tokens,
            viewport_width: viewport_width.max(1.0),
            viewport_height: viewport_height.max(1.0),
            scale_factor: 1.0,
            click_actions: HashMap::new(),
            input_actions: HashMap::new(),
        }
    }

    /// Project a fresh UI tree from the current statechart snapshot and lay it out.
    pub fn rebuild(&mut self, build: impl FnOnce(&mut TreeBuilder<'_, A>, NodeId)) {
        self.tree = AeonTree::new();
        self.click_actions.clear();
        self.input_actions.clear();
        let root = self.tree.root;
        let mut builder = TreeBuilder::new(
            &mut self.tree,
            &mut self.click_actions,
            &mut self.input_actions,
        );
        build(&mut builder, root);
        self.relayout();
    }

    pub fn set_viewport(&mut self, width: f32, height: f32) {
        let w = width.max(1.0);
        let h = height.max(1.0);
        if (self.viewport_width - w).abs() > 0.5 || (self.viewport_height - h).abs() > 0.5 {
            self.viewport_width = w;
            self.viewport_height = h;
            self.tree.dirty_layout = true;
        }
    }

    pub fn relayout(&mut self) {
        let (theme, mode) = active_theme_from_nodes(&self.tree.nodes, self.tree.root);
        self.theme = theme;
        self.mode = mode;
        self.tokens = tokens_for(theme, mode);
        self.layout = self.layout_engine.compute(
            &self.tree.nodes,
            self.tree.root,
            self.viewport_width,
            self.viewport_height,
            &self.tokens,
        );
        self.tree.dirty_layout = false;
        self.tree.dirty_paint = true;
        self.painter.mark_dirty();
    }

    /// Paint the laid-out tree into the internal `VelloPainter` scene.
    pub fn paint(&mut self) {
        if self.tree.dirty_layout {
            self.relayout();
        }
        self.tree.dirty_paint = false;
        let _ = self.painter.paint_scaled(
            &self.tree.nodes,
            self.tree.root,
            &self.layout,
            &self.tokens,
            self.scale_factor,
        );
    }

    pub fn hit_test(&self, x: f32, y: f32) -> Option<NodeId> {
        hit_test(&self.tree.nodes, &self.layout, self.tree.root, x, y)
    }

    /// Update hover state without triggering a full-tree Taffy/Parley relayout.
    pub fn dispatch_hover_paint_only(&mut self, x: f32, y: f32) -> bool {
        let next = self.hit_test(x, y);
        if self.tree.hovered == next {
            return false;
        }
        if let Some(old) = self.tree.hovered {
            if let Some(node) = self.tree.get_mut(old) {
                node.hovered = false;
            }
        }
        if let Some(new_id) = next {
            if let Some(node) = self.tree.get_mut(new_id) {
                node.hovered = true;
            }
        }
        self.tree.hovered = next;
        self.tree.dirty_paint = true;
        self.painter.mark_dirty();
        true
    }

    /// Resolve a click at `(x, y)` to the nearest ancestor bound via `.on_click(...)`.
    pub fn dispatch_click(&self, x: f32, y: f32) -> Option<A>
    where
        A: Clone,
    {
        let hit = self.hit_test(x, y)?;
        if let Some(action) = self.click_actions.get(&hit) {
            return Some(action.clone());
        }
        for ancestor in self.tree.ancestors(hit) {
            if let Some(action) = self.click_actions.get(&ancestor) {
                return Some(action.clone());
            }
        }
        None
    }

    pub fn node_by_id(&self, html_id: &str) -> Option<&NodeData> {
        let id = self.tree.find_by_id(html_id)?;
        self.tree.get(id)
    }

    pub fn layout_of_id(&self, html_id: &str) -> Option<&ComputedNode> {
        let id = self.tree.find_by_id(html_id)?;
        self.layout.get(id)
    }
}
