//! Author stylesheet cascade for the native arena.
//!
//! Stylesheets are reparsed only when their collected text changes. Rules are indexed by
//! rightmost id/class/attribute/tag. Matching is cached across layout/scroll passes;
//! any DOM or pseudo-state change invalidates matching conservatively (including :has).
//! Container queries currently use the window dimensions; layers are flattened.
pub mod parser;
mod select;
pub mod values;

use crate::{
    style::{Style, ThemeTokens},
    theme::{resolve_node_base_style, resolve_node_base_style_with_css},
    types::{NodeData, NodeId, NodeKind},
};
use cssparser::ToCss;
use parser::{Declaration, Rule};
use select::{El, MatchTree};
use selectors::parser::Component;
use selectors::{
    context::{
        MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode,
        SelectorCaches,
    },
    matching::matches_selector,
};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
};
pub use values::{Environment, InsetEdges, ViewportInsets};

type ContainerEntry = (NodeId, Option<Arc<str>>, (f32, f32));

struct DefaultAeonSheet {
    rules: Vec<Rule>,
    keyframes: HashMap<String, Vec<parser::KeyframeBlock>>,
    buckets: HashMap<String, Vec<(usize, usize)>>,
    universal: Vec<(usize, usize)>,
}

struct RuleIndex {
    buckets: HashMap<String, Vec<(usize, usize)>>,
    universal: Vec<(usize, usize)>,
    dynamic: HashSet<(usize, usize)>,
    local_dynamic: HashSet<(usize, usize)>,
    positional: HashSet<(usize, usize)>,
    has_has_pseudo: bool,
    has_dynamic_has: bool,
    has_dynamic_sibling: bool,
}

fn index_rules(rules: &[Rule]) -> RuleIndex {
    let mut buckets: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    let mut universal = Vec::new();
    let mut dynamic = HashSet::new();
    let mut local_dynamic = HashSet::new();
    let mut positional = HashSet::new();
    let mut has_has_pseudo = false;
    let mut has_dynamic_has = false;
    let mut has_dynamic_sibling = false;
    for (r, rule) in rules.iter().enumerate() {
        for (s, selector) in rule.selectors.slice().iter().enumerate() {
            if selector
                .iter()
                .any(|c| matches!(c, Component::PseudoElement(_)))
            {
                continue;
            }
            let css = selector.to_css_string();
            let is_has = css.contains(":has(");
            if is_has {
                has_has_pseudo = true;
            }
            if [
                ":first-child",
                ":last-child",
                ":nth-",
                ":only-child",
                ":first-of-type",
                ":last-of-type",
                ":only-of-type",
            ]
            .iter()
            .any(|p| css.contains(p))
                || css.contains('+')
                || css.contains('~')
            {
                positional.insert((r, s));
            }
            if [":hover", ":active", ":focus", ":placeholder-shown"]
                .iter()
                .any(|pseudo| css.contains(pseudo))
            {
                dynamic.insert((r, s));
                if is_has {
                    has_dynamic_has = true;
                }
                if css.contains('+') || css.contains('~') {
                    has_dynamic_sibling = true;
                }
                if !css
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '>' | '+' | '~' | '(' | '\\'))
                {
                    local_dynamic.insert((r, s));
                }
            }
            let mut key = None;
            for component in selector.iter() {
                let candidate = match component {
                    Component::Root => Some("root".to_owned()),
                    Component::ID(v) => Some(format!("#{}", v.as_str())),
                    Component::Class(v) => Some(format!(".{}", v.as_str())),
                    Component::LocalName(v) => Some(format!("t:{}", v.lower_name.as_str())),
                    Component::AttributeInNoNamespaceExists { local_name, .. } => {
                        Some(format!("a:{}", local_name.as_str()))
                    }
                    Component::AttributeInNoNamespace { local_name, .. } => {
                        Some(format!("a:{}", local_name.as_str()))
                    }
                    _ => None,
                };
                if let Some(candidate) = candidate {
                    key = Some(candidate);
                    if matches!(component, Component::ID(_) | Component::Class(_)) {
                        break;
                    }
                }
            }
            if let Some(key) = key {
                buckets.entry(key).or_default().push((r, s));
            } else {
                universal.push((r, s));
            }
        }
    }
    RuleIndex {
        buckets,
        universal,
        dynamic,
        local_dynamic,
        positional,
        has_has_pseudo,
        has_dynamic_has,
        has_dynamic_sibling,
    }
}

fn resolve_keyframes(
    name: Arc<str>,
    blocks: &[parser::KeyframeBlock],
    vars: &HashMap<String, String>,
    env: Environment,
    font_size: f32,
) -> Arc<crate::style::Keyframes> {
    let mut stops: Vec<crate::style::KeyframeStop> = Vec::new();
    for block in blocks {
        let mut probe = Style {
            font_size,
            ..Style::default()
        };
        let mut set_opacity = false;
        let mut set_transform = false;
        let mut set_bg = false;
        let mut set_grad = false;
        let mut set_color = false;
        let mut set_border = false;
        let mut set_radius = false;
        let mut set_shadow = false;
        for decl in &block.declarations {
            if let Some(value) = values::variables(&decl.value, vars) {
                if values::apply(&mut probe, &decl.name, &value, env) {
                    match decl.name.as_str() {
                        "opacity" => set_opacity = true,
                        "transform" => set_transform = true,
                        "background" | "background-color" => {
                            set_bg = probe.background.is_some();
                            set_grad = probe.background_gradient.is_some();
                        }
                        "background-image" => set_grad = probe.background_gradient.is_some(),
                        "color" => set_color = true,
                        "border-color" => set_border = true,
                        "border-radius" => set_radius = true,
                        "box-shadow" => set_shadow = true,
                        _ => {}
                    }
                }
            }
        }
        for &offset in &block.offsets {
            if let Some(existing) = stops.iter_mut().find(|s| (s.offset - offset).abs() < 1e-4) {
                if set_opacity { existing.opacity = Some(probe.opacity); }
                if set_transform { existing.transform = probe.transform; }
                if set_bg { existing.background = probe.background; }
                if set_grad { existing.background_gradient = probe.background_gradient.clone(); }
                if set_color { existing.text_color = probe.text_color; }
                if set_border { existing.border_color = probe.border_color; }
                if set_radius { existing.border_radius = Some(probe.border_radius); }
                if set_shadow { existing.box_shadows = Some(probe.box_shadows.clone()); }
            } else {
                stops.push(crate::style::KeyframeStop {
                    offset,
                    opacity: set_opacity.then_some(probe.opacity),
                    transform: if set_transform { probe.transform } else { None },
                    background: if set_bg { probe.background } else { None },
                    background_gradient: if set_grad { probe.background_gradient.clone() } else { None },
                    text_color: if set_color { probe.text_color } else { None },
                    border_color: if set_border { probe.border_color } else { None },
                    border_radius: set_radius.then_some(probe.border_radius),
                    box_shadows: set_shadow.then(|| probe.box_shadows.clone()),
                });
            }
        }
    }
    stops.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    Arc::new(crate::style::Keyframes { name, stops })
}

