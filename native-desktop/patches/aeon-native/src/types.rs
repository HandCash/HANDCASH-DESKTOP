//! Shared scene-tree and layout data types locked across `tree`, `theme`, `layout`, `paint`, and `runtime`.

use crate::style::Style;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// Stable arena index for a node in [`crate::tree::AeonTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct NodeId(pub usize);

/// Kind of node in the Blitz-free scene tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    /// Root document container.
    Root,
    /// Structural/interactive element (e.g. `div`, `button`, `span`, `input`, `textarea`).
    Element { tag: String },
    /// Text leaf node.
    Text { content: String },
    /// Empty placeholder used by Dioxus for list diffing and conditionals.
    Placeholder,
}

/// Native scroll state stored directly on scrollable nodes (zero JS `eval` needed).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScrollState {
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub content_width: f32,
    pub content_height: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
}

impl ScrollState {
    pub fn max_scroll_x(&self) -> f32 {
        (self.content_width - self.viewport_width).max(0.0)
    }

    pub fn max_scroll_y(&self) -> f32 {
        (self.content_height - self.viewport_height).max(0.0)
    }

    pub fn clamp(&mut self) {
        self.scroll_x = self.scroll_x.clamp(0.0, self.max_scroll_x());
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y());
    }

    pub fn to_aeon_metrics(&self) -> aeon_core::ScrollMetrics {
        aeon_core::ScrollMetrics {
            scroll_top: self.scroll_y as f64,
            scroll_left: self.scroll_x as f64,
            scroll_height: self.content_height as f64,
            scroll_width: self.content_width as f64,
            client_height: self.viewport_height as f64,
            client_width: self.viewport_width as f64,
        }
    }
}

/// Transient IME text. It is painted separately and is never a committed form value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImePreedit {
    pub text: String,
    pub cursor: Option<(usize, usize)>,
}

/// A UTF-8 byte boundary inside a specific static `NodeKind::Text` node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextPoint {
    pub node: NodeId,
    pub offset: usize,
}

/// Active static document text selection spanning from `anchor` to `focus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocumentSelection {
    pub anchor: TextPoint,
    pub focus: TextPoint,
}

/// Single node in the arena scene tree.
/// How the currently focused element received focus, used to drive `:focus-visible`
/// and native keyboard focus-ring painting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FocusModality {
    /// Focus moved via keyboard navigation (`Tab` / `Shift+Tab`) or programmatic focus.
    #[default]
    Keyboard,
    /// Focus moved via pointer press (mouse/touch click).
    Pointer,
}

#[derive(Debug, Clone)]
pub struct NodeData {
    pub id: NodeId,
    #[cfg(feature = "dioxus")]
    pub dioxus_id: Option<dioxus_core::ElementId>,
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    /// Plain string attributes (`data-aeon-scope`, `data-aeon-part`, `data-aeon-state`, `role`, `id`, etc.).
    pub attrs: HashMap<String, String>,
    /// Optional typed Rust [`Style`] attached directly via [`crate::style::StyleAttr`].
    pub typed_style: Option<Style>,
    /// Validated, immutable pixels; encoded sources never enter the painter.
    pub image: Option<crate::media::ImageAttr>,
    /// Registered Dioxus event listener names (e.g. `click`, `keydown`, `input`, `wheel`).
    pub listeners: HashSet<String>,
    /// Native scroll offset & content bounds for `Overflow::Scroll` containers.
    pub scroll: ScrollState,
    /// Native text input value, caret byte offset, and optional selection anchor for `input`/`textarea` elements.
    pub input_value: String,
    pub caret_pos: usize,
    pub selection_anchor: Option<usize>,
    /// Normalized `(start, end)` UTF-8 byte selection range for static `NodeKind::Text` nodes.
    pub text_selection: Option<(usize, usize)>,
    pub preedit: Option<ImePreedit>,
    /// Live interaction flags updated by the native runtime.
    pub hovered: bool,
    pub active: bool,
    pub focused: bool,
    /// Whether `:focus-visible` matches (keyboard/programmatic focus, or pointer focus on text inputs).
    pub focus_visible: bool,
}

