//! Shared native pointer text selection, multi-click tracking, and word/line/block range helpers.
//!
//! Used by both [`crate::runtime::AeonNativeSession`] (Dioxus `VirtualDom`) and
//! [`crate::tree_runtime::AeonTreeSession`] (plain Rust tree) so desktop and mobile runtimes
//! share identical double-click, triple-click, drag-selection, and static text copy semantics.

use std::cmp::Ordering;
use std::time::{Duration, Instant};

use crate::layout::hit_test;
use crate::runtime::{clamp_char_boundary, prev_char_boundary};
use crate::style::{Display, Overflow, UserSelect};
use crate::tree::AeonTree;
use crate::types::{ComputedLayout, ComputedNode, DocumentSelection, NodeData, NodeId, NodeKind, Rect, TextPoint};

/// Maximum interval between consecutive clicks to count as a double- or triple-click.
pub(crate) const MULTI_CLICK_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum logical-pixel movement between consecutive clicks in a multi-click sequence.
pub(crate) const MULTI_CLICK_RADIUS_PX: f32 = 6.0;

/// Minimum logical-pixel drag distance before a single-click press initiates text drag selection.
pub(crate) const DRAG_THRESHOLD_PX: f32 = 3.0;

/// Tracks consecutive primary clicks to classify single-, double-, and triple-clicks.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClickTracker {
    last_time: Option<Instant>,
    last_x: f32,
    last_y: f32,
    last_target: Option<NodeId>,
    count: u8,
}

impl ClickTracker {
    pub(crate) fn record_click(&mut self, target: Option<NodeId>, x: f32, y: f32) -> u8 {
        self.record_click_at(Instant::now(), target, x, y)
    }

    pub(crate) fn record_click_at(&mut self, now: Instant, target: Option<NodeId>, x: f32, y: f32) -> u8 {
        let within_time = self
            .last_time
            .is_some_and(|prev| now.saturating_duration_since(prev) <= MULTI_CLICK_TIMEOUT);
        let dx = x - self.last_x;
        let dy = y - self.last_y;
        let within_radius = (dx * dx + dy * dy) <= MULTI_CLICK_RADIUS_PX * MULTI_CLICK_RADIUS_PX;
        let same_target = target.is_some() && self.last_target == target;

        if within_time && within_radius && same_target {
            // Cycle 1 -> 2 -> 3 -> 1 cleanly like Chromium / macOS NSTextView.
            self.count = (self.count % 3) + 1;
        } else {
            self.count = 1;
        }
        self.last_time = Some(now);
        self.last_x = x;
        self.last_y = y;
        self.last_target = target;
        self.count
    }

    pub(crate) fn reset(&mut self) {
        self.last_time = None;
        self.last_target = None;
        self.count = 0;
    }
}

/// Selection granularity anchored by single-, double-, or triple-click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectionGranularity {
    Char,
    Word,
    Line,
}

/// Active primary-button text selection drag state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ActiveSelectionDrag {
    Input {
        node: NodeId,
        granularity: SelectionGranularity,
        origin_lo: usize,
        origin_hi: usize,
        start_x: f32,
        start_y: f32,
        moved: bool,
    },
    Document {
        granularity: SelectionGranularity,
        origin_start: TextPoint,
        origin_end: TextPoint,
        start_x: f32,
        start_y: f32,
        moved: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Whitespace,
    Punct,
}

fn char_class(c: char) -> CharClass {
    if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else if c.is_whitespace() {
        CharClass::Whitespace
    } else {
        CharClass::Punct
    }
}

/// Return the `(start, end)` UTF-8 byte range of the word/token around `idx` for double-click.
pub(crate) fn word_range_at(s: &str, idx: usize) -> (usize, usize) {
    if s.is_empty() {
        return (0, 0);
    }
    let mut pos = clamp_char_boundary(s, idx);
    if pos == s.len() {
        pos = prev_char_boundary(s, pos);
    }
    let Some(ch) = s[pos..].chars().next() else {
        return (0, 0);
    };
    // Clicking on the right half of the last character in a word often snaps to the following
    // whitespace boundary; prefer the preceding word in that case.
    if char_class(ch) == CharClass::Whitespace && pos > 0 {
        let prev_pos = prev_char_boundary(s, pos);
        if s[prev_pos..].chars().next().is_some_and(|p| char_class(p) == CharClass::Word) {
            pos = prev_pos;
        }
    }
    let Some(target_ch) = s[pos..].chars().next() else {
        return (0, 0);
    };
    let target_class = char_class(target_ch);

    let mut start = pos;
    for (i, c) in s[..pos].char_indices().rev() {
        if char_class(c) == target_class {
            start = i;
        } else {
            break;
        }
    }

    let mut end = pos + target_ch.len_utf8();
    for (rel_i, c) in s[end..].char_indices() {
        if char_class(c) == target_class {
            end = pos + target_ch.len_utf8() + rel_i + c.len_utf8();
        } else {
            break;
        }
    }

    (start, end)
}

/// Return the `(start, end)` UTF-8 byte range of the LF-delimited logical line containing `idx`.
pub(crate) fn line_range_at(s: &str, idx: usize) -> (usize, usize) {
    if s.is_empty() {
        return (0, 0);
    }
    let pos = clamp_char_boundary(s, idx);
    let start = s[..pos].rfind('\n').map_or(0, |i| i + 1);
    let end = s[pos..].find('\n').map_or(s.len(), |i| pos + i);
    (start, end)
}

