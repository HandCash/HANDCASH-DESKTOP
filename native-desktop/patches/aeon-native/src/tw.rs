//! Tailwind-v4-inspired utility styling layer for `aeon-native`.
//!
//! Composes directly with `aeon_core::tokens` (via [`ThemeTokens`]) and Aeon statechart
//! attributes (`data-aeon-state`, `data-aeon-part`) plus interactive states (`hover:`,
//! `focus:`, `focus-visible:`, `active:`, `disabled:`, `checked:`, `state-*:`, `dark:`,
//! `light:`, `motion-reduce:`, `motion-safe:`).
//!
//! Usage with [`crate::TreeBuilder`] / [`crate::NodeBuilder`]:
//! ```ignore
//! b.button(row)
//!     .aeon_part("button", "root", status)
//!     .tw("px-4 py-2 rounded-lg bg-accent text-on-accent font-medium hover:bg-accent-hover active:scale-95 focus-visible:ring-2 state-loading:opacity-70 state-loading:animate-pulse transition-all duration-150");
//! ```

use crate::css::Environment;
use crate::style::{
    AlignItems, AnimationKind, AnimationSpec, BoxShadow, Color, Display, FlexDirection, FlexWrap,
    FontWeight, Gradient, GradientStop, GridStyle, JustifyContent, Length, Overflow, Position,
    Style, TextAlign, TextTransform, ThemeTokens, TimingFunction, Transform, TransitionProperty,
    TransitionSpec, UserSelect,
};
use crate::types::NodeData;

/// Context used to evaluate utility variants against a live node.
#[derive(Debug, Clone, Copy)]
pub struct VariantContext<'a> {
    pub hovered: bool,
    pub active: bool,
    pub focused: bool,
    pub focus_visible: bool,
    pub disabled: bool,
    pub checked: bool,
    pub aeon_state: Option<&'a str>,
    pub aeon_part: Option<&'a str>,
    pub dark_mode: bool,
    pub reduced_motion: bool,
}

impl<'a> VariantContext<'a> {
    pub fn from_node(node: &'a NodeData, tokens: &ThemeTokens, env: Environment) -> Self {
        Self {
            hovered: node.hovered,
            active: node.active,
            focused: node.focused,
            focus_visible: node.focused && node.focus_visible,
            disabled: node.is_disabled(),
            checked: is_node_checked(node),
            aeon_state: node.attr("data-aeon-state"),
            aeon_part: node.attr("data-aeon-part"),
            dark_mode: is_dark_tokens(tokens),
            reduced_motion: env.reduced_motion,
        }
    }

    /// Compact bitmask of interactive boolean flags for cascade cache invalidation.
    pub fn state_bits(node: &NodeData) -> u8 {
        let mut bits = 0u8;
        if node.hovered {
            bits |= 1 << 0;
        }
        if node.active {
            bits |= 1 << 1;
        }
        if node.focused {
            bits |= 1 << 2;
        }
        if node.focus_visible {
            bits |= 1 << 3;
        }
        if node.is_disabled() {
            bits |= 1 << 4;
        }
        if is_node_checked(node) {
            bits |= 1 << 5;
        }
        bits
    }
}

fn is_node_checked(node: &NodeData) -> bool {
    node.attrs.get("checked").is_some_and(|v| v != "false")
        || node.attrs.get("selected").is_some_and(|v| v != "false")
        || node.attr("aria-checked") == Some("true")
        || node
            .attr("data-aeon-state")
            .is_some_and(|s| s.split_whitespace().any(|t| matches!(t, "checked" | "on")))
}

/// Build a fresh [`Style`] from utility classes and [`ThemeTokens`] (non-interactive defaults).
pub fn style(classes: &str, tokens: &ThemeTokens) -> Style {
    let mut s = Style::new();
    apply(&mut s, classes, tokens);
    s
}

/// Apply Tailwind-v4-inspired utility classes to `style` using [`ThemeTokens`].
pub fn apply(style: &mut Style, classes: &str, tokens: &ThemeTokens) {
    let ctx = VariantContext {
        hovered: false,
        active: false,
        focused: false,
        focus_visible: false,
        disabled: false,
        checked: false,
        aeon_state: None,
        aeon_part: None,
        dark_mode: is_dark_tokens(tokens),
        reduced_motion: false,
    };
    apply_with_context(style, classes, ctx, tokens);
}

/// Apply Tailwind-v4-inspired utility classes to `style` with full live node variant evaluation.
pub fn apply_for_node(
    style: &mut Style,
    classes: &str,
    node: &NodeData,
    tokens: &ThemeTokens,
    env: Environment,
) {
    let ctx = VariantContext::from_node(node, tokens, env);
    apply_with_context(style, classes, ctx, tokens);
}

#[derive(Default)]
struct GradientBuilder {
    kind: Option<GradientKind>,
    from: Option<Color>,
    via: Option<Color>,
    to: Option<Color>,
}

#[derive(Clone, Copy)]
enum GradientKind {
    Linear(f32),
    Radial,
}

#[derive(Default)]
struct RingBuilder {
    width: Option<f32>,
    color: Option<Color>,
}