impl NodeData {
    pub fn new(id: NodeId, kind: NodeKind) -> Self {
        Self {
            id,
            #[cfg(feature = "dioxus")]
            dioxus_id: None,
            kind,
            parent: None,
            children: Vec::new(),
            attrs: HashMap::new(),
            typed_style: None,
            image: None,
            listeners: HashSet::new(),
            scroll: ScrollState::default(),
            input_value: String::new(),
            caret_pos: 0,
            selection_anchor: None,
            text_selection: None,
            preedit: None,
            hovered: false,
            active: false,
            focused: false,
            focus_visible: false,
        }
    }

    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str)
    }

    pub fn tag(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Element { tag } => Some(tag.as_str()),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Text { content } => Some(content.as_str()),
            _ => None,
        }
    }

    pub fn is_text_input(&self) -> bool {
        self.tag() == Some("textarea") || (self.tag() == Some("input")
            && !self.attr("type").is_some_and(|kind| matches!(kind.to_ascii_lowercase().as_str(),
                "radio" | "checkbox" | "button" | "submit" | "reset" | "hidden" | "file" | "image")))
    }

    /// Password values remain unchanged for form events, but never reach the
    /// shaping/paint path. Changing type to text explicitly reveals the value.
    pub fn input_display_value(&self) -> Cow<'_, str> {
        let value: Cow<'_, str> = if let Some(preedit) = &self.preedit {
            let pos = self.input_caret_boundary();
            Cow::Owned(format!("{}{}{}", &self.input_value[..pos], preedit.text, &self.input_value[pos..]))
        } else {
            Cow::Borrowed(&self.input_value)
        };
        if self.is_password() {
            Cow::Owned("•".repeat(value.chars().count()))
        } else {
            value
        }
    }

    pub fn is_password(&self) -> bool {
        self.tag() == Some("input")
            && self.attr("type").is_some_and(|kind| kind.eq_ignore_ascii_case("password"))
    }

    /// Derive the soft-keyboard / IME input-type hint from `inputmode`, tag (`textarea`), and `type`.
    pub fn input_type_hint(&self) -> crate::input::InputTypeHint {
        use crate::input::InputTypeHint;
        if self.is_password() {
            return InputTypeHint::Password;
        }
        if let Some(mode) = self.attr("inputmode") {
            match mode.trim().to_ascii_lowercase().as_str() {
                "decimal" => return InputTypeHint::Decimal,
                "numeric" => return InputTypeHint::Number,
                "email" => return InputTypeHint::Email,
                "url" => return InputTypeHint::Uri,
                "tel" => return InputTypeHint::Tel,
                "search" => return InputTypeHint::Search,
                _ => {}
            }
        }
        if self.tag() == Some("textarea") {
            return InputTypeHint::Multiline;
        }
        if let Some(kind) = self.attr("type") {
            match kind.trim().to_ascii_lowercase().as_str() {
                "number" => return InputTypeHint::Number,
                "email" => return InputTypeHint::Email,
                "url" => return InputTypeHint::Uri,
                "tel" => return InputTypeHint::Tel,
                "search" => return InputTypeHint::Search,
                _ => {}
            }
        }
        InputTypeHint::Text
    }

    /// Map the source UTF-8 caret into the displayed mask's UTF-8 byte index.
    pub fn input_display_caret(&self) -> usize {
        let pos = self.input_caret_boundary();
        let (extra_bytes, extra_chars) = self.preedit.as_ref().map_or((0, 0), |preedit| {
            let mut cursor = preedit.cursor.map_or(0, |(start, _)| start).min(preedit.text.len());
            while !preedit.text.is_char_boundary(cursor) { cursor -= 1; }
            (cursor, preedit.text[..cursor].chars().count())
        });
        if self.is_password() {
            (self.input_value[..pos].chars().count() + extra_chars) * '•'.len_utf8()
        } else {
            pos + extra_bytes
        }
    }

    fn input_caret_boundary(&self) -> usize {
        let mut pos = self.caret_pos.min(self.input_value.len());
        while !self.input_value.is_char_boundary(pos) { pos -= 1; }
        pos
    }

    /// Normalized `(start, end)` byte range of the active text selection, if non-empty.
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let raw_anchor = self.selection_anchor?;
        let mut anchor = raw_anchor.min(self.input_value.len());
        while !self.input_value.is_char_boundary(anchor) { anchor -= 1; }
        let caret = self.input_caret_boundary();
        if anchor == caret {
            None
        } else if anchor < caret {
            Some((anchor, caret))
        } else {
            Some((caret, anchor))
        }
    }

    /// Returns the currently selected UTF-8 slice, if any.
    pub fn selected_text(&self) -> Option<&str> {
        let (lo, hi) = self.selection_range()?;
        Some(&self.input_value[lo..hi])
    }

    /// Clear any active text selection without moving the caret.
    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    /// Select the entire `input_value` (no-op on empty inputs).
    pub fn select_all(&mut self) {
        if self.input_value.is_empty() {
            self.selection_anchor = None;
            self.caret_pos = 0;
        } else {
            self.selection_anchor = Some(0);
            self.caret_pos = self.input_value.len();
        }
    }

    /// Delete the active selection, moving the caret to the selection start.
    /// Returns `true` if a non-empty selection was removed.
    pub fn delete_selection(&mut self) -> bool {
        let Some((lo, hi)) = self.selection_range() else {
            self.selection_anchor = None;
            return false;
        };
        self.input_value.drain(lo..hi);
        self.caret_pos = lo;
        self.selection_anchor = None;
        true
    }

    pub fn is_read_only(&self) -> bool {
        self.attrs.contains_key("readonly")
    }

    pub fn is_drag_region(&self) -> bool {
        self.attrs.contains_key("data-aeon-drag-region")
    }

    pub fn is_disabled(&self) -> bool {
        self.attrs.contains_key("disabled")
            || self.attrs.contains_key("data-disabled")
            || self.attr("aria-disabled") == Some("true")
    }

    pub fn is_focusable(&self) -> bool {
        if self.is_disabled()
            || self.attrs.contains_key("hidden")
            || self.attrs.contains_key("inert")
            || (self.tag() == Some("input")
                && self.attr("type").is_some_and(|kind| kind.eq_ignore_ascii_case("hidden")))
        {
            return false;
        }
        if self.is_text_input() || matches!(self.tag(), Some("input" | "button" | "select"))
            || (self.tag() == Some("a") && self.attr("href").is_some())
        {
            return true;
        }
        self.attr("tabindex")
            .and_then(|v| v.parse::<i32>().ok())
            .is_some_and(|idx| idx >= 0)
    }
}