/// Compute `(selection_anchor, caret_pos)` when dragging inside a text input/textarea.
pub(crate) fn expand_input_selection(
    s: &str,
    is_textarea: bool,
    is_password: bool,
    granularity: SelectionGranularity,
    origin_lo: usize,
    origin_hi: usize,
    current: usize,
) -> (Option<usize>, usize) {
    let current = clamp_char_boundary(s, current);
    let origin_lo = clamp_char_boundary(s, origin_lo);
    let origin_hi = clamp_char_boundary(s, origin_hi);
    match granularity {
        SelectionGranularity::Char => {
            if current == origin_lo {
                (None, current)
            } else {
                (Some(origin_lo), current)
            }
        }
        SelectionGranularity::Word => {
            if is_password {
                return if s.is_empty() { (None, 0) } else { (Some(0), s.len()) };
            }
            let (cur_lo, cur_hi) = word_range_at(s, current);
            if cur_lo < origin_lo {
                (Some(origin_hi), cur_lo)
            } else {
                let end = cur_hi.max(origin_hi);
                if origin_lo == end { (None, end) } else { (Some(origin_lo), end) }
            }
        }
        SelectionGranularity::Line => {
            if !is_textarea {
                return if s.is_empty() { (None, 0) } else { (Some(0), s.len()) };
            }
            let (cur_lo, cur_hi) = line_range_at(s, current);
            if cur_lo < origin_lo {
                (Some(origin_hi), cur_lo)
            } else {
                let end = cur_hi.max(origin_hi);
                if origin_lo == end { (None, end) } else { (Some(origin_lo), end) }
            }
        }
    }
}

/// Map a pointer coordinate `(x, y)` to a UTF-8 byte caret offset inside a text input during drag.
pub(crate) fn input_caret_for_drag(
    node: &NodeData,
    computed: &ComputedNode,
    text_layout: Option<&parley::Layout<[u8; 4]>>,
    x: f32,
    y: f32,
) -> usize {
    if node.input_value.is_empty() {
        return 0;
    }
    if y < computed.abs_rect.y {
        return 0;
    }
    if y > computed.abs_rect.y + computed.abs_rect.height {
        return node.input_value.len();
    }
    if let Some(tl) = text_layout {
        if let Some(pos) = crate::input::caret_pos_from_point(node, computed, tl, x, y) {
            return pos;
        }
    }
    let border = computed.style.border_edges();
    let left = computed.abs_rect.x + computed.style.padding.left + border.left;
    if x <= left { 0 } else { node.input_value.len() }
}

/// Map a pointer coordinate `(x, y)` to a UTF-8 byte offset inside a static `NodeKind::Text` node.
pub(crate) fn text_offset_from_point(
    content: &str,
    computed: &ComputedNode,
    text_layout: Option<&parley::Layout<[u8; 4]>>,
    x: f32,
    y: f32,
) -> usize {
    if content.is_empty() {
        return 0;
    }
    let r = computed.abs_rect;
    if y < r.y {
        return 0;
    }
    if y > r.y + r.height {
        return content.len();
    }
    let origin_x = r.x + computed.style.padding.left;
    let origin_y = r.y + computed.style.padding.top;
    if x <= origin_x {
        return 0;
    }
    if let Some(tl) = text_layout {
        let rel_x = (x - origin_x).max(0.0);
        let rel_y = (y - origin_y).max(0.0);
        let idx = parley::Cursor::from_point(tl, rel_x, rel_y).index();
        return clamp_char_boundary(content, idx);
    }
    if x >= r.x + r.width {
        content.len()
    } else {
        0
    }
}

fn is_non_selectable_control(node: &NodeData) -> bool {
    node.is_disabled()
        || node.is_drag_region()
        || matches!(node.tag(), Some("button" | "label" | "select" | "option"))
        || matches!(
            node.attr("role"),
            Some("button" | "tab" | "menuitem" | "switch" | "checkbox" | "radio")
        )
}

fn is_inline_formatting_tag(tag: Option<&str>) -> bool {
    matches!(
        tag,
        Some(
            "strong" | "b" | "em" | "i" | "u" | "s" | "del" | "ins"
                | "mark" | "small" | "sub" | "sup" | "abbr" | "cite" | "q" | "time"
        )
    )
}

fn is_semantic_text_block_tag(tag: Option<&str>) -> bool {
    matches!(
        tag,
        Some(
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                | "li" | "blockquote" | "pre" | "td" | "th" | "dd" | "dt" | "figcaption"
        )
    )
}

fn node_is_visible(nodes: &[Option<NodeData>], layout: &ComputedLayout, id: NodeId) -> bool {
    let mut curr = Some(id);
    let mut hops = 0usize;
    while let Some(nid) = curr {
        if hops >= nodes.len() {
            break;
        }
        let Some(Some(node)) = nodes.get(nid.0) else {
            return false;
        };
        if let Some(c) = layout.get(nid) {
            if c.style.display == Display::None || c.style.visibility_hidden {
                return false;
            }
        }
        curr = node.parent;
        hops += 1;
    }
    true
}

