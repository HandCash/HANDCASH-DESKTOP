//! Arena-backed scene tree for `aeon-native`.

#[cfg(feature = "dioxus")]
use std::collections::HashMap;
use std::collections::HashSet;

use crate::style::{Display, Overflow};
use crate::types::{ComputedLayout, DocumentSelection, FocusModality, NodeData, NodeId, NodeKind};

/// Arena-backed DOM/scene tree populated by [`crate::mutations::TreeMutationWriter`]
/// and consumed by layout, painting, and native event dispatch.
#[derive(Debug)]
pub struct AeonTree {
    pub root: NodeId,
    pub nodes: Vec<Option<NodeData>>,
    #[cfg(feature = "dioxus")]
    pub dioxus_to_node: HashMap<dioxus_core::ElementId, NodeId>,
    pub dirty_layout: bool,
    pub dirty_paint: bool,
    /// Targeted nodes whose painted visuals changed since the last paint pass.
    pub dirty_paint_nodes: HashSet<NodeId>,
    /// Whether a structural/global change requires full-tree paint validation.
    pub full_paint_dirty: bool,
    pub focused: Option<NodeId>,
    pub focus_modality: FocusModality,
    pub hovered: Option<NodeId>,
    pub active: Option<NodeId>,
    /// Active static document text selection (anchor/focus over `NodeKind::Text` nodes).
    pub document_selection: Option<DocumentSelection>,
    selected_text_nodes: Vec<NodeId>,
    free_list: Vec<usize>,
}

impl Default for AeonTree {
    fn default() -> Self {
        Self::new()
    }
}

impl AeonTree {
    /// Creates a new tree with a root node at [`NodeId(0)`] bound to `ElementId(0)`.
    pub fn new() -> Self {
        let root_id = NodeId(0);
        #[cfg(feature = "dioxus")]
        let root_dioxus_id = dioxus_core::ElementId(0);
        #[allow(unused_mut)]
        let mut root_node = NodeData::new(root_id, NodeKind::Root);
        #[cfg(feature = "dioxus")]
        {
            root_node.dioxus_id = Some(root_dioxus_id);
        }

        #[cfg(feature = "dioxus")]
        let mut dioxus_to_node = HashMap::new();
        #[cfg(feature = "dioxus")]
        dioxus_to_node.insert(root_dioxus_id, root_id);

        Self {
            root: root_id,
            nodes: vec![Some(root_node)],
            #[cfg(feature = "dioxus")]
            dioxus_to_node,
            dirty_layout: true,
            dirty_paint: true,
            dirty_paint_nodes: HashSet::new(),
            full_paint_dirty: true,
            focused: None,
            focus_modality: FocusModality::Keyboard,
            hovered: None,
            active: None,
            document_selection: None,
            selected_text_nodes: Vec::new(),
            free_list: Vec::new(),
        }
    }

    /// Returns an immutable reference to the node at `id`, if alive.
    pub fn get(&self, id: NodeId) -> Option<&NodeData> {
        self.nodes.get(id.0)?.as_ref()
    }

    /// Returns a mutable reference to the node at `id`, if alive.
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut NodeData> {
        self.nodes.get_mut(id.0)?.as_mut()
    }

    /// Looks up the arena [`NodeId`] bound to a Dioxus [`dioxus_core::ElementId`].
    #[cfg(feature = "dioxus")]
    pub fn node_by_dioxus_id(&self, id: dioxus_core::ElementId) -> Option<NodeId> {
        self.dioxus_to_node.get(&id).copied()
    }

    /// Allocates a new node in the arena, reusing freed slots when available.
    pub fn alloc(&mut self, kind: NodeKind) -> NodeId {
        if let Some(idx) = self.free_list.pop() {
            let id = NodeId(idx);
            self.nodes[idx] = Some(NodeData::new(id, kind));
            id
        } else {
            let id = NodeId(self.nodes.len());
            self.nodes.push(Some(NodeData::new(id, kind)));
            id
        }
    }