/// Core evaluator supporting chained variants (`hover:state-open:bg-accent/80`).
pub fn apply_with_context(
    style: &mut Style,
    classes: &str,
    ctx: VariantContext<'_>,
    tokens: &ThemeTokens,
) {
    let mut grad = GradientBuilder::default();
    let mut ring = RingBuilder::default();

    for raw_token in classes.split_whitespace() {
        let (variants, utility) = split_variants(raw_token);
        if !variants_match(&variants, ctx) {
            continue;
        }
        apply_utility(style, utility, tokens, &mut grad, &mut ring);
    }

    // Finalize composed gradient utilities (`bg-gradient-to-r from-accent via-surface to-bg`).
    if let Some(kind) = grad.kind {
        let mut stops = Vec::with_capacity(3);
        match (grad.from, grad.via, grad.to) {
            (Some(f), Some(v), Some(t)) => {
                stops.push(GradientStop { offset: 0.0, color: f });
                stops.push(GradientStop { offset: 0.5, color: v });
                stops.push(GradientStop { offset: 1.0, color: t });
            }
            (Some(f), None, Some(t)) => {
                stops.push(GradientStop { offset: 0.0, color: f });
                stops.push(GradientStop { offset: 1.0, color: t });
            }
            (Some(f), Some(v), None) => {
                stops.push(GradientStop { offset: 0.0, color: f });
                stops.push(GradientStop { offset: 0.5, color: v });
                stops.push(GradientStop { offset: 1.0, color: v.with_alpha(0) });
            }
            (Some(f), None, None) => {
                stops.push(GradientStop { offset: 0.0, color: f });
                stops.push(GradientStop { offset: 1.0, color: f.with_alpha(0) });
            }
            (None, Some(v), Some(t)) => {
                stops.push(GradientStop { offset: 0.0, color: v.with_alpha(0) });
                stops.push(GradientStop { offset: 0.5, color: v });
                stops.push(GradientStop { offset: 1.0, color: t });
            }
            (None, None, Some(t)) => {
                stops.push(GradientStop { offset: 0.0, color: t.with_alpha(0) });
                stops.push(GradientStop { offset: 1.0, color: t });
            }
            _ => {}
        }
        if stops.len() >= 2 {
            style.background_gradient = Some(match kind {
                GradientKind::Linear(angle_deg) => Gradient::Linear { angle_deg, stops },
                GradientKind::Radial => Gradient::Radial {
                    cx: 0.5,
                    cy: 0.5,
                    stops,
                },
            });
        }
    }

    // Finalize ring utility (`ring`, `ring-2`, `ring-accent/50`).
    if let Some(width) = ring.width {
        if width > 0.0 {
            let color = ring.color.unwrap_or(tokens.focus_ring);
            style.box_shadows.push(BoxShadow {
                offset_x: 0.0,
                offset_y: 0.0,
                blur: 0.0,
                spread: width,
                color,
                inset: false,
            });
        }
    }
}

fn is_dark_tokens(tokens: &ThemeTokens) -> bool {
    let luma = 0.2126 * (tokens.bg.r as f32) + 0.7152 * (tokens.bg.g as f32) + 0.0722 * (tokens.bg.b as f32);
    luma < 128.0
}