/// Whether a static `NodeKind::Text` node can be selected by pointer interaction.
pub(crate) fn is_text_node_selectable(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    text_id: NodeId,
) -> bool {
    let Some(Some(node)) = nodes.get(text_id.0) else {
        return false;
    };
    let Some(content) = node.text() else {
        return false;
    };
    if content.is_empty() || !node_is_visible(nodes, layout, text_id) {
        return false;
    }
    let policy = layout
        .get(text_id)
        .map_or(UserSelect::Auto, |c| c.style.user_select);
    match policy {
        UserSelect::None => return false,
        UserSelect::Text | UserSelect::All => return true,
        UserSelect::Auto => {}
    }
    let mut curr = node.parent;
    let mut hops = 0usize;
    while let Some(nid) = curr {
        if hops >= nodes.len() {
            break;
        }
        let Some(Some(anc)) = nodes.get(nid.0) else {
            break;
        };
        if let Some(c) = layout.get(nid) {
            match c.style.user_select {
                UserSelect::None => return false,
                UserSelect::Text | UserSelect::All => return true,
                UserSelect::Auto => {}
            }
        }
        if is_non_selectable_control(anc) {
            return false;
        }
        curr = anc.parent;
        hops += 1;
    }
    true
}

/// If `id` belongs to an atomic `user-select: all` element, return the outermost contiguous
/// ancestor with `UserSelect::All`.
pub(crate) fn user_select_all_root(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    id: NodeId,
) -> Option<NodeId> {
    if layout.get(id).map(|c| c.style.user_select) != Some(UserSelect::All) {
        return None;
    }
    let mut root = id;
    let mut hops = 0usize;
    while hops < nodes.len() {
        let Some(parent) = nodes.get(root.0).and_then(Option::as_ref).and_then(|n| n.parent) else {
            break;
        };
        if layout.get(parent).map(|c| c.style.user_select) == Some(UserSelect::All) {
            root = parent;
            hops += 1;
        } else {
            break;
        }
    }
    Some(root)
}

fn collect_direct_text_candidates(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    parent_id: NodeId,
    out: &mut Vec<NodeId>,
) {
    let Some(Some(parent)) = nodes.get(parent_id.0) else {
        return;
    };
    for &child in &parent.children {
        let Some(Some(node)) = nodes.get(child.0) else {
            continue;
        };
        if matches!(node.kind, NodeKind::Text { .. }) {
            if is_text_node_selectable(nodes, layout, child) {
                out.push(child);
            }
        } else if layout
            .get(child)
            .is_some_and(|c| c.style.display == Display::Contents)
        {
            collect_direct_text_candidates(nodes, layout, child, out);
        }
    }
}

/// Resolve a static `TextPoint` under a hit-tested element at logical coordinates `(x, y)`.
pub(crate) fn hit_test_text_point(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    hit: Option<NodeId>,
    x: f32,
    y: f32,
) -> Option<TextPoint> {
    let hit_id = hit?;
    let mut direct = Vec::new();
    collect_direct_text_candidates(nodes, layout, hit_id, &mut direct);

    // Pass 1: exact glyph-box hit in paint order (last child wins if overlapping).
    for &tid in direct.iter().rev() {
        let Some(computed) = layout.get(tid) else {
            continue;
        };
        if computed.abs_rect.contains(x, y) {
            let content = nodes[tid.0].as_ref()?.text()?;
            let offset = text_offset_from_point(content, computed, layout.text_layouts.get(&tid), x, y);
            return Some(TextPoint { node: tid, offset });
        }
    }

    // Pass 2: clicking in the horizontal line band of a direct text child (e.g., trailing
    // space of a <p>, <span>, or <div> line).
    let mut best_band: Option<(f32, NodeId)> = None;
    for &tid in &direct {
        let Some(computed) = layout.get(tid) else {
            continue;
        };
        let r = computed.abs_rect;
        if y >= r.y - 4.0 && y <= r.y + r.height + 4.0 {
            let dx = if x < r.x {
                r.x - x
            } else if x > r.x + r.width {
                x - (r.x + r.width)
            } else {
                0.0
            };
            if best_band.is_none_or(|(best_dx, _)| dx < best_dx) {
                best_band = Some((dx, tid));
            }
        }
    }
    if let Some((_, tid)) = best_band {
        let computed = layout.get(tid)?;
        let content = nodes[tid.0].as_ref()?.text()?;
        let offset = text_offset_from_point(content, computed, layout.text_layouts.get(&tid), x, y);
        return Some(TextPoint { node: tid, offset });
    }

    // Pass 3: clicking padding inside a `user-select: all` element still selects its text.
    if let Some(all_root) = user_select_all_root(nodes, layout, hit_id) {
        let mut texts = Vec::new();
        collect_selectable_text_in_subtree(nodes, layout, all_root, &mut texts);
        if let Some(&first) = texts.first() {
            return Some(TextPoint { node: first, offset: 0 });
        }
    }

    None
}