    /// Binds a Dioxus `ElementId` to an existing arena node.
    #[cfg(feature = "dioxus")]
    pub fn bind_dioxus_id(&mut self, node_id: NodeId, dioxus_id: dioxus_core::ElementId) {
        if let Some(node) = self.get_mut(node_id) {
            node.dioxus_id = Some(dioxus_id);
            self.dioxus_to_node.insert(dioxus_id, node_id);
        }
    }

    /// Detaches `child` from its current parent, if any.
    fn detach_from_parent(&mut self, child: NodeId) {
        let old_parent = self.get(child).and_then(|n| n.parent);
        if let Some(parent_id) = old_parent {
            if let Some(parent) = self.get_mut(parent_id) {
                parent.children.retain(|&c| c != child);
            }
            if let Some(node) = self.get_mut(child) {
                node.parent = None;
            }
        }
    }

    /// Removes `id` and all of its descendants from the arena and detaches `id` from its parent.
    pub fn remove_subtree(&mut self, id: NodeId) {
        if id == self.root {
            return;
        }
        self.detach_from_parent(id);

        let mut stack = vec![id];
        while let Some(curr) = stack.pop() {
            let Some(node) = self.nodes.get_mut(curr.0).and_then(Option::take) else {
                continue;
            };
            if self.focused == Some(curr) {
                self.focused = None;
            }
            if self.hovered == Some(curr) {
                self.hovered = None;
            }
            if self.active == Some(curr) {
                self.active = None;
            }
            if self.selected_text_nodes.contains(&curr)
                || self
                    .document_selection
                    .is_some_and(|s| s.anchor.node == curr || s.focus.node == curr)
            {
                self.clear_document_selection();
            }
            #[cfg(feature = "dioxus")]
            if let Some(did) = node.dioxus_id {
                if self.dioxus_to_node.get(&did) == Some(&curr) {
                    self.dioxus_to_node.remove(&did);
                }
            }
            stack.extend(node.children);
            self.free_list.push(curr.0);
        }

        self.dirty_layout = true;
        self.mark_full_paint_dirty();
    }

    /// Mark a single node as needing incremental repaint without invalidating unrelated subtrees.
    pub fn mark_paint_dirty(&mut self, id: NodeId) {
        self.dirty_paint = true;
        if !self.full_paint_dirty {
            self.dirty_paint_nodes.insert(id);
        }
    }

    /// Mark the entire scene tree as needing full paint validation.
    pub fn mark_full_paint_dirty(&mut self) {
        self.dirty_paint = true;
        self.full_paint_dirty = true;
        self.dirty_paint_nodes.clear();
    }

    /// Drain accumulated dirty paint hints for the painter.
    pub fn take_dirty_paint_nodes(&mut self) -> (bool, HashSet<NodeId>) {
        let full = self.full_paint_dirty;
        self.full_paint_dirty = false;
        let nodes = std::mem::take(&mut self.dirty_paint_nodes);
        (full, nodes)
    }