fn split_variants(token: &str) -> (Vec<&str>, &str) {
    let mut variants = Vec::new();
    let mut start = 0usize;
    let mut bracket_depth = 0u32;
    for (idx, ch) in token.char_indices() {
        match ch {
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            ':' if bracket_depth == 0 => {
                variants.push(&token[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    (variants, &token[start..])
}

fn variants_match(variants: &[&str], ctx: VariantContext<'_>) -> bool {
    variants.iter().all(|&v| match v {
        "hover" => ctx.hovered,
        "active" => ctx.active,
        "focus" => ctx.focused,
        "focus-visible" => ctx.focus_visible,
        "disabled" => ctx.disabled,
        "enabled" => !ctx.disabled,
        "checked" => ctx.checked,
        "unchecked" => !ctx.checked,
        "dark" => ctx.dark_mode,
        "light" => !ctx.dark_mode,
        "motion-reduce" => ctx.reduced_motion,
        "motion-safe" => !ctx.reduced_motion,
        _ => {
            if let Some(expected) = v.strip_prefix("state-") {
                ctx.aeon_state
                    .is_some_and(|s| s == expected || s.split_whitespace().any(|t| t == expected))
            } else if let Some(expected) = v.strip_prefix("part-") {
                ctx.aeon_part == Some(expected)
            } else if let Some(inner) = v.strip_prefix("data-[").and_then(|s| s.strip_suffix(']')) {
                if let Some((k, val)) = inner.split_once('=') {
                    match k {
                        "aeon-state" | "state" => ctx.aeon_state == Some(val.trim_matches('\"')),
                        "aeon-part" | "part" => ctx.aeon_part == Some(val.trim_matches('\"')),
                        _ => false,
                    }
                } else {
                    false
                }
            } else {
                false
            }
        }
    })
}

fn apply_utility(
    s: &mut Style,
    u: &str,
    tokens: &ThemeTokens,
    grad: &mut GradientBuilder,
    ring: &mut RingBuilder,
) {
    // Display & flex/grid direction
    match u {
        "flex" | "inline-flex" => {
            s.display = Display::Flex;
            return;
        }
        "grid" | "inline-grid" => {
            s.display = Display::Grid;
            return;
        }
        "block" | "inline" | "inline-block" => {
            s.display = Display::Block;
            return;
        }
        "hidden" => {
            s.display = Display::None;
            return;
        }
        "flex-row" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::Row;
            return;
        }
        "flex-col" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::Column;
            return;
        }
        "flex-row-reverse" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::RowReverse;
            return;
        }
        "flex-col-reverse" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::ColumnReverse;
            return;
        }
        "flex-wrap" => {
            s.flex_wrap = FlexWrap::Wrap;
            return;
        }
        "flex-nowrap" => {
            s.flex_wrap = FlexWrap::NoWrap;
            return;
        }
        "flex-wrap-reverse" => {
            s.flex_wrap = FlexWrap::WrapReverse;
            return;
        }
        "flex-1" => {
            s.flex_grow = 1.0;
            s.flex_shrink = 1.0;
            s.flex_basis = Length::Percent(0.0);
            return;
        }
        "flex-auto" => {
            s.flex_grow = 1.0;
            s.flex_shrink = 1.0;
            s.flex_basis = Length::Auto;
            return;
        }
        "flex-initial" => {
            s.flex_grow = 0.0;
            s.flex_shrink = 1.0;
            s.flex_basis = Length::Auto;
            return;
        }
        "flex-none" => {
            s.flex_grow = 0.0;
            s.flex_shrink = 0.0;
            s.flex_basis = Length::Auto;
            return;
        }
        "grow" => {
            s.flex_grow = 1.0;
            return;
        }
        "grow-0" => {
            s.flex_grow = 0.0;
            return;
        }
        "shrink" => {
            s.flex_shrink = 1.0;
            return;
        }
        "shrink-0" => {
            s.flex_shrink = 0.0;
            return;
        }
        "items-start" => { s.align_items = AlignItems::Start; return; }
        "items-center" => { s.align_items = AlignItems::Center; return; }
        "items-end" => { s.align_items = AlignItems::End; return; }
        "items-stretch" => { s.align_items = AlignItems::Stretch; return; }
        "items-baseline" => { s.align_items = AlignItems::Baseline; return; }
        "self-start" => { s.align_self = Some(AlignItems::Start); return; }
        "self-center" => { s.align_self = Some(AlignItems::Center); return; }
        "self-end" => { s.align_self = Some(AlignItems::End); return; }
        "self-stretch" => { s.align_self = Some(AlignItems::Stretch); return; }
        "self-baseline" => { s.align_self = Some(AlignItems::Baseline); return; }
        "justify-start" => { s.justify_content = JustifyContent::Start; return; }
        "justify-center" => { s.justify_content = JustifyContent::Center; return; }
        "justify-end" => { s.justify_content = JustifyContent::End; return; }
        "justify-between" => { s.justify_content = JustifyContent::SpaceBetween; return; }
        "justify-around" => { s.justify_content = JustifyContent::SpaceAround; return; }
        "justify-evenly" => { s.justify_content = JustifyContent::SpaceEvenly; return; }
        "justify-stretch" => { s.justify_content = JustifyContent::Stretch; return; }
        "relative" => { s.position = Position::Relative; return; }
        "absolute" => { s.position = Position::Absolute; return; }
        "fixed" => { s.position = Position::Fixed; return; }
        "sticky" => { s.position = Position::Sticky; return; }
        "overflow-hidden" | "overflow-clip" => {
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Hidden;
            return;
        }
        "overflow-auto" | "overflow-scroll" => {
            s.overflow_x = Overflow::Scroll;
            s.overflow_y = Overflow::Scroll;
            return;
        }
        "overflow-visible" => {
            s.overflow_x = Overflow::Visible;
            s.overflow_y = Overflow::Visible;
            return;
        }
        "overflow-x-hidden" => { s.overflow_x = Overflow::Hidden; return; }
        "overflow-x-auto" | "overflow-x-scroll" => { s.overflow_x = Overflow::Scroll; return; }
        "overflow-y-hidden" => { s.overflow_y = Overflow::Hidden; return; }
        "overflow-y-auto" | "overflow-y-scroll" => { s.overflow_y = Overflow::Scroll; return; }
        "invisible" => { s.visibility_hidden = true; return; }
        "visible" => { s.visibility_hidden = false; return; }
        "pointer-events-none" => { s.pointer_events_none = true; return; }
        "pointer-events-auto" => { s.pointer_events_none = false; return; }
        "select-none" => { s.user_select = UserSelect::None; return; }
        "select-text" => { s.user_select = UserSelect::Text; return; }
        "select-all" => { s.user_select = UserSelect::All; return; }
        "select-auto" => { s.user_select = UserSelect::Auto; return; }
        "aspect-square" => { s.aspect_ratio = Some(1.0); return; }
        "aspect-video" => { s.aspect_ratio = Some(16.0 / 9.0); return; }
        // Typography keywords
        "font-normal" => { s.font_weight = FontWeight::Normal; return; }
        "font-medium" => { s.font_weight = FontWeight::Medium; return; }
        "font-semibold" => { s.font_weight = FontWeight::SemiBold; return; }
        "font-bold" => { s.font_weight = FontWeight::Bold; return; }
        "font-extrabold" => { s.font_weight = FontWeight::Numeric(800); return; }
        "font-mono" => { s.monospace = true; return; }
        "font-sans" => { s.monospace = false; return; }
        "italic" => { s.italic = true; return; }
        "not-italic" => { s.italic = false; return; }
        "tabular-nums" => { s.tabular_nums = true; return; }
        "proportional-nums" | "normal-nums" => { s.tabular_nums = false; return; }
        "uppercase" => { s.text_transform = TextTransform::Uppercase; return; }
        "lowercase" => { s.text_transform = TextTransform::Lowercase; return; }
        "capitalize" => { s.text_transform = TextTransform::Capitalize; return; }
        "normal-case" => { s.text_transform = TextTransform::None; return; }
        "text-left" | "text-start" => { s.text_align = TextAlign::Start; return; }
        "text-center" => { s.text_align = TextAlign::Center; return; }
        "text-right" | "text-end" => { s.text_align = TextAlign::End; return; }
        "text-justify" => { s.text_align = TextAlign::Justify; return; }
        "whitespace-nowrap" => { s.white_space_nowrap = true; return; }
        "truncate" => {
            s.white_space_nowrap = true;
            s.overflow_x = Overflow::Hidden;
            s.text_overflow_ellipsis = true;
            return;
        }
        "tracking-tighter" => { s.letter_spacing = -0.8; return; }
        "tracking-tight" => { s.letter_spacing = -0.4; return; }
        "tracking-normal" => { s.letter_spacing = 0.0; return; }
        "tracking-wide" => { s.letter_spacing = 0.4; return; }
        "tracking-wider" => { s.letter_spacing = 0.8; return; }
        "tracking-widest" => { s.letter_spacing = 1.6; return; }
        "leading-none" => { s.line_height = 1.0; return; }
        "leading-tight" => { s.line_height = 1.2; return; }
        "leading-snug" => { s.line_height = 1.3; return; }
        "leading-normal" => { s.line_height = 1.45; return; }
        "leading-relaxed" => { s.line_height = 1.6; return; }
        "leading-loose" => { s.line_height = 1.85; return; }
        // Gradients
        "bg-gradient-to-t" | "bg-linear-to-t" => { grad.kind = Some(GradientKind::Linear(0.0)); return; }
        "bg-gradient-to-tr" | "bg-linear-to-tr" => { grad.kind = Some(GradientKind::Linear(45.0)); return; }
        "bg-gradient-to-r" | "bg-linear-to-r" => { grad.kind = Some(GradientKind::Linear(90.0)); return; }
        "bg-gradient-to-br" | "bg-linear-to-br" => { grad.kind = Some(GradientKind::Linear(135.0)); return; }
        "bg-gradient-to-b" | "bg-linear-to-b" => { grad.kind = Some(GradientKind::Linear(180.0)); return; }
        "bg-gradient-to-bl" | "bg-linear-to-bl" => { grad.kind = Some(GradientKind::Linear(225.0)); return; }
        "bg-gradient-to-l" | "bg-linear-to-l" => { grad.kind = Some(GradientKind::Linear(270.0)); return; }
        "bg-gradient-to-tl" | "bg-linear-to-tl" => { grad.kind = Some(GradientKind::Linear(315.0)); return; }
        "bg-radial" => { grad.kind = Some(GradientKind::Radial); return; }
        // Borders & Radii defaults
        "border" => {
            s.border_width = 1.0;
            if s.border_color.is_none() {
                s.border_color = Some(tokens.border);
            }
            return;
        }
        "border-t" => {
            let mut e = s.border_edges();
            e.top = 1.0;
            s.border_widths = Some(e);
            return;
        }
        "border-r" => {
            let mut e = s.border_edges();
            e.right = 1.0;
            s.border_widths = Some(e);
            return;
        }
        "border-b" => {
            let mut e = s.border_edges();
            e.bottom = 1.0;
            s.border_widths = Some(e);
            return;
        }
        "border-l" => {
            let mut e = s.border_edges();
            e.left = 1.0;
            s.border_widths = Some(e);
            return;
        }
        "rounded" => {
            s.border_radius = tokens.radius_md;
            s.corner_radii = None;
            return;
        }
        // Ring default
        "ring" => {
            ring.width = Some(2.0);
            return;
        }
        // Transitions
        "transition" => {
            s.transition = Some(TransitionSpec {
                property: TransitionProperty::Colors,
                duration_ms: 150.0,
                delay_ms: 0.0,
                timing: TimingFunction::EaseOut,
            });
            return;
        }
        "transition-none" => {
            s.transition = Some(TransitionSpec {
                property: TransitionProperty::None,
                duration_ms: 0.0,
                delay_ms: 0.0,
                timing: TimingFunction::Linear,
            });
            return;
        }
        "transition-all" => {
            let spec = s.transition.get_or_insert_with(TransitionSpec::default);
            spec.property = TransitionProperty::All;
            return;
        }
        "transition-colors" => {
            let spec = s.transition.get_or_insert_with(TransitionSpec::default);
            spec.property = TransitionProperty::Colors;
            return;
        }
        "transition-opacity" => {
            let spec = s.transition.get_or_insert_with(TransitionSpec::default);
            spec.property = TransitionProperty::Opacity;
            return;
        }
        "transition-transform" => {
            let spec = s.transition.get_or_insert_with(TransitionSpec::default);
            spec.property = TransitionProperty::Transform;
            return;
        }
        "transition-shadow" => {
            let spec = s.transition.get_or_insert_with(TransitionSpec::default);
            spec.property = TransitionProperty::BoxShadow;
            return;
        }
        "ease-linear" => {
            s.transition.get_or_insert_with(TransitionSpec::default).timing = TimingFunction::Linear;
            return;
        }
        "ease-in" => {
            s.transition.get_or_insert_with(TransitionSpec::default).timing = TimingFunction::EaseIn;
            return;
        }
        "ease-out" => {
            s.transition.get_or_insert_with(TransitionSpec::default).timing = TimingFunction::EaseOut;
            return;
        }
        "ease-in-out" => {
            s.transition.get_or_insert_with(TransitionSpec::default).timing = TimingFunction::EaseInOut;
            return;
        }
        // Animations
        "animate-none" => {
            s.animation = None;
            return;
        }
        "animate-pulse" => {
            s.animation = Some(AnimationSpec {
                kind: AnimationKind::Pulse,
                duration_ms: 2000.0,
                delay_ms: 0.0,
                timing: TimingFunction::EaseInOut,
                infinite: true,
                ..AnimationSpec::default()
            });
            return;
        }
        "animate-spin" => {
            s.animation = Some(AnimationSpec {
                kind: AnimationKind::Spin,
                duration_ms: 1000.0,
                delay_ms: 0.0,
                timing: TimingFunction::Linear,
                infinite: true,
                ..AnimationSpec::default()
            });
            return;
        }
        "animate-bounce" => {
            s.animation = Some(AnimationSpec {
                kind: AnimationKind::Bounce,
                duration_ms: 1000.0,
                delay_ms: 0.0,
                timing: TimingFunction::EaseInOut,
                infinite: true,
                ..AnimationSpec::default()
            });
            return;
        }
        "animate-ping" => {
            s.animation = Some(AnimationSpec {
                kind: AnimationKind::Ping,
                duration_ms: 1000.0,
                delay_ms: 0.0,
                timing: TimingFunction::EaseOut,
                infinite: true,
                ..AnimationSpec::default()
            });
            return;
        }
        "animate-shimmer" => {
            s.animation = Some(AnimationSpec {
                kind: AnimationKind::Shimmer,
                duration_ms: 1600.0,
                delay_ms: 0.0,
                timing: TimingFunction::EaseInOut,
                infinite: true,
                ..AnimationSpec::default()
            });
            return;
        }
        // Margin auto
        "mx-auto" => {
            s.margin_auto[1] = true;
            s.margin_auto[3] = true;
            return;
        }
        "my-auto" => {
            s.margin_auto[0] = true;
            s.margin_auto[2] = true;
            return;
        }
        "ml-auto" => { s.margin_auto[3] = true; return; }
        "mr-auto" => { s.margin_auto[1] = true; return; }
        _ => {}
    }

    // Cursor
    if let Some(cur) = u.strip_prefix("cursor-") {
        s.cursor = Some(cur.into());
        return;
    }

    // Grid columns / col-span
    if let Some(cols) = u.strip_prefix("grid-cols-") {
        if let Ok(n) = cols.parse::<u16>() {
            if n > 0 {
                use taffy::style_helpers::{fr, repeat};
                let g = s.grid.get_or_insert_with(|| Box::new(GridStyle::default()));
                g.template_columns = vec![repeat(
                    taffy::RepetitionCount::Count(n.min(64)),
                    vec![fr(1.0_f32)],
                )];
                return;
            }
        }
    }
    if let Some(span) = u.strip_prefix("col-span-") {
        if let Ok(n) = span.parse::<u16>() {
            if n > 0 {
                let g = s.grid.get_or_insert_with(|| Box::new(GridStyle::default()));
                g.column = Some(taffy::Line {
                    start: taffy::GridPlacement::Span(n),
                    end: taffy::GridPlacement::Auto,
                });
                return;
            }
        }
    }

    // Padding
    if let Some(val) = u.strip_prefix("p-") {
        if let Some(px) = parse_spacing(val) {
            s.padding = crate::style::Edges::all(px);
            return;
        }
    }
    if let Some(val) = u.strip_prefix("px-") {
        if let Some(px) = parse_spacing(val) {
            s.padding.left = px;
            s.padding.right = px;
            return;
        }
    }
    if let Some(val) = u.strip_prefix("py-") {
        if let Some(px) = parse_spacing(val) {
            s.padding.top = px;
            s.padding.bottom = px;
            return;
        }
    }
    if let Some(val) = u.strip_prefix("pt-") {
        if let Some(px) = parse_spacing(val) { s.padding.top = px; return; }
    }
    if let Some(val) = u.strip_prefix("pr-") {
        if let Some(px) = parse_spacing(val) { s.padding.right = px; return; }
    }
    if let Some(val) = u.strip_prefix("pb-") {
        if let Some(px) = parse_spacing(val) { s.padding.bottom = px; return; }
    }
    if let Some(val) = u.strip_prefix("pl-") {
        if let Some(px) = parse_spacing(val) { s.padding.left = px; return; }
    }

    // Margin
    if let Some(val) = u.strip_prefix("m-") {
        if let Some(px) = parse_spacing(val) {
            s.margin = crate::style::Edges::all(px);
            return;
        }
    }
    if let Some(val) = u.strip_prefix("mx-") {
        if let Some(px) = parse_spacing(val) {
            s.margin.left = px;
            s.margin.right = px;
            return;
        }
    }
    if let Some(val) = u.strip_prefix("my-") {
        if let Some(px) = parse_spacing(val) {
            s.margin.top = px;
            s.margin.bottom = px;
            return;
        }
    }
    if let Some(val) = u.strip_prefix("mt-") {
        if let Some(px) = parse_spacing(val) { s.margin.top = px; return; }
    }
    if let Some(val) = u.strip_prefix("mr-") {
        if let Some(px) = parse_spacing(val) { s.margin.right = px; return; }
    }
    if let Some(val) = u.strip_prefix("mb-") {
        if let Some(px) = parse_spacing(val) { s.margin.bottom = px; return; }
    }
    if let Some(val) = u.strip_prefix("ml-") {
        if let Some(px) = parse_spacing(val) { s.margin.left = px; return; }
    }

    // Gap
    if let Some(val) = u.strip_prefix("gap-x-") {
        if let Some(px) = parse_spacing(val) { s.gap_x = px; return; }
    }
    if let Some(val) = u.strip_prefix("gap-y-") {
        if let Some(px) = parse_spacing(val) { s.gap_y = px; return; }
    }
    if let Some(val) = u.strip_prefix("gap-") {
        if let Some(px) = parse_spacing(val) {
            s.gap_x = px;
            s.gap_y = px;
            return;
        }
    }

    // Sizing
    if let Some(val) = u.strip_prefix("size-") {
        if let Some(len) = parse_length(val) {
            s.width = len;
            s.height = len;
            return;
        }
    }
    if let Some(val) = u.strip_prefix("w-") {
        if let Some(len) = parse_length(val) { s.width = len; return; }
    }
    if let Some(val) = u.strip_prefix("h-") {
        if let Some(len) = parse_length(val) { s.height = len; return; }
    }
    if let Some(val) = u.strip_prefix("min-w-") {
        if let Some(len) = parse_length(val) { s.min_width = len; return; }
    }
    if let Some(val) = u.strip_prefix("max-w-") {
        if let Some(len) = parse_max_width(val) { s.max_width = len; return; }
    }
    if let Some(val) = u.strip_prefix("min-h-") {
        if let Some(len) = parse_length(val) { s.min_height = len; return; }
    }
    if let Some(val) = u.strip_prefix("max-h-") {
        if let Some(len) = parse_length(val) { s.max_height = len; return; }
    }

    // Inset & z-index
    if let Some(val) = u.strip_prefix("inset-") {
        if let Some(len) = parse_length(val) {
            s.inset_top = len;
            s.inset_right = len;
            s.inset_bottom = len;
            s.inset_left = len;
            return;
        }
    }
    if let Some(val) = u.strip_prefix("top-") {
        if let Some(len) = parse_length(val) { s.inset_top = len; return; }
    }
    if let Some(val) = u.strip_prefix("right-") {
        if let Some(len) = parse_length(val) { s.inset_right = len; return; }
    }
    if let Some(val) = u.strip_prefix("bottom-") {
        if let Some(len) = parse_length(val) { s.inset_bottom = len; return; }
    }
    if let Some(val) = u.strip_prefix("left-") {
        if let Some(len) = parse_length(val) { s.inset_left = len; return; }
    }
    if let Some(val) = u.strip_prefix("z-") {
        if let Ok(z) = val.parse::<i32>() { s.z_index = z; return; }
    }

    // Border radius
    if let Some(val) = u.strip_prefix("rounded-") {
        if let Some(r) = parse_radius(val, tokens) {
            s.border_radius = r;
            s.corner_radii = None;
            return;
        }
    }

    // Gradient stops
    if let Some(val) = u.strip_prefix("from-") {
        if let Some(c) = parse_color(val, tokens) {
            grad.from = Some(c);
            return;
        }
    }
    if let Some(val) = u.strip_prefix("via-") {
        if let Some(c) = parse_color(val, tokens) {
            grad.via = Some(c);
            return;
        }
    }
    if let Some(val) = u.strip_prefix("to-") {
        if let Some(c) = parse_color(val, tokens) {
            grad.to = Some(c);
            return;
        }
    }

    // Background color
    if let Some(val) = u.strip_prefix("bg-") {
        if let Some(c) = parse_color(val, tokens) {
            s.background = Some(c);
            return;
        }
    }

    // Text size or text color
    if let Some(val) = u.strip_prefix("text-") {
        if let Some((size, lh)) = parse_text_size(val) {
            s.font_size = size;
            if let Some(lh) = lh {
                s.line_height = lh;
            }
            return;
        }
        if let Some(c) = parse_color(val, tokens) {
            s.text_color = Some(c);
            return;
        }
    }

    // Border width or color
    if let Some(val) = u.strip_prefix("border-") {
        if let Ok(w) = val.parse::<f32>() {
            s.border_width = w;
            s.border_widths = None;
            return;
        }
        if let Some(c) = parse_color(val, tokens) {
            s.border_color = Some(c);
            s.border_colors = None;
            if s.border_width <= 0.0 && s.border_widths.is_none() {
                s.border_width = 1.0;
            }
            return;
        }
    }

    // Ring width or color
    if let Some(val) = u.strip_prefix("ring-") {
        if let Ok(w) = val.parse::<f32>() {
            ring.width = Some(w);
            return;
        }
        if let Some(c) = parse_color(val, tokens) {
            ring.color = Some(c);
            if ring.width.is_none() {
                ring.width = Some(2.0);
            }
            return;
        }
    }

    // Shadows & inset shadows
    if let Some(val) = u.strip_prefix("shadow-") {
        match val {
            "none" => { s.box_shadows.clear(); return; }
            "xs" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 1.0, blur: 2.0, spread: 0.0,
                    color: Color::rgba(0, 0, 0, 28), inset: false,
                });
                return;
            }
            "sm" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 2.0, blur: 4.0, spread: 0.0,
                    color: Color::rgba(0, 0, 0, 40), inset: false,
                });
                return;
            }
            "md" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 4.0, blur: 10.0, spread: -1.0,
                    color: Color::rgba(0, 0, 0, 56), inset: false,
                });
                return;
            }
            "lg" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 10.0, blur: 20.0, spread: -3.0,
                    color: Color::rgba(0, 0, 0, 72), inset: false,
                });
                return;
            }
            "xl" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 18.0, blur: 32.0, spread: -4.0,
                    color: Color::rgba(0, 0, 0, 88), inset: false,
                });
                return;
            }
            "2xl" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 24.0, blur: 48.0, spread: -6.0,
                    color: Color::rgba(0, 0, 0, 110), inset: false,
                });
                return;
            }
            "glow" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 0.0, blur: 24.0, spread: 2.0,
                    color: tokens.accent.with_alpha(96), inset: false,
                });
                return;
            }
            "inner" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 2.0, blur: 6.0, spread: 0.0,
                    color: Color::rgba(0, 0, 0, 76), inset: true,
                });
                return;
            }
            _ => {}
        }
    }
    if let Some(val) = u.strip_prefix("inset-shadow-") {
        match val {
            "xs" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 1.0, blur: 1.0, spread: 0.0,
                    color: Color::rgba(255, 255, 255, 28), inset: true,
                });
                return;
            }
            "sm" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 2.0, blur: 4.0, spread: 0.0,
                    color: Color::rgba(0, 0, 0, 64), inset: true,
                });
                return;
            }
            "md" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 4.0, blur: 10.0, spread: 0.0,
                    color: Color::rgba(0, 0, 0, 92), inset: true,
                });
                return;
            }
            "lg" => {
                s.box_shadows.push(BoxShadow {
                    offset_x: 0.0, offset_y: 6.0, blur: 16.0, spread: 1.0,
                    color: Color::rgba(0, 0, 0, 120), inset: true,
                });
                return;
            }
            _ => {}
        }
    }

    // Opacity
    if let Some(val) = u.strip_prefix("opacity-") {
        if let Some(arb) = strip_arbitrary(val) {
            if let Ok(v) = arb.parse::<f32>() {
                s.opacity = v.clamp(0.0, 1.0);
                return;
            }
        } else if let Ok(pct) = val.parse::<f32>() {
            s.opacity = (pct / 100.0).clamp(0.0, 1.0);
            return;
        }
    }

    // Backdrop blur & saturate
    if let Some(val) = u.strip_prefix("backdrop-blur-") {
        let blur = match val {
            "none" => Some(0.0),
            "xs" => Some(4.0),
            "sm" => Some(6.0),
            "md" => Some(12.0),
            "lg" => Some(16.0),
            "xl" => Some(24.0),
            "2xl" => Some(36.0),
            "3xl" => Some(48.0),
            _ => strip_arbitrary(val).and_then(parse_px_literal),
        };
        if let Some(px) = blur {
            s.backdrop_blur = px.max(0.0);
            return;
        }
    }
    if let Some(val) = u.strip_prefix("backdrop-saturate-") {
        if let Ok(pct) = val.parse::<f32>() {
            s.backdrop_saturate = Some((pct / 100.0).max(0.0));
            return;
        }
    }

    // Transition duration & delay
    if let Some(val) = u.strip_prefix("duration-") {
        let ms = strip_arbitrary(val)
            .and_then(|v| v.strip_suffix("ms").unwrap_or(v).parse::<f32>().ok())
            .or_else(|| val.parse::<f32>().ok());
        if let Some(ms) = ms {
            s.transition.get_or_insert_with(TransitionSpec::default).duration_ms = ms.max(0.0);
            return;
        }
    }
    if let Some(val) = u.strip_prefix("delay-") {
        if let Ok(ms) = val.parse::<f32>() {
            s.transition.get_or_insert_with(TransitionSpec::default).delay_ms = ms.max(0.0);
            return;
        }
    }

    // Transforms (scale, translate, rotate)
    let (neg, body) = match u.strip_prefix('-') {
        Some(rest) => (-1.0_f32, rest),
        None => (1.0_f32, u),
    };
    if let Some(val) = body.strip_prefix("scale-") {
        let factor = strip_arbitrary(val)
            .and_then(|v| v.parse::<f32>().ok())
            .or_else(|| val.parse::<f32>().ok().map(|p| p / 100.0));
        if let Some(f) = factor {
            let tr = s.transform.get_or_insert_with(Transform::default);
            tr.scale_x = f * neg;
            tr.scale_y = f * neg;
            return;
        }
    }
    if let Some(val) = body.strip_prefix("translate-x-") {
        if let Some(px) = parse_spacing(val) {
            let tr = s.transform.get_or_insert_with(Transform::default);
            tr.translate_x = Length::Px(px * neg);
            return;
        }
    }
    if let Some(val) = body.strip_prefix("translate-y-") {
        if let Some(px) = parse_spacing(val) {
            let tr = s.transform.get_or_insert_with(Transform::default);
            tr.translate_y = Length::Px(px * neg);
            return;
        }
    }
    if let Some(val) = body.strip_prefix("rotate-") {
        let deg = strip_arbitrary(val)
            .and_then(|v| v.strip_suffix("deg").unwrap_or(v).parse::<f32>().ok())
            .or_else(|| val.parse::<f32>().ok());
        if let Some(d) = deg {
            let tr = s.transform.get_or_insert_with(Transform::default);
            tr.rotate_deg = d * neg;
        }
    }
}

