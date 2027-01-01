// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Statechart-driven Aeon UI UX flow & visual simulator for `handcash-app` (`handcash-aeon`).
//!
//! Walks multi-step user journeys across `HandCashApp` inside `aeon_native::AeonNativeSession`,
//! asserting `data-aeon-scope` / `data-aeon-state` transitions, layout/geometry invariants,
//! hit-test reachability, focus safety, and (optionally) headless Vello pixel rendering +
//! dark/light theme contrast.

use crate::brc100_native::{self, PendingPermissionModal};
use crate::state::{
    AppServices, APP_ACTIVITY_STORAGE_KEY, COLLECTABLE_PROVEN_V2_KEY, INSCRIPTION_RESOLUTION_KEY,
    ITEM_ART_CACHE_KEY,
};
use base64::Engine as _;
use handcash_storage::{AccountStore, ItemCardRow, UtxoRecord, UtxoState};
use sha2::{Digest as _, Sha256};
use crate::theme::AppearancePreference;
use crate::ui_helpers::PendingPromptView;
use crate::ui::permissions::SpendingAuthorizationDeclaration;
use crate::ui::HandCashApp;
use aeon_native::{AeonNativeSession, HeadlessRenderOptions, HeadlessRenderer, NodeId, RenderedFrame};
use dioxus::html::input_data::MouseButton;
use dioxus::prelude::VirtualDom;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static SIM_PERM_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// Bounds profile for collectables & activity fixtures (lower bound = 1 minimal item; upper bound = 54+ multi-issuer items with artwork & long names).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollectablesSeed {
    #[default]
    None,
    LowerBound,
    UpperBound,
}

/// Initial vault & profile state seeded before mounting `HandCashApp`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum VaultSeed {
    /// Fresh install with no vault (starts in `AppState::Onboarding` / `auth[onboard-entry]`).
    None,
    /// Existing password-protected vault locked on startup (`AppState::Locked` / `auth[idle]`).
    Locked {
        handle: String,
        password: String,
    },
    /// Unlocked vault ready on Dashboard (`AppState::Ready` / `dashboard[ready]`).
    Unlocked {
        handle: String,
        password: String,
        #[serde(default)]
        multi_account: bool,
        #[serde(default)]
        extra_accounts: usize,
        #[serde(default)]
        claimed_handle: Option<String>,
        #[serde(default)]
        with_friends: bool,
        #[serde(default)]
        friends_count: usize,
        #[serde(default)]
        initial_permission: Option<String>,
        #[serde(default)]
        collectables: CollectablesSeed,
    },
}

/// Interactive user or system action executed during a simulated UX flow.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SimAction {
    ClickTab { title: String },
    ClickText { text: String },
    ClickClass { class: String },
    ClickTitle { title: String },
    ClickPart { part: String },
    ClickScopeButton { scope: String, text: String },
    TypeById { id: String, text: String },
    PressEscape,
    EnqueuePermission { prompt: String },
    WheelScroll {
        #[serde(default)]
        scope: Option<String>,
        class: String,
        dy: f32,
        #[serde(default = "default_scroll_ticks")]
        ticks: usize,
    },
    Sync,
}

fn default_scroll_ticks() -> usize {
    4
}

/// Assertion on a `data-aeon-scope` / `data-aeon-state` pair in the live Aeon DOM.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StateExpectation {
    pub scope: String,
    /// When `Some`, asserts that at least one mounted node in `scope` has this exact state
    /// (or starts with it when ending in `*`).
    #[serde(default)]
    pub state: Option<String>,
    /// When true, asserts that no visible node with `data-aeon-scope == scope` is present.
    #[serde(default)]
    pub absent: bool,
}

impl StateExpectation {
    pub fn present(scope: impl Into<String>) -> Self {
        Self {
            scope: scope.into(),
            state: None,
            absent: false,
        }
    }

    pub fn in_state(scope: impl Into<String>, state: impl Into<String>) -> Self {
        Self {
            scope: scope.into(),
            state: Some(state.into()),
            absent: false,
        }
    }

    pub fn absent(scope: impl Into<String>) -> Self {
        Self {
            scope: scope.into(),
            state: None,
            absent: true,
        }
    }
}

/// Single transition checkpoint within a multi-step UX flow.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FlowStep {
    pub id: String,
    #[serde(default)]
    pub action: Option<SimAction>,
    #[serde(default)]
    pub expect: Vec<StateExpectation>,
    #[serde(default)]
    pub capture_visual: bool,
}

/// Full statechart-driven UX flow specification.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UxFlowSpec {
    pub id: String,
    pub description: String,
    pub vault: VaultSeed,
    pub steps: Vec<FlowStep>,
}

/// Structured invariant report for a single flow step.
#[derive(Clone, Debug, Serialize)]
pub struct StepReport {
    pub step_id: String,
    pub active_scopes: BTreeMap<String, Vec<String>>,
    pub elapsed_ms: f64,
    pub paint_ms: Option<f64>,
    pub total_nodes: usize,
    pub action_errors: Vec<String>,
    pub state_errors: Vec<String>,
    pub layout_overflows: Vec<String>,
    pub invalid_rects: usize,
    pub collapsed_controls: Vec<String>,
    pub sibling_overlaps: Vec<String>,
    pub unpainted_images: Vec<String>,
    pub focus_safety_issues: Vec<String>,
    pub tab_selection_issues: Vec<String>,
    pub visual_issues: Vec<String>,
    pub screenshot_path: Option<String>,
}

impl StepReport {
    pub fn issue_count(&self) -> usize {
        self.action_errors.len()
            + self.state_errors.len()
            + self.layout_overflows.len()
            + self.invalid_rects
            + self.collapsed_controls.len()
            + self.sibling_overlaps.len()
            + self.unpainted_images.len()
            + self.focus_safety_issues.len()
            + self.tab_selection_issues.len()
            + self.visual_issues.len()
    }

    pub fn is_clean(&self) -> bool {
        self.issue_count() == 0
    }
}

/// Aggregated report for running one `UxFlowSpec` at a specific `(theme, width, height)`.
#[derive(Clone, Debug, Serialize)]
pub struct FlowRunReport {
    pub flow_id: String,
    pub description: String,
    pub theme: String,
    pub width: u32,
    pub height: u32,
    pub steps: Vec<StepReport>,
    pub total_issues: usize,
    pub passed: bool,
}

/// Captured frame for dark-vs-light contrast comparison.
#[derive(Clone)]
pub struct CapturedVisualFrame {
    pub flow_id: String,
    pub step_id: String,
    pub theme: String,
    pub width: u32,
    pub frame: RenderedFrame,
}

#[derive(Debug, Clone, Copy)]
struct RectBox {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectBox {
    fn right(&self) -> f32 {
        self.x + self.w
    }
    fn bottom(&self) -> f32 {
        self.y + self.h
    }
    fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.w.is_finite()
            && self.h.is_finite()
            && self.w >= 0.0
            && self.h >= 0.0
    }
}

fn node_rect(session: &AeonNativeSession, id: NodeId) -> Option<RectBox> {
    let r = session.layout.get(id)?.abs_rect;
    Some(RectBox {
        x: r.x,
        y: r.y,
        w: r.width,
        h: r.height,
    })
}

fn has_class(session: &AeonNativeSession, id: NodeId, cls: &str) -> bool {
    session
        .tree
        .get(id)
        .and_then(|n| n.attr("class"))
        .is_some_and(|c| c.split_whitespace().any(|tok| tok == cls))
}

/// Visually non-rendered nodes (never skips `aria-hidden="true"` because decorative facepiles,
/// icons, and thumbnails ARE painted on screen and must still be checked for overlaps/overflows).
fn is_visually_hidden_self(session: &AeonNativeSession, id: NodeId) -> bool {
    let Some(n) = session.tree.get(id) else {
        return true;
    };
    if matches!(n.tag(), Some("style" | "script" | "head" | "meta" | "link")) {
        return true;
    }
    if let Some(cls) = n.attr("class") {
        if cls
            .split_whitespace()
            .any(|t| matches!(t, "sr-only" | "visually-hidden"))
        {
            return true;
        }
    }
    if let Some(st) = n.attr("style") {
        let s = st.replace(' ', "");
        if s.contains("display:none") || s.contains("visibility:hidden") {
            return true;
        }
    }
    false
}

fn is_visually_hidden_node(session: &AeonNativeSession, id: NodeId) -> bool {
    if is_visually_hidden_self(session, id) {
        return true;
    }
    if session
        .tree
        .ancestors(id)
        .into_iter()
        .any(|anc| is_visually_hidden_self(session, anc))
    {
        return true;
    }
    is_hidden_by_ancestor_layout(session, id)
}

/// Union of `root`'s rect with painted visible descendants when `root` is a decorative facepile
/// or preview wrapper whose children may use negative margins.
fn visual_footprint_rect(session: &AeonNativeSession, root: NodeId) -> Option<RectBox> {
    let mut acc = node_rect(session, root)?;
    let expand_children = session
        .tree
        .get(root)
        .and_then(|n| n.attr("class"))
        .is_some_and(|c| {
            c.split_whitespace().any(|t| {
                matches!(
                    t,
                    "burn-hero-media"
                        | "burn-hero-media--batch"
                        | "burn-batch-preview"
                        | "collect-facepile"
                )
            })
        });
    if expand_children {
        for n in session.tree.nodes.iter().flatten() {
            if n.id == root || is_visually_hidden_node(session, n.id) {
                continue;
            }
            if !session.tree.ancestors(n.id).contains(&root) {
                continue;
            }
            if let Some(r) = node_rect(session, n.id) {
                if r.is_valid() && r.w > 1.0 && r.h > 1.0 {
                    let min_x = acc.x.min(r.x);
                    let min_y = acc.y.min(r.y);
                    let max_r = acc.right().max(r.right());
                    let max_b = acc.bottom().max(r.bottom());
                    acc = RectBox {
                        x: min_x,
                        y: min_y,
                        w: max_r - min_x,
                        h: max_b - min_y,
                    };
                }
            }
        }
    }
    Some(acc)
}

fn is_ignorable_self(session: &AeonNativeSession, id: NodeId) -> bool {
    if is_visually_hidden_self(session, id) {
        return true;
    }
    session
        .tree
        .get(id)
        .is_some_and(|n| n.attr("aria-hidden") == Some("true"))
}

fn is_hidden_by_ancestor_layout(session: &AeonNativeSession, id: NodeId) -> bool {
    session.tree.ancestors(id).into_iter().skip(1).any(|anc| {
        let Some(n) = session.tree.get(anc) else {
            return true;
        };
        if matches!(n.tag(), Some("html" | "body") | None) {
            return false;
        }
        match node_rect(session, anc) {
            None => true,
            Some(r) => r.w <= 0.0 || r.h <= 0.0,
        }
    })
}