/// Axis-aligned rectangle in logical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };

    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    pub fn is_empty(&self) -> bool {
        !(self.width > 0.0 && self.height > 0.0 && self.x.is_finite() && self.y.is_finite() && self.width.is_finite() && self.height.is_finite())
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }

    pub fn intersects(&self, other: Rect) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        self.x < other.x + other.width
            && self.x + self.width > other.x
            && self.y < other.y + other.height
            && self.y + self.height > other.y
    }

    pub fn union(self, other: Rect) -> Rect {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.width).max(other.x + other.width);
        let y1 = (self.y + self.height).max(other.y + other.height);
        Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }

    pub fn intersect(self, other: Rect) -> Option<Rect> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.width).min(other.x + other.width);
        let y1 = (self.y + self.height).min(other.y + other.height);
        if x1 > x0 && y1 > y0 {
            Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
        } else {
            None
        }
    }

    pub fn expand(self, margin: f32) -> Rect {
        if self.is_empty() || !margin.is_finite() || margin <= 0.0 {
            return self;
        }
        Rect::new(
            self.x - margin,
            self.y - margin,
            self.width + margin * 2.0,
            self.height + margin * 2.0,
        )
    }
}

/// Resolved style + computed geometry for a single node after layout.
#[derive(Debug, Clone)]
pub struct ComputedNode {
    /// Local rect relative to parent's content box.
    pub local_rect: Rect,
    /// Absolute rect in viewport coordinates (accounting for ancestor scroll offsets and sticky clamping).
    pub abs_rect: Rect,
    /// Resolved style used for layout and painting.
    pub style: Style,
    /// Content size inside this node (used for scroll clamping and scrollbar sizing).
    pub content_width: f32,
    pub content_height: f32,
    /// Current sticky displacement `(dx, dy)` applied to `abs_rect` (undone/recomputed on wheel scroll).
    pub sticky_offset: (f32, f32),
}

/// Derived carousel metrics for a constrained `TextOverflowMode::Carousel` text node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextCarouselMetrics {
    /// Inner viewport width constraining the text slot.
    pub viewport_width: f32,
    /// Full single-line shaped text width.
    pub text_width: f32,
    /// Seamless loop gap between copy 1 and copy 2 (defaults to `32.0` px / `2rem`).
    pub gap_px: f32,
    /// Full loop duration in milliseconds (defaults to `9000.0` ms).
    pub duration_ms: f32,
    /// Derived `aeon_core::TextOverflowState` (`Fits | Carousel | Paused`).
    pub state: aeon_core::TextOverflowState,
}

