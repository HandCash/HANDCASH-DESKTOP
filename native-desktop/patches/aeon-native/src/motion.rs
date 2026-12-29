//! Deterministic CSS transition and animation engine for `aeon-native`.
//!
//! - Interpolates colors in perceptually uniform Oklab space.
//! - Strictly respects `prefers-reduced-motion`: when enabled, transitions snap
//!   immediately and continuous animations are suppressed.
//! - Zero background wakeups when idle (`has_active()` returns `false`).

use std::collections::HashMap;
use std::sync::Arc;

use crate::style::{
    AnimationDirection, AnimationFillMode, AnimationKind, BoxShadow, Color, Gradient,
    GradientStop, KeyframeStop, Keyframes, Length, Style, TimingFunction, Transform,
    TransitionProperty, TransitionSpec,
};
use crate::types::NodeId;

#[derive(Debug, Clone)]
struct ActiveTransition {
    from: Style,
    to: Style,
    start_secs: f64,
    spec: TransitionSpec,
}

#[derive(Debug, Clone)]
struct NodeMotion {
    last_target: Style,
    last_displayed: Style,
    transition: Option<ActiveTransition>,
    anim_kind: AnimationKind,
    anim_name: Option<Arc<str>>,
    anim_start_secs: f64,
    anim_paused_elapsed_ms: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
struct CarouselMotion {
    start_secs: f64,
    paused_elapsed_ms: Option<f32>,
}

/// Tracks active visual transitions, keyframe presets, and text carousels per arena node.
#[derive(Debug, Default)]
pub struct MotionEngine {
    nodes: HashMap<NodeId, NodeMotion>,
    carousels: HashMap<NodeId, CarouselMotion>,
    active: bool,
    carousel_active: bool,
}

impl MotionEngine {
    /// Returns `true` if at least one node currently has an in-flight transition, animation, or carousel.
    pub fn has_active(&self) -> bool {
        self.active || self.carousel_active
    }

    /// Clear all motion state (e.g. on full scene reset).
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.carousels.clear();
        self.active = false;
        self.carousel_active = false;
    }