fn is_ignorable_node(session: &AeonNativeSession, id: NodeId) -> bool {
    if is_ignorable_self(session, id) {
        return true;
    }
    if session
        .tree
        .ancestors(id)
        .into_iter()
        .any(|anc| is_ignorable_self(session, anc))
    {
        return true;
    }
    is_hidden_by_ancestor_layout(session, id)
}

fn node_label(session: &AeonNativeSession, id: NodeId) -> String {
    let Some(n) = session.tree.get(id) else {
        return format!("#{id:?}");
    };
    let tag = n.tag().unwrap_or("#text");
    let cls = n
        .attr("class")
        .and_then(|c| c.split_whitespace().next())
        .unwrap_or("");
    let scope = n.attr("data-aeon-scope").unwrap_or("");
    if !scope.is_empty() {
        format!("{tag}[scope={scope}]")
    } else if !cls.is_empty() {
        format!("{tag}.{cls}")
    } else {
        tag.to_string()
    }
}

fn subtree_text(session: &AeonNativeSession, root: NodeId) -> String {
    let mut out = String::new();
    for n in session.tree.nodes.iter().flatten() {
        if let Some(t) = n.text() {
            if n.id == root || session.tree.ancestors(n.id).contains(&root) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(t.trim());
            }
        }
    }
    out.trim().to_string()
}

fn is_visible_box(session: &AeonNativeSession, id: NodeId) -> bool {
    !is_ignorable_node(session, id)
        && node_rect(session, id).is_some_and(|r| r.is_valid() && r.w > 4.0 && r.h > 4.0)
}

fn find_visible_tab(session: &AeonNativeSession, title: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && n.attr("role") == Some("tab")
                && (n.attr("title") == Some(title)
                    || n.attr("aria-label") == Some(title)
                    || subtree_text(session, n.id).eq_ignore_ascii_case(title))
                && is_visible_box(session, n.id)
        })
        .map(|n| n.id)
}

fn find_visible_button_by_text(session: &AeonNativeSession, label: &str) -> Option<NodeId> {
    let needle = label.trim().to_ascii_lowercase();
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && is_visible_box(session, n.id)
                && {
                    let txt = subtree_text(session, n.id).to_ascii_lowercase();
                    txt == needle || txt.starts_with(&needle) || txt.contains(&needle)
                }
        })
        .map(|n| n.id)
}

fn find_visible_by_class(session: &AeonNativeSession, cls: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| has_class(session, n.id, cls) && is_visible_box(session, n.id))
        .map(|n| n.id)
}

fn find_visible_by_title(session: &AeonNativeSession, title: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            (n.attr("title") == Some(title) || n.attr("aria-label") == Some(title))
                && is_visible_box(session, n.id)
        })
        .map(|n| n.id)
}

fn find_visible_by_part(session: &AeonNativeSession, part: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-part") == Some(part) && is_visible_box(session, n.id))
        .map(|n| n.id)
}

fn find_visible_button_in_scope(
    session: &AeonNativeSession,
    scope: &str,
    label: &str,
) -> Option<NodeId> {
    let needle = label.trim().to_ascii_lowercase();
    let scope_id = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-scope") == Some(scope) && is_visible_box(session, n.id))?
        .id;
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && (n.id == scope_id || session.tree.ancestors(n.id).contains(&scope_id))
                && is_visible_box(session, n.id)
                && subtree_text(session, n.id)
                    .to_ascii_lowercase()
                    .contains(&needle)
        })
        .map(|n| n.id)
}

fn find_visible_by_class_in_scope(
    session: &AeonNativeSession,
    scope: Option<&str>,
    cls: &str,
) -> Option<NodeId> {
    let scope_id = match scope {
        Some(s) => Some(
            session
                .tree
                .nodes
                .iter()
                .flatten()
                .find(|n| n.attr("data-aeon-scope") == Some(s) && is_visible_box(session, n.id))?
                .id,
        ),
        None => None,
    };
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            has_class(session, n.id, cls)
                && is_visible_box(session, n.id)
                && scope_id.is_none_or(|sid| n.id == sid || session.tree.ancestors(n.id).contains(&sid))
        })
        .map(|n| n.id)
}

fn scroll_node_diag(session: &AeonNativeSession, id: NodeId) -> String {
    let label = node_label(session, id);
    let rect = node_rect(session, id)
        .map(|r| format!("({:.1},{:.1} {:.1}x{:.1})", r.x, r.y, r.w, r.h))
        .unwrap_or_else(|| "none".into());
    let ov = session
        .layout
        .get(id)
        .map(|c| format!("{:?}/{:?} ch={:.1}", c.style.display, c.style.overflow_y, c.content_height))
        .unwrap_or_else(|| "?".into());
    let sc = session
        .tree
        .get(id)
        .map(|n| {
            format!(
                "y={:.1} max={:.1} vh={:.1} ch={:.1}",
                n.scroll.scroll_y,
                n.scroll.max_scroll_y(),
                n.scroll.viewport_height,
                n.scroll.content_height
            )
        })
        .unwrap_or_else(|| "?".into());
    format!("{label} rect={rect} {ov} scroll=[{sc}]")
}

fn wheel_scroll_container(
    session: &mut AeonNativeSession,
    scope: Option<&str>,
    cls: &str,
    dy: f32,
    ticks: usize,
    viewport_h: f32,
) -> Result<(), String> {
    let Some(scroller_id) = find_visible_by_class_in_scope(session, scope, cls) else {
        return Err(format!(
            "missing visible scroll container '.{cls}' in scope {:?}",
            scope
        ));
    };
    let Some(bounds) = node_rect(session, scroller_id) else {
        return Err(format!("scroll container {} has no rect", node_label(session, scroller_id)));
    };
    let cx = bounds.x + bounds.w / 2.0;
    let vis_top = bounds.y.max(0.0);
    let vis_bot = bounds.bottom().min(viewport_h);
    let cy = (vis_top + vis_bot) / 2.0;
    let before_y = session.tree.get(scroller_id).map(|n| n.scroll.scroll_y).unwrap_or(0.0);
    let max_y = session.tree.get(scroller_id).map(|n| n.scroll.max_scroll_y()).unwrap_or(0.0);
    let hit_before = session.hit_test(cx, cy).map(|h| node_label(session, h));
    let mut dispatched = 0usize;
    for _ in 0..ticks.max(1) {
        if session.dispatch_wheel(cx, cy, 0.0, dy) {
            dispatched += 1;
        }
    }
    let after_y = session.tree.get(scroller_id).map(|n| n.scroll.scroll_y).unwrap_or(0.0);
    let delta = after_y - before_y;
    let moved_expected = if dy < 0.0 { delta > 1.0 } else { delta < -1.0 };
    if max_y <= 1.0 || !moved_expected {
        let anc_diag: Vec<String> = session
            .tree
            .ancestors(scroller_id)
            .into_iter()
            .take(10)
            .map(|a| scroll_node_diag(session, a))
            .collect();
        let child_diag: Vec<String> = session
            .tree
            .get(scroller_id)
            .map(|n| {
                n.children
                    .iter()
                    .take(6)
                    .map(|&c| scroll_node_diag(session, c))
                    .collect()
            })
            .unwrap_or_default();
        return Err(format!(
            "wheel scroll failed on {}: dy={dy} ticks={ticks} dispatched={dispatched} before_y={before_y:.1} after_y={after_y:.1} max_y={max_y:.1} hit@({cx:.1},{cy:.1})={hit_before:?}\n  ancestors: {}\n  children: {}",
            node_label(session, scroller_id),
            anc_diag.join(" < " ),
            child_diag.join(" | " )
        ));
    }
    Ok(())
}

fn click_node(
    session: &mut AeonNativeSession,
    id: NodeId,
    viewport_h: f32,
) -> Result<(), String> {
    for _ in 0..20 {
        let Some(rect) = node_rect(session, id) else {
            return Err(format!("node {} has no layout rect", node_label(session, id)));
        };
        let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
        if rect.y >= 0.0
            && rect.bottom() <= viewport_h + 1.0
            && session
                .hit_test(x, y)
                .is_some_and(|hit| hit == id || session.tree.ancestors(hit).contains(&id))
        {
            break;
        }
        let scroller = session
            .tree
            .ancestors(id)
            .into_iter()
            .find(|&anc| {
                session
                    .tree
                    .get(anc)
                    .is_some_and(|n| n.scroll.max_scroll_y() > 0.0)
            });
        let Some(scroller) = scroller else {
            break;
        };
        let Some(bounds) = node_rect(session, scroller) else {
            break;
        };
        let scroll_y = (bounds.y.max(0.0) + bounds.bottom().min(viewport_h)) / 2.0;
        let dy = if y < scroll_y { 120.0 } else { -120.0 };
        if !session.dispatch_wheel(bounds.x + bounds.w / 2.0, scroll_y, 0.0, dy) {
            break;
        }
    }
    let Some(rect) = node_rect(session, id) else {
        return Err(format!("node {} lost layout rect", node_label(session, id)));
    };
    if !rect.is_valid() || rect.w <= 0.0 || rect.h <= 0.0 {
        return Err(format!(
            "node {} has zero/invalid rect ({:.1}x{:.1})",
            node_label(session, id),
            rect.w,
            rect.h
        ));
    }
    let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    session.dispatch_pointer_move(x, y);
    let hit = session.hit_test(x, y);
    let reachable = hit.is_some_and(|h| h == id || session.tree.ancestors(h).contains(&id));
    if !reachable {
        let hit_anc: Vec<String> = hit
            .map(|h| {
                session
                    .tree
                    .ancestors(h)
                    .into_iter()
                    .take(5)
                    .map(|a| node_label(session, a))
                    .collect()
            })
            .unwrap_or_default();
        let hit_rect = hit.and_then(|h| node_rect(session, h));
        return Err(format!(
            "click target {} ({:.1},{:.1} {:.1}x{:.1}) at ({:.1},{:.1}) occluded by {:?} rect={:?} ancestors={:?}",
            node_label(session, id),
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            x,
            y,
            hit.map(|h| node_label(session, h)),
            hit_rect,
            hit_anc
        ));
    }
    session.dispatch_pointer_down(x, y, MouseButton::Primary);
    let delivered = session.dispatch_pointer_up(x, y, MouseButton::Primary);
    if !delivered {
        return Err(format!(
            "click on {} did not deliver pointer_up",
            node_label(session, id)
        ));
    }
    Ok(())
}

