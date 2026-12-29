//! Theme token projection from `aeon_core::tokens` (all 13 `AeonTheme` x 2 `AeonMode`)
//! and HTML base defaults for `aeon-native`.
//!
//! All `[data-aeon-scope]` / `[data-aeon-part]` / `[data-aeon-state]` component styling
//! flows through the shared `[data-aeon-*]` CSS cascade (`crates/aeon-native/src/css`).

use crate::style::{
    AlignItems, BoxShadow, Color, Display, FlexDirection, FontWeight, JustifyContent, Length,
    Style, ThemeTokens,
};
use crate::types::{NodeData, NodeId, NodeKind};
use aeon_core::{resolve_tokens, AeonMode, AeonTheme, Rgba, ShadowToken};

const fn color_from_rgba(c: Rgba) -> Color {
    Color::rgba(c.r, c.g, c.b, c.a)
}

const fn shadow_from_token(s: ShadowToken) -> BoxShadow {
    BoxShadow {
        offset_x: s.offset_x,
        offset_y: s.offset_y,
        blur: s.blur,
        spread: s.spread,
        color: color_from_rgba(s.color),
        inset: false,
    }
}

/// Return semantic design tokens for any of the 13 `AeonTheme` x 2 `AeonMode` palettes,
/// projected directly from [`aeon_core::tokens::resolve_tokens`] (zero duplicated hex tables).
pub fn tokens_for(theme: AeonTheme, mode: AeonMode) -> ThemeTokens {
    let r = resolve_tokens(theme, mode);
    let t = r.tokens;

    ThemeTokens {
        resolved: r,
        bg: color_from_rgba(r.bg),
        surface: color_from_rgba(r.surface),
        surface_sunken: color_from_rgba(r.surface_sunken),
        surface_raised: color_from_rgba(r.surface_raised),
        surface_overlay: color_from_rgba(r.surface_overlay),
        surface_subtle: color_from_rgba(r.surface_subtle),
        border: color_from_rgba(r.border),
        border_subtle: color_from_rgba(r.border_subtle),
        border_strong: color_from_rgba(r.border_strong),
        text: color_from_rgba(r.text),
        text_muted: color_from_rgba(r.muted),
        accent: color_from_rgba(r.accent),
        accent_fg: color_from_rgba(r.on_accent),
        success: color_from_rgba(r.success),
        warning: color_from_rgba(r.warning),
        info: color_from_rgba(r.info),
        danger: color_from_rgba(r.danger),
        on_success: color_from_rgba(r.on_success),
        on_warning: color_from_rgba(r.on_warning),
        on_info: color_from_rgba(r.on_info),
        on_danger: color_from_rgba(r.on_danger),
        focus_ring: color_from_rgba(r.focus_ring),
        backdrop: color_from_rgba(r.backdrop),
        elevation_1: shadow_from_token(r.shadow_sm),
        elevation_2: shadow_from_token(r.shadow_panel),
        elevation_3: shadow_from_token(r.shadow_modal),
        radius_sm: t.radius.sm,
        radius_md: t.radius.md,
        radius_lg: t.radius.lg,
        font_size_sm: t.typography.size_xs,
        font_size_md: t.typography.size_md,
        font_size_lg: t.typography.size_lg,
    }
}

/// Scan the scene tree starting at `root` for `data-aeon-theme` and `data-aeon-mode`.
/// Defaults to `(AeonTheme::Default, AeonMode::Dark)` when absent.
pub fn active_theme_from_nodes(nodes: &[Option<NodeData>], root: NodeId) -> (AeonTheme, AeonMode) {
    let mut theme = None;
    let mut mode = None;
    let mut stack = vec![root];

    while let Some(id) = stack.pop() {
        let Some(Some(node)) = nodes.get(id.0) else {
            continue;
        };
        if theme.is_none() {
            if let Some(t) = node.attr("data-aeon-theme") {
                theme = Some(AeonTheme::from_str_id(t));
            }
        }
        if mode.is_none() {
            if let Some(m) = node.attr("data-aeon-mode") {
                mode = Some(AeonMode::from_str_id(m));
            }
        }
        if theme.is_some() && mode.is_some() {
            break;
        }
        for &child in node.children.iter().rev() {
            stack.push(child);
        }
    }

    (
        theme.unwrap_or(AeonTheme::Default),
        mode.unwrap_or(AeonMode::Dark),
    )
}

