//! Vello 0.6 GPU scene painter for `aeon-native`.
//!
//! Translates a laid-out [`ComputedLayout`] + arena node slice into a [`vello::Scene`]:
//! - Stable `z_index` child ordering (preserving DOM order for ties)
//! - `Display::None` and `opacity <= 0.0` culling
//! - Rounded box backgrounds, inset borders, and 2px outset focus rings
//! - Clip layers for `Overflow::Hidden` and `Overflow::Scroll`
//! - Parley 0.6 glyph runs via `vello::Scene::draw_glyphs`
//! - Text carets for focused `input`/`textarea` elements
//! - Subtle vertical scrollbar thumbs when `content_height > abs_rect.height`

use std::collections::{HashMap, HashSet};

use kurbo::{Affine, BezPath, Point, Rect as KurboRect, RoundedRect, Shape, Stroke};
use peniko::{BlendMode, Compose, Fill, Gradient as PenikoGradient, Mix};
use vello::Scene;

use crate::style::{Color, Display, Gradient, Overflow, Position, Style, ThemeTokens};
use crate::types::{ComputedLayout, ComputedNode, NodeData, NodeId, Rect};

/// Compositor-only custom Vello paint callback for `<canvas>` / `data-aeon-canvas` nodes.
///
/// Receives `(scene, abs_rect, time_secs, effective_opacity)` without triggering Taffy/Parley/CSS relayout.
pub type CanvasPaintFn = Box<dyn Fn(&mut Scene, crate::types::Rect, f64, f32) + Send + Sync>;

struct PaintExtras<'a> {
    gpu_surfaces: Option<&'a std::collections::HashMap<NodeId, peniko::ImageData>>,
    canvas_painters: Option<&'a std::collections::HashMap<String, CanvasPaintFn>>,
    time_secs: f64,
}

/// Per-frame damage region computed by incremental dirty-region repainting.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum DamageRegion {
    #[default]
    Empty,
    Rect(Rect),
    Full,
}

impl DamageRegion {
    pub fn union_rect(&mut self, rect: Rect) {
        if rect.is_empty() {
            return;
        }
        match self {
            DamageRegion::Empty => *self = DamageRegion::Rect(rect),
            DamageRegion::Rect(existing) => *existing = existing.union(rect),
            DamageRegion::Full => {}
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, DamageRegion::Empty)
    }

    pub fn to_rect(&self, viewport: Rect) -> Option<Rect> {
        match *self {
            DamageRegion::Empty => None,
            DamageRegion::Rect(r) => {
                if viewport.is_empty() {
                    (!r.is_empty()).then_some(r)
                } else {
                    r.intersect(viewport)
                }
            }
            DamageRegion::Full => (!viewport.is_empty()).then_some(viewport),
        }
    }
}

/// Telemetry counters emitted by each [`VelloPainter`] paint pass.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PaintStats {
    /// Number of nodes freshly encoded into Vello commands during the last paint.
    pub nodes_painted: usize,
    /// Number of cached subtrees appended in O(1) without re-encoding paths or glyphs.
    pub subtrees_reused: usize,
    /// Tight logical viewport damage rectangle for the last paint pass, if any.
    pub damage_rect: Option<Rect>,
    /// `true` when the last pass invalidated the whole cache (first frame, theme/scale/viewport change).
    pub full_repaint: bool,
}

struct CachedSubtree {
    scene: Scene,
    self_fingerprint: u64,
    subtree_fingerprint: u64,
    origin: (f32, f32),
    visual_bounds: Rect,
    clip_independent: bool,
    clip_key: Option<[i32; 4]>,
    painted_images: Vec<(NodeId, u32, u32)>,
    fixed_descendants: Vec<(NodeId, f32)>,
    has_dynamic_content: bool,
    has_sticky_or_fixed: bool,
}

/// Reusable Vello 0.6 scene builder with GPUI-inspired incremental dirty-region repainting
/// and retained per-subtree scene caching.
#[derive(Default)]
pub struct VelloPainter {
    scene: Scene,
    dirty: bool,
    painted_images: Vec<(NodeId, u32, u32)>,
    gpu_surfaces: HashMap<NodeId, peniko::ImageData>,
    canvas_painters: HashMap<String, CanvasPaintFn>,
    time_secs: f64,
    node_cache: HashMap<NodeId, CachedSubtree>,
    dirty_nodes: HashSet<NodeId>,
    full_invalidate: bool,
    last_tokens_hash: u64,
    last_scale_bits: u32,
    last_viewport: (u32, u32),
    last_damage: Option<Rect>,
    stats: PaintStats,
}

impl VelloPainter {
    /// Create a new painter marked dirty so the first frame always paints.
    pub fn new() -> Self {
        Self {
            scene: Scene::new(),
            dirty: true,
            painted_images: Vec::new(),
            gpu_surfaces: HashMap::new(),
            canvas_painters: HashMap::new(),
            time_secs: 0.0,
            node_cache: HashMap::new(),
            dirty_nodes: HashSet::new(),
            full_invalidate: true,
            last_tokens_hash: 0,
            last_scale_bits: 0,
            last_viewport: (0, 0),
            last_damage: None,
            stats: PaintStats::default(),
        }
    }

    /// Register a compositor-only Vello paint callback for nodes with `data-aeon-canvas="<name>"`
    /// or `<canvas id="<name>">`.
    pub fn register_canvas_painter<F>(&mut self, name: impl Into<String>, painter: F)
    where
        F: Fn(&mut Scene, crate::types::Rect, f64, f32) + Send + Sync + 'static,
    {
        self.canvas_painters.insert(name.into(), Box::new(painter));
        self.invalidate_all();
    }

    /// Remove a previously registered canvas painter.
    pub fn unregister_canvas_painter(&mut self, name: &str) {
        if self.canvas_painters.remove(name).is_some() {
            self.invalidate_all();
        }
    }

    /// Returns `true` if at least one compositor-only canvas painter is registered.
    pub fn has_canvas_painters(&self) -> bool {
        !self.canvas_painters.is_empty()
    }

    /// Advance the compositor clock for canvas painters and mark the scene dirty for repaint
    /// without invalidating layout or non-canvas subtrees.
    pub fn set_time_secs(&mut self, time_secs: f64) {
        self.time_secs = time_secs;
        self.dirty = true;
    }

    /// Update the set of Vello-registered GPU textures to composite into matching nodes.
    pub fn set_gpu_surfaces(&mut self, surfaces: HashMap<NodeId, peniko::ImageData>) {
        for &id in self.gpu_surfaces.keys().chain(surfaces.keys()) {
            self.dirty_nodes.insert(id);
        }
        self.gpu_surfaces = surfaces;
        self.dirty = true;
    }

    /// Mark a single node as needing incremental repaint.
    pub fn invalidate_node(&mut self, id: NodeId) {
        self.dirty_nodes.insert(id);
        self.dirty = true;
    }

    /// Mark multiple nodes as needing incremental repaint.
    pub fn invalidate_nodes(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        self.dirty_nodes.extend(ids);
        self.dirty = true;
    }

    /// Invalidate the entire retained subtree cache so the next paint re-verifies all nodes.
    pub fn invalidate_all(&mut self) {
        self.full_invalidate = true;
        self.dirty_nodes.clear();
        self.dirty = true;
    }

    /// Mark the cached scene as needing a repaint (verifies changed subtrees incrementally).
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Returns `true` if the scene has been marked dirty since the last paint.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Tight logical viewport damage rectangle from the last paint pass.
    pub fn last_damage(&self) -> Option<Rect> {
        self.last_damage
    }

    /// Telemetry from the last paint pass (freshly painted nodes vs reused cached subtrees).
    pub fn paint_stats(&self) -> PaintStats {
        self.stats
    }

    /// Borrow the underlying [`vello::Scene`].
    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Raster image mip dimensions `(node_id, width, height)` emitted during the last paint.
    pub fn painted_images(&self) -> &[(NodeId, u32, u32)] {
        &self.painted_images
    }

    /// Mutably borrow the underlying [`vello::Scene`].
    pub fn scene_mut(&mut self) -> &mut Scene {
        &mut self.scene
    }

    /// Paint the tree incrementally from `root`, reusing clean cached subtrees, clear the dirty flag, and return the scene.
    pub fn paint(
        &mut self,
        nodes: &[Option<NodeData>],
        root: NodeId,
        layout: &ComputedLayout,
        tokens: &ThemeTokens,
    ) -> &Scene {
        self.paint_scaled(nodes, root, layout, tokens, 1.0)
    }

    /// Paint the tree incrementally using `scale_factor` so downscaled raster images choose
    /// an anti-aliased mip level matching physical display pixels.
    pub fn paint_scaled(
        &mut self,
        nodes: &[Option<NodeData>],
        root: NodeId,
        layout: &ComputedLayout,
        tokens: &ThemeTokens,
        scale_factor: f32,
    ) -> &Scene {
        let empty = HashSet::new();
        self.paint_incremental(nodes, root, layout, tokens, scale_factor, &empty, false, true)
    }

    /// GPUI-inspired incremental dirty-region repaint.
    ///
    /// - When `verify_all_fingerprints == false` (pure paint-only frame: focus/hover/caret/scroll/canvas),
    ///   clean subtrees outside `dirty_nodes`'s ancestor chains are appended in O(1) without walking children.
    /// - When `verify_all_fingerprints == true` (post-relayout frame), every node verifies its cheap
    ///   fingerprint while still reusing unchanged subtrees' retained [`vello::Scene`] command streams.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_incremental(
        &mut self,
        nodes: &[Option<NodeData>],
        root: NodeId,
        layout: &ComputedLayout,
        tokens: &ThemeTokens,
        scale_factor: f32,
        dirty_nodes: &HashSet<NodeId>,
        full_dirty: bool,
        verify_all_fingerprints: bool,
    ) -> &Scene {
        let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let tokens_hash = hash_tokens(tokens);
        let scale_bits = sf.to_bits();
        let viewport_key = (
            layout.viewport_width.to_bits(),
            layout.viewport_height.to_bits(),
        );
        let global_invalidation = full_dirty
            || self.full_invalidate
            || self.node_cache.is_empty()
            || tokens_hash != self.last_tokens_hash
            || scale_bits != self.last_scale_bits
            || viewport_key != self.last_viewport;

        self.full_invalidate = false;
        self.last_tokens_hash = tokens_hash;
        self.last_scale_bits = scale_bits;
        self.last_viewport = viewport_key;

        let mut combined_dirty = std::mem::take(&mut self.dirty_nodes);
        combined_dirty.extend(dirty_nodes.iter().copied());

        let mut dirty_ancestors = HashSet::new();
        if !global_invalidation {
            for &nid in &combined_dirty {
                let mut cur = Some(nid);
                let mut hops = 0usize;
                while let Some(id) = cur {
                    if hops >= nodes.len() || !dirty_ancestors.insert(id) {
                        break;
                    }
                    cur = nodes.get(id.0).and_then(Option::as_ref).and_then(|n| n.parent);
                    hops += 1;
                }
            }
        }

        let mut damage = if global_invalidation {
            DamageRegion::Full
        } else {
            DamageRegion::Empty
        };

        // Evict removed or newly-hidden nodes from the cache and record their old bounds as damaged.
        if global_invalidation {
            self.node_cache.clear();
        } else {
            self.node_cache.retain(|&id, entry| {
                let alive_and_visible = nodes.get(id.0).and_then(Option::as_ref).is_some()
                    && layout
                        .get(id)
                        .is_some_and(|c| c.style.display != Display::None && !c.style.visibility_hidden);
                if !alive_and_visible {
                    damage.union_rect(entry.visual_bounds);
                }
                alive_and_visible
            });
        }

        let viewport_rect = Rect::new(0.0, 0.0, layout.viewport_width, layout.viewport_height);
        let initial_clip = if layout.viewport_width > 0.0 && layout.viewport_height > 0.0 {
            Some(KurboRect::new(
                0.0,
                0.0,
                layout.viewport_width as f64,
                layout.viewport_height as f64,
            ))
        } else {
            None
        };
        let extras = PaintExtras {
            gpu_surfaces: Some(&self.gpu_surfaces),
            canvas_painters: Some(&self.canvas_painters),
            time_secs: self.time_secs,
        };

        let mut stats = PaintStats {
            nodes_painted: 0,
            subtrees_reused: 0,
            damage_rect: None,
            full_repaint: global_invalidation,
        };
        self.scene.reset();
        self.painted_images.clear();

        let mut fixed = Vec::new();
        let mut ctx = IncrementalPaintCtx {
            cache: &mut self.node_cache,
            dirty_ancestors: &dirty_ancestors,
            verify_all: global_invalidation || verify_all_fingerprints,
            tokens_hash,
            damage: &mut damage,
            stats: &mut stats,
        };
        paint_node_cached(
            &mut self.scene,
            nodes,
            root,
            layout,
            tokens,
            1.0,
            sf,
            false,
            initial_clip,
            &mut self.painted_images,
            &extras,
            Some(&mut fixed),
            &mut ctx,
        );
        if !fixed.is_empty() {
            fixed.sort_by_key(|(id, _)| layout.get(*id).map_or(0, |c| c.style.z_index));
            for (fid, opacity) in fixed {
                paint_node_cached(
                    &mut self.scene,
                    nodes,
                    fid,
                    layout,
                    tokens,
                    opacity,
                    sf,
                    false,
                    initial_clip,
                    &mut self.painted_images,
                    &extras,
                    None,
                    &mut ctx,
                );
            }
        }

        let damage_rect = damage.to_rect(viewport_rect);
        stats.damage_rect = damage_rect;
        self.last_damage = damage_rect;
        self.stats = stats;
        self.dirty = false;
        &self.scene
    }
}

/// Paint the laid-out scene tree rooted at `root` into `scene`.
pub fn paint_scene(
    scene: &mut Scene,
    nodes: &[Option<NodeData>],
    root: NodeId,
    layout: &ComputedLayout,
    tokens: &ThemeTokens,
) {
    paint_scene_scaled(scene, nodes, root, layout, tokens, 1.0);
}