    /// Advance and apply active transitions/animations onto `resolved` styles at `now_secs`.
    ///
    /// Returns `true` if another animation frame should be scheduled.
    pub fn apply(
        &mut self,
        resolved: &mut HashMap<NodeId, Style>,
        now_secs: f64,
        reduced_motion: bool,
    ) -> bool {
        self.nodes.retain(|id, _| resolved.contains_key(id));

        if reduced_motion {
            for (&id, style) in resolved.iter() {
                self.nodes.insert(
                    id,
                    NodeMotion {
                        last_target: style.clone(),
                        last_displayed: style.clone(),
                        transition: None,
                        anim_kind: AnimationKind::None,
                        anim_name: None,
                        anim_start_secs: now_secs,
                        anim_paused_elapsed_ms: None,
                    },
                );
            }
            self.active = false;
            return false;
        }

        let mut any_active = false;

        for (&id, target) in resolved.iter_mut() {
            let target_snapshot = target.clone();
            let entry = self.nodes.entry(id).or_insert_with(|| NodeMotion {
                last_target: target_snapshot.clone(),
                last_displayed: target_snapshot.clone(),
                transition: None,
                anim_kind: AnimationKind::None,
                anim_name: None,
                anim_start_secs: now_secs,
                anim_paused_elapsed_ms: None,
            });

            // 1. Detect target changes eligible for transition.
            if let Some(spec) = target_snapshot.transition {
                if spec.property != TransitionProperty::None
                    && spec.duration_ms > 0.0
                    && property_changed(&entry.last_target, &target_snapshot, spec.property)
                {
                    entry.transition = Some(ActiveTransition {
                        from: entry.last_displayed.clone(),
                        to: target_snapshot.clone(),
                        start_secs: now_secs,
                        spec,
                    });
                }
            } else {
                entry.transition = None;
            }

            // 2. Sample active transition if in flight.
            let mut finished_transition = false;
            if let Some(tr) = &entry.transition {
                let elapsed_ms = ((now_secs - tr.start_secs) * 1000.0) as f32 - tr.spec.delay_ms;
                if elapsed_ms < 0.0 {
                    interpolate_style(target, &tr.from, &tr.to, 0.0, tr.spec.property);
                    any_active = true;
                } else if elapsed_ms >= tr.spec.duration_ms {
                    finished_transition = true;
                } else {
                    let raw_t = (elapsed_ms / tr.spec.duration_ms).clamp(0.0, 1.0);
                    let eased = tr.spec.timing.sample(raw_t);
                    interpolate_style(target, &tr.from, &tr.to, eased, tr.spec.property);
                    any_active = true;
                }
            }
            if finished_transition {
                entry.transition = None;
            }

            // 3. Apply continuous/one-shot animation preset or custom @keyframes if configured.
            if let Some(anim) = &target_snapshot.animation {
                let runnable = target_snapshot.display != crate::style::Display::None
                    && anim.kind != AnimationKind::None
                    && (anim.kind != AnimationKind::Custom || anim.keyframes.is_some())
                    && anim.duration_ms > 0.0;
                if runnable {
                    if entry.anim_kind != anim.kind || entry.anim_name != anim.name {
                        entry.anim_kind = anim.kind;
                        entry.anim_name = anim.name.clone();
                        entry.anim_start_secs = now_secs;
                        entry.anim_paused_elapsed_ms = if anim.paused { Some(0.0) } else { None };
                    }
                    let elapsed_ms = if anim.paused {
                        let frozen = *entry.anim_paused_elapsed_ms.get_or_insert(
                            ((now_secs - entry.anim_start_secs) * 1000.0) as f32,
                        );
                        frozen - anim.delay_ms
                    } else {
                        if let Some(frozen) = entry.anim_paused_elapsed_ms.take() {
                            entry.anim_start_secs = now_secs - (frozen as f64 / 1000.0);
                        }
                        ((now_secs - entry.anim_start_secs) * 1000.0) as f32 - anim.delay_ms
                    };
                    if elapsed_ms < 0.0 {
                        if matches!(
                            anim.fill_mode,
                            AnimationFillMode::Backwards | AnimationFillMode::Both
                        ) {
                            let start_phase = match anim.direction {
                                AnimationDirection::Reverse
                                | AnimationDirection::AlternateReverse => 1.0,
                                _ => 0.0,
                            };
                            apply_animation(target, anim, start_phase);
                        }
                        if !anim.paused {
                            any_active = true;
                        }
                    } else {
                        let total_iters = if anim.infinite {
                            f32::INFINITY
                        } else {
                            anim.iterations.max(0.0)
                        };
                        let cycle = elapsed_ms / anim.duration_ms;
                        if cycle < total_iters {
                            let iter_idx = cycle.floor() as u32;
                            let raw_phase = cycle.fract();
                            let phase = apply_direction(raw_phase, iter_idx, anim.direction);
                            apply_animation(target, anim, phase);
                            if !anim.paused {
                                any_active = true;
                            }
                        } else if matches!(
                            anim.fill_mode,
                            AnimationFillMode::Forwards | AnimationFillMode::Both
                        ) && total_iters > 0.0
                        {
                            let last_iter = (total_iters.ceil() as u32).saturating_sub(1);
                            let end_raw = if total_iters.fract() == 0.0 {
                                1.0
                            } else {
                                total_iters.fract()
                            };
                            let end_phase = apply_direction(end_raw, last_iter, anim.direction);
                            apply_animation(target, anim, end_phase);
                        }
                    }
                } else {
                    entry.anim_kind = AnimationKind::None;
                    entry.anim_name = None;
                    entry.anim_paused_elapsed_ms = None;
                }
            } else {
                entry.anim_kind = AnimationKind::None;
                entry.anim_name = None;
                entry.anim_paused_elapsed_ms = None;
            }

            entry.last_target = target_snapshot;
            entry.last_displayed = target.clone();
        }

        self.active = any_active;
        any_active
    }