fn intersect_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    if x1 > x0 && y1 > y0 {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

fn collect_visible_selectable_texts(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    id: NodeId,
    clip: Option<Rect>,
    out: &mut Vec<(NodeId, Rect)>,
) {
    let Some(Some(node)) = nodes.get(id.0) else {
        return;
    };
    let Some(computed) = layout.get(id) else {
        return;
    };
    if computed.style.display == Display::None || computed.style.visibility_hidden {
        return;
    }
    let visible = match clip {
        Some(c) if computed.style.display != Display::Contents => intersect_rect(c, computed.abs_rect),
        Some(c) => Some(c),
        None => Some(computed.abs_rect),
    };
    if matches!(node.kind, NodeKind::Text { .. }) {
        if let Some(vr) = visible {
            if is_text_node_selectable(nodes, layout, id) {
                out.push((id, vr));
            }
        }
        return;
    }
    if node.tag() == Some("svg") {
        return;
    }
    let clips = computed.style.display != Display::Contents
        && (matches!(computed.style.overflow_x, Overflow::Hidden | Overflow::Scroll)
            || matches!(computed.style.overflow_y, Overflow::Hidden | Overflow::Scroll));
    let next_clip = if clips {
        let Some(vr) = visible else {
            return;
        };
        Some(vr)
    } else {
        clip
    };
    for &child in &node.children {
        collect_visible_selectable_texts(nodes, layout, child, next_clip, out);
    }
}

/// Resolve a `TextPoint` at `(x, y)` while actively dragging a static text selection.
pub(crate) fn nearest_text_point_for_drag(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    scope_root: NodeId,
    anchor_node: NodeId,
    x: f32,
    y: f32,
) -> Option<TextPoint> {
    let hit = hit_test(nodes, layout, scope_root, x, y);
    if let Some(pt) = hit_test_text_point(nodes, layout, hit, x, y) {
        return Some(pt);
    }
    let mut visible = Vec::new();
    collect_visible_selectable_texts(nodes, layout, scope_root, None, &mut visible);
    if visible.is_empty() {
        return None;
    }

    // 1. Prefer any visible text node whose vertical band contains `y`.
    let mut best_same_row: Option<(f32, NodeId)> = None;
    for &(tid, vr) in &visible {
        if y >= vr.y - 4.0 && y <= vr.y + vr.height + 4.0 {
            let dx = if x < vr.x {
                vr.x - x
            } else if x > vr.x + vr.width {
                x - (vr.x + vr.width)
            } else {
                0.0
            };
            if best_same_row.is_none_or(|(best_dx, _)| dx < best_dx) {
                best_same_row = Some((dx, tid));
            }
        }
    }
    if let Some((_, tid)) = best_same_row {
        let computed = layout.get(tid)?;
        let content = nodes[tid.0].as_ref()?.text()?;
        let offset = text_offset_from_point(content, computed, layout.text_layouts.get(&tid), x, y);
        return Some(TextPoint { node: tid, offset });
    }

    // 2. Otherwise snap cleanly above/below in vertical order.
    let anchor_y = layout
        .get(anchor_node)
        .map_or(y, |c| c.abs_rect.y + c.abs_rect.height * 0.5);
    let mut best_above: Option<(f32, NodeId)> = None;
    let mut best_below: Option<(f32, NodeId)> = None;
    for &(tid, vr) in &visible {
        let bottom = vr.y + vr.height;
        if bottom <= y {
            let dist = y - bottom;
            if best_above.is_none_or(|(d, _)| dist <= d) {
                best_above = Some((dist, tid));
            }
        } else if vr.y >= y {
            let dist = vr.y - y;
            if best_below.is_none_or(|(d, _)| dist < d) {
                best_below = Some((dist, tid));
            }
        }
    }
    let chosen = if y >= anchor_y {
        best_above.map(|(_, id)| (id, true)).or_else(|| best_below.map(|(_, id)| (id, false)))
    } else {
        best_below.map(|(_, id)| (id, false)).or_else(|| best_above.map(|(_, id)| (id, true)))
    };
    let (tid, at_end) = chosen?;
    let len = nodes[tid.0].as_ref()?.text()?.len();
    Some(TextPoint {
        node: tid,
        offset: if at_end { len } else { 0 },
    })
}

/// Collect all selectable `NodeKind::Text` nodes in document order within `subtree_root`.
pub(crate) fn collect_selectable_text_in_subtree(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    subtree_root: NodeId,
    out: &mut Vec<NodeId>,
) {
    let Some(Some(node)) = nodes.get(subtree_root.0) else {
        return;
    };
    if let Some(c) = layout.get(subtree_root) {
        if c.style.display == Display::None || c.style.visibility_hidden {
            return;
        }
    }
    if matches!(node.kind, NodeKind::Text { .. }) {
        if is_text_node_selectable(nodes, layout, subtree_root) {
            out.push(subtree_root);
        }
        return;
    }
    if node.tag() == Some("svg") {
        return;
    }
    for &child in &node.children {
        collect_selectable_text_in_subtree(nodes, layout, child, out);
    }
}

/// Return `(start, end)` spanning all selectable text in `scope_root`.
pub(crate) fn all_selectable_text_range(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    scope_root: NodeId,
) -> Option<(TextPoint, TextPoint)> {
    let mut texts = Vec::new();
    collect_selectable_text_in_subtree(nodes, layout, scope_root, &mut texts);
    let first = *texts.first()?;
    let last = *texts.last()?;
    let last_len = nodes.get(last.0)?.as_ref()?.text()?.len();
    Some((
        TextPoint { node: first, offset: 0 },
        TextPoint { node: last, offset: last_len },
    ))
}

fn collect_inline_block_texts(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    container: NodeId,
    include_inline_children: bool,
    out: &mut Vec<NodeId>,
) {
    let Some(Some(node)) = nodes.get(container.0) else {
        return;
    };
    for &child in &node.children {
        let Some(Some(ch)) = nodes.get(child.0) else {
            continue;
        };
        if matches!(ch.kind, NodeKind::Text { .. }) {
            if is_text_node_selectable(nodes, layout, child) {
                out.push(child);
            }
        } else if layout
            .get(child)
            .is_some_and(|c| c.style.display == Display::Contents)
        {
            collect_inline_block_texts(nodes, layout, child, include_inline_children, out);
        } else if include_inline_children
            && !is_non_selectable_control(ch)
            && (is_inline_formatting_tag(ch.tag()) || matches!(ch.tag(), Some("span" | "code" | "a")))
        {
            collect_inline_block_texts(nodes, layout, child, true, out);
        }
    }
}

/// Compute the `(start, end)` selection range for triple-clicking static text at `point`.
pub(crate) fn triple_click_document_range(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    point: TextPoint,
) -> (TextPoint, TextPoint) {
    let Some(node) = nodes.get(point.node.0).and_then(Option::as_ref) else {
        return (point, point);
    };
    let Some(content) = node.text() else {
        return (point, point);
    };
    if content.contains('\n') {
        let (lo, hi) = line_range_at(content, point.offset);
        return (
            TextPoint { node: point.node, offset: lo },
            TextPoint { node: point.node, offset: hi },
        );
    }
    let Some(mut container) = node.parent else {
        return (
            TextPoint { node: point.node, offset: 0 },
            TextPoint { node: point.node, offset: content.len() },
        );
    };
    // Walk out of inline formatting wrappers (e.g. <strong> inside <p>) to select the full block.
    let mut hops = 0usize;
    while hops < nodes.len() {
        let Some(Some(cur)) = nodes.get(container.0) else {
            break;
        };
        if !is_inline_formatting_tag(cur.tag()) {
            break;
        }
        let Some(parent_id) = cur.parent else {
            break;
        };
        let Some(Some(parent)) = nodes.get(parent_id.0) else {
            break;
        };
        if is_semantic_text_block_tag(parent.tag()) || is_inline_formatting_tag(parent.tag()) {
            container = parent_id;
            hops += 1;
        } else {
            break;
        }
    }
    let is_semantic = nodes
        .get(container.0)
        .and_then(Option::as_ref)
        .is_some_and(|n| is_semantic_text_block_tag(n.tag()));
    let mut texts = Vec::new();
    collect_inline_block_texts(nodes, layout, container, is_semantic, &mut texts);
    if let (Some(&first), Some(&last)) = (texts.first(), texts.last()) {
        let last_len = nodes
            .get(last.0)
            .and_then(Option::as_ref)
            .and_then(NodeData::text)
            .map_or(0, str::len);
        (
            TextPoint { node: first, offset: 0 },
            TextPoint { node: last, offset: last_len },
        )
    } else {
        (
            TextPoint { node: point.node, offset: 0 },
            TextPoint { node: point.node, offset: content.len() },
        )
    }
}

fn doc_order_index(
    nodes: &[Option<NodeData>],
    root: NodeId,
    target_a: NodeId,
    target_b: NodeId,
) -> (Option<usize>, Option<usize>) {
    let mut idx_a = None;
    let mut idx_b = None;
    let mut counter = 0usize;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if id == target_a {
            idx_a = Some(counter);
        }
        if id == target_b {
            idx_b = Some(counter);
        }
        if idx_a.is_some() && idx_b.is_some() {
            break;
        }
        counter += 1;
        if let Some(Some(node)) = nodes.get(id.0) {
            for &child in node.children.iter().rev() {
                stack.push(child);
            }
        }
    }
    (idx_a, idx_b)
}