    /// Appends `child` as the last child of `parent`.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if parent == child || self.get(parent).is_none() || self.get(child).is_none() {
            return;
        }
        self.detach_from_parent(child);
        if let Some(p) = self.get_mut(parent) {
            p.children.push(child);
        }
        if let Some(c) = self.get_mut(child) {
            c.parent = Some(parent);
        }
        self.dirty_layout = true;
        self.dirty_paint = true;
    }

    /// Inserts `new_node` immediately before `target` under `target`'s parent.
    pub fn insert_before(&mut self, target: NodeId, new_node: NodeId) {
        if target == new_node || self.get(new_node).is_none() {
            return;
        }
        let Some(parent_id) = self.get(target).and_then(|n| n.parent) else {
            return;
        };
        self.detach_from_parent(new_node);
        if let Some(parent) = self.get_mut(parent_id) {
            if let Some(pos) = parent.children.iter().position(|&c| c == target) {
                parent.children.insert(pos, new_node);
            } else {
                parent.children.push(new_node);
            }
        }
        if let Some(node) = self.get_mut(new_node) {
            node.parent = Some(parent_id);
        }
        self.dirty_layout = true;
        self.dirty_paint = true;
    }

    /// Inserts `new_node` immediately after `target` under `target`'s parent.
    pub fn insert_after(&mut self, target: NodeId, new_node: NodeId) {
        if target == new_node || self.get(new_node).is_none() {
            return;
        }
        let Some(parent_id) = self.get(target).and_then(|n| n.parent) else {
            return;
        };
        self.detach_from_parent(new_node);
        if let Some(parent) = self.get_mut(parent_id) {
            if let Some(pos) = parent.children.iter().position(|&c| c == target) {
                parent.children.insert(pos + 1, new_node);
            } else {
                parent.children.push(new_node);
            }
        }
        if let Some(node) = self.get_mut(new_node) {
            node.parent = Some(parent_id);
        }
        self.dirty_layout = true;
        self.dirty_paint = true;
    }

    /// Replaces `target` in its parent's children list with `replacements`, then removes `target`'s subtree.
    pub fn replace_node(&mut self, target: NodeId, replacements: &[NodeId]) {
        if target == self.root {
            return;
        }
        let parent_id = self.get(target).and_then(|n| n.parent);

        for &rep in replacements {
            if rep != target {
                self.detach_from_parent(rep);
            }
        }

        if let Some(parent_id) = parent_id {
            if let Some(parent) = self.get_mut(parent_id) {
                if let Some(pos) = parent.children.iter().position(|&c| c == target) {
                    parent
                        .children
                        .splice(pos..=pos, replacements.iter().copied());
                }
            }
            for &rep in replacements {
                if let Some(node) = self.get_mut(rep) {
                    node.parent = Some(parent_id);
                }
            }
            if let Some(node) = self.get_mut(target) {
                node.parent = None;
            }
        }

        self.remove_subtree(target);
        self.dirty_layout = true;
        self.dirty_paint = true;
    }

    /// Resolves a child-index path starting from `base`. An empty path returns `Some(base)`.
    pub fn resolve_path(&self, base: NodeId, path: &[u8]) -> Option<NodeId> {
        let mut curr = base;
        self.get(curr)?;
        for &idx in path {
            let node = self.get(curr)?;
            curr = *node.children.get(idx as usize)?;
        }
        Some(curr)
    }

    /// Returns the ancestor chain starting from `id` up to the root (`[id, parent, ..., root]`).
    pub fn ancestors(&self, id: NodeId) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut curr = Some(id);
        let max_hops = self.nodes.len();
        while let Some(nid) = curr {
            if chain.len() >= max_hops {
                break;
            }
            let Some(node) = self.get(nid) else {
                break;
            };
            chain.push(nid);
            curr = node.parent;
        }
        chain
    }

    /// Returns all focusable nodes in keyboard Tab order (positive `tabindex` ascending,
    /// followed by `tabindex == 0` / natively focusable elements in pre-order DOM traversal).
    pub fn focusable_order(&self) -> Vec<NodeId> {
        self.focusable_order_within(self.root)
    }

    /// Returns all focusable nodes within the subtree rooted at `scope_root` in Tab order.
    pub fn focusable_order_within(&self, scope_root: NodeId) -> Vec<NodeId> {
        self.focusable_order_inner(scope_root, None)
    }

    /// Returns all focusable nodes within `scope_root` in Tab order, also skipping
    /// subtrees hidden via resolved CSS `display: none` or `visibility: hidden`.
    pub fn focusable_order_with_layout(
        &self,
        scope_root: NodeId,
        layout: &ComputedLayout,
    ) -> Vec<NodeId> {
        self.focusable_order_inner(scope_root, Some(layout))
    }

    fn focusable_order_inner(
        &self,
        scope_root: NodeId,
        layout: Option<&ComputedLayout>,
    ) -> Vec<NodeId> {
        let mut positive: Vec<(i32, usize, NodeId)> = Vec::new();
        let mut normal: Vec<NodeId> = Vec::new();
        let mut order = 0usize;
        self.collect_focusable(scope_root, layout, &mut positive, &mut normal, &mut order);
        positive.sort_by_key(|&(tab, ord, _)| (tab, ord));
        let mut result: Vec<NodeId> = positive.into_iter().map(|(_, _, id)| id).collect();
        result.extend(normal);
        result
    }

    /// Returns the topmost visible modal/focus-trap root (`aria-modal="true"` or
    /// `data-aeon-focus-trap="true"`), if one is mounted.
    pub fn active_focus_trap_root(&self) -> Option<NodeId> {
        self.active_focus_trap_root_inner(None)
    }

    /// Returns the topmost visible modal/focus-trap root, also skipping modals hidden
    /// by resolved CSS `display: none` or `visibility: hidden`.
    pub fn active_focus_trap_root_with_layout(&self, layout: &ComputedLayout) -> Option<NodeId> {
        self.active_focus_trap_root_inner(Some(layout))
    }

    fn active_focus_trap_root_inner(&self, layout: Option<&ComputedLayout>) -> Option<NodeId> {
        fn walk(
            tree: &AeonTree,
            id: NodeId,
            layout: Option<&ComputedLayout>,
            best: &mut Option<NodeId>,
        ) {
            let Some(node) = tree.get(id) else {
                return;
            };
            if tree.is_subtree_hidden_or_inert(node, layout) {
                return;
            }
            if node.attr("aria-modal") == Some("true")
                || node.attr("data-aeon-focus-trap") == Some("true")
            {
                *best = Some(id);
            }
            for &child in &node.children {
                walk(tree, child, layout, best);
            }
        }
        let mut best = None;
        walk(self, self.root, layout, &mut best);
        best
    }

    /// Returns `true` when `id` is live, focusable, and not inside a `hidden`, `inert`,
    /// or CSS `display: none` / `visibility: hidden` subtree.
    pub fn is_node_effectively_focusable(
        &self,
        id: NodeId,
        layout: Option<&ComputedLayout>,
    ) -> bool {
        let Some(node) = self.get(id) else {
            return false;
        };
        if !node.is_focusable() {
            return false;
        }
        for anc_id in self.ancestors(id) {
            let Some(anc) = self.get(anc_id) else {
                return false;
            };
            if self.is_subtree_hidden_or_inert(anc, layout) {
                return false;
            }
        }
        true
    }

    /// Clears focus if the currently focused node was removed, disabled, hidden, or made inert.
    /// Returns the previously focused [`NodeId`] if focus was cleared.
    pub fn validate_focus(&mut self, layout: Option<&ComputedLayout>) -> Option<NodeId> {
        let focused = self.focused?;
        if self.is_node_effectively_focusable(focused, layout) {
            return None;
        }
        self.set_focus(None);
        Some(focused)
    }

    fn is_subtree_hidden_or_inert(&self, node: &NodeData, layout: Option<&ComputedLayout>) -> bool {
        if node.attrs.contains_key("hidden")
            || node.attrs.contains_key("inert")
            || node
                .typed_style
                .as_ref()
                .is_some_and(|s| s.display == Display::None || s.visibility_hidden)
        {
            return true;
        }
        if let Some(c) = layout.and_then(|l| l.get(node.id)) {
            if c.style.display == Display::None || c.style.visibility_hidden {
                return true;
            }
        }
        false
    }

    /// Find the first live node whose `id` attribute matches `html_id`.
    pub fn find_by_id(&self, html_id: &str) -> Option<NodeId> {
        self.nodes
            .iter()
            .flatten()
            .find(|n| n.attr("id") == Some(html_id))
            .map(|n| n.id)
    }

    fn collect_focusable(
        &self,
        id: NodeId,
        layout: Option<&ComputedLayout>,
        positive: &mut Vec<(i32, usize, NodeId)>,
        normal: &mut Vec<NodeId>,
        order: &mut usize,
    ) {
        let Some(node) = self.get(id) else {
            return;
        };
        if self.is_subtree_hidden_or_inert(node, layout) {
            return;
        }
        if node.is_focusable() {
            let tabindex = node
                .attr("tabindex")
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(0);
            if tabindex > 0 {
                positive.push((tabindex, *order, id));
                *order += 1;
            } else if tabindex == 0 {
                normal.push(id);
            }
        }
        for &child in &node.children {
            self.collect_focusable(child, layout, positive, normal, order);
        }
    }

    /// Finds the nearest scrollable ancestor starting at `id` and walking up to the root.
    pub fn find_scroll_ancestor(&self, id: NodeId) -> Option<NodeId> {
        for nid in self.ancestors(id) {
            let Some(node) = self.get(nid) else {
                continue;
            };
            let typed_scroll = node.typed_style.as_ref().is_some_and(|s| {
                s.overflow_y == Overflow::Scroll || s.overflow_x == Overflow::Scroll
            });
            let has_scroll_range =
                node.scroll.max_scroll_y() > 0.0 || node.scroll.max_scroll_x() > 0.0;
            let is_scroll_viewport = node.attr("data-aeon-part") == Some("viewport");
            let inline_scroll = node.attr("style").is_some_and(|s| {
                s.contains("overflow") && (s.contains("scroll") || s.contains("auto"))
            });
            if typed_scroll || has_scroll_range || is_scroll_viewport || inline_scroll {
                return Some(nid);
            }
        }
        None
    }

    /// Updates the currently focused node with keyboard/programmatic focus modality
    /// and synchronizes `NodeData::focused` and `NodeData::focus_visible` flags.
    pub fn set_focus(&mut self, target: Option<NodeId>) {
        self.set_focus_with_modality(target, FocusModality::Keyboard);
    }

    /// Update the active static document text selection, syncing `NodeData::text_selection`
    /// and marking only affected text nodes paint-dirty. Returns `true` if visuals changed.
    pub fn set_document_selection(
        &mut self,
        sel: Option<DocumentSelection>,
        layout: Option<&ComputedLayout>,
    ) -> bool {
        let new_ranges = sel
            .map(|s| crate::selection::compute_selected_node_ranges(&self.nodes, layout, self.root, s))
            .unwrap_or_default();
        let old_nodes = std::mem::take(&mut self.selected_text_nodes);
        let mut changed = false;

        // Clear nodes no longer in the selection.
        for old_id in old_nodes {
            if !new_ranges.iter().any(|&(id, _)| id == old_id) {
                if let Some(node) = self.get_mut(old_id) {
                    if node.text_selection.take().is_some() {
                        changed = true;
                        self.mark_paint_dirty(old_id);
                    }
                }
            }
        }

        // Apply new ranges and mark only changed text nodes paint-dirty.
        for &(id, range) in &new_ranges {
            if let Some(node) = self.get_mut(id) {
                if node.text_selection != Some(range) {
                    node.text_selection = Some(range);
                    changed = true;
                    self.mark_paint_dirty(id);
                }
            }
            self.selected_text_nodes.push(id);
        }

        self.document_selection = if new_ranges.is_empty() { None } else { sel };
        changed
    }

    /// Clear any active static document text selection. Returns `true` if a selection was cleared.
    pub fn clear_document_selection(&mut self) -> bool {
        if self.document_selection.is_none() && self.selected_text_nodes.is_empty() {
            return false;
        }
        let old_nodes = std::mem::take(&mut self.selected_text_nodes);
        let mut changed = false;
        for id in old_nodes {
            if let Some(node) = self.get_mut(id) {
                if node.text_selection.take().is_some() {
                    changed = true;
                    self.mark_paint_dirty(id);
                }
            }
        }
        self.document_selection = None;
        changed
    }

    /// Whether any non-empty static document text selection is currently active.
    pub fn has_document_selection(&self) -> bool {
        !self.selected_text_nodes.is_empty()
    }

    /// Whether `id` currently participates in the active static document text selection.
    pub fn is_text_node_selected(&self, id: NodeId) -> bool {
        self.selected_text_nodes.contains(&id)
    }

    /// Return the currently selected static document text joined in document order, if any.
    pub fn selected_document_text(&self) -> Option<String> {
        crate::selection::extract_selected_text(&self.nodes, &self.selected_text_nodes)
    }

    /// Updates the currently focused node with an explicit [`FocusModality`]
    /// and synchronizes `NodeData::focused` and `NodeData::focus_visible` flags.
    ///
    /// Text inputs always receive `focus_visible = true` when focused; non-text controls
    /// receive `focus_visible = true` only under [`FocusModality::Keyboard`].
    pub fn set_focus_with_modality(&mut self, target: Option<NodeId>, modality: FocusModality) {
        let resolved = target.filter(|&id| self.get(id).is_some());
        let next_visible = resolved.is_some_and(|id| {
            modality == FocusModality::Keyboard
                || self.get(id).is_some_and(NodeData::is_text_input)
        });
        if self.focused == resolved {
            let prev_visible = resolved
                .and_then(|id| self.get(id))
                .is_some_and(|n| n.focus_visible);
            if prev_visible == next_visible && self.focus_modality == modality {
                return;
            }
            if let Some(id) = resolved {
                if let Some(node) = self.get_mut(id) {
                    node.focus_visible = next_visible;
                }
            }
            self.focus_modality = modality;
            self.dirty_layout = true;
            if let Some(id) = resolved {
                self.mark_paint_dirty(id);
            } else {
                self.dirty_paint = true;
            }
            return;
        }
        let old_focused = self.focused;
        if let Some(old) = old_focused {
            if let Some(node) = self.get_mut(old) {
                node.focused = false;
                node.focus_visible = false;
            }
            self.mark_paint_dirty(old);
        }
        if let Some(new) = resolved {
            if let Some(node) = self.get_mut(new) {
                node.focused = true;
                node.focus_visible = next_visible;
            }
            self.mark_paint_dirty(new);
        }
        self.focused = resolved;
        self.focus_modality = modality;
        self.dirty_layout = true;
        self.dirty_paint = true;
    }

    /// Updates the currently hovered node and synchronizes `NodeData::hovered` flags.
    pub fn set_hover(&mut self, target: Option<NodeId>) {
        let resolved = target.filter(|&id| self.get(id).is_some());
        if self.hovered == resolved {
            return;
        }
        if let Some(old) = self.hovered {
            if let Some(node) = self.get_mut(old) {
                node.hovered = false;
            }
            self.mark_paint_dirty(old);
        }
        if let Some(new) = resolved {
            if let Some(node) = self.get_mut(new) {
                node.hovered = true;
            }
            self.mark_paint_dirty(new);
        }
        self.hovered = resolved;
        self.dirty_layout = true;
        self.dirty_paint = true;
    }

    /// Updates the currently active (pressed) node and synchronizes `NodeData::active` flags.
    pub fn set_active(&mut self, target: Option<NodeId>) {
        let resolved = target.filter(|&id| self.get(id).is_some());
        if self.active == resolved {
            return;
        }
        if let Some(old) = self.active {
            if let Some(node) = self.get_mut(old) {
                node.active = false;
            }
            self.mark_paint_dirty(old);
        }
        if let Some(new) = resolved {
            if let Some(node) = self.get_mut(new) {
                node.active = true;
            }
            self.mark_paint_dirty(new);
        }
        self.active = resolved;
        self.dirty_layout = true;
        self.dirty_paint = true;
    }
}