fn strip_arbitrary(val: &str) -> Option<&str> {
    val.strip_prefix('[')?.strip_suffix(']')
}

fn parse_px_literal(raw: &str) -> Option<f32> {
    let s = raw.trim();
    if let Some(n) = s.strip_suffix("px") {
        n.parse::<f32>().ok()
    } else if let Some(n) = s.strip_suffix("rem") {
        n.parse::<f32>().ok().map(|r| r * 16.0)
    } else {
        s.parse::<f32>().ok()
    }
}

fn parse_spacing(val: &str) -> Option<f32> {
    if let Some(arb) = strip_arbitrary(val) {
        return parse_px_literal(arb);
    }
    match val {
        "px" => Some(1.0),
        _ => val.parse::<f32>().ok().map(|n| n * 4.0),
    }
}

fn parse_length(val: &str) -> Option<Length> {
    if let Some(arb) = strip_arbitrary(val) {
        if let Some(p) = arb.strip_suffix('%') {
            return p.parse::<f32>().ok().map(Length::Percent);
        }
        return parse_px_literal(arb).map(Length::Px);
    }
    match val {
        "auto" => Some(Length::Auto),
        "full" | "screen" => Some(Length::Percent(100.0)),
        "1/2" => Some(Length::Percent(50.0)),
        "1/3" => Some(Length::Percent(33.3333)),
        "2/3" => Some(Length::Percent(66.6667)),
        "1/4" => Some(Length::Percent(25.0)),
        "3/4" => Some(Length::Percent(75.0)),
        "px" => Some(Length::Px(1.0)),
        _ => val.parse::<f32>().ok().map(|n| Length::Px(n * 4.0)),
    }
}

