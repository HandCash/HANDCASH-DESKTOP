//! Taffy 0.9 + Parley 0.6 layout engine, scroll container metrics, and hit-testing.

use crate::style::{
    AlignItems, Color, Display, FlexDirection, FlexWrap, JustifyContent, Length, Overflow,
    Position, Style, ThemeTokens,
};
use crate::types::{ComputedLayout, ComputedNode, NodeData, NodeId, NodeKind, Rect};
use parley::style::{
    FontFamily, FontStack, FontWeight as ParleyWeight, GenericFamily, LineHeight, OverflowWrap,
    StyleProperty, WordBreakStrength,
};
use parley::{Alignment, AlignmentOptions, FontContext, LayoutContext};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use taffy::prelude as t;

struct TaffyNodeCache {
    taffy_id: t::NodeId,
    taffy_style: t::Style,
    children: Vec<t::NodeId>,
    is_leaf: bool,
    measure_hash: u64,
}

/// Native layout engine combining Taffy 0.9 flexbox/block layout with Parley 0.6 text shaping.
pub struct LayoutEngine {
    css: crate::css::Stylesheets,
    text_cache: TextCache,
    taffy: t::TaffyTree<NodeId>,
    taffy_nodes: HashMap<NodeId, TaffyNodeCache>,
    taffy_root: Option<NodeId>,
    last_viewport: (f32, f32),
    out_text_hashes: HashMap<NodeId, u64>,
    /// Input capabilities and motion preference used by author media queries.
    pub css_environment: crate::css::Environment,
    font_cx: FontContext,
    layout_cx: LayoutContext<[u8; 4]>,
    synced_font_generation: u64,
    synced_font_count: usize,
    scale_factor: f32,
}

impl Default for LayoutEngine {
    fn default() -> Self {
        Self::new()
    }
}

static REGISTERED_FONTS: std::sync::RwLock<Vec<Arc<Vec<u8>>>> = std::sync::RwLock::new(Vec::new());
static REGISTERED_FONT_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Register bundled static TrueType/OpenType font bytes for all existing and future `LayoutEngine`s.
///
/// Safe on Android/iOS where `fontconfig` is absent; newly registered fonts are synced
/// automatically before the next layout pass.
pub fn register_font_bytes(bytes: &'static [u8]) {
    register_font_data(bytes.to_vec());
}