    /// Advance active `TextOverflowMode::Carousel` scroll offsets deterministically at `now_secs`.
    ///
    /// Returns `true` if at least one carousel is actively scrolling (unpaused and not reduced-motion).
    pub fn apply_carousels(
        &mut self,
        carousels: &HashMap<NodeId, crate::types::TextCarouselMetrics>,
        offsets: &mut HashMap<NodeId, f32>,
        now_secs: f64,
        reduced_motion: bool,
    ) -> bool {
        self.carousels.retain(|id, _| carousels.contains_key(id));
        offsets.retain(|id, _| carousels.contains_key(id));

        if reduced_motion || carousels.is_empty() {
            for &id in carousels.keys() {
                offsets.insert(id, 0.0);
                self.carousels.insert(
                    id,
                    CarouselMotion {
                        start_secs: now_secs,
                        paused_elapsed_ms: None,
                    },
                );
            }
            self.carousel_active = false;
            return false;
        }

        let mut any_active = false;
        for (&id, metrics) in carousels {
            match metrics.state {
                aeon_core::TextOverflowState::Fits | aeon_core::TextOverflowState::Truncate => {
                    self.carousels.remove(&id);
                    offsets.remove(&id);
                }
                aeon_core::TextOverflowState::Paused => {
                    let entry = self.carousels.entry(id).or_insert(CarouselMotion {
                        start_secs: now_secs,
                        paused_elapsed_ms: Some(0.0),
                    });
                    let frozen = *entry.paused_elapsed_ms.get_or_insert_with(|| {
                        ((now_secs - entry.start_secs).max(0.0) * 1000.0) as f32
                    });
                    let cycle_px = (metrics.text_width + metrics.gap_px).max(1.0);
                    let phase = (frozen / metrics.duration_ms.max(1.0)).rem_euclid(1.0);
                    offsets.insert(id, phase * cycle_px);
                }
                aeon_core::TextOverflowState::Carousel => {
                    let entry = self.carousels.entry(id).or_insert(CarouselMotion {
                        start_secs: now_secs,
                        paused_elapsed_ms: None,
                    });
                    if let Some(frozen) = entry.paused_elapsed_ms.take() {
                        entry.start_secs = now_secs - (frozen as f64 / 1000.0);
                    }
                    let elapsed_ms = ((now_secs - entry.start_secs).max(0.0) * 1000.0) as f32;
                    let cycle_px = (metrics.text_width + metrics.gap_px).max(1.0);
                    let phase = (elapsed_ms / metrics.duration_ms.max(1.0)).rem_euclid(1.0);
                    offsets.insert(id, phase * cycle_px);
                    any_active = true;
                }
            }
        }
        self.carousel_active = any_active;
        any_active
    }
}

fn property_changed(a: &Style, b: &Style, prop: TransitionProperty) -> bool {
    match prop {
        TransitionProperty::None => false,
        TransitionProperty::Opacity => (a.opacity - b.opacity).abs() > 1e-4,
        TransitionProperty::Background => {
            a.background != b.background || a.background_gradient != b.background_gradient
        }
        TransitionProperty::Color => a.text_color != b.text_color,
        TransitionProperty::BorderColor => {
            a.border_color != b.border_color || a.border_colors != b.border_colors
        }
        TransitionProperty::Transform => a.transform != b.transform,
        TransitionProperty::BoxShadow => a.box_shadows != b.box_shadows,
        TransitionProperty::BorderRadius => {
            (a.border_radius - b.border_radius).abs() > 1e-3 || a.corner_radii != b.corner_radii
        }
        TransitionProperty::Colors => {
            a.background != b.background
                || a.background_gradient != b.background_gradient
                || a.text_color != b.text_color
                || a.border_color != b.border_color
                || a.border_colors != b.border_colors
        }
        TransitionProperty::All => {
            (a.opacity - b.opacity).abs() > 1e-4
                || a.background != b.background
                || a.background_gradient != b.background_gradient
                || a.text_color != b.text_color
                || a.border_color != b.border_color
                || a.border_colors != b.border_colors
                || a.transform != b.transform
                || a.box_shadows != b.box_shadows
                || (a.border_radius - b.border_radius).abs() > 1e-3
                || (a.backdrop_blur - b.backdrop_blur).abs() > 1e-3
        }
    }
}

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_opt_color(a: Option<Color>, b: Option<Color>, t: f32) -> Option<Color> {
    match (a, b) {
        (Some(ca), Some(cb)) => Some(Color::lerp_oklab(ca, cb, t)),
        (Some(ca), None) => Some(Color::lerp_oklab(ca, ca.with_alpha(0), t)),
        (None, Some(cb)) => Some(Color::lerp_oklab(cb.with_alpha(0), cb, t)),
        (None, None) => None,
    }
}