fn parse_max_width(val: &str) -> Option<Length> {
    match val {
        "xs" => Some(Length::Px(320.0)),
        "sm" => Some(Length::Px(384.0)),
        "md" => Some(Length::Px(448.0)),
        "lg" => Some(Length::Px(512.0)),
        "xl" => Some(Length::Px(576.0)),
        "2xl" => Some(Length::Px(672.0)),
        "3xl" => Some(Length::Px(768.0)),
        "4xl" => Some(Length::Px(896.0)),
        "5xl" => Some(Length::Px(1024.0)),
        "6xl" => Some(Length::Px(1152.0)),
        "7xl" => Some(Length::Px(1280.0)),
        _ => parse_length(val),
    }
}

fn parse_radius(val: &str, tokens: &ThemeTokens) -> Option<f32> {
    if let Some(arb) = strip_arbitrary(val) {
        return parse_px_literal(arb);
    }
    match val {
        "none" => Some(0.0),
        "xs" => Some((tokens.radius_sm * 0.5).max(2.0)),
        "sm" => Some(tokens.radius_sm),
        "md" => Some(tokens.radius_md),
        "lg" => Some(tokens.radius_lg),
        "xl" => Some((tokens.radius_lg + 4.0).max(12.0)),
        "2xl" => Some((tokens.radius_lg + 8.0).max(16.0)),
        "3xl" => Some((tokens.radius_lg + 16.0).max(24.0)),
        "full" => Some(9999.0),
        _ => None,
    }
}