/// Register bundled owned TrueType/OpenType font bytes (e.g. loaded from APK assets or
/// iOS app bundles) for all existing and future `LayoutEngine`s without `fontconfig`.
pub fn register_font_data(bytes: impl Into<Vec<u8>>) {
    let data = Arc::new(bytes.into());
    if data.is_empty() {
        return;
    }
    if let Ok(mut list) = REGISTERED_FONTS.write() {
        if !list.iter().any(|existing| existing.as_slice() == data.as_slice()) {
            list.push(data);
            REGISTERED_FONT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }
}

impl LayoutEngine {
    pub fn new() -> Self {
        let mut engine = Self {
            css: crate::css::Stylesheets::default(),
            text_cache: TextCache::new(),
            taffy: t::TaffyTree::new(),
            taffy_nodes: HashMap::new(),
            taffy_root: None,
            last_viewport: (0.0, 0.0),
            out_text_hashes: HashMap::new(),
            css_environment: crate::css::Environment::default(),
            font_cx: FontContext::new(),
            layout_cx: LayoutContext::new(),
            synced_font_generation: 0,
            synced_font_count: 0,
            scale_factor: 1.0,
        };
        engine.sync_registered_fonts();
        engine
    }

    /// Sync any bundled fonts added via [`register_font_bytes`] or [`register_font_data`]
    /// into this engine's `FontContext`. Returns `true` if new fonts were loaded.
    pub fn sync_registered_fonts(&mut self) -> bool {
        let gen = REGISTERED_FONT_GENERATION.load(std::sync::atomic::Ordering::Acquire);
        if gen == self.synced_font_generation && self.synced_font_count > 0 {
            return false;
        }
        let mut added = false;
        if let Ok(list) = REGISTERED_FONTS.read() {
            if self.synced_font_count < list.len() {
                for data in &list[self.synced_font_count..] {
                    self.font_cx
                        .collection
                        .register_fonts(parley::fontique::Blob::new(data.clone()), None);
                    added = true;
                }
                self.synced_font_count = list.len();
            }
        }
        self.synced_font_generation = gen;
        if added {
            self.text_cache.entries.clear();
        }
        added
    }

    /// Returns how the built-in Aeon UI default stylesheet is combined with author `<style>` rules.
    pub fn default_stylesheet(&self) -> crate::css::DefaultStylesheet {
        self.css.default_stylesheet()
    }

    /// Configure whether the built-in Aeon UI default stylesheet is prepended before author `<style>` rules.
    pub fn set_default_stylesheet(&mut self, mode: crate::css::DefaultStylesheet) {
        self.css.set_default_stylesheet(mode);
    }

    /// Update the physical HiDPI scale factor used for text metric quantization.
    ///
    /// At 1.0x, Parley quantizes line metrics to whole logical pixels; at fractional
    /// scales (e.g. 1.25x, 1.5x), unquantized logical metrics are preserved so the
    /// crisp text painter can snap baselines directly onto exact physical device pixels.
    /// Returns `true` when cached text layouts were invalidated and relayout is needed.
    pub fn set_scale_factor(&mut self, scale_factor: f32) -> bool {
        if !scale_factor.is_finite() || scale_factor <= 0.0 {
            return false;
        }
        let sf = scale_factor.max(0.25);
        self.scale_factor = sf;
        let want_quantize = (sf - 1.0).abs() <= 0.001;
        if self.text_cache.quantize != want_quantize {
            self.text_cache.quantize = want_quantize;
            self.text_cache.entries.clear();
            self.out_text_hashes.clear();
            self.taffy_root = None;
            return true;
        }
        false
    }

    /// Compute layout for the scene tree rooted at `root` within `(viewport_width, viewport_height)`.
    pub fn compute(
        &mut self,
        nodes: &[Option<NodeData>],
        root: NodeId,
        viewport_width: f32,
        viewport_height: f32,
        tokens: &ThemeTokens,
    ) -> ComputedLayout {
        let mut computed = ComputedLayout::default();
        self.compute_into(nodes, root, viewport_width, viewport_height, tokens, &mut computed);
        computed
    }

    /// Incrementally compute layout into an existing [`ComputedLayout`], reusing unchanged
    /// Taffy subtrees, computed styles, and shaped Parley text layouts in place.
    pub fn compute_into(
        &mut self,
        nodes: &[Option<NodeData>],
        root: NodeId,
        viewport_width: f32,
        viewport_height: f32,
        tokens: &ThemeTokens,
        out: &mut ComputedLayout,
    ) {
        for pass in 0..2 {
            let needs_second_pass = self.compute_pass_into(
                nodes,
                root,
                viewport_width,
                viewport_height,
                tokens,
                out,
                pass == 0,
            );
            if !needs_second_pass {
                break;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_pass_into(
        &mut self,
        nodes: &[Option<NodeData>],
        root: NodeId,
        viewport_width: f32,
        viewport_height: f32,
        tokens: &ThemeTokens,
        out: &mut ComputedLayout,
        allow_container_requery: bool,
    ) -> bool {
        let fonts_updated = self.sync_registered_fonts();
        let (resolved_styles, changed_styles, full_rebuild) = self.css.resolve_incremental(
            nodes,
            root,
            tokens,
            crate::css::Environment {
                width: viewport_width,
                height: viewport_height,
                ..self.css_environment
            },
        );
        let full_rebuild = full_rebuild || fonts_updated;

        out.viewport_width = viewport_width;
        out.viewport_height = viewport_height;
        let has_text_layout = |id: &NodeId| {
            nodes
                .get(id.0)
                .and_then(Option::as_ref)
                .is_some_and(|n| n.text().is_some() || n.is_text_input())
        };
        out.nodes.retain(|id, _| nodes.get(id.0).is_some_and(Option::is_some));
        out.text_layouts.retain(|id, _| has_text_layout(id));
        out.text_carousels.retain(|id, _| has_text_layout(id));
        out.carousel_offsets.retain(|id, _| has_text_layout(id));
        self.out_text_hashes.retain(|id, _| has_text_layout(id));
        self.text_cache.entries.retain(|id, _| has_text_layout(id));

        let mut taffy_dirty = full_rebuild
            || (viewport_width - self.last_viewport.0).abs() > f32::EPSILON
            || (viewport_height - self.last_viewport.1).abs() > f32::EPSILON;
        if full_rebuild || self.taffy_root != Some(root) {
            self.taffy.clear();
            self.taffy_nodes.clear();
            self.taffy_root = Some(root);
            taffy_dirty = true;
        } else if self
            .taffy_nodes
            .keys()
            .any(|id| !nodes.get(id.0).is_some_and(Option::is_some))
        {
            // Rebuild the Taffy arena cleanly when nodes are unmounted instead of
            // calling `taffy.remove` in arbitrary HashMap order (which can panic
            // in taffy 0.9.2 with `invalid SlotMap key used` at taffy_tree.rs:626).
            self.taffy.clear();
            self.taffy_nodes.clear();
            taffy_dirty = true;
        }

        let mut fixed_taffy = Vec::new();
        let viewport_basis = (Some(viewport_width.max(0.0)), Some(viewport_height.max(0.0)));
        let Some(root_taffy) = sync_taffy_subtree(
            nodes,
            root,
            resolved_styles,
            changed_styles,
            full_rebuild,
            viewport_basis,
            viewport_basis,
            &mut self.taffy,
            &mut self.taffy_nodes,
            &mut fixed_taffy,
            &mut taffy_dirty,
            true,
            FlexDirection::Row,
        ) else {
            out.nodes.clear();
            out.text_layouts.clear();
            out.text_carousels.clear();
            out.carousel_offsets.clear();
            return false;
        };
        self.last_viewport = (viewport_width, viewport_height);

        if taffy_dirty {
            let available = t::Size {
                width: t::AvailableSpace::Definite(viewport_width.max(0.0)),
                height: t::AvailableSpace::Definite(viewport_height.max(0.0)),
            };

            let text_cache = &mut self.text_cache;
            let font_cx = &mut self.font_cx;
            let layout_cx = &mut self.layout_cx;
            let default_style = Style::default();
            let saw_min_content = std::cell::Cell::new(false);

            let mut measure = |known_dimensions: t::Size<Option<f32>>,
                               available_space: t::Size<t::AvailableSpace>,
                               _taffy_node: t::NodeId,
                               node_context: Option<&mut NodeId>,
                               _style: &t::Style| {
                let Some(&mut node_id) = node_context else {
                    return t::Size::ZERO;
                };
                let Some(Some(node)) = nodes.get(node_id.0) else {
                    return t::Size::ZERO;
                };
                if let Some(image) = &node.image {
                    let width = image.pixels.width() as f32;
                    let height = image.pixels.height() as f32;
                    return match (known_dimensions.width, known_dimensions.height) {
                        (Some(w), Some(h)) => t::Size {
                            width: w,
                            height: h,
                        },
                        (Some(w), None) => t::Size {
                            width: w,
                            height: w * height / width,
                        },
                        (None, Some(h)) => t::Size {
                            width: h * width / height,
                            height: h,
                        },
                        (None, None) => t::Size { width, height },
                    };
                }
                let Some(text) = node.text() else {
                    return t::Size {
                        width: known_dimensions.width.unwrap_or(0.0),
                        height: known_dimensions.height.unwrap_or(0.0),
                    };
                };
                let style = resolved_styles
                    .get(&node_id)
                    .map(Rc::as_ref)
                    .unwrap_or(&default_style);
                let is_min_content = known_dimensions.width.is_none()
                    && matches!(available_space.width, t::AvailableSpace::MinContent);
                if is_min_content {
                    saw_min_content.set(true);
                }
                let max_advance = match known_dimensions.width {
                    Some(w) => Some(w.max(0.0)),
                    None => match available_space.width {
                        t::AvailableSpace::Definite(w) => Some(w.max(0.0)),
                        t::AvailableSpace::MinContent => Some(0.0),
                        t::AvailableSpace::MaxContent => None,
                    },
                };
                // CSS `overflow-wrap: break-word` breaks words only on definite lines,
                // never during min-content intrinsic sizing (unlike `anywhere`).
                let min_content_style;
                let measure_style = if is_min_content
                    && style.overflow_wrap_break_word
                    && !style.overflow_wrap_anywhere
                {
                    min_content_style = Style {
                        overflow_wrap_break_word: false,
                        ..style.clone()
                    };
                    &min_content_style
                } else {
                    style
                };
                let text_layout = text_cache.shape_ref(
                    node_id,
                    font_cx,
                    layout_cx,
                    text,
                    measure_style,
                    tokens.text,
                    max_advance,
                );
                t::Size {
                    width: known_dimensions
                        .width
                        .unwrap_or_else(|| text_layout.width().ceil()),
                    height: known_dimensions
                        .height
                        .unwrap_or_else(|| text_layout.height().ceil()),
                }
            };

            let _ = self
                .taffy
                .compute_layout_with_measure(root_taffy, available, &mut measure);

            // Taffy 0.9's `Cache::get` can reuse a `MinContent` measurement's height when
            // an auto-height container clamps to its own `MinContent` width (e.g. a flex
            // column, `flex: 1` column, block, or flex row holding `word-break: break-all`
            // or wrapping text). Walk post-order from leaves to root so nested poisoned
            // containers are corrected together in a single re-layout pass.
            if saw_min_content.get() {
                let poisoned = find_min_content_height_poisoned_containers(
                    nodes,
                    root,
                    &self.taffy,
                    &self.taffy_nodes,
                    resolved_styles,
                );
                if !poisoned.is_empty() {
                    for &(tid, _, pinned_height) in &poisoned {
                        if let Ok(mut pinned) = self.taffy.style(tid).cloned() {
                            pinned.size.height = t::Dimension::length(pinned_height);
                            let _ = self.taffy.set_style(tid, pinned);
                        }
                    }
                    let _ = self
                        .taffy
                        .compute_layout_with_measure(root_taffy, available, &mut measure);
                    for (tid, orig_style, _) in poisoned {
                        let _ = self.taffy.set_style(tid, orig_style);
                    }
                }
            }
        }

        collect_computed_into(
            nodes,
            root,
            0.0,
            0.0,
            &self.taffy,
            &self.taffy_nodes,
            resolved_styles,
            changed_styles,
            full_rebuild,
            taffy_dirty,
            tokens.text,
            &mut self.font_cx,
            &mut self.layout_cx,
            &mut self.text_cache,
            &mut self.out_text_hashes,
            out,
        );
        if allow_container_requery && self.css.has_container_queries() {
            let mut measured: HashMap<NodeId, (f32, f32)> = HashMap::new();
            for (&id, c) in &out.nodes {
                if c.style.container_type != crate::style::ContainerType::Normal {
                    measured.insert(id, (c.local_rect.width, c.local_rect.height));
                }
            }
            if !measured.is_empty() && self.css.set_container_sizes(measured) {
                return true;
            }
        }
        out.apply_sticky_offsets(nodes);
        clamp_floating_surfaces(nodes, out, viewport_width, viewport_height);
        false
    }
}

fn collect_in_flow_children(
    nodes: &[Option<NodeData>],
    children: &[NodeId],
    resolved_styles: &HashMap<NodeId, Rc<Style>>,
    out: &mut Vec<NodeId>,
) {
    for &cid in children {
        let Some(c_style) = resolved_styles.get(&cid) else {
            continue;
        };
        if c_style.display == Display::None
            || matches!(c_style.position, Position::Absolute | Position::Fixed)
        {
            continue;
        }
        if c_style.display == Display::Contents {
            if let Some(Some(c_node)) = nodes.get(cid.0) {
                collect_in_flow_children(nodes, &c_node.children, resolved_styles, out);
            }
            continue;
        }
        out.push(cid);
    }
}

/// Detect auto-height containers (`display: block`, `flex-direction: column|row`)
/// whose Taffy 0.9 computed height was poisoned by `Cache::get` reusing a `MinContent`
/// measurement's height when the container's final width clamped to its `MinContent` width.
///
/// Walks post-order (children before parents) so nested poisoned containers are
/// corrected together in a single re-layout pass.
fn find_min_content_height_poisoned_containers(
    nodes: &[Option<NodeData>],
    root: NodeId,
    taffy: &t::TaffyTree<NodeId>,
    taffy_nodes: &HashMap<NodeId, TaffyNodeCache>,
    resolved_styles: &HashMap<NodeId, Rc<Style>>,
) -> Vec<(t::NodeId, t::Style, f32)> {
    let mut effective_heights: HashMap<NodeId, f32> = HashMap::new();
    let mut poisoned: Vec<(t::NodeId, t::Style, f32)> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn walk(
        nodes: &[Option<NodeData>],
        id: NodeId,
        taffy: &t::TaffyTree<NodeId>,
        taffy_nodes: &HashMap<NodeId, TaffyNodeCache>,
        resolved_styles: &HashMap<NodeId, Rc<Style>>,
        effective_heights: &mut HashMap<NodeId, f32>,
        poisoned: &mut Vec<(t::NodeId, t::Style, f32)>,
    ) {
        let Some(Some(node)) = nodes.get(id.0) else {
            return;
        };
        let Some(style) = resolved_styles.get(&id) else {
            return;
        };
        if style.display == Display::None || node.tag() == Some("svg") {
            return;
        }
        for &cid in &node.children {
            walk(
                nodes,
                cid,
                taffy,
                taffy_nodes,
                resolved_styles,
                effective_heights,
                poisoned,
            );
        }
        if style.display == Display::Contents {
            return;
        }
        let Some(entry) = taffy_nodes.get(&id) else {
            return;
        };
        let Ok(tl) = taffy.layout(entry.taffy_id) else {
            return;
        };
        let raw_h = tl.size.height;
        effective_heights.insert(id, raw_h);

        if tl.size.width <= 0.0
            || raw_h <= 0.0
            || style.height != Length::Auto
            || style.aspect_ratio.is_some()
            || matches!(style.position, Position::Absolute | Position::Fixed)
        {
            return;
        }

        let is_vertical = style.display == Display::Block
            || (style.display == Display::Flex
                && matches!(
                    style.flex_direction,
                    FlexDirection::Column | FlexDirection::ColumnReverse
                ));
        let is_nowrap_row = style.display == Display::Flex
            && matches!(
                style.flex_direction,
                FlexDirection::Row | FlexDirection::RowReverse
            )
            && style.flex_wrap == FlexWrap::NoWrap;
        if !is_vertical && !is_nowrap_row {
            return;
        }

        // Only skip flex-grow when the parent is a vertical flex container (where
        // flex-grow intentionally expands height, not width).
        if let Some(pid) = node.parent {
            if let Some(p_style) = resolved_styles.get(&pid) {
                let parent_vertical_flex = p_style.display == Display::Flex
                    && matches!(
                        p_style.flex_direction,
                        FlexDirection::Column | FlexDirection::ColumnReverse
                    );
                if parent_vertical_flex && style.flex_grow > 0.0 {
                    return;
                }
                if p_style.display == Display::Grid
                    && p_style
                        .grid
                        .as_ref()
                        .is_some_and(|g| !g.template_rows.is_empty())
                {
                    return;
                }
            }
        }

        let mut flow_children = Vec::new();
        collect_in_flow_children(nodes, &node.children, resolved_styles, &mut flow_children);
        if flow_children.is_empty() {
            return;
        }

        let border = style.border_edges();
        let mut target_height = if is_vertical {
            if style.display == Display::Flex
                && style.flex_direction == FlexDirection::ColumnReverse
            {
                let mut sum = 0.0_f32;
                let mut count = 0usize;
                for &cid in &flow_children {
                    let Some(c_style) = resolved_styles.get(&cid) else {
                        continue;
                    };
                    let Some(c_entry) = taffy_nodes.get(&cid) else {
                        continue;
                    };
                    let Ok(c_tl) = taffy.layout(c_entry.taffy_id) else {
                        continue;
                    };
                    let eff_h = effective_heights.get(&cid).copied().unwrap_or(c_tl.size.height);
                    sum += c_style.margin.top + eff_h + c_style.margin.bottom;
                    count += 1;
                }
                if count == 0 {
                    return;
                }
                border.top
                    + style.padding.top
                    + sum
                    + style.gap_y * (count.saturating_sub(1) as f32)
                    + style.padding.bottom
                    + border.bottom
            } else {
                let mut cum_shrink = 0.0_f32;
                let mut max_bottom = 0.0_f32;
                let mut found = false;
                for &cid in &flow_children {
                    let Some(c_style) = resolved_styles.get(&cid) else {
                        continue;
                    };
                    let Some(c_entry) = taffy_nodes.get(&cid) else {
                        continue;
                    };
                    let Ok(c_tl) = taffy.layout(c_entry.taffy_id) else {
                        continue;
                    };
                    let eff_h = effective_heights.get(&cid).copied().unwrap_or(c_tl.size.height);
                    let adj_y = (c_tl.location.y - cum_shrink).max(0.0);
                    max_bottom = max_bottom.max(adj_y + eff_h + c_style.margin.bottom);
                    cum_shrink += (c_tl.size.height - eff_h).max(0.0);
                    found = true;
                }
                if !found {
                    return;
                }
                max_bottom + style.padding.bottom + border.bottom
            }
        } else {
            let mut max_child_h = 0.0_f32;
            let mut found = false;
            for &cid in &flow_children {
                let Some(c_style) = resolved_styles.get(&cid) else {
                    continue;
                };
                let Some(c_entry) = taffy_nodes.get(&cid) else {
                    continue;
                };
                let Ok(c_tl) = taffy.layout(c_entry.taffy_id) else {
                    continue;
                };
                let eff_h = effective_heights.get(&cid).copied().unwrap_or(c_tl.size.height);
                max_child_h = max_child_h.max(c_style.margin.top + eff_h + c_style.margin.bottom);
                found = true;
            }
            if !found {
                return;
            }
            border.top + style.padding.top + max_child_h + style.padding.bottom + border.bottom
        };

        if let Length::Px(mh) = style.min_height {
            target_height = target_height.max(mh);
        } else if style.min_height != Length::Auto {
            return;
        }

        if raw_h <= target_height + 1.0 {
            return;
        }

        if let Some(pid) = node.parent {
            if let Some(p_style) = resolved_styles.get(&pid) {
                let stretched_in_row = p_style.display == Display::Flex
                    && matches!(
                        p_style.flex_direction,
                        FlexDirection::Row | FlexDirection::RowReverse
                    )
                    && (style.align_self == Some(AlignItems::Stretch)
                        || (style.align_self.is_none()
                            && p_style.align_items == AlignItems::Stretch));
                if stretched_in_row {
                    if p_style.height != Length::Auto {
                        return;
                    }
                    if let Some(Some(p_node)) = nodes.get(pid.0) {
                        let mut siblings = Vec::new();
                        collect_in_flow_children(nodes, &p_node.children, resolved_styles, &mut siblings);
                        let max_sibling_h = siblings
                            .into_iter()
                            .filter(|&sib| sib != id)
                            .filter_map(|sib| {
                                effective_heights.get(&sib).copied().or_else(|| {
                                    taffy_nodes
                                        .get(&sib)
                                        .and_then(|e| taffy.layout(e.taffy_id).ok())
                                        .map(|l| l.size.height)
                                })
                            })
                            .fold(0.0_f32, f32::max);
                        target_height = target_height.max(max_sibling_h);
                        if raw_h <= target_height + 1.0 {
                            return;
                        }
                    }
                }
            }
        }

        let Ok(orig_style) = taffy.style(entry.taffy_id).cloned() else {
            return;
        };
        let pinned_height = if orig_style.box_sizing == t::BoxSizing::ContentBox {
            (target_height
                - border.top
                - border.bottom
                - style.padding.top
                - style.padding.bottom)
                .max(0.0)
        } else {
            target_height
        };
        effective_heights.insert(id, target_height);
        poisoned.push((entry.taffy_id, orig_style, pinned_height));
    }

    walk(
        nodes,
        root,
        taffy,
        taffy_nodes,
        resolved_styles,
        &mut effective_heights,
        &mut poisoned,
    );
    poisoned
}

/// Clamp open floating surfaces (`popover`/`menu`/`select`/`tooltip` content or
/// `data-aeon-floating="true"`) within viewport bounds, flipping vertically above
/// their anchor parent when overflowing the bottom edge.
fn clamp_floating_surfaces(
    nodes: &[Option<NodeData>],
    out: &mut ComputedLayout,
    viewport_width: f32,
    viewport_height: f32,
) {
    if viewport_width <= 0.0 || viewport_height <= 0.0 {
        return;
    }
    let margin = 8.0_f32;
    let floating: Vec<NodeId> = out
        .nodes
        .iter()
        .filter_map(|(&id, c)| {
            if !matches!(c.style.position, Position::Absolute | Position::Fixed)
                || c.style.display == Display::None
            {
                return None;
            }
            let node = nodes.get(id.0)?.as_ref()?;
            let is_floating_part = node.attr("data-aeon-part") == Some("content")
                && matches!(
                    node.attr("data-aeon-scope"),
                    Some("popover" | "menu" | "select" | "tooltip")
                )
                && node.attr("data-aeon-state") != Some("closed");
            let is_explicit = node.attr("data-aeon-floating") == Some("true");
            (is_floating_part || is_explicit).then_some(id)
        })
        .collect();

    for id in floating {
        let Some(c) = out.nodes.get(&id).cloned() else {
            continue;
        };
        let r = c.abs_rect;
        if r.width <= 0.0 || r.height <= 0.0 {
            continue;
        }
        let mut target_x = r.x;
        let mut target_y = r.y;

        // Flip vertically above the anchor parent when overflowing the bottom edge.
        if target_y + r.height > viewport_height - margin {
            let anchor_y = nodes
                .get(id.0)
                .and_then(Option::as_ref)
                .and_then(|n| n.parent)
                .and_then(|pid| out.nodes.get(&pid))
                .map(|p| p.abs_rect.y);
            if let Some(ay) = anchor_y {
                let flipped_y = ay - r.height - 6.0;
                if flipped_y >= margin {
                    target_y = flipped_y;
                }
            }
        }

        let max_y = (viewport_height - margin - r.height).max(margin);
        target_y = target_y.clamp(margin, max_y);
        let max_x = (viewport_width - margin - r.width).max(margin);
        target_x = target_x.clamp(margin, max_x);

        let dx = target_x - r.x;
        let dy = target_y - r.y;
        if dx.abs() > 0.25 || dy.abs() > 0.25 {
            shift_computed_subtree(nodes, out, id, dx, dy);
        }
    }
}

fn shift_computed_subtree(
    nodes: &[Option<NodeData>],
    out: &mut ComputedLayout,
    id: NodeId,
    dx: f32,
    dy: f32,
) {
    if let Some(c) = out.nodes.get_mut(&id) {
        c.abs_rect.x += dx;
        c.abs_rect.y += dy;
    }
    if let Some(Some(n)) = nodes.get(id.0) {
        for &child in &n.children {
            shift_computed_subtree(nodes, out, child, dx, dy);
        }
    }
}

/// Hit-test `(x, y)` in viewport coordinates, respecting `Display::None`,
/// ancestor clip bounds (`Overflow::Hidden` / `Overflow::Scroll`), and `z_index` / paint order.
pub fn hit_test(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    root: NodeId,
    x: f32,
    y: f32,
) -> Option<NodeId> {
    let mut best: Option<NodeId> = None;
    let mut fixed = Vec::new();
    hit_test_walk(
        nodes,
        layout,
        root,
        x,
        y,
        None,
        &mut best,
        Some(&mut fixed),
    );
    if !fixed.is_empty() {
        fixed.sort_by_key(|child| layout.get(*child).map_or(0, |c| c.style.z_index));
        for fid in fixed {
            hit_test_walk(nodes, layout, fid, x, y, None, &mut best, None);
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn hit_test_walk(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    id: NodeId,
    x: f32,
    y: f32,
    clip: Option<Rect>,
    best: &mut Option<NodeId>,
    mut fixed_nodes: Option<&mut Vec<NodeId>>,
) {
    let Some(Some(node)) = nodes.get(id.0) else {
        return;
    };
    let Some(computed) = layout.get(id) else {
        return;
    };
    if computed.style.display == Display::None {
        return;
    }
    if computed.style.position == Position::Fixed {
        if let Some(list) = fixed_nodes.as_deref_mut() {
            list.push(id);
            return;
        }
    }

    let visible_rect = match clip {
        Some(c) => intersect_rect(c, computed.abs_rect),
        None => Some(computed.abs_rect),
    };

    // Text, Placeholder, and Display::Contents nodes do not receive direct pointer hits.
    let is_contents = computed.style.display == Display::Contents;
    if !is_contents
        && !computed.style.pointer_events_none
        && !computed.style.visibility_hidden
        && !matches!(node.kind, NodeKind::Text { .. } | NodeKind::Placeholder)
    {
        if let Some(vr) = visible_rect {
            if vr.contains(x, y) {
                *best = Some(id);
            }
        }
    }

    // SVG child elements are painted vector geometry, not HTML hit-test boxes.
    // Never descend into SVG internals so reused NodeIds cannot steal pointer hits.
    if node.tag() == Some("svg") {
        return;
    }

    let clips_children = !is_contents
        && (matches!(
            computed.style.overflow_x,
            Overflow::Hidden | Overflow::Scroll
        ) || matches!(
            computed.style.overflow_y,
            Overflow::Hidden | Overflow::Scroll
        ));

    let child_clip = if clips_children {
        let Some(vr) = visible_rect else {
            return;
        };
        if !vr.contains(x, y) {
            return;
        }
        Some(vr)
    } else {
        clip
    };

    // Match paint order: descendants paint over their parent, and sibling
    // subtrees are ordered by z-index. Do not compare a child's z to its parent.
    let needs_z_sort = node.children.len() > 1
        && node
            .children
            .iter()
            .any(|child| layout.get(*child).is_some_and(|c| c.style.z_index != 0));
    if !needs_z_sort {
        for &child in &node.children {
            hit_test_walk(nodes, layout, child, x, y, child_clip, best, fixed_nodes.as_deref_mut());
        }
    } else {
        let mut children = node.children.clone();
        children.sort_by_key(|child| layout.get(*child).map_or(0, |c| c.style.z_index));
        for child in children {
            hit_test_walk(nodes, layout, child, x, y, child_clip, best, fixed_nodes.as_deref_mut());
        }
    }
}

fn intersect_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
}

fn leaf_measure_hash(node: &NodeData, style: &Style) -> u64 {
    if let Some(text) = node.text() {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        1u8.hash(&mut h);
        text.hash(&mut h);
        style.font_size.to_bits().hash(&mut h);
        style.font_weight.as_f32().to_bits().hash(&mut h);
        style.line_height.to_bits().hash(&mut h);
        style.line_height_px.map(f32::to_bits).hash(&mut h);
        style.font_family.hash(&mut h);
        style.monospace.hash(&mut h);
        style.italic.hash(&mut h);
        style.all_small_caps.hash(&mut h);
        style.tabular_nums.hash(&mut h);
        style.letter_spacing.to_bits().hash(&mut h);
        std::mem::discriminant(&style.text_transform).hash(&mut h);
        style.white_space_nowrap.hash(&mut h);
        style.overflow_wrap_anywhere.hash(&mut h);
        style.overflow_wrap_break_word.hash(&mut h);
        style.word_break_all.hash(&mut h);
        style.text_overflow_ellipsis.hash(&mut h);
        return h.finish().max(1);
    }
    if let Some(image) = &node.image {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        2u8.hash(&mut h);
        image.pixels.width().hash(&mut h);
        image.pixels.height().hash(&mut h);
        return h.finish().max(1);
    }
    0
}

fn remove_taffy_subtree(
    nodes: &[Option<NodeData>],
    id: NodeId,
    taffy: &mut t::TaffyTree<NodeId>,
    taffy_nodes: &mut HashMap<NodeId, TaffyNodeCache>,
) {
    if let Some(Some(n)) = nodes.get(id.0) {
        for &c in &n.children {
            remove_taffy_subtree(nodes, c, taffy, taffy_nodes);
        }
    }
    if let Some(cache) = taffy_nodes.remove(&id) {
        let _ = taffy.set_children(cache.taffy_id, &[]);
        let _ = taffy.remove(cache.taffy_id);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_taffy_child(
    nodes: &[Option<NodeData>],
    child: NodeId,
    styles: &HashMap<NodeId, Rc<Style>>,
    changed_styles: &HashSet<NodeId>,
    full_rebuild: bool,
    parent_basis: (Option<f32>, Option<f32>),
    viewport_basis: (Option<f32>, Option<f32>),
    taffy: &mut t::TaffyTree<NodeId>,
    taffy_nodes: &mut HashMap<NodeId, TaffyNodeCache>,
    fixed_taffy: &mut Vec<t::NodeId>,
    taffy_dirty: &mut bool,
    is_root: bool,
    parent_flex_dir: FlexDirection,
    out: &mut Vec<t::NodeId>,
) {
    let child_is_contents = styles
        .get(&child)
        .is_some_and(|s| s.display == Display::Contents);
    if child_is_contents {
        if let Some(cache) = taffy_nodes.remove(&child) {
            let _ = taffy.set_children(cache.taffy_id, &[]);
            let _ = taffy.remove(cache.taffy_id);
            *taffy_dirty = true;
        }
        if let Some(Some(cn)) = nodes.get(child.0) {
            for &gc in &cn.children {
                collect_taffy_child(
                    nodes,
                    gc,
                    styles,
                    changed_styles,
                    full_rebuild,
                    parent_basis,
                    viewport_basis,
                    taffy,
                    taffy_nodes,
                    fixed_taffy,
                    taffy_dirty,
                    is_root,
                    parent_flex_dir,
                    out,
                );
            }
        }
        return;
    }
    let child_is_fixed = styles
        .get(&child)
        .is_some_and(|s| s.position == Position::Fixed && s.display != Display::None);
    let child_basis = if child_is_fixed { viewport_basis } else { parent_basis };
    if let Some(cid) = sync_taffy_subtree(
        nodes,
        child,
        styles,
        changed_styles,
        full_rebuild,
        child_basis,
        viewport_basis,
        taffy,
        taffy_nodes,
        fixed_taffy,
        taffy_dirty,
        false,
        parent_flex_dir,
    ) {
        if child_is_fixed && !is_root {
            fixed_taffy.push(cid);
        } else {
            out.push(cid);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_taffy_subtree(
    nodes: &[Option<NodeData>],
    id: NodeId,
    styles: &HashMap<NodeId, Rc<Style>>,
    changed_styles: &HashSet<NodeId>,
    full_rebuild: bool,
    parent_basis: (Option<f32>, Option<f32>),
    viewport_basis: (Option<f32>, Option<f32>),
    taffy: &mut t::TaffyTree<NodeId>,
    taffy_nodes: &mut HashMap<NodeId, TaffyNodeCache>,
    fixed_taffy: &mut Vec<t::NodeId>,
    taffy_dirty: &mut bool,
    is_root: bool,
    parent_flex_dir: FlexDirection,
) -> Option<t::NodeId> {
    let node = nodes.get(id.0)?.as_ref()?;
    let default_style = Style::default();
    let style = styles.get(&id).map(Rc::as_ref).unwrap_or(&default_style);

    let child_basis = if is_root {
        viewport_basis
    } else {
        let border = style.border_edges();
        let resolve_inner = |len: Length, basis: Option<f32>, pad_bdr: f32| -> Option<f32> {
            let outer = match len {
                Length::Auto => return None,
                Length::Px(px) => px,
                Length::Percent(p) => p * basis? / 100.0,
                Length::Calc { percent, px } => percent * basis? / 100.0 + px,
            };
            Some(if style.content_box { outer } else { (outer - pad_bdr).max(0.0) })
        };
        (
            resolve_inner(style.width, parent_basis.0, style.padding.left + style.padding.right + border.left + border.right),
            resolve_inner(style.height, parent_basis.1, style.padding.top + style.padding.bottom + border.top + border.bottom),
        )
    };

    // Hidden subtrees have no layout boxes. In particular, stylesheet text must
    // never reach Parley during the computed-layout walk after Taffy hides it.
    let is_leaf = style.display == Display::None
        || node.tag() == Some("svg")
        || matches!(node.kind, NodeKind::Text { .. } | NodeKind::Placeholder)
        || node.children.is_empty();
    let measure_hash = if is_leaf { leaf_measure_hash(node, style) } else { 0 };

    let mut child_ids = Vec::new();
    if !is_leaf {
        child_ids.reserve(node.children.len());
        let needs_order_sort = node.children.len() > 1
            && node
                .children
                .iter()
                .any(|cid| styles.get(cid).is_some_and(|s| s.order != 0));
        if !needs_order_sort {
            for &child in &node.children {
                collect_taffy_child(
                    nodes,
                    child,
                    styles,
                    changed_styles,
                    full_rebuild,
                    child_basis,
                    viewport_basis,
                    taffy,
                    taffy_nodes,
                    fixed_taffy,
                    taffy_dirty,
                    is_root,
                    style.flex_direction,
                    &mut child_ids,
                );
            }
        } else {
            let mut ordered = node.children.clone();
            ordered.sort_by_key(|cid| styles.get(cid).map_or(0, |s| s.order));
            for &child in &ordered {
                collect_taffy_child(
                    nodes,
                    child,
                    styles,
                    changed_styles,
                    full_rebuild,
                    child_basis,
                    viewport_basis,
                    taffy,
                    taffy_nodes,
                    fixed_taffy,
                    taffy_dirty,
                    is_root,
                    style.flex_direction,
                    &mut child_ids,
                );
            }
        }
    }
    if is_root && !fixed_taffy.is_empty() {
        child_ids.extend_from_slice(fixed_taffy);
    }

    if let Some(cache) = taffy_nodes.get_mut(&id) {
        let tid = cache.taffy_id;
        if full_rebuild || changed_styles.contains(&id) || style_has_calc_dim(style) {
            let new_taffy_style = to_taffy_style(style, parent_basis, parent_flex_dir);
            if new_taffy_style != cache.taffy_style {
                let _ = taffy.set_style(tid, new_taffy_style.clone());
                cache.taffy_style = new_taffy_style;
                *taffy_dirty = true;
            }
        }
        if is_leaf {
            let had_children = !cache.is_leaf;
            if had_children {
                let _ = taffy.set_children(tid, &[]);
                cache.children.clear();
                cache.is_leaf = true;
                *taffy_dirty = true;
            }
            if measure_hash != cache.measure_hash {
                let _ = taffy.mark_dirty(tid);
                cache.measure_hash = measure_hash;
                *taffy_dirty = true;
            }
            // Purge detached descendants from Taffy so revealing a Display::None
            // subtree rebuilds fresh Taffy nodes from current styles with clean caches,
            // and reused NodeIds inside <svg> never keep stale Taffy nodes.
            if !node.children.is_empty()
                && (had_children
                    || (node.tag() == Some("svg")
                        && node.children.iter().any(|c| taffy_nodes.contains_key(c))))
            {
                for &c in &node.children {
                    remove_taffy_subtree(nodes, c, taffy, taffy_nodes);
                }
            }
        } else {
            if cache.is_leaf
                || child_ids != cache.children
                || child_ids.iter().any(|&cid| taffy.parent(cid) != Some(tid))
            {
                let _ = taffy.set_children(tid, &child_ids);
                cache.children = child_ids;
                cache.is_leaf = false;
                *taffy_dirty = true;
            }
            cache.measure_hash = 0;
        }
        Some(tid)
    } else {
        *taffy_dirty = true;
        let taffy_style = to_taffy_style(style, parent_basis, parent_flex_dir);
        let tid = taffy.new_leaf_with_context(taffy_style.clone(), id).ok()?;
        if !is_leaf && !child_ids.is_empty() {
            // Use set_children instead of new_with_children so any existing
            // child Taffy node is detached from its previous parent first.
            let _ = taffy.set_children(tid, &child_ids);
        }
        taffy_nodes.insert(
            id,
            TaffyNodeCache {
                taffy_id: tid,
                taffy_style,
                children: child_ids,
                is_leaf,
                measure_hash,
            },
        );
        Some(tid)
    }
}

fn clear_hidden_subtree(
    nodes: &[Option<NodeData>],
    id: NodeId,
    remove_node: bool,
    out: &mut ComputedLayout,
    out_text_hashes: &mut HashMap<NodeId, u64>,
) {
    if remove_node {
        out.nodes.remove(&id);
    }
    out.text_layouts.remove(&id);
    out_text_hashes.remove(&id);
    if let Some(Some(n)) = nodes.get(id.0) {
        for &c in &n.children {
            clear_hidden_subtree(nodes, c, true, out, out_text_hashes);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_computed_into(
    nodes: &[Option<NodeData>],
    id: NodeId,
    origin_x: f32,
    origin_y: f32,
    taffy: &t::TaffyTree<NodeId>,
    taffy_nodes: &HashMap<NodeId, TaffyNodeCache>,
    styles: &HashMap<NodeId, Rc<Style>>,
    changed_styles: &HashSet<NodeId>,
    full_rebuild: bool,
    taffy_dirty: bool,
    default_text_color: Color,
    font_cx: &mut FontContext,
    layout_cx: &mut LayoutContext<[u8; 4]>,
    text_cache: &mut TextCache,
    out_text_hashes: &mut HashMap<NodeId, u64>,
    out: &mut ComputedLayout,
) -> Option<Rect> {
    let node = nodes.get(id.0)?.as_ref()?;
    let default_style = Style::default();
    let style = styles.get(&id).map(Rc::as_ref).unwrap_or(&default_style);

    if style.display == Display::Contents {
        let mut max_right = 0.0_f32;
        let mut max_bottom = 0.0_f32;
        for &child in &node.children {
            if let Some(child_local) = collect_computed_into(
                nodes,
                child,
                origin_x,
                origin_y,
                taffy,
                taffy_nodes,
                styles,
                changed_styles,
                full_rebuild,
                taffy_dirty,
                default_text_color,
                font_cx,
                layout_cx,
                text_cache,
                out_text_hashes,
                out,
            ) {
                max_right = max_right.max(child_local.x + child_local.width);
                max_bottom = max_bottom.max(child_local.y + child_local.height);
            }
        }
        let rect = Rect::new(0.0, 0.0, 0.0, 0.0);
        out.nodes.insert(
            id,
            ComputedNode {
                local_rect: rect,
                abs_rect: Rect::new(origin_x, origin_y, 0.0, 0.0),
                style: style.clone(),
                content_width: max_right,
                content_height: max_bottom,
                sticky_offset: (0.0, 0.0),
            },
        );
        return Some(Rect::new(0.0, 0.0, max_right, max_bottom));
    }

    let taffy_id = taffy_nodes.get(&id)?.taffy_id;
    let tl = taffy.layout(taffy_id).ok()?;

    let mut local_rect = Rect::new(tl.location.x, tl.location.y, tl.size.width, tl.size.height);
    if let Length::Calc { px, .. } = style.inset_top {
        local_rect.y += px;
        if !matches!(style.inset_bottom, Length::Auto) && matches!(style.height, Length::Auto) {
            local_rect.height = (local_rect.height - px).max(0.0);
        }
    } else if let Length::Calc { px, .. } = style.inset_bottom {
        local_rect.y -= px;
    }
    if let Length::Calc { px, .. } = style.inset_bottom {
        if !matches!(style.inset_top, Length::Auto) && matches!(style.height, Length::Auto) {
            local_rect.height = (local_rect.height - px).max(0.0);
        }
    }
    if let Length::Calc { px, .. } = style.inset_left {
        local_rect.x += px;
        if !matches!(style.inset_right, Length::Auto) && matches!(style.width, Length::Auto) {
            local_rect.width = (local_rect.width - px).max(0.0);
        }
    } else if let Length::Calc { px, .. } = style.inset_right {
        local_rect.x -= px;
    }
    if let Length::Calc { px, .. } = style.inset_right {
        if !matches!(style.inset_left, Length::Auto) && matches!(style.width, Length::Auto) {
            local_rect.width = (local_rect.width - px).max(0.0);
        }
    }
    let is_fixed = style.position == Position::Fixed;
    let mut abs_rect = if is_fixed {
        local_rect
    } else {
        Rect::new(
            origin_x + local_rect.x,
            origin_y + local_rect.y,
            local_rect.width,
            local_rect.height,
        )
    };

    let child_origin_x = abs_rect.x - node.scroll.scroll_x;
    let child_origin_y = abs_rect.y - node.scroll.scroll_y;

    let mut max_child_right = local_rect.width;
    let mut max_child_bottom = local_rect.height;

    if style.display == Display::None || node.tag() == Some("svg") {
        clear_hidden_subtree(nodes, id, false, out, out_text_hashes);
    } else {
        for &child in &node.children {
            if let Some(child_local) = collect_computed_into(
                nodes,
                child,
                child_origin_x,
                child_origin_y,
                taffy,
                taffy_nodes,
                styles,
                changed_styles,
                full_rebuild,
                taffy_dirty,
                default_text_color,
                font_cx,
                layout_cx,
                text_cache,
                out_text_hashes,
                out,
            ) {
                max_child_right =
                    max_child_right.max(child_local.x + child_local.width + style.padding.right);
                max_child_bottom =
                    max_child_bottom.max(child_local.y + child_local.height + style.padding.bottom);
            }
        }

        if let Some(text) = node.text() {
            let text_may_have_changed = full_rebuild
                || taffy_dirty
                || changed_styles.contains(&id)
                || node.parent.is_some_and(|p| changed_styles.contains(&p))
                || !out.text_layouts.contains_key(&id);
            if text_may_have_changed {
                let mut max_advance = if local_rect.width > 0.0 {
                    Some(local_rect.width)
                } else {
                    None
                };
                let mut block_parent_inner_w: Option<f32> = None;
                let mut ellipsis_override = false;
                if let Some(parent) = node.parent.and_then(|p| styles.get(&p)) {
                    if let Some(parent_layout) = node
                        .parent
                        .and_then(|p| taffy_nodes.get(&p))
                        .and_then(|p| taffy.layout(p.taffy_id).ok())
                    {
                        let border = parent.border_edges();
                        let inner_w = (parent_layout.size.width
                            - parent.padding.left
                            - parent.padding.right
                            - border.left
                            - border.right)
                            .max(0.0);
                        // Taffy 0.9 can leave a text leaf's cached layout at its MinContent
                        // width/height inside a `display: block` container after flex/grid
                        // intrinsic sizing (e.g. during resize). Use the block parent's real
                        // content width so wrapping matches the parent box.
                        if parent.display == Display::Block
                            && inner_w > 0.0
                            && local_rect.width + 0.5 < inner_w
                        {
                            max_advance = Some(inner_w);
                            block_parent_inner_w = Some(inner_w);
                        }
                        if parent.text_overflow_ellipsis
                            && parent.white_space_nowrap
                            && parent.overflow_x != Overflow::Visible
                        {
                            max_advance = Some(inner_w);
                            ellipsis_override = true;
                        }
                    }
                }
                let typo = TypographyKey::from_style_with_ellipsis(style, default_text_color, ellipsis_override);
                let text_hash = typo.full_hash(text, max_advance);
                if !(out.text_layouts.contains_key(&id) && out_text_hashes.get(&id) == Some(&text_hash)) {
                    let shaped = if ellipsis_override && !style.text_overflow_ellipsis {
                        let mut text_style = style.clone();
                        text_style.text_overflow_ellipsis = true;
                        text_cache.shape(id, font_cx, layout_cx, text, &text_style, default_text_color, max_advance)
                    } else {
                        text_cache.shape(id, font_cx, layout_cx, text, style, default_text_color, max_advance)
                    };
                    if let Some(inner_w) = block_parent_inner_w {
                        local_rect.width = inner_w;
                        local_rect.height = shaped.height().ceil();
                        abs_rect.width = local_rect.width;
                        abs_rect.height = local_rect.height;
                    }
                    out.text_layouts.insert(id, shaped);
                    out_text_hashes.insert(id, text_hash);
                } else if let Some(inner_w) = block_parent_inner_w {
                    local_rect.width = inner_w;
                    if let Some(shaped) = out.text_layouts.get(&id) {
                        local_rect.height = shaped.height().ceil();
                    }
                    abs_rect.width = local_rect.width;
                    abs_rect.height = local_rect.height;
                }
            }
        } else if node.is_text_input() {
            let border = style.border_edges();
            let inner_w = (local_rect.width
                - style.padding.left
                - style.padding.right
                - border.left
                - border.right)
            .max(0.0);
            let max_advance = if inner_w > 0.0 { Some(inner_w) } else { None };
            if !node.input_value.is_empty() || node.preedit.is_some() {
                let display_val = node.input_display_value();
                let typo = TypographyKey::from_style(style, default_text_color);
                let text_hash = typo.full_hash(&display_val, max_advance);
                if !(out.text_layouts.contains_key(&id) && out_text_hashes.get(&id) == Some(&text_hash)) {
                    let shaped = text_cache.shape(
                        id,
                        font_cx,
                        layout_cx,
                        &display_val,
                        style,
                        default_text_color,
                        max_advance,
                    );
                    out.text_layouts.insert(id, shaped);
                    out_text_hashes.insert(id, text_hash);
                }
            } else if let Some(placeholder) = node.attr("placeholder") {
                let base_c = style.text_color.unwrap_or(default_text_color);
                let ph_color = base_c.with_alpha(128);
                let mut typo = TypographyKey::from_style(style, default_text_color);
                typo.text_color = ph_color;
                let text_hash = typo.full_hash(placeholder, max_advance);
                if !(out.text_layouts.contains_key(&id) && out_text_hashes.get(&id) == Some(&text_hash)) {
                    let mut ph_style = style.clone();
                    ph_style.text_color = Some(ph_color);
                    let shaped = text_cache.shape(
                        id,
                        font_cx,
                        layout_cx,
                        placeholder,
                        &ph_style,
                        default_text_color,
                        max_advance,
                    );
                    out.text_layouts.insert(id, shaped);
                    out_text_hashes.insert(id, text_hash);
                }
            } else {
                out.text_layouts.remove(&id);
                out_text_hashes.remove(&id);
            }
        } else {
            out.text_layouts.remove(&id);
            out_text_hashes.remove(&id);
        }
    }

    let content_width = tl.content_size.width.max(max_child_right);
    let content_height = tl.content_size.height.max(max_child_bottom);

    if let Some(existing) = out.nodes.get_mut(&id) {
        existing.local_rect = local_rect;
        existing.abs_rect = abs_rect;
        existing.content_width = content_width;
        existing.content_height = content_height;
        existing.sticky_offset = (0.0, 0.0);
        if full_rebuild || changed_styles.contains(&id) {
            existing.style = style.clone();
        }
    } else {
        out.nodes.insert(
            id,
            ComputedNode {
                local_rect,
                abs_rect,
                style: style.clone(),
                content_width,
                content_height,
                sticky_offset: (0.0, 0.0),
            },
        );
    }

    if is_fixed {
        None
    } else {
        let reported_w = if style.overflow_x == Overflow::Visible {
            local_rect.width.max(content_width)
        } else {
            local_rect.width
        };
        let reported_h = if style.overflow_y == Overflow::Visible {
            local_rect.height.max(content_height)
        } else {
            local_rect.height
        };
        Some(Rect::new(local_rect.x, local_rect.y, reported_w, reported_h))
    }
}

#[derive(Clone, PartialEq)]
struct TypographyKey {
    text_color: Color,
    font_size_bits: u32,
    font_weight_bits: u32,
    line_height_bits: u32,
    line_height_px_bits: Option<u32>,
    font_family: Option<Arc<str>>,
    monospace: bool,
    italic: bool,
    all_small_caps: bool,
    tabular_nums: bool,
    letter_spacing_bits: u32,
    text_transform: crate::style::TextTransform,
    text_align: crate::style::TextAlign,
    white_space_nowrap: bool,
    overflow_wrap_anywhere: bool,
    overflow_wrap_break_word: bool,
    word_break_all: bool,
    text_overflow_ellipsis: bool,
}

impl TypographyKey {
    fn from_style(style: &Style, default_color: Color) -> Self {
        Self::from_style_with_ellipsis(style, default_color, false)
    }

    fn from_style_with_ellipsis(style: &Style, default_color: Color, force_ellipsis: bool) -> Self {
        Self {
            text_color: style.text_color.unwrap_or(default_color),
            font_size_bits: style.font_size.to_bits(),
            font_weight_bits: style.font_weight.as_f32().to_bits(),
            line_height_bits: style.line_height.to_bits(),
            line_height_px_bits: style.line_height_px.map(f32::to_bits),
            font_family: style.font_family.clone(),
            monospace: style.monospace,
            italic: style.italic,
            all_small_caps: style.all_small_caps,
            tabular_nums: style.tabular_nums,
            letter_spacing_bits: style.letter_spacing.to_bits(),
            text_transform: style.text_transform,
            text_align: style.text_align,
            white_space_nowrap: style.white_space_nowrap,
            overflow_wrap_anywhere: style.overflow_wrap_anywhere,
            overflow_wrap_break_word: style.overflow_wrap_break_word,
            word_break_all: style.word_break_all,
            text_overflow_ellipsis: style.text_overflow_ellipsis || force_ellipsis,
        }
    }

    fn full_hash(&self, text: &str, width: Option<f32>) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut h);
        width.map(f32::to_bits).hash(&mut h);
        self.text_color.r.hash(&mut h);
        self.text_color.g.hash(&mut h);
        self.text_color.b.hash(&mut h);
        self.text_color.a.hash(&mut h);
        self.font_size_bits.hash(&mut h);
        self.font_weight_bits.hash(&mut h);
        self.line_height_bits.hash(&mut h);
        self.line_height_px_bits.hash(&mut h);
        self.font_family.hash(&mut h);
        self.monospace.hash(&mut h);
        self.italic.hash(&mut h);
        self.all_small_caps.hash(&mut h);
        self.tabular_nums.hash(&mut h);
        self.letter_spacing_bits.hash(&mut h);
        std::mem::discriminant(&self.text_transform).hash(&mut h);
        std::mem::discriminant(&self.text_align).hash(&mut h);
        self.white_space_nowrap.hash(&mut h);
        self.overflow_wrap_anywhere.hash(&mut h);
        self.overflow_wrap_break_word.hash(&mut h);
        self.word_break_all.hash(&mut h);
        self.text_overflow_ellipsis.hash(&mut h);
        h.finish()
    }
}

// Keep a bounded set of width-dependent layouts per live node. Only typography
// belongs in the key: hover backgrounds and borders must not reshape text.
struct TextCache {
    entries: HashMap<NodeId, Vec<TextEntry>>,
    misses: usize,
    quantize: bool,
}
struct TextEntry {
    text: String,
    typography: TypographyKey,
    width: Option<f32>,
    layout: parley::Layout<[u8; 4]>,
}
impl Default for TextCache {
    fn default() -> Self {
        Self::new()
    }
}
impl TextCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            misses: 0,
            quantize: true,
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn shape_ref(
        &mut self,
        id: NodeId,
        font_cx: &mut FontContext,
        layout_cx: &mut LayoutContext<[u8; 4]>,
        text: &str,
        style: &Style,
        default_color: Color,
        width: Option<f32>,
    ) -> &parley::Layout<[u8; 4]> {
        let typography = TypographyKey::from_style(style, default_color);
        let entries = self.entries.entry(id).or_default();
        if let Some(idx) = entries
            .iter()
            .position(|e| e.text == text && e.typography == typography && e.width == width)
        {
            return &entries[idx].layout;
        }
        // Drop obsolete text (including input values), not just old width variants.
        entries.retain(|e| e.text == text && e.typography == typography);
        if entries.len() >= 8 {
            entries.remove(0);
        }
        self.misses += 1;
        let layout = shape_text(font_cx, layout_cx, text, style, default_color, width, self.quantize);
        entries.push(TextEntry {
            text: text.to_owned(),
            typography,
            width,
            layout,
        });
        &entries.last().unwrap().layout
    }

    #[allow(clippy::too_many_arguments)]
    fn shape(
        &mut self,
        id: NodeId,
        font_cx: &mut FontContext,
        layout_cx: &mut LayoutContext<[u8; 4]>,
        text: &str,
        style: &Style,
        default_color: Color,
        width: Option<f32>,
    ) -> parley::Layout<[u8; 4]> {
        self.shape_ref(id, font_cx, layout_cx, text, style, default_color, width)
            .clone()
    }
}

fn shape_text(
    font_cx: &mut FontContext,
    layout_cx: &mut LayoutContext<[u8; 4]>,
    text: &str,
    style: &Style,
    default_color: Color,
    max_advance: Option<f32>,
    quantize: bool,
) -> parley::Layout<[u8; 4]> {
    if style.text_overflow_ellipsis && style.white_space_nowrap {
        if let Some(width) = max_advance {
            let mut unclipped = style.clone();
            unclipped.text_overflow_ellipsis = false;
            let full = shape_text(font_cx, layout_cx, text, &unclipped, default_color, None, quantize);
            // Taffy rounds boxes to whole pixels; allow that slack before clipping.
            if full.width() > width + 0.5 {
                let boundaries: Vec<_> = text.char_indices().map(|(i, _)| i)
                    .chain(std::iter::once(text.len())).collect();
                let mut low = 0;
                let mut high = boundaries.len();
                while low + 1 < high {
                    let mid = (low + high) / 2;
                    let candidate = format!("{}…", &text[..boundaries[mid]]);
                    let shaped = shape_text(font_cx, layout_cx, &candidate, &unclipped, default_color, None, quantize);
                    if shaped.width() <= width { low = mid; } else { high = mid; }
                }
                let candidate = format!("{}…", &text[..boundaries[low]]);
                return shape_text(font_cx, layout_cx, &candidate, &unclipped, default_color, max_advance, quantize);
            }
            return shape_text(font_cx, layout_cx, text, &unclipped, default_color, max_advance, quantize);
        }
    }
    let transformed = style.text_transform.apply(text);
    let text = transformed.as_ref();
    let color = style.text_color.unwrap_or(default_color);
    let brush = [color.r, color.g, color.b, color.a];
    let mut builder = layout_cx.ranged_builder(font_cx, text, 1.0, quantize);
    builder.push_default(StyleProperty::Brush(brush));
    builder.push_default(StyleProperty::FontSize(style.font_size.max(1.0)));
    builder.push_default(StyleProperty::FontWeight(ParleyWeight::new(
        style.font_weight.as_f32(),
    )));
    builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
        style.line_height_px_value() / style.font_size.max(1.),
    )));
    builder.push_default(StyleProperty::LetterSpacing(style.letter_spacing));
    if style.overflow_wrap_anywhere || style.overflow_wrap_break_word {
        builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::Anywhere));
    }
    if style.word_break_all {
        builder.push_default(StyleProperty::WordBreak(WordBreakStrength::BreakAll));
    }
    match (style.all_small_caps, style.tabular_nums) {
        (true, true) => {
            builder.push_default(StyleProperty::FontFeatures(
                parley::style::FontSettings::Source("smcp, c2sc, tnum".into()),
            ));
        }
        (true, false) => {
            builder.push_default(StyleProperty::FontFeatures(
                parley::style::FontSettings::Source("smcp, c2sc".into()),
            ));
        }
        (false, true) => {
            builder.push_default(StyleProperty::FontFeatures(
                parley::style::FontSettings::Source("tnum".into()),
            ));
        }
        (false, false) => {}
    }
    if style.italic {
        builder.push_default(StyleProperty::FontStyle(parley::style::FontStyle::Italic));
    }
    if let Some(family) = &style.font_family {
        builder.push_default(StyleProperty::FontStack(FontStack::Source(
            family.as_ref().into(),
        )));
    } else if style.monospace {
        builder.push_default(StyleProperty::FontStack(FontStack::Single(
            FontFamily::Generic(GenericFamily::Monospace),
        )));
    } else {
        builder.push_default(StyleProperty::FontStack(FontStack::Single(
            FontFamily::Generic(GenericFamily::SansSerif),
        )));
    }
    let mut layout = builder.build(text);
    layout.break_all_lines(if style.white_space_nowrap {
        None
    } else {
        max_advance
    });
    layout.align(
        max_advance,
        match style.text_align {
            crate::style::TextAlign::Start => Alignment::Start,
            crate::style::TextAlign::Center => Alignment::Center,
            crate::style::TextAlign::End => Alignment::End,
            crate::style::TextAlign::Justify => Alignment::Justify,
        },
        AlignmentOptions::default(),
    );
    layout
}

fn style_has_calc_dim(s: &Style) -> bool {
    matches!(s.width, Length::Calc { .. })
        || matches!(s.height, Length::Calc { .. })
        || matches!(s.min_width, Length::Calc { .. })
        || matches!(s.min_height, Length::Calc { .. })
        || matches!(s.max_width, Length::Calc { .. })
        || matches!(s.max_height, Length::Calc { .. })
        || matches!(s.flex_basis, Length::Calc { .. })
}

fn to_taffy_style(
    s: &Style,
    parent_basis: (Option<f32>, Option<f32>),
    parent_flex_dir: FlexDirection,
) -> t::Style {
    let border = s.border_edges();
    let margin = |n, i| {
        if s.margin_auto[i] {
            t::LengthPercentageAuto::auto()
        } else if let Some(p) = s.margin_pct[i] {
            t::LengthPercentageAuto::percent(p / 100.)
        } else {
            t::LengthPercentageAuto::length(n)
        }
    };
    let padding = |n, i| {
        if let Some(p) = s.padding_pct[i] {
            t::LengthPercentage::percent(p / 100.)
        } else {
            t::LengthPercentage::length(n)
        }
    };
    let align = |a| match a {
        AlignItems::Stretch => t::AlignItems::Stretch,
        AlignItems::Start => t::AlignItems::Start,
        AlignItems::End => t::AlignItems::End,
        AlignItems::Center => t::AlignItems::Center,
        AlignItems::Baseline => t::AlignItems::Baseline,
    };
    let grid = s.grid.as_deref().cloned().unwrap_or_default();
    t::Style {
        box_sizing: if s.content_box {
            taffy::BoxSizing::ContentBox
        } else {
            taffy::BoxSizing::BorderBox
        },
        aspect_ratio: s.aspect_ratio,
        flex_basis: to_taffy_dim(
            s.flex_basis,
            match parent_flex_dir {
                FlexDirection::Row | FlexDirection::RowReverse => parent_basis.0,
                FlexDirection::Column | FlexDirection::ColumnReverse => parent_basis.1,
            },
        ),
        align_content: s.align_content.map(|a| match a {
            JustifyContent::Start => t::AlignContent::FlexStart,
            JustifyContent::Center => t::AlignContent::Center,
            JustifyContent::End => t::AlignContent::FlexEnd,
            JustifyContent::SpaceBetween => t::AlignContent::SpaceBetween,
            JustifyContent::SpaceAround => t::AlignContent::SpaceAround,
            JustifyContent::SpaceEvenly => t::AlignContent::SpaceEvenly,
            JustifyContent::Stretch => t::AlignContent::Stretch,
        }),
        align_self: s.align_self.map(align),
        justify_self: s.justify_self.map(align),
        justify_items: s.justify_items.map(align),
        grid_template_columns: grid.template_columns,
        grid_template_rows: grid.template_rows,
        grid_template_areas: grid.template_areas,
        grid_auto_columns: grid.auto_columns,
        grid_auto_rows: grid.auto_rows,
        grid_auto_flow: grid.auto_flow,
        grid_column: grid.column.unwrap_or_default(),
        grid_row: grid.row.unwrap_or_default(),
        display: match s.display {
            Display::Flex => t::Display::Flex,
            Display::Block => t::Display::Block,
            Display::Grid => t::Display::Grid,
            Display::Contents => t::Display::Block,
            Display::None => t::Display::None,
        },
        overflow: taffy::Point {
            x: to_taffy_overflow(s.overflow_x),
            y: to_taffy_overflow(s.overflow_y),
        },
        position: match s.position {
            Position::Relative | Position::Sticky => t::Position::Relative,
            Position::Absolute | Position::Fixed => t::Position::Absolute,
        },
        inset: t::Rect {
            top: to_taffy_lpa(s.inset_top),
            right: to_taffy_lpa(s.inset_right),
            bottom: to_taffy_lpa(s.inset_bottom),
            left: to_taffy_lpa(s.inset_left),
        },
        size: t::Size {
            width: to_taffy_dim(s.width, parent_basis.0),
            height: to_taffy_dim(s.height, parent_basis.1),
        },
        min_size: t::Size {
            width: to_taffy_dim(s.min_width, parent_basis.0),
            height: to_taffy_dim(s.min_height, parent_basis.1),
        },
        max_size: t::Size {
            width: to_taffy_dim(s.max_width, parent_basis.0),
            height: to_taffy_dim(s.max_height, parent_basis.1),
        },
        margin: t::Rect {
            top: margin(s.margin.top, 0),
            right: margin(s.margin.right, 1),
            bottom: margin(s.margin.bottom, 2),
            left: margin(s.margin.left, 3),
        },
        padding: t::Rect {
            top: padding(s.padding.top, 0),
            right: padding(s.padding.right, 1),
            bottom: padding(s.padding.bottom, 2),
            left: padding(s.padding.left, 3),
        },
        border: t::Rect {
            top: t::LengthPercentage::length(border.top),
            right: t::LengthPercentage::length(border.right),
            bottom: t::LengthPercentage::length(border.bottom),
            left: t::LengthPercentage::length(border.left),
        },
        flex_direction: match s.flex_direction {
            FlexDirection::Row => t::FlexDirection::Row,
            FlexDirection::Column => t::FlexDirection::Column,
            FlexDirection::RowReverse => t::FlexDirection::RowReverse,
            FlexDirection::ColumnReverse => t::FlexDirection::ColumnReverse,
        },
        flex_wrap: match s.flex_wrap {
            FlexWrap::NoWrap => t::FlexWrap::NoWrap,
            FlexWrap::Wrap => t::FlexWrap::Wrap,
            FlexWrap::WrapReverse => t::FlexWrap::WrapReverse,
        },
        flex_grow: s.flex_grow,
        flex_shrink: s.flex_shrink,
        align_items: Some(match s.align_items {
            AlignItems::Stretch => t::AlignItems::Stretch,
            AlignItems::Start => t::AlignItems::FlexStart,
            AlignItems::Center => t::AlignItems::Center,
            AlignItems::End => t::AlignItems::FlexEnd,
            AlignItems::Baseline => t::AlignItems::Baseline,
        }),
        justify_content: Some(match s.justify_content {
            JustifyContent::Start => t::JustifyContent::FlexStart,
            JustifyContent::Center => t::JustifyContent::Center,
            JustifyContent::End => t::JustifyContent::FlexEnd,
            JustifyContent::SpaceBetween => t::JustifyContent::SpaceBetween,
            JustifyContent::SpaceAround => t::JustifyContent::SpaceAround,
            JustifyContent::SpaceEvenly => t::JustifyContent::SpaceEvenly,
            JustifyContent::Stretch => t::JustifyContent::Stretch,
        }),
        gap: t::Size {
            width: t::LengthPercentage::length(s.gap_x),
            height: t::LengthPercentage::length(s.gap_y),
        },
        ..Default::default()
    }
}

fn to_taffy_dim(l: Length, basis: Option<f32>) -> t::Dimension {
    match l {
        Length::Auto => t::Dimension::auto(),
        Length::Px(px) => t::Dimension::length(px),
        Length::Percent(pct) => t::Dimension::percent(pct / 100.0),
        Length::Calc { percent, px } => match basis {
            Some(b) => t::Dimension::length((percent * b / 100.0 + px).max(0.0)),
            None => t::Dimension::percent(percent / 100.0),
        },
    }
}

fn to_taffy_lpa(l: Length) -> t::LengthPercentageAuto {
    match l {
        Length::Auto => t::LengthPercentageAuto::auto(),
        Length::Px(px) => t::LengthPercentageAuto::length(px),
        Length::Percent(pct) | Length::Calc { percent: pct, .. } => {
            t::LengthPercentageAuto::percent(pct / 100.0)
        }
    }
}

fn to_taffy_overflow(o: Overflow) -> taffy::Overflow {
    match o {
        Overflow::Visible => taffy::Overflow::Visible,
        Overflow::Hidden => taffy::Overflow::Hidden,
        Overflow::Scroll => taffy::Overflow::Scroll,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::tokens_for;
    use aeon_ui::{AeonMode, AeonTheme};

    fn make_el(id: usize, tag: &str, style: Style) -> NodeData {
        let mut n = NodeData::new(
            NodeId(id),
            NodeKind::Element {
                tag: tag.to_string(),
            },
        );
        n.typed_style = Some(style);
        n
    }

    #[test]
    fn taffy_flex_row_layout_computes_positions_and_sizes() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));

        let mut row = make_el(
            1,
            "div",
            Style::new().row().gap(10.0).p(8.0).w(300.0).h(60.0),
        );
        row.children.extend([NodeId(2), NodeId(3)]);

        let a = make_el(2, "div", Style::new().w(80.0).h(40.0));
        let b = make_el(3, "div", Style::new().grow(1.0).h(40.0));

        let nodes = vec![Some(root), Some(row), Some(a), Some(b)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 800.0, 600.0, &tokens);

        let rect_a = layout.get(NodeId(2)).unwrap().abs_rect;
        let rect_b = layout.get(NodeId(3)).unwrap().abs_rect;
        assert_eq!(rect_a.x, 8.0);
        assert_eq!(rect_a.y, 8.0);
        assert_eq!(rect_a.width, 80.0);
        assert_eq!(rect_a.height, 40.0);

        // 300 - 16 padding - 80 a - 10 gap = 194
        assert_eq!(rect_b.x, 98.0);
        assert_eq!(rect_b.width, 194.0);
    }

    #[test]
    fn text_cache_reuses_typography_but_invalidates_content_and_width() {
        let mut cache = TextCache::default();
        let mut fonts = FontContext::new();
        let mut context = LayoutContext::new();
        let mut style = Style::default();
        let mut shape = |cache: &mut TextCache, text: &str, style: &Style, width| {
            cache.shape(NodeId(1), &mut fonts, &mut context, text, style, Color::BLACK, width)
        };
        let first = shape(&mut cache, "Hello", &style, Some(200.));
        style.background = Some(Color::BLACK);
        let second = shape(&mut cache, "Hello", &style, Some(200.));
        assert_eq!(cache.misses, 1);
        assert_eq!(first.width(), second.width());
        shape(&mut cache, "Hello", &style, Some(50.));
        assert_eq!(cache.misses, 2);
        style.font_size *= 2.;
        shape(&mut cache, "Hello", &style, Some(50.));
        assert_eq!(cache.misses, 3);
        shape(&mut cache, "Changed", &style, Some(50.));
        assert_eq!(cache.misses, 4);
        assert_eq!(cache.entries[&NodeId(1)].len(), 1);
        assert_eq!(cache.entries[&NodeId(1)][0].text, "Changed");
    }

    #[test]
    fn parley_text_measurement_and_wrapping() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(2)]);

        let mut wide = make_el(1, "div", Style::new().w(600.0));
        wide.children.push(NodeId(3));
        let mut narrow = make_el(2, "div", Style::new().w(90.0));
        narrow.children.push(NodeId(4));

        let sample = "Aeon native layout wraps long paragraphs cleanly with Parley shaping";
        let t1 = NodeData::new(
            NodeId(3),
            NodeKind::Text {
                content: sample.to_string(),
            },
        );
        let t2 = NodeData::new(
            NodeId(4),
            NodeKind::Text {
                content: sample.to_string(),
            },
        );

        let nodes = vec![Some(root), Some(wide), Some(narrow), Some(t1), Some(t2)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 800.0, 600.0, &tokens);

        let r_wide = layout.get(NodeId(3)).unwrap().abs_rect;
        let r_narrow = layout.get(NodeId(4)).unwrap().abs_rect;
        assert!(r_wide.width > 0.0 && r_wide.height > 0.0);
        assert!(r_narrow.width <= 90.0 + 1.0);
        assert!(
            r_narrow.height > r_wide.height,
            "narrow text ({}) should wrap taller than wide text ({})",
            r_narrow.height,
            r_wide.height
        );
        assert!(layout.text_layouts.contains_key(&NodeId(3)));
        assert!(layout.text_layouts.contains_key(&NodeId(4)));
    }

    #[test]
    fn scroll_offset_and_clip_hit_testing() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));

        let mut scroller = make_el(1, "div", Style::new().col().w(200.0).h(100.0).scroll_y());
        scroller.scroll.scroll_y = 60.0;
        scroller.children.extend([NodeId(2), NodeId(3)]);

        let item_a = make_el(2, "div", Style::new().w(200.0).h(80.0).shrink(0.0));
        let item_b = make_el(3, "div", Style::new().w(200.0).h(80.0).shrink(0.0));

        let nodes = vec![Some(root), Some(scroller), Some(item_a), Some(item_b)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);

        let scroller_node = layout.get(NodeId(1)).unwrap();
        assert!(scroller_node.content_height >= 160.0);

        // With scroll_y = 60: item_a is at y = -60..20, item_b is at y = 20..100.
        assert_eq!(
            hit_test(&nodes, &layout, NodeId(0), 50.0, 10.0),
            Some(NodeId(2))
        );
        assert_eq!(
            hit_test(&nodes, &layout, NodeId(0), 50.0, 50.0),
            Some(NodeId(3))
        );
        // Below the scroller viewport (y = 120) is clipped — hits root, not item_b.
        assert_eq!(
            hit_test(&nodes, &layout, NodeId(0), 50.0, 120.0),
            Some(NodeId(0))
        );
    }

    #[test]
    fn scroll_translation_matches_full_layout_for_nested_scrollers() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));
        let mut outer = make_el(1, "div", Style::new().col().w(200.0).h(100.0).scroll_y());
        outer.children.extend([NodeId(2), NodeId(3)]);
        let a = make_el(2, "div", Style::new().w(200.0).h(80.0).shrink(0.0));
        let mut inner = make_el(3, "div", Style::new().col().w(200.0).h(80.0).shrink(0.0).scroll_y());
        inner.children.extend([NodeId(4), NodeId(5)]);
        let b = make_el(4, "div", Style::new().w(200.0).h(70.0).shrink(0.0));
        let c = make_el(5, "div", Style::new().w(200.0).h(70.0).shrink(0.0));
        let mut nodes = vec![Some(root), Some(outer), Some(a), Some(inner), Some(b), Some(c)];
        let mut engine = LayoutEngine::new();
        let mut shifted = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);
        for (id, offset) in [(NodeId(1), 60.0), (NodeId(3), 40.0), (NodeId(1), 0.0)] {
            let node = nodes[id.0].as_mut().unwrap();
            let delta = node.scroll.scroll_y - offset;
            node.scroll.scroll_y = offset;
            shifted.translate_scroll(&nodes, id, 0.0, delta);
            let full = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);
            for (&id, computed) in &full.nodes {
                let fast = shifted.get(id).unwrap();
                assert_eq!(fast.abs_rect, computed.abs_rect);
                assert_eq!(fast.local_rect, computed.local_rect);
                assert_eq!(fast.content_height, computed.content_height);
            }
            for y in (0..180).step_by(10) {
                assert_eq!(hit_test(&nodes, &shifted, NodeId(0), 50.0, y as f32),
                    hit_test(&nodes, &full, NodeId(0), 50.0, y as f32));
            }
        }
    }

    #[test]
    fn z_index_and_display_none_hit_testing() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(2), NodeId(3)]);

        // Earlier sibling with higher z_index should win over later sibling with lower z_index.
        let high_z = make_el(1, "div", Style::new().absolute().w(100.0).h(100.0).z(50));
        let low_z = make_el(2, "div", Style::new().absolute().w(100.0).h(100.0).z(10));
        // Hidden sibling with even higher z_index must be ignored.
        let hidden_z = make_el(
            3,
            "div",
            Style::new().hidden().absolute().w(100.0).h(100.0).z(200),
        );

        let nodes = vec![Some(root), Some(high_z), Some(low_z), Some(hidden_z)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);

        assert_eq!(
            hit_test(&nodes, &layout, NodeId(0), 25.0, 25.0),
            Some(NodeId(1))
        );
    }

    #[test]
    fn reparented_child_under_new_parent_does_not_panic_on_remove() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));
        let mut old_parent = make_el(1, "div", Style::new().w(100.0).h(100.0));
        old_parent.children.push(NodeId(2));
        let moved_child = make_el(2, "div", Style::new().w(50.0).h(50.0));
        let mut nodes = vec![Some(root), Some(old_parent), Some(moved_child), None];
        let mut engine = LayoutEngine::new();
        let _ = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);
        let mut new_parent = make_el(3, "div", Style::new().w(100.0).h(100.0));
        new_parent.children.push(NodeId(2));
        nodes[3] = Some(new_parent);
        nodes[0].as_mut().unwrap().children = vec![NodeId(3)];
        let _ = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);
        nodes[3].as_mut().unwrap().children.clear();
        nodes[2] = None;
        let _ = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);
        nodes[1] = None;
        let _ = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);
    }

    #[test]
    fn recycled_text_node_id_clears_stale_text_layout() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));
        let text_node = NodeData::new(
            NodeId(1),
            NodeKind::Text {
                content: "Collect".to_string(),
            },
        );
        let mut nodes = vec![Some(root), Some(text_node)];
        let mut engine = LayoutEngine::new();
        let mut computed = ComputedLayout::default();
        engine.compute_into(&nodes, NodeId(0), 400.0, 200.0, &tokens, &mut computed);
        assert!(computed.text_layouts.contains_key(&NodeId(1)));

        // Recycle NodeId(1) into a non-text element in the same frame before layout runs.
        let div_node = make_el(1, "div", Style::new().w(120.0).h(40.0));
        nodes[1] = Some(div_node);
        engine.compute_into(&nodes, NodeId(0), 400.0, 200.0, &tokens, &mut computed);
        assert!(
            !computed.text_layouts.contains_key(&NodeId(1)),
            "recycled non-text element must not retain stale text_layouts"
        );
    }

    #[test]
    fn display_none_clears_descendant_computed_nodes() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));
        let mut parent = make_el(1, "div", Style::new().w(200.0).h(60.0));
        parent.parent = Some(NodeId(0));
        parent.children.push(NodeId(2));
        let mut child = make_el(2, "h2", Style::new().w(80.0).h(24.0));
        child.parent = Some(NodeId(1));
        let mut nodes = vec![Some(root), Some(parent), Some(child)];
        let mut engine = LayoutEngine::new();
        let mut computed = ComputedLayout::default();
        engine.compute_into(&nodes, NodeId(0), 400.0, 200.0, &tokens, &mut computed);
        assert!(computed.get(NodeId(2)).is_some());

        // Hide parent with display:none; descendant must not keep stale layout rect.
        nodes[1].as_mut().unwrap().typed_style = Some(Style::new().hidden());
        engine.compute_into(&nodes, NodeId(0), 400.0, 200.0, &tokens, &mut computed);
        assert!(
            computed.get(NodeId(2)).is_none(),
            "descendant of display:none parent must not retain stale ComputedNode"
        );
    }

    #[test]
    fn overflow_wrap_anywhere_breaks_unbroken_txid_within_container() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));
        let mut box_style = Style::new().w(300.0);
        box_style.overflow_wrap_anywhere = true;
        let mut box_node = make_el(1, "dd", box_style);
        box_node.parent = Some(NodeId(0));
        box_node.children.push(NodeId(2));
        let mut text_node = NodeData::new(
            NodeId(2),
            NodeKind::Text {
                content: "SERVICE_UNAVAILABLE (50): [ProcessTransaction][83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67] node is syncing".to_string(),
            },
        );
        text_node.parent = Some(NodeId(1));
        let mut text_style = Style::new();
        text_style.overflow_wrap_anywhere = true;
        text_node.typed_style = Some(text_style);
        let nodes = vec![Some(root), Some(box_node), Some(text_node)];
        let mut engine = LayoutEngine::new();
        let mut computed = ComputedLayout::default();
        engine.compute_into(&nodes, NodeId(0), 400.0, 400.0, &tokens, &mut computed);
        let rect = computed.get(NodeId(2)).unwrap().abs_rect;
        assert!(
            rect.width <= 301.0,
            "unbroken txid with overflow-wrap:anywhere must fit within 300px box, got width={}",
            rect.width
        );
        assert!(
            rect.height > 40.0,
            "unbroken txid must wrap across multiple lines, got height={}",
            rect.height
        );
    }

    #[test]
    fn display_none_to_visible_block_flex_child_computes_full_width() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));

        let mut container = make_el(1, "div", Style::new().w(400.0));
        container.parent = Some(NodeId(0));
        container.typed_style.as_mut().unwrap().display = Display::Block;
        container.children.push(NodeId(2));

        let mut flex_style = Style::new().row().w_pct(100.0);
        flex_style.overflow_x = Overflow::Hidden;
        flex_style.overflow_y = Overflow::Hidden;
        let mut flex_child = make_el(2, "div", flex_style);
        flex_child.parent = Some(NodeId(1));
        flex_child.children.push(NodeId(3));

        let mut text = NodeData::new(
            NodeId(3),
            NodeKind::Text {
                content: "Visible after display:none".to_string(),
            },
        );
        text.parent = Some(NodeId(2));

        let mut nodes = vec![Some(root), Some(container), Some(flex_child), Some(text)];
        let mut engine = LayoutEngine::new();
        let mut computed = ComputedLayout::default();

        // Pass 1: visible
        engine.compute_into(&nodes, NodeId(0), 600.0, 400.0, &tokens, &mut computed);
        assert!((computed.get(NodeId(2)).unwrap().abs_rect.width - 400.0).abs() < 1.0);

        // Pass 2: hide container while mutating child style
        nodes[1].as_mut().unwrap().typed_style.as_mut().unwrap().display = Display::None;
        nodes[2].as_mut().unwrap().typed_style.as_mut().unwrap().padding =
            crate::style::Edges::all(8.0);
        engine.compute_into(&nodes, NodeId(0), 600.0, 400.0, &tokens, &mut computed);
        assert!(computed.get(NodeId(2)).is_none());

        // Pass 3: reveal container — child must compute full 400px width, not 0px
        nodes[1].as_mut().unwrap().typed_style.as_mut().unwrap().display = Display::Block;
        engine.compute_into(&nodes, NodeId(0), 600.0, 400.0, &tokens, &mut computed);
        let child_rect = computed.get(NodeId(2)).unwrap().abs_rect;
        assert!(
            (child_rect.width - 400.0).abs() < 1.0,
            "revealed flex child must have full 400px width, got {}",
            child_rect.width
        );
        let text_rect = computed.get(NodeId(3)).unwrap().abs_rect;
        assert!(
            text_rect.width > 50.0 && text_rect.height > 10.0,
            "revealed text must lay out cleanly, got {:?}",
            text_rect
        );
    }

    #[test]
    fn overflow_wrap_break_word_preserves_word_min_content_in_auto_grid() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));

        let mut grid = NodeData::new(
            NodeId(1),
            NodeKind::Element {
                tag: "dl".to_string(),
            },
        );
        grid.parent = Some(NodeId(0));
        grid.attrs.insert(
            "style".to_string(),
            "display: grid; grid-template-columns: auto 1fr; width: 400px; overflow-wrap: break-word;".to_string(),
        );
        grid.children.extend([NodeId(2), NodeId(3)]);

        let mut dt = NodeData::new(
            NodeId(2),
            NodeKind::Element {
                tag: "dt".to_string(),
            },
        );
        dt.parent = Some(NodeId(1));
        dt.children.push(NodeId(4));

        let mut dd = NodeData::new(
            NodeId(3),
            NodeKind::Element {
                tag: "dd".to_string(),
            },
        );
        dd.parent = Some(NodeId(1));
        dd.children.push(NodeId(5));

        let mut dt_text = NodeData::new(
            NodeId(4),
            NodeKind::Text {
                content: "Status".to_string(),
            },
        );
        dt_text.parent = Some(NodeId(2));
        let mut dd_text = NodeData::new(
            NodeId(5),
            NodeKind::Text {
                content: "Confirmed".to_string(),
            },
        );
        dd_text.parent = Some(NodeId(3));

        let nodes = vec![
            Some(root),
            Some(grid),
            Some(dt),
            Some(dd),
            Some(dt_text),
            Some(dd_text),
        ];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 600.0, 400.0, &tokens);
        let dt_rect = layout.get(NodeId(2)).unwrap().abs_rect;
        assert!(
            dt_rect.width >= 30.0 && dt_rect.height < 40.0,
            "overflow-wrap: break-word must not collapse auto grid column to 1-char width, got {:?}",
            dt_rect
        );
    }

    #[test]
    fn display_contents_flattens_children_into_parent_grid() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));

        let mut grid = NodeData::new(
            NodeId(1),
            NodeKind::Element {
                tag: "div".to_string(),
            },
        );
        grid.parent = Some(NodeId(0));
        grid.attrs.insert(
            "style".to_string(),
            "display: grid; grid-template-columns: 100px 100px; grid-auto-flow: row; grid-auto-rows: 40px; width: 200px;".to_string(),
        );
        grid.children.push(NodeId(2));

        let mut wrapper = NodeData::new(
            NodeId(2),
            NodeKind::Element {
                tag: "div".to_string(),
            },
        );
        wrapper.parent = Some(NodeId(1));
        wrapper
            .attrs
            .insert("style".to_string(), "display: contents;".to_string());
        wrapper.children.extend([NodeId(3), NodeId(4)]);

        let mut a = make_el(3, "div", Style::new());
        a.parent = Some(NodeId(2));
        let mut b = make_el(4, "div", Style::new());
        b.parent = Some(NodeId(2));

        let nodes = vec![Some(root), Some(grid), Some(wrapper), Some(a), Some(b)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 400.0, 400.0, &tokens);
        let ra = layout.get(NodeId(3)).unwrap().abs_rect;
        let rb = layout.get(NodeId(4)).unwrap().abs_rect;
        assert_eq!((ra.x, ra.y, ra.width, ra.height), (0.0, 0.0, 100.0, 40.0));
        assert_eq!((rb.x, rb.y, rb.width, rb.height), (100.0, 0.0, 100.0, 40.0));
    }

    #[test]
    fn css_math_calc_clamp_and_z_index_parse_correctly() {
        use crate::css::values::{apply, scalar, Environment};
        let env = Environment {
            width: 1000.0,
            height: 800.0,
            ..Environment::default()
        };
        assert_eq!(scalar("calc(100vh - 48px - 32px - 2rem)", env, 16.0), Some(688.0));
        assert_eq!(scalar("calc(-10px + 20px)", env, 16.0), Some(10.0));
        assert_eq!(scalar("calc(10px + 2px * 3)", env, 16.0), Some(16.0));
        assert_eq!(scalar("calc(10px * -2)", env, 16.0), Some(-20.0));
        assert_eq!(scalar("clamp(1rem, 1rem + 1vw, 2rem)", env, 16.0), Some(26.0));

        let mut s = Style::default();
        assert!(apply(&mut s, "z-index", "calc(100 + 1)", env));
        assert_eq!(s.z_index, 101);
        assert!(apply(&mut s, "grid-auto-flow", "column dense", env));
        assert_eq!(s.grid.as_ref().unwrap().auto_flow, taffy::GridAutoFlow::ColumnDense);
    }

    #[test]
    fn svg_children_never_steal_hits_across_reused_node_ids() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));

        // Pass 1: NodeId(2) is a large 300x300 div.
        let mut holder = make_el(1, "div", Style::new().w(300.0).h(300.0));
        holder.parent = Some(NodeId(0));
        holder.children.push(NodeId(2));
        let mut big = make_el(2, "div", Style::new().w(300.0).h(300.0));
        big.parent = Some(NodeId(1));

        let mut nodes = vec![Some(root), Some(holder), Some(big)];
        let mut engine = LayoutEngine::new();
        let mut computed = ComputedLayout::default();
        engine.compute_into(&nodes, NodeId(0), 400.0, 400.0, &tokens, &mut computed);
        assert_eq!(hit_test(&nodes, &computed, NodeId(0), 200.0, 200.0), Some(NodeId(2)));

        // Pass 2: NodeId(1) becomes a 24x24 <svg> and reuses NodeId(2) as a <path>.
        let mut svg = make_el(1, "svg", Style::new().w(24.0).h(24.0));
        svg.parent = Some(NodeId(0));
        svg.children.push(NodeId(2));
        let mut path = NodeData::new(NodeId(2), NodeKind::Element { tag: "path".into() });
        path.parent = Some(NodeId(1));
        nodes[1] = Some(svg);
        nodes[2] = Some(path);

        engine.compute_into(&nodes, NodeId(0), 400.0, 400.0, &tokens, &mut computed);
        assert!(computed.get(NodeId(2)).is_none(), "SVG child must not keep stale ComputedNode");
        assert_eq!(hit_test(&nodes, &computed, NodeId(0), 12.0, 12.0), Some(NodeId(1)));
        assert_eq!(hit_test(&nodes, &computed, NodeId(0), 200.0, 200.0), Some(NodeId(0)));
    }

    #[test]
    fn tabular_nums_cascades_and_parses_in_css_and_tw() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(2)]);

        let mut parent = NodeData::new(NodeId(1), NodeKind::Element { tag: "div".into() });
        parent.parent = Some(NodeId(0));
        parent.attrs.insert("style".into(), "font-variant-numeric: tabular-nums;".into());
        parent.children.push(NodeId(3));

        let mut tw_node = NodeData::new(NodeId(2), NodeKind::Element { tag: "span".into() });
        tw_node.parent = Some(NodeId(0));
        tw_node.attrs.insert("data-aeon-tw".into(), "tabular-nums".into());

        let mut child_text = NodeData::new(NodeId(3), NodeKind::Text { content: "$1,234.56".into() });
        child_text.parent = Some(NodeId(1));

        let nodes = vec![Some(root), Some(parent), Some(tw_node), Some(child_text)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 400.0, 200.0, &tokens);
        assert!(layout.get(NodeId(1)).unwrap().style.tabular_nums);
        assert!(layout.get(NodeId(3)).unwrap().style.tabular_nums, "tabular_nums must inherit to text");
        assert!(layout.get(NodeId(2)).unwrap().style.tabular_nums);
    }

    #[test]
    fn calc_percent_resolves_against_containing_block_and_env() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));

        // 200x40 anchor button inside a 1000x800 viewport.
        let mut anchor = NodeData::new(NodeId(1), NodeKind::Element { tag: "div".into() });
        anchor.parent = Some(NodeId(0));
        anchor.attrs.insert("style".into(), "position: relative; width: 200px; height: 40px;".into());
        anchor.children.extend([NodeId(2), NodeId(3)]);

        // Dropdown positioned at top: calc(100% + 6px) must be y = 46px, NOT 1006px.
        let mut dropdown = NodeData::new(NodeId(2), NodeKind::Element { tag: "div".into() });
        dropdown.parent = Some(NodeId(1));
        dropdown.attrs.insert("style".into(), "position: absolute; top: calc(100% + 6px); width: 120px; height: 80px;".into());

        // Child with width: calc(100% - 32px + env(safe-area-inset-left, 0px)) must be 168px.
        let mut inner = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        inner.parent = Some(NodeId(1));
        inner.attrs.insert("style".into(), "width: calc(100% - 32px + env(safe-area-inset-left, 0px)); height: 20px;".into());

        let nodes = vec![Some(root), Some(anchor), Some(dropdown), Some(inner)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 1000.0, 800.0, &tokens);
        let dd = layout.get(NodeId(2)).unwrap().abs_rect;
        let inn = layout.get(NodeId(3)).unwrap().abs_rect;
        assert!((dd.y - 46.0).abs() < 0.5, "expected dropdown y=46 (40 + 6), got {}", dd.y);
        assert!((inn.width - 168.0).abs() < 0.5, "expected inner width=168 (200 - 32), got {}", inn.width);
    }

    #[test]
    fn custom_keyframes_parse_resolve_and_animate_in_motion_engine() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);

        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(
            NodeId(2),
            NodeKind::Text {
                content: "@keyframes toast-in { from { opacity: 0; transform: translateY(16px); } to { opacity: 1; transform: translateY(0px); } } .toast { animation: toast-in 200ms linear forwards; }".into(),
            },
        );
        css_text.parent = Some(NodeId(1));

        let mut toast = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        toast.parent = Some(NodeId(0));
        toast.attrs.insert("class".into(), "toast".into());

        let nodes = vec![Some(root), Some(style_el), Some(css_text), Some(toast)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 400.0, 300.0, &tokens);
        let toast_style = layout.get(NodeId(3)).unwrap().style.clone();
        let anim = toast_style.animation.as_ref().expect("custom animation resolved");
        assert_eq!(anim.kind, crate::style::AnimationKind::Custom);
        assert!(anim.keyframes.is_some());

        let mut motion = crate::motion::MotionEngine::default();
        let mut resolved = HashMap::from([(NodeId(3), toast_style.clone())]);
        assert!(motion.apply(&mut resolved, 0.0, false));
        assert!(resolved[&NodeId(3)].opacity < 0.05);

        let mut mid = HashMap::from([(NodeId(3), toast_style.clone())]);
        assert!(motion.apply(&mut mid, 0.1, false));
        assert!((mid[&NodeId(3)].opacity - 0.5).abs() < 0.05);

        // After 200ms with fill-mode: forwards, holds final frame with zero active wakeups.
        let mut done = HashMap::from([(NodeId(3), toast_style)]);
        assert!(!motion.apply(&mut done, 0.25, false));
        assert!((done[&NodeId(3)].opacity - 1.0).abs() < 0.01);
    }

    #[test]
    fn container_queries_evaluate_against_container_width_not_viewport() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);

        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(
            NodeId(2),
            NodeKind::Text {
                content: ".card { container: card / inline-size; width: 300px; } .item { width: 100px; } @container card (width >= 400px) { .item { width: 250px; } } @container card (max-width: 350px) { .item { height: 77px; } }".into(),
            },
        );
        css_text.parent = Some(NodeId(1));

        let mut card = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        card.parent = Some(NodeId(0));
        card.attrs.insert("class".into(), "card".into());
        card.children.push(NodeId(4));

        let mut item = NodeData::new(NodeId(4), NodeKind::Element { tag: "div".into() });
        item.parent = Some(NodeId(3));
        item.attrs.insert("class".into(), "item".into());

        let nodes = vec![Some(root), Some(style_el), Some(css_text), Some(card), Some(item)];
        let mut engine = LayoutEngine::new();
        // Viewport is 1200px wide, but container is 300px wide!
        let layout = engine.compute(&nodes, NodeId(0), 1200.0, 800.0, &tokens);
        let item_rect = layout.get(NodeId(4)).unwrap().abs_rect;
        assert!((item_rect.width - 100.0).abs() < 0.5, "width >= 400px must NOT match 300px container, got {}", item_rect.width);
        assert!((item_rect.height - 77.0).abs() < 0.5, "max-width: 350px MUST match 300px container, got {}", item_rect.height);
    }

    #[test]
    fn floating_popover_clamps_and_flips_within_viewport() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));

        // Anchor near bottom-right of a 400x300 viewport.
        let mut anchor = NodeData::new(NodeId(1), NodeKind::Element { tag: "div".into() });
        anchor.parent = Some(NodeId(0));
        anchor.attrs.insert("style".into(), "position: absolute; left: 320px; top: 240px; width: 60px; height: 32px;".into());
        anchor.children.push(NodeId(2));

        let mut popover = NodeData::new(NodeId(2), NodeKind::Element { tag: "div".into() });
        popover.parent = Some(NodeId(1));
        popover.attrs.insert("data-aeon-scope".into(), "popover".into());
        popover.attrs.insert("data-aeon-part".into(), "content".into());
        popover.attrs.insert("data-aeon-state".into(), "open".into());
        popover.attrs.insert("style".into(), "position: absolute; top: calc(100% + 6px); left: 0px; width: 160px; height: 100px;".into());

        let nodes = vec![Some(root), Some(anchor), Some(popover)];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 400.0, 300.0, &tokens);
        let pop = layout.get(NodeId(2)).unwrap().abs_rect;
        // Should flip above anchor (y = 240 - 100 - 6 = 134) and clamp x inside 400 - 8 - 160 = 232.
        assert!(pop.y + pop.height <= 292.5 && pop.y < 240.0, "popover must flip above bottom edge, got {:?}", pop);
        assert!(pop.x + pop.width <= 392.5, "popover must clamp inside right edge, got {:?}", pop);
    }

    #[test]
    fn word_break_all_in_clamped_flex_column_does_not_explode_height() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        for (label, break_css) in [
            ("word-break: break-all", "word-break: break-all;"),
            ("overflow-wrap: anywhere", "overflow-wrap: anywhere;"),
        ] {
            let mut root = NodeData::new(NodeId(0), NodeKind::Root);
            root.children.extend([NodeId(1), NodeId(3)]);

            let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
            style_el.parent = Some(NodeId(0));
            style_el.children.push(NodeId(2));
            let mut css_text = NodeData::new(
                NodeId(2),
                NodeKind::Text {
                    content: format!("
                        .panel {{ display: flex; flex-direction: column; width: 320px; }}
                        .hero {{ display: flex; align-items: flex-start; gap: 12px; width: 100%; }}
                        .hero > div:last-child {{ display: flex; flex-direction: column; align-items: flex-start; }}
                        .mono {{ font-family: monospace; font-size: 12px; {break_css} }}
                    "),
                },
            );
            css_text.parent = Some(NodeId(1));

            let mut panel = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
            panel.parent = Some(NodeId(0));
            panel.attrs.insert("class".into(), "panel".into());
            panel.children.extend([NodeId(4), NodeId(11)]);

            let mut hero = NodeData::new(NodeId(4), NodeKind::Element { tag: "div".into() });
            hero.parent = Some(NodeId(3));
            hero.attrs.insert("class".into(), "hero".into());
            hero.children.extend([NodeId(5), NodeId(6)]);

            let mut avatar = NodeData::new(NodeId(5), NodeKind::Element { tag: "div".into() });
            avatar.parent = Some(NodeId(4));
            avatar.attrs.insert("style".into(), "width: 44px; height: 44px; flex-shrink: 0;".into());

            let mut col = NodeData::new(NodeId(6), NodeKind::Element { tag: "div".into() });
            col.parent = Some(NodeId(4));
            col.children.extend([NodeId(7), NodeId(9)]);

            let mut title = NodeData::new(NodeId(7), NodeKind::Element { tag: "h2".into() });
            title.parent = Some(NodeId(6));
            title.children.push(NodeId(8));
            let mut title_text = NodeData::new(NodeId(8), NodeKind::Text { content: "SERVICE-HOST.EXAMPLE.LOCAL".into() });
            title_text.parent = Some(NodeId(7));

            let mut origin = NodeData::new(NodeId(9), NodeKind::Element { tag: "p".into() });
            origin.parent = Some(NodeId(6));
            origin.attrs.insert("class".into(), "mono".into());
            origin.children.push(NodeId(10));
            let mut origin_text = NodeData::new(NodeId(10), NodeKind::Text { content: "originator:service-host.example.local".into() });
            origin_text.parent = Some(NodeId(9));

            let mut note = NodeData::new(NodeId(11), NodeKind::Element { tag: "p".into() });
            note.parent = Some(NodeId(3));
            note.children.push(NodeId(12));
            let mut note_text = NodeData::new(NodeId(12), NodeKind::Text { content: "Opens in your system browser.".into() });
            note_text.parent = Some(NodeId(11));

            let nodes = vec![
                Some(root), Some(style_el), Some(css_text), Some(panel), Some(hero),
                Some(avatar), Some(col), Some(title), Some(title_text), Some(origin),
                Some(origin_text), Some(note), Some(note_text),
            ];
            let mut engine = LayoutEngine::new();
            let layout = engine.compute(&nodes, NodeId(0), 600.0, 400.0, &tokens);
            let hero_r = layout.get(NodeId(4)).unwrap().abs_rect;
            let col_r = layout.get(NodeId(6)).unwrap().abs_rect;
            let h2_r = layout.get(NodeId(7)).unwrap().abs_rect;
            let p_r = layout.get(NodeId(9)).unwrap().abs_rect;
            let note_r = layout.get(NodeId(11)).unwrap().abs_rect;
            let expected_h = h2_r.height + p_r.height;
            assert!(
                (col_r.height - expected_h).abs() <= 2.0,
                "{label}: col height must match children ({expected_h}), not MinContent explosion, got col={col_r:?} h2={h2_r:?} p={p_r:?}"
            );
            assert!(
                (hero_r.height - col_r.height).abs() <= 2.0,
                "{label}: hero height must match col, got hero={hero_r:?} col={col_r:?}"
            );
            assert!(
                (note_r.y - hero_r.height).abs() <= 2.0,
                "{label}: sibling note below hero must not be pushed down by MinContent gap, got note={note_r:?} hero={hero_r:?}"
            );
        }
    }

    #[test]
    fn multiword_wrapping_text_in_clamped_flex_column_keeps_exact_height() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);

        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(
            NodeId(2),
            NodeKind::Text {
                content: ".hero { display: flex; align-items: flex-start; gap: 12px; width: 320px; } .hero > div:last-child { display: flex; flex-direction: column; align-items: flex-start; }".into(),
            },
        );
        css_text.parent = Some(NodeId(1));

        let mut hero = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        hero.parent = Some(NodeId(0));
        hero.attrs.insert("class".into(), "hero".into());
        hero.children.extend([NodeId(4), NodeId(5)]);

        let mut avatar = NodeData::new(NodeId(4), NodeKind::Element { tag: "div".into() });
        avatar.parent = Some(NodeId(3));
        avatar.attrs.insert("style".into(), "width: 44px; height: 44px; flex-shrink: 0;".into());

        let mut col = NodeData::new(NodeId(5), NodeKind::Element { tag: "div".into() });
        col.parent = Some(NodeId(3));
        col.children.extend([NodeId(6), NodeId(8)]);

        let mut title = NodeData::new(NodeId(6), NodeKind::Element { tag: "h2".into() });
        title.parent = Some(NodeId(5));
        title.children.push(NodeId(7));
        let mut title_text = NodeData::new(NodeId(7), NodeKind::Text { content: "SERVICE-HOST.EXAMPLE.LOCAL".into() });
        title_text.parent = Some(NodeId(6));

        let mut desc = NodeData::new(NodeId(8), NodeKind::Element { tag: "p".into() });
        desc.parent = Some(NodeId(5));
        desc.children.push(NodeId(9));
        let mut desc_text = NodeData::new(
            NodeId(9),
            NodeKind::Text { content: "Opens in your system browser with the same connected session permissions.".into() },
        );
        desc_text.parent = Some(NodeId(8));

        let nodes = vec![
            Some(root), Some(style_el), Some(css_text), Some(hero), Some(avatar),
            Some(col), Some(title), Some(title_text), Some(desc), Some(desc_text),
        ];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 600.0, 400.0, &tokens);
        let col_r = layout.get(NodeId(5)).unwrap().abs_rect;
        let h2_r = layout.get(NodeId(6)).unwrap().abs_rect;
        let p_r = layout.get(NodeId(8)).unwrap().abs_rect;
        assert!(
            (col_r.height - (h2_r.height + p_r.height)).abs() <= 2.0,
            "col height must match wrapped children, got col={col_r:?} h2={h2_r:?} p={p_r:?}"
        );
    }

    #[test]
    fn stretched_flex_column_beside_taller_sibling_preserves_stretch() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);

        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(
            NodeId(2),
            NodeKind::Text {
                content: ".hero { display: flex; align-items: stretch; gap: 12px; width: 320px; } .hero > div:last-child { display: flex; flex-direction: column; align-items: flex-start; } .mono { font-family: monospace; font-size: 12px; word-break: break-all; }".into(),
            },
        );
        css_text.parent = Some(NodeId(1));

        let mut hero = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        hero.parent = Some(NodeId(0));
        hero.attrs.insert("class".into(), "hero".into());
        hero.children.extend([NodeId(4), NodeId(5)]);

        let mut tall = NodeData::new(NodeId(4), NodeKind::Element { tag: "div".into() });
        tall.parent = Some(NodeId(3));
        tall.attrs.insert("style".into(), "width: 44px; height: 140px; flex-shrink: 0;".into());

        let mut col = NodeData::new(NodeId(5), NodeKind::Element { tag: "div".into() });
        col.parent = Some(NodeId(3));
        col.children.extend([NodeId(6), NodeId(8)]);

        let mut title = NodeData::new(NodeId(6), NodeKind::Element { tag: "h2".into() });
        title.parent = Some(NodeId(5));
        title.children.push(NodeId(7));
        let mut title_text = NodeData::new(NodeId(7), NodeKind::Text { content: "SERVICE-HOST.EXAMPLE.LOCAL".into() });
        title_text.parent = Some(NodeId(6));

        let mut origin = NodeData::new(NodeId(8), NodeKind::Element { tag: "p".into() });
        origin.parent = Some(NodeId(5));
        origin.attrs.insert("class".into(), "mono".into());
        origin.children.push(NodeId(9));
        let mut origin_text = NodeData::new(NodeId(9), NodeKind::Text { content: "originator:service-host.example.local".into() });
        origin_text.parent = Some(NodeId(8));

        let nodes = vec![
            Some(root), Some(style_el), Some(css_text), Some(hero), Some(tall),
            Some(col), Some(title), Some(title_text), Some(origin), Some(origin_text),
        ];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 600.0, 400.0, &tokens);
        let col_r = layout.get(NodeId(5)).unwrap().abs_rect;
        assert!(
            (col_r.height - 140.0).abs() <= 1.0,
            "stretched column beside 140px sibling must stay 140px, got {col_r:?}"
        );
    }

    #[test]
    fn payment_details_wrapped_title_does_not_overlap_subtitle() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let css = r#"
            .payment-details-hero {
                display: flex;
                align-items: flex-start;
                gap: 12px;
                padding: 8px;
                width: 360px;
            }
            .history-icon-wrap {
                width: 36px;
                height: 36px;
                flex-shrink: 0;
            }
            .payment-details-copy {
                flex: 1;
                min-width: 0;
                display: flex;
                flex-direction: column;
                gap: 2px;
            }
            .payment-details-title-row {
                display: flex;
                align-items: flex-start;
                justify-content: space-between;
                gap: 10px;
            }
            .payment-details-title {
                display: block;
                font-size: 18px;
                font-weight: 600;
                min-width: 0;
            }
            .payment-details-woc {
                flex-shrink: 0;
                margin: 0;
                padding: 0;
                border: 0;
                background: none;
                font-size: 12px;
                white-space: nowrap;
            }
            .history-when {
                margin: 0;
                font-size: 12px;
                white-space: nowrap;
            }
        "#;
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);

        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(NodeId(2), NodeKind::Text { content: css.into() });
        css_text.parent = Some(NodeId(1));

        let mut hero = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        hero.parent = Some(NodeId(0));
        hero.attrs.insert("class".into(), "payment-details-hero".into());
        hero.children.extend([NodeId(4), NodeId(5)]);

        let mut icon = NodeData::new(NodeId(4), NodeKind::Element { tag: "div".into() });
        icon.parent = Some(NodeId(3));
        icon.attrs.insert("class".into(), "history-icon-wrap".into());

        let mut copy = NodeData::new(NodeId(5), NodeKind::Element { tag: "div".into() });
        copy.parent = Some(NodeId(3));
        copy.attrs.insert("class".into(), "payment-details-copy".into());
        copy.children.extend([NodeId(6), NodeId(13)]);

        let mut title_row = NodeData::new(NodeId(6), NodeKind::Element { tag: "div".into() });
        title_row.parent = Some(NodeId(5));
        title_row.attrs.insert("class".into(), "payment-details-title-row".into());
        title_row.children.extend([NodeId(7), NodeId(9), NodeId(11)]);

        let mut title = NodeData::new(NodeId(7), NodeKind::Element { tag: "strong".into() });
        title.parent = Some(NodeId(6));
        title.attrs.insert("class".into(), "payment-details-title".into());
        title.children.push(NodeId(8));
        let mut title_text = NodeData::new(NodeId(8), NodeKind::Text { content: "Sent 1 Golden Ladybug".into() });
        title_text.parent = Some(NodeId(7));

        let mut btn1 = NodeData::new(NodeId(9), NodeKind::Element { tag: "button".into() });
        btn1.parent = Some(NodeId(6));
        btn1.attrs.insert("class".into(), "payment-details-woc".into());
        btn1.children.push(NodeId(10));
        let mut btn1_text = NodeData::new(NodeId(10), NodeKind::Text { content: "View item".into() });
        btn1_text.parent = Some(NodeId(9));

        let mut btn2 = NodeData::new(NodeId(11), NodeKind::Element { tag: "button".into() });
        btn2.parent = Some(NodeId(6));
        btn2.attrs.insert("class".into(), "payment-details-woc".into());
        btn2.children.push(NodeId(12));
        let mut btn2_text = NodeData::new(NodeId(12), NodeKind::Text { content: "Open in WhatsOnChain".into() });
        btn2_text.parent = Some(NodeId(11));

        let mut sub = NodeData::new(NodeId(13), NodeKind::Element { tag: "p".into() });
        sub.parent = Some(NodeId(5));
        sub.attrs.insert("class".into(), "history-when".into());
        sub.children.push(NodeId(14));
        let mut sub_text = NodeData::new(NodeId(14), NodeKind::Text { content: "Confirmed · block #980527 · 1 hour ago".into() });
        sub_text.parent = Some(NodeId(13));

        let nodes = vec![
            Some(root), Some(style_el), Some(css_text), Some(hero), Some(icon),
            Some(copy), Some(title_row), Some(title), Some(title_text),
            Some(btn1), Some(btn1_text), Some(btn2), Some(btn2_text),
            Some(sub), Some(sub_text),
        ];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 600.0, 400.0, &tokens);
        let title_r = layout.get(NodeId(7)).unwrap().abs_rect;
        let title_text_r = layout.get(NodeId(8)).unwrap().abs_rect;
        let title_row_r = layout.get(NodeId(6)).unwrap().abs_rect;
        let sub_r = layout.get(NodeId(13)).unwrap().abs_rect;
        let shaped = layout.text_layouts.get(&NodeId(8)).unwrap();
        let shaped_h = shaped.height();
        let lines = shaped.lines().count();
        eprintln!(
            "title_row={title_row_r:?} title={title_r:?} title_text={title_text_r:?} sub={sub_r:?} shaped_h={shaped_h} lines={lines}"
        );
        assert!(
            sub_r.y >= title_text_r.y + shaped_h - 1.0,
            "subtitle y={} overlaps wrapped title (y={}, shaped_h={shaped_h}, lines={lines}, title_r={title_r:?}, title_row_r={title_row_r:?})",
            sub_r.y,
            title_text_r.y,
        );
    }

    #[test]
    fn payment_details_wrapped_title_with_default_strong_or_resize() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let css = r#"
            .nav-child-panel {
                display: flex;
                flex-direction: column;
                width: 100%;
                min-width: 0;
                box-sizing: border-box;
                overflow-x: hidden;
                overflow-y: auto;
            }
            .payment-details-hero {
                display: flex;
                align-items: flex-start;
                gap: 12px;
                padding: 8px;
                margin-bottom: 12px;
            }
            .history-icon-wrap {
                width: 36px;
                height: 36px;
                flex-shrink: 0;
            }
            .payment-details-copy {
                flex: 1;
                min-width: 0;
                display: flex;
                flex-direction: column;
                gap: 2px;
            }
            .payment-details-title-row {
                display: flex;
                align-items: flex-start;
                justify-content: space-between;
                gap: 10px;
            }
            .payment-details-title {
                display: block;
                font-size: 18px;
                font-weight: 600;
                min-width: 0;
            }
            .payment-details-woc {
                flex-shrink: 0;
                margin: 0;
                padding: 0;
                border: 0;
                background: none;
                font-size: 12px;
                white-space: nowrap;
            }
            .history-when {
                margin: 0;
                font-size: 12px;
            }
            .payment-details-amount {
                display: flex;
                flex-direction: column;
                gap: 4px;
                flex-shrink: 0;
                min-width: 0;
                max-width: 100%;
                box-sizing: border-box;
                border: 1px solid #333;
                padding: 12px;
            }
        "#;
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);
        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(NodeId(2), NodeKind::Text { content: css.into() });
        css_text.parent = Some(NodeId(1));

        let mut panel = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        panel.parent = Some(NodeId(0));
        panel.attrs.insert("class".into(), "nav-child-panel".into());
        panel.children.extend([NodeId(4), NodeId(16)]);

        let mut hero = NodeData::new(NodeId(4), NodeKind::Element { tag: "div".into() });
        hero.parent = Some(NodeId(3));
        hero.attrs.insert("class".into(), "payment-details-hero".into());
        hero.children.extend([NodeId(5), NodeId(6)]);

        let mut icon = NodeData::new(NodeId(5), NodeKind::Element { tag: "div".into() });
        icon.parent = Some(NodeId(4));
        icon.attrs.insert("class".into(), "history-icon-wrap".into());

        let mut copy = NodeData::new(NodeId(6), NodeKind::Element { tag: "div".into() });
        copy.parent = Some(NodeId(4));
        copy.attrs.insert("class".into(), "payment-details-copy".into());
        copy.children.extend([NodeId(7), NodeId(14)]);

        let mut title_row = NodeData::new(NodeId(7), NodeKind::Element { tag: "div".into() });
        title_row.parent = Some(NodeId(6));
        title_row.attrs.insert("class".into(), "payment-details-title-row".into());
        title_row.children.extend([NodeId(8), NodeId(10), NodeId(12)]);

        let mut title = NodeData::new(NodeId(8), NodeKind::Element { tag: "strong".into() });
        title.parent = Some(NodeId(7));
        title.attrs.insert("class".into(), "payment-details-title".into());
        title.children.push(NodeId(9));
        let mut title_text = NodeData::new(NodeId(9), NodeKind::Text { content: "Sent 1 Golden Ladybug".into() });
        title_text.parent = Some(NodeId(8));

        let mut btn1 = NodeData::new(NodeId(10), NodeKind::Element { tag: "button".into() });
        btn1.parent = Some(NodeId(7));
        btn1.attrs.insert("class".into(), "payment-details-woc".into());
        btn1.children.push(NodeId(11));
        let mut btn1_text = NodeData::new(NodeId(11), NodeKind::Text { content: "View item".into() });
        btn1_text.parent = Some(NodeId(10));

        let mut btn2 = NodeData::new(NodeId(12), NodeKind::Element { tag: "button".into() });
        btn2.parent = Some(NodeId(7));
        btn2.attrs.insert("class".into(), "payment-details-woc".into());
        btn2.children.push(NodeId(13));
        let mut btn2_text = NodeData::new(NodeId(13), NodeKind::Text { content: "Open in WhatsOnChain".into() });
        btn2_text.parent = Some(NodeId(12));

        let mut sub = NodeData::new(NodeId(14), NodeKind::Element { tag: "p".into() });
        sub.parent = Some(NodeId(6));
        sub.attrs.insert("class".into(), "history-when".into());
        sub.children.push(NodeId(15));
        let mut sub_text = NodeData::new(NodeId(15), NodeKind::Text { content: "Confirmed · block #980527 · 1 hour ago".into() });
        sub_text.parent = Some(NodeId(14));

        let mut amt = NodeData::new(NodeId(16), NodeKind::Element { tag: "div".into() });
        amt.parent = Some(NodeId(3));
        amt.attrs.insert("class".into(), "payment-details-amount".into());

        let nodes = vec![
            Some(root), Some(style_el), Some(css_text), Some(panel), Some(hero), Some(icon),
            Some(copy), Some(title_row), Some(title), Some(title_text),
            Some(btn1), Some(btn1_text), Some(btn2), Some(btn2_text),
            Some(sub), Some(sub_text), Some(amt),
        ];
        let mut engine = LayoutEngine::new();
        // First render wide, then resize narrow.
        let _ = engine.compute(&nodes, NodeId(0), 1000.0, 700.0, &tokens);
        for w in [700.0, 520.0, 420.0, 360.0] {
            let layout = engine.compute(&nodes, NodeId(0), w, 700.0, &tokens);
            let title_r = layout.get(NodeId(8)).unwrap().abs_rect;
            let title_row_r = layout.get(NodeId(7)).unwrap().abs_rect;
            let sub_r = layout.get(NodeId(14)).unwrap().abs_rect;
            let amt_r = layout.get(NodeId(16)).unwrap().abs_rect;
            let shaped = layout.text_layouts.get(&NodeId(9)).unwrap();
            let shaped_h = shaped.height();
            let lines = shaped.lines().count();
            let line_advs: Vec<f32> = shaped.lines().map(|l| l.metrics().advance).collect();
            let title_text_r = layout.get(NodeId(9)).unwrap().abs_rect;
            eprintln!("w={w}: title_row={title_row_r:?} title={title_r:?} title_text={title_text_r:?} sub={sub_r:?} amt={amt_r:?} shaped_h={shaped_h} shaped_w={} lines={lines} line_advs={line_advs:?}", shaped.width());
            assert!(
                sub_r.y >= title_text_r.y + shaped_h - 1.0,
                "w={w}: subtitle y={} overlaps wrapped title (y={}, shaped_h={shaped_h}, lines={lines})",
                sub_r.y,
                title_text_r.y,
            );
        }
    }

    #[test]
    fn panel_filter_search_input_and_suggestions_are_full_width() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let css = r#"
            .panel-search-popover-content {
                position: absolute;
                top: 100%;
                right: 0;
                width: 300px;
                padding: 10px;
                box-sizing: border-box;
                display: flex;
                flex-direction: column;
            }
            .search-field {
                position: relative;
                display: flex;
                align-items: center;
            }
            .search-field input {
                box-sizing: border-box;
                width: 100%;
                min-height: 36px;
                padding: 0 36px;
            }
            .panel-filter-suggestions {
                position: static;
                display: grid;
                margin-top: 8px;
                padding: 4px;
            }
        "#;
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);

        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(NodeId(2), NodeKind::Text { content: css.into() });
        css_text.parent = Some(NodeId(1));

        let mut pop = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        pop.parent = Some(NodeId(0));
        pop.attrs.insert("class".into(), "panel-search-popover-content".into());
        pop.children.push(NodeId(4));

        let mut pf = NodeData::new(NodeId(4), NodeKind::Element { tag: "div".into() });
        pf.parent = Some(NodeId(3));
        pf.attrs.insert("class".into(), "panel-filter".into());
        pf.children.extend([NodeId(5), NodeId(7)]);

        let mut sf = NodeData::new(NodeId(5), NodeKind::Element { tag: "div".into() });
        sf.parent = Some(NodeId(4));
        sf.attrs.insert("class".into(), "search-field".into());
        sf.children.push(NodeId(6));

        let mut inp = NodeData::new(NodeId(6), NodeKind::Element { tag: "input".into() });
        inp.parent = Some(NodeId(5));
        inp.attrs.insert("type".into(), "search".into());

        let mut ul = NodeData::new(NodeId(7), NodeKind::Element { tag: "ul".into() });
        ul.parent = Some(NodeId(4));
        ul.attrs.insert("class".into(), "panel-filter-suggestions".into());
        ul.children.push(NodeId(8));

        let mut li = NodeData::new(NodeId(8), NodeKind::Element { tag: "li".into() });
        li.parent = Some(NodeId(7));
        li.children.push(NodeId(9));

        let mut txt = NodeData::new(NodeId(9), NodeKind::Text { content: "Golden Ladybug".into() });
        txt.parent = Some(NodeId(8));

        let nodes = vec![
            Some(root), Some(style_el), Some(css_text), Some(pop), Some(pf),
            Some(sf), Some(inp), Some(ul), Some(li), Some(txt),
        ];
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&nodes, NodeId(0), 800.0, 600.0, &tokens);
        let pop_r = layout.get(NodeId(3)).unwrap().abs_rect;
        let pf_r = layout.get(NodeId(4)).unwrap().abs_rect;
        let sf_r = layout.get(NodeId(5)).unwrap().abs_rect;
        let inp_r = layout.get(NodeId(6)).unwrap().abs_rect;
        let ul_r = layout.get(NodeId(7)).unwrap().abs_rect;
        eprintln!("pop={pop_r:?} pf={pf_r:?} sf={sf_r:?} inp={inp_r:?} ul={ul_r:?}");
        assert!((sf_r.width - 280.0).abs() <= 1.0, "search-field should be 280px wide, got {sf_r:?}");
        assert!((inp_r.width - 280.0).abs() <= 1.0, "input should be 280px wide, got {inp_r:?}");
        assert!((ul_r.width - 280.0).abs() <= 1.0, "suggestions should be 280px wide, got {ul_r:?}");
        assert!(ul_r.y >= sf_r.y + sf_r.height - 0.5, "suggestions should be below search-field, got sf={sf_r:?} ul={ul_r:?}");
    }

    #[test]
    fn activity_row_history_body_stays_expanded_across_flex_basis_and_currency_change() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        for (label, body_extra) in [
            ("flex-1-1-0", "flex: 1 1 0;"),
            ("flex-1-1-auto", "flex: 1 1 auto; align-items: flex-start;"),
            ("flex-1", "flex: 1;"),
        ] {
            let css = format!(
                r#"
                .history-list {{
                    display: flex;
                    flex-direction: column;
                    width: 600px;
                    margin: 0;
                    padding: 0;
                }}
                .history-row {{
                    display: flex;
                    flex-direction: row;
                    align-items: center;
                    gap: 12px;
                    width: 100%;
                    min-width: 0;
                    max-width: 100%;
                    box-sizing: border-box;
                    padding: 10px 12px;
                    border: 0;
                }}
                .history-icon-wrap {{
                    width: 36px;
                    height: 36px;
                    flex: 0 0 36px;
                    flex-shrink: 0;
                }}
                .history-body {{
                    display: flex;
                    flex-direction: column;
                    min-width: 0;
                    gap: 2px;
                    {body_extra}
                }}
                .history-title,
                .history-when {{
                    display: flex;
                    align-items: center;
                    width: 100%;
                    min-width: 0;
                    max-width: 100%;
                    white-space: nowrap;
                    overflow: hidden;
                    text-overflow: ellipsis;
                }}
                .history-title {{
                    font-size: 14px;
                    font-weight: 600;
                }}
                .history-when {{
                    font-size: 12px;
                }}
                .history-amount-block {{
                    display: flex;
                    flex-direction: column;
                    align-items: flex-end;
                    flex-shrink: 0;
                    gap: 2px;
                }}
                .history-amount {{
                    white-space: nowrap;
                    font-size: 14px;
                }}
                "#
            );

            let build_row = |parent: NodeId, base_id: usize, title: &str, when: &str, amount: &str| {
                let mut li = NodeData::new(NodeId(base_id), NodeKind::Element { tag: "li".into() });
                li.parent = Some(parent);
                li.children.push(NodeId(base_id + 1));

                let mut btn = NodeData::new(NodeId(base_id + 1), NodeKind::Element { tag: "button".into() });
                btn.parent = Some(NodeId(base_id));
                btn.attrs.insert("class".into(), "history-row".into());
                btn.children.extend([NodeId(base_id + 2), NodeId(base_id + 3), NodeId(base_id + 8)]);

                let mut icon = NodeData::new(NodeId(base_id + 2), NodeKind::Element { tag: "div".into() });
                icon.parent = Some(NodeId(base_id + 1));
                icon.attrs.insert("class".into(), "history-icon-wrap".into());

                let mut body = NodeData::new(NodeId(base_id + 3), NodeKind::Element { tag: "div".into() });
                body.parent = Some(NodeId(base_id + 1));
                body.attrs.insert("class".into(), "history-body".into());
                body.children.extend([NodeId(base_id + 4), NodeId(base_id + 6)]);

                let mut t_el = NodeData::new(NodeId(base_id + 4), NodeKind::Element { tag: "strong".into() });
                t_el.parent = Some(NodeId(base_id + 3));
                t_el.attrs.insert("class".into(), "history-title".into());
                t_el.children.push(NodeId(base_id + 5));
                let mut t_txt = NodeData::new(NodeId(base_id + 5), NodeKind::Text { content: title.into() });
                t_txt.parent = Some(NodeId(base_id + 4));

                let mut w_el = NodeData::new(NodeId(base_id + 6), NodeKind::Element { tag: "span".into() });
                w_el.parent = Some(NodeId(base_id + 3));
                w_el.attrs.insert("class".into(), "history-when".into());
                w_el.children.push(NodeId(base_id + 7));
                let mut w_txt = NodeData::new(NodeId(base_id + 7), NodeKind::Text { content: when.into() });
                w_txt.parent = Some(NodeId(base_id + 6));

                let mut amt_blk = NodeData::new(NodeId(base_id + 8), NodeKind::Element { tag: "div".into() });
                amt_blk.parent = Some(NodeId(base_id + 1));
                amt_blk.attrs.insert("class".into(), "history-amount-block".into());
                amt_blk.children.push(NodeId(base_id + 9));

                let mut amt = NodeData::new(NodeId(base_id + 9), NodeKind::Element { tag: "span".into() });
                amt.parent = Some(NodeId(base_id + 8));
                amt.attrs.insert("class".into(), "history-amount".into());
                amt.children.push(NodeId(base_id + 10));
                let mut a_txt = NodeData::new(NodeId(base_id + 10), NodeKind::Text { content: amount.into() });
                a_txt.parent = Some(NodeId(base_id + 9));

                vec![li, btn, icon, body, t_el, t_txt, w_el, w_txt, amt_blk, amt, a_txt]
            };

            let mut root = NodeData::new(NodeId(0), NodeKind::Root);
            root.children.extend([NodeId(1), NodeId(3)]);
            let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
            style_el.parent = Some(NodeId(0));
            style_el.children.push(NodeId(2));
            let mut css_text = NodeData::new(NodeId(2), NodeKind::Text { content: css });
            css_text.parent = Some(NodeId(1));
            let mut ul = NodeData::new(NodeId(3), NodeKind::Element { tag: "ul".into() });
            ul.parent = Some(NodeId(0));
            ul.attrs.insert("class".into(), "history-list".into());
            ul.children.extend([NodeId(4), NodeId(15)]);

            let mut nodes: Vec<Option<NodeData>> = vec![Some(root), Some(style_el), Some(css_text), Some(ul)];
            for n in build_row(NodeId(3), 4, "Short", "1m ago", "-$0.06") {
                nodes.push(Some(n));
            }
            for n in build_row(
                NodeId(3),
                15,
                "Sent a very long description that overflows twenty eight chars easily",
                "15m ago",
                "-0.00125 BSV",
            ) {
                nodes.push(Some(n));
            }

            let mut engine = LayoutEngine::new();
            let mut out = ComputedLayout::default();
            engine.compute_into(&nodes, NodeId(0), 800.0, 600.0, &tokens, &mut out);

            let check = |stage: &str, out: &ComputedLayout| {
                let row0_btn = out.get(NodeId(5)).unwrap().abs_rect;
                let row0_body = out.get(NodeId(7)).unwrap().abs_rect;
                let row0_amt = out.get(NodeId(12)).unwrap().abs_rect;
                let row1_btn = out.get(NodeId(16)).unwrap().abs_rect;
                let row1_body = out.get(NodeId(18)).unwrap().abs_rect;
                let row1_amt = out.get(NodeId(23)).unwrap().abs_rect;
                let row0_title = out.get(NodeId(8)).unwrap().abs_rect;
                let row1_title = out.get(NodeId(19)).unwrap().abs_rect;
                eprintln!(
                    "[{label} {stage}] r0: btn={row0_btn:?} body={row0_body:?} title={row0_title:?} amt={row0_amt:?} | r1: btn={row1_btn:?} body={row1_body:?} title={row1_title:?} amt={row1_amt:?}"
                );
                assert!(
                    (row0_amt.x + row0_amt.width - (row0_btn.x + row0_btn.width - 12.0)).abs() <= 1.0,
                    "[{label} {stage}] row0 amount not right-aligned: amt={row0_amt:?} btn={row0_btn:?}"
                );
                assert!(
                    (row1_amt.x + row1_amt.width - (row1_btn.x + row1_btn.width - 12.0)).abs() <= 1.0,
                    "[{label} {stage}] row1 amount not right-aligned: amt={row1_amt:?} btn={row1_btn:?}"
                );
                assert!(
                    row0_body.width >= 300.0,
                    "[{label} {stage}] row0 history-body collapsed: {row0_body:?}"
                );
                assert!(
                    row1_body.width >= 300.0,
                    "[{label} {stage}] row1 history-body collapsed: {row1_body:?}"
                );
                assert!(
                    row0_title.height >= 12.0 && row1_title.height >= 12.0,
                    "[{label} {stage}] title crushed: r0={row0_title:?} r1={row1_title:?}"
                );
            };
            check("initial", &out);

            // Switch currency text on both rows
            if let Some(Some(n)) = nodes.get_mut(14) {
                n.kind = NodeKind::Text { content: "-0.0000125 BSV".into() };
            }
            if let Some(Some(n)) = nodes.get_mut(25) {
                n.kind = NodeKind::Text { content: "-$12.34".into() };
            }
            engine.compute_into(&nodes, NodeId(0), 800.0, 600.0, &tokens, &mut out);
            check("currency-switch", &out);
        }
    }

    #[test]
    fn flex_basis_calc_uses_parent_flex_direction() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let css = r#"
            .row-parent {
                display: flex;
                flex-direction: row;
                width: 400px;
                height: 100px;
            }
            .col-child {
                display: flex;
                flex-direction: column;
                flex: 0 0 calc(50% - 20px);
            }
        "#;
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);
        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(NodeId(2), NodeKind::Text { content: css.into() });
        css_text.parent = Some(NodeId(1));
        let mut parent = NodeData::new(NodeId(3), NodeKind::Element { tag: "div".into() });
        parent.parent = Some(NodeId(0));
        parent.attrs.insert("class".into(), "row-parent".into());
        parent.children.push(NodeId(4));
        let mut child = NodeData::new(NodeId(4), NodeKind::Element { tag: "div".into() });
        child.parent = Some(NodeId(3));
        child.attrs.insert("class".into(), "col-child".into());
        let nodes = vec![Some(root), Some(style_el), Some(css_text), Some(parent), Some(child)];
        let mut engine = LayoutEngine::new();
        let out = engine.compute(&nodes, NodeId(0), 800.0, 600.0, &tokens);
        let child_r = out.get(NodeId(4)).unwrap().abs_rect;
        // 50% of 400px (parent row width) - 20px = 180px (not 50% of 100px height - 20px = 30px)
        assert!(
            (child_r.width - 180.0).abs() <= 0.5,
            "flex-basis calc on column child inside row parent should resolve against row width (180px), got {child_r:?}"
        );
    }

    #[test]
    fn theme_toggle_full_rebuild_clears_stale_taffy_and_preserves_flex_body() {
        let dark = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let light = tokens_for(AeonTheme::Default, AeonMode::Light);
        let make_css = |bg: &str, fg: &str| {
            format!(
                r#"
                .history-list {{
                    display: flex;
                    flex-direction: column;
                    width: 560px;
                    margin: 0;
                    padding: 0;
                }}
                .history-row {{
                    display: flex;
                    flex-direction: row;
                    align-items: center;
                    gap: 12px;
                    width: 100%;
                    min-width: 0;
                    max-width: 100%;
                    box-sizing: border-box;
                    padding: 10px 12px;
                    border: 0;
                    background: {bg};
                    color: {fg};
                }}
                .history-icon-wrap {{
                    width: 36px;
                    height: 36px;
                    flex: 0 0 36px;
                    flex-shrink: 0;
                }}
                .history-body {{
                    display: flex;
                    flex-direction: column;
                    flex: 1 1 0;
                    min-width: 0;
                    gap: 2px;
                }}
                .history-title {{
                    font-size: 14px;
                    font-weight: 600;
                    white-space: nowrap;
                    overflow: hidden;
                    text-overflow: ellipsis;
                }}
                .history-amount-block {{
                    display: flex;
                    flex-direction: column;
                    align-items: flex-end;
                    flex-shrink: 0;
                    gap: 2px;
                }}
                .history-amount {{
                    white-space: nowrap;
                    font-size: 14px;
                }}
                "#
            )
        };
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.extend([NodeId(1), NodeId(3)]);
        let mut style_el = NodeData::new(NodeId(1), NodeKind::Element { tag: "style".into() });
        style_el.parent = Some(NodeId(0));
        style_el.children.push(NodeId(2));
        let mut css_text = NodeData::new(NodeId(2), NodeKind::Text { content: make_css("#111", "#eee") });
        css_text.parent = Some(NodeId(1));
        let mut ul = NodeData::new(NodeId(3), NodeKind::Element { tag: "ul".into() });
        ul.parent = Some(NodeId(0));
        ul.attrs.insert("class".into(), "history-list".into());
        ul.children.push(NodeId(4));
        let mut li = NodeData::new(NodeId(4), NodeKind::Element { tag: "li".into() });
        li.parent = Some(NodeId(3));
        li.children.push(NodeId(5));
        let mut btn = NodeData::new(NodeId(5), NodeKind::Element { tag: "button".into() });
        btn.parent = Some(NodeId(4));
        btn.attrs.insert("class".into(), "history-row".into());
        btn.children.extend([NodeId(6), NodeId(7), NodeId(10)]);
        let mut icon = NodeData::new(NodeId(6), NodeKind::Element { tag: "div".into() });
        icon.parent = Some(NodeId(5));
        icon.attrs.insert("class".into(), "history-icon-wrap".into());
        let mut body = NodeData::new(NodeId(7), NodeKind::Element { tag: "div".into() });
        body.parent = Some(NodeId(5));
        body.attrs.insert("class".into(), "history-body".into());
        body.children.push(NodeId(8));
        let mut title = NodeData::new(NodeId(8), NodeKind::Element { tag: "strong".into() });
        title.parent = Some(NodeId(7));
        title.attrs.insert("class".into(), "history-title".into());
        title.children.push(NodeId(9));
        let mut t_txt = NodeData::new(NodeId(9), NodeKind::Text { content: "Received from $alice".into() });
        t_txt.parent = Some(NodeId(8));
        let mut amt_blk = NodeData::new(NodeId(10), NodeKind::Element { tag: "div".into() });
        amt_blk.parent = Some(NodeId(5));
        amt_blk.attrs.insert("class".into(), "history-amount-block".into());
        amt_blk.children.push(NodeId(11));
        let mut amt = NodeData::new(NodeId(11), NodeKind::Element { tag: "span".into() });
        amt.parent = Some(NodeId(10));
        amt.attrs.insert("class".into(), "history-amount".into());
        amt.children.push(NodeId(12));
        let mut a_txt = NodeData::new(NodeId(12), NodeKind::Text { content: "$12.50".into() });
        a_txt.parent = Some(NodeId(11));

        let mut nodes = vec![
            Some(root), Some(style_el), Some(css_text), Some(ul), Some(li),
            Some(btn), Some(icon), Some(body), Some(title), Some(t_txt),
            Some(amt_blk), Some(amt), Some(a_txt),
        ];

        let mut engine = LayoutEngine::new();
        let mut out = ComputedLayout::default();
        let _ = engine.set_scale_factor(1.25);
        engine.compute_into(&nodes, NodeId(0), 984.0, 652.0, &dark, &mut out);

        // Toggle dark -> light -> dark (forces full_rebuild = true each time).
        for (stage, bg, fg, tokens) in [
            ("light", "#fff", "#111", &light),
            ("dark2", "#111", "#eee", &dark),
        ] {
            if let Some(Some(n)) = nodes.get_mut(2) {
                n.kind = NodeKind::Text { content: make_css(bg, fg) };
            }
            engine.compute_into(&nodes, NodeId(0), 984.0, 652.0, tokens, &mut out);
            let btn_r = out.get(NodeId(5)).unwrap().abs_rect;
            let body_r = out.get(NodeId(7)).unwrap().abs_rect;
            let amt_r = out.get(NodeId(10)).unwrap().abs_rect;
            assert!(
                body_r.width >= 350.0,
                "[{stage}] .history-body collapsed after full_rebuild: body={body_r:?} btn={btn_r:?} amt={amt_r:?}"
            );
            assert!(
                (amt_r.x + amt_r.width - (btn_r.x + btn_r.width - 12.0)).abs() <= 1.0,
                "[{stage}] .history-amount-block not right-aligned: amt={amt_r:?} btn={btn_r:?}"
            );
        }
    }
}