fn compare_text_points(
    nodes: &[Option<NodeData>],
    root: NodeId,
    a: TextPoint,
    b: TextPoint,
) -> Ordering {
    if a.node == b.node {
        return a.offset.cmp(&b.offset);
    }
    let (ia, ib) = doc_order_index(nodes, root, a.node, b.node);
    ia.cmp(&ib).then_with(|| a.offset.cmp(&b.offset))
}

/// Expand a static document selection during drag according to its click granularity.
pub(crate) fn expand_document_selection(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    root: NodeId,
    granularity: SelectionGranularity,
    origin_start: TextPoint,
    origin_end: TextPoint,
    current: TextPoint,
) -> DocumentSelection {
    match granularity {
        SelectionGranularity::Char => DocumentSelection {
            anchor: origin_start,
            focus: current,
        },
        SelectionGranularity::Word => {
            let content = nodes
                .get(current.node.0)
                .and_then(Option::as_ref)
                .and_then(NodeData::text)
                .unwrap_or("");
            let (lo, hi) = word_range_at(content, current.offset);
            let cur_start = TextPoint { node: current.node, offset: lo };
            let cur_end = TextPoint { node: current.node, offset: hi };
            if compare_text_points(nodes, root, cur_start, origin_start) == Ordering::Less {
                DocumentSelection {
                    anchor: origin_end,
                    focus: cur_start,
                }
            } else {
                let end = if compare_text_points(nodes, root, cur_end, origin_end) == Ordering::Greater {
                    cur_end
                } else {
                    origin_end
                };
                DocumentSelection {
                    anchor: origin_start,
                    focus: end,
                }
            }
        }
        SelectionGranularity::Line => {
            let (cur_start, cur_end) = triple_click_document_range(nodes, layout, current);
            if compare_text_points(nodes, root, cur_start, origin_start) == Ordering::Less {
                DocumentSelection {
                    anchor: origin_end,
                    focus: cur_start,
                }
            } else {
                let end = if compare_text_points(nodes, root, cur_end, origin_end) == Ordering::Greater {
                    cur_end
                } else {
                    origin_end
                };
                DocumentSelection {
                    anchor: origin_start,
                    focus: end,
                }
            }
        }
    }
}