fn aeon_default_sheet() -> &'static DefaultAeonSheet {
    static SHEET: OnceLock<DefaultAeonSheet> = OnceLock::new();
    SHEET.get_or_init(|| {
        let sheet = parser::parse(&aeon_ui::aeon_css());
        let indexed = index_rules(&sheet.rules);
        DefaultAeonSheet {
            rules: sheet.rules,
            keyframes: sheet.keyframes,
            buckets: indexed.buckets,
            universal: indexed.universal,
        }
    })
}

pub(crate) fn tokens_to_css_vars(tokens: &ThemeTokens) -> HashMap<String, String> {
    let r = &tokens.resolved;
    let t = &r.tokens;
    let mut vars = HashMap::with_capacity(96);
    let mut set = |k: &str, v: String| {
        vars.insert(k.to_owned(), v);
    };

    set("--aeon-bg", r.bg.to_css_hex());
    set("--aeon-surface", r.surface.to_css_hex());
    set("--aeon-surface-sunken", r.surface_sunken.to_css_hex());
    set("--aeon-surface-raised", r.surface_raised.to_css_hex());
    set("--aeon-surface-overlay", r.surface_overlay.to_css_hex());
    set("--aeon-surface-glass", r.surface_glass.to_css_hex());
    set("--aeon-border", r.border.to_css_hex());
    set("--aeon-border-subtle", r.border_subtle.to_css_hex());
    set("--aeon-border-strong", r.border_strong.to_css_hex());
    set("--aeon-text", r.text.to_css_hex());
    set("--aeon-muted", r.muted.to_css_hex());
    set("--aeon-accent", r.accent.to_css_hex());
    set("--aeon-accent-dim", r.accent_dim.to_css_hex());
    set("--aeon-on-accent", r.on_accent.to_css_hex());
    set("--aeon-success", r.success.to_css_hex());
    set("--aeon-success-dim", r.success_dim.to_css_hex());
    set("--aeon-on-success", r.on_success.to_css_hex());
    set("--aeon-warning", r.warning.to_css_hex());
    set("--aeon-warning-dim", r.warning_dim.to_css_hex());
    set("--aeon-on-warning", r.on_warning.to_css_hex());
    set("--aeon-info", r.info.to_css_hex());
    set("--aeon-info-dim", r.info_dim.to_css_hex());
    set("--aeon-on-info", r.on_info.to_css_hex());
    set("--aeon-danger", r.danger.to_css_hex());
    set("--aeon-danger-dim", r.danger_dim.to_css_hex());
    set("--aeon-on-danger", r.on_danger.to_css_hex());
    set("--aeon-shadow-sm", r.shadow_sm.css.to_owned());
    set("--aeon-shadow-panel", r.shadow_panel.css.to_owned());
    set("--aeon-shadow-modal", r.shadow_modal.css.to_owned());
    set("--aeon-elevation-0", "none".to_owned());
    set("--aeon-elevation-1", r.shadow_sm.css.to_owned());
    set("--aeon-elevation-2", r.shadow_panel.css.to_owned());
    set("--aeon-elevation-3", r.shadow_modal.css.to_owned());
    set("--aeon-scrollbar-track", r.scrollbar_track.to_css_hex());
    set("--aeon-scrollbar-thumb", r.scrollbar_thumb.to_css_hex());
    set("--aeon-scrollbar-thumb-hover", r.scrollbar_thumb_hover.to_css_hex());

    set("--aeon-font-display", t.typography.font_display.to_owned());
    set("--aeon-font-ui", t.typography.font_ui.to_owned());
    set("--aeon-font-mono", t.typography.font_mono.to_owned());
    set("--aeon-text-xs", format!("{}px", t.typography.size_xs));
    set("--aeon-text-sm", format!("{}px", t.typography.size_sm));
    set("--aeon-text-md", format!("{}px", t.typography.size_md));
    set("--aeon-text-lg", format!("{}px", t.typography.size_lg));
    set("--aeon-text-xl", format!("{}px", t.typography.size_xl));
    set("--aeon-text-2xl", format!("{}px", t.typography.size_2xl));
    set("--aeon-leading-tight", format!("{}", t.typography.leading_tight));
    set("--aeon-leading-normal", format!("{}", t.typography.leading_normal));
    set("--aeon-leading-relaxed", format!("{}", t.typography.leading_relaxed));
    set("--aeon-weight-regular", format!("{}", t.typography.weight_regular));
    set("--aeon-weight-medium", format!("{}", t.typography.weight_medium));
    set("--aeon-weight-semibold", format!("{}", t.typography.weight_semibold));
    set("--aeon-weight-bold", format!("{}", t.typography.weight_bold));
    set("--aeon-tracking-tight", t.typography.tracking_tight.to_owned());
    set("--aeon-tracking-normal", t.typography.tracking_normal.to_owned());
    set("--aeon-tracking-wide", t.typography.tracking_wide.to_owned());

    set("--aeon-radius-none", format!("{}px", t.radius.none));
    set("--aeon-radius-xs", format!("{}px", t.radius.xs));
    set("--aeon-radius-sm", format!("{}px", t.radius.sm));
    set("--aeon-radius-md", format!("{}px", t.radius.md));
    set("--aeon-radius-lg", format!("{}px", t.radius.lg));
    set("--aeon-radius-xl", format!("{}px", t.radius.xl));
    set("--aeon-radius-full", format!("{}px", t.radius.full));

    set("--aeon-border-width-thin", format!("{}px", t.border.width_thin));
    set("--aeon-border-width", format!("{}px", t.border.width_default));
    set("--aeon-border-width-thick", format!("{}px", t.border.width_thick));
    set("--aeon-border-opacity-subtle", format!("{}", t.border.opacity_subtle));
    set("--aeon-border-opacity", format!("{}", t.border.opacity_default));
    set("--aeon-border-opacity-strong", format!("{}", t.border.opacity_strong));
    set("--aeon-opacity-disabled", format!("{}", t.opacity.disabled));
    set("--aeon-opacity-muted", format!("{}", t.opacity.muted));
    set("--aeon-opacity-subtle", format!("{}", t.opacity.subtle));
    set("--aeon-opacity-hover", format!("{}", t.opacity.hover));
    set("--aeon-opacity-scrim", format!("{}", t.opacity.scrim));

    set("--aeon-space-0", format!("{}px", t.spacing.space_0));
    set("--aeon-space-1", format!("{}px", t.spacing.space_1));
    set("--aeon-space-2", format!("{}px", t.spacing.space_2));
    set("--aeon-space-3", format!("{}px", t.spacing.space_3));
    set("--aeon-space-4", format!("{}px", t.spacing.space_4));
    set("--aeon-space-5", format!("{}px", t.spacing.space_5));
    set("--aeon-space-6", format!("{}px", t.spacing.space_6));
    set("--aeon-space-8", format!("{}px", t.spacing.space_8));
    set("--aeon-space-10", format!("{}px", t.spacing.space_10));
    set("--aeon-space-12", format!("{}px", t.spacing.space_12));
    set("--aeon-space-control-x-sm", format!("{}px", t.spacing.control_x_sm));
    set("--aeon-space-control-y-sm", format!("{}px", t.spacing.control_y_sm));
    set("--aeon-space-control-x", format!("{}px", t.spacing.control_x));
    set("--aeon-space-control-y", format!("{}px", t.spacing.control_y));
    set("--aeon-control-min-h-xs", format!("{}px", t.spacing.control_min_h_xs));
    set("--aeon-control-min-h-sm", format!("{}px", t.spacing.control_min_h_sm));
    set("--aeon-control-min-h-md", format!("{}px", t.spacing.control_min_h_md));
    set("--aeon-control-min-h-lg", format!("{}px", t.spacing.control_min_h_lg));
    set("--aeon-space-inset-x-sm", format!("{}px", t.spacing.inset_x_sm));
    set("--aeon-space-inset-y-sm", format!("{}px", t.spacing.inset_y_sm));
    set("--aeon-space-inset-x", format!("{}px", t.spacing.inset_x));
    set("--aeon-space-inset-y", format!("{}px", t.spacing.inset_y));
    set("--aeon-space-pad-sm", format!("{}px", t.spacing.pad_sm));
    set("--aeon-space-pad-md", format!("{}px", t.spacing.pad_md));
    set("--aeon-space-pad-lg", format!("{}px", t.spacing.pad_lg));
    set("--aeon-space-pad-xl", format!("{}px", t.spacing.pad_xl));
    set("--aeon-space-gap-sm", format!("{}px", t.spacing.gap_sm));
    set("--aeon-space-gap", format!("{}px", t.spacing.gap));
    set("--aeon-space-gap-lg", format!("{}px", t.spacing.gap_lg));

    set("--aeon-z-base", t.z_index.base.to_string());
    set("--aeon-z-raised", t.z_index.raised.to_string());
    set("--aeon-z-sticky", t.z_index.sticky.to_string());
    set("--aeon-z-scrim", t.z_index.scrim.to_string());
    set("--aeon-z-header", t.z_index.header.to_string());
    set("--aeon-z-dock", t.z_index.dock.to_string());
    set("--aeon-z-overlay", t.z_index.overlay.to_string());
    set("--aeon-z-popover", t.z_index.popover.to_string());
    set("--aeon-z-modal", t.z_index.modal.to_string());
    set("--aeon-z-tooltip", t.z_index.tooltip.to_string());
    set("--aeon-z-toast", t.z_index.toast.to_string());

    set("--aeon-shell-header-height", format!("{}px", t.regions.shell_header_height));
    set("--aeon-shell-subheader-height", format!("{}px", t.regions.shell_subheader_height));
    set("--aeon-shell-footer-height", format!("{}px", t.regions.shell_footer_height));
    set("--aeon-shell-dock-height", format!("{}px", t.regions.shell_dock_height));
    set("--aeon-shell-aside-width", format!("{}px", t.regions.shell_aside_width));
    set("--aeon-shell-aside-rail-width", format!("{}px", t.regions.shell_aside_rail_width));
    set("--aeon-shell-content-max-width", format!("{}px", t.regions.shell_content_max_width));
    set("--aeon-panel-collapsed-size", format!("{}px", t.regions.panel_collapsed_size));
    set("--aeon-scrollbar-size", format!("{}px", t.regions.scrollbar_size));

    vars
}