/// Paint the laid-out scene tree rooted at `root` into `scene` for the given HiDPI `scale_factor`.
pub fn paint_scene_scaled(
    scene: &mut Scene,
    nodes: &[Option<NodeData>],
    root: NodeId,
    layout: &ComputedLayout,
    tokens: &ThemeTokens,
    scale_factor: f32,
) {
    let sf = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
    let initial_clip = if layout.viewport_width > 0.0 && layout.viewport_height > 0.0 {
        Some(KurboRect::new(
            0.0,
            0.0,
            layout.viewport_width as f64,
            layout.viewport_height as f64,
        ))
    } else {
        None
    };
    let extras = PaintExtras {
        gpu_surfaces: None,
        canvas_painters: None,
        time_secs: 0.0,
    };
    let mut fixed = Vec::new();
    paint_node(scene, nodes, root, layout, tokens, 1.0, sf, false, initial_clip, None, &extras, Some(&mut fixed));
    if !fixed.is_empty() {
        fixed.sort_by_key(|(id, _)| layout.get(*id).map_or(0, |c| c.style.z_index));
        for (fid, opacity) in fixed {
            paint_node(scene, nodes, fid, layout, tokens, opacity, sf, false, initial_clip, None, &extras, None);
        }
    }
}

#[inline]
fn intersect_kurbo_rect(a: KurboRect, b: KurboRect) -> Option<KurboRect> {
    let x0 = a.x0.max(b.x0);
    let y0 = a.y0.max(b.y0);
    let x1 = a.x1.min(b.x1);
    let y1 = a.y1.min(b.y1);
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some(KurboRect::new(x0, y0, x1, y1))
    }
}