/// Resolve a standalone node's [`Style`] through HTML defaults, the shared `[data-aeon-*]`
/// CSS cascade, inline `style`, and typed [`NodeData::typed_style`] overrides.
pub fn resolve_node_style(node: &NodeData, tokens: &ThemeTokens) -> Style {
    crate::css::resolve_standalone_node(node, tokens)
}

pub(crate) fn resolve_node_base_style(node: &NodeData, tokens: &ThemeTokens) -> Style {
    resolve_node_base_style_with_css(node, tokens, false)
}

pub(crate) fn resolve_node_base_style_with_css(
    node: &NodeData,
    tokens: &ThemeTokens,
    css_defaults: bool,
) -> Style {
    match &node.kind {
        NodeKind::Root => {
            return Style::new()
                .col()
                .w_pct(100.0)
                .h_pct(100.0)
                .bg(tokens.bg)
                .color(tokens.text)
                .font_size(tokens.font_size_md);
        }
        NodeKind::Placeholder => return Style::new().hidden(),
        NodeKind::Text { .. } => {
            return Style::new().font_size(tokens.font_size_md);
        }
        NodeKind::Element { .. } => {}
    }

    let tag = node.tag().unwrap_or("div");

    // Non-visual HTML metadata / embedded stylesheet tags are hidden in native rendering.
    if matches!(
        tag,
        "style" | "script" | "head" | "meta" | "link" | "title" | "noscript"
    ) {
        return Style::new().hidden();
    }

    if node.attrs.contains_key("hidden") || node.attr("data-aeon-hidden") == Some("true") {
        return Style::new().hidden();
    }

    let mut style = base_tag_style(tag, node, tokens);
    if css_defaults {
        style.flex_direction = FlexDirection::Row;
        if tag == "button" {
            style.min_height = Length::Auto;
            style.gap_x = 0.0;
            style.gap_y = 0.0;
            style.text_align = crate::style::TextAlign::Center;
        }
        if matches!(
            tag,
            "div"
                | "section"
                | "article"
                | "aside"
                | "main"
                | "header"
                | "footer"
                | "nav"
                | "ul"
                | "ol"
                | "li"
                | "form"
                | "fieldset"
                | "figure"
                | "figcaption"
                | "p"
                | "dl"
                | "dt"
                | "dd"
        ) {
            style.display = Display::Block;
        }
    }

    if tag == "svg" {
        let dimension = |name| {
            node.attr(name)
                .and_then(|raw| {
                    crate::css::values::length(
                        raw,
                        crate::css::values::Environment::default(),
                        style.font_size,
                    )
                })
                .unwrap_or(Length::Px(24.))
        };
        style.width = dimension("width");
        style.height = dimension("height");
        style.flex_shrink = 0.;
    }

    // Theme provider root container fills viewport.
    if node.attrs.contains_key("data-aeon-theme") {
        style.background = Some(tokens.bg);
        style.text_color = Some(tokens.text);
        style.flex_grow = 1.0;
        style.width = Length::Percent(100.0);
        style.min_height = Length::Percent(100.0);
    }

    // Interactive text-input focus border & generic disabled fallback.
    if node.focused && node.is_text_input() && !node.is_disabled() {
        style.border_color = Some(tokens.focus_ring);
        if style.border_width < 2.0 {
            style.border_width = 2.0;
        }
    }
    if node.is_disabled() {
        style.opacity = tokens.resolved.tokens.opacity.disabled;
    }

    style
}