fn lerp_length(a: Length, b: Length, t: f32) -> Length {
    match (a, b) {
        (Length::Px(x), Length::Px(y)) => Length::Px(lerp_f32(x, y, t)),
        (Length::Percent(x), Length::Percent(y)) => Length::Percent(lerp_f32(x, y, t)),
        (Length::Calc { percent: pa, px: xa }, Length::Calc { percent: pb, px: xb }) => {
            Length::Calc {
                percent: lerp_f32(pa, pb, t),
                px: lerp_f32(xa, xb, t),
            }
        }
        (Length::Calc { percent: pa, px: xa }, Length::Px(xb)) => Length::Calc {
            percent: lerp_f32(pa, 0.0, t),
            px: lerp_f32(xa, xb, t),
        },
        (Length::Px(xa), Length::Calc { percent: pb, px: xb }) => Length::Calc {
            percent: lerp_f32(0.0, pb, t),
            px: lerp_f32(xa, xb, t),
        },
        (Length::Calc { percent: pa, px: xa }, Length::Percent(pb)) => Length::Calc {
            percent: lerp_f32(pa, pb, t),
            px: lerp_f32(xa, 0.0, t),
        },
        (Length::Percent(pa), Length::Calc { percent: pb, px: xb }) => Length::Calc {
            percent: lerp_f32(pa, pb, t),
            px: lerp_f32(0.0, xb, t),
        },
        _ => if t < 0.5 { a } else { b },
    }
}

fn lerp_transform(a: Option<Transform>, b: Option<Transform>, t: f32) -> Option<Transform> {
    if a.is_none() && b.is_none() {
        return None;
    }
    let ta = a.unwrap_or_default();
    let tb = b.unwrap_or_default();
    let out = Transform {
        translate_x: lerp_length(ta.translate_x, tb.translate_x, t),
        translate_y: lerp_length(ta.translate_y, tb.translate_y, t),
        scale_x: lerp_f32(ta.scale_x, tb.scale_x, t),
        scale_y: lerp_f32(ta.scale_y, tb.scale_y, t),
        rotate_deg: lerp_f32(ta.rotate_deg, tb.rotate_deg, t),
    };
    if out.is_identity() {
        None
    } else {
        Some(out)
    }
}

fn lerp_gradient(a: &Option<Gradient>, b: &Option<Gradient>, t: f32) -> Option<Gradient> {
    match (a, b) {
        (
            Some(Gradient::Linear { angle_deg: aa, stops: sa }),
            Some(Gradient::Linear { angle_deg: ab, stops: sb }),
        ) if sa.len() == sb.len() => Some(Gradient::Linear {
            angle_deg: lerp_f32(*aa, *ab, t),
            stops: sa
                .iter()
                .zip(sb.iter())
                .map(|(x, y)| GradientStop {
                    offset: lerp_f32(x.offset, y.offset, t),
                    color: Color::lerp_oklab(x.color, y.color, t),
                })
                .collect(),
        }),
        (
            Some(Gradient::Radial { cx: cxa, cy: cya, stops: sa }),
            Some(Gradient::Radial { cx: cxb, cy: cyb, stops: sb }),
        ) if sa.len() == sb.len() => Some(Gradient::Radial {
            cx: lerp_f32(*cxa, *cxb, t),
            cy: lerp_f32(*cya, *cyb, t),
            stops: sa
                .iter()
                .zip(sb.iter())
                .map(|(x, y)| GradientStop {
                    offset: lerp_f32(x.offset, y.offset, t),
                    color: Color::lerp_oklab(x.color, y.color, t),
                })
                .collect(),
        }),
        _ => if t < 0.5 { a.clone() } else { b.clone() },
    }
}

fn lerp_shadows(a: &[BoxShadow], b: &[BoxShadow], t: f32) -> Vec<BoxShadow> {
    let len = a.len().max(b.len());
    if len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let sa = a.get(i).copied();
        let sb = b.get(i).copied();
        match (sa, sb) {
            (Some(x), Some(y)) if x.inset == y.inset => out.push(BoxShadow {
                offset_x: lerp_f32(x.offset_x, y.offset_x, t),
                offset_y: lerp_f32(x.offset_y, y.offset_y, t),
                blur: lerp_f32(x.blur, y.blur, t).max(0.0),
                spread: lerp_f32(x.spread, y.spread, t),
                color: Color::lerp_oklab(x.color, y.color, t),
                inset: x.inset,
            }),
            (Some(x), None) => out.push(BoxShadow {
                color: Color::lerp_oklab(x.color, x.color.with_alpha(0), t),
                ..x
            }),
            (None, Some(y)) => out.push(BoxShadow {
                color: Color::lerp_oklab(y.color.with_alpha(0), y.color, t),
                ..y
            }),
            (Some(x), Some(y)) => out.push(if t < 0.5 { x } else { y }),
            (None, None) => {}
        }
    }
    out
}