/// Full output of a layout pass, consumed by [`crate::paint::VelloPainter`] and hit-testing.
#[derive(Default)]
pub struct ComputedLayout {
    pub nodes: HashMap<NodeId, ComputedNode>,
    pub text_layouts: HashMap<NodeId, parley::Layout<[u8; 4]>>,
    pub text_carousels: HashMap<NodeId, TextCarouselMetrics>,
    pub carousel_offsets: HashMap<NodeId, f32>,
    pub viewport_width: f32,
    pub viewport_height: f32,
}

impl ComputedLayout {
    pub fn get(&self, id: NodeId) -> Option<&ComputedNode> {
        self.nodes.get(&id)
    }

    /// Translate an already laid-out scroll subtree without CSS, shaping or Taffy.
    /// Only viewport coordinates change; local boxes, text and scroll bounds remain valid.
    /// `Position::Fixed` descendants are viewport-anchored and skipped; `Position::Sticky`
    /// descendants are re-clamped against their scroll container.
    pub(crate) fn translate_scroll(
        &mut self,
        nodes: &[Option<NodeData>],
        scroller: NodeId,
        dx: f32,
        dy: f32,
    ) {
        fn walk(layout: &mut ComputedLayout, nodes: &[Option<NodeData>], id: NodeId, dx: f32, dy: f32) {
            let Some(node) = nodes.get(id.0).and_then(Option::as_ref) else { return };
            if let Some(computed) = layout.nodes.get_mut(&id) {
                if computed.style.position == crate::style::Position::Fixed {
                    return;
                }
                computed.abs_rect.x += dx;
                computed.abs_rect.y += dy;
            }
            for &child in &node.children {
                walk(layout, nodes, child, dx, dy);
            }
        }
        if let Some(node) = nodes.get(scroller.0).and_then(Option::as_ref) {
            for &child in &node.children {
                walk(self, nodes, child, dx, dy);
            }
        }
        self.apply_sticky_offsets(nodes);
    }