fn frame_has_variance(frame: &RenderedFrame) -> bool {
    let mut min_l = 255u8;
    let mut max_l = 0u8;
    for px in frame.rgba.chunks_exact(4).step_by(17) {
        let l = ((px[0] as u16 * 54 + px[1] as u16 * 183 + px[2] as u16 * 19) >> 8) as u8;
        if l < min_l {
            min_l = l;
        }
        if l > max_l {
            max_l = l;
        }
        if max_l.saturating_sub(min_l) >= 24 {
            return true;
        }
    }
    false
}

/// Collect all mounted `data-aeon-scope` -> distinct `data-aeon-state` values.
pub fn snapshot_active_scopes(session: &AeonNativeSession) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for n in session.tree.nodes.iter().flatten() {
        if is_ignorable_node(session, n.id) {
            continue;
        }
        if let Some(scope) = n.attr("data-aeon-scope") {
            let state = n
                .attr("data-aeon-state")
                .unwrap_or("mounted")
                .to_string();
            map.entry(scope.to_string()).or_default().insert(state);
        }
    }
    map.into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

fn build_demo_permission(kind: &str) -> Option<PendingPermissionModal> {
    match kind {
        "connect" => Some(PendingPermissionModal::Connect(PendingPromptView {
            id: 201,
            kind: "connect".into(),
            origin: "https://market.handcash.io".into(),
            app_name: "HandCash Market".into(),
            method: "waitForAuthentication".into(),
            title: "Connect to HandCash Market".into(),
            summary: "HandCash Market wants to connect to this wallet.".into(),
            details: vec![],
            grant_duration: "month".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: Some(SpendingAuthorizationDeclaration {
                amount_sats: 100_000,
                label: "Up to $5/month".into(),
            }),
            signing_required: false,
        })),
        "action-payment" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 202,
            kind: "action".into(),
            origin: "https://market.handcash.io".into(),
            app_name: "HandCash Market".into(),
            method: "createAction".into(),
            title: "Pay app".into(),
            summary: "Buy digital pack from HandCash Market".into(),
            details: vec![
                "Recipient: market.handcash.io".into(),
                "Network fee: ~12 sats".into(),
            ],
            grant_duration: "session".into(),
            amount_primary: Some("$2.50".into()),
            amount_secondary: Some("0.0518 BSV".into()),
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        })),
        "action-signature" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 203,
            kind: "action".into(),
            origin: "https://studio.handcash.io".into(),
            app_name: "HandCash Studio".into(),
            method: "createSignature".into(),
            title: "Sign message".into(),
            summary: "Sign session challenge for HandCash Studio".into(),
            details: vec!["Protocol: BRC-100 auth".into()],
            grant_duration: "session".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: true,
        })),
        "connect-lower" => Some(PendingPermissionModal::Connect(PendingPromptView {
            id: 211,
            kind: "connect".into(),
            origin: "https://a.io".into(),
            app_name: "App".into(),
            method: "waitForAuthentication".into(),
            title: "Connect".into(),
            summary: "Connect?".into(),
            details: vec![],
            grant_duration: "session".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        })),
        "connect-upper" => Some(PendingPermissionModal::Connect(PendingPromptView {
            id: 212,
            kind: "connect".into(),
            origin: "https://checkout-staging-eu-west-1.super-long-marketplace-app.workers.dev".into(),
            app_name: "Global Collectible Exchange & Marketplace Studio International".into(),
            method: "waitForAuthentication".into(),
            title: "Connect to Global Collectible Exchange & Marketplace Studio International".into(),
            summary: "Global Collectible Exchange & Marketplace Studio International wants persistent permission to request actions, verify identity certificates, and settle multi-item market trades.".into(),
            details: vec![
                "Origin: checkout-staging-eu-west-1.super-long-marketplace-app.workers.dev".into(),
                "Protocol: BRC-100 / BRC-150 / BRC-247".into(),
                "Scope: createAction, listOutputs, acquireCertificate, verifySignature".into(),
                "Network: mainnet (BSV)".into(),
            ],
            grant_duration: "month".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: Some(SpendingAuthorizationDeclaration {
                amount_sats: 99_999_999,
                label: "Up to $9,999.99/month".into(),
            }),
            signing_required: false,
        })),
        "action-payment-lower" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 213,
            kind: "action".into(),
            origin: "https://a.io".into(),
            app_name: "App".into(),
            method: "createAction".into(),
            title: "Pay".into(),
            summary: "1 sat".into(),
            details: vec![],
            grant_duration: "session".into(),
            amount_primary: Some("$0.01".into()),
            amount_secondary: Some("0.00000001 BSV".into()),
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        })),
        "action-payment-upper" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 214,
            kind: "action".into(),
            origin: "https://checkout-staging-eu-west-1.super-long-marketplace-app.workers.dev".into(),
            app_name: "Global Collectible Exchange & Marketplace Studio International".into(),
            method: "createAction".into(),
            title: "Authorize multi-item marketplace settlement".into(),
            summary: "Purchase 54 Limited Edition Genesis Collectible Series items with provenance settlement and automatic royalty split.".into(),
            details: vec![
                "Recipient: checkout-staging-eu-west-1.super-long-marketplace-app.workers.dev".into(),
                "Items: 54 x SigmaSkins Genesis Collector Item".into(),
                "Protocol outputs: 54 sats (BRC-150 provenance)".into(),
                "Network fee: ~1,482 sats".into(),
                "Memo: Order #HC-2026-UPPER-BOUND-999999999".into(),
            ],
            grant_duration: "session".into(),
            amount_primary: Some("$99,999.99".into()),
            amount_secondary: Some("1,234.56789012 BSV".into()),
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        })),
        _ => None,
    }
}

fn seed_services(seed: &VaultSeed, tag: &str) -> Result<Arc<AppServices>, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let safe_tag = tag.replace('/', "--");
    let dir = std::env::temp_dir().join(format!(
        "hc-ux-sim-{safe_tag}-{}-{nanos}",
        std::process::id()
    ));
    let svc = AppServices::open_in(dir.clone(), false)?;
    match seed {
        VaultSeed::None => {}
        VaultSeed::Locked { handle, password } => {
            let (_summary, _phrase) = svc.create_vault(handle, password, "main")?;
            svc.lock();
        }
        VaultSeed::Unlocked {
            handle,
            password,
            multi_account,
            extra_accounts,
            claimed_handle,
            with_friends,
            friends_count,
            initial_permission,
            collectables,
        } => {
            let (summary, _phrase) = svc.create_vault(handle, password, "main")?;
            if let Some(claimed) = claimed_handle {
                let key = format!(
                    "handcash.brc100.claimedHandle:wallet:{}:{}:{}",
                    summary.chain,
                    summary.account_index,
                    summary.identity_key.to_ascii_lowercase()
                );
                let payload = json!({
                    "handle": claimed,
                    "display": format!("${claimed}"),
                    "identityKey": summary.identity_key,
                });
                svc.durable.set(&key, &payload.to_string(), false);
            }
            let extra = if *extra_accounts > 0 {
                *extra_accounts
            } else if *multi_account {
                1
            } else {
                0
            };
            if extra > 0 {
                for _ in 0..extra {
                    let _ = svc.create_vault_account();
                }
                let _ = svc.switch_vault_account(0);
            }
            if *friends_count > 0 {
                for idx in 0..*friends_count {
                    let recipient = format!("02{:064x}", (idx + 1) as u64);
                    let label = if idx == 0 {
                        "Alexandria Collectible Foundry International Operations Desk".to_string()
                    } else {
                        format!("Enterprise Counterparty Partner Extended Name #{:02}", idx + 1)
                    };
                    let _ = svc.add_friend(&recipient, Some(&label));
                }
            } else if *with_friends {
                let _ = svc.add_friend(
                    "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
                    Some("Satoshi"),
                );
                let _ = svc.add_friend(
                    "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5",
                    Some("Ada"),
                );
            }
            if *collectables != CollectablesSeed::None {
                seed_collectables_for_bounds(&svc, &dir, &summary, *collectables);
                svc.notify_snapshot_changed();
            }
            if let Some(kind) = initial_permission {
                if let Some(modal) = build_demo_permission(kind) {
                    brc100_native::enqueue_demo_permission(modal);
                }
            }
        }
    }
    Ok(svc)
}

const SIM_ART_A_PNG: &[u8] = include_bytes!("../assets/demo/relic-medallion.png");
const SIM_ART_B_PNG: &[u8] = include_bytes!("../assets/demo/solar-astrolabe.png");
const SIM_ART_C_PNG: &[u8] = include_bytes!("../assets/demo/emerald-crystal.png");

fn sim_account_db_path(root: &Path, account_id: &str) -> std::path::PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(account_id.trim().as_bytes());
    let hash = hex::encode(hasher.finalize());
    root.join("engine-accounts")
        .join(&hash[..24])
        .join("wallet.sqlite3")
}