fn interpolate_style(dst: &mut Style, from: &Style, to: &Style, t: f32, prop: TransitionProperty) {
    let all = prop == TransitionProperty::All;
    let colors = all || prop == TransitionProperty::Colors;
    if all || prop == TransitionProperty::Opacity {
        dst.opacity = lerp_f32(from.opacity, to.opacity, t).clamp(0.0, 1.0);
    }
    if colors || prop == TransitionProperty::Background {
        dst.background = lerp_opt_color(from.background, to.background, t);
        dst.background_gradient = lerp_gradient(&from.background_gradient, &to.background_gradient, t);
    }
    if colors || prop == TransitionProperty::Color {
        dst.text_color = lerp_opt_color(from.text_color, to.text_color, t);
    }
    if colors || prop == TransitionProperty::BorderColor {
        dst.border_color = lerp_opt_color(from.border_color, to.border_color, t);
        if from.border_colors.is_some() || to.border_colors.is_some() {
            let fc = from.border_colors.unwrap_or([from.border_color; 4]);
            let tc = to.border_colors.unwrap_or([to.border_color; 4]);
            dst.border_colors = Some([
                lerp_opt_color(fc[0], tc[0], t),
                lerp_opt_color(fc[1], tc[1], t),
                lerp_opt_color(fc[2], tc[2], t),
                lerp_opt_color(fc[3], tc[3], t),
            ]);
        }
    }
    if all || prop == TransitionProperty::Transform {
        dst.transform = lerp_transform(from.transform, to.transform, t);
    }
    if all || prop == TransitionProperty::BoxShadow {
        dst.box_shadows = lerp_shadows(&from.box_shadows, &to.box_shadows, t);
    }
    if all || prop == TransitionProperty::BorderRadius {
        dst.border_radius = lerp_f32(from.border_radius, to.border_radius, t).max(0.0);
    }
    if all {
        dst.backdrop_blur = lerp_f32(from.backdrop_blur, to.backdrop_blur, t).max(0.0);
    }
}

fn apply_direction(phase: f32, iter_idx: u32, dir: AnimationDirection) -> f32 {
    let p = phase.clamp(0.0, 1.0);
    match dir {
        AnimationDirection::Normal => p,
        AnimationDirection::Reverse => 1.0 - p,
        AnimationDirection::Alternate => {
            if iter_idx % 2 == 1 { 1.0 - p } else { p }
        }
        AnimationDirection::AlternateReverse => {
            if iter_idx % 2 == 0 { 1.0 - p } else { p }
        }
    }
}

fn apply_animation(style: &mut Style, anim: &crate::style::AnimationSpec, phase: f32) {
    if anim.kind == AnimationKind::Custom {
        if let Some(kf) = &anim.keyframes {
            apply_custom_keyframes(style, kf, phase, anim.timing);
        }
    } else {
        apply_animation_preset(style, anim.kind, phase, anim.timing);
    }
}