/// Compute normalized per-node `(lo, hi)` byte ranges in document order for `sel`.
pub(crate) fn compute_selected_node_ranges(
    nodes: &[Option<NodeData>],
    layout: Option<&ComputedLayout>,
    root: NodeId,
    sel: DocumentSelection,
) -> Vec<(NodeId, (usize, usize))> {
    // Fast path: single text node selection.
    if sel.anchor.node == sel.focus.node {
        let Some(content) = nodes
            .get(sel.anchor.node.0)
            .and_then(Option::as_ref)
            .and_then(NodeData::text)
        else {
            return Vec::new();
        };
        let a = clamp_char_boundary(content, sel.anchor.offset);
        let b = clamp_char_boundary(content, sel.focus.offset);
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        if lo < hi {
            return vec![(sel.anchor.node, (lo, hi))];
        }
        return Vec::new();
    }

    let (start, end) =
        if compare_text_points(nodes, root, sel.anchor, sel.focus) != Ordering::Greater {
            (sel.anchor, sel.focus)
        } else {
            (sel.focus, sel.anchor)
        };

    let mut out = Vec::new();
    let mut inside = false;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(Some(node)) = nodes.get(id.0) else {
            continue;
        };
        if let Some(l) = layout {
            if l.get(id).is_some_and(|c| c.style.display == Display::None || c.style.visibility_hidden) {
                continue;
            }
        }
        if let Some(content) = node.text() {
            let is_start = id == start.node;
            let is_end = id == end.node;
            if is_start {
                inside = true;
            }
            if inside {
                let selectable = layout.is_none_or(|l| is_text_node_selectable(nodes, l, id));
                if selectable || is_start || is_end {
                    let lo = if is_start { clamp_char_boundary(content, start.offset) } else { 0 };
                    let hi = if is_end { clamp_char_boundary(content, end.offset) } else { content.len() };
                    if lo < hi {
                        out.push((id, (lo, hi)));
                    }
                }
            }
            if is_end {
                break;
            }
        } else if node.tag() != Some("svg") {
            for &child in node.children.iter().rev() {
                stack.push(child);
            }
        }
    }
    out
}

fn block_container_ancestor(nodes: &[Option<NodeData>], id: NodeId) -> Option<NodeId> {
    let mut curr = nodes.get(id.0)?.as_ref()?.parent?;
    let mut hops = 0usize;
    while hops < nodes.len() {
        let Some(Some(node)) = nodes.get(curr.0) else {
            break;
        };
        if !is_inline_formatting_tag(node.tag()) && node.tag() != Some("span") {
            return Some(curr);
        }
        let Some(parent) = node.parent else {
            return Some(curr);
        };
        curr = parent;
        hops += 1;
    }
    Some(curr)
}

/// Join the currently selected static text slices in document order into a clipboard string.
pub(crate) fn extract_selected_text(
    nodes: &[Option<NodeData>],
    selected_nodes: &[NodeId],
) -> Option<String> {
    let mut out = String::new();
    let mut prev_block: Option<NodeId> = None;
    for &id in selected_nodes {
        let Some(Some(node)) = nodes.get(id.0) else {
            continue;
        };
        let Some(content) = node.text() else {
            continue;
        };
        let Some((lo, hi)) = node.text_selection else {
            continue;
        };
        let lo = clamp_char_boundary(content, lo);
        let hi = clamp_char_boundary(content, hi);
        if lo >= hi {
            continue;
        }
        let block = block_container_ancestor(nodes, id);
        if !out.is_empty() && prev_block != block {
            out.push('\n');
        }
        out.push_str(&content[lo..hi]);
        prev_block = block;
    }
    (!out.is_empty()).then_some(out)
}