struct CachedStyle {
    input: Style,
    typed: Option<Style>,
    inline: Option<String>,
    tw: Option<String>,
    tw_state: u8,
    aeon_state: Option<String>,
    aeon_part: Option<String>,
    reduced_motion: bool,
    matched: Vec<(usize, u32)>,
    inherited: Arc<HashMap<String, String>>,
    style: Rc<Style>,
    variables: Arc<HashMap<String, String>>,
}

/// Controls whether `aeon-native` automatically prepends the built-in Aeon UI stylesheet
/// before author `<style>` rules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum DefaultStylesheet {
    /// Prepend the built-in Aeon stylesheet whenever the tree contains `data-aeon-scope`
    /// or `data-aeon-theme` attributes, unless an author `<style>` explicitly opts out via
    /// `data-aeon-default-styles="included"` or `data-aeon-default-styles="none"`.
    #[default]
    Auto,
    /// Always prepend the built-in Aeon stylesheet before author rules.
    Include,
    /// Never prepend the built-in Aeon stylesheet; apply only author `<style>` rules.
    None,
}

#[derive(Default)]
pub struct Stylesheets {
    root_variables: Arc<HashMap<String, String>>,
    computed: HashMap<NodeId, CachedStyle>,
    resolved: HashMap<NodeId, Rc<Style>>,
    last_changed_styles: HashSet<NodeId>,
    environment: Option<(Environment, ThemeTokens)>,
    source: String,
    style_source_hash: u64,
    default_stylesheet: DefaultStylesheet,
    use_default_aeon: bool,
    rules: Vec<Rule>,
    keyframes: HashMap<String, Vec<parser::KeyframeBlock>>,
    buckets: HashMap<String, Vec<(usize, usize)>>,
    universal: Vec<(usize, usize)>,
    dynamic: HashSet<(usize, usize)>,
    local_dynamic: HashSet<(usize, usize)>,
    positional: HashSet<(usize, usize)>,
    has_has_pseudo: bool,
    has_dynamic_has: bool,
    has_dynamic_sibling: bool,
    has_container_queries: bool,
    container_sizes: HashMap<NodeId, (f32, f32)>,
    container_sizes_dirty: bool,
    node_struct_hashes: Vec<u64>,
    node_children_hashes: Vec<u64>,
    node_state_hashes: Vec<u64>,
    matches: HashMap<NodeId, Vec<(usize, u32)>>,
    dynamic_candidates: HashMap<NodeId, Vec<(usize, usize)>>,
    static_rules: HashMap<NodeId, Vec<(usize, u32)>>,
    has_non_local_dyn: HashSet<NodeId>,
    has_positional_cand: HashSet<NodeId>,
    pub parse_errors: usize,
    pub parse_count: usize,
    pub match_count: usize,
}
impl Stylesheets {
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }
    pub fn default_stylesheet(&self) -> DefaultStylesheet {
        self.default_stylesheet
    }
    pub fn set_default_stylesheet(&mut self, mode: DefaultStylesheet) {
        self.default_stylesheet = mode;
    }
    pub fn has_container_queries(&self) -> bool {
        self.has_container_queries
    }
    /// Update measured `(width, height)` for active `container-type` nodes.
    /// Returns `true` if any container size changed and requires a convergence pass.
    pub fn set_container_sizes(&mut self, sizes: HashMap<NodeId, (f32, f32)>) -> bool {
        let changed = sizes.len() != self.container_sizes.len()
            || sizes.iter().any(|(id, &(w, h))| {
                self.container_sizes
                    .get(id)
                    .is_none_or(|&(ow, oh)| (w - ow).abs() > 0.5 || (h - oh).abs() > 0.5)
            });
        if changed {
            self.container_sizes = sizes;
            self.container_sizes_dirty = true;
            self.computed.clear();
        }
        changed
    }
    fn update(&mut self, nodes: &[Option<NodeData>], root: NodeId) -> bool {
        fn hash_styles(
            nodes: &[Option<NodeData>],
            id: NodeId,
            in_style: bool,
            hasher: &mut std::collections::hash_map::DefaultHasher,
            has_aeon: &mut bool,
            author_declares_default_styles: &mut bool,
        ) {
            let Some(Some(n)) = nodes.get(id.0) else {
                return;
            };
            if !*has_aeon
                && (n.attrs.contains_key("data-aeon-scope")
                    || n.attrs.contains_key("data-aeon-theme"))
            {
                *has_aeon = true;
            }
            let is_style = n.tag() == Some("style");
            if is_style
                && matches!(
                    n.attr("data-aeon-default-styles"),
                    Some("included" | "none")
                )
            {
                *author_declares_default_styles = true;
            }
            let inside = in_style || is_style;
            if inside {
                if let NodeKind::Text { content } = &n.kind {
                    content.hash(hasher);
                }
            }
            for c in &n.children {
                hash_styles(nodes, *c, inside, hasher, has_aeon, author_declares_default_styles);
            }
            if is_style {
                0xffu8.hash(hasher);
            }
        }
        fn collect(
            nodes: &[Option<NodeData>],
            id: NodeId,
            in_style: bool,
            out: &mut String,
        ) {
            let Some(Some(n)) = nodes.get(id.0) else {
                return;
            };
            let is_style = n.tag() == Some("style");
            let inside = in_style || is_style;
            if inside {
                if let NodeKind::Text { content } = &n.kind {
                    out.push_str(content);
                }
            }
            for c in &n.children {
                collect(nodes, *c, inside, out);
            }
            if is_style {
                out.push('\n');
            }
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let mut has_aeon = false;
        let mut author_declares_default_styles = false;
        hash_styles(
            nodes,
            root,
            false,
            &mut hasher,
            &mut has_aeon,
            &mut author_declares_default_styles,
        );
        let use_default_aeon = match self.default_stylesheet {
            DefaultStylesheet::Auto => has_aeon && !author_declares_default_styles,
            DefaultStylesheet::Include => true,
            DefaultStylesheet::None => false,
        };
        let style_hash = hasher.finish();
        if self.parse_count > 0
            && style_hash == self.style_source_hash
            && use_default_aeon == self.use_default_aeon
        {
            return false;
        }
        let mut source = String::new();
        collect(nodes, root, false, &mut source);
        if self.parse_count > 0
            && source == self.source
            && use_default_aeon == self.use_default_aeon
        {
            self.style_source_hash = style_hash;
            return false;
        }
        let author_sheet = if source.is_empty() {
            parser::Sheet::default()
        } else {
            parser::parse(&source)
        };
        self.source = source;
        self.style_source_hash = style_hash;
        self.use_default_aeon = use_default_aeon;
        self.rules = if use_default_aeon {
            let base = aeon_default_sheet();
            let mut combined = Vec::with_capacity(base.rules.len() + author_sheet.rules.len());
            combined.extend(base.rules.iter().cloned());
            combined.extend(author_sheet.rules);
            combined
        } else {
            author_sheet.rules
        };
        self.keyframes = if use_default_aeon {
            let mut kf = aeon_default_sheet().keyframes.clone();
            kf.extend(author_sheet.keyframes);
            kf
        } else {
            author_sheet.keyframes
        };
        self.parse_errors = author_sheet.errors;
        self.parse_count += 1;
        self.computed.clear();
        self.resolved.clear();
        self.matches.clear();
        self.dynamic_candidates.clear();
        self.static_rules.clear();
        self.has_non_local_dyn.clear();
        self.has_positional_cand.clear();
        self.node_struct_hashes.clear();
        self.node_children_hashes.clear();
        self.node_state_hashes.clear();
        let indexed = index_rules(&self.rules);
        self.buckets = indexed.buckets;
        self.universal = indexed.universal;
        self.dynamic = indexed.dynamic;
        self.local_dynamic = indexed.local_dynamic;
        self.positional = indexed.positional;
        self.has_has_pseudo = indexed.has_has_pseudo;
        self.has_dynamic_has = indexed.has_dynamic_has;
        self.has_dynamic_sibling = indexed.has_dynamic_sibling;
        self.has_container_queries = self
            .rules
            .iter()
            .any(|r| r.conditions.iter().any(|(n, _)| n == "container"));
        self.container_sizes.clear();
        self.container_sizes_dirty = false;
        true
    }

    fn invalidate_subtree(&mut self, nodes: &[Option<NodeData>], id: NodeId, dirty: &mut HashSet<NodeId>) {
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            self.matches.remove(&cur);
            self.static_rules.remove(&cur);
            self.dynamic_candidates.remove(&cur);
            self.has_non_local_dyn.remove(&cur);
            self.has_positional_cand.remove(&cur);
            dirty.insert(cur);
            if let Some(Some(n)) = nodes.get(cur.0) {
                stack.extend_from_slice(&n.children);
            }
        }
    }

    fn invalidate_non_local_dyn_descendants(&mut self, nodes: &[Option<NodeData>], id: NodeId, dirty: &mut HashSet<NodeId>) {
        let mut stack = Vec::new();
        if let Some(Some(n)) = nodes.get(id.0) {
            stack.extend_from_slice(&n.children);
        }
        while let Some(cur) = stack.pop() {
            if self.has_non_local_dyn.contains(&cur) {
                self.matches.remove(&cur);
                dirty.insert(cur);
            }
            if let Some(Some(n)) = nodes.get(cur.0) {
                stack.extend_from_slice(&n.children);
            }
        }
    }

    pub fn resolve(
        &mut self,
        nodes: &[Option<NodeData>],
        root: NodeId,
        tokens: &ThemeTokens,
        env: Environment,
    ) -> HashMap<NodeId, Style> {
        let (resolved, _, _) = self.resolve_incremental(nodes, root, tokens, env);
        resolved.iter().map(|(&id, s)| (id, (**s).clone())).collect()
    }

    /// Incrementally resolve styles into internal `Arc<Style>` cache, returning:
    /// `(resolved_map, changed_node_ids, full_rebuild)`.
    pub(crate) fn resolve_incremental(
        &mut self,
        nodes: &[Option<NodeData>],
        root: NodeId,
        tokens: &ThemeTokens,
        env: Environment,
    ) -> (&HashMap<NodeId, Rc<Style>>, &HashSet<NodeId>, bool) {
        self.last_changed_styles.clear();
        let sheet_changed = self.update(nodes, root);
        let env_changed = self.environment != Some((env, *tokens));
        let container_dirty = self.container_sizes_dirty;
        self.container_sizes_dirty = false;
        if env_changed {
            self.environment = Some((env, *tokens));
            self.root_variables = Arc::new(tokens_to_css_vars(tokens));
        }
        if env_changed || container_dirty {
            self.computed.clear();
            self.resolved.clear();
        }
        let hashes_empty = self.node_struct_hashes.is_empty();
        let full_rebuild = sheet_changed || env_changed || container_dirty || hashes_empty;
        let skip_match_diff = sheet_changed || hashes_empty;
        let tree = MatchTree::new(nodes);

        let len = nodes.len();
        let prev_len = self.node_struct_hashes.len();
        let mut dirty_nodes: HashSet<NodeId> = HashSet::new();
        let mut changed_struct: Vec<NodeId> = Vec::new();
        let mut changed_children: Vec<NodeId> = Vec::new();
        let mut changed_state: Vec<NodeId> = Vec::new();

        if self.node_struct_hashes.len() < len {
            self.node_struct_hashes.resize(len, 0);
            self.node_children_hashes.resize(len, 0);
            self.node_state_hashes.resize(len, 0);
        }
        for i in len..prev_len {
            if self.node_struct_hashes[i] != 0 {
                let id = NodeId(i);
                self.computed.remove(&id);
                self.resolved.remove(&id);
                self.matches.remove(&id);
                self.static_rules.remove(&id);
                self.dynamic_candidates.remove(&id);
                self.has_non_local_dyn.remove(&id);
                self.has_positional_cand.remove(&id);
            }
        }
        self.node_struct_hashes.truncate(len);
        self.node_children_hashes.truncate(len);
        self.node_state_hashes.truncate(len);

        for (i, slot) in nodes.iter().enumerate() {
            let id = NodeId(i);
            let Some(n) = slot else {
                if self.node_struct_hashes[i] != 0 {
                    self.node_struct_hashes[i] = 0;
                    self.node_children_hashes[i] = 0;
                    self.node_state_hashes[i] = 0;
                    self.computed.remove(&id);
                    self.resolved.remove(&id);
                    self.matches.remove(&id);
                    self.static_rules.remove(&id);
                    self.dynamic_candidates.remove(&id);
                    self.has_non_local_dyn.remove(&id);
                    self.has_positional_cand.remove(&id);
                }
                continue;
            };

            let mut sh = std::collections::hash_map::DefaultHasher::new();
            1u8.hash(&mut sh);
            n.tag().hash(&mut sh);
            n.parent.hash(&mut sh);
            if let NodeKind::Text { content } = &n.kind {
                content.is_empty().hash(&mut sh);
            }
            let mut attr_acc = 0u64;
            for (k, v) in &n.attrs {
                let mut ah = std::collections::hash_map::DefaultHasher::new();
                k.hash(&mut ah);
                0xffu8.hash(&mut ah);
                v.hash(&mut ah);
                attr_acc = attr_acc.wrapping_add(ah.finish());
            }
            attr_acc.hash(&mut sh);
            let struct_hash = sh.finish().max(1);

            let mut ch = std::collections::hash_map::DefaultHasher::new();
            n.children.hash(&mut ch);
            let children_hash = ch.finish();

            let mut sth = std::collections::hash_map::DefaultHasher::new();
            tree.meta[i].state.hash(&mut sth);
            n.input_value.hash(&mut sth);
            if n.attrs.contains_key("data-aeon-tw") {
                crate::tw::VariantContext::state_bits(n).hash(&mut sth);
            }
            let state_hash = sth.finish();

            if !skip_match_diff {
                if struct_hash != self.node_struct_hashes[i] {
                    changed_struct.push(id);
                } else if children_hash != self.node_children_hashes[i] {
                    changed_children.push(id);
                }
                if state_hash != self.node_state_hashes[i] {
                    changed_state.push(id);
                }
                if !full_rebuild && self.computed.get(&id).is_none_or(|c| c.typed != n.typed_style) {
                    dirty_nodes.insert(id);
                }
            }

            self.node_struct_hashes[i] = struct_hash;
            self.node_children_hashes[i] = children_hash;
            self.node_state_hashes[i] = state_hash;
        }

        if !skip_match_diff {
            if !changed_struct.is_empty() || !changed_children.is_empty() {
                if self.has_has_pseudo {
                    self.matches.clear();
                    self.static_rules.clear();
                    self.dynamic_candidates.clear();
                    self.has_non_local_dyn.clear();
                    self.has_positional_cand.clear();
                    if !full_rebuild {
                        for (i, slot) in nodes.iter().enumerate() {
                            if slot.is_some() {
                                dirty_nodes.insert(NodeId(i));
                            }
                        }
                    }
                } else {
                    for id in changed_struct {
                        self.invalidate_subtree(nodes, id, &mut dirty_nodes);
                    }
                    for parent_id in changed_children {
                        self.matches.remove(&parent_id);
                        self.static_rules.remove(&parent_id);
                        self.dynamic_candidates.remove(&parent_id);
                        self.has_non_local_dyn.remove(&parent_id);
                        self.has_positional_cand.remove(&parent_id);
                        dirty_nodes.insert(parent_id);
                        if let Some(Some(p)) = nodes.get(parent_id.0) {
                            for &child in &p.children {
                                if self.has_positional_cand.contains(&child)
                                    || !self.computed.contains_key(&child)
                                {
                                    self.invalidate_subtree(nodes, child, &mut dirty_nodes);
                                }
                            }
                        }
                    }
                }
            }

            if !changed_state.is_empty() {
                if self.has_dynamic_has {
                    let dyn_ids: Vec<NodeId> = self
                        .dynamic_candidates
                        .iter()
                        .filter_map(|(&id, v)| (!v.is_empty()).then_some(id))
                        .collect();
                    for id in dyn_ids {
                        self.matches.remove(&id);
                        dirty_nodes.insert(id);
                    }
                    for id in changed_state {
                        dirty_nodes.insert(id);
                    }
                } else {
                    let has_non_local = self.dynamic.len() > self.local_dynamic.len();
                    for id in changed_state {
                        dirty_nodes.insert(id);
                        if self
                            .dynamic_candidates
                            .get(&id)
                            .is_none_or(|v| !v.is_empty())
                        {
                            self.matches.remove(&id);
                        }
                        if has_non_local {
                            self.invalidate_non_local_dyn_descendants(nodes, id, &mut dirty_nodes);
                        }
                        if self.has_dynamic_sibling {
                            if let Some(Some(n)) = nodes.get(id.0) {
                                if let Some(parent_id) = n.parent {
                                    if let Some(Some(parent)) = nodes.get(parent_id.0) {
                                        if let Some(pos) = parent.children.iter().position(|&c| c == id) {
                                            for &sib in &parent.children[pos + 1..] {
                                                if self.has_non_local_dyn.contains(&sib) {
                                                    self.matches.remove(&sib);
                                                    dirty_nodes.insert(sib);
                                                }
                                                self.invalidate_non_local_dyn_descendants(nodes, sib, &mut dirty_nodes);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if !full_rebuild && dirty_nodes.is_empty() {
            return (&self.resolved, &self.last_changed_styles, false);
        }

        let mut dirty_ancestors: HashSet<NodeId> = HashSet::new();
        if !full_rebuild {
            for &id in &dirty_nodes {
                let mut cur = nodes.get(id.0).and_then(Option::as_ref).and_then(|n| n.parent);
                while let Some(anc) = cur {
                    if !dirty_ancestors.insert(anc) {
                        break;
                    }
                    cur = nodes.get(anc.0).and_then(Option::as_ref).and_then(|n| n.parent);
                }
            }
        }

        let root_variables = Arc::clone(&self.root_variables);
        let mut containers: Vec<ContainerEntry> = Vec::new();
        self.walk(
            &tree,
            root,
            None,
            &root_variables,
            tokens,
            env,
            full_rebuild,
            false,
            &dirty_nodes,
            &dirty_ancestors,
            &mut containers,
        );
        (&self.resolved, &self.last_changed_styles, full_rebuild)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        tree: &MatchTree<'_>,
        id: NodeId,
        parent: Option<&Style>,
        inherited: &Arc<HashMap<String, String>>,
        tokens: &ThemeTokens,
        env: Environment,
        full_rebuild: bool,
        parent_changed: bool,
        dirty_nodes: &HashSet<NodeId>,
        dirty_ancestors: &HashSet<NodeId>,
        containers: &mut Vec<ContainerEntry>,
    ) {
        let Some(node) = tree.node(id.0) else {
            return;
        };
        // Fast skip: if this node is clean and parent did not change, reuse its cached style
        // and only descend into children that lie on a path to a dirty node.
        if !full_rebuild && !parent_changed && !dirty_nodes.contains(&id) {
            if !dirty_ancestors.contains(&id) {
                return;
            }
            if let Some(cached) = self.computed.get(&id) {
                let style = Rc::clone(&cached.style);
                let vars = Arc::clone(&cached.variables);
                let pushed = style.container_type != crate::style::ContainerType::Normal;
                if pushed {
                    let sz = self.container_sizes.get(&id).copied().unwrap_or((env.width, env.height));
                    containers.push((id, style.container_name.clone(), sz));
                }
                for &child in &node.children {
                    if dirty_nodes.contains(&child) || dirty_ancestors.contains(&child) {
                        self.walk(
                            tree,
                            child,
                            Some(&style),
                            &vars,
                            tokens,
                            env,
                            false,
                            false,
                            dirty_nodes,
                            dirty_ancestors,
                            containers,
                        );
                    }
                }
                if pushed {
                    containers.pop();
                }
                return;
            }
        }

        let mut style = resolve_node_base_style_with_css(
            node,
            tokens,
            !self.rules.is_empty() || node.attr("style").is_some(),
        );
        // CSS `normal` stretches grid tracks; the typed flex default is Start.
        // Start shrinks an implicit auth grid column to the form's own width.
        if !self.rules.is_empty() && style.justify_content == crate::style::JustifyContent::Start {
            style.justify_content = crate::style::JustifyContent::Stretch;
        }
        if let Some(p) = parent {
            if matches!(node.kind, NodeKind::Text { .. }) || node.tag().is_some() {
                style.text_color = p.text_color;
                style.pointer_events_none = p.pointer_events_none;
                style.user_select = p.user_select;
                style.font_size = p.font_size;
                style.font_weight = p.font_weight;
                style.line_height = p.line_height;
                style.monospace = p.monospace;
                style.font_family = p.font_family.clone();
                style.italic = p.italic;
                style.all_small_caps = p.all_small_caps;
                style.tabular_nums = p.tabular_nums;
                style.letter_spacing = p.letter_spacing;
                style.text_transform = p.text_transform;
                style.text_align = p.text_align;
                style.text_underline = p.text_underline;
                style.text_strikethrough = p.text_strikethrough;
                style.white_space_nowrap = p.white_space_nowrap;
                style.overflow_wrap_anywhere = p.overflow_wrap_anywhere;
                style.overflow_wrap_break_word = p.overflow_wrap_break_word;
                style.word_break_all = p.word_break_all;
                style.line_height_px = p.line_height_px;
                // Explicit tag/scope typography remains below author declarations.
                let base = resolve_node_base_style(node, tokens);
                let default = Style::default();
                if base.font_size != tokens.font_size_md && base.font_size != default.font_size {
                    style.font_size = base.font_size;
                }
                if base.font_weight != default.font_weight {
                    style.font_weight = base.font_weight;
                }
                if base.text_color.is_some() {
                    style.text_color = base.text_color;
                }
            }
        }
        if !self.matches.contains_key(&id) && tree.meta[id.0].is_el {
            let initial = !self.dynamic_candidates.contains_key(&id);
            let candidates = if initial {
                let mut cands = self.universal.clone();
                let mut keys = vec![format!("t:{}", node.tag().unwrap_or("html"))];
                if matches!(node.kind, NodeKind::Root) {
                    keys.push("root".to_owned());
                }
                if let Some(v) = node.attr("id") {
                    keys.push(format!("#{v}"));
                }
                if let Some(v) = node.attr("class") {
                    keys.extend(v.split_ascii_whitespace().map(|v| format!(".{v}")));
                }
                keys.extend(node.attrs.keys().map(|v| format!("a:{v}")));
                for key in keys {
                    if let Some(bucket) = self.buckets.get(&key) {
                        cands.extend_from_slice(bucket);
                    }
                }
                cands
            } else {
                self.dynamic_candidates[&id].clone()
            };
            let mut seen = HashSet::new();
            let mut matched: HashMap<usize, u32> = self
                .static_rules
                .get(&id)
                .map(|v| v.iter().copied().collect())
                .unwrap_or_default();
            let mut static_rules_map: HashMap<usize, u32> = HashMap::new();
            let mut dynamic_candidates = Vec::new();
            let mut has_non_local = false;
            let mut has_pos = false;
            let mut caches = SelectorCaches::default();
            let mut context = MatchingContext::new(
                MatchingMode::Normal,
                None,
                &mut caches,
                QuirksMode::NoQuirks,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            for (r, s) in candidates {
                if !seen.insert((r, s)) {
                    continue;
                }
                let selector = &self.rules[r].selectors.slice()[s];
                let dynamic = self.dynamic.contains(&(r, s));
                if initial {
                    if dynamic {
                        dynamic_candidates.push((r, s));
                        if !self.local_dynamic.contains(&(r, s)) {
                            has_non_local = true;
                        }
                    }
                    if self.positional.contains(&(r, s)) {
                        has_pos = true;
                    }
                }
                self.match_count += 1;
                let matched_selector =
                    matches_selector(selector, 0, None, &El { tree, idx: id.0 }, &mut context);
                if matched_selector {
                    let specificity = selector.specificity();
                    if initial && !dynamic {
                        static_rules_map
                            .entry(r)
                            .and_modify(|v: &mut u32| *v = (*v).max(specificity))
                            .or_insert(specificity);
                    }
                    matched
                        .entry(r)
                        .and_modify(|v| *v = (*v).max(specificity))
                        .or_insert(specificity);
                }
            }
            if initial {
                let mut sr: Vec<(usize, u32)> = static_rules_map.into_iter().collect();
                sr.sort_unstable();
                self.static_rules.insert(id, sr);
                self.dynamic_candidates.insert(id, dynamic_candidates);
                if has_non_local {
                    self.has_non_local_dyn.insert(id);
                }
                if has_pos {
                    self.has_positional_cand.insert(id);
                }
            }
            let mut matched: Vec<_> = matched.into_iter().collect();
            matched.sort_unstable();
            self.matches.insert(id, matched);
        }
        let matched_key = self.matches.get(&id).cloned().unwrap_or_default();
        let tw_attr = node.attr("data-aeon-tw");
        let tw_state = if tw_attr.is_some() {
            crate::tw::VariantContext::state_bits(node)
        } else {
            0
        };
        let aeon_state = if tw_attr.is_some() {
            node.attr("data-aeon-state")
        } else {
            None
        };
        let aeon_part = if tw_attr.is_some() {
            node.attr("data-aeon-part")
        } else {
            None
        };
        if let Some(cached) = self.computed.get(&id).filter(|cached| {
            cached.input == style
                && cached.typed == node.typed_style
                && cached.inline.as_deref() == node.attr("style")
                && cached.tw.as_deref() == tw_attr
                && cached.tw_state == tw_state
                && cached.aeon_state.as_deref() == aeon_state
                && cached.aeon_part.as_deref() == aeon_part
                && cached.reduced_motion == env.reduced_motion
                && cached.matched == matched_key
                && Arc::ptr_eq(&cached.inherited, inherited)
        }) {
            let style = Rc::clone(&cached.style);
            let vars = Arc::clone(&cached.variables);
            self.resolved.entry(id).or_insert_with(|| Rc::clone(&style));
            let pushed = style.container_type != crate::style::ContainerType::Normal;
            if pushed {
                let sz = self.container_sizes.get(&id).copied().unwrap_or((env.width, env.height));
                containers.push((id, style.container_name.clone(), sz));
            }
            for &child in &node.children {
                if full_rebuild || dirty_nodes.contains(&child) || dirty_ancestors.contains(&child) {
                    self.walk(
                        tree,
                        child,
                        Some(&style),
                        &vars,
                        tokens,
                        env,
                        full_rebuild,
                        false,
                        dirty_nodes,
                        dirty_ancestors,
                        containers,
                    );
                }
            }
            if pushed {
                containers.pop();
            }
            return;
        }
        let input_style = style.clone();
        let mut declarations: Vec<(bool, u32, usize, usize, Declaration)> = vec![];
        if let Some(matched) = self.matches.get(&id) {
            for &(r, specificity) in matched {
                let rule = &self.rules[r];
                if !rule.conditions.iter().all(|(n, v)| {
                    if n == "container" {
                        let (req_name, query) = values::split_container_query(v);
                        let matched_container = containers.iter().rev().find(|(_, cname, _)| {
                            req_name.is_none_or(|rn| cname.as_deref() == Some(rn))
                        });
                        match matched_container {
                            Some(&(_, _, (cw, ch))) => values::condition(
                                n,
                                query,
                                Environment {
                                    width: cw,
                                    height: ch,
                                    ..env
                                },
                            ),
                            None => req_name.is_none() && values::condition(n, query, env),
                        }
                    } else {
                        values::condition(n, v, env)
                    }
                }) {
                    continue;
                }
                for (d, decl) in rule.declarations.iter().enumerate() {
                    declarations.push((decl.important, specificity, r, d, decl.clone()));
                }
            }
        }
        for (d, decl) in parser::declarations(node.attr("style").unwrap_or(""))
            .into_iter()
            .enumerate()
        {
            declarations.push((decl.important, u32::MAX, usize::MAX, d, decl));
        }
        declarations
            .sort_by_key(|(important, specificity, r, d, _)| (*important, *specificity, *r, *d));
        let mut vars = Arc::clone(inherited);
        if declarations
            .iter()
            .any(|(_, _, _, _, d)| d.name.starts_with("--"))
        {
            let vars = Arc::make_mut(&mut vars);
            for (_, _, _, _, decl) in &declarations {
                if decl.name.starts_with("--") {
                    vars.insert(decl.name.clone(), decl.value.clone());
                }
            }
            // Freeze inherited custom properties where they were declared.
            let local = vars.clone();
            for (_, _, _, _, decl) in &declarations {
                if decl.name.starts_with("--") {
                    if let Some(value) = values::variables(&decl.value, &local) {
                        vars.insert(decl.name.clone(), value);
                    } else {
                        vars.remove(&decl.name);
                    }
                }
            }
        }
        // A visual state change can rerun this node's cascade without changing
        // its custom properties. Preserve their identity so descendants stay cached.
        let mut vars_changed = true;
        if let Some(cached) = self.computed.get(&id) {
            if *cached.variables == *vars {
                vars = Arc::clone(&cached.variables);
                vars_changed = false;
            }
        }
        // Font-relative lengths use the final cascaded font size, irrespective of
        // declaration order. Relative font sizes themselves use the parent's font,
        // not the previous losing font-size declaration on this element.
        let inherited_font = parent.map_or(style.font_size, |p| p.font_size);
        for (_, _, _, _, decl) in &declarations {
            if decl.name == "font-size" {
                if let Some(value) = values::variables(&decl.value, &vars) {
                    let mut font_style = Style {
                        font_size: inherited_font,
                        ..Style::default()
                    };
                    if values::apply(&mut font_style, "font-size", &value, env) {
                        style.font_size = font_style.font_size;
                    }
                }
            }
        }
        let mut cascade_state = values::CascadeState::default();
        for (_, _, _, _, decl) in declarations {
            if decl.name.starts_with("--") || decl.name == "font-size" {
                continue;
            }
            if let Some(value) = values::variables(&decl.value, &vars) {
                values::apply_with_state(&mut style, &decl.name, &value, env, &mut cascade_state);
            }
        }
        if (!self.rules.is_empty() || node.attr("style").is_some())
            && node.tag() == Some("button")
            && !cascade_state.explicit_justify_content
            && (cascade_state.explicit_display || cascade_state.explicit_text_align)
        {
            style.justify_content = if style.display == crate::style::Display::Grid {
                crate::style::JustifyContent::Stretch
            } else if cascade_state.explicit_display {
                crate::style::JustifyContent::Start
            } else {
                match style.text_align {
                    crate::style::TextAlign::Center => crate::style::JustifyContent::Center,
                    crate::style::TextAlign::End => crate::style::JustifyContent::End,
                    _ => crate::style::JustifyContent::Start,
                }
            };
        }
        if let Some(tw_classes) = tw_attr {
            crate::tw::apply_for_node(&mut style, tw_classes, node, tokens, env);
        }
        if let Some(anim) = style.animation.as_mut() {
            if anim.kind == crate::style::AnimationKind::Custom && anim.keyframes.is_none() {
                if let Some(name) = anim.name.clone() {
                    if let Some(blocks) = self.keyframes.get(name.as_ref()) {
                        anim.keyframes = Some(resolve_keyframes(name, blocks, &vars, env, style.font_size));
                    }
                }
            }
        }
        if let Some(typed) = &node.typed_style {
            style.merge_from(typed);
        }
        // Metadata and explicitly hidden nodes never participate in native layout.
        if matches!(
            node.tag(),
            Some("style" | "script" | "head" | "meta" | "link" | "title" | "noscript")
        ) || node.attrs.contains_key("hidden")
            || node.attr("data-aeon-hidden") == Some("true")
        {
            style.display = crate::style::Display::None;
        }
        let (arc_style, style_changed) = if let Some(cached) = self.computed.get(&id) {
            if *cached.style == style {
                (Rc::clone(&cached.style), false)
            } else {
                (Rc::new(style), true)
            }
        } else {
            (Rc::new(style), true)
        };
        if style_changed {
            self.last_changed_styles.insert(id);
        }
        self.computed.insert(
            id,
            CachedStyle {
                input: input_style,
                typed: node.typed_style.clone(),
                inline: node.attr("style").map(str::to_owned),
                tw: tw_attr.map(str::to_owned),
                tw_state,
                aeon_state: aeon_state.map(str::to_owned),
                aeon_part: aeon_part.map(str::to_owned),
                reduced_motion: env.reduced_motion,
                matched: matched_key,
                inherited: Arc::clone(inherited),
                style: Rc::clone(&arc_style),
                variables: Arc::clone(&vars),
            },
        );
        self.resolved.insert(id, Rc::clone(&arc_style));
        let propagate = full_rebuild || style_changed || vars_changed;
        let pushed = arc_style.container_type != crate::style::ContainerType::Normal;
        if pushed {
            let sz = self.container_sizes.get(&id).copied().unwrap_or((env.width, env.height));
            containers.push((id, arc_style.container_name.clone(), sz));
        }
        for &child in &node.children {
            if propagate || dirty_nodes.contains(&child) || dirty_ancestors.contains(&child) {
                self.walk(
                    tree,
                    child,
                    Some(&arc_style),
                    &vars,
                    tokens,
                    env,
                    full_rebuild,
                    style_changed || vars_changed,
                    dirty_nodes,
                    dirty_ancestors,
                    containers,
                );
            }
        }
        if pushed {
            containers.pop();
        }
    }
}
pub fn apply_inline_standalone(style: &mut Style, raw: &str) {
    let mut declarations = parser::declarations(raw);
    declarations.sort_by_key(|d| d.important);
    let mut state = values::CascadeState::default();
    for d in declarations {
        values::apply_with_state(style, &d.name, &d.value, Environment::default(), &mut state);
    }
}

/// Resolve a standalone [`NodeData`] through the shared `[data-aeon-*]` CSS cascade
/// (backed by the cached `aeon_ui::aeon_css()` stylesheet and `tokens` variables).
pub(crate) fn resolve_standalone_node(node: &NodeData, tokens: &ThemeTokens) -> Style {
    let mut style = resolve_node_base_style_with_css(
        node,
        tokens,
        node.attrs.contains_key("data-aeon-scope")
            || node.attrs.contains_key("data-aeon-theme")
            || node.attr("style").is_some(),
    );
    if matches!(
        node.tag(),
        Some("style" | "script" | "head" | "meta" | "link" | "title" | "noscript")
    ) || node.attrs.contains_key("hidden")
        || node.attr("data-aeon-hidden") == Some("true")
    {
        style.display = crate::style::Display::None;
        return style;
    }

    let env = Environment::default();
    let mut declarations: Vec<(bool, u32, usize, usize, Declaration)> = Vec::new();
    let has_aeon = node.attrs.contains_key("data-aeon-scope")
        || node.attrs.contains_key("data-aeon-theme");
    if has_aeon {
        let sheet = aeon_default_sheet();
        let mut root = NodeData::new(NodeId(0), NodeKind::Root);
        root.children.push(NodeId(1));
        let mut clone = node.clone();
        clone.id = NodeId(1);
        clone.parent = Some(NodeId(0));
        clone.children.clear();
        let nodes = vec![Some(root), Some(clone)];
        let tree = MatchTree::new(&nodes);

        let mut candidates = sheet.universal.clone();
        let mut keys = vec![format!("t:{}", node.tag().unwrap_or("html"))];
        if let Some(v) = node.attr("id") {
            keys.push(format!("#{v}"));
        }
        if let Some(v) = node.attr("class") {
            keys.extend(v.split_ascii_whitespace().map(|v| format!(".{v}")));
        }
        keys.extend(node.attrs.keys().map(|v| format!("a:{v}")));
        for key in keys {
            if let Some(bucket) = sheet.buckets.get(&key) {
                candidates.extend_from_slice(bucket);
            }
        }
        let mut seen = HashSet::new();
        let mut matched: HashMap<usize, u32> = HashMap::new();
        let mut caches = SelectorCaches::default();
        let mut context = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            QuirksMode::NoQuirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        for (r, s) in candidates {
            if !seen.insert((r, s)) {
                continue;
            }
            let selector = &sheet.rules[r].selectors.slice()[s];
            if matches_selector(selector, 0, None, &El { tree: &tree, idx: 1 }, &mut context) {
                let specificity = selector.specificity();
                matched
                    .entry(r)
                    .and_modify(|v| *v = (*v).max(specificity))
                    .or_insert(specificity);
            }
        }
        for (r, specificity) in matched {
            let rule = &sheet.rules[r];
            if !rule.conditions.iter().all(|(n, v)| values::condition(n, v, env)) {
                continue;
            }
            for (d, decl) in rule.declarations.iter().enumerate() {
                declarations.push((decl.important, specificity, r, d, decl.clone()));
            }
        }
    }

    for (d, decl) in parser::declarations(node.attr("style").unwrap_or(""))
        .into_iter()
        .enumerate()
    {
        declarations.push((decl.important, u32::MAX, usize::MAX, d, decl));
    }
    declarations
        .sort_by_key(|(important, specificity, r, d, _)| (*important, *specificity, *r, *d));

    let mut vars = tokens_to_css_vars(tokens);
    if declarations
        .iter()
        .any(|(_, _, _, _, d)| d.name.starts_with("--"))
    {
        for (_, _, _, _, decl) in &declarations {
            if decl.name.starts_with("--") {
                vars.insert(decl.name.clone(), decl.value.clone());
            }
        }
        let local = vars.clone();
        for (_, _, _, _, decl) in &declarations {
            if decl.name.starts_with("--") {
                if let Some(value) = values::variables(&decl.value, &local) {
                    vars.insert(decl.name.clone(), value);
                } else {
                    vars.remove(&decl.name);
                }
            }
        }
    }

    let inherited_font = style.font_size;
    for (_, _, _, _, decl) in &declarations {
        if decl.name == "font-size" {
            if let Some(value) = values::variables(&decl.value, &vars) {
                let mut font_style = Style {
                    font_size: inherited_font,
                    ..Style::default()
                };
                if values::apply(&mut font_style, "font-size", &value, env) {
                    style.font_size = font_style.font_size;
                }
            }
        }
    }
    let mut cascade_state = values::CascadeState::default();
    for (_, _, _, _, decl) in declarations {
        if decl.name.starts_with("--") || decl.name == "font-size" {
            continue;
        }
        if let Some(value) = values::variables(&decl.value, &vars) {
            values::apply_with_state(&mut style, &decl.name, &value, env, &mut cascade_state);
        }
    }
    if let Some(typed) = &node.typed_style {
        style.merge_from(typed);
    }
    if node.is_disabled() && style.opacity >= 1.0 {
        style.opacity = tokens.resolved.tokens.opacity.disabled;
    }
    style
}