fn parse_text_size(val: &str) -> Option<(f32, Option<f32>)> {
    if let Some(arb) = strip_arbitrary(val) {
        if let Some(px) = parse_px_literal(arb) {
            return Some((px, None));
        }
    }
    match val {
        "xs" => Some((12.0, Some(1.33))),
        "sm" => Some((13.0, Some(1.38))),
        "base" => Some((14.0, Some(1.45))),
        "lg" => Some((16.0, Some(1.45))),
        "xl" => Some((18.0, Some(1.35))),
        "2xl" => Some((22.0, Some(1.25))),
        "3xl" => Some((28.0, Some(1.2))),
        "4xl" => Some((36.0, Some(1.12))),
        "5xl" => Some((48.0, Some(1.05))),
        _ => None,
    }
}

fn parse_color(val: &str, tokens: &ThemeTokens) -> Option<Color> {
    let (base, alpha_override) = match val.rsplit_once('/') {
        Some((b, a)) => {
            let alpha = if let Some(arb) = strip_arbitrary(a) {
                arb.parse::<f32>().ok().map(|v| v.clamp(0.0, 1.0))
            } else {
                a.parse::<f32>().ok().map(|p| (p / 100.0).clamp(0.0, 1.0))
            };
            if alpha.is_some() {
                (b, alpha)
            } else {
                (val, None)
            }
        }
        None => (val, None),
    };

    let color = if let Some(arb) = strip_arbitrary(base) {
        Color::parse_hex(arb)?
    } else {
        match base {
            // Aeon single-source semantic tokens (from aeon_core::ResolvedTokens)
            "bg" | "canvas" => tokens.bg,
            "surface" => tokens.surface,
            "surface-sunken" | "surface-alt" => tokens.surface_sunken,
            "surface-raised" => tokens.surface_raised,
            "surface-overlay" | "surface-hover" => tokens.surface_overlay,
            "surface-subtle" | "surface-muted" => tokens.surface_subtle,
            "accent" | "primary" => tokens.accent,
            "accent-hover" | "primary-hover" => {
                Color::mix_oklab(tokens.accent, Color::WHITE, 0.86, 0.14, 1.0)
            }
            "fg" | "text" | "foreground" => tokens.text,
            "muted" | "text-muted" | "fg-muted" => tokens.text_muted,
            "on-accent" | "accent-fg" => tokens.accent_fg,
            "border" => tokens.border,
            "border-subtle" => tokens.border_subtle,
            "border-strong" => tokens.border_strong,
            "focus" | "focus-ring" => tokens.focus_ring,
            "backdrop" => tokens.backdrop,
            "danger" | "destructive" => tokens.danger,
            "on-danger" => tokens.on_danger,
            "success" => tokens.success,
            "on-success" => tokens.on_success,
            "warning" => tokens.warning,
            "on-warning" => tokens.on_warning,
            "info" => tokens.info,
            "on-info" => tokens.on_info,
            // Standard neutrals
            "transparent" => Color::TRANSPARENT,
            "white" => Color::WHITE,
            "black" => Color::BLACK,
            _ => return None,
        }
    };

    Some(match alpha_override {
        Some(frac) => {
            let scaled = ((color.a as f32 / 255.0) * frac * 255.0).round().clamp(0.0, 255.0) as u8;
            color.with_alpha(scaled)
        }
        None => color,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::tokens_for;
    use crate::types::{NodeId, NodeKind};
    use aeon_ui::{AeonMode, AeonTheme};

    #[test]
    fn resolves_aeon_tokens_opacity_and_arbitrary_values() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let s = style(
            "flex flex-col gap-4 p-6 w-[320px] rounded-xl bg-surface/80 border border-accent/50 text-fg font-semibold backdrop-blur-lg shadow-lg",
            &tokens,
        );
        assert_eq!(s.display, Display::Flex);
        assert_eq!(s.flex_direction, FlexDirection::Column);
        assert_eq!(s.gap_x, 16.0);
        assert_eq!(s.padding.top, 24.0);
        assert_eq!(s.width, Length::Px(320.0));
        assert_eq!(s.background, Some(tokens.surface.with_alpha(204)));
        assert_eq!(s.border_color, Some(tokens.accent.with_alpha(128)));
        assert_eq!(s.text_color, Some(tokens.text));
        assert_eq!(s.font_weight, FontWeight::SemiBold);
        assert_eq!(s.backdrop_blur, 16.0);
        assert_eq!(s.box_shadows.len(), 1);
    }

    #[test]
    fn composes_multi_stop_gradients_and_statechart_variants() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let mut node = NodeData::new(NodeId(1), NodeKind::Element { tag: "button".into() });
        node.attrs.insert("data-aeon-state".into(), "loading".into());
        node.hovered = true;
        node.focused = true;
        node.focus_visible = true;

        let mut s = Style::new();
        apply_for_node(
            &mut s,
            "bg-gradient-to-br from-accent via-surface to-bg hover:scale-105 focus-visible:ring-2 state-loading:opacity-70 state-loading:animate-pulse state-idle:opacity-100",
            &node,
            &tokens,
            Environment::default(),
        );
        match s.background_gradient {
            Some(Gradient::Linear { angle_deg, ref stops }) => {
                assert_eq!(angle_deg, 135.0);
                assert_eq!(stops.len(), 3);
                assert_eq!(stops[0].color, tokens.accent);
                assert_eq!(stops[1].color, tokens.surface);
                assert_eq!(stops[2].color, tokens.bg);
            }
            other => panic!("expected 3-stop linear gradient, got {other:?}"),
        }
        assert!((s.opacity - 0.7).abs() < 1e-3);
        assert_eq!(s.transform.unwrap().scale_x, 1.05);
        assert_eq!(s.animation.unwrap().kind, AnimationKind::Pulse);
        assert_eq!(s.box_shadows.len(), 1); // focus-visible:ring-2
    }
}