fn collect_fixed_in_culled_subtree(
    nodes: &[Option<NodeData>],
    node_id: NodeId,
    layout: &ComputedLayout,
    parent_opacity: f32,
    fixed_nodes: &mut Vec<(NodeId, f32)>,
) {
    let Some(node) = nodes.get(node_id.0).and_then(|s| s.as_ref()) else {
        return;
    };
    let Some(computed) = layout.get(node_id) else {
        return;
    };
    if computed.style.display == Display::None || computed.style.visibility_hidden {
        return;
    }
    let eff = (parent_opacity * computed.style.opacity).clamp(0.0, 1.0);
    if eff <= 0.0 {
        return;
    }
    for &cid in &node.children {
        if let Some(c) = layout.get(cid) {
            if c.style.position == crate::style::Position::Fixed {
                fixed_nodes.push((cid, eff));
                continue;
            }
        }
        collect_fixed_in_culled_subtree(nodes, cid, layout, eff, fixed_nodes);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_node(
    scene: &mut Scene,
    nodes: &[Option<NodeData>],
    node_id: NodeId,
    layout: &ComputedLayout,
    tokens: &ThemeTokens,
    parent_opacity: f32,
    scale_factor: f32,
    transformed: bool,
    clip: Option<KurboRect>,
    mut painted_images: Option<&mut Vec<(NodeId, u32, u32)>>,
    extras: &PaintExtras<'_>,
    mut fixed_nodes: Option<&mut Vec<(NodeId, f32)>>,
) {
    if let Some(computed) = layout.get(node_id) {
        if computed.style.display == Display::None || computed.style.visibility_hidden {
            return;
        }
        if computed.style.position == crate::style::Position::Fixed {
            if let Some(list) = fixed_nodes.as_deref_mut() {
                list.push((node_id, parent_opacity));
                return;
            }
        }
    }
    let transform = layout.get(node_id).and_then(|c| c.style.transform);
    if let Some(tr) = transform.filter(|tr| !tr.is_identity()) {
        let r = layout.get(node_id).unwrap().abs_rect;
        let length = |l: crate::style::Length, size: f32| l.resolve(size).unwrap_or(0.);
        let center = (
            r.x as f64 + r.width as f64 / 2.,
            r.y as f64 + r.height as f64 / 2.,
        );
        let tx = length(tr.translate_x, r.width);
        let ty = length(tr.translate_y, r.height);
        let affine = Affine::translate((tx as f64, ty as f64))
            * Affine::translate(center)
            * Affine::rotate(tr.rotate_deg.to_radians() as f64)
            * Affine::scale_non_uniform(tr.scale_x as f64, tr.scale_y as f64)
            * Affine::translate((-center.0, -center.1));
        let child_scale = scale_factor * tr.scale_x.abs().max(tr.scale_y.abs()).max(0.01);
        let child_transformed = transformed
            || tr.rotate_deg.abs() > 0.001
            || (tr.scale_x - 1.0).abs() > 0.001
            || (tr.scale_y - 1.0).abs() > 0.001
            || !is_physical_pixel_aligned(tx, ty, scale_factor);
        let mut child_scene = Scene::new();
        paint_node_contents(
            &mut child_scene,
            nodes,
            node_id,
            layout,
            tokens,
            parent_opacity,
            child_scale,
            child_transformed,
            None,
            painted_images.as_deref_mut(),
            extras,
            fixed_nodes,
        );
        scene.append(&child_scene, Some(affine));
    } else {
        paint_node_contents(
            scene,
            nodes,
            node_id,
            layout,
            tokens,
            parent_opacity,
            scale_factor,
            transformed,
            clip,
            painted_images,
            extras,
            fixed_nodes,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_node_contents(
    scene: &mut Scene,
    nodes: &[Option<NodeData>],
    node_id: NodeId,
    layout: &ComputedLayout,
    tokens: &ThemeTokens,
    parent_opacity: f32,
    scale_factor: f32,
    transformed: bool,
    clip: Option<KurboRect>,
    mut painted_images: Option<&mut Vec<(NodeId, u32, u32)>>,
    extras: &PaintExtras<'_>,
    mut fixed_nodes: Option<&mut Vec<(NodeId, f32)>>,
) {
    let Some(node) = nodes.get(node_id.0).and_then(|slot| slot.as_ref()) else {
        return;
    };
    let Some(computed) = layout.get(node_id) else {
        return;
    };

    let style = &computed.style;
    if style.display == Display::None || style.visibility_hidden {
        return;
    }

    let effective_opacity = (parent_opacity * style.opacity).clamp(0.0, 1.0);
    if effective_opacity <= 0.0 {
        return;
    }

    if style.display == Display::Contents {
        let needs_z_sort = node.children.len() > 1
            && node
                .children
                .iter()
                .any(|&cid| layout.get(cid).is_some_and(|c| c.style.z_index != 0));
        if !needs_z_sort {
            for &child_id in &node.children {
                paint_node(
                    scene,
                    nodes,
                    child_id,
                    layout,
                    tokens,
                    effective_opacity,
                    scale_factor,
                    transformed,
                    clip,
                    painted_images.as_deref_mut(),
                    extras,
                    fixed_nodes.as_deref_mut(),
                );
            }
        } else {
            let mut ordered = node.children.clone();
            ordered.sort_by_key(|&cid| layout.get(cid).map_or(0, |c| c.style.z_index));
            for child_id in ordered {
                paint_node(
                    scene,
                    nodes,
                    child_id,
                    layout,
                    tokens,
                    effective_opacity,
                    scale_factor,
                    transformed,
                    clip,
                    painted_images.as_deref_mut(),
                    extras,
                    fixed_nodes.as_deref_mut(),
                );
            }
        }
        return;
    }

    let r = computed.abs_rect;
    let has_area = r.width > 0.0 && r.height > 0.0;
    let rect = KurboRect::new(
        r.x as f64,
        r.y as f64,
        (r.x + r.width) as f64,
        (r.y + r.height) as f64,
    );
    let clips = matches!(style.overflow_x, Overflow::Hidden | Overflow::Scroll)
        || matches!(style.overflow_y, Overflow::Hidden | Overflow::Scroll);
    let mut outset_l = 0.0_f64;
    let mut outset_t = 0.0_f64;
    let mut outset_r = 0.0_f64;
    let mut outset_b = 0.0_f64;
    for shadow in &style.box_shadows {
        if !shadow.inset {
            let pad = shadow.spread.max(0.0) as f64 + shadow.blur.max(0.0) as f64 * 1.5;
            outset_l = outset_l.max(pad - shadow.offset_x as f64);
            outset_t = outset_t.max(pad - shadow.offset_y as f64);
            outset_r = outset_r.max(pad + shadow.offset_x as f64);
            outset_b = outset_b.max(pad + shadow.offset_y as f64);
        }
    }
    if style.outline_width > 0.0 {
        let o = (style.outline_offset + style.outline_width).max(0.0) as f64;
        outset_l = outset_l.max(o);
        outset_t = outset_t.max(o);
        outset_r = outset_r.max(o);
        outset_b = outset_b.max(o);
    }
    if node.focused {
        outset_l = outset_l.max(4.0);
        outset_t = outset_t.max(4.0);
        outset_r = outset_r.max(4.0);
        outset_b = outset_b.max(4.0);
    }
    let visual_rect = KurboRect::new(
        rect.x0 - outset_l,
        rect.y0 - outset_t,
        rect.x1 + outset_r,
        rect.y1 + outset_b,
    );
    let self_visible = clip.is_none_or(|c| intersect_kurbo_rect(c, visual_rect).is_some());
    let child_clip = if clips {
        match clip {
            Some(c) => intersect_kurbo_rect(c, rect),
            None => Some(rect),
        }
    } else {
        clip
    };
    if clips && child_clip.is_none() && !self_visible {
        if let Some(list) = fixed_nodes.as_deref_mut() {
            collect_fixed_in_culled_subtree(nodes, node_id, layout, parent_opacity, list);
        }
        return;
    }
    let paint_self = has_area && self_visible;
    let max_radius = (r.width.min(r.height) * 0.5).max(0.0) as f64;
    let radius = (style.border_radius.max(0.0) as f64).min(max_radius);
    let radii = style
        .corner_radii
        .map(|radii| {
            radii.map(|l| {
                let n = l.resolve(r.width.min(r.height)).unwrap_or(0.);
                (n.max(0.) as f64).min(max_radius)
            })
        })
        .unwrap_or([radius; 4]);
    let rrect = RoundedRect::from_rect(rect, (radii[0], radii[1], radii[2], radii[3]));
    let pushed_clip_path = if has_area {
        if let Some(cp) = &style.clip_path {
            if let Some(path) = build_clip_path(cp, r) {
                scene.push_clip_layer(Affine::IDENTITY, &path);
                true
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    for shadow in &style.box_shadows {
        if !shadow.inset && paint_self {
            let spread = shadow.spread as f64;
            let shadow_rect = KurboRect::new(
                rect.x0 + shadow.offset_x as f64 - spread,
                rect.y0 + shadow.offset_y as f64 - spread,
                rect.x1 + shadow.offset_x as f64 + spread,
                rect.y1 + shadow.offset_y as f64 + spread,
            );
            if shadow_rect.x1 > shadow_rect.x0 && shadow_rect.y1 > shadow_rect.y0 {
                let max_shadow_radius =
                    (shadow_rect.width().min(shadow_rect.height()) * 0.5).max(0.0);
                let shadow_radius = if radius > 0.0 {
                    (radius + spread).clamp(0.0, max_shadow_radius)
                } else {
                    0.0
                };
                scene.draw_blurred_rounded_rect(
                    Affine::IDENTITY,
                    shadow_rect,
                    apply_opacity(shadow.color, effective_opacity).to_peniko(),
                    shadow_radius,
                    shadow.blur.max(0.) as f64 / 2.,
                );
            }
        }
    }

    // 1. Background fill (solid color + multi-stop linear/radial gradient)
    if paint_self {
        if let Some(bg) = style.background {
            let color = apply_opacity(bg, effective_opacity);
            if color.a > 0 {
                scene.fill(
                    Fill::NonZero,
                    Affine::IDENTITY,
                    color.to_peniko(),
                    None,
                    &rrect,
                );
            }
        }
        if let Some(grad) = &style.background_gradient {
            paint_gradient(scene, rect, &rrect, grad, effective_opacity);
        }
        if style.backdrop_blur > 0.0 {
            paint_frosted_backdrop(scene, rect, &rrect, style.backdrop_blur, effective_opacity);
        }
        for shadow in &style.box_shadows {
            if shadow.inset {
                paint_inset_shadow(scene, rect, &rrect, radius, shadow, effective_opacity);
            }
        }
    }

    // 2. Border stroke (inset by half stroke width so it stays inside the box)
    if paint_self {
        paint_borders(scene, rect, &rrect, radii, style, effective_opacity);
    }

    // 2b. CSS outline (painted outside the border box without affecting layout)
    if paint_self && style.outline_width > 0.0 {
        if let Some(outline_color) = style.outline_color {
            let color = apply_opacity(outline_color, effective_opacity);
            if color.a > 0 {
                let ow = style.outline_width as f64;
                let outset = style.outline_offset as f64 + ow * 0.5;
                let outline_rect = KurboRect::new(
                    rect.x0 - outset,
                    rect.y0 - outset,
                    rect.x1 + outset,
                    rect.y1 + outset,
                );
                let outline_rrect = RoundedRect::from_rect(outline_rect, (radius + outset).max(0.0));
                scene.stroke(
                    &Stroke::new(ow),
                    Affine::IDENTITY,
                    color.to_peniko(),
                    None,
                    &outline_rrect,
                );
            }
        }
    }

    // 3. Focus ring (2px outset) — always for text inputs, and for keyboard-focused
    // non-text interactive controls unless CSS already paints an explicit box-shadow.
    let show_focus_ring = paint_self
        && node.focused
        && (node.is_text_input()
            || (node.focus_visible && node.is_focusable() && style.box_shadows.is_empty()));
    if show_focus_ring {
        let ring_color = apply_opacity(tokens.focus_ring, effective_opacity);
        if ring_color.a > 0 {
            const OUTSET: f64 = 2.0;
            let ring_rect = KurboRect::new(
                rect.x0 - OUTSET,
                rect.y0 - OUTSET,
                rect.x1 + OUTSET,
                rect.y1 + OUTSET,
            );
            let ring_rrect = RoundedRect::from_rect(ring_rect, radius + OUTSET);
            scene.stroke(
                &Stroke::new(2.0),
                Affine::IDENTITY,
                ring_color.to_peniko(),
                None,
                &ring_rrect,
            );
        }
    }

    // 4. Clip layer for hidden / scrollable overflow
    if clips && child_clip.is_none() {
        if let Some(list) = fixed_nodes.as_deref_mut() {
            collect_fixed_in_culled_subtree(nodes, node_id, layout, parent_opacity, list);
        }
        return;
    }
    if clips {
        scene.push_clip_layer(Affine::IDENTITY, &rrect);
    }

    // Validated predecoded pixels. Always clip cover/fill media to its rounded
    // viewport; ancestor clips and opacity still apply.
    if paint_self {
        if let Some(image) = &node.image {
            scene.push_clip_layer(Affine::IDENTITY, &rrect);
            let mut image = image.clone();
            if let Some(fit) = style.object_fit {
                image.fit = fit;
            }
            let (data, transform) = image.sample_for_rect(r, scale_factor);
            let brush = peniko::ImageBrush::new(data.clone())
                .with_quality(image.quality)
                .with_alpha(effective_opacity);
            scene.draw_image(&brush, transform);
            if let Some(record) = painted_images.as_deref_mut() {
                record.push((node_id, data.width, data.height));
            }
            scene.pop_layer();
        }
        if let Some(surface_img) = extras.gpu_surfaces.and_then(|map| map.get(&node_id)) {
            scene.push_clip_layer(Affine::IDENTITY, &rrect);
            let sx = f64::from(r.width) / f64::from(surface_img.width.max(1));
            let sy = f64::from(r.height) / f64::from(surface_img.height.max(1));
            let transform = Affine::translate((f64::from(r.x), f64::from(r.y)))
                * Affine::scale_non_uniform(sx, sy);
            let brush = peniko::ImageBrush::new(surface_img.clone())
                .with_quality(peniko::ImageQuality::Medium)
                .with_alpha(effective_opacity);
            scene.draw_image(&brush, transform);
            scene.pop_layer();
        }
    }

    if self_visible && node.tag() == Some("svg") {
        crate::svg::paint(scene, nodes, node_id, r, style.text_color.unwrap_or(tokens.text), effective_opacity);
    }
    if paint_self {
        if let Some(painters) = extras.canvas_painters {
            let canvas_key = node
                .attr("data-aeon-canvas")
                .or_else(|| (node.tag() == Some("canvas")).then(|| node.attr("id")).flatten());
            if let Some(painter) = canvas_key.and_then(|k| painters.get(k)) {
                scene.push_clip_layer(Affine::IDENTITY, &rrect);
                painter(scene, r, extras.time_secs, effective_opacity);
                scene.pop_layer();
            }
        }
    }

    // 5. Shaped Parley text glyphs (abs_rect already includes ancestor scroll offsets)
    if self_visible && (node.text().is_some() || node.is_text_input()) {
        if let Some(text_layout) = layout.text_layouts.get(&node_id) {
        let border = if node.is_text_input() {
            style.border_edges()
        } else {
            crate::style::Edges::ZERO
        };
        let origin_x = (r.x + style.padding.left + border.left) as f64;
        let origin_y = (r.y + style.padding.top + border.top) as f64;
        let text_clip = if clips { child_clip } else { clip };
        if let Some(carousel) = layout
            .text_carousels
            .get(&node_id)
            .filter(|c| matches!(c.state, aeon_core::TextOverflowState::Carousel | aeon_core::TextOverflowState::Paused))
        {
            let offset = layout.carousel_offsets.get(&node_id).copied().unwrap_or(0.0) as f64;
            let cycle_px = (carousel.text_width + carousel.gap_px) as f64;
            if let Some(range) = node.text_selection {
                paint_byte_range_selection(scene, text_layout, range, (origin_x - offset, origin_y), tokens, effective_opacity);
            }
            let mut paint_carousel = |x: f64| {
                paint_text_layout(
                    scene,
                    text_layout,
                    x,
                    origin_y,
                    effective_opacity,
                    scale_factor,
                    text_clip,
                    transformed,
                    style.text_underline,
                    style.text_strikethrough,
                );
            };
            paint_carousel(origin_x - offset);
            if offset > 0.0 || carousel.state == aeon_core::TextOverflowState::Carousel {
                paint_carousel(origin_x - offset + cycle_px);
            }
        } else {
            if node.focused && node.is_text_input() && node.selection_range().is_some() {
                paint_text_selection(
                    scene,
                    node,
                    text_layout,
                    origin_x,
                    origin_y,
                    tokens,
                    effective_opacity,
                );
            } else if let Some(range) = node.text_selection {
                paint_byte_range_selection(
                    scene,
                    text_layout,
                    range,
                    (origin_x, origin_y),
                    tokens,
                    effective_opacity,
                );
            }
            paint_text_layout(
                scene,
                text_layout,
                origin_x,
                origin_y,
                effective_opacity,
                scale_factor,
                text_clip,
                transformed,
                style.text_underline,
                style.text_strikethrough,
            );
        }
        if node.is_text_input() {
            paint_ime_preedit_underline(
                scene,
                node,
                text_layout,
                origin_x,
                origin_y,
                tokens,
                effective_opacity,
            );
        }
        }
    }

    // 6. Text caret for focused input / textarea
    if node.focused
        && node.is_text_input()
        && node
            .preedit
            .as_ref()
            .is_none_or(|preedit| preedit.cursor.is_some())
    {
        paint_caret(
            scene,
            node,
            computed,
            layout.text_layouts.get(&node_id),
            tokens,
            effective_opacity,
        );
    }

    // 7. Children sorted by z_index (stable sort preserves DOM order for ties)
    let needs_z_sort = node.children.len() > 1
        && node.children.iter().any(|&cid| layout.get(cid).is_some_and(|c| c.style.z_index != 0));
    if !needs_z_sort {
        for &child_id in &node.children {
            paint_node(
                scene,
                nodes,
                child_id,
                layout,
                tokens,
                effective_opacity,
                scale_factor,
                transformed,
                child_clip,
                painted_images.as_deref_mut(),
                extras,
                fixed_nodes.as_deref_mut(),
            );
        }
    } else {
        let mut ordered = node.children.clone();
        ordered.sort_by_key(|&cid| layout.get(cid).map_or(0, |c| c.style.z_index));
        for child_id in ordered {
            paint_node(
                scene,
                nodes,
                child_id,
                layout,
                tokens,
                effective_opacity,
                scale_factor,
                transformed,
                child_clip,
                painted_images.as_deref_mut(),
                extras,
                fixed_nodes.as_deref_mut(),
            );
        }
    }

    // 8. Subtle vertical scrollbar thumb for Overflow::Scroll when content overflows
    if paint_self
        && !style.scrollbar_hidden
        && style.overflow_y == Overflow::Scroll
        && computed.content_height > r.height
    {
        paint_vertical_scrollbar(scene, node, computed, tokens, effective_opacity);
    }

    if clips {
        scene.pop_layer();
    }
    if pushed_clip_path {
        scene.pop_layer();
    }
}

fn build_clip_path(cp: &crate::style::ClipPath, r: crate::types::Rect) -> Option<BezPath> {
    match cp {
        crate::style::ClipPath::Inset { top, right, bottom, left, radius } => {
            let t = top.resolve(r.height).unwrap_or(0.0);
            let ri = right.resolve(r.width).unwrap_or(0.0);
            let b = bottom.resolve(r.height).unwrap_or(0.0);
            let l = left.resolve(r.width).unwrap_or(0.0);
            let x0 = (r.x + l) as f64;
            let y0 = (r.y + t) as f64;
            let x1 = (r.x + r.width - ri).max(r.x + l) as f64;
            let y1 = (r.y + r.height - b).max(r.y + t) as f64;
            Some(RoundedRect::new(x0, y0, x1, y1, *radius as f64).to_path(0.1))
        }
        crate::style::ClipPath::Circle { radius, cx, cy } => {
            let cx_v = r.x + cx.resolve(r.width).unwrap_or(r.width * 0.5);
            let cy_v = r.y + cy.resolve(r.height).unwrap_or(r.height * 0.5);
            let diag = (r.width * r.width + r.height * r.height).sqrt() / std::f32::consts::SQRT_2;
            let rad = radius
                .and_then(|l| l.resolve(diag))
                .unwrap_or_else(|| r.width.min(r.height) * 0.5)
                .max(0.0);
            Some(kurbo::Circle::new((cx_v as f64, cy_v as f64), rad as f64).to_path(0.1))
        }
        crate::style::ClipPath::Ellipse { rx, ry, cx, cy } => {
            let cx_v = r.x + cx.resolve(r.width).unwrap_or(r.width * 0.5);
            let cy_v = r.y + cy.resolve(r.height).unwrap_or(r.height * 0.5);
            let rx_v = rx.and_then(|l| l.resolve(r.width)).unwrap_or(r.width * 0.5).max(0.0);
            let ry_v = ry.and_then(|l| l.resolve(r.height)).unwrap_or(r.height * 0.5).max(0.0);
            Some(kurbo::Ellipse::new((cx_v as f64, cy_v as f64), (rx_v as f64, ry_v as f64), 0.0).to_path(0.1))
        }
        crate::style::ClipPath::Polygon(pts) => {
            if pts.len() < 3 {
                return None;
            }
            let mut path = BezPath::new();
            for (i, (lx, ly)) in pts.iter().enumerate() {
                let px = (r.x + lx.resolve(r.width).unwrap_or(0.0)) as f64;
                let py = (r.y + ly.resolve(r.height).unwrap_or(0.0)) as f64;
                if i == 0 {
                    path.move_to((px, py));
                } else {
                    path.line_to((px, py));
                }
            }
            path.close_path();
            Some(path)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_text_layout(
    scene: &mut Scene,
    text_layout: &parley::Layout<[u8; 4]>,
    origin_x: f64,
    origin_y: f64,
    opacity: f32,
    scale_factor: f32,
    clip: Option<KurboRect>,
    transformed: bool,
    underline: bool,
    strikethrough: bool,
) {
    crate::text_raster::paint_crisp_text_layout(
        scene,
        text_layout,
        origin_x,
        origin_y,
        opacity,
        scale_factor,
        clip,
        transformed,
        underline,
        strikethrough,
    );
}

/// Compute the exact caret rectangle in logical viewport coordinates for a text input.
/// Shared by native caret painting and OS IME candidate window positioning (`set_ime_cursor_area`).
pub fn caret_rect(
    node: &NodeData,
    computed: &ComputedNode,
    text_layout: Option<&parley::Layout<[u8; 4]>>,
) -> Rect {
    let style = &computed.style;
    let r = computed.abs_rect;
    let border = style.border_edges();
    let origin_x = r.x + style.padding.left + border.left;
    let origin_y = r.y + style.padding.top + border.top;
    let caret_width = 1.5_f32;

    if let Some(layout) = text_layout {
        let byte_idx = node.input_display_caret();
        let cursor =
            parley::Cursor::from_byte_index(layout, byte_idx, parley::Affinity::Downstream);
        let bb = cursor.geometry(layout, caret_width);
        let height = ((bb.y1 - bb.y0) as f32).max(style.font_size);
        Rect::new(
            origin_x + bb.x0 as f32,
            origin_y + bb.y0 as f32,
            caret_width,
            height,
        )
    } else {
        let inner_h = (r.height - style.padding.top - style.padding.bottom).max(0.0);
        let line_h = (style.font_size * style.line_height).max(style.font_size);
        let caret_h = if inner_h > 0.0 {
            line_h.min(inner_h)
        } else {
            line_h
        };
        let y0 = if node.tag() == Some("input") && inner_h > caret_h {
            origin_y + (inner_h - caret_h) * 0.5
        } else {
            origin_y
        };
        Rect::new(origin_x, y0, caret_width, caret_h)
    }
}

fn paint_text_selection(
    scene: &mut Scene,
    node: &NodeData,
    text_layout: &parley::Layout<[u8; 4]>,
    origin_x: f64,
    origin_y: f64,
    tokens: &ThemeTokens,
    opacity: f32,
) {
    let Some((lo, hi)) = node.selection_range() else {
        return;
    };
    let (start_byte, end_byte) = if node.is_password() {
        let bullet_len = '•'.len_utf8();
        (
            node.input_value[..lo].chars().count() * bullet_len,
            node.input_value[..hi].chars().count() * bullet_len,
        )
    } else {
        (lo, hi)
    };
    paint_byte_range_selection(
        scene,
        text_layout,
        (start_byte, end_byte),
        (origin_x, origin_y),
        tokens,
        opacity,
    );
}

fn paint_byte_range_selection(
    scene: &mut Scene,
    text_layout: &parley::Layout<[u8; 4]>,
    range: (usize, usize),
    origin: (f64, f64),
    tokens: &ThemeTokens,
    opacity: f32,
) {
    let layout_len = text_layout.len();
    let start_byte = range.0.min(layout_len);
    let end_byte = range.1.min(layout_len);
    let (origin_x, origin_y) = origin;
    if end_byte <= start_byte {
        return;
    }
    let mut fill_color = apply_opacity(tokens.accent, opacity * 0.32);
    if fill_color.a == 0 {
        fill_color.a = 64;
    }
    let anchor = parley::Cursor::from_byte_index(text_layout, start_byte, parley::Affinity::Downstream);
    let focus = parley::Cursor::from_byte_index(text_layout, end_byte, parley::Affinity::Downstream);
    let selection = parley::Selection::new(anchor, focus);
    let brush = fill_color.to_peniko();
    selection.geometry_with(text_layout, |bb, _| {
        let x0 = origin_x + bb.x0;
        let x1 = origin_x + bb.x1;
        let y0 = origin_y + bb.y0;
        let y1 = origin_y + bb.y1;
        if x1 > x0 && y1 > y0 {
            let rect = KurboRect::new(x0, y0, x1, y1);
            scene.fill(Fill::NonZero, Affine::IDENTITY, brush, None, &rect);
        }
    });
}

fn paint_ime_preedit_underline(
    scene: &mut Scene,
    node: &NodeData,
    text_layout: &parley::Layout<[u8; 4]>,
    origin_x: f64,
    origin_y: f64,
    tokens: &ThemeTokens,
    opacity: f32,
) {
    let Some(preedit) = &node.preedit else {
        return;
    };
    if preedit.text.is_empty() {
        return;
    }
    let underline_color = apply_opacity(tokens.accent, opacity);
    if underline_color.a == 0 {
        return;
    }
    let mut pos = node.caret_pos.min(node.input_value.len());
    while !node.input_value.is_char_boundary(pos) {
        pos -= 1;
    }
    let (start_byte, end_byte) = if node.is_password() {
        let bullet_len = '•'.len_utf8();
        let start = node.input_value[..pos].chars().count() * bullet_len;
        let len = preedit.text.chars().count() * bullet_len;
        (start, start + len)
    } else {
        (pos, pos + preedit.text.len())
    };
    if end_byte <= start_byte {
        return;
    }
    let anchor = parley::Cursor::from_byte_index(text_layout, start_byte, parley::Affinity::Downstream);
    let focus = parley::Cursor::from_byte_index(text_layout, end_byte, parley::Affinity::Downstream);
    let selection = parley::Selection::new(anchor, focus);
    let brush = underline_color.to_peniko();
    selection.geometry_with(text_layout, |bb, _| {
        let x0 = origin_x + bb.x0;
        let x1 = origin_x + bb.x1;
        let uy = origin_y + bb.y1;
        if x1 > x0 {
            let line = KurboRect::new(x0, uy - 1.5, x1, uy);
            scene.fill(Fill::NonZero, Affine::IDENTITY, brush, None, &line);
        }
    });
}

fn paint_caret(
    scene: &mut Scene,
    node: &NodeData,
    computed: &ComputedNode,
    text_layout: Option<&parley::Layout<[u8; 4]>>,
    tokens: &ThemeTokens,
    opacity: f32,
) {
    let style = &computed.style;
    let caret_color = apply_opacity(style.text_color.unwrap_or(tokens.accent), opacity);
    if caret_color.a == 0 {
        return;
    }
    let cr = caret_rect(node, computed, text_layout);
    let rect = KurboRect::new(
        cr.x as f64,
        cr.y as f64,
        (cr.x + cr.width) as f64,
        (cr.y + cr.height) as f64,
    );
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        caret_color.to_peniko(),
        None,
        &rect,
    );
}

fn paint_vertical_scrollbar(
    scene: &mut Scene,
    node: &NodeData,
    computed: &ComputedNode,
    tokens: &ThemeTokens,
    opacity: f32,
) {
    let r = computed.abs_rect;
    let margin = 2.0_f32;
    let thumb_width = 6.0_f32;
    let track_height = (r.height - margin * 2.0).max(0.0);
    if track_height <= 0.0 || r.width <= thumb_width + margin {
        return;
    }

    let visible_ratio = (r.height / computed.content_height).clamp(0.0, 1.0);
    let min_thumb = 20.0_f32.min(track_height);
    let thumb_height = (track_height * visible_ratio).max(min_thumb);

    let max_scroll = (computed.content_height - r.height).max(1.0);
    let scroll_ratio = (node.scroll.scroll_y / max_scroll).clamp(0.0, 1.0);
    let thumb_y = r.y + margin + scroll_ratio * (track_height - thumb_height).max(0.0);
    let thumb_x = r.x + r.width - thumb_width - margin;

    let thumb_color = apply_opacity(tokens.border_strong.with_alpha(160), opacity);
    if thumb_color.a == 0 {
        return;
    }

    let thumb_rect = KurboRect::new(
        thumb_x as f64,
        thumb_y as f64,
        (thumb_x + thumb_width) as f64,
        (thumb_y + thumb_height) as f64,
    );
    let thumb_rrect = RoundedRect::from_rect(thumb_rect, (thumb_width * 0.5) as f64);
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        thumb_color.to_peniko(),
        None,
        &thumb_rrect,
    );
}

#[inline]
fn paint_gradient(
    scene: &mut Scene,
    rect: KurboRect,
    rrect: &RoundedRect,
    gradient: &Gradient,
    effective_opacity: f32,
) {
    let raw_stops = gradient.stops();
    if raw_stops.len() < 2 {
        return;
    }
    let peniko_stops: Vec<(f32, peniko::Color)> = raw_stops
        .iter()
        .map(|s| (s.offset, apply_opacity(s.color, effective_opacity).to_peniko()))
        .collect();
    if peniko_stops.iter().all(|(_, c)| c.components[3] <= 0.0) {
        return;
    }
    let brush = match gradient {
        Gradient::Linear { angle_deg, .. } => {
            let rad = (*angle_deg as f64).to_radians();
            let dx = rad.sin();
            let dy = -rad.cos();
            let w = rect.width();
            let h = rect.height();
            let half_len = (dx.abs() * w + dy.abs() * h) * 0.5;
            let cx = (rect.x0 + rect.x1) * 0.5;
            let cy = (rect.y0 + rect.y1) * 0.5;
            let start = Point::new(cx - dx * half_len, cy - dy * half_len);
            let end = Point::new(cx + dx * half_len, cy + dy * half_len);
            PenikoGradient::new_linear(start, end).with_stops(peniko_stops.as_slice())
        }
        Gradient::Radial { cx, cy, .. } => {
            let center = Point::new(
                rect.x0 + rect.width() * (*cx as f64),
                rect.y0 + rect.height() * (*cy as f64),
            );
            let corners = [
                Point::new(rect.x0, rect.y0),
                Point::new(rect.x1, rect.y0),
                Point::new(rect.x0, rect.y1),
                Point::new(rect.x1, rect.y1),
            ];
            let radius = corners
                .iter()
                .map(|c| c.distance(center))
                .fold(0.0_f64, f64::max)
                .max(1.0) as f32;
            PenikoGradient::new_radial(center, radius).with_stops(peniko_stops.as_slice())
        }
    };
    scene.fill(Fill::NonZero, Affine::IDENTITY, &brush, None, rrect);
}

#[inline]
fn paint_frosted_backdrop(
    scene: &mut Scene,
    rect: KurboRect,
    rrect: &RoundedRect,
    blur_px: f32,
    effective_opacity: f32,
) {
    // Vello 0.6 does not expose live framebuffer readback for true backdrop sampling.
    // Render a calibrated frosted-glass surface sheen: soft top-lit specular gradient
    // + subtle luminous inner top edge clipped cleanly to the rounded box.
    let strength = (blur_px / 24.0).clamp(0.15, 1.0);
    let top_alpha = (26.0 * strength).round() as u8;
    let mid_alpha = (10.0 * strength).round() as u8;
    let bot_alpha = (4.0 * strength).round() as u8;
    let stops = [
        (0.0_f32, apply_opacity(Color::rgba(255, 255, 255, top_alpha), effective_opacity).to_peniko()),
        (0.42_f32, apply_opacity(Color::rgba(255, 255, 255, mid_alpha), effective_opacity).to_peniko()),
        (1.0_f32, apply_opacity(Color::rgba(255, 255, 255, bot_alpha), effective_opacity).to_peniko()),
    ];
    let sheen = PenikoGradient::new_linear(
        Point::new(rect.x0, rect.y0),
        Point::new(rect.x0, rect.y1),
    )
    .with_stops(stops.as_slice());
    scene.fill(Fill::NonZero, Affine::IDENTITY, &sheen, None, rrect);

    let rim_alpha = (38.0 * strength).round() as u8;
    let rim_color = apply_opacity(Color::rgba(255, 255, 255, rim_alpha), effective_opacity);
    if rim_color.a > 0 && rect.height() >= 2.0 {
        scene.push_clip_layer(Affine::IDENTITY, rrect);
        let top_rim = KurboRect::new(rect.x0, rect.y0, rect.x1, rect.y0 + 1.0);
        scene.fill(Fill::NonZero, Affine::IDENTITY, rim_color.to_peniko(), None, &top_rim);
        scene.pop_layer();
    }
}

#[inline]
fn paint_inset_shadow(
    scene: &mut Scene,
    rect: KurboRect,
    rrect: &RoundedRect,
    radius: f64,
    shadow: &crate::style::BoxShadow,
    effective_opacity: f32,
) {
    let color = apply_opacity(shadow.color, effective_opacity);
    if color.a == 0 {
        return;
    }
    let spread = shadow.spread as f64;
    let hole_rect = KurboRect::new(
        rect.x0 + shadow.offset_x as f64 + spread,
        rect.y0 + shadow.offset_y as f64 + spread,
        rect.x1 + shadow.offset_x as f64 - spread,
        rect.y1 + shadow.offset_y as f64 - spread,
    );
    scene.push_layer(Mix::Normal, 1.0, Affine::IDENTITY, rrect);
    scene.fill(Fill::NonZero, Affine::IDENTITY, color.to_peniko(), None, rrect);
    if hole_rect.x1 > hole_rect.x0 && hole_rect.y1 > hole_rect.y0 {
        let max_hole_r = (hole_rect.width().min(hole_rect.height()) * 0.5).max(0.0);
        let hole_r = (radius - spread).clamp(0.0, max_hole_r);
        scene.push_layer(
            BlendMode::new(Mix::Normal, Compose::DestOut),
            1.0,
            Affine::IDENTITY,
            rrect,
        );
        if shadow.blur > 0.5 {
            scene.draw_blurred_rounded_rect(
                Affine::IDENTITY,
                hole_rect,
                Color::WHITE.to_peniko(),
                hole_r,
                (shadow.blur * 0.5) as f64,
            );
        } else {
            let hole_rrect = RoundedRect::from_rect(hole_rect, hole_r);
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                Color::WHITE.to_peniko(),
                None,
                &hole_rrect,
            );
        }
        scene.pop_layer();
    }
    scene.pop_layer();
}

#[inline]
fn side_trapezoid(rect: KurboRect, side: usize) -> BezPath {
    let m = (rect.width().min(rect.height()) * 0.5).max(0.0);
    let mut p = BezPath::new();
    match side {
        // Top
        0 => {
            p.move_to((rect.x0, rect.y0));
            p.line_to((rect.x1, rect.y0));
            p.line_to((rect.x1 - m, rect.y0 + m));
            p.line_to((rect.x0 + m, rect.y0 + m));
        }
        // Right
        1 => {
            p.move_to((rect.x1, rect.y0));
            p.line_to((rect.x1, rect.y1));
            p.line_to((rect.x1 - m, rect.y1 - m));
            p.line_to((rect.x1 - m, rect.y0 + m));
        }
        // Bottom
        2 => {
            p.move_to((rect.x1, rect.y1));
            p.line_to((rect.x0, rect.y1));
            p.line_to((rect.x0 + m, rect.y1 - m));
            p.line_to((rect.x1 - m, rect.y1 - m));
        }
        // Left
        _ => {
            p.move_to((rect.x0, rect.y1));
            p.line_to((rect.x0, rect.y0));
            p.line_to((rect.x0 + m, rect.y0 + m));
            p.line_to((rect.x0 + m, rect.y1 - m));
        }
    }
    p.close_path();
    p
}

fn paint_borders(
    scene: &mut Scene,
    rect: KurboRect,
    rrect: &RoundedRect,
    radii: [f64; 4],
    style: &crate::style::Style,
    effective_opacity: f32,
) {
    let widths = style.border_edges();
    let side_w = [widths.top, widths.right, widths.bottom, widths.left];
    if side_w.iter().all(|&w| w <= 0.0) {
        return;
    }
    let raw_colors = style.border_colors.unwrap_or([style.border_color; 4]);
    let colors: [Option<Color>; 4] = raw_colors.map(|c| {
        c.map(|col| apply_opacity(col, effective_opacity))
            .filter(|col| col.a > 0)
    });
    if side_w
        .iter()
        .zip(colors.iter())
        .all(|(&w, c)| w <= 0.0 || c.is_none())
    {
        return;
    }

    let uniform_w = (widths.top - widths.right).abs() < 1e-4
        && (widths.top - widths.bottom).abs() < 1e-4
        && (widths.top - widths.left).abs() < 1e-4;

    if uniform_w && widths.top > 0.0 {
        let bw = widths.top as f64;
        let half = bw * 0.5;
        let inner_rect = KurboRect::new(
            rect.x0 + half,
            rect.y0 + half,
            (rect.x1 - half).max(rect.x0 + half),
            (rect.y1 - half).max(rect.y0 + half),
        );
        let inner_radii = radii.map(|r| (r - half).max(0.0));
        let inner_rrect = RoundedRect::from_rect(
            inner_rect,
            (inner_radii[0], inner_radii[1], inner_radii[2], inner_radii[3]),
        );
        let uniform_c = colors[0] == colors[1] && colors[1] == colors[2] && colors[2] == colors[3];
        if uniform_c {
            if let Some(color) = colors[0] {
                scene.stroke(
                    &Stroke::new(bw),
                    Affine::IDENTITY,
                    color.to_peniko(),
                    None,
                    &inner_rrect,
                );
            }
            return;
        }

        // When all 4 sides are opaque and at least 2 share a base color (e.g. border +
        // border-top-color), stroke the full rounded rect once in the base color so
        // same-colored corners have zero miter seam, then overpaint differing sides
        // clipped to their 45-degree corner miter trapezoids.
        let all_opaque = colors.iter().all(|c| c.is_some_and(|col| col.a == 255));
        let base_color = if all_opaque {
            colors.iter().flatten().copied().find(|&cand| {
                colors.iter().filter(|&&c| c == Some(cand)).count() >= 2
            })
        } else {
            None
        };

        if let Some(base) = base_color {
            scene.stroke(
                &Stroke::new(bw),
                Affine::IDENTITY,
                base.to_peniko(),
                None,
                &inner_rrect,
            );
            for (i, color) in colors.into_iter().enumerate() {
                if let Some(c) = color {
                    if c != base {
                        let trap = side_trapezoid(rect, i);
                        scene.push_clip_layer(Affine::IDENTITY, &trap);
                        scene.stroke(
                            &Stroke::new(bw),
                            Affine::IDENTITY,
                            c.to_peniko(),
                            None,
                            &inner_rrect,
                        );
                        scene.pop_layer();
                    }
                }
            }
        } else {
            for (i, color) in colors.into_iter().enumerate() {
                if let Some(c) = color {
                    let trap = side_trapezoid(rect, i);
                    scene.push_clip_layer(Affine::IDENTITY, &trap);
                    scene.stroke(
                        &Stroke::new(bw),
                        Affine::IDENTITY,
                        c.to_peniko(),
                        None,
                        &inner_rrect,
                    );
                    scene.pop_layer();
                }
            }
        }
        return;
    }

    // Non-uniform per-side border widths.
    if radii.iter().all(|&r| r <= 0.0) {
        let boxes = [
            KurboRect::new(rect.x0, rect.y0, rect.x1, rect.y0 + widths.top as f64),
            KurboRect::new(rect.x1 - widths.right as f64, rect.y0, rect.x1, rect.y1),
            KurboRect::new(rect.x0, rect.y1 - widths.bottom as f64, rect.x1, rect.y1),
            KurboRect::new(rect.x0, rect.y0, rect.x0 + widths.left as f64, rect.y1),
        ];
        for ((edge, w), color) in boxes.iter().zip(side_w).zip(colors) {
            if w > 0.0 {
                if let Some(c) = color {
                    scene.fill(Fill::NonZero, Affine::IDENTITY, c.to_peniko(), None, edge);
                }
            }
        }
        return;
    }

    let inner_rect = KurboRect::new(
        (rect.x0 + widths.left as f64).min(rect.x1),
        (rect.y0 + widths.top as f64).min(rect.y1),
        (rect.x1 - widths.right as f64).max(rect.x0),
        (rect.y1 - widths.bottom as f64).max(rect.y0),
    );
    let inner_radii = [
        (radii[0] - widths.left.max(widths.top) as f64).max(0.0),
        (radii[1] - widths.right.max(widths.top) as f64).max(0.0),
        (radii[2] - widths.right.max(widths.bottom) as f64).max(0.0),
        (radii[3] - widths.left.max(widths.bottom) as f64).max(0.0),
    ];
    let mut ring = BezPath::new();
    ring.extend(rrect.path_elements(0.1));
    if inner_rect.x1 > inner_rect.x0 && inner_rect.y1 > inner_rect.y0 {
        let inner_rrect = RoundedRect::from_rect(
            inner_rect,
            (inner_radii[0], inner_radii[1], inner_radii[2], inner_radii[3]),
        );
        ring.extend(inner_rrect.path_elements(0.1));
    }
    for (i, (w, color)) in side_w.into_iter().zip(colors).enumerate() {
        if w > 0.0 {
            if let Some(c) = color {
                let trap = side_trapezoid(rect, i);
                scene.push_clip_layer(Affine::IDENTITY, &trap);
                scene.fill(Fill::EvenOdd, Affine::IDENTITY, c.to_peniko(), None, &ring);
                scene.pop_layer();
            }
        }
    }
}

#[inline]
fn apply_opacity(color: Color, opacity: f32) -> Color {
    let a = ((color.a as f32) * opacity.clamp(0.0, 1.0)).round() as u8;
    color.with_alpha(a)
}

// ---------------------------------------------------------------------------
// GPUI-Inspired Incremental Subtree Cache & Fingerprinting
// ---------------------------------------------------------------------------

struct IncrementalPaintCtx<'a> {
    cache: &'a mut HashMap<NodeId, CachedSubtree>,
    dirty_ancestors: &'a HashSet<NodeId>,
    verify_all: bool,
    tokens_hash: u64,
    damage: &'a mut DamageRegion,
    stats: &'a mut PaintStats,
}

struct FnvHasher(u64);

impl FnvHasher {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;

    #[inline]
    fn new() -> Self {
        Self(Self::OFFSET)
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.0 ^= v;
        self.0 = self.0.wrapping_mul(Self::PRIME);
    }

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }

    #[inline]
    fn write_f32(&mut self, v: f32) {
        self.write_u32(v.to_bits());
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
        self.write_u64(bytes.len() as u64);
    }

    #[inline]
    fn write_color(&mut self, c: Color) {
        self.write_u32(u32::from_le_bytes([c.r, c.g, c.b, c.a]));
    }

    #[inline]
    fn write_opt_color(&mut self, c: Option<Color>) {
        match c {
            Some(col) => {
                self.write_u32(1);
                self.write_color(col);
            }
            None => self.write_u32(0),
        }
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

fn hash_tokens(tokens: &ThemeTokens) -> u64 {
    let mut h = FnvHasher::new();
    h.write_color(tokens.bg);
    h.write_color(tokens.surface);
    h.write_color(tokens.surface_sunken);
    h.write_color(tokens.text);
    h.write_color(tokens.text_muted);
    h.write_color(tokens.accent);
    h.write_color(tokens.border);
    h.write_color(tokens.border_strong);
    h.write_color(tokens.focus_ring);
    h.finish()
}

fn hash_style_paint(style: &Style, h: &mut FnvHasher) {
    h.write_u32(style.display as u32);
    h.write_u32(style.visibility_hidden as u32);
    h.write_u32(style.position as u32);
    h.write_u32(style.overflow_x as u32);
    h.write_u32(style.overflow_y as u32);
    h.write_u32(style.scrollbar_hidden as u32);
    h.write_f32(style.opacity);
    h.write_u32(style.z_index as u32);
    h.write_opt_color(style.background);
    h.write_opt_color(style.border_color);
    h.write_f32(style.border_width);
    let be = style.border_edges();
    h.write_f32(be.top);
    h.write_f32(be.right);
    h.write_f32(be.bottom);
    h.write_f32(be.left);
    if let Some(colors) = style.border_colors {
        h.write_u32(1);
        for c in colors {
            h.write_opt_color(c);
        }
    } else {
        h.write_u32(0);
    }
    h.write_f32(style.border_radius);
    if let Some(radii) = style.corner_radii {
        h.write_u32(1);
        for l in radii {
            h.write_bytes(format!("{l:?}").as_bytes());
        }
    } else {
        h.write_u32(0);
    }
    h.write_f32(style.outline_width);
    h.write_f32(style.outline_offset);
    h.write_opt_color(style.outline_color);
    h.write_f32(style.backdrop_blur);
    h.write_opt_color(style.text_color);
    h.write_f32(style.font_size);
    h.write_f32(style.line_height);
    h.write_u32(style.text_underline as u32);
    h.write_u32(style.text_strikethrough as u32);
    h.write_f32(style.padding.top);
    h.write_f32(style.padding.right);
    h.write_f32(style.padding.bottom);
    h.write_f32(style.padding.left);
    if let Some(grad) = &style.background_gradient {
        h.write_u32(1);
        h.write_bytes(format!("{grad:?}").as_bytes());
    } else {
        h.write_u32(0);
    }
    h.write_u64(style.box_shadows.len() as u64);
    for s in &style.box_shadows {
        h.write_f32(s.offset_x);
        h.write_f32(s.offset_y);
        h.write_f32(s.blur);
        h.write_f32(s.spread);
        h.write_color(s.color);
        h.write_u32(s.inset as u32);
    }
    if let Some(tr) = &style.transform {
        h.write_u32(1);
        h.write_bytes(format!("{tr:?}").as_bytes());
    } else {
        h.write_u32(0);
    }
    if let Some(cp) = &style.clip_path {
        h.write_u32(1);
        h.write_bytes(format!("{cp:?}").as_bytes());
    } else {
        h.write_u32(0);
    }
    if let Some(fit) = &style.object_fit {
        h.write_u32(1);
        h.write_bytes(format!("{fit:?}").as_bytes());
    } else {
        h.write_u32(0);
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_self_fingerprint(
    nodes: &[Option<NodeData>],
    node: &NodeData,
    computed: &ComputedNode,
    layout: &ComputedLayout,
    parent_opacity: f32,
    scale_factor: f32,
    transformed: bool,
    extras: &PaintExtras<'_>,
    tokens_hash: u64,
) -> (u64, bool) {
    let mut h = FnvHasher::new();
    let mut is_dynamic = false;
    h.write_u64(tokens_hash);
    h.write_f32(parent_opacity);
    h.write_f32(scale_factor);
    h.write_u32(transformed as u32);
    h.write_f32(computed.abs_rect.width);
    h.write_f32(computed.abs_rect.height);
    h.write_f32(computed.content_width);
    h.write_f32(computed.content_height);
    hash_style_paint(&computed.style, &mut h);

    h.write_u32(node.focused as u32);
    h.write_u32(node.focus_visible as u32);
    h.write_f32(node.scroll.scroll_x);
    h.write_f32(node.scroll.scroll_y);

    if let Some(txt) = node.text() {
        h.write_u32(1);
        h.write_bytes(txt.as_bytes());
        if let Some((lo, hi)) = node.text_selection {
            h.write_u32(1);
            h.write_u64(lo as u64);
            h.write_u64(hi as u64);
        } else {
            h.write_u32(0);
        }
    } else if node.is_text_input() {
        h.write_u32(2);
        let disp = node.input_display_value();
        h.write_bytes(disp.as_bytes());
        h.write_u64(node.input_display_caret() as u64);
        if let Some((lo, hi)) = node.selection_range() {
            h.write_u32(1);
            h.write_u64(lo as u64);
            h.write_u64(hi as u64);
        } else {
            h.write_u32(0);
        }
        if let Some(preedit) = &node.preedit {
            h.write_u32(1);
            h.write_bytes(preedit.text.as_bytes());
            if let Some((a, b)) = preedit.cursor {
                h.write_u32(1);
                h.write_u64(a as u64);
                h.write_u64(b as u64);
            } else {
                h.write_u32(0);
            }
        } else {
            h.write_u32(0);
        }
    } else {
        h.write_u32(0);
    }

    if let Some(tl) = layout.text_layouts.get(&node.id) {
        h.write_u32(1);
        h.write_f32(tl.width());
        h.write_f32(tl.height());
        h.write_u64(tl.len() as u64);
    } else {
        h.write_u32(0);
    }
    if let Some(c) = layout.text_carousels.get(&node.id) {
        h.write_u32(1);
        h.write_u32(c.state as u32);
        h.write_f32(c.text_width);
        h.write_f32(c.gap_px);
        h.write_f32(layout.carousel_offsets.get(&node.id).copied().unwrap_or(0.0));
    } else {
        h.write_u32(0);
    }

    if let Some(img) = &node.image {
        h.write_u32(1);
        h.write_u32(img.pixels.width());
        h.write_u32(img.pixels.height());
        h.write_u64(img.pixels.blob_id());
        h.write_bytes(format!("{:?}{:?}", img.fit, img.quality).as_bytes());
    } else {
        h.write_u32(0);
    }

    if let Some(surface_img) = extras.gpu_surfaces.and_then(|map| map.get(&node.id)) {
        is_dynamic = true;
        h.write_u32(1);
        h.write_u32(surface_img.width);
        h.write_u32(surface_img.height);
        h.write_u64(surface_img.data.id());
    } else {
        h.write_u32(0);
    }

    if let Some(painters) = extras.canvas_painters {
        let canvas_key = node
            .attr("data-aeon-canvas")
            .or_else(|| (node.tag() == Some("canvas")).then(|| node.attr("id")).flatten());
        if let Some(k) = canvas_key {
            if painters.contains_key(k) {
                is_dynamic = true;
                h.write_u32(1);
                h.write_bytes(k.as_bytes());
                h.write_u64(extras.time_secs.to_bits());
            }
        }
    }

    if node.tag() == Some("svg") {
        is_dynamic = true;
        fn hash_svg_tree(nodes: &[Option<NodeData>], id: NodeId, h: &mut FnvHasher) {
            let Some(n) = nodes.get(id.0).and_then(Option::as_ref) else {
                return;
            };
            if let Some(t) = n.tag() {
                h.write_bytes(t.as_bytes());
            }
            let mut keys: Vec<&str> = n.attrs.keys().map(String::as_str).collect();
            keys.sort_unstable();
            for k in keys {
                h.write_bytes(k.as_bytes());
                h.write_bytes(n.attrs[k].as_bytes());
            }
            for &c in &n.children {
                hash_svg_tree(nodes, c, h);
            }
        }
        hash_svg_tree(nodes, node.id, &mut h);
    }

    h.write_u64(node.children.len() as u64);
    for &cid in &node.children {
        h.write_u64(cid.0 as u64);
    }
    (h.finish(), is_dynamic)
}

fn compute_self_visual_bounds(node: &NodeData, computed: &ComputedNode) -> Rect {
    let mut r = computed.abs_rect;
    if r.is_empty() {
        return Rect::ZERO;
    }
    let style = &computed.style;
    if style.outline_width > 0.0 && style.outline_color.is_some() {
        let outset = (style.outline_offset + style.outline_width).max(0.0);
        r = r.union(computed.abs_rect.expand(outset));
    }
    if node.focused && (node.is_text_input() || (node.focus_visible && node.is_focusable())) {
        r = r.union(computed.abs_rect.expand(4.0));
    }
    for shadow in &style.box_shadows {
        if !shadow.inset {
            let blur_pad = shadow.blur.max(0.0) * 1.5 + shadow.spread;
            let sx0 = computed.abs_rect.x + shadow.offset_x - blur_pad;
            let sy0 = computed.abs_rect.y + shadow.offset_y - blur_pad;
            let sx1 = computed.abs_rect.x + computed.abs_rect.width + shadow.offset_x + blur_pad;
            let sy1 = computed.abs_rect.y + computed.abs_rect.height + shadow.offset_y + blur_pad;
            if sx1 > sx0 && sy1 > sy0 {
                r = r.union(Rect::new(sx0, sy0, sx1 - sx0, sy1 - sy0));
            }
        }
    }
    r
}

#[inline]
fn quantize_clip(clip: Option<KurboRect>) -> Option<[i32; 4]> {
    clip.map(|c| {
        [
            (c.x0 * 4.0).round() as i32,
            (c.y0 * 4.0).round() as i32,
            (c.x1 * 4.0).round() as i32,
            (c.y1 * 4.0).round() as i32,
        ]
    })
}

#[inline]
fn rect_inside_clip(r: Rect, clip: Option<KurboRect>) -> bool {
    let Some(c) = clip else {
        return true;
    };
    if r.is_empty() {
        return true;
    }
    (r.x as f64) >= c.x0
        && (r.y as f64) >= c.y0
        && ((r.x + r.width) as f64) <= c.x1
        && ((r.y + r.height) as f64) <= c.y1
}

/// Returns `true` when translating a cached physical-pixel-snapped scene by `(dx, dy)`
/// lands on an exact integer device-pixel offset (avoiding bilinear blur on rasterized text strips).
#[inline]
fn is_physical_pixel_aligned(dx: f32, dy: f32, scale_factor: f32) -> bool {
    let px = dx * scale_factor;
    let py = dy * scale_factor;
    (px - px.round()).abs() <= 1e-3 && (py - py.round()).abs() <= 1e-3
}

#[allow(clippy::too_many_arguments)]
fn paint_node_cached(
    parent_scene: &mut Scene,
    nodes: &[Option<NodeData>],
    node_id: NodeId,
    layout: &ComputedLayout,
    tokens: &ThemeTokens,
    parent_opacity: f32,
    scale_factor: f32,
    transformed: bool,
    clip: Option<KurboRect>,
    painted_images: &mut Vec<(NodeId, u32, u32)>,
    extras: &PaintExtras<'_>,
    mut fixed_nodes: Option<&mut Vec<(NodeId, f32)>>,
    ctx: &mut IncrementalPaintCtx<'_>,
) -> (u64, Rect, bool, bool) {
    let Some(node) = nodes.get(node_id.0).and_then(Option::as_ref) else {
        return (0, Rect::ZERO, false, false);
    };
    let Some(computed) = layout.get(node_id) else {
        return (0, Rect::ZERO, false, false);
    };
    if computed.style.display == Display::None || computed.style.visibility_hidden {
        return (0, Rect::ZERO, false, false);
    }
    if computed.style.position == Position::Fixed {
        if let Some(list) = fixed_nodes.as_deref_mut() {
            list.push((node_id, parent_opacity));
            return (0, Rect::ZERO, false, true);
        }
    }
    let effective_opacity = (parent_opacity * computed.style.opacity).clamp(0.0, 1.0);
    if effective_opacity <= 0.0 {
        return (0, Rect::ZERO, false, false);
    }

    let r = computed.abs_rect;
    let clip_key = quantize_clip(clip);
    let (self_fp, self_dynamic) = compute_self_fingerprint(
        nodes,
        node,
        computed,
        layout,
        parent_opacity,
        scale_factor,
        transformed,
        extras,
        ctx.tokens_hash,
    );

    // Tier 1: O(1) subtree reuse when neither this node nor any descendant is dirty.
    if !ctx.verify_all && !ctx.dirty_ancestors.contains(&node_id) {
        if let Some(cached) = ctx.cache.get(&node_id) {
            if !cached.has_dynamic_content && cached.self_fingerprint == self_fp {
                let dx = r.x - cached.origin.0;
                let dy = r.y - cached.origin.1;
                let same_origin = dx.abs() <= f32::EPSILON && dy.abs() <= f32::EPSILON;
                let clip_ok = if same_origin {
                    (cached.clip_independent && rect_inside_clip(cached.visual_bounds, clip))
                        || cached.clip_key == clip_key
                } else {
                    let shifted = Rect::new(
                        cached.visual_bounds.x + dx,
                        cached.visual_bounds.y + dy,
                        cached.visual_bounds.width,
                        cached.visual_bounds.height,
                    );
                    is_physical_pixel_aligned(dx, dy, scale_factor)
                        && !cached.has_sticky_or_fixed
                        && cached.clip_independent
                        && rect_inside_clip(shifted, clip)
                };
                if clip_ok {
                    let xform = if same_origin {
                        None
                    } else {
                        let shifted = Rect::new(
                            cached.visual_bounds.x + dx,
                            cached.visual_bounds.y + dy,
                            cached.visual_bounds.width,
                            cached.visual_bounds.height,
                        );
                        ctx.damage.union_rect(cached.visual_bounds);
                        ctx.damage.union_rect(shifted);
                        Some(Affine::translate((dx as f64, dy as f64)))
                    };
                    parent_scene.append(&cached.scene, xform);
                    painted_images.extend_from_slice(&cached.painted_images);
                    if let Some(list) = fixed_nodes.as_deref_mut() {
                        list.extend_from_slice(&cached.fixed_descendants);
                    }
                    ctx.stats.subtrees_reused += 1;
                    let out_bounds = if same_origin {
                        cached.visual_bounds
                    } else {
                        Rect::new(
                            cached.visual_bounds.x + dx,
                            cached.visual_bounds.y + dy,
                            cached.visual_bounds.width,
                            cached.visual_bounds.height,
                        )
                    };
                    return (
                        cached.subtree_fingerprint,
                        out_bounds,
                        cached.has_dynamic_content,
                        cached.has_sticky_or_fixed,
                    );
                }
            }
        }
    }

    // Leaf or post-relayout fast check: if this node has no children and matches cache, reuse directly.
    if node.children.is_empty() && !self_dynamic {
        if let Some(cached) = ctx.cache.get(&node_id) {
            if cached.self_fingerprint == self_fp {
                let dx = r.x - cached.origin.0;
                let dy = r.y - cached.origin.1;
                let same_origin = dx.abs() <= f32::EPSILON && dy.abs() <= f32::EPSILON;
                let shifted = Rect::new(
                    cached.visual_bounds.x + dx,
                    cached.visual_bounds.y + dy,
                    cached.visual_bounds.width,
                    cached.visual_bounds.height,
                );
                let clip_ok = if same_origin {
                    (cached.clip_independent && rect_inside_clip(cached.visual_bounds, clip))
                        || cached.clip_key == clip_key
                } else {
                    is_physical_pixel_aligned(dx, dy, scale_factor)
                        && cached.clip_independent
                        && rect_inside_clip(shifted, clip)
                };
                if clip_ok {
                    let xform = if same_origin {
                        None
                    } else {
                        ctx.damage.union_rect(cached.visual_bounds);
                        ctx.damage.union_rect(shifted);
                        Some(Affine::translate((dx as f64, dy as f64)))
                    };
                    parent_scene.append(&cached.scene, xform);
                    painted_images.extend_from_slice(&cached.painted_images);
                    ctx.stats.subtrees_reused += 1;
                    return (
                        cached.subtree_fingerprint,
                        if same_origin { cached.visual_bounds } else { shifted },
                        false,
                        cached.has_sticky_or_fixed,
                    );
                }
            }
        }
    }

    // Cache miss or dirty ancestor: paint self + recursively compose children into a fresh sub-scene.
    let prev_cached = ctx.cache.remove(&node_id);
    let mut sub_scene = Scene::new();
    let mut sub_images = Vec::new();
    let mut sub_fixed = Vec::new();

    let transform = computed.style.transform.filter(|tr| !tr.is_identity());
    let (child_fp_hash, subtree_bounds, has_dynamic, has_sticky_or_fixed) = if let Some(tr) = transform {
        let length = |l: crate::style::Length, size: f32| l.resolve(size).unwrap_or(0.);
        let center = (
            r.x as f64 + r.width as f64 / 2.,
            r.y as f64 + r.height as f64 / 2.,
        );
        let tx = length(tr.translate_x, r.width);
        let ty = length(tr.translate_y, r.height);
        let affine = Affine::translate((tx as f64, ty as f64))
            * Affine::translate(center)
            * Affine::rotate(tr.rotate_deg.to_radians() as f64)
            * Affine::scale_non_uniform(tr.scale_x as f64, tr.scale_y as f64)
            * Affine::translate((-center.0, -center.1));
        let child_scale = scale_factor * tr.scale_x.abs().max(tr.scale_y.abs()).max(0.01);
        let child_transformed = transformed
            || tr.rotate_deg.abs() > 0.001
            || (tr.scale_x - 1.0).abs() > 0.001
            || (tr.scale_y - 1.0).abs() > 0.001
            || !is_physical_pixel_aligned(tx, ty, scale_factor);
        let mut inner = Scene::new();
        let res = paint_node_contents_cached(
            &mut inner,
            nodes,
            node_id,
            layout,
            tokens,
            parent_opacity,
            child_scale,
            child_transformed,
            None,
            &mut sub_images,
            extras,
            fixed_nodes.as_ref().map(|_| &mut sub_fixed),
            ctx,
        );
        sub_scene.append(&inner, Some(affine));
        res
    } else {
        paint_node_contents_cached(
            &mut sub_scene,
            nodes,
            node_id,
            layout,
            tokens,
            parent_opacity,
            scale_factor,
            transformed,
            clip,
            &mut sub_images,
            extras,
            fixed_nodes.as_ref().map(|_| &mut sub_fixed),
            ctx,
        )
    };

    let mut sh = FnvHasher::new();
    sh.write_u64(self_fp);
    sh.write_u64(child_fp_hash);
    let subtree_fp = sh.finish();
    let self_bounds = compute_self_visual_bounds(node, computed);
    let visual_bounds = self_bounds.union(subtree_bounds);
    let total_dynamic = self_dynamic || has_dynamic;
    let total_sticky_or_fixed =
        has_sticky_or_fixed || computed.style.position == Position::Sticky || !sub_fixed.is_empty();

    let self_changed = match &prev_cached {
        None => true,
        Some(prev) => {
            prev.self_fingerprint != self_fp
                || (prev.origin.0 - r.x).abs() > f32::EPSILON
                || (prev.origin.1 - r.y).abs() > f32::EPSILON
        }
    };
    if self_changed {
        if let Some(prev) = &prev_cached {
            ctx.damage.union_rect(prev.visual_bounds);
        }
        ctx.damage.union_rect(self_bounds);
    }

    parent_scene.append(&sub_scene, None);
    painted_images.extend_from_slice(&sub_images);
    if let Some(list) = fixed_nodes {
        list.extend_from_slice(&sub_fixed);
    }

    ctx.cache.insert(
        node_id,
        CachedSubtree {
            scene: sub_scene,
            self_fingerprint: self_fp,
            subtree_fingerprint: subtree_fp,
            origin: (r.x, r.y),
            visual_bounds,
            clip_independent: rect_inside_clip(visual_bounds, clip),
            clip_key,
            painted_images: sub_images,
            fixed_descendants: sub_fixed,
            has_dynamic_content: total_dynamic,
            has_sticky_or_fixed: total_sticky_or_fixed,
        },
    );
    ctx.stats.nodes_painted += 1;

    (subtree_fp, visual_bounds, total_dynamic, total_sticky_or_fixed)
}

#[allow(clippy::too_many_arguments)]
fn paint_node_contents_cached(
    scene: &mut Scene,
    nodes: &[Option<NodeData>],
    node_id: NodeId,
    layout: &ComputedLayout,
    tokens: &ThemeTokens,
    parent_opacity: f32,
    scale_factor: f32,
    transformed: bool,
    clip: Option<KurboRect>,
    painted_images: &mut Vec<(NodeId, u32, u32)>,
    extras: &PaintExtras<'_>,
    mut fixed_nodes: Option<&mut Vec<(NodeId, f32)>>,
    ctx: &mut IncrementalPaintCtx<'_>,
) -> (u64, Rect, bool, bool) {
    let Some(node) = nodes.get(node_id.0).and_then(Option::as_ref) else {
        return (0, Rect::ZERO, false, false);
    };
    let Some(computed) = layout.get(node_id) else {
        return (0, Rect::ZERO, false, false);
    };
    let style = &computed.style;
    if style.display == Display::None || style.visibility_hidden {
        return (0, Rect::ZERO, false, false);
    }
    let effective_opacity = (parent_opacity * style.opacity).clamp(0.0, 1.0);
    if effective_opacity <= 0.0 {
        return (0, Rect::ZERO, false, false);
    }

    if style.display == Display::Contents {
        let mut child_hash = FnvHasher::new();
        let mut children_bounds = Rect::ZERO;
        let mut any_dynamic = false;
        let mut any_sticky_or_fixed = false;
        let needs_z_sort = node.children.len() > 1
            && node
                .children
                .iter()
                .any(|&cid| layout.get(cid).is_some_and(|c| c.style.z_index != 0));
        if !needs_z_sort {
            for &child_id in &node.children {
                let (cfp, cb, cdyn, csf) = paint_node_cached(
                    scene,
                    nodes,
                    child_id,
                    layout,
                    tokens,
                    effective_opacity,
                    scale_factor,
                    transformed,
                    clip,
                    painted_images,
                    extras,
                    fixed_nodes.as_deref_mut(),
                    ctx,
                );
                child_hash.write_u64(cfp);
                children_bounds = children_bounds.union(cb);
                any_dynamic |= cdyn;
                any_sticky_or_fixed |= csf;
            }
        } else {
            let mut ordered = node.children.clone();
            ordered.sort_by_key(|&cid| layout.get(cid).map_or(0, |c| c.style.z_index));
            for child_id in ordered {
                let (cfp, cb, cdyn, csf) = paint_node_cached(
                    scene,
                    nodes,
                    child_id,
                    layout,
                    tokens,
                    effective_opacity,
                    scale_factor,
                    transformed,
                    clip,
                    painted_images,
                    extras,
                    fixed_nodes.as_deref_mut(),
                    ctx,
                );
                child_hash.write_u64(cfp);
                children_bounds = children_bounds.union(cb);
                any_dynamic |= cdyn;
                any_sticky_or_fixed |= csf;
            }
        }
        return (child_hash.finish(), children_bounds, any_dynamic, any_sticky_or_fixed);
    }

    let r = computed.abs_rect;
    let rect = KurboRect::new(
        r.x as f64,
        r.y as f64,
        (r.x + r.width) as f64,
        (r.y + r.height) as f64,
    );
    let clips = matches!(style.overflow_x, Overflow::Hidden | Overflow::Scroll)
        || matches!(style.overflow_y, Overflow::Hidden | Overflow::Scroll);
    let has_area = r.width > 0.0 && r.height > 0.0;
    let mut outset_l = 0.0_f64;
    let mut outset_t = 0.0_f64;
    let mut outset_r = 0.0_f64;
    let mut outset_b = 0.0_f64;
    for shadow in &style.box_shadows {
        if !shadow.inset {
            let pad = shadow.spread.max(0.0) as f64 + shadow.blur.max(0.0) as f64 * 1.5;
            outset_l = outset_l.max(pad - shadow.offset_x as f64);
            outset_t = outset_t.max(pad - shadow.offset_y as f64);
            outset_r = outset_r.max(pad + shadow.offset_x as f64);
            outset_b = outset_b.max(pad + shadow.offset_y as f64);
        }
    }
    if style.outline_width > 0.0 {
        let o = (style.outline_offset + style.outline_width).max(0.0) as f64;
        outset_l = outset_l.max(o);
        outset_t = outset_t.max(o);
        outset_r = outset_r.max(o);
        outset_b = outset_b.max(o);
    }
    if node.focused {
        outset_l = outset_l.max(4.0);
        outset_t = outset_t.max(4.0);
        outset_r = outset_r.max(4.0);
        outset_b = outset_b.max(4.0);
    }
    let visual_rect = KurboRect::new(
        rect.x0 - outset_l,
        rect.y0 - outset_t,
        rect.x1 + outset_r,
        rect.y1 + outset_b,
    );
    let self_visible = clip.is_none_or(|c| intersect_kurbo_rect(c, visual_rect).is_some());
    let child_clip = if clips {
        match clip {
            Some(c) => intersect_kurbo_rect(c, rect),
            None => Some(rect),
        }
    } else {
        clip
    };
    if clips && child_clip.is_none() && !self_visible {
        if let Some(list) = fixed_nodes.as_deref_mut() {
            collect_fixed_in_culled_subtree(nodes, node_id, layout, parent_opacity, list);
        }
        return (0, Rect::ZERO, false, false);
    }

    let paint_self = has_area && self_visible;
    let max_radius = (r.width.min(r.height) * 0.5).max(0.0) as f64;
    let radius = (style.border_radius.max(0.0) as f64).min(max_radius);
    let radii = style
        .corner_radii
        .map(|radii| {
            radii.map(|l| {
                let n = l.resolve(r.width.min(r.height)).unwrap_or(0.);
                (n.max(0.) as f64).min(max_radius)
            })
        })
        .unwrap_or([radius; 4]);
    let rrect = RoundedRect::from_rect(rect, (radii[0], radii[1], radii[2], radii[3]));
    let pushed_clip_path = if has_area {
        if let Some(cp) = &style.clip_path {
            if let Some(path) = build_clip_path(cp, r) {
                scene.push_clip_layer(Affine::IDENTITY, &path);
                true
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    for shadow in &style.box_shadows {
        if !shadow.inset && paint_self {
            let spread = shadow.spread as f64;
            let shadow_rect = KurboRect::new(
                rect.x0 + shadow.offset_x as f64 - spread,
                rect.y0 + shadow.offset_y as f64 - spread,
                rect.x1 + shadow.offset_x as f64 + spread,
                rect.y1 + shadow.offset_y as f64 + spread,
            );
            if shadow_rect.x1 > shadow_rect.x0 && shadow_rect.y1 > shadow_rect.y0 {
                let max_shadow_radius =
                    (shadow_rect.width().min(shadow_rect.height()) * 0.5).max(0.0);
                let shadow_radius = if radius > 0.0 {
                    (radius + spread).clamp(0.0, max_shadow_radius)
                } else {
                    0.0
                };
                scene.draw_blurred_rounded_rect(
                    Affine::IDENTITY,
                    shadow_rect,
                    apply_opacity(shadow.color, effective_opacity).to_peniko(),
                    shadow_radius,
                    shadow.blur.max(0.) as f64 / 2.,
                );
            }
        }
    }

    if paint_self {
        if let Some(bg) = style.background {
            let color = apply_opacity(bg, effective_opacity);
            if color.a > 0 {
                scene.fill(Fill::NonZero, Affine::IDENTITY, color.to_peniko(), None, &rrect);
            }
        }
        if let Some(grad) = &style.background_gradient {
            paint_gradient(scene, rect, &rrect, grad, effective_opacity);
        }
        if style.backdrop_blur > 0.0 {
            paint_frosted_backdrop(scene, rect, &rrect, style.backdrop_blur, effective_opacity);
        }
        for shadow in &style.box_shadows {
            if shadow.inset {
                paint_inset_shadow(scene, rect, &rrect, radius, shadow, effective_opacity);
            }
        }
        paint_borders(scene, rect, &rrect, radii, style, effective_opacity);
        if style.outline_width > 0.0 {
            if let Some(outline_color) = style.outline_color {
                let color = apply_opacity(outline_color, effective_opacity);
                if color.a > 0 {
                    let ow = style.outline_width as f64;
                    let outset = style.outline_offset as f64 + ow * 0.5;
                    let outline_rect = KurboRect::new(
                        rect.x0 - outset,
                        rect.y0 - outset,
                        rect.x1 + outset,
                        rect.y1 + outset,
                    );
                    let outline_rrect =
                        RoundedRect::from_rect(outline_rect, (radius + outset).max(0.0));
                    scene.stroke(
                        &Stroke::new(ow),
                        Affine::IDENTITY,
                        color.to_peniko(),
                        None,
                        &outline_rrect,
                    );
                }
            }
        }
        let show_focus_ring = node.focused
            && (node.is_text_input()
                || (node.focus_visible && node.is_focusable() && style.box_shadows.is_empty()));
        if show_focus_ring {
            let ring_color = apply_opacity(tokens.focus_ring, effective_opacity);
            if ring_color.a > 0 {
                const OUTSET: f64 = 2.0;
                let ring_rect = KurboRect::new(
                    rect.x0 - OUTSET,
                    rect.y0 - OUTSET,
                    rect.x1 + OUTSET,
                    rect.y1 + OUTSET,
                );
                let ring_rrect = RoundedRect::from_rect(ring_rect, radius + OUTSET);
                scene.stroke(
                    &Stroke::new(2.0),
                    Affine::IDENTITY,
                    ring_color.to_peniko(),
                    None,
                    &ring_rrect,
                );
            }
        }
    }

    if clips && child_clip.is_none() {
        if let Some(list) = fixed_nodes.as_deref_mut() {
            collect_fixed_in_culled_subtree(nodes, node_id, layout, parent_opacity, list);
        }
        if pushed_clip_path {
            scene.pop_layer();
        }
        return (0, Rect::ZERO, false, false);
    }
    if clips {
        scene.push_clip_layer(Affine::IDENTITY, &rrect);
    }

    if paint_self {
        if let Some(image) = &node.image {
            scene.push_clip_layer(Affine::IDENTITY, &rrect);
            let mut image = image.clone();
            if let Some(fit) = style.object_fit {
                image.fit = fit;
            }
            let (data, transform) = image.sample_for_rect(r, scale_factor);
            let brush = peniko::ImageBrush::new(data.clone())
                .with_quality(image.quality)
                .with_alpha(effective_opacity);
            scene.draw_image(&brush, transform);
            painted_images.push((node_id, data.width, data.height));
            scene.pop_layer();
        }
        if let Some(surface_img) = extras.gpu_surfaces.and_then(|map| map.get(&node_id)) {
            scene.push_clip_layer(Affine::IDENTITY, &rrect);
            let sx = f64::from(r.width) / f64::from(surface_img.width.max(1));
            let sy = f64::from(r.height) / f64::from(surface_img.height.max(1));
            let transform = Affine::translate((f64::from(r.x), f64::from(r.y)))
                * Affine::scale_non_uniform(sx, sy);
            let brush = peniko::ImageBrush::new(surface_img.clone())
                .with_quality(peniko::ImageQuality::Medium)
                .with_alpha(effective_opacity);
            scene.draw_image(&brush, transform);
            scene.pop_layer();
        }
    }

    if self_visible && node.tag() == Some("svg") {
        crate::svg::paint(
            scene,
            nodes,
            node_id,
            r,
            style.text_color.unwrap_or(tokens.text),
            effective_opacity,
        );
    }
    if paint_self {
        if let Some(painters) = extras.canvas_painters {
            let canvas_key = node
                .attr("data-aeon-canvas")
                .or_else(|| (node.tag() == Some("canvas")).then(|| node.attr("id")).flatten());
            if let Some(painter) = canvas_key.and_then(|k| painters.get(k)) {
                scene.push_clip_layer(Affine::IDENTITY, &rrect);
                painter(scene, r, extras.time_secs, effective_opacity);
                scene.pop_layer();
            }
        }
    }

    if self_visible && (node.text().is_some() || node.is_text_input()) {
        if let Some(text_layout) = layout.text_layouts.get(&node_id) {
            let border = if node.is_text_input() {
                style.border_edges()
            } else {
                crate::style::Edges::ZERO
            };
            let origin_x = (r.x + style.padding.left + border.left) as f64;
            let origin_y = (r.y + style.padding.top + border.top) as f64;
            let text_clip = if clips { child_clip } else { clip };
            if let Some(carousel) = layout
                .text_carousels
                .get(&node_id)
                .filter(|c| matches!(c.state, aeon_core::TextOverflowState::Carousel | aeon_core::TextOverflowState::Paused))
            {
                let offset = layout.carousel_offsets.get(&node_id).copied().unwrap_or(0.0) as f64;
                let cycle_px = (carousel.text_width + carousel.gap_px) as f64;
                if let Some(range) = node.text_selection {
                    paint_byte_range_selection(scene, text_layout, range, (origin_x - offset, origin_y), tokens, effective_opacity);
                }
                paint_text_layout(
                    scene,
                    text_layout,
                    origin_x - offset,
                    origin_y,
                    effective_opacity,
                    scale_factor,
                    text_clip,
                    transformed,
                    style.text_underline,
                    style.text_strikethrough,
                );
                if offset > 0.0 || carousel.state == aeon_core::TextOverflowState::Carousel {
                    paint_text_layout(
                        scene,
                        text_layout,
                        origin_x - offset + cycle_px,
                        origin_y,
                        effective_opacity,
                        scale_factor,
                        text_clip,
                        transformed,
                        style.text_underline,
                        style.text_strikethrough,
                    );
                }
            } else {
                if node.focused && node.is_text_input() && node.selection_range().is_some() {
                    paint_text_selection(
                        scene,
                        node,
                        text_layout,
                        origin_x,
                        origin_y,
                        tokens,
                        effective_opacity,
                    );
                } else if let Some(range) = node.text_selection {
                    paint_byte_range_selection(
                        scene,
                        text_layout,
                        range,
                        (origin_x, origin_y),
                        tokens,
                        effective_opacity,
                    );
                }
                paint_text_layout(
                    scene,
                    text_layout,
                    origin_x,
                    origin_y,
                    effective_opacity,
                    scale_factor,
                    text_clip,
                    transformed,
                    style.text_underline,
                    style.text_strikethrough,
                );
            }
            if node.is_text_input() {
                paint_ime_preedit_underline(
                    scene,
                    node,
                    text_layout,
                    origin_x,
                    origin_y,
                    tokens,
                    effective_opacity,
                );
            }
        }
    }

    if node.focused
        && node.is_text_input()
        && node
            .preedit
            .as_ref()
            .is_none_or(|preedit| preedit.cursor.is_some())
    {
        paint_caret(
            scene,
            node,
            computed,
            layout.text_layouts.get(&node_id),
            tokens,
            effective_opacity,
        );
    }

    let mut child_hash = FnvHasher::new();
    let mut children_bounds = Rect::ZERO;
    let mut any_dynamic = false;
    let mut any_sticky_or_fixed = false;

    let needs_z_sort = node.children.len() > 1
        && node
            .children
            .iter()
            .any(|&cid| layout.get(cid).is_some_and(|c| c.style.z_index != 0));
    if !needs_z_sort {
        for &child_id in &node.children {
            let (cfp, cb, cdyn, csf) = paint_node_cached(
                scene,
                nodes,
                child_id,
                layout,
                tokens,
                effective_opacity,
                scale_factor,
                transformed,
                child_clip,
                painted_images,
                extras,
                fixed_nodes.as_deref_mut(),
                ctx,
            );
            child_hash.write_u64(cfp);
            children_bounds = children_bounds.union(cb);
            any_dynamic |= cdyn;
            any_sticky_or_fixed |= csf;
        }
    } else {
        let mut ordered = node.children.clone();
        ordered.sort_by_key(|&cid| layout.get(cid).map_or(0, |c| c.style.z_index));
        for child_id in ordered {
            let (cfp, cb, cdyn, csf) = paint_node_cached(
                scene,
                nodes,
                child_id,
                layout,
                tokens,
                effective_opacity,
                scale_factor,
                transformed,
                child_clip,
                painted_images,
                extras,
                fixed_nodes.as_deref_mut(),
                ctx,
            );
            child_hash.write_u64(cfp);
            children_bounds = children_bounds.union(cb);
            any_dynamic |= cdyn;
            any_sticky_or_fixed |= csf;
        }
    }

    if paint_self
        && !style.scrollbar_hidden
        && style.overflow_y == Overflow::Scroll
        && computed.content_height > r.height
    {
        paint_vertical_scrollbar(scene, node, computed, tokens, effective_opacity);
    }

    if clips {
        scene.pop_layer();
        children_bounds = children_bounds.intersect(r).unwrap_or(Rect::ZERO);
    }
    if pushed_clip_path {
        scene.pop_layer();
    }

    (child_hash.finish(), children_bounds, any_dynamic, any_sticky_or_fixed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peniko::Color as PenikoColor;
    use crate::style::{Edges, Style};
    use crate::types::{NodeKind, Rect, ScrollState};

    fn test_tokens() -> ThemeTokens {
        crate::theme::tokens_for(aeon_ui::AeonTheme::Default, aeon_ui::AeonMode::Dark)
    }

    fn make_computed(rect: Rect, style: Style) -> ComputedNode {
        ComputedNode {
            local_rect: rect,
            abs_rect: rect,
            style,
            content_width: rect.width,
            content_height: rect.height,
            sticky_offset: (0.0, 0.0),
        }
    }

    #[test]
    fn paints_rounded_box_and_border() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let box_id = NodeId(1);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children.push(box_id);
        let mut card = NodeData::new(box_id, NodeKind::Element { tag: "div".into() });
        card.parent = Some(root_id);

        let nodes = vec![Some(root), Some(card)];
        let mut layout = ComputedLayout {
            viewport_width: 400.0,
            viewport_height: 300.0,
            ..Default::default()
        };
        layout.nodes.insert(
            root_id,
            make_computed(Rect::new(0.0, 0.0, 400.0, 300.0), Style::new()),
        );
        layout.nodes.insert(
            box_id,
            make_computed(
                Rect::new(20.0, 20.0, 160.0, 80.0),
                Style::new()
                    .bg(tokens.surface)
                    .border(2.0, tokens.border_strong)
                    .rounded(8.0),
            ),
        );

        let mut painter = VelloPainter::new();
        assert!(painter.is_dirty());
        painter.paint(&nodes, root_id, &layout, &tokens);
        assert!(!painter.is_dirty());
        let scene = painter.scene();
        assert!(!scene.encoding().is_empty());
        // 1 fill (background) + 1 stroke (border) = 2 draw ops
        assert_eq!(scene.encoding().draw_tags.len(), 2);
    }

    #[test]
    fn skips_display_none_and_zero_opacity_subtrees() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let hidden_id = NodeId(1);
        let hidden_child_id = NodeId(2);
        let transparent_id = NodeId(3);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children = vec![hidden_id, transparent_id];

        let mut hidden = NodeData::new(hidden_id, NodeKind::Element { tag: "div".into() });
        hidden.children.push(hidden_child_id);
        let hidden_child = NodeData::new(hidden_child_id, NodeKind::Element { tag: "div".into() });
        let transparent = NodeData::new(transparent_id, NodeKind::Element { tag: "div".into() });

        let nodes = vec![
            Some(root),
            Some(hidden),
            Some(hidden_child),
            Some(transparent),
        ];
        let mut layout = ComputedLayout::default();
        layout.nodes.insert(
            root_id,
            make_computed(Rect::new(0.0, 0.0, 400.0, 300.0), Style::new()),
        );
        layout.nodes.insert(
            hidden_id,
            make_computed(
                Rect::new(0.0, 0.0, 100.0, 100.0),
                Style::new().hidden().bg(tokens.accent),
            ),
        );
        layout.nodes.insert(
            hidden_child_id,
            make_computed(
                Rect::new(10.0, 10.0, 50.0, 50.0),
                Style::new().bg(tokens.danger),
            ),
        );
        layout.nodes.insert(
            transparent_id,
            make_computed(
                Rect::new(120.0, 0.0, 100.0, 100.0),
                Style::new().opacity(0.0).bg(tokens.success),
            ),
        );

        let mut scene = Scene::new();
        paint_scene(&mut scene, &nodes, root_id, &layout, &tokens);
        assert!(scene.encoding().is_empty());
    }

    #[test]
    fn paints_focus_ring_and_input_caret() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let input_id = NodeId(1);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children.push(input_id);

        let mut input = NodeData::new(
            input_id,
            NodeKind::Element {
                tag: "input".into(),
            },
        );
        input.focused = true;
        input.input_value = "hello".into();
        input.caret_pos = 5;

        let nodes = vec![Some(root), Some(input)];
        let mut layout = ComputedLayout::default();
        layout.nodes.insert(
            root_id,
            make_computed(Rect::new(0.0, 0.0, 400.0, 300.0), Style::new()),
        );
        layout.nodes.insert(
            input_id,
            make_computed(
                Rect::new(10.0, 10.0, 200.0, 36.0),
                Style::new().bg(tokens.surface).rounded(6.0).pxy(8.0, 6.0),
            ),
        );

        let mut scene = Scene::new();
        paint_scene(&mut scene, &nodes, root_id, &layout, &tokens);
        // 1 background fill + 1 focus ring stroke + 1 caret fill = 3 draw ops
        assert_eq!(scene.encoding().draw_tags.len(), 3);
    }

    #[test]
    fn paints_focus_ring_for_keyboard_focused_button_but_not_pointer_focused() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let btn_id = NodeId(1);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children.push(btn_id);

        let mut btn = NodeData::new(btn_id, NodeKind::Element { tag: "button".into() });
        btn.focused = true;
        btn.focus_visible = false; // pointer focus

        let mut layout = ComputedLayout::default();
        layout.nodes.insert(root_id, make_computed(Rect::new(0.0, 0.0, 400.0, 300.0), Style::new()));
        layout.nodes.insert(
            btn_id,
            make_computed(
                Rect::new(10.0, 10.0, 120.0, 36.0),
                Style::new().bg(tokens.surface).rounded(6.0),
            ),
        );

        let nodes_pointer = vec![Some(root.clone()), Some(btn.clone())];
        let mut scene_pointer = Scene::new();
        paint_scene(&mut scene_pointer, &nodes_pointer, root_id, &layout, &tokens);
        // Pointer-focused button: background fill only (no focus ring).
        assert_eq!(scene_pointer.encoding().draw_tags.len(), 1);

        btn.focus_visible = true; // keyboard focus
        let nodes_keyboard = vec![Some(root), Some(btn)];
        let mut scene_keyboard = Scene::new();
        paint_scene(&mut scene_keyboard, &nodes_keyboard, root_id, &layout, &tokens);
        // Keyboard-focused button: background fill + focus ring stroke = 2 draw ops.
        assert_eq!(scene_keyboard.encoding().draw_tags.len(), 2);
    }

    #[test]
    fn paints_clip_layer_and_scrollbar_when_overflowing() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let scroll_id = NodeId(1);
        let child_id = NodeId(2);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children.push(scroll_id);

        let mut scroller = NodeData::new(scroll_id, NodeKind::Element { tag: "div".into() });
        scroller.children.push(child_id);
        scroller.scroll = ScrollState {
            scroll_x: 0.0,
            scroll_y: 100.0,
            content_width: 200.0,
            content_height: 600.0,
            viewport_width: 200.0,
            viewport_height: 150.0,
        };

        let child = NodeData::new(child_id, NodeKind::Element { tag: "div".into() });

        let nodes = vec![Some(root), Some(scroller), Some(child)];
        let mut layout = ComputedLayout::default();
        layout.nodes.insert(
            root_id,
            make_computed(Rect::new(0.0, 0.0, 400.0, 300.0), Style::new()),
        );
        let mut scroll_computed = make_computed(
            Rect::new(0.0, 0.0, 200.0, 150.0),
            Style::new().bg(tokens.surface).scroll_y(),
        );
        scroll_computed.content_height = 600.0;
        layout.nodes.insert(scroll_id, scroll_computed);
        layout.nodes.insert(
            child_id,
            make_computed(
                Rect::new(0.0, -100.0, 200.0, 600.0),
                Style::new().bg(tokens.surface_raised),
            ),
        );

        let mut scene = Scene::new();
        paint_scene(&mut scene, &nodes, root_id, &layout, &tokens);
        // Background + clip push + child fill + scrollbar thumb + clip pop
        assert!(!scene.encoding().is_empty());
        assert!(scene.encoding().draw_tags.len() >= 5);
    }

    #[test]
    fn sorts_children_stably_by_z_index() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let high_z = NodeId(1);
        let low_z = NodeId(2);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children = vec![high_z, low_z];
        let n1 = NodeData::new(high_z, NodeKind::Element { tag: "div".into() });
        let n2 = NodeData::new(low_z, NodeKind::Element { tag: "div".into() });

        let nodes = vec![Some(root), Some(n1), Some(n2)];
        let mut layout = ComputedLayout::default();
        layout.nodes.insert(
            root_id,
            make_computed(Rect::new(0.0, 0.0, 200.0, 200.0), Style::new()),
        );
        layout.nodes.insert(
            high_z,
            make_computed(
                Rect::new(0.0, 0.0, 50.0, 50.0),
                Style::new().z(10).bg(Color::rgb(255, 0, 0)),
            ),
        );
        layout.nodes.insert(
            low_z,
            make_computed(
                Rect::new(0.0, 0.0, 50.0, 50.0),
                Style::new().z(1).bg(Color::rgb(0, 0, 255)),
            ),
        );

        let mut scene = Scene::new();
        paint_scene(&mut scene, &nodes, root_id, &layout, &tokens);
        // Two fills; draw_data stores one packed RGBA u32 per solid brush in paint order.
        // low_z (blue) must be painted before high_z (red).
        assert_eq!(scene.encoding().draw_tags.len(), 2);
        let draw_data = &scene.encoding().draw_data;
        assert_eq!(draw_data.len(), 2);

        let mut blue_ref = Scene::new();
        blue_ref.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            Color::rgb(0, 0, 255).to_peniko(),
            None,
            &KurboRect::new(0.0, 0.0, 50.0, 50.0),
        );
        let mut red_ref = Scene::new();
        red_ref.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            Color::rgb(255, 0, 0).to_peniko(),
            None,
            &KurboRect::new(0.0, 0.0, 50.0, 50.0),
        );
        assert_eq!(draw_data[0], blue_ref.encoding().draw_data[0]);
        assert_eq!(draw_data[1], red_ref.encoding().draw_data[0]);
    }

    #[test]
    fn clip_hidden_pushes_clip_without_scrollbar() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let clip_id = NodeId(1);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children.push(clip_id);
        let clipper = NodeData::new(clip_id, NodeKind::Element { tag: "div".into() });

        let nodes = vec![Some(root), Some(clipper)];
        let mut layout = ComputedLayout::default();
        layout.nodes.insert(
            root_id,
            make_computed(Rect::new(0.0, 0.0, 200.0, 200.0), Style::new()),
        );
        let mut clipped = make_computed(
            Rect::new(0.0, 0.0, 100.0, 100.0),
            Style {
                padding: Edges::ZERO,
                ..Style::new().clip()
            },
        );
        clipped.content_height = 500.0;
        layout.nodes.insert(clip_id, clipped);

        let mut scene = Scene::new();
        paint_scene(&mut scene, &nodes, root_id, &layout, &tokens);
        // Only clip push + clip pop (2 draw ops), no scrollbar thumb for Overflow::Hidden.
        assert_eq!(scene.encoding().draw_tags.len(), 2);
    }

    #[test]
    fn paints_parley_glyph_runs_when_text_layout_present() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let text_id = NodeId(1);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children.push(text_id);
        let text_node = NodeData::new(
            text_id,
            NodeKind::Text {
                content: "Aeon Native".into(),
            },
        );

        let mut font_cx = parley::FontContext::new();
        let mut layout_cx: parley::LayoutContext<[u8; 4]> = parley::LayoutContext::new();
        let mut builder = layout_cx.ranged_builder(&mut font_cx, "Aeon Native", 1.0, true);
        builder.push_default(parley::StyleProperty::FontSize(14.0));
        builder.push_default(parley::StyleProperty::Brush([230, 233, 239, 255]));
        let mut text_layout = builder.build("Aeon Native");
        text_layout.break_all_lines(Some(200.0));
        text_layout.align(
            Some(200.0),
            parley::Alignment::Start,
            parley::AlignmentOptions::default(),
        );

        let has_glyphs = text_layout.lines().any(|line| {
            line.items().any(|item| match item {
                parley::PositionedLayoutItem::GlyphRun(run) => run.glyphs().next().is_some(),
                _ => false,
            })
        });

        let nodes = vec![Some(root), Some(text_node)];
        let mut layout = ComputedLayout::default();
        layout.nodes.insert(
            root_id,
            make_computed(Rect::new(0.0, 0.0, 200.0, 60.0), Style::new()),
        );
        layout.nodes.insert(
            text_id,
            make_computed(Rect::new(10.0, 10.0, 180.0, 24.0), Style::new()),
        );
        layout.text_layouts.insert(text_id, text_layout);

        let mut scene = Scene::new();
        paint_scene(&mut scene, &nodes, root_id, &layout, &tokens);
        if has_glyphs {
            // Crisp physical-pixel text emits a nearest-neighbor raster image strip (or
            // glyph runs for vector fallbacks such as transformed / >72px / color glyphs).
            assert!(!scene.encoding().draw_tags.is_empty());
            assert!(!scene.encoding().resources.patches.is_empty());
        }
    }

    #[test]
    fn clip_path_scrollbar_hidden_and_canvas_painter_hook() {
        use std::sync::{Arc, Mutex};
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let scroll_id = NodeId(1);
        let canvas_id = NodeId(2);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children.extend([scroll_id, canvas_id]);

        let scroll_node = NodeData::new(scroll_id, NodeKind::Element { tag: "div".into() });
        let mut canvas_node = NodeData::new(canvas_id, NodeKind::Element { tag: "canvas".into() });
        canvas_node.attrs.insert("data-aeon-canvas".into(), "auth-mesh".into());

        let nodes = vec![Some(root), Some(scroll_node), Some(canvas_node)];
        let mut layout = ComputedLayout::default();
        layout.nodes.insert(root_id, make_computed(Rect::new(0.0, 0.0, 300.0, 200.0), Style::new()));

        let mut scroll_style = Style::new().scroll_y();
        scroll_style.scrollbar_hidden = true;
        scroll_style.clip_path = Some(crate::style::ClipPath::Circle {
            radius: None,
            cx: crate::style::Length::Percent(50.0),
            cy: crate::style::Length::Percent(50.0),
        });
        let mut scroll_comp = make_computed(Rect::new(0.0, 0.0, 100.0, 100.0), scroll_style);
        scroll_comp.content_height = 500.0;
        layout.nodes.insert(scroll_id, scroll_comp);
        layout.nodes.insert(canvas_id, make_computed(Rect::new(10.0, 10.0, 200.0, 120.0), Style::new()));

        let observed = Arc::new(Mutex::new(Vec::new()));
        let obs_clone = Arc::clone(&observed);
        let mut painter = VelloPainter::new();
        painter.register_canvas_painter("auth-mesh", move |scene, rect, t, _op| {
            obs_clone.lock().unwrap().push((rect.width, rect.height, t));
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                PenikoColor::from_rgba8(64, 160, 255, 255),
                None,
                &KurboRect::new(rect.x as f64, rect.y as f64, (rect.x + rect.width) as f64, (rect.y + rect.height) as f64),
            );
        });
        painter.set_time_secs(1.5);
        let scene = painter.paint(&nodes, root_id, &layout, &tokens);
        assert!(!scene.encoding().draw_tags.is_empty());
        assert_eq!(*observed.lock().unwrap(), vec![(200.0, 120.0, 1.5)]);
    }

    #[test]
    fn fractional_shift_repaints_instead_of_blurring_cached_text() {
        let tokens = test_tokens();
        let root_id = NodeId(0);
        let text_id = NodeId(1);

        let mut root = NodeData::new(root_id, NodeKind::Root);
        root.children.push(text_id);
        let text = NodeData::new(text_id, NodeKind::Text { content: "Crisp".into() });
        let nodes = vec![Some(root), Some(text)];

        let make_layout = |y: f32| {
            let mut layout = ComputedLayout {
                viewport_width: 400.0,
                viewport_height: 200.0,
                ..ComputedLayout::default()
            };
            layout
                .nodes
                .insert(root_id, make_computed(Rect::new(0.0, 0.0, 400.0, 200.0), Style::new()));
            layout
                .nodes
                .insert(text_id, make_computed(Rect::new(20.0, y, 100.0, 20.0), Style::new()));
            layout
        };

        let mut painter = VelloPainter::new();
        let empty = HashSet::new();

        // Initial frame at y = 20.0, scale = 1.25.
        let _ = painter.paint_incremental(&nodes, root_id, &make_layout(20.0), &tokens, 1.25, &empty, false, true);

        // Shift by 4.0 logical px = 5.0 physical px (exact integer) -> leaf cache reused.
        let _ = painter.paint_incremental(&nodes, root_id, &make_layout(24.0), &tokens, 1.25, &empty, false, true);
        assert_eq!(painter.paint_stats().subtrees_reused, 1);

        // Shift by 1.0 logical px = 1.25 physical px (fractional) -> must repaint instead of translating.
        let _ = painter.paint_incremental(&nodes, root_id, &make_layout(25.0), &tokens, 1.25, &empty, false, true);
        assert_eq!(painter.paint_stats().subtrees_reused, 0);

        // Subsequent unchanged frame at y = 25.0 -> cache hit again.
        let _ = painter.paint_incremental(&nodes, root_id, &make_layout(25.0), &tokens, 1.25, &empty, false, true);
        assert_eq!(painter.paint_stats().subtrees_reused, 1);

        assert!(is_physical_pixel_aligned(0.8, 4.0, 1.25));
        assert!(!is_physical_pixel_aligned(1.0, 0.0, 1.25));
        assert!(!is_physical_pixel_aligned(0.0, 0.5, 1.0));
    }
}