/// Handle primary pointer-down on an enabled text input (caret placement, Shift-extend,
/// double-click word selection, triple-click line/all selection, and drag setup).
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_input_pointer_down(
    tree: &mut AeonTree,
    click_tracker: &mut ClickTracker,
    active_drag: &mut Option<ActiveSelectionDrag>,
    shift: bool,
    fid: NodeId,
    was_focused: bool,
    placed: Option<usize>,
    x: f32,
    y: f32,
) {
    let clicks = click_tracker.record_click(Some(fid), x, y);
    let mut drag = None;
    if let Some(node) = tree.get_mut(fid) {
        let target_pos = placed.unwrap_or(node.input_value.len());
        let prev_pos = clamp_char_boundary(&node.input_value, node.caret_pos);
        let is_textarea = node.tag() == Some("textarea");
        let is_password = node.is_password();
        if shift && was_focused && clicks == 1 {
            let anchor = *node.selection_anchor.get_or_insert(prev_pos);
            node.caret_pos = target_pos;
            if anchor == target_pos {
                node.clear_selection();
            }
            drag = Some(ActiveSelectionDrag::Input {
                node: fid,
                granularity: SelectionGranularity::Char,
                origin_lo: anchor,
                origin_hi: anchor,
                start_x: x,
                start_y: y,
                moved: true,
            });
        } else {
            let (granularity, lo, hi, select_range) = match clicks {
                2 => {
                    let (lo, hi) = if is_password {
                        (0, node.input_value.len())
                    } else {
                        word_range_at(&node.input_value, target_pos)
                    };
                    (SelectionGranularity::Word, lo, hi, true)
                }
                3 => {
                    let (lo, hi) = if is_textarea {
                        line_range_at(&node.input_value, target_pos)
                    } else {
                        (0, node.input_value.len())
                    };
                    (SelectionGranularity::Line, lo, hi, true)
                }
                _ => (SelectionGranularity::Char, target_pos, target_pos, false),
            };
            if select_range && lo < hi {
                node.selection_anchor = Some(lo);
                node.caret_pos = hi;
            } else {
                node.clear_selection();
                node.caret_pos = target_pos;
            }
            drag = Some(ActiveSelectionDrag::Input {
                node: fid,
                granularity,
                origin_lo: lo,
                origin_hi: hi,
                start_x: x,
                start_y: y,
                moved: false,
            });
        }
        tree.mark_paint_dirty(fid);
    }
    *active_drag = drag;
}

/// Handle primary pointer-down on static document text (Shift-extend, `user-select: all`,
/// double-click word selection, triple-click block selection, and drag setup).
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_document_pointer_down(
    tree: &mut AeonTree,
    layout: &ComputedLayout,
    click_tracker: &mut ClickTracker,
    active_drag: &mut Option<ActiveSelectionDrag>,
    shift: bool,
    hit: Option<NodeId>,
    x: f32,
    y: f32,
) {
    let Some(point) = hit_test_text_point(&tree.nodes, layout, hit, x, y) else {
        tree.clear_document_selection();
        *active_drag = None;
        click_tracker.reset();
        return;
    };
    if let Some(all_root) = user_select_all_root(&tree.nodes, layout, point.node) {
        if let Some((start, end)) = all_selectable_text_range(&tree.nodes, layout, all_root) {
            tree.set_document_selection(
                Some(DocumentSelection { anchor: start, focus: end }),
                Some(layout),
            );
            *active_drag = None;
            click_tracker.reset();
            return;
        }
    }
    let clicks = click_tracker.record_click(Some(point.node), x, y);
    if shift && clicks == 1 {
        if let Some(existing) = tree.document_selection {
            tree.set_document_selection(
                Some(DocumentSelection {
                    anchor: existing.anchor,
                    focus: point,
                }),
                Some(layout),
            );
            *active_drag = Some(ActiveSelectionDrag::Document {
                granularity: SelectionGranularity::Char,
                origin_start: existing.anchor,
                origin_end: existing.anchor,
                start_x: x,
                start_y: y,
                moved: true,
            });
            return;
        }
    }
    match clicks {
        2 => {
            let content = tree.get(point.node).and_then(NodeData::text).unwrap_or("");
            let (lo, hi) = word_range_at(content, point.offset);
            let start = TextPoint { node: point.node, offset: lo };
            let end = TextPoint { node: point.node, offset: hi };
            tree.set_document_selection(
                Some(DocumentSelection { anchor: start, focus: end }),
                Some(layout),
            );
            *active_drag = Some(ActiveSelectionDrag::Document {
                granularity: SelectionGranularity::Word,
                origin_start: start,
                origin_end: end,
                start_x: x,
                start_y: y,
                moved: false,
            });
        }
        3 => {
            let (start, end) = triple_click_document_range(&tree.nodes, layout, point);
            tree.set_document_selection(
                Some(DocumentSelection { anchor: start, focus: end }),
                Some(layout),
            );
            *active_drag = Some(ActiveSelectionDrag::Document {
                granularity: SelectionGranularity::Line,
                origin_start: start,
                origin_end: end,
                start_x: x,
                start_y: y,
                moved: false,
            });
        }
        _ => {
            tree.clear_document_selection();
            *active_drag = Some(ActiveSelectionDrag::Document {
                granularity: SelectionGranularity::Char,
                origin_start: point,
                origin_end: point,
                start_x: x,
                start_y: y,
                moved: false,
            });
        }
    }
}