    /// Apply (or recompute) CSS `position: sticky` clamping for all sticky nodes in the layout.
    pub(crate) fn apply_sticky_offsets(&mut self, nodes: &[Option<NodeData>]) {
        use crate::style::{Length, Overflow, Position};

        fn shift_subtree(
            layout: &mut ComputedLayout,
            nodes: &[Option<NodeData>],
            id: NodeId,
            dx: f32,
            dy: f32,
        ) {
            if dx.abs() <= f32::EPSILON && dy.abs() <= f32::EPSILON {
                return;
            }
            let Some(node) = nodes.get(id.0).and_then(Option::as_ref) else { return };
            if let Some(computed) = layout.nodes.get_mut(&id) {
                if computed.style.position == Position::Fixed {
                    return;
                }
                computed.abs_rect.x += dx;
                computed.abs_rect.y += dy;
            }
            for &child in &node.children {
                shift_subtree(layout, nodes, child, dx, dy);
            }
        }

        // Collect sticky nodes in document order so nested sticky boxes resolve top-down.
        let mut sticky_ids = Vec::new();
        for slot in nodes.iter().flatten() {
            if let Some(c) = self.nodes.get(&slot.id) {
                if c.style.position == Position::Sticky && c.style.display != crate::style::Display::None {
                    sticky_ids.push(slot.id);
                }
            }
        }
        if sticky_ids.is_empty() {
            return;
        }

        // First undo prior sticky offsets so containing-block bounds are unsticky.
        for &id in &sticky_ids {
            if let Some((ox, oy)) = self.nodes.get(&id).map(|c| c.sticky_offset) {
                if ox.abs() > f32::EPSILON || oy.abs() > f32::EPSILON {
                    if let Some(c) = self.nodes.get_mut(&id) {
                        c.sticky_offset = (0.0, 0.0);
                    }
                    shift_subtree(self, nodes, id, -ox, -oy);
                }
            }
        }

        for id in sticky_ids {
            let Some(node) = nodes.get(id.0).and_then(Option::as_ref) else { continue };
            let Some(parent_id) = node.parent else { continue };
            let Some(computed) = self.nodes.get(&id).cloned() else { continue };
            let style = &computed.style;
            let has_v_inset = !matches!(style.inset_top, Length::Auto) || !matches!(style.inset_bottom, Length::Auto);
            let has_h_inset = !matches!(style.inset_left, Length::Auto) || !matches!(style.inset_right, Length::Auto);
            if !has_v_inset && !has_h_inset {
                continue;
            }

            // Find nearest scrollable ancestor (stopping at Fixed boundary).
            let mut cur = node.parent;
            let mut scroller_id = None;
            while let Some(anc_id) = cur {
                if let Some(anc_c) = self.nodes.get(&anc_id) {
                    if (has_v_inset && anc_c.style.overflow_y == Overflow::Scroll)
                        || (has_h_inset && anc_c.style.overflow_x == Overflow::Scroll)
                    {
                        scroller_id = Some(anc_id);
                        break;
                    }
                    if anc_c.style.position == Position::Fixed {
                        break;
                    }
                }
                cur = nodes.get(anc_id.0).and_then(Option::as_ref).and_then(|n| n.parent);
            }
            let Some(scroller_id) = scroller_id else { continue };
            let Some(scroller_node) = nodes.get(scroller_id.0).and_then(Option::as_ref) else { continue };
            let Some(scroller_c) = self.nodes.get(&scroller_id) else { continue };
            let Some(parent_c) = self.nodes.get(&parent_id) else { continue };

            let s_rect = scroller_c.abs_rect;
            let s_border = scroller_c.style.border_edges();
            let p_border = parent_c.style.border_edges();
            let (cb_left, cb_top, cb_right, cb_bottom) = if parent_id == scroller_id {
                let origin_x = s_rect.x - scroller_node.scroll.scroll_x;
                let origin_y = s_rect.y - scroller_node.scroll.scroll_y;
                (
                    origin_x + scroller_c.style.padding.left + s_border.left,
                    origin_y + scroller_c.style.padding.top + s_border.top,
                    origin_x + scroller_c.content_width - scroller_c.style.padding.right - s_border.right,
                    origin_y + scroller_c.content_height - scroller_c.style.padding.bottom - s_border.bottom,
                )
            } else {
                (
                    parent_c.abs_rect.x + parent_c.style.padding.left + p_border.left,
                    parent_c.abs_rect.y + parent_c.style.padding.top + p_border.top,
                    parent_c.abs_rect.x + parent_c.abs_rect.width - parent_c.style.padding.right - p_border.right,
                    parent_c.abs_rect.y + parent_c.abs_rect.height - parent_c.style.padding.bottom - p_border.bottom,
                )
            };

            let resolve_len = |l: Length, basis: f32| l.resolve(basis);

            let mut dy = 0.0_f32;
            if scroller_c.style.overflow_y == Overflow::Scroll {
                let unsticky_y = computed.abs_rect.y;
                let h = computed.abs_rect.height;
                if let Some(top_px) = resolve_len(style.inset_top, s_rect.height) {
                    let min_y = s_rect.y + s_border.top + top_px;
                    if unsticky_y < min_y {
                        let max_y = (cb_bottom - h).max(unsticky_y);
                        dy = min_y.min(max_y) - unsticky_y;
                    }
                } else if let Some(bot_px) = resolve_len(style.inset_bottom, s_rect.height) {
                    let max_y = s_rect.y + s_rect.height - s_border.bottom - bot_px - h;
                    if unsticky_y > max_y {
                        let min_y = cb_top.min(unsticky_y);
                        dy = max_y.max(min_y) - unsticky_y;
                    }
                }
            }

            let mut dx = 0.0_f32;
            if scroller_c.style.overflow_x == Overflow::Scroll {
                let unsticky_x = computed.abs_rect.x;
                let w = computed.abs_rect.width;
                if let Some(left_px) = resolve_len(style.inset_left, s_rect.width) {
                    let min_x = s_rect.x + s_border.left + left_px;
                    if unsticky_x < min_x {
                        let max_x = (cb_right - w).max(unsticky_x);
                        dx = min_x.min(max_x) - unsticky_x;
                    }
                } else if let Some(right_px) = resolve_len(style.inset_right, s_rect.width) {
                    let max_x = s_rect.x + s_rect.width - s_border.right - right_px - w;
                    if unsticky_x > max_x {
                        let min_x = cb_left.min(unsticky_x);
                        dx = max_x.max(min_x) - unsticky_x;
                    }
                }
            }

            if dx.abs() > f32::EPSILON || dy.abs() > f32::EPSILON {
                if let Some(c) = self.nodes.get_mut(&id) {
                    c.sticky_offset = (dx, dy);
                }
                shift_subtree(self, nodes, id, dx, dy);
            }
        }
    }
}