fn apply_custom_keyframes(
    style: &mut Style,
    kf: &Keyframes,
    phase: f32,
    timing: TimingFunction,
) {
    if kf.stops.is_empty() {
        return;
    }
    let base = style.clone();
    let p = phase.clamp(0.0, 1.0);
    let mut prev: Option<&KeyframeStop> = None;
    let mut next: Option<&KeyframeStop> = None;
    for stop in &kf.stops {
        if stop.offset <= p {
            prev = Some(stop);
        }
        if stop.offset >= p && next.is_none() {
            next = Some(stop);
        }
    }
    let (o0, o1) = (
        prev.map_or(0.0, |s| s.offset),
        next.map_or(1.0, |s| s.offset),
    );
    let local_t = if (o1 - o0).abs() < 1e-6 {
        1.0
    } else {
        timing.sample(((p - o0) / (o1 - o0)).clamp(0.0, 1.0))
    };

    let from_opacity = prev.and_then(|s| s.opacity).unwrap_or(base.opacity);
    let to_opacity = next.and_then(|s| s.opacity).unwrap_or(base.opacity);
    if prev.is_some_and(|s| s.opacity.is_some()) || next.is_some_and(|s| s.opacity.is_some()) {
        style.opacity = lerp_f32(from_opacity, to_opacity, local_t).clamp(0.0, 1.0);
    }

    if prev.is_some_and(|s| s.transform.is_some()) || next.is_some_and(|s| s.transform.is_some()) {
        let from_tr = prev.and_then(|s| s.transform).or(base.transform);
        let to_tr = next.and_then(|s| s.transform).or(base.transform);
        style.transform = lerp_transform(from_tr, to_tr, local_t);
    }

    if prev.is_some_and(|s| s.background.is_some()) || next.is_some_and(|s| s.background.is_some()) {
        let from_bg = prev.and_then(|s| s.background).or(base.background);
        let to_bg = next.and_then(|s| s.background).or(base.background);
        style.background = lerp_opt_color(from_bg, to_bg, local_t);
    }

    if prev.is_some_and(|s| s.background_gradient.is_some())
        || next.is_some_and(|s| s.background_gradient.is_some())
    {
        let from_g = prev
            .and_then(|s| s.background_gradient.clone())
            .or_else(|| base.background_gradient.clone());
        let to_g = next
            .and_then(|s| s.background_gradient.clone())
            .or_else(|| base.background_gradient.clone());
        style.background_gradient = lerp_gradient(&from_g, &to_g, local_t);
    }

    if prev.is_some_and(|s| s.text_color.is_some()) || next.is_some_and(|s| s.text_color.is_some()) {
        let from_c = prev.and_then(|s| s.text_color).or(base.text_color);
        let to_c = next.and_then(|s| s.text_color).or(base.text_color);
        style.text_color = lerp_opt_color(from_c, to_c, local_t);
    }

    if prev.is_some_and(|s| s.border_color.is_some())
        || next.is_some_and(|s| s.border_color.is_some())
    {
        let from_c = prev.and_then(|s| s.border_color).or(base.border_color);
        let to_c = next.and_then(|s| s.border_color).or(base.border_color);
        style.border_color = lerp_opt_color(from_c, to_c, local_t);
    }

    if prev.is_some_and(|s| s.border_radius.is_some())
        || next.is_some_and(|s| s.border_radius.is_some())
    {
        let from_r = prev.and_then(|s| s.border_radius).unwrap_or(base.border_radius);
        let to_r = next.and_then(|s| s.border_radius).unwrap_or(base.border_radius);
        style.border_radius = lerp_f32(from_r, to_r, local_t).max(0.0);
    }

    if prev.is_some_and(|s| s.box_shadows.is_some())
        || next.is_some_and(|s| s.box_shadows.is_some())
    {
        let from_sh = prev
            .and_then(|s| s.box_shadows.as_deref())
            .unwrap_or(&base.box_shadows);
        let to_sh = next
            .and_then(|s| s.box_shadows.as_deref())
            .unwrap_or(&base.box_shadows);
        style.box_shadows = lerp_shadows(from_sh, to_sh, local_t);
    }
}

fn apply_animation_preset(
    style: &mut Style,
    kind: AnimationKind,
    phase: f32,
    timing: crate::style::TimingFunction,
) {
    match kind {
        AnimationKind::None | AnimationKind::Custom => {}
        AnimationKind::Pulse => {
            let wave = (phase * std::f32::consts::TAU).cos() * 0.5 + 0.5;
            style.opacity = (style.opacity * (0.55 + 0.45 * wave)).clamp(0.0, 1.0);
        }
        AnimationKind::Spin => {
            let mut tr = style.transform.unwrap_or_default();
            tr.rotate_deg = (tr.rotate_deg + phase * 360.0) % 360.0;
            style.transform = Some(tr);
        }
        AnimationKind::Bounce => {
            let s = (phase * std::f32::consts::PI).sin();
            let mut tr = style.transform.unwrap_or_default();
            let base_y = match tr.translate_y {
                Length::Px(px) => px,
                _ => 0.0,
            };
            tr.translate_y = Length::Px(base_y - 6.0 * s * s);
            style.transform = Some(tr);
        }
        AnimationKind::Ping => {
            let eased = timing.sample(phase);
            let mut tr = style.transform.unwrap_or_default();
            let scale = 1.0 + 0.35 * eased;
            tr.scale_x *= scale;
            tr.scale_y *= scale;
            style.transform = Some(tr);
            style.opacity = (style.opacity * (1.0 - eased)).clamp(0.0, 1.0);
        }
        AnimationKind::Shimmer => {
            let wave = (phase * std::f32::consts::TAU).sin() * 0.5 + 0.5;
            style.opacity = (style.opacity * (0.78 + 0.22 * wave)).clamp(0.0, 1.0);
        }
    }
}