/// Update an active input or document text selection drag on pointer movement.
/// Returns `true` if the selection changed.
pub(crate) fn update_selection_drag(
    tree: &mut AeonTree,
    layout: &ComputedLayout,
    active_drag: &mut Option<ActiveSelectionDrag>,
    x: f32,
    y: f32,
) -> bool {
    let Some(mut drag) = *active_drag else {
        return false;
    };
    match &mut drag {
        ActiveSelectionDrag::Input {
            node,
            granularity,
            origin_lo,
            origin_hi,
            start_x,
            start_y,
            moved,
        } => {
            if !*moved && (x - *start_x).hypot(y - *start_y) >= DRAG_THRESHOLD_PX {
                *moved = true;
            }
            if !*moved {
                *active_drag = Some(drag);
                return false;
            }
            let nid = *node;
            let current_pos = tree.get(nid).and_then(|n| {
                if !n.is_text_input() || n.is_disabled() {
                    return None;
                }
                let computed = layout.get(nid)?;
                Some(input_caret_for_drag(
                    n,
                    computed,
                    layout.text_layouts.get(&nid),
                    x,
                    y,
                ))
            });
            let Some(current_pos) = current_pos else {
                *active_drag = None;
                return false;
            };
            let mut changed = false;
            if let Some(n) = tree.get_mut(nid) {
                let (next_anchor, next_caret) = expand_input_selection(
                    &n.input_value,
                    n.tag() == Some("textarea"),
                    n.is_password(),
                    *granularity,
                    *origin_lo,
                    *origin_hi,
                    current_pos,
                );
                if n.selection_anchor != next_anchor || n.caret_pos != next_caret {
                    n.selection_anchor = next_anchor;
                    n.caret_pos = next_caret;
                    tree.mark_paint_dirty(nid);
                    changed = true;
                }
            }
            *active_drag = Some(drag);
            changed
        }
        ActiveSelectionDrag::Document {
            granularity,
            origin_start,
            origin_end,
            start_x,
            start_y,
            moved,
        } => {
            if !*moved && (x - *start_x).hypot(y - *start_y) >= DRAG_THRESHOLD_PX {
                *moved = true;
            }
            if !*moved {
                *active_drag = Some(drag);
                return false;
            }
            let scope_root = tree
                .active_focus_trap_root_with_layout(layout)
                .unwrap_or(tree.root);
            let Some(current) = nearest_text_point_for_drag(
                &tree.nodes,
                layout,
                scope_root,
                origin_start.node,
                x,
                y,
            ) else {
                *active_drag = Some(drag);
                return false;
            };
            let sel = expand_document_selection(
                &tree.nodes,
                layout,
                tree.root,
                *granularity,
                *origin_start,
                *origin_end,
                current,
            );
            *active_drag = Some(drag);
            tree.set_document_selection(Some(sel), Some(layout))
        }
    }
}

/// Complete an active primary-button selection drag on pointer-up.
/// Resets multi-click state if the pointer moved past the drag threshold, and returns
/// `true` when the caller should suppress firing `click` (after a document drag selection).
pub(crate) fn finish_selection_drag(
    tree: &AeonTree,
    click_tracker: &mut ClickTracker,
    active_drag: &mut Option<ActiveSelectionDrag>,
) -> bool {
    let finished_drag = active_drag.take();
    let drag_moved = matches!(
        finished_drag,
        Some(
            ActiveSelectionDrag::Input { moved: true, .. }
                | ActiveSelectionDrag::Document { moved: true, .. }
        )
    );
    if drag_moved {
        click_tracker.reset();
    }
    matches!(
        finished_drag,
        Some(ActiveSelectionDrag::Document { moved: true, .. })
    ) && tree.has_document_selection()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_range_selects_words_punct_and_utf8_safely() {
        assert_eq!(word_range_at("hello world", 0), (0, 5));
        assert_eq!(word_range_at("hello world", 2), (0, 5));
        assert_eq!(word_range_at("hello world", 5), (0, 5));
        assert_eq!(word_range_at("hello world", 6), (6, 11));
        assert_eq!(word_range_at("hello world", 11), (6, 11));
        assert_eq!(word_range_at("$brandon", 0), (0, 1));
        assert_eq!(word_range_at("$brandon", 3), (1, 8));
        let utf8 = "αβγ δει";
        let (lo, hi) = word_range_at(utf8, 2);
        assert_eq!(&utf8[lo..hi], "αβγ");
    }

    #[test]
    fn line_range_selects_single_logical_line() {
        let s = "first line\nsecond line\nthird";
        let (a, b) = line_range_at(s, 3);
        assert_eq!(&s[a..b], "first line");
        let (c, d) = line_range_at(s, 14);
        assert_eq!(&s[c..d], "second line");
        let (e, f) = line_range_at(s, s.len());
        assert_eq!(&s[e..f], "third");
    }

    #[test]
    fn click_tracker_counts_single_double_triple_and_resets() {
        let mut tracker = ClickTracker::default();
        let t0 = Instant::now();
        let n = Some(NodeId(4));
        assert_eq!(tracker.record_click_at(t0, n, 10.0, 20.0), 1);
        assert_eq!(tracker.record_click_at(t0 + Duration::from_millis(120), n, 12.0, 21.0), 2);
        assert_eq!(tracker.record_click_at(t0 + Duration::from_millis(240), n, 11.0, 20.0), 3);
        // Fourth click cycles back to 1.
        assert_eq!(tracker.record_click_at(t0 + Duration::from_millis(320), n, 11.0, 20.0), 1);
        // Expired timeout resets to 1.
        assert_eq!(tracker.record_click_at(t0 + Duration::from_millis(900), n, 11.0, 20.0), 1);
        // Large pointer jump resets to 1.
        assert_eq!(tracker.record_click_at(t0 + Duration::from_millis(950), n, 50.0, 20.0), 1);
    }
}