fn seed_collectables_for_bounds(
    svc: &AppServices,
    dir: &Path,
    summary: &crate::state::SessionSummary,
    mode: CollectablesSeed,
) {
    let Ok(store) = AccountStore::open(sim_account_db_path(dir, &summary.account_id), 1) else {
        return;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_760_000_000_000);
    let mut art_cache = Map::new();
    let mut res_cache = Map::new();
    let mut proven_cache = Map::new();
    let proven_key = format!("{COLLECTABLE_PROVEN_V2_KEY}:{}", summary.chain);

    match mode {
        CollectablesSeed::None => return,
        CollectablesSeed::LowerBound => {
            let txid = format!("{:064x}", 1u64);
            let outpoint = format!("{txid}.0");
            let origin_key = format!("{txid}_0");
            let _ = store.upsert_utxo(
                &UtxoRecord {
                    outpoint: outpoint.clone(),
                    txid: txid.clone(),
                    vout: 0,
                    satoshis: 1,
                    basket: "1sat".into(),
                    state: UtxoState::Spendable,
                    is_change: false,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                now,
            );
            let _ = store.upsert_item(
                &ItemCardRow {
                    outpoint: outpoint.clone(),
                    origin_outpoint: outpoint,
                    basket: "1sat".into(),
                    name: "X".into(),
                    mime: "application/octet-stream".into(),
                    authenticity_status: "unproven".into(),
                    authenticity_reason: None,
                    verified_at_ms: None,
                    issuer_key: None,
                    art_blob_hash: None,
                    sort_key: now,
                },
                now,
            );
            res_cache.insert(
                origin_key.clone(),
                json!({
                    "origin": origin_key,
                    "mimeType": "application/octet-stream",
                    "name": "X",
                    "app": "A",
                }),
            );
        }
        CollectablesSeed::UpperBound => {
            let arts = [SIM_ART_A_PNG, SIM_ART_B_PNG, SIM_ART_C_PNG];
            let issuers = [
                ("021111111111111111111111111111111111111111111111111111111111111111", "SigmaSkins Collectible Foundry International"),
                ("022222222222222222222222222222222222222222222222222222222222222222", "Aether Mint Studio"),
                ("023333333333333333333333333333333333333333333333333333333333333333", "Neon Frontier Syndicate"),
            ];
            let mut burn_activity_entries = Vec::new();
            let burn_txid = format!("{:064x}", 0xbeef0001u64);
            for i in 0..54usize {
                let txid = format!("{:064x}", (i + 100) as u64);
                let outpoint = format!("{txid}.0");
                let origin_key = format!("{txid}_0");
                let (issuer_key, app_name) = if i < 40 { issuers[0] } else if i < 48 { issuers[1] } else { issuers[2] };
                let item_name = if i == 0 {
                    "Ultra-Rare Limited Edition Genesis Collectible Series Alpha Edition #00001".to_string()
                } else {
                    format!("SigmaSkins Genesis Collector Item #{:04}", i + 1)
                };
                let sort_ts = now - (i as i64) * 60_000;
                let _ = store.upsert_utxo(
                    &UtxoRecord {
                        outpoint: outpoint.clone(),
                        txid: txid.clone(),
                        vout: 0,
                        satoshis: 1,
                        basket: "1sat".into(),
                        state: UtxoState::Spendable,
                        is_change: false,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    sort_ts,
                );
                let _ = store.upsert_item(
                    &ItemCardRow {
                        outpoint: outpoint.clone(),
                        origin_outpoint: outpoint.clone(),
                        basket: "1sat".into(),
                        name: item_name.clone(),
                        mime: "image/png".into(),
                        authenticity_status: "brc150".into(),
                        authenticity_reason: None,
                        verified_at_ms: Some(sort_ts as u64),
                        issuer_key: Some(issuer_key.to_string()),
                        art_blob_hash: None,
                        sort_key: sort_ts,
                    },
                    sort_ts,
                );
                let png_bytes = arts[i % arts.len()];
                let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
                art_cache.insert(origin_key.clone(), json!({ "mime": "image/png", "b64": b64 }));
                res_cache.insert(
                    origin_key.clone(),
                    json!({
                        "origin": origin_key,
                        "mimeType": "image/png",
                        "name": item_name,
                        "app": app_name,
                        "collectionId": "Genesis Collector Series Extended Edition",
                        "issuer": issuer_key,
                        "type": "ord",
                        "subType": "collectionItem",
                    }),
                );
                proven_cache.insert(origin_key.clone(), json!({ "tier": "brc150", "verifiedAt": sort_ts }));
                if i < 5 {
                    burn_activity_entries.push(json!({
                        "id": format!("sim-burn-{i}"),
                        "kind": "spent",
                        "status": "complete",
                        "sats": 1,
                        "txid": burn_txid,
                        "at": now - 30_000,
                        "method": "burn",
                        "title": "Burn 54 collectables",
                        "item": {
                            "outpoint": outpoint,
                            "origin": origin_key,
                            "name": item_name,
                            "app": "SigmaSkins",
                            "verified": true,
                        }
                    }));
                }
            }
            // Also seed an unresolved-pubkey receive row, a failed long-error row, and a multi-chain row
            // to verify upper-bound Activity text/badge bounds and ensure no bogus "0" subscript renders.
            burn_activity_entries.push(json!({
                "id": "sim-rx-raw-pubkey",
                "kind": "earned",
                "status": "complete",
                "sats": 100_000,
                "txid": format!("{:064x}", 0xcafe0001u64),
                "at": now - 120_000,
                "counterparty": format!("02{}", "ab".repeat(32)),
                "title": "Received 100000 sats",
            }));
            burn_activity_entries.push(json!({
                "id": "sim-failed-upper",
                "kind": "spent",
                "status": "failed",
                "sats": 12_345_678,
                "txid": format!("{:064x}", 0xcafe0002u64),
                "at": now - 180_000,
                "title": "Paid Global Collectible Exchange & Marketplace Studio International",
                "failureReason": "Broadcast refused by upstream node: insufficient confirmed change outputs after concurrent settlement",
            }));
            burn_activity_entries.push(json!({
                "id": "sim-ltc-upper",
                "kind": "ltc-receive",
                "method": "ltc-receive",
                "status": "complete",
                "sats": 250_000_000,
                "txid": format!("{:064x}", 0xcafe0003u64),
                "at": now - 240_000,
                "title": "Received Litecoin cross-chain treasury settlement",
            }));
            let act_key = format!("{APP_ACTIVITY_STORAGE_KEY}:wallet:{}:{}:{}", summary.chain, summary.account_index, summary.identity_key.to_ascii_lowercase());
            let _ = svc.durable.set(&act_key, &Value::Array(burn_activity_entries).to_string(), false);
        }
    }
    let _ = svc.durable.set(ITEM_ART_CACHE_KEY, &Value::Object(art_cache).to_string(), false);
    let _ = svc.durable.set(INSCRIPTION_RESOLUTION_KEY, &Value::Object(res_cache).to_string(), false);
    let _ = svc.durable.set(&proven_key, &Value::Object(proven_cache).to_string(), false);
}

fn check_state_expectations(
    active_scopes: &BTreeMap<String, Vec<String>>,
    expectations: &[StateExpectation],
) -> Vec<String> {
    let mut errs = Vec::new();
    for exp in expectations {
        let states = active_scopes.get(&exp.scope);
        if exp.absent {
            if let Some(found) = states {
                errs.push(format!(
                    "expected scope '{}' to be absent, but found states {:?}",
                    exp.scope, found
                ));
            }
            continue;
        }
        let Some(found) = states else {
            errs.push(format!(
                "expected scope '{}' to be mounted, active scopes: {:?}",
                exp.scope,
                active_scopes.keys().collect::<Vec<_>>()
            ));
            continue;
        };
        if let Some(ref want) = exp.state {
            let matched = if let Some(prefix) = want.strip_suffix('*') {
                found.iter().any(|s| s.starts_with(prefix))
            } else {
                found.iter().any(|s| s == want)
            };
            if !matched {
                errs.push(format!(
                    "scope '{}' expected state '{}', got {:?}",
                    exp.scope, want, found
                ));
            }
        }
    }
    errs
}

fn evaluate_layout_and_invariants(
    session: &mut AeonNativeSession,
    width: u32,
    height: u32,
    renderer: Option<&mut HeadlessRenderer>,
    screenshot_dest: Option<&Path>,
) -> Result<(
    Option<f64>,
    usize,
    Vec<String>,
    usize,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Option<RenderedFrame>,
), String> {
    let t_paint = Instant::now();
    let _ = session.paint_scene();
    let paint_ms = t_paint.elapsed().as_secs_f64() * 1000.0;
    let painted_images = session.painted_images().to_vec();

    let total_nodes = session.tree.nodes.iter().flatten().count();
    let mut overflows = Vec::new();
    let mut invalid_rects = 0usize;
    let mut collapsed = Vec::new();
    let mut overlaps = Vec::new();
    let mut unpainted = Vec::new();
    let mut focus_issues = Vec::new();
    let mut tab_issues = Vec::new();
    let mut visual_issues = Vec::new();

    // 1. Node-level geometry, overflow, collapsed controls, images, focus safety
    for node in session.tree.nodes.iter().flatten() {
        if is_ignorable_node(session, node.id) {
            continue;
        }
        // Focus safety: permission approval buttons must never autofocus.
        if node.tag() == Some("button")
            && node.attr("autofocus").is_some()
            && session.tree.ancestors(node.id).into_iter().any(|anc| {
                session
                    .tree
                    .get(anc)
                    .and_then(|n| n.attr("data-aeon-scope"))
                    .is_some_and(|s| {
                        matches!(
                            s,
                            "connect-permission"
                                | "action-permission"
                                | "connect-permission-inline"
                                | "action-permission-inline"
                        )
                    })
            })
        {
            focus_issues.push(format!(
                "permission button {} sets autofocus",
                node_label(session, node.id)
            ));
        }

        let Some(rect) = node_rect(session, node.id) else {
            continue;
        };
        if !rect.is_valid() {
            invalid_rects += 1;
            continue;
        }
        if rect.w <= 0.0 || rect.h <= 0.0 {
            continue;
        }

        let in_h_scroller = session.tree.ancestors(node.id).into_iter().any(|anc| {
            session.tree.get(anc).is_some_and(|n| {
                n.scroll.max_scroll_x() > 0.0
                    || n.attr("class").is_some_and(|c| {
                        c.split_whitespace().any(|tok| {
                            matches!(
                                tok,
                                "ticker-track"
                                    | "ticker-marquee"
                                    | "ticker-viewport"
                                    | "id-deck"
                                    | "wallet-ticker-strip"
                                    | "text-overflow-carousel"
                            )
                        })
                    })
                    || (matches!(
                        n.attr("data-aeon-scope"),
                        Some("text-overflow")
                    ) || n.attr("data-aeon-part") == Some("viewport"))
                        && session.layout.get(anc).is_some_and(|c| {
                            c.style.overflow_x != aeon_native::style::Overflow::Visible
                        })
                        && node_rect(session, anc)
                            .is_some_and(|ar| ar.x >= -2.0 && ar.right() <= width as f32 + 2.0)
            })
        });
        let clipped_nowrap_text = node.text().is_some()
            && session.tree.ancestors(node.id).into_iter().skip(1).any(|anc| {
                session.layout.get(anc).is_some_and(|c| {
                    c.style.white_space_nowrap
                        && c.style.overflow_x != aeon_native::style::Overflow::Visible
                })
            });
        if !in_h_scroller
            && !clipped_nowrap_text
            && (rect.right() > width as f32 + 2.0 || rect.x < -2.0)
        {
            if overflows.len() < 16 {
                overflows.push(format!(
                    "{} rect=({:.1},{:.1},{:.1}x{:.1}) outside 0..{width}",
                    node_label(session, node.id),
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h
                ));
            }
        }

        let in_dots = session.tree.ancestors(node.id).into_iter().any(|anc| {
            session
                .tree
                .get(anc)
                .and_then(|n| n.attr("class"))
                .is_some_and(|c| c.contains("bsv-carousel-dots"))
        });
        let hidden_checkbox_in_label = node.tag() == Some("input")
            && node.attr("type") == Some("checkbox")
            && session.tree.ancestors(node.id).into_iter().any(|anc| {
                has_class(session, anc, "collect-select")
                    && node_rect(session, anc).is_some_and(|r| r.w >= 16.0 && r.h >= 16.0)
            });
        if matches!(node.tag(), Some("button" | "input" | "textarea")) && !in_dots && !hidden_checkbox_in_label {
            if rect.w < 12.0 || rect.h < 12.0 {
                if collapsed.len() < 12 {
                    let title = node.attr("title").or_else(|| node.attr("aria-label")).unwrap_or("");
                    let chain: Vec<String> = session
                        .tree
                        .ancestors(node.id)
                        .into_iter()
                        .skip(1)
                        .take(5)
                        .map(|p| {
                            let pr = node_rect(session, p)
                                .map(|r| format!("{:.0}x{:.0}", r.w, r.h))
                                .unwrap_or_else(|| "none".into());
                            format!("{}({pr})", node_label(session, p))
                        })
                        .collect();
                    collapsed.push(format!(
                        "{} (title='{}' ancestors=[{}]) tiny {:.1}x{:.1} at ({:.1},{:.1})",
                        node_label(session, node.id),
                        title,
                        chain.join(" < "),
                        rect.w,
                        rect.h,
                        rect.x,
                        rect.y
                    ));
                }
            }
        }

        let img_in_visible_clip = if node.tag() == Some("img") {
            let (mut cx0, mut cy0, mut cx1, mut cy1) = (0.0_f32, 0.0_f32, width as f32, height as f32);
            let mut visible = true;
            for anc in session.tree.ancestors(node.id).into_iter().skip(1) {
                if let Some(c) = session.layout.get(anc) {
                    let clips = c.style.overflow_x != aeon_native::style::Overflow::Visible
                        || c.style.overflow_y != aeon_native::style::Overflow::Visible;
                    if clips {
                        cx0 = cx0.max(c.abs_rect.x);
                        cy0 = cy0.max(c.abs_rect.y);
                        cx1 = cx1.min(c.abs_rect.x + c.abs_rect.width);
                        cy1 = cy1.min(c.abs_rect.y + c.abs_rect.height);
                        if cx1 <= cx0 || cy1 <= cy0 {
                            visible = false;
                            break;
                        }
                    }
                }
            }
            visible && rect.x < cx1 && rect.right() > cx0 && rect.y < cy1 && rect.bottom() > cy0
        } else {
            false
        };
        if img_in_visible_clip
            && !has_class(session, node.id, "app-avatar-img")
            && !has_class(session, node.id, "bsv-logo")
            && !painted_images.iter().any(|(nid, _, _)| *nid == node.id)
        {
            if unpainted.len() < 12 {
                unpainted.push(format!(
                    "{} unpainted img ({:.1}x{:.1})",
                    node_label(session, node.id),
                    rect.w,
                    rect.h
                ));
            }
        }
    }

    // 2. Sibling overlap checks in key structural containers (including visual aria-hidden facepiles
    //    and descendant visual footprints so negative-margin thumbnails overlapping text are caught).
    for parent in session.tree.nodes.iter().flatten() {
        if is_visually_hidden_node(session, parent.id) {
            continue;
        }
        let pcls = parent.attr("class").unwrap_or("");
        let is_preview_copy_col = parent
            .parent
            .and_then(|pid| session.tree.get(pid))
            .and_then(|p| p.attr("class"))
            .is_some_and(|c| c.split_whitespace().any(|t| t == "send-collectable-preview"))
            && parent.tag() == Some("div");
        let is_breakdown_row = parent
            .parent
            .and_then(|pid| session.tree.get(pid))
            .and_then(|p| p.attr("class"))
            .is_some_and(|c| c.split_whitespace().any(|t| t == "burn-breakdown"))
            && parent.tag() == Some("div");
        let watched = is_preview_copy_col
            || is_breakdown_row
            || pcls.split_whitespace().any(|t| {
                matches!(
                    t,
                    "wallet-actions"
                        | "wallet-hero-head"
                        | "wallet-action-bar"
                        | "permission-modal"
                        | "permission-request-actions"
                        | "settings-list"
                        | "auth-actions"
                        | "send-layout"
                        | "send-collectable-preview"
                        | "send-side"
                        | "burn-breakdown"
                        | "asset-issuers"
                        | "collect-collection-head"
                        | "collect-collection-trigger"
                        | "collectable-row"
                        | "history-row"
                        | "bsv-toast-cover"
                )
            });
        if !watched {
            continue;
        }
        let children: Vec<(NodeId, RectBox)> = parent
            .children
            .iter()
            .filter_map(|&cid| {
                if is_visually_hidden_node(session, cid) {
                    return None;
                }
                let cr = visual_footprint_rect(session, cid)?;
                if cr.is_valid() && cr.w > 1.5 && cr.h > 1.5 {
                    Some((cid, cr))
                } else {
                    None
                }
            })
            .collect();
        // Toast cover containment: title & body must never clip horizontally outside `.bsv-toast-cover`.
        if pcls.split_whitespace().any(|t| t == "bsv-toast-cover") {
            if let Some(pr) = node_rect(session, parent.id) {
                for &(cid, cr) in &children {
                    if cr.x < pr.x - 1.0 || cr.right() > pr.right() + 1.0 {
                        if overflows.len() < 16 {
                            overflows.push(format!(
                                "toast child {} rect=({:.1}..{:.1}) clips outside bsv-toast-cover ({:.1}..{:.1})",
                                node_label(session, cid),
                                cr.x,
                                cr.right(),
                                pr.x,
                                pr.right()
                            ));
                        }
                    }
                }
            }
        }
        if children.len() >= 2 && children.len() <= 24 {
            for i in 0..children.len() {
                for j in (i + 1)..children.len() {
                    let (a_id, a) = children[i];
                    let (b_id, b) = children[j];
                    let ox = a.right().min(b.right()) - a.x.max(b.x);
                    let oy = a.bottom().min(b.bottom()) - a.y.max(b.y);
                    if ox > 3.0 && oy > 3.0 && overlaps.len() < 16 {
                        overlaps.push(format!(
                            "in {}: {} overlaps {} by {:.1}x{:.1}px",
                            node_label(session, parent.id),
                            node_label(session, a_id),
                            node_label(session, b_id),
                            ox,
                            oy
                        ));
                    }
                }
            }
        }
    }

    // 3. Tablist invariant: each visible role=tablist has at most one aria-selected=true tab
    for tl in session.tree.nodes.iter().flatten() {
        if is_ignorable_node(session, tl.id) || tl.attr("role") != Some("tablist") {
            continue;
        }
        let selected: Vec<NodeId> = session
            .tree
            .nodes
            .iter()
            .flatten()
            .filter(|n| {
                !is_ignorable_node(session, n.id)
                    && n.attr("role") == Some("tab")
                    && n.attr("aria-selected") == Some("true")
                    && session.tree.ancestors(n.id).contains(&tl.id)
            })
            .map(|n| n.id)
            .collect();
        if selected.len() > 1 {
            tab_issues.push(format!(
                "tablist {} has {} selected tabs",
                node_label(session, tl.id),
                selected.len()
            ));
        }
    }

    // 4. Optional headless Vello pixel render & non-blank check
    let mut rendered_frame = None;
    if let Some(r) = renderer {
        let frame = r
            .render_session(session, HeadlessRenderOptions::default())
            .map_err(|e| format!("headless render failed: {e}"))?;
        if !frame_has_variance(&frame) {
            visual_issues.push("rendered frame is blank or near-uniform".into());
        }
        if let Some(dest) = screenshot_dest {
            frame
                .save_png(dest)
                .map_err(|e| format!("save_png {} failed: {e}", dest.display()))?;
        }
        rendered_frame = Some(frame);
    }

    Ok((
        Some(paint_ms),
        total_nodes,
        overflows,
        invalid_rects,
        collapsed,
        overlaps,
        unpainted,
        focus_issues,
        tab_issues,
        visual_issues,
        rendered_frame,
    ))
}

fn needs_async_settle(session: &AeonNativeSession) -> bool {
    for n in session.tree.nodes.iter().flatten() {
        if is_visually_hidden_node(session, n.id) {
            continue;
        }
        if n.attr("aria-busy") == Some("true") {
            return true;
        }
        if n.attr("data-aeon-state") == Some("loading")
            && has_class(session, n.id, "collectable-media-fallback")
        {
            return true;
        }
        if has_class(session, n.id, "nav-section-scroll-body")
            && n.children.is_empty()
            && session.tree.ancestors(n.id).into_iter().any(|anc| {
                session
                    .tree
                    .get(anc)
                    .and_then(|p| p.attr("data-aeon-scope"))
                    == Some("collectables")
            })
        {
            return true;
        }
    }
    false
}

fn settle_session(session: &mut AeonNativeSession) {
    session.sync();
    session.sync();
    for _ in 0..40 {
        if !needs_async_settle(session) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        session.sync();
    }
    session.sync();
}

/// Run a single `UxFlowSpec` at `(theme, width, height)`.
/// Pass `renderer: Some(&mut r)` to render visual checkpoints (and optionally save PNGs to `out_dir`).
pub fn run_ux_flow(
    spec: &UxFlowSpec,
    theme: &str,
    width: u32,
    height: u32,
    mut renderer: Option<&mut HeadlessRenderer>,
    out_dir: Option<&Path>,
) -> Result<(FlowRunReport, Vec<CapturedVisualFrame>), String> {
    crate::theme::register_bundled_fonts();
    let _perm_lock = SIM_PERM_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    brc100_native::cancel_all_pending_permissions();

    let svc = seed_services(&spec.vault, &format!("{}-{theme}-{width}", spec.id))?;
    let dark = theme == "dark";
    svc.save_appearance(if dark {
        AppearancePreference::Dark
    } else {
        AppearancePreference::Light
    });

    let dom = VirtualDom::new(HandCashApp);
    dom.provide_root_context(Arc::clone(&svc));
    let mut session = AeonNativeSession::from_virtual_dom(dom, width as f32, height as f32);
    settle_session(&mut session);

    let mut step_reports = Vec::with_capacity(spec.steps.len());
    let mut captured_frames = Vec::new();

    for step in &spec.steps {
        let t0 = Instant::now();
        let mut action_errors = Vec::new();

        if let Some(ref action) = step.action {
            let res = match action {
                SimAction::ClickTab { title } => {
                    match find_visible_tab(&session, title) {
                        Some(id) => click_node(&mut session, id, height as f32),
                        None => Err(format!("missing visible tab '{title}'")),
                    }
                }
                SimAction::ClickText { text } => {
                    match find_visible_button_by_text(&session, text) {
                        Some(id) => click_node(&mut session, id, height as f32),
                        None => Err(format!("missing visible button text '{text}'")),
                    }
                }
                SimAction::ClickClass { class } => {
                    match find_visible_by_class(&session, class) {
                        Some(id) => click_node(&mut session, id, height as f32),
                        None => Err(format!("missing visible class '.{class}'")),
                    }
                }
                SimAction::ClickTitle { title } => {
                    match find_visible_by_title(&session, title) {
                        Some(id) => click_node(&mut session, id, height as f32),
                        None => Err(format!("missing visible title '{title}'")),
                    }
                }
                SimAction::ClickPart { part } => {
                    match find_visible_by_part(&session, part) {
                        Some(id) => click_node(&mut session, id, height as f32),
                        None => Err(format!("missing visible data-aeon-part '{part}'")),
                    }
                }
                SimAction::ClickScopeButton { scope, text } => {
                    match find_visible_button_in_scope(&session, scope, text) {
                        Some(id) => click_node(&mut session, id, height as f32),
                        None => Err(format!("missing visible button '{text}' in scope '{scope}'")),
                    }
                }
                SimAction::TypeById { id, text } => {
                    let target = session
                        .tree
                        .nodes
                        .iter()
                        .flatten()
                        .find(|n| n.attr("id") == Some(id.as_str()))
                        .map(|n| n.id);
                    match target {
                        Some(nid) => {
                            session.tree.set_focus(Some(nid));
                            session.dispatch_key_down(
                                dioxus::html::Key::Character(text.clone()),
                                dioxus::html::Code::Unidentified,
                                Some(text.as_str()),
                                false,
                            );
                            Ok(())
                        }
                        None => Err(format!("missing input id '#{id}'")),
                    }
                }
                SimAction::PressEscape => {
                    session.dispatch_key_down(
                        dioxus::html::Key::Escape,
                        dioxus::html::Code::Escape,
                        None,
                        false,
                    );
                    Ok(())
                }
                SimAction::EnqueuePermission { prompt } => {
                    match build_demo_permission(prompt) {
                        Some(modal) => {
                            brc100_native::enqueue_demo_permission(modal);
                            Ok(())
                        }
                        None => Err(format!("unknown demo permission '{prompt}'")),
                    }
                }
                SimAction::WheelScroll { scope, class, dy, ticks } => {
                    wheel_scroll_container(&mut session, scope.as_deref(), class, *dy, *ticks, height as f32)
                }
                SimAction::Sync => Ok(()),
            };
            if let Err(e) = res {
                action_errors.push(e);
            }
            settle_session(&mut session);
        }

        let active_scopes = snapshot_active_scopes(&session);
        let state_errors = check_state_expectations(&active_scopes, &step.expect);

        let screenshot_path = if step.capture_visual {
            out_dir.map(|d| {
                d.join(format!("{}--{}--{theme}--{width}.png", spec.id, step.id))
            })
        } else {
            None
        };
        let step_renderer = if step.capture_visual {
            renderer.as_deref_mut()
        } else {
            None
        };

        let (
            paint_ms,
            total_nodes,
            layout_overflows,
            invalid_rects,
            collapsed_controls,
            sibling_overlaps,
            unpainted_images,
            focus_safety_issues,
            tab_selection_issues,
            visual_issues,
            maybe_frame,
        ) = evaluate_layout_and_invariants(
            &mut session,
            width,
            height,
            step_renderer,
            screenshot_path.as_deref(),
        )?;

        if let Some(frame) = maybe_frame {
            if let Some(d) = out_dir {
                let state_json_path =
                    d.join(format!("{}--{}--{theme}--{width}.state.json", spec.id, step.id));
                let state_doc = json!({
                    "flow": spec.id,
                    "step": step.id,
                    "theme": theme,
                    "width": width,
                    "height": height,
                    "active_scopes": active_scopes,
                    "total_nodes": total_nodes,
                    "paint_ms": paint_ms,
                    "action_errors": action_errors,
                    "state_errors": state_errors,
                    "layout_overflows": layout_overflows,
                    "invalid_rects": invalid_rects,
                    "collapsed_controls": collapsed_controls,
                    "sibling_overlaps": sibling_overlaps,
                    "unpainted_images": unpainted_images,
                    "focus_safety_issues": focus_safety_issues,
                    "tab_selection_issues": tab_selection_issues,
                    "visual_issues": visual_issues,
                });
                let _ = std::fs::write(
                    &state_json_path,
                    serde_json::to_string_pretty(&state_doc).unwrap_or_default(),
                );
            }
            captured_frames.push(CapturedVisualFrame {
                flow_id: spec.id.clone(),
                step_id: step.id.clone(),
                theme: theme.to_string(),
                width,
                frame,
            });
        }

        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        step_reports.push(StepReport {
            step_id: step.id.clone(),
            active_scopes,
            elapsed_ms,
            paint_ms,
            total_nodes,
            action_errors,
            state_errors,
            layout_overflows,
            invalid_rects,
            collapsed_controls,
            sibling_overlaps,
            unpainted_images,
            focus_safety_issues,
            tab_selection_issues,
            visual_issues,
            screenshot_path: screenshot_path.map(|p| p.display().to_string()),
        });
    }

    brc100_native::cancel_all_pending_permissions();
    let total_issues: usize = step_reports.iter().map(StepReport::issue_count).sum();
    Ok((
        FlowRunReport {
            flow_id: spec.id.clone(),
            description: spec.description.clone(),
            theme: theme.to_string(),
            width,
            height,
            steps: step_reports,
            total_issues,
            passed: total_issues == 0,
        },
        captured_frames,
    ))
}

/// Built-in catalog of statechart-driven UX flows covering all primary HandCash Desktop journeys.
pub fn built_in_ux_flows() -> Vec<UxFlowSpec> {
    vec![
        UxFlowSpec {
            id: "auth-onboarding".into(),
            description: "Fresh onboarding entry -> Sign in -> Restore tabs -> Create wallet -> Keys backup".into(),
            vault: VaultSeed::None,
            steps: vec![
                FlowStep {
                    id: "entry".into(),
                    action: None,
                    expect: vec![
                        StateExpectation::present("auth-shell"),
                        StateExpectation::in_state("auth", "onboard-entry"),
                    ],
                    capture_visual: true,
                },
                FlowStep {
                    id: "signin".into(),
                    action: Some(SimAction::ClickPart { part: "sign-in".into() }),
                    expect: vec![
                        StateExpectation::in_state("auth", "signin"),
                        StateExpectation::present("device-signin"),
                    ],
                    capture_visual: true,
                },
                FlowStep {
                    id: "restore-phrase".into(),
                    action: Some(SimAction::ClickText { text: "Other restore methods".into() }),
                    expect: vec![
                        StateExpectation::in_state("auth", "idle"),
                        StateExpectation::absent("device-signin"),
                    ],
                    capture_visual: false,
                },
                FlowStep {
                    id: "restore-shares".into(),
                    action: Some(SimAction::ClickText { text: "Key slices".into() }),
                    expect: vec![StateExpectation::in_state("auth", "idle")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "restore-key".into(),
                    action: Some(SimAction::ClickText { text: "Key".into() }),
                    expect: vec![StateExpectation::in_state("auth", "idle")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "create-form".into(),
                    action: Some(SimAction::ClickText { text: "Create a wallet".into() }),
                    expect: vec![StateExpectation::in_state("auth", "idle")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "keys-backup".into(),
                    action: Some(SimAction::ClickClass { class: "auth-submit".into() }),
                    expect: vec![
                        StateExpectation::in_state("auth", "keys-backup"),
                        StateExpectation::present("create-keys-backup"),
                    ],
                    capture_visual: true,
                },
            ],
        },
        UxFlowSpec {
            id: "auth-locked-lower-bound".into(),
            description: "Lower-bound locked vault (minimal 3-char handle & short password) -> unlock -> Ready dashboard".into(),
            vault: VaultSeed::Locked {
                handle: "aaa".into(),
                password: "12345678".into(),
            },
            steps: vec![
                FlowStep {
                    id: "locked".into(),
                    action: None,
                    expect: vec![
                        StateExpectation::present("auth-shell"),
                        StateExpectation::in_state("auth", "idle"),
                    ],
                    capture_visual: true,
                },
                FlowStep {
                    id: "type-password".into(),
                    action: Some(SimAction::TypeById {
                        id: "password".into(),
                        text: "12345678".into(),
                    }),
                    expect: vec![StateExpectation::in_state("auth", "idle")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "unlocked-dashboard".into(),
                    action: Some(SimAction::ClickClass { class: "auth-submit".into() }),
                    expect: vec![
                        StateExpectation::in_state("dashboard", "ready"),
                        StateExpectation::present("wallet-hero"),
                        StateExpectation::present("wallet-nav"),
                    ],
                    capture_visual: true,
                },
            ],
        },
        UxFlowSpec {
            id: "auth-locked-upper-bound".into(),
            description: "Upper-bound locked vault (long handle & long password) -> unlock -> Ready dashboard".into(),
            vault: VaultSeed::Locked {
                handle: "kindred-social-enterprise".into(),
                password: "upper-bound-very-long-vault-password-2026".into(),
            },
            steps: vec![
                FlowStep {
                    id: "locked".into(),
                    action: None,
                    expect: vec![
                        StateExpectation::present("auth-shell"),
                        StateExpectation::in_state("auth", "idle"),
                    ],
                    capture_visual: true,
                },
                FlowStep {
                    id: "type-password".into(),
                    action: Some(SimAction::TypeById {
                        id: "password".into(),
                        text: "upper-bound-very-long-vault-password-2026".into(),
                    }),
                    expect: vec![StateExpectation::in_state("auth", "idle")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "unlocked-dashboard".into(),
                    action: Some(SimAction::ClickClass { class: "auth-submit".into() }),
                    expect: vec![
                        StateExpectation::in_state("dashboard", "ready"),
                        StateExpectation::present("wallet-hero"),
                        StateExpectation::present("wallet-nav"),
                    ],
                    capture_visual: true,
                },
            ],
        },
        UxFlowSpec {
            id: "dashboard-lower-bound".into(),
            description: "Lower-bound Dashboard (short handle, 1 account, empty friends/collectables/activity) across menus and all tabs".into(),
            vault: VaultSeed::Unlocked {
                handle: "aaa".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("aaa".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: None,
                collectables: CollectablesSeed::None,
            },
            steps: vec![
                FlowStep {
                    id: "activity-home".into(),
                    action: None,
                    expect: vec![
                        StateExpectation::in_state("dashboard", "ready"),
                        StateExpectation::present("wallet-hero"),
                        StateExpectation::present("wallet-nav"),
                        StateExpectation::present("activity-feed"),
                    ],
                    capture_visual: true,
                },
                FlowStep {
                    id: "toggle-balance-bsv".into(),
                    action: Some(SimAction::ClickPart { part: "balance".into() }),
                    expect: vec![StateExpectation::in_state("dashboard", "ready")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "toggle-balance-fiat".into(),
                    action: Some(SimAction::ClickPart { part: "balance".into() }),
                    expect: vec![StateExpectation::in_state("dashboard", "ready")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "activity-filters-open".into(),
                    action: Some(SimAction::ClickClass { class: "activity-filter-btn".into() }),
                    expect: vec![StateExpectation::present("payment-filters")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "activity-filters-close".into(),
                    action: Some(SimAction::ClickClass { class: "activity-filter-btn".into() }),
                    expect: vec![StateExpectation::absent("payment-filters")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "fiat-menu-open".into(),
                    action: Some(SimAction::ClickClass { class: "fiat-currency-trigger".into() }),
                    expect: vec![StateExpectation::in_state("fiat-currency", "open")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "account-menu-open".into(),
                    action: Some(SimAction::ClickClass { class: "wallet-hero-identity".into() }),
                    expect: vec![StateExpectation::in_state("wallet-account-menu", "open")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-connect".into(),
                    action: Some(SimAction::ClickTab { title: "Connect".into() }),
                    expect: vec![StateExpectation::present("connected-apps")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-collect".into(),
                    action: Some(SimAction::ClickTab { title: "Collect".into() }),
                    expect: vec![StateExpectation::present("collectables")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-friends".into(),
                    action: Some(SimAction::ClickTab { title: "Friends".into() }),
                    expect: vec![StateExpectation::present("friends")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-identity".into(),
                    action: Some(SimAction::ClickTab { title: "Identity".into() }),
                    expect: vec![
                        StateExpectation::present("identity"),
                        StateExpectation::in_state("public-identities", "browsing"),
                    ],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-settings".into(),
                    action: Some(SimAction::ClickTab { title: "Settings".into() }),
                    expect: vec![StateExpectation::present("settings")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-activity-return".into(),
                    action: Some(SimAction::ClickTab { title: "Activity".into() }),
                    expect: vec![StateExpectation::present("activity-feed")],
                    capture_visual: false,
                },
            ],
        },
        UxFlowSpec {
            id: "dashboard-upper-bound".into(),
            description: "Upper-bound Dashboard (long handle, 5 accounts, 12 long-named friends, 54 multi-issuer collectables, dense activity) across menus, tabs, and Add friend".into(),
            vault: VaultSeed::Unlocked {
                handle: "kindred-social-enterprise".into(),
                password: "sim-pass".into(),
                multi_account: true,
                extra_accounts: 4,
                claimed_handle: Some("kindred-social-enterprise".into()),
                with_friends: true,
                friends_count: 12,
                initial_permission: None,
                collectables: CollectablesSeed::UpperBound,
            },
            steps: vec![
                FlowStep {
                    id: "activity-home".into(),
                    action: None,
                    expect: vec![
                        StateExpectation::in_state("dashboard", "ready"),
                        StateExpectation::present("wallet-hero"),
                        StateExpectation::present("wallet-nav"),
                        StateExpectation::present("activity-feed"),
                    ],
                    capture_visual: true,
                },
                FlowStep {
                    id: "account-menu-open".into(),
                    action: Some(SimAction::ClickClass { class: "wallet-hero-identity".into() }),
                    expect: vec![StateExpectation::in_state("wallet-account-menu", "open")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-collect".into(),
                    action: Some(SimAction::ClickTab { title: "Collect".into() }),
                    expect: vec![StateExpectation::present("collectables")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-friends".into(),
                    action: Some(SimAction::ClickTab { title: "Friends".into() }),
                    expect: vec![StateExpectation::present("friends")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "add-friend".into(),
                    action: Some(SimAction::ClickTitle { title: "Add friend".into() }),
                    expect: vec![StateExpectation::present("add-friend")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "friends-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![
                        StateExpectation::absent("add-friend"),
                        StateExpectation::present("friends"),
                    ],
                    capture_visual: false,
                },
                FlowStep {
                    id: "tab-identity".into(),
                    action: Some(SimAction::ClickTab { title: "Identity".into() }),
                    expect: vec![
                        StateExpectation::present("identity"),
                        StateExpectation::in_state("public-identities", "browsing"),
                    ],
                    capture_visual: true,
                },
                FlowStep {
                    id: "tab-settings".into(),
                    action: Some(SimAction::ClickTab { title: "Settings".into() }),
                    expect: vec![StateExpectation::present("settings")],
                    capture_visual: false,
                },
            ],
        },
        UxFlowSpec {
            id: "hero-send-receive-swap-lower-bound".into(),
            description: "Lower-bound Send/Receive/Swap (short handle & short destination)".into(),
            vault: VaultSeed::Unlocked {
                handle: "aaa".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("aaa".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: None,
                collectables: CollectablesSeed::None,
            },
            steps: vec![
                FlowStep {
                    id: "send-destination".into(),
                    action: Some(SimAction::ClickText { text: "Send".into() }),
                    expect: vec![StateExpectation::in_state("send", "editing:destination")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "send-enter-recipient".into(),
                    action: Some(SimAction::TypeById {
                        id: "send-to".into(),
                        text: "$bob".into(),
                    }),
                    expect: vec![StateExpectation::in_state("send", "editing:destination")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "send-amount".into(),
                    action: Some(SimAction::ClickText { text: "Continue".into() }),
                    expect: vec![StateExpectation::in_state("send", "editing:amount*")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "send-back-to-destination".into(),
                    action: Some(SimAction::ClickText { text: "Back".into() }),
                    expect: vec![StateExpectation::in_state("send", "editing:destination")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "send-close-to-dashboard".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![
                        StateExpectation::absent("send"),
                        StateExpectation::in_state("dashboard", "ready"),
                    ],
                    capture_visual: false,
                },
                FlowStep {
                    id: "receive-panel".into(),
                    action: Some(SimAction::ClickText { text: "Receive".into() }),
                    expect: vec![StateExpectation::present("receive")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "receive-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![StateExpectation::absent("receive")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "swap-panel".into(),
                    action: Some(SimAction::ClickText { text: "Swap".into() }),
                    expect: vec![StateExpectation::present("swap")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "swap-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![StateExpectation::absent("swap")],
                    capture_visual: false,
                },
            ],
        },
        UxFlowSpec {
            id: "hero-send-receive-swap-upper-bound".into(),
            description: "Upper-bound Send/Receive/Swap (long handle & 66-hex identity destination)".into(),
            vault: VaultSeed::Unlocked {
                handle: "kindred-social-enterprise".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("kindred-social-enterprise".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: None,
                collectables: CollectablesSeed::None,
            },
            steps: vec![
                FlowStep {
                    id: "send-destination".into(),
                    action: Some(SimAction::ClickText { text: "Send".into() }),
                    expect: vec![StateExpectation::in_state("send", "editing:destination")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "send-enter-recipient".into(),
                    action: Some(SimAction::TypeById {
                        id: "send-to".into(),
                        text: "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798".into(),
                    }),
                    expect: vec![StateExpectation::in_state("send", "editing:destination")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "send-amount".into(),
                    action: Some(SimAction::ClickText { text: "Continue".into() }),
                    expect: vec![StateExpectation::in_state("send", "editing:amount*")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "send-back-to-destination".into(),
                    action: Some(SimAction::ClickText { text: "Back".into() }),
                    expect: vec![StateExpectation::in_state("send", "editing:destination")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "send-close-to-dashboard".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![
                        StateExpectation::absent("send"),
                        StateExpectation::in_state("dashboard", "ready"),
                    ],
                    capture_visual: false,
                },
                FlowStep {
                    id: "receive-panel".into(),
                    action: Some(SimAction::ClickText { text: "Receive".into() }),
                    expect: vec![StateExpectation::present("receive")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "receive-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![StateExpectation::absent("receive")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "swap-panel".into(),
                    action: Some(SimAction::ClickText { text: "Swap".into() }),
                    expect: vec![StateExpectation::present("swap")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "swap-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![StateExpectation::absent("swap")],
                    capture_visual: false,
                },
            ],
        },
        UxFlowSpec {
            id: "settings-subpages".into(),
            description: "Walk Settings -> Backup, History, Health, About subpages with round-trip Back".into(),
            vault: VaultSeed::Unlocked {
                handle: "kindred-social-enterprise".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("kindred-social-enterprise".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: None,
                collectables: CollectablesSeed::None,
            },
            steps: vec![
                FlowStep {
                    id: "settings-root".into(),
                    action: Some(SimAction::ClickTab { title: "Settings".into() }),
                    expect: vec![StateExpectation::present("settings")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "settings-backup".into(),
                    action: Some(SimAction::ClickText { text: "Recovery backup".into() }),
                    expect: vec![StateExpectation::present("wallet-backup")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "settings-backup-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![StateExpectation::present("settings")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "settings-history".into(),
                    action: Some(SimAction::ClickText { text: "History".into() }),
                    expect: vec![StateExpectation::present("history-backup")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "settings-history-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![StateExpectation::present("settings")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "settings-health".into(),
                    action: Some(SimAction::ClickText { text: "Wallet health".into() }),
                    expect: vec![StateExpectation::present("wallet-health")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "settings-health-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![StateExpectation::present("settings")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "settings-about".into(),
                    action: Some(SimAction::ClickText { text: "HandCash".into() }),
                    expect: vec![StateExpectation::present("about-handcash")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "settings-about-back".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![StateExpectation::present("settings")],
                    capture_visual: false,
                },
            ],
        },
        UxFlowSpec {
            id: "permissions-lower-bound".into(),
            description: "Lower-bound BRC-100 Connect and Action payment prompts (minimal text, 0 details) with focus safety and Deny".into(),
            vault: VaultSeed::Unlocked {
                handle: "aaa".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("aaa".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: Some("connect-lower".into()),
                collectables: CollectablesSeed::None,
            },
            steps: vec![
                FlowStep {
                    id: "connect-prompt-lower".into(),
                    action: None,
                    expect: vec![StateExpectation::present("connect-permission-inline")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "connect-deny-lower".into(),
                    action: Some(SimAction::ClickText { text: "Deny".into() }),
                    expect: vec![StateExpectation::absent("connect-permission-inline")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "action-prompt-lower".into(),
                    action: Some(SimAction::EnqueuePermission { prompt: "action-payment-lower".into() }),
                    expect: vec![StateExpectation::present("action-permission-inline")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "action-deny-lower".into(),
                    action: Some(SimAction::ClickText { text: "Deny".into() }),
                    expect: vec![StateExpectation::absent("action-permission-inline")],
                    capture_visual: false,
                },
            ],
        },
        UxFlowSpec {
            id: "permissions-upper-bound".into(),
            description: "Upper-bound BRC-100 Connect and Action payment prompts (long worker hostname, multi-detail, high amounts) with focus safety and Deny".into(),
            vault: VaultSeed::Unlocked {
                handle: "kindred-social-enterprise".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("kindred-social-enterprise".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: Some("connect-upper".into()),
                collectables: CollectablesSeed::None,
            },
            steps: vec![
                FlowStep {
                    id: "connect-prompt-upper".into(),
                    action: None,
                    expect: vec![StateExpectation::present("connect-permission-inline")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "connect-deny-upper".into(),
                    action: Some(SimAction::ClickText { text: "Deny".into() }),
                    expect: vec![StateExpectation::absent("connect-permission-inline")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "action-prompt-upper".into(),
                    action: Some(SimAction::EnqueuePermission { prompt: "action-payment-upper".into() }),
                    expect: vec![StateExpectation::present("action-permission-inline")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "action-deny-upper".into(),
                    action: Some(SimAction::ClickText { text: "Deny".into() }),
                    expect: vec![StateExpectation::absent("action-permission-inline")],
                    capture_visual: false,
                },
            ],
        },
        UxFlowSpec {
            id: "collect-burn-lower-bound".into(),
            description: "Lower-bound Collect -> Details -> Burn item AND checkbox -> Burn (1) -> Review/Confirm -> Back -> Cancel".into(),
            vault: VaultSeed::Unlocked {
                handle: "aaa".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("aaa".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: None,
                collectables: CollectablesSeed::LowerBound,
            },
            steps: vec![
                FlowStep {
                    id: "collect-list".into(),
                    action: Some(SimAction::ClickTab { title: "Collect".into() }),
                    expect: vec![StateExpectation::present("collectables")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "expand-shelf".into(),
                    action: Some(SimAction::ClickClass { class: "collect-collection-trigger".into() }),
                    expect: vec![StateExpectation::present("collectables")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "open-item-details".into(),
                    action: Some(SimAction::ClickClass { class: "collectable-main".into() }),
                    expect: vec![StateExpectation::present("collectable-details")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "details-burn-edit".into(),
                    action: Some(SimAction::ClickText { text: "Burn".into() }),
                    expect: vec![StateExpectation::in_state("asset-burn", "editing")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "details-burn-confirm".into(),
                    action: Some(SimAction::ClickText { text: "Review".into() }),
                    expect: vec![StateExpectation::in_state("asset-burn", "confirming")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "details-burn-back".into(),
                    action: Some(SimAction::ClickText { text: "Back".into() }),
                    expect: vec![StateExpectation::in_state("asset-burn", "editing")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "details-burn-cancel".into(),
                    action: Some(SimAction::ClickText { text: "Cancel".into() }),
                    expect: vec![
                        StateExpectation::absent("asset-burn"),
                        StateExpectation::present("collectable-details"),
                    ],
                    capture_visual: false,
                },
                FlowStep {
                    id: "details-back-to-collect".into(),
                    action: Some(SimAction::ClickTitle { title: "Back".into() }),
                    expect: vec![
                        StateExpectation::absent("collectable-details"),
                        StateExpectation::present("collectables"),
                    ],
                    capture_visual: false,
                },
                FlowStep {
                    id: "select-single-item".into(),
                    action: Some(SimAction::ClickClass { class: "collect-select".into() }),
                    expect: vec![StateExpectation::present("collectables")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "checkbox-burn-edit".into(),
                    action: Some(SimAction::ClickText { text: "Burn (1)".into() }),
                    expect: vec![StateExpectation::in_state("asset-burn", "editing")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "checkbox-burn-cancel".into(),
                    action: Some(SimAction::ClickText { text: "Cancel".into() }),
                    expect: vec![
                        StateExpectation::absent("asset-burn"),
                        StateExpectation::present("collectable-details"),
                    ],
                    capture_visual: false,
                },
            ],
        },
        UxFlowSpec {
            id: "collect-burn-upper-bound".into(),
            description: "Upper-bound Activity (54-item burn + failed + LTC + raw pubkey) -> Collect (54 multi-issuer items + art) -> select shelf -> Burn edit/confirm -> Back/Cancel -> Send batch preview".into(),
            vault: VaultSeed::Unlocked {
                handle: "kindred-social-enterprise".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("kindred-social-enterprise".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: None,
                collectables: CollectablesSeed::UpperBound,
            },
            steps: vec![
                FlowStep {
                    id: "activity-upper-bound".into(),
                    action: None,
                    expect: vec![StateExpectation::present("activity-feed")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "collect-shelves-upper-bound".into(),
                    action: Some(SimAction::ClickTab { title: "Collect".into() }),
                    expect: vec![StateExpectation::present("collectables")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "select-shelf-batch".into(),
                    action: Some(SimAction::ClickClass { class: "collect-select--group".into() }),
                    expect: vec![StateExpectation::present("collectables")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "burn-batch-edit".into(),
                    action: Some(SimAction::ClickText { text: "Burn (".into() }),
                    expect: vec![StateExpectation::in_state("asset-burn", "editing")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "burn-batch-confirm".into(),
                    action: Some(SimAction::ClickText { text: "Review".into() }),
                    expect: vec![StateExpectation::in_state("asset-burn", "confirming")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "burn-batch-back".into(),
                    action: Some(SimAction::ClickText { text: "Back".into() }),
                    expect: vec![StateExpectation::in_state("asset-burn", "editing")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "burn-batch-cancel".into(),
                    action: Some(SimAction::ClickText { text: "Cancel".into() }),
                    expect: vec![
                        StateExpectation::absent("asset-burn"),
                        StateExpectation::present("collectables"),
                    ],
                    capture_visual: false,
                },
                FlowStep {
                    id: "send-batch-edit".into(),
                    action: Some(SimAction::ClickText { text: "Send (".into() }),
                    expect: vec![StateExpectation::present("send-collectable")],
                    capture_visual: true,
                },
                FlowStep {
                    id: "send-batch-cancel".into(),
                    action: Some(SimAction::ClickText { text: "Cancel".into() }),
                    expect: vec![
                        StateExpectation::absent("send-collectable"),
                        StateExpectation::present("collectables"),
                    ],
                    capture_visual: false,
                },
            ],
        },
    ]
}

/// Run the full visual UX flow audit across dark & light themes and desktop & compact widths,
/// writing PNGs, `.state.json`, and `scorecard.json` to `out_dir`.
pub fn run_ux_flows_visual_audit(
    out_dir: &Path,
    flow_filter: Option<&str>,
) -> Result<(), String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("create out dir failed: {e}"))?;
    let mut renderer =
        HeadlessRenderer::new().map_err(|e| format!("HeadlessRenderer::new failed: {e}"))?;
    let flows = built_in_ux_flows();
    let themes = ["dark", "light"];
    let widths = [1120u32, 420u32];
    let height = 820u32;

    let mut reports: Vec<FlowRunReport> = Vec::new();
    let mut all_frames: Vec<CapturedVisualFrame> = Vec::new();

    for spec in &flows {
        if let Some(f) = flow_filter {
            let trimmed = f.strip_prefix("ux-flows/").unwrap_or(f);
            if trimmed != "ux-flows" && !spec.id.starts_with(trimmed) {
                continue;
            }
        }
        for &theme in &themes {
            for &width in &widths {
                let (rep, frames) =
                    run_ux_flow(spec, theme, width, height, Some(&mut renderer), Some(out_dir))?;
                eprintln!(
                    "[ux-sim] {} --{}--{} steps={} issues={}",
                    rep.flow_id,
                    rep.theme,
                    rep.width,
                    rep.steps.len(),
                    rep.total_issues
                );
                all_frames.extend(frames);
                reports.push(rep);
            }
        }
    }

    if reports.is_empty() {
        return Err("no ux-flows matched filter".into());
    }

    // Dark vs light theme contrast check for each (flow, step, width).
    let mut theme_diff_issues: Vec<String> = Vec::new();
    for a in &all_frames {
        if a.theme != "dark" {
            continue;
        }
        if let Some(b) = all_frames.iter().find(|x| {
            x.flow_id == a.flow_id
                && x.step_id == a.step_id
                && x.width == a.width
                && x.theme == "light"
        }) {
            let ratio = a.frame.diff_ratio(&b.frame, 12).unwrap_or(0.0);
            if ratio < 0.10 {
                theme_diff_issues.push(format!(
                    "{}/{}@{}px dark vs light diff_ratio={:.3} < 0.10",
                    a.flow_id, a.step_id, a.width, ratio
                ));
            }
        }
    }

    let mut flows_map: Map<String, Value> = Map::new();
    let mut by_flow: BTreeMap<String, Vec<&FlowRunReport>> = BTreeMap::new();
    for rep in &reports {
        by_flow.entry(rep.flow_id.clone()).or_default().push(rep);
    }
    let mut total_issues = theme_diff_issues.len();
    let total_steps: usize = reports.iter().map(|r| r.steps.len()).sum();
    for (fid, runs) in by_flow {
        let flow_issues: usize = runs.iter().map(|r| r.total_issues).sum();
        total_issues += flow_issues;
        flows_map.insert(
            fid,
            json!({
                "status": if flow_issues == 0 { "pass" } else { "fail" },
                "total_issues": flow_issues,
                "runs": runs,
            }),
        );
    }

    let scorecard = json!({
        "group": "ux-flows",
        "status": if total_issues == 0 { "pass" } else { "fail" },
        "total_issues": total_issues,
        "flows_run": reports.len(),
        "steps_verified": total_steps,
        "shots_rendered": all_frames.len(),
        "theme_diff_issues": theme_diff_issues,
        "flows": flows_map,
    });
    let scorecard_path = out_dir.join("scorecard.json");
    std::fs::write(&scorecard_path, serde_json::to_string_pretty(&scorecard).unwrap())
        .map_err(|e| format!("write scorecard.json failed: {e}"))?;
    eprintln!(
        "[ux-sim] wrote {} ({} runs, {} steps, {} shots, total_issues={total_issues})",
        scorecard_path.display(),
        reports.len(),
        total_steps,
        all_frames.len()
    );
    if total_issues > 0 {
        return Err(format!("ux-flows visual audit failed with {total_issues} issues"));
    }
    Ok(())
}