fn base_tag_style(tag: &str, node: &NodeData, tokens: &ThemeTokens) -> Style {
    match tag {
        "h1" => Style::new()
            .row()
            .font_size(24.0)
            .weight(FontWeight::Bold)
            .color(tokens.text),
        "h2" => Style::new()
            .row()
            .font_size(20.0)
            .weight(FontWeight::SemiBold)
            .color(tokens.text),
        "h3" => Style::new()
            .row()
            .font_size(16.0)
            .weight(FontWeight::SemiBold)
            .color(tokens.text),
        "h4" | "h5" | "h6" => Style::new()
            .row()
            .font_size(tokens.font_size_md)
            .weight(FontWeight::SemiBold)
            .color(tokens.text),
        "p" => {
            let mut s = Style::new()
                .row()
                .wrap()
                .font_size(tokens.font_size_md)
                .color(tokens.text);
            s.line_height = 1.5;
            s
        }
        "span" | "label" | "small" => Style::new()
            .row()
            .items(AlignItems::Center)
            .font_size(if tag == "small" {
                tokens.font_size_sm
            } else {
                tokens.font_size_md
            }),
        "strong" | "b" => Style::new()
            .row()
            .weight(FontWeight::Bold)
            .font_size(tokens.font_size_md),
        "a" => Style::new()
            .row()
            .items(AlignItems::Center)
            .color(tokens.accent)
            .font_size(tokens.font_size_md),
        "code" => Style::new()
            .row()
            .mono()
            .font_size(tokens.font_size_sm)
            .bg(tokens.surface_raised)
            .color(tokens.text)
            .pxy(5.0, 2.0)
            .rounded(4.0),
        "pre" => Style::new()
            .col()
            .mono()
            .font_size(tokens.font_size_sm)
            .bg(tokens.surface_raised)
            .border(1.0, tokens.border)
            .color(tokens.text)
            .p(12.0)
            .rounded(tokens.radius_md)
            .scroll_y(),
        "input" => {
            let border = if node.focused {
                tokens.focus_ring
            } else if node.hovered {
                tokens.border_strong
            } else {
                tokens.border
            };
            Style::new()
                .row()
                .items(AlignItems::Center)
                .bg(tokens.surface)
                .border(1.0, border)
                .rounded(tokens.radius_sm)
                .pxy(10.0, 6.0)
                .min_h(34.0)
                .min_w(120.0)
                .color(tokens.text)
                .font_size(tokens.font_size_md)
        }
        "textarea" => {
            let border = if node.focused {
                tokens.focus_ring
            } else if node.hovered {
                tokens.border_strong
            } else {
                tokens.border
            };
            Style::new()
                .col()
                .bg(tokens.surface)
                .border(1.0, border)
                .rounded(tokens.radius_sm)
                .pxy(10.0, 8.0)
                .min_h(80.0)
                .min_w(160.0)
                .color(tokens.text)
                .font_size(tokens.font_size_md)
                .scroll_y()
        }
        "button" => {
            let hover_bg = color_from_rgba(Rgba::mix_srgb(
                tokens.resolved.surface_raised,
                tokens.resolved.text,
                90,
            ));
            let bg = if node.active {
                tokens.surface
            } else if node.hovered {
                hover_bg
            } else {
                tokens.surface_raised
            };
            let border = if node.hovered {
                tokens.border_strong
            } else {
                tokens.border
            };
            Style::new()
                .row()
                .items(AlignItems::Center)
                .justify(JustifyContent::Center)
                .gap(6.0)
                .pxy(12.0, 6.0)
                .min_h(32.0)
                .bg(bg)
                .border(1.0, border)
                .rounded(tokens.radius_md)
                .color(tokens.text)
                .font_size(tokens.font_size_md)
                .weight(FontWeight::Medium)
        }
        "hr" => Style::new().w_pct(100.0).h(1.0).bg(tokens.border),
        _ => Style::new().col(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: usize, tag: &str) -> NodeData {
        NodeData::new(
            NodeId(id),
            NodeKind::Element {
                tag: tag.to_string(),
            },
        )
    }

    #[test]
    fn all_26_theme_mode_palettes_resolve_with_contrast() {
        for &theme in AeonTheme::ALL {
            let dark = tokens_for(theme, AeonMode::Dark);
            let light = tokens_for(theme, AeonMode::Light);
            assert_ne!(
                dark.bg, light.bg,
                "dark and light bg should differ for {theme:?}"
            );
            assert_ne!(dark.text, dark.bg, "text must contrast bg for {theme:?}");
            assert_ne!(
                light.text, light.bg,
                "light text must contrast bg for {theme:?}"
            );
            assert!(dark.radius_sm > 0.0 && dark.radius_md > dark.radius_sm);
            assert!(dark.font_size_lg > dark.font_size_md && dark.font_size_md > dark.font_size_sm);
            assert_ne!(dark.accent_fg, dark.accent);
            assert_ne!(light.accent_fg, light.accent);
        }

        // Spot-check exact hex values from shared aeon_core::tokens source of truth
        let def_dark = tokens_for(AeonTheme::Default, AeonMode::Dark);
        assert_eq!(def_dark.bg, Color::hex(0x0c0e12));
        assert_eq!(def_dark.accent, Color::hex(0x5eead4));

        let hc_dark = tokens_for(AeonTheme::Emerald, AeonMode::Dark);
        assert_eq!(hc_dark.bg, Color::hex(0x050607));
        assert_eq!(hc_dark.accent, Color::hex(0x57ff97));

        let sig_light = tokens_for(AeonTheme::Signal, AeonMode::Light);
        assert_eq!(sig_light.bg, Color::hex(0xfaf6f2));
        assert_eq!(sig_light.accent, Color::hex(0xea580c));

        let dusk_dark = tokens_for(AeonTheme::Dusk, AeonMode::Dark);
        assert_eq!(dusk_dark.danger, Color::hex(0xf472b6));

        let calc_light = tokens_for(AeonTheme::Calc, AeonMode::Light);
        assert_eq!(calc_light.bg, Color::hex(0xc8ccd4));
        assert_eq!(calc_light.accent, Color::hex(0xe07a20));
        assert_eq!(calc_light.danger, Color::hex(0xd84343));
    }

    #[test]
    fn active_theme_from_nodes_scans_tree_and_falls_back() {
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));
        let mut provider = el(1, "div");
        provider
            .attrs
            .insert("data-aeon-theme".into(), "emerald".into());
        provider
            .attrs
            .insert("data-aeon-mode".into(), "light".into());
        let nodes = vec![Some(root), Some(provider)];
        assert_eq!(
            active_theme_from_nodes(&nodes, NodeId(0)),
            (AeonTheme::Emerald, AeonMode::Light)
        );

        let empty_root = vec![Some(NodeData::new(NodeId(0), NodeKind::Root))];
        assert_eq!(
            active_theme_from_nodes(&empty_root, NodeId(0)),
            (AeonTheme::Default, AeonMode::Dark)
        );
    }

    #[test]
    fn resolve_node_style_uses_shared_css_cascade_inline_and_typed_override() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);

        // Hidden tags
        for tag in ["style", "script", "head", "meta", "link"] {
            let n = el(1, tag);
            assert_eq!(resolve_node_style(&n, &tokens).display, Display::None);
        }

        // Solid/primary button + size lg + disabled (from shared controls.css)
        let mut btn = el(2, "button");
        btn.attrs.insert("data-aeon-scope".into(), "button".into());
        btn.attrs.insert("data-aeon-part".into(), "root".into());
        btn.attrs
            .insert("data-aeon-variant".into(), "solid".into());
        btn.attrs.insert("data-aeon-size".into(), "lg".into());
        let s = resolve_node_style(&btn, &tokens);
        assert_eq!(s.background, Some(tokens.accent));
        assert_eq!(s.text_color, Some(tokens.accent_fg));
        assert_eq!(s.border_width, 1.0);
        assert_eq!(s.min_height, Length::Px(40.0));

        btn.attrs.insert("disabled".into(), "".into());
        assert_eq!(
            resolve_node_style(&btn, &tokens).opacity,
            tokens.resolved.tokens.opacity.disabled
        );

        // Switch checked control (from shared controls.css)
        let mut sw = el(3, "div");
        sw.attrs.insert("data-aeon-scope".into(), "switch".into());
        sw.attrs.insert("data-aeon-part".into(), "control".into());
        sw.attrs.insert("data-aeon-state".into(), "checked".into());
        let sw_on = resolve_node_style(&sw, &tokens);
        assert_eq!(sw_on.border_color, Some(tokens.accent));
        assert_eq!(sw_on.background, Some(color_from_rgba(tokens.resolved.accent_dim)));

        // Closed dialog content is hidden (from shared overlays.css)
        let mut dlg = el(4, "div");
        dlg.attrs.insert("data-aeon-scope".into(), "dialog".into());
        dlg.attrs.insert("data-aeon-part".into(), "content".into());
        dlg.attrs.insert("data-aeon-state".into(), "closed".into());
        assert_eq!(resolve_node_style(&dlg, &tokens).display, Display::None);

        // Inline style applies, then typed_style overrides
        let mut box_node = el(5, "div");
        box_node
            .attrs
            .insert("style".into(), "width: 200px; gap: 12px;".into());
        let s_inline = resolve_node_style(&box_node, &tokens);
        assert_eq!(s_inline.width, Length::Px(200.0));
        assert_eq!(s_inline.gap_x, 12.0);

        box_node.typed_style = Some(Style::new().w(333.0).bg(tokens.danger));
        let s_typed = resolve_node_style(&box_node, &tokens);
        assert_eq!(s_typed.width, Length::Px(333.0));
        assert_eq!(s_typed.background, Some(tokens.danger));
    }

    #[test]
    fn resolve_node_style_aligns_canonical_anatomy_names_via_css() {
        let tokens = tokens_for(AeonTheme::Default, AeonMode::Dark);
        let scoped = |id: usize, tag: &str, scope: &str, part: &str| {
            let mut n = el(id, tag);
            n.attrs.insert("data-aeon-scope".into(), scope.into());
            n.attrs.insert("data-aeon-part".into(), part.into());
            n
        };

        // button: solid variant, failure state, group part
        let mut solid_btn = scoped(1, "button", "button", "root");
        solid_btn.attrs.insert("data-aeon-variant".into(), "solid".into());
        assert_eq!(resolve_node_style(&solid_btn, &tokens).background, Some(tokens.accent));
        solid_btn.attrs.insert("data-aeon-state".into(), "failure".into());
        assert_eq!(resolve_node_style(&solid_btn, &tokens).border_color, Some(tokens.danger));
        assert_eq!(resolve_node_style(&solid_btn, &tokens).text_color, Some(tokens.danger));
        let btn_group = scoped(2, "div", "button", "group");
        assert_eq!(resolve_node_style(&btn_group, &tokens).flex_direction, FlexDirection::Row);

        // metricStrip: chip
        let chip = scoped(3, "div", "metricStrip", "chip");
        assert_eq!(resolve_node_style(&chip, &tokens).background, Some(tokens.surface));

        // field: hint, message, textarea
        let hint = scoped(4, "span", "field", "hint");
        assert_eq!(resolve_node_style(&hint, &tokens).text_color, Some(tokens.text_muted));
        let msg = scoped(5, "span", "field", "message");
        assert_eq!(resolve_node_style(&msg, &tokens).text_color, Some(tokens.danger));
        let mut ta = scoped(6, "textarea", "field", "textarea");
        ta.attrs.insert("data-aeon-validation".into(), "invalid".into());
        let ta_s = resolve_node_style(&ta, &tokens);
        assert_eq!(ta_s.border_color, Some(tokens.danger));

        // listRow: label, leading, trailing
        let row_label = scoped(7, "span", "listRow", "label");
        assert_eq!(resolve_node_style(&row_label, &tokens).font_weight, FontWeight::Medium);
        let row_leading = scoped(8, "div", "listRow", "leading");
        assert_eq!(resolve_node_style(&row_leading, &tokens).flex_direction, FlexDirection::Row);

        // statusBanner: copy, body
        let banner_body = scoped(9, "p", "statusBanner", "body");
        assert_eq!(resolve_node_style(&banner_body, &tokens).text_color, Some(tokens.text_muted));
        let banner_copy = scoped(10, "div", "statusBanner", "copy");
        assert_eq!(resolve_node_style(&banner_copy, &tokens).flex_grow, 1.0);

        // panel: group, trigger, collapsed root
        let panel_group = scoped(11, "div", "panel", "group");
        assert_eq!(resolve_node_style(&panel_group, &tokens).flex_direction, FlexDirection::Row);
        let panel_trigger = scoped(12, "button", "panel", "trigger");
        assert_eq!(resolve_node_style(&panel_trigger, &tokens).background, Some(tokens.surface_raised));
        let mut panel_root = scoped(13, "section", "panel", "root");
        panel_root.attrs.insert("data-aeon-state".into(), "collapsed".into());
        assert_eq!(resolve_node_style(&panel_root, &tokens).width, Length::Px(40.0));

        // appNav: rail, section, crumb
        let rail = scoped(14, "nav", "appNav", "rail");
        assert_eq!(resolve_node_style(&rail, &tokens).flex_direction, FlexDirection::Row);
        let mut section = scoped(15, "button", "appNav", "section");
        section.attrs.insert("data-aeon-state".into(), "active".into());
        assert_eq!(resolve_node_style(&section, &tokens).text_color, Some(tokens.accent));
        let mut crumb = scoped(16, "span", "appNav", "crumb");
        crumb.attrs.insert("data-aeon-state".into(), "current".into());
        assert_eq!(resolve_node_style(&crumb, &tokens).text_color, Some(tokens.text));

        // appShell: subheader, dock, scrim, aside
        let subheader = scoped(17, "div", "appShell", "subheader");
        assert_eq!(resolve_node_style(&subheader, &tokens).background, Some(tokens.surface_sunken));
        let dock = scoped(18, "nav", "appShell", "dock");
        assert_eq!(resolve_node_style(&dock, &tokens).z_index, 55);
        let scrim = scoped(19, "div", "appShell", "scrim");
        assert_eq!(resolve_node_style(&scrim, &tokens).z_index, 45);
        let aside = scoped(20, "aside", "appShell", "aside");
        assert_eq!(resolve_node_style(&aside, &tokens).width, Length::Px(240.0));

        // select: backdrop, group
        let sel_backdrop = scoped(21, "div", "select", "backdrop");
        assert_eq!(resolve_node_style(&sel_backdrop, &tokens).z_index, 100);
        let sel_group = scoped(22, "div", "select", "group");
        assert_eq!(resolve_node_style(&sel_group, &tokens).text_color, Some(tokens.text_muted));

        // progress: custom property --aeon-progress + indeterminate
        let mut prog_range = scoped(23, "div", "progress", "range");
        prog_range.attrs.insert("style".into(), "--aeon-progress: 65%;".into());
        assert_eq!(resolve_node_style(&prog_range, &tokens).width, Length::Percent(65.0));
        prog_range.attrs.remove("style");
        prog_range.attrs.insert("data-indeterminate".into(), String::new());
        assert_eq!(resolve_node_style(&prog_range, &tokens).width, Length::Percent(40.0));

        // slider & rangeSlider & stickyBar custom property projection
        let mut sl_range = scoped(24, "div", "slider", "range");
        sl_range.attrs.insert("style".into(), "--aeon-slider-value: 35%;".into());
        assert_eq!(resolve_node_style(&sl_range, &tokens).width, Length::Percent(35.0));

        let mut rsl_range = scoped(25, "div", "rangeSlider", "range");
        rsl_range.attrs.insert("style".into(), "--aeon-range-start: 20%; --aeon-range-size: 55%;".into());
        let rsl_s = resolve_node_style(&rsl_range, &tokens);
        assert_eq!(rsl_s.inset_left, Length::Percent(20.0));
        assert_eq!(rsl_s.width, Length::Percent(55.0));

        let mut bar = scoped(26, "div", "bar", "root");
        bar.attrs.insert("data-aeon-state".into(), "floating".into());
        bar.attrs.insert("style".into(), "--aeon-sticky-offset: 48px;".into());
        let bar_s = resolve_node_style(&bar, &tokens);
        assert_eq!(bar_s.inset_top, Length::Px(48.0));
        assert_eq!(bar_s.z_index, 35);
    }
}
