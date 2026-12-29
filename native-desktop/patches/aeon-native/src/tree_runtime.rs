//! VirtualDom-free pure [`AeonTree`] session, headless host, and Winit 0.30 + wgpu 26 + Vello 0.6 runner.
//!
//! Zero Dioxus dependency: applications project `aeon-primitives` statechart snapshots directly into
//! [`AeonTree`] via [`TreeBuilder`] and receive typed [`NativeEvent`]s.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use keyboard_types::{Code, Key, Modifiers};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{
    DeviceEvent, DeviceId, ElementState, Ime, MouseButton as WinitMouseButton, MouseScrollDelta,
    TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WinitKey, PhysicalKey};
use winit::window::{CursorGrabMode, ImePurpose, Window, WindowAttributes, WindowId};

use crate::builder::TreeBuilder;
use crate::clipboard::ClipboardProvider;
use crate::css::ViewportInsets;
use crate::headless::{
    HeadlessRenderError, HeadlessRenderOptions, HeadlessRenderer, LayoutDump, RenderedFrame,
};
use crate::input::{SoftKeyboardProvider, SoftKeyboardRequest};
use crate::layout::{hit_test, LayoutEngine};
use crate::paint::VelloPainter;
use crate::runtime::{
    clamp_char_boundary, current_viewport_insets, native_runtime, next_char_boundary,
    next_word_boundary, prev_char_boundary, prev_word_boundary, sync_scroll_bounds, AeonAppConfig,
    GpuRenderHook, GpuState, GpuSurfaceRequest, PointerDownOutcome, PointerMoveOutcome,
};
use crate::style::{Display, ThemeTokens};
use crate::theme::{active_theme_from_nodes, tokens_for};
use crate::touch::{TouchAction, TouchConfig, TouchGestureController, TouchState};
use crate::tree::AeonTree;
use crate::types::{ComputedLayout, ComputedNode, ImePreedit, NodeData, NodeId};
use crate::{AeonMode, AeonTheme};

/// IME ownership is captured at enable time, never resolved from later focus.
#[derive(Debug, Clone, Copy, Default)]
enum ImeOwner {
    #[default]
    Disabled,
    Enabled(NodeId),
}

/// Zero-Dioxus pointer button enum for pure [`AeonTree`] apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerButton {
    Primary,
    Secondary,
    Auxiliary,
    Fourth,
    Fifth,
    Unknown,
}

/// Native input, focus, form, scroll, resize, or wakeup event delivered to an [`AeonTreeApp`].
#[derive(Debug, Clone)]
pub enum NativeEvent {
    Click {
        target: NodeId,
        ancestors: Vec<NodeId>,
        x: f32,
        y: f32,
    },
    PointerDown {
        target: Option<NodeId>,
        button: PointerButton,
        x: f32,
        y: f32,
    },
    PointerUp {
        target: Option<NodeId>,
        button: PointerButton,
        x: f32,
        y: f32,
    },
    PointerMove {
        hovered: Option<NodeId>,
        x: f32,
        y: f32,
    },
    Wheel {
        target: NodeId,
        dx: f32,
        dy: f32,
        x: f32,
        y: f32,
        scrolled: bool,
    },
    Scroll {
        target: NodeId,
        scroll_x: f32,
        scroll_y: f32,
    },
    KeyDown {
        target: NodeId,
        key: Key,
        code: Code,
        text: Option<String>,
        modifiers: Modifiers,
        repeat: bool,
    },
    KeyUp {
        target: NodeId,
        key: Key,
        code: Code,
        modifiers: Modifiers,
    },
    Input {
        target: NodeId,
        value: String,
    },
    Change {
        target: NodeId,
        value: String,
    },
    Submit {
        target: NodeId,
        value: String,
    },
    Focus {
        target: NodeId,
    },
    Blur {
        target: NodeId,
    },
    /// Fired when a stationary touch exceeds the long-press threshold.
    LongPress {
        target: NodeId,
        ancestors: Vec<NodeId>,
        x: f32,
        y: f32,
    },
    WindowFocused(bool),
    Resized {
        width: f32,
        height: f32,
        scale_factor: f32,
    },
    /// Fired when platform safe-area or soft-keyboard insets change.
    InsetsChanged(ViewportInsets),
    /// Fired when the mobile/OS lifecycle suspends the surface (app backgrounded).
    /// `AeonTreeApp` state is preserved across `Suspended` -> `Resumed`.
    Suspended,
    /// Fired when the mobile/OS lifecycle resumes with a live window surface.
    Resumed,
    /// Fired when a background thread or async task calls [`AeonWakeHandle::wake`].
    Wake,
}

impl NativeEvent {
    /// For [`NativeEvent::Click`], look up the first matching action bound to `target` or its ancestors.
    pub fn resolve_click<'a, T>(&self, actions: &'a HashMap<NodeId, T>) -> Option<&'a T> {
        match self {
            Self::Click { target, ancestors, .. } => actions
                .get(target)
                .or_else(|| ancestors.iter().find_map(|id| actions.get(id))),
            _ => None,
        }
    }
}

/// Return value from [`AeonTreeApp::on_event`] controlling rebuild, default actions, and exit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventResponse {
    /// Re-run [`AeonTreeApp::view`] and relayout the scene tree.
    pub rebuild: bool,
    /// Suppress default native behavior for `KeyDown` or `Click` (e.g. Tab, editing, form submit).
    pub prevent_default: bool,
    /// Close the native window and exit the event loop.
    pub exit: bool,
}

impl EventResponse {
    pub const fn ignored() -> Self {
        Self {
            rebuild: false,
            prevent_default: false,
            exit: false,
        }
    }

    pub const fn rebuild() -> Self {
        Self {
            rebuild: true,
            prevent_default: false,
            exit: false,
        }
    }

    pub const fn prevent_default() -> Self {
        Self {
            rebuild: false,
            prevent_default: true,
            exit: false,
        }
    }

    pub const fn exit() -> Self {
        Self {
            rebuild: false,
            prevent_default: false,
            exit: true,
        }
    }

    pub const fn with_rebuild(mut self) -> Self {
        self.rebuild = true;
        self
    }

    pub const fn with_prevent_default(mut self) -> Self {
        self.prevent_default = true;
        self
    }

    pub const fn with_exit(mut self) -> Self {
        self.exit = true;
        self
    }
}

/// Thread-safe handle for waking the native event loop from background threads or Tokio tasks.
#[derive(Clone)]
pub struct AeonWakeHandle {
    inner: Arc<dyn Fn() + Send + Sync>,
}

impl fmt::Debug for AeonWakeHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AeonWakeHandle")
    }
}

impl AeonWakeHandle {
    /// Create a wake handle backed by a custom callback (useful in headless tests).
    pub fn from_fn(f: impl Fn() + Send + Sync + 'static) -> Self {
        Self { inner: Arc::new(f) }
    }

    /// Create a no-op wake handle for synchronous headless sessions.
    pub fn noop() -> Self {
        Self::from_fn(|| {})
    }

    /// Wake the UI event loop so [`AeonTreeApp::on_event`] receives [`NativeEvent::Wake`].
    pub fn wake(&self) {
        (self.inner)();
    }
}

/// Self-contained, VirtualDom-free renderer session driving
/// `AeonTree` -> `ThemeTokens` -> `LayoutEngine` -> `VelloPainter`.
pub struct AeonTreeSession {
    pub tree: AeonTree,
    pub layout_engine: LayoutEngine,
    pub painter: VelloPainter,
    pub theme: AeonTheme,
    pub mode: AeonMode,
    pub tokens: ThemeTokens,
    pub layout: ComputedLayout,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub scale_factor: f32,
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub modifiers: Modifiers,
    click_tracker: crate::selection::ClickTracker,
    active_drag: Option<crate::selection::ActiveSelectionDrag>,
    /// When `true` (default), hover changes mark layout dirty so CSS `:hover` rules re-resolve.
    /// Set to `false` for paint-only hover updates with zero Taffy/Parley/CSS relayout.
    pub relayout_on_hover: bool,
    motion: crate::motion::MotionEngine,
    target_styles: HashMap<NodeId, crate::style::Style>,
    motion_epoch: std::time::Instant,
    motion_clock_override: Option<f64>,
    ime_owner: ImeOwner,
    autofocused: HashSet<NodeId>,
    clipboard_reader: Option<Box<dyn FnMut() -> Option<String>>>,
    clipboard_writer: Option<Box<dyn FnMut(String)>>,
    clipboard_provider: Option<Arc<dyn ClipboardProvider>>,
    relayout_since_paint: bool,
}

impl AeonTreeSession {
    /// Create an empty pure-tree session with the given logical viewport dimensions.
    pub fn new(viewport_width: f32, viewport_height: f32) -> Self {
        let tree = AeonTree::new();
        let (theme, mode) = active_theme_from_nodes(&tree.nodes, tree.root);
        let tokens = tokens_for(theme, mode);
        Self {
            tree,
            layout_engine: LayoutEngine::new(),
            painter: VelloPainter::new(),
            theme,
            mode,
            tokens,
            layout: ComputedLayout::default(),
            viewport_width: viewport_width.max(1.0),
            viewport_height: viewport_height.max(1.0),
            scale_factor: 1.0,
            cursor_x: 0.0,
            cursor_y: 0.0,
            modifiers: Modifiers::empty(),
            click_tracker: crate::selection::ClickTracker::default(),
            active_drag: None,
            relayout_on_hover: true,
            motion: crate::motion::MotionEngine::default(),
            target_styles: HashMap::new(),
            motion_epoch: std::time::Instant::now(),
            motion_clock_override: None,
            ime_owner: ImeOwner::Disabled,
            autofocused: HashSet::new(),
            clipboard_reader: None,
            clipboard_writer: None,
            clipboard_provider: None,
            relayout_since_paint: false,
        }
    }

    /// Override OS clipboard reading (primarily for deterministic headless tests).
    pub fn set_clipboard_reader<F: FnMut() -> Option<String> + 'static>(&mut self, reader: F) {
        self.clipboard_reader = Some(Box::new(reader));
    }

    /// Override OS clipboard writing (primarily for deterministic headless tests).
    pub fn set_clipboard_writer<F: FnMut(String) + 'static>(&mut self, writer: F) {
        self.clipboard_writer = Some(Box::new(writer));
    }

    /// Attach a pluggable [`ClipboardProvider`] for this session (e.g. Android `ClipboardManager`
    /// or iOS `UIPasteboard`).
    pub fn set_clipboard_provider(&mut self, provider: Arc<dyn ClipboardProvider>) {
        self.clipboard_provider = Some(provider);
    }

    /// Update live platform safe-area and soft-keyboard insets, triggering CSS `env(...)`
    /// re-resolution and Taffy relayout when changed.
    pub fn set_viewport_insets(&mut self, insets: ViewportInsets) -> bool {
        let clean = insets.sanitized();
        if self.layout_engine.css_environment.insets == clean {
            return false;
        }
        self.layout_engine.css_environment.insets = clean;
        self.tree.dirty_layout = true;
        self.tree.dirty_paint = true;
        self.painter.mark_dirty();
        true
    }

    /// Returns the currently active platform safe-area and soft-keyboard insets.
    pub fn viewport_insets(&self) -> ViewportInsets {
        self.layout_engine.css_environment.insets
    }

    /// Configure whether the device supports fine hover pointers (`false` on touch-first mobile).
    pub fn set_hover_capable(&mut self, hover: bool) {
        if self.layout_engine.css_environment.hover != hover {
            self.layout_engine.css_environment.hover = hover;
            if !hover && self.tree.hovered.is_some() {
                self.tree.set_hover(None);
            }
            self.tree.dirty_layout = true;
            self.tree.dirty_paint = true;
            self.painter.mark_dirty();
        }
    }

    /// Returns a [`SoftKeyboardRequest`] when an editable text control is currently focused.
    pub fn soft_keyboard_request(&self) -> Option<SoftKeyboardRequest> {
        let target = self.editable_focus()?;
        let node = self.tree.get(target)?;
        Some(SoftKeyboardRequest {
            target,
            input_type: node.input_type_hint(),
            cursor_rect: self.ime_cursor_rect(target),
            multiline: node.tag() == Some("textarea"),
        })
    }

    fn read_clipboard_text(&mut self) -> Option<String> {
        if let Some(reader) = self.clipboard_reader.as_mut() {
            reader()
        } else if let Some(provider) = &self.clipboard_provider {
            provider.read_text().filter(|s| !s.is_empty())
        } else {
            crate::clipboard::read_os_clipboard_text()
        }
    }

    fn write_clipboard_text(&mut self, text: &str) {
        if let Some(writer) = self.clipboard_writer.as_mut() {
            writer(text.to_string());
        } else if let Some(provider) = &self.clipboard_provider {
            provider.write_text(text);
        } else {
            crate::clipboard::write_os_clipboard_text(text);
        }
    }

    /// Paste raw text into the currently focused editable text input or textarea.
    pub fn paste_text(&mut self, raw: &str) -> Vec<NativeEvent> {
        let Some(node_id) = self.editable_focus() else {
            return Vec::new();
        };
        let is_textarea = self
            .tree
            .get(node_id)
            .is_some_and(|n| n.tag() == Some("textarea"));
        let sanitized = crate::clipboard::sanitize_pasted_text(raw, is_textarea);
        if sanitized.is_empty() {
            return Vec::new();
        }
        let updated_value = if let Some(node) = self.tree.get_mut(node_id) {
            node.delete_selection();
            let pos = clamp_char_boundary(&node.input_value, node.caret_pos);
            node.input_value.insert_str(pos, &sanitized);
            node.caret_pos = pos + sanitized.len();
            node.input_value.clone()
        } else {
            return Vec::new();
        };
        self.tree.dirty_layout = true;
        self.tree.mark_paint_dirty(node_id);
        vec![
            NativeEvent::Input {
                target: node_id,
                value: updated_value.clone(),
            },
            NativeEvent::Change {
                target: node_id,
                value: updated_value,
            },
        ]
    }

    /// Paste from the active clipboard provider into the currently focused editable control.
    pub fn paste_from_clipboard(&mut self) -> Vec<NativeEvent> {
        let Some(raw) = self.read_clipboard_text() else {
            return Vec::new();
        };
        self.paste_text(&raw)
    }

    /// Return the currently selected text from either the focused non-password input
    /// or the active static document text selection.
    pub fn selected_text(&self) -> Option<String> {
        if let Some(node_id) = self.tree.focused {
            if let Some(sel) = self
                .tree
                .get(node_id)
                .filter(|n| n.is_text_input() && !n.is_password())
                .and_then(|n| n.selected_text().map(str::to_owned))
            {
                return Some(sel);
            }
        }
        self.tree.selected_document_text()
    }

    /// Copy the current non-password input or static document text selection to the active clipboard provider.
    pub fn copy_selection(&mut self) -> Option<String> {
        let selected = self.selected_text()?;
        self.write_clipboard_text(&selected);
        Some(selected)
    }

    /// Clear any active pointer selection drag and multi-click state (e.g. on window blur).
    pub(crate) fn cancel_selection_drag(&mut self) {
        self.active_drag = None;
        self.click_tracker.reset();
    }

    /// Cut the current non-password text selection from the focused editable control.
    pub fn cut_selection(&mut self) -> Vec<NativeEvent> {
        let Some(node_id) = self.editable_focus() else {
            return Vec::new();
        };
        let selected = self
            .tree
            .get(node_id)
            .filter(|n| !n.is_password())
            .and_then(|n| n.selected_text().map(str::to_owned));
        let Some(sel) = selected else {
            return Vec::new();
        };
        self.write_clipboard_text(&sel);
        let updated_value = if let Some(node) = self.tree.get_mut(node_id) {
            if !node.delete_selection() {
                return Vec::new();
            }
            node.input_value.clone()
        } else {
            return Vec::new();
        };
        self.tree.dirty_layout = true;
        self.tree.mark_paint_dirty(node_id);
        vec![
            NativeEvent::Input {
                target: node_id,
                value: updated_value.clone(),
            },
            NativeEvent::Change {
                target: node_id,
                value: updated_value,
            },
        ]
    }

    /// Configure `prefers-reduced-motion` for both CSS media queries and native transitions/animations.
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        if self.layout_engine.css_environment.reduced_motion != reduced {
            self.layout_engine.css_environment.reduced_motion = reduced;
            self.tree.dirty_layout = true;
            self.tree.dirty_paint = true;
            self.painter.mark_dirty();
        }
    }

    /// Returns `true` when `prefers-reduced-motion` is enabled.
    pub fn reduced_motion(&self) -> bool {
        self.layout_engine.css_environment.reduced_motion
    }

    /// Returns `true` when at least one node has an active CSS transition or animation.
    pub fn has_active_motion(&self) -> bool {
        self.motion.has_active()
    }

    /// Advance active transitions and animations deterministically to `now_secs`
    /// (useful for headless tests and custom clocks). Returns `true` if still animating.
    pub fn advance_motion(&mut self, now_secs: f64) -> bool {
        self.motion_clock_override = Some(now_secs);
        if self.tree.dirty_layout {
            self.relayout();
            return self.motion.has_active();
        }
        let mut styles = self.target_styles.clone();
        let reduced = self.layout_engine.css_environment.reduced_motion;
        let active_style = self.motion.apply(&mut styles, now_secs, reduced);
        for (id, style) in styles {
            if let Some(node) = self.layout.nodes.get_mut(&id) {
                node.style = style;
            }
        }
        let active_carousel = self.motion.apply_carousels(
            &self.layout.text_carousels,
            &mut self.layout.carousel_offsets,
            now_secs,
            reduced,
        );
        self.tree.dirty_paint = true;
        self.painter.mark_dirty();
        active_style || active_carousel
    }

    /// Advance active transitions and animations using the session's monotonic clock.
    pub fn advance_motion_live(&mut self) -> bool {
        self.motion_clock_override = None;
        let now = self.motion_epoch.elapsed().as_secs_f64();
        let mut styles = self.target_styles.clone();
        let reduced = self.layout_engine.css_environment.reduced_motion;
        let active_style = self.motion.apply(&mut styles, now, reduced);
        for (id, style) in styles {
            if let Some(node) = self.layout.nodes.get_mut(&id) {
                node.style = style;
            }
        }
        let active_carousel = self.motion.apply_carousels(
            &self.layout.text_carousels,
            &mut self.layout.carousel_offsets,
            now,
            reduced,
        );
        let active = active_style || active_carousel;
        if active {
            self.tree.dirty_paint = true;
            self.painter.mark_dirty();
        }
        active
    }

    /// Configure whether the built-in Aeon UI default stylesheet is prepended before author `<style>` rules.
    pub fn set_default_stylesheet(&mut self, mode: crate::css::DefaultStylesheet) {
        if self.layout_engine.default_stylesheet() != mode {
            self.layout_engine.set_default_stylesheet(mode);
            self.tree.dirty_layout = true;
            self.tree.dirty_paint = true;
        }
    }

    /// Project a fresh [`AeonTree`] via [`TreeBuilder`], preserving focus, caret, IME preedit,
    /// and scroll offsets for elements that retain a matching `id` attribute across rebuilds.
    pub fn rebuild(&mut self, build: impl FnOnce(&mut TreeBuilder<'_>, NodeId)) {
        let saved_focus = self.tree.focused.and_then(|id| {
            let node = self.tree.get(id)?;
            let html_id = node.attr("id")?.to_owned();
            Some((html_id, node.caret_pos, node.selection_anchor, node.preedit.clone(), node.focus_visible))
        });
        let saved_modality = self.tree.focus_modality;
        let had_ime = matches!(self.ime_owner, ImeOwner::Enabled(_));
        let mut saved_scrolls: HashMap<String, (f32, f32)> = HashMap::new();
        for node in self.tree.nodes.iter().flatten() {
            if node.scroll.scroll_x.abs() > f32::EPSILON
                || node.scroll.scroll_y.abs() > f32::EPSILON
            {
                if let Some(html_id) = node.attr("id") {
                    saved_scrolls.insert(
                        html_id.to_owned(),
                        (node.scroll.scroll_x, node.scroll.scroll_y),
                    );
                }
            }
        }

        self.tree = AeonTree::new();
        self.active_drag = None;
        self.click_tracker.reset();
        self.ime_owner = ImeOwner::Disabled;
        self.autofocused.clear();

        let root = self.tree.root;
        {
            let mut builder = TreeBuilder::new(&mut self.tree);
            build(&mut builder, root);
        }

        if let Some((html_id, caret_pos, selection_anchor, preedit, focus_visible)) = saved_focus {
            if let Some(new_id) = self.tree.find_by_id(&html_id) {
                if self.tree.get(new_id).is_some_and(NodeData::is_focusable) {
                    self.tree.focused = Some(new_id);
                    self.tree.focus_modality = saved_modality;
                    if let Some(node) = self.tree.get_mut(new_id) {
                        node.focused = true;
                        node.focus_visible = focus_visible;
                        if node.is_text_input() {
                            node.caret_pos = clamp_char_boundary(&node.input_value, caret_pos);
                            node.selection_anchor = selection_anchor
                                .map(|a| clamp_char_boundary(&node.input_value, a))
                                .filter(|&a| a != node.caret_pos);
                            node.preedit = preedit;
                        }
                    }
                    if had_ime && self.editable_focus() == Some(new_id) {
                        self.ime_owner = ImeOwner::Enabled(new_id);
                    }
                }
            }
        }

        for (html_id, (sx, sy)) in saved_scrolls {
            if let Some(new_id) = self.tree.find_by_id(&html_id) {
                if let Some(node) = self.tree.get_mut(new_id) {
                    node.scroll.scroll_x = sx;
                    node.scroll.scroll_y = sy;
                }
            }
        }

        self.sync_autofocus();
        self.relayout();
    }

    /// Update the logical viewport size and mark layout/paint dirty if changed.
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        if !width.is_finite() || !height.is_finite() {
            return;
        }
        let w = width.max(1.0);
        let h = height.max(1.0);
        if (self.viewport_width - w).abs() > f32::EPSILON
            || (self.viewport_height - h).abs() > f32::EPSILON
        {
            self.viewport_width = w;
            self.viewport_height = h;
            self.tree.dirty_layout = true;
            self.tree.dirty_paint = true;
        }
    }

    /// Update the physical HiDPI scale factor used for anti-aliased image mip selection.
    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        if !scale_factor.is_finite() || scale_factor <= 0.0 {
            return;
        }
        let sf = scale_factor.max(0.25);
        if (self.scale_factor - sf).abs() > 0.001 {
            self.scale_factor = sf;
            if self.layout_engine.set_scale_factor(sf) {
                self.tree.dirty_layout = true;
            }
            self.tree.dirty_paint = true;
            self.painter.mark_dirty();
        }
    }

    /// Raster image mip dimensions `(node_id, width, height)` emitted during the last paint.
    pub fn painted_images(&self) -> &[(NodeId, u32, u32)] {
        self.painter.painted_images()
    }

    /// Recompute layout and repaint if dirty. Returns `true` if repainted.
    pub fn sync(&mut self) -> bool {
        if let ImeOwner::Enabled(owner) = self.ime_owner {
            if self.editable_focus() != Some(owner) {
                self.cancel_ime();
            }
        }
        self.sync_autofocus();
        if self.tree.dirty_layout {
            self.relayout();
        }
        if self.tree.validate_focus(Some(&self.layout)).is_some() {
            self.cancel_ime();
        }
        if self.tree.dirty_paint || self.painter.is_dirty() {
            self.paint_scene();
            return true;
        }
        false
    }

    /// Recompute active theme tokens, Taffy/Parley layout, and clamped scroll bounds.
    pub fn relayout(&mut self) {
        let (theme, mode) = active_theme_from_nodes(&self.tree.nodes, self.tree.root);
        self.theme = theme;
        self.mode = mode;
        self.tokens = tokens_for(theme, mode);
        self.layout_engine.compute_into(
            &self.tree.nodes,
            self.tree.root,
            self.viewport_width,
            self.viewport_height,
            &self.tokens,
            &mut self.layout,
        );
        self.target_styles = self
            .layout
            .nodes
            .iter()
            .map(|(&id, c)| (id, c.style.clone()))
            .collect();
        let now = self
            .motion_clock_override
            .unwrap_or_else(|| self.motion_epoch.elapsed().as_secs_f64());
        let mut animated = self.target_styles.clone();
        let reduced = self.layout_engine.css_environment.reduced_motion;
        self.motion.apply(&mut animated, now, reduced);
        for (id, style) in animated {
            if let Some(node) = self.layout.nodes.get_mut(&id) {
                node.style = style;
            }
        }
        self.motion.apply_carousels(
            &self.layout.text_carousels,
            &mut self.layout.carousel_offsets,
            now,
            reduced,
        );
        sync_scroll_bounds(&mut self.tree, &mut self.layout);
        self.tree.dirty_layout = false;
        self.tree.dirty_paint = true;
        self.relayout_since_paint = true;
        self.painter.mark_dirty();
    }

    /// Paint the current laid-out tree into the internal `vello::Scene` and return it.
    /// Uses GPUI-inspired incremental dirty-region repainting to reuse unchanged subtrees.
    pub fn paint_scene(&mut self) -> &vello::Scene {
        if self.tree.dirty_layout {
            self.relayout();
        }
        if self.tree.dirty_paint || self.painter.is_dirty() {
            self.tree.dirty_paint = false;
            let (full_dirty, dirty_nodes) = self.tree.take_dirty_paint_nodes();
            let verify_all = self.relayout_since_paint;
            self.relayout_since_paint = false;
            self.painter.paint_incremental(
                &self.tree.nodes,
                self.tree.root,
                &self.layout,
                &self.tokens,
                self.scale_factor,
                &dirty_nodes,
                full_dirty,
                verify_all,
            );
        }
        self.painter.scene()
    }

    /// Hit-test viewport coordinates against the current computed layout.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<NodeId> {
        hit_test(&self.tree.nodes, &self.layout, self.tree.root, x, y)
    }

    /// Look up a live node by HTML `id` attribute.
    pub fn node_by_id(&self, html_id: &str) -> Option<&NodeData> {
        let id = self.tree.find_by_id(html_id)?;
        self.tree.get(id)
    }

    /// Look up computed layout geometry for the first node matching HTML `id`.
    pub fn layout_of_id(&self, html_id: &str) -> Option<&ComputedNode> {
        let id = self.tree.find_by_id(html_id)?;
        self.layout.get(id)
    }

    /// Editable native focus, used to configure the OS input method.
    pub fn editable_focus(&self) -> Option<NodeId> {
        self.tree.focused.filter(|&id| {
            self.tree
                .get(id)
                .is_some_and(|node| node.is_text_input() && !node.is_disabled() && !node.is_read_only())
        })
    }

    /// Cancel IME composition without committing.
    pub fn cancel_ime(&mut self) {
        if let ImeOwner::Enabled(owner) = self.ime_owner {
            let had_preedit = self
                .tree
                .get_mut(owner)
                .is_some_and(|node| node.preedit.take().is_some());
            if had_preedit {
                self.tree.dirty_layout = true;
                self.tree.mark_paint_dirty(owner);
            }
        }
        self.ime_owner = ImeOwner::Disabled;
    }

    /// Move keyboard focus to `target` (or clear it when `None`), returning `Blur`/`Focus` events.
    pub fn focus_node(&mut self, target: Option<NodeId>) -> Vec<NativeEvent> {
        let resolved = target.filter(|&id| self.tree.get(id).is_some_and(NodeData::is_focusable));
        let events = self.update_focus(resolved);
        if let Some(fid) = resolved {
            if let Some(node) = self.tree.get_mut(fid) {
                if node.is_text_input() {
                    node.caret_pos = node.input_value.len();
                }
            }
        }
        self.sync();
        events
    }

    /// Programmatically focus the first focusable node whose HTML `id` equals `html_id`.
    pub fn focus_by_id(&mut self, html_id: &str) -> Option<NodeId> {
        let id = self.tree.find_by_id(html_id)?;
        let _ = self.focus_node(Some(id));
        (self.tree.focused == Some(id)).then_some(id)
    }

    /// Clear keyboard focus.
    pub fn blur(&mut self) {
        let _ = self.focus_node(None);
    }

    /// Cycle keyboard focus forward (`reverse == false`) or backward (`reverse == true`),
    /// respecting any active modal focus trap (`aria-modal="true"` or `data-aeon-focus-trap="true"`).
    pub fn cycle_focus(&mut self, reverse: bool) -> (Option<NodeId>, Vec<NativeEvent>) {
        let scope_root = self
            .tree
            .active_focus_trap_root_with_layout(&self.layout)
            .unwrap_or(self.tree.root);
        let order = self.tree.focusable_order_with_layout(scope_root, &self.layout);
        if order.is_empty() {
            let events = self.update_focus(None);
            return (None, events);
        }
        let next = match self.tree.focused.and_then(|f| order.iter().position(|&id| id == f)) {
            Some(idx) if reverse => order[(idx + order.len() - 1) % order.len()],
            Some(idx) => order[(idx + 1) % order.len()],
            None if reverse => *order.last().unwrap(),
            None => order[0],
        };
        let events = self.update_focus(Some(next));
        (Some(next), events)
    }

    /// Build a deterministic layout-box and interaction-state dump of the current session.
    pub fn dump_layout(&mut self) -> LayoutDump {
        self.sync();
        LayoutDump::from_tree_session(self)
    }

    /// Project the current laid-out tree and statechart attributes into an AccessKit [`accesskit::TreeUpdate`].
    pub fn accessibility_tree(&mut self, title: &str) -> accesskit::TreeUpdate {
        self.sync();
        crate::a11y::build_tree_update(&self.tree, &self.layout, title, self.scale_factor)
    }

    /// Apply an OS assistive-technology [`accesskit::ActionRequest`] directly to this session.
    pub fn dispatch_accesskit_action(&mut self, request: &accesskit::ActionRequest) -> Vec<NativeEvent> {
        let Some(action) = crate::a11y::translate_action_request(request) else {
            return Vec::new();
        };
        match action {
            crate::a11y::A11yAction::Focus(target) => self.focus_node(Some(target)),
            crate::a11y::A11yAction::Blur(target) => {
                if self.tree.focused == Some(target) {
                    self.focus_node(None)
                } else {
                    Vec::new()
                }
            }
            crate::a11y::A11yAction::Click(target) => {
                if self.tree.get(target).is_none_or(NodeData::is_disabled) {
                    return Vec::new();
                }
                let (x, y) = self.node_center(target);
                let ancestors = self.tree.ancestors(target);
                let mut events = vec![NativeEvent::Click {
                    target,
                    ancestors,
                    x,
                    y,
                }];
                events.extend(self.apply_click_default(target));
                self.sync();
                events
            }
            crate::a11y::A11yAction::SetValue { target, value } => {
                let editable = self
                    .tree
                    .get(target)
                    .is_some_and(|n| n.is_text_input() && !n.is_disabled() && !n.is_read_only());
                if !editable {
                    return Vec::new();
                }
                if let Some(node) = self.tree.get_mut(target) {
                    node.input_value = value.clone();
                    node.caret_pos = node.input_value.len();
                    node.preedit = None;
                }
                self.tree.dirty_layout = true;
                self.tree.mark_paint_dirty(target);
                self.sync();
                vec![NativeEvent::Input { target, value }]
            }
            crate::a11y::A11yAction::Scroll { target, dx, dy } => {
                let (x, y) = self.node_center(target);
                let (_, events) = self.dispatch_wheel(x, y, dx, dy);
                self.sync();
                events
            }
        }
    }

    /// Serialize the current layout-box and interaction-state dump to deterministic compact JSON.
    pub fn dump_layout_json(&mut self) -> String {
        self.dump_layout().to_json()
    }

    /// Render the current session offscreen into an RGBA8 [`RenderedFrame`].
    pub fn render_to_rgba(&mut self) -> Result<RenderedFrame, HeadlessRenderError> {
        let mut renderer = HeadlessRenderer::new()?;
        renderer.render_tree_session(self, HeadlessRenderOptions::default())
    }

    /// Render the current session offscreen and encode deterministic PNG bytes.
    pub fn render_to_png(&mut self) -> Result<Vec<u8>, HeadlessRenderError> {
        let mut renderer = HeadlessRenderer::new()?;
        renderer.render_tree_session_png(self, HeadlessRenderOptions::default())
    }

    /// Render the current session offscreen and write a deterministic PNG file to `path`.
    pub fn save_png(&mut self, path: impl AsRef<Path>) -> Result<(), HeadlessRenderError> {
        let bytes = self.render_to_png()?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    /// Update hover state and active pointer text selection drag at `(x, y)` without running `VirtualDom`.
    pub fn dispatch_pointer_move(&mut self, x: f32, y: f32) -> PointerMoveOutcome {
        self.cursor_x = x;
        self.cursor_y = y;
        let prev = self.tree.hovered;
        let next = self.hit_test(x, y);
        let hover_changed = prev != next;
        if hover_changed {
            if self.relayout_on_hover {
                self.tree.set_hover(next);
            } else {
                if let Some(old) = prev {
                    if let Some(node) = self.tree.get_mut(old) {
                        node.hovered = false;
                    }
                    self.tree.mark_paint_dirty(old);
                }
                if let Some(new_id) = next {
                    if let Some(node) = self.tree.get_mut(new_id) {
                        node.hovered = true;
                    }
                    self.tree.mark_paint_dirty(new_id);
                }
                self.tree.hovered = next;
                self.painter.mark_dirty();
            }
        }
        let selection_changed = self.update_selection_drag(x, y);
        PointerMoveOutcome {
            hovered: next,
            changed: hover_changed || selection_changed,
        }
    }

    /// Dispatch a pointer button press, updating active/focus state, selection, and drag-region detection.
    pub fn dispatch_pointer_down(
        &mut self,
        x: f32,
        y: f32,
        button: PointerButton,
    ) -> (PointerDownOutcome, Vec<NativeEvent>) {
        self.cursor_x = x;
        self.cursor_y = y;
        let hit = self.hit_test(x, y);
        let should_drag_window =
            button == PointerButton::Primary && hit.is_some_and(|id| self.is_drag_target(id));

        self.tree.set_active(hit);
        let prev_focused = self.tree.focused;
        let focus_target = hit.and_then(|id| self.nearest_focusable(id));
        let mut events = self.update_focus_with_modality(focus_target, crate::types::FocusModality::Pointer);

        if button != PointerButton::Primary || should_drag_window {
            self.active_drag = None;
            self.click_tracker.reset();
        } else if let Some(fid) = focus_target.filter(|&id| {
            self.tree
                .get(id)
                .is_some_and(|n| n.is_text_input() && !n.is_disabled())
        }) {
            self.tree.clear_document_selection();
            self.handle_input_pointer_down(fid, prev_focused == Some(fid), x, y);
            if self.editable_focus() == Some(fid)
                && self.layout_engine.css_environment.insets.keyboard.bottom > 0.0
            {
                events.extend(self.scroll_node_into_view(fid));
            }
        } else {
            self.handle_document_pointer_down(hit, x, y);
        }
        if !should_drag_window {
            events.push(NativeEvent::PointerDown {
                target: hit,
                button,
                x,
                y,
            });
        }
        (
            PointerDownOutcome {
                hit,
                focused: self.tree.focused,
                should_drag_window,
            },
            events,
        )
    }

    fn handle_input_pointer_down(&mut self, fid: NodeId, was_focused: bool, x: f32, y: f32) {
        let placed = self.tree.get(fid).and_then(|node| {
            let computed = self.layout.get(fid)?;
            let text_layout = self.layout.text_layouts.get(&fid)?;
            crate::input::caret_pos_from_point(node, computed, text_layout, x, y)
        });
        let shift = self.modifiers.contains(Modifiers::SHIFT);
        crate::selection::handle_input_pointer_down(
            &mut self.tree,
            &mut self.click_tracker,
            &mut self.active_drag,
            shift,
            fid,
            was_focused,
            placed,
            x,
            y,
        );
    }

    fn handle_document_pointer_down(&mut self, hit: Option<NodeId>, x: f32, y: f32) {
        let shift = self.modifiers.contains(Modifiers::SHIFT);
        crate::selection::handle_document_pointer_down(
            &mut self.tree,
            &self.layout,
            &mut self.click_tracker,
            &mut self.active_drag,
            shift,
            hit,
            x,
            y,
        );
    }

    fn update_selection_drag(&mut self, x: f32, y: f32) -> bool {
        crate::selection::update_selection_drag(
            &mut self.tree,
            &self.layout,
            &mut self.active_drag,
            x,
            y,
        )
    }

    /// Begin a pointer button release, returning `(hit, is_click, pointer_up_event)`.
    pub(crate) fn begin_pointer_up(
        &mut self,
        x: f32,
        y: f32,
        button: PointerButton,
    ) -> (Option<NodeId>, bool, NativeEvent) {
        self.cursor_x = x;
        self.cursor_y = y;
        let suppress_click = if button == PointerButton::Primary {
            crate::selection::finish_selection_drag(
                &self.tree,
                &mut self.click_tracker,
                &mut self.active_drag,
            )
        } else {
            false
        };
        let hit = self.hit_test(x, y);
        let was_active = self.tree.active;
        self.tree.set_active(None);

        let is_click = if let Some(hit_id) = hit {
            button == PointerButton::Primary
                && !suppress_click
                && was_active.is_some_and(|act| {
                    act == hit_id || self.share_interactive_ancestor(act, hit_id)
                })
                && !self.is_in_disabled_subtree(hit_id)
        } else {
            false
        };

        (
            hit,
            is_click,
            NativeEvent::PointerUp {
                target: hit,
                button,
                x,
                y,
            },
        )
    }

    /// Execute default native click actions (checkbox/radio toggle, `<label>` activation, `<form>` submit).
    pub(crate) fn apply_click_default(&mut self, hit: NodeId) -> Vec<NativeEvent> {
        let ancestors = self.tree.ancestors(hit);
        for &id in &ancestors {
            if self.tree.get(id).is_some_and(NodeData::is_disabled) {
                return Vec::new();
            }
        }

        let label = ancestors
            .iter()
            .copied()
            .find(|&id| self.tree.get(id).is_some_and(|n| n.tag() == Some("label")));
        let control = ancestors
            .iter()
            .copied()
            .find(|&id| self.tree.get(id).is_some_and(|n| n.tag() == Some("input")))
            .or_else(|| {
                label.and_then(|label_id| {
                    let target = self.tree.get(label_id).and_then(|n| n.attr("for"));
                    self.tree
                        .nodes
                        .iter()
                        .flatten()
                        .find(|n| {
                            n.tag() == Some("input")
                                && match target {
                                    Some(target) => n.attr("id") == Some(target),
                                    None => self.tree.ancestors(n.id).contains(&label_id),
                                }
                        })
                        .map(|n| n.id)
                })
            });
        if let Some(control) = control {
            let node = self.tree.get(control).unwrap();
            let kind = node.attr("type").unwrap_or("text").to_ascii_lowercase();
            if !node.is_disabled() && matches!(kind.as_str(), "radio" | "checkbox") {
                let checked = node.attrs.contains_key("checked");
                let name = node.attr("name").map(str::to_owned);
                let value = node.attr("value").unwrap_or("on").to_owned();
                if kind == "checkbox" || !checked {
                    let group_form = self.tree.ancestors(control).into_iter().find(|&id| {
                        self.tree.get(id).is_some_and(|n| n.tag() == Some("form"))
                    });
                    let peers: Vec<_> = if kind == "radio" && name.is_some() {
                        self.tree
                            .nodes
                            .iter()
                            .flatten()
                            .filter(|n| {
                                n.tag() == Some("input")
                                    && n.attr("type") == Some("radio")
                                    && n.attr("name") == name.as_deref()
                                    && self.tree.ancestors(n.id).into_iter().find(|&id| {
                                        self.tree.get(id).is_some_and(|n| n.tag() == Some("form"))
                                    }) == group_form
                            })
                            .map(|n| n.id)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    for id in peers {
                        if let Some(node) = self.tree.get_mut(id) {
                            node.attrs.remove("checked");
                        }
                    }
                    if let Some(node) = self.tree.get_mut(control) {
                        if kind == "checkbox" && checked {
                            node.attrs.remove("checked");
                        } else {
                            node.attrs.insert("checked".into(), "true".into());
                        }
                    }
                    self.tree.dirty_layout = true;
                    self.tree.dirty_paint = true;
                    return vec![
                        NativeEvent::Input {
                            target: control,
                            value: value.clone(),
                        },
                        NativeEvent::Change {
                            target: control,
                            value,
                        },
                    ];
                }
                return Vec::new();
            }
        }

        let submitter = ancestors.iter().copied().find(|&id| {
            self.tree
                .get(id)
                .is_some_and(|n| n.tag() == Some("button") || n.tag() == Some("input"))
        });
        let form = submitter.and_then(|id| {
            let node = self.tree.get(id)?;
            let is_submit = match node.tag() {
                Some("button") => node.attr("type").is_none_or(|t| t.eq_ignore_ascii_case("submit")),
                Some("input") => node.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("submit")),
                _ => false,
            };
            if !is_submit {
                return None;
            }
            self.tree
                .ancestors(id)
                .into_iter()
                .find(|&ancestor| self.tree.get(ancestor).is_some_and(|n| n.tag() == Some("form")))
        });
        if let Some(form_id) = form {
            return vec![NativeEvent::Submit {
                target: form_id,
                value: String::new(),
            }];
        }
        Vec::new()
    }

    /// Pure-geometry touch drag / momentum scroll fast path: translates descendant viewport
    /// boxes and repaints without rebuilding CSS/Taffy/Parley or introducing hover state.
    pub fn dispatch_touch_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> (bool, Vec<NativeEvent>) {
        let Some(hit) = self.hit_test(x, y) else {
            return (false, Vec::new());
        };
        let mut scrolled = false;
        let mut events = Vec::new();
        for scroller_id in self.tree.ancestors(hit) {
            let mut new_scroll = None;
            if let Some(node) = self.tree.get_mut(scroller_id) {
                let old_x = node.scroll.scroll_x;
                let old_y = node.scroll.scroll_y;
                node.scroll.scroll_x -= dx;
                node.scroll.scroll_y -= dy;
                node.scroll.clamp();
                if (node.scroll.scroll_x - old_x).abs() > f32::EPSILON
                    || (node.scroll.scroll_y - old_y).abs() > f32::EPSILON
                {
                    scrolled = true;
                    let shift_x = old_x - node.scroll.scroll_x;
                    let shift_y = old_y - node.scroll.scroll_y;
                    new_scroll = Some((node.scroll.scroll_x, node.scroll.scroll_y, shift_x, shift_y));
                }
            }
            if let Some((sx, sy, shift_x, shift_y)) = new_scroll {
                self.layout
                    .translate_scroll(&self.tree.nodes, scroller_id, shift_x, shift_y);
                self.tree.mark_paint_dirty(scroller_id);
                events.push(NativeEvent::Scroll {
                    target: scroller_id,
                    scroll_x: sx,
                    scroll_y: sy,
                });
                break;
            }
        }
        (scrolled, events)
    }

    /// Scroll ancestor scroll containers using pure geometry so `node_id` sits cleanly
    /// inside the visible band unobstructed by `ViewportInsets::safe_area` and `keyboard`.
    pub fn scroll_node_into_view(&mut self, node_id: NodeId) -> Vec<NativeEvent> {
        if self.layout.get(node_id).is_none() {
            return Vec::new();
        }
        let insets = self.layout_engine.css_environment.insets;
        let vp_top = insets.safe_area.top;
        let vp_bottom = (self.viewport_height - insets.keyboard.bottom.max(insets.safe_area.bottom))
            .max(vp_top + 1.0);
        let vp_left = insets.safe_area.left;
        let vp_right = (self.viewport_width - insets.keyboard.right.max(insets.safe_area.right))
            .max(vp_left + 1.0);

        let mut events = Vec::new();
        for scroller_id in self.tree.ancestors(node_id).into_iter().skip(1) {
            let Some(scroller_rect) = self.layout.get(scroller_id).map(|c| c.abs_rect) else {
                continue;
            };
            let Some(target_rect) = self.layout.get(node_id).map(|c| c.abs_rect) else {
                break;
            };
            let (can_scroll_x, can_scroll_y) = self
                .tree
                .get(scroller_id)
                .map_or((false, false), |n| {
                    (n.scroll.max_scroll_x() > 0.0, n.scroll.max_scroll_y() > 0.0)
                });
            if !can_scroll_x && !can_scroll_y {
                continue;
            }
            let vis_top = scroller_rect.y.max(vp_top);
            let vis_bottom = (scroller_rect.y + scroller_rect.height).min(vp_bottom);
            let vis_left = scroller_rect.x.max(vp_left);
            let vis_right = (scroller_rect.x + scroller_rect.width).min(vp_right);
            let margin_y = ((vis_bottom - vis_top) * 0.2).clamp(0.0, 16.0);
            let margin_x = ((vis_right - vis_left) * 0.2).clamp(0.0, 16.0);
            let safe_top = vis_top + margin_y;
            let safe_bottom = (vis_bottom - margin_y).max(safe_top);
            let safe_left = vis_left + margin_x;
            let safe_right = (vis_right - margin_x).max(safe_left);

            let mut delta_scroll_y = 0.0f32;
            if can_scroll_y {
                let t_top = target_rect.y;
                let t_bottom = target_rect.y + target_rect.height;
                if t_bottom > safe_bottom {
                    delta_scroll_y = t_bottom - safe_bottom;
                } else if t_top < safe_top {
                    delta_scroll_y = t_top - safe_top;
                }
            }
            let mut delta_scroll_x = 0.0f32;
            if can_scroll_x {
                let t_left = target_rect.x;
                let t_right = target_rect.x + target_rect.width;
                if t_right > safe_right {
                    delta_scroll_x = t_right - safe_right;
                } else if t_left < safe_left {
                    delta_scroll_x = t_left - safe_left;
                }
            }
            if delta_scroll_x.abs() <= f32::EPSILON && delta_scroll_y.abs() <= f32::EPSILON {
                continue;
            }
            let mut applied = None;
            if let Some(node) = self.tree.get_mut(scroller_id) {
                let old_x = node.scroll.scroll_x;
                let old_y = node.scroll.scroll_y;
                node.scroll.scroll_x += delta_scroll_x;
                node.scroll.scroll_y += delta_scroll_y;
                node.scroll.clamp();
                if (node.scroll.scroll_x - old_x).abs() > f32::EPSILON
                    || (node.scroll.scroll_y - old_y).abs() > f32::EPSILON
                {
                    applied = Some((
                        node.scroll.scroll_x,
                        node.scroll.scroll_y,
                        old_x - node.scroll.scroll_x,
                        old_y - node.scroll.scroll_y,
                    ));
                }
            }
            if let Some((sx, sy, shift_x, shift_y)) = applied {
                self.layout
                    .translate_scroll(&self.tree.nodes, scroller_id, shift_x, shift_y);
                self.tree.mark_paint_dirty(scroller_id);
                events.push(NativeEvent::Scroll {
                    target: scroller_id,
                    scroll_x: sx,
                    scroll_y: sy,
                });
            }
        }
        events
    }

    /// Scroll the currently focused editable text control above the soft keyboard if obscured.
    pub fn scroll_focused_input_into_view(&mut self) -> Vec<NativeEvent> {
        let Some(focused) = self.editable_focus() else {
            return Vec::new();
        };
        self.scroll_node_into_view(focused)
    }

    /// Pure-geometry wheel scroll fast path: translates descendant viewport boxes and repaints
    /// without rebuilding CSS, Taffy, or Parley.
    pub fn dispatch_wheel(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> (bool, Vec<NativeEvent>) {
        self.cursor_x = x;
        self.cursor_y = y;
        let Some(hit) = self.hit_test(x, y) else {
            return (false, Vec::new());
        };

        let mut scrolled = false;
        let mut events = Vec::new();
        for scroller_id in self.tree.ancestors(hit) {
            let mut new_scroll = None;
            if let Some(node) = self.tree.get_mut(scroller_id) {
                let old_x = node.scroll.scroll_x;
                let old_y = node.scroll.scroll_y;
                node.scroll.scroll_x -= dx;
                node.scroll.scroll_y -= dy;
                node.scroll.clamp();
                if (node.scroll.scroll_x - old_x).abs() > f32::EPSILON
                    || (node.scroll.scroll_y - old_y).abs() > f32::EPSILON
                {
                    scrolled = true;
                    let shift_x = old_x - node.scroll.scroll_x;
                    let shift_y = old_y - node.scroll.scroll_y;
                    new_scroll = Some((node.scroll.scroll_x, node.scroll.scroll_y, shift_x, shift_y));
                }
            }
            if let Some((sx, sy, shift_x, shift_y)) = new_scroll {
                self.layout
                    .translate_scroll(&self.tree.nodes, scroller_id, shift_x, shift_y);
                self.tree.mark_paint_dirty(scroller_id);
                events.push(NativeEvent::Scroll {
                    target: scroller_id,
                    scroll_x: sx,
                    scroll_y: sy,
                });
                break;
            }
        }
        events.push(NativeEvent::Wheel {
            target: hit,
            dx,
            dy,
            x,
            y,
            scrolled,
        });
        (scrolled, events)
    }

    /// Resolve the target node for a `KeyDown` event.
    pub fn key_down_target(&self) -> NodeId {
        self.tree
            .focused
            .or_else(|| self.global_keydown_target())
            .unwrap_or(self.tree.root)
    }

    /// Execute default native `KeyDown` behavior (Tab focus cycle, text editing, Enter/Space activation).
    /// Returns `(optional_click_activation_target, generated_events)`.
    pub(crate) fn apply_key_down_default(
        &mut self,
        key: &Key,
        code: Code,
        text: Option<&str>,
    ) -> (Option<NodeId>, Vec<NativeEvent>) {
        if self
            .tree
            .focused
            .and_then(|id| self.tree.get(id))
            .is_some_and(|node| node.preedit.is_some())
            && *key != Key::Tab
        {
            if *key == Key::Escape {
                self.cancel_ime();
            }
            return (None, Vec::new());
        }

        self.click_tracker.reset();
        if *key == Key::Tab {
            let reverse = self.modifiers.contains(Modifiers::SHIFT);
            let (_, events) = self.cycle_focus(reverse);
            return (None, events);
        }

        let focused_is_input = self.tree.focused.is_some_and(|fid| {
            self.tree
                .get(fid)
                .is_some_and(|n| n.is_text_input() && !n.is_disabled())
        });
        if focused_is_input {
            if let Some(focused_id) = self.tree.focused {
                let events = self.apply_text_input_key(focused_id, key, code, text);
                return (None, events);
            }
        }

        let ctrl_or_meta =
            self.modifiers.contains(Modifiers::CONTROL) || self.modifiers.contains(Modifiers::META);
        if crate::clipboard::is_copy_shortcut(self.modifiers, key, code) {
            if let Some(sel) = self.tree.selected_document_text() {
                self.write_clipboard_text(&sel);
            }
            return (None, Vec::new());
        }
        if matches!(key, Key::Character(s) if ctrl_or_meta && s.eq_ignore_ascii_case("a")) {
            let scope_root = self
                .tree
                .active_focus_trap_root_with_layout(&self.layout)
                .unwrap_or(self.tree.root);
            if let Some((start, end)) = crate::selection::all_selectable_text_range(
                &self.tree.nodes,
                &self.layout,
                scope_root,
            ) {
                self.tree.set_document_selection(
                    Some(crate::types::DocumentSelection { anchor: start, focus: end }),
                    Some(&self.layout),
                );
            }
            return (None, Vec::new());
        }
        if *key == Key::Escape && self.tree.has_document_selection() {
            self.tree.clear_document_selection();
            return (None, Vec::new());
        }

        let Some(focused_id) = self.tree.focused else {
            return (None, Vec::new());
        };

        if matches!(key, Key::Enter) || matches!(key, Key::Character(ch) if ch == " ") {
            let is_activatable = self.tree.get(focused_id).is_some_and(|n| {
                !n.is_disabled()
                    && (matches!(n.tag(), Some("button" | "a"))
                        || (n.tag() == Some("input")
                            && matches!(n.attr("type"), Some("checkbox" | "radio")))
                        || matches!(
                            n.attr("role"),
                            Some("button" | "switch" | "checkbox" | "tab" | "option" | "menuitem")
                        ))
            });
            if is_activatable {
                return (Some(focused_id), Vec::new());
            }
        }

        (None, Vec::new())
    }

    /// Exact logical caret rectangle for the active editable focus, used to anchor
    /// OS IME candidate windows.
    pub fn ime_cursor_rect(&self, node_id: NodeId) -> Option<crate::types::Rect> {
        let node = self.tree.get(node_id)?;
        let computed = self.layout.get(node_id)?;
        Some(crate::paint::caret_rect(
            node,
            computed,
            self.layout.text_layouts.get(&node_id),
        ))
    }

    /// Handle Winit IME composition without mutating form values during preedit.
    pub fn dispatch_ime(&mut self, event: Ime) -> Vec<NativeEvent> {
        let mut events = Vec::new();
        match event {
            Ime::Enabled => {
                self.cancel_ime();
                if let Some(target) = self.editable_focus() {
                    self.ime_owner = ImeOwner::Enabled(target);
                }
            }
            Ime::Disabled => self.cancel_ime(),
            Ime::Preedit(text, cursor) => {
                if let ImeOwner::Enabled(target) = self.ime_owner {
                    if self.editable_focus() == Some(target) {
                        let next = (!text.is_empty()).then_some(ImePreedit { text, cursor });
                        let changed = self.tree.get_mut(target).is_some_and(|node| {
                            if node.preedit != next {
                                node.preedit = next;
                                true
                            } else {
                                false
                            }
                        });
                        if changed {
                            self.tree.dirty_layout = true;
                            self.tree.mark_paint_dirty(target);
                        }
                    } else {
                        self.cancel_ime();
                    }
                }
            }
            Ime::Commit(text) => {
                if let ImeOwner::Enabled(target) = self.ime_owner {
                    if self.editable_focus() == Some(target) {
                        let had_preedit = self
                            .tree
                            .get_mut(target)
                            .is_some_and(|node| node.preedit.take().is_some());
                        if had_preedit {
                            self.tree.dirty_layout = true;
                            self.tree.mark_paint_dirty(target);
                        }
                        if text == "\u{8}" {
                            events.extend(self.apply_text_input_key(
                                target,
                                &Key::Backspace,
                                Code::Backspace,
                                None,
                            ));
                        } else if !text.is_empty() {
                            let is_textarea = self
                                .tree
                                .get(target)
                                .is_some_and(|n| n.tag() == Some("textarea"));
                            let sanitized = crate::input::sanitize_ime_commit(&text, is_textarea);
                            if !sanitized.is_empty() {
                                if let Some(node) = self.tree.get_mut(target) {
                                    node.delete_selection();
                                    let pos = clamp_char_boundary(&node.input_value, node.caret_pos);
                                    node.input_value.insert_str(pos, &sanitized);
                                    node.caret_pos = pos + sanitized.len();
                                    let val = node.input_value.clone();
                                    self.tree.dirty_layout = true;
                                    self.tree.mark_paint_dirty(target);
                                    events.push(NativeEvent::Input {
                                        target,
                                        value: val.clone(),
                                    });
                                    events.push(NativeEvent::Change { target, value: val });
                                }
                            }
                        }
                    } else {
                        self.cancel_ime();
                    }
                }
            }
        }
        events
    }

    fn update_focus(&mut self, next: Option<NodeId>) -> Vec<NativeEvent> {
        self.update_focus_with_modality(next, crate::types::FocusModality::Keyboard)
    }

    fn update_focus_with_modality(
        &mut self,
        next: Option<NodeId>,
        modality: crate::types::FocusModality,
    ) -> Vec<NativeEvent> {
        let prev = self.tree.focused;
        if prev == next {
            self.tree.set_focus_with_modality(next, modality);
            return Vec::new();
        }
        self.cancel_ime();
        let mut events = Vec::new();
        if let Some(old_id) = prev {
            if let Some(node) = self.tree.get_mut(old_id) {
                node.clear_selection();
            }
            events.push(NativeEvent::Blur { target: old_id });
        }
        self.tree.set_focus_with_modality(next, modality);
        if let Some(new_id) = next {
            events.push(NativeEvent::Focus { target: new_id });
        }
        events
    }

    fn sync_autofocus(&mut self) {
        self.autofocused.retain(|id| {
            self.tree.get(*id).is_some_and(|n| {
                n.attrs.contains_key("autofocus")
                    || n.attr("data-aeon-autofocus") == Some("true")
            })
        });
        let scope_root = self.tree.active_focus_trap_root().unwrap_or(self.tree.root);
        let candidate = self
            .tree
            .focusable_order_within(scope_root)
            .into_iter()
            .find(|id| {
                !self.autofocused.contains(id)
                    && self.tree.get(*id).is_some_and(|n| {
                        n.attrs.contains_key("autofocus")
                            || n.attr("data-aeon-autofocus") == Some("true")
                    })
            });
        if let Some(target) = candidate {
            self.autofocused.insert(target);
            let _ = self.update_focus(Some(target));
            if let Some(node) = self.tree.get_mut(target) {
                if node.is_text_input() {
                    node.caret_pos = node.input_value.len();
                }
            }
        }
    }

    fn apply_text_input_key(
        &mut self,
        node_id: NodeId,
        key: &Key,
        code: Code,
        text: Option<&str>,
    ) -> Vec<NativeEvent> {
        let is_textarea = self
            .tree
            .get(node_id)
            .is_some_and(|n| n.tag() == Some("textarea"));
        let read_only = self
            .tree
            .get(node_id)
            .is_some_and(|n| n.is_read_only() || n.is_disabled());
        let ctrl_or_meta =
            self.modifiers.contains(Modifiers::CONTROL) || self.modifiers.contains(Modifiers::META);
        let alt_or_ctrl =
            self.modifiers.contains(Modifiers::ALT) || self.modifiers.contains(Modifiers::CONTROL);
        let shift = self.modifiers.contains(Modifiers::SHIFT);

        if crate::clipboard::is_copy_shortcut(self.modifiers, key, code) {
            let copied = self
                .tree
                .get(node_id)
                .filter(|n| !n.is_password())
                .and_then(|n| n.selected_text().map(str::to_owned));
            if let Some(sel) = copied {
                self.write_clipboard_text(&sel);
            }
            return Vec::new();
        }

        if matches!(key, Key::Character(s) if ctrl_or_meta && s.eq_ignore_ascii_case("a")) {
            if let Some(node) = self.tree.get_mut(node_id) {
                node.select_all();
                self.tree.mark_paint_dirty(node_id);
            }
            return Vec::new();
        }

        if read_only {
            let vertical_target = if is_textarea && matches!(key, Key::ArrowUp | Key::ArrowDown) {
                let dir = if matches!(key, Key::ArrowUp) { -1 } else { 1 };
                self.tree.get(node_id).map(|node| {
                    crate::input::move_caret_vertical(
                        node,
                        self.layout.text_layouts.get(&node_id),
                        dir,
                    )
                })
            } else {
                None
            };
            if let Some(node) = self.tree.get_mut(node_id) {
                let pos = clamp_char_boundary(&node.input_value, node.caret_pos);
                let next_pos = match key {
                    Key::ArrowLeft if !shift && !alt_or_ctrl && !self.modifiers.contains(Modifiers::META) => {
                        if let Some((lo, _)) = node.selection_range() {
                            lo
                        } else {
                            prev_char_boundary(&node.input_value, pos)
                        }
                    }
                    Key::ArrowLeft if self.modifiers.contains(Modifiers::META) => 0,
                    Key::ArrowLeft if alt_or_ctrl => prev_word_boundary(&node.input_value, pos),
                    Key::ArrowLeft => prev_char_boundary(&node.input_value, pos),
                    Key::ArrowRight if !shift && !alt_or_ctrl && !self.modifiers.contains(Modifiers::META) => {
                        if let Some((_, hi)) = node.selection_range() {
                            hi
                        } else {
                            next_char_boundary(&node.input_value, pos)
                        }
                    }
                    Key::ArrowRight if self.modifiers.contains(Modifiers::META) => {
                        node.input_value.len()
                    }
                    Key::ArrowRight if alt_or_ctrl => next_word_boundary(&node.input_value, pos),
                    Key::ArrowRight => next_char_boundary(&node.input_value, pos),
                    Key::ArrowUp | Key::ArrowDown => match vertical_target {
                        Some(t) => t,
                        None => return Vec::new(),
                    },
                    Key::Home => 0,
                    Key::End => node.input_value.len(),
                    Key::Character(s) if ctrl_or_meta && s.eq_ignore_ascii_case("e") => {
                        node.input_value.len()
                    }
                    _ => return Vec::new(),
                };
                if shift {
                    let anchor = *node.selection_anchor.get_or_insert(pos);
                    if next_pos == anchor {
                        node.clear_selection();
                    }
                } else {
                    node.clear_selection();
                }
                node.caret_pos = next_pos;
                self.tree.mark_paint_dirty(node_id);
            }
            return Vec::new();
        }

        if crate::clipboard::is_cut_shortcut(self.modifiers, key, code) {
            let cut_text = self
                .tree
                .get(node_id)
                .filter(|n| !n.is_password())
                .and_then(|n| n.selected_text().map(str::to_owned));
            if let Some(sel) = cut_text {
                self.write_clipboard_text(&sel);
                if let Some(node) = self.tree.get_mut(node_id) {
                    if node.delete_selection() {
                        let updated_value = node.input_value.clone();
                        self.tree.dirty_layout = true;
                        self.tree.mark_paint_dirty(node_id);
                        return vec![
                            NativeEvent::Input {
                                target: node_id,
                                value: updated_value.clone(),
                            },
                            NativeEvent::Change {
                                target: node_id,
                                value: updated_value,
                            },
                        ];
                    }
                }
            }
            return Vec::new();
        }

        if crate::clipboard::is_paste_shortcut(self.modifiers, key, code) {
            let Some(raw) = self.read_clipboard_text() else {
                return Vec::new();
            };
            let sanitized = crate::clipboard::sanitize_pasted_text(&raw, is_textarea);
            if sanitized.is_empty() {
                return Vec::new();
            }
            let updated_value = if let Some(node) = self.tree.get_mut(node_id) {
                node.delete_selection();
                let pos = clamp_char_boundary(&node.input_value, node.caret_pos);
                node.input_value.insert_str(pos, &sanitized);
                node.caret_pos = pos + sanitized.len();
                node.input_value.clone()
            } else {
                return Vec::new();
            };
            self.tree.dirty_layout = true;
            self.tree.dirty_paint = true;
            return vec![
                NativeEvent::Input {
                    target: node_id,
                    value: updated_value.clone(),
                },
                NativeEvent::Change {
                    target: node_id,
                    value: updated_value,
                },
            ];
        }

        let vertical_target = if is_textarea && matches!(key, Key::ArrowUp | Key::ArrowDown) {
            let dir = if matches!(key, Key::ArrowUp) { -1 } else { 1 };
            self.tree.get(node_id).map(|node| {
                crate::input::move_caret_vertical(
                    node,
                    self.layout.text_layouts.get(&node_id),
                    dir,
                )
            })
        } else {
            None
        };
        let mut changed = false;
        let mut submit = false;
        let mut updated_value = String::new();
        let ctrl_or_meta =
            self.modifiers.contains(Modifiers::CONTROL) || self.modifiers.contains(Modifiers::META);
        let alt_or_ctrl =
            self.modifiers.contains(Modifiers::ALT) || self.modifiers.contains(Modifiers::CONTROL);

        if let Some(node) = self.tree.get_mut(node_id) {
            let mut pos = clamp_char_boundary(&node.input_value, node.caret_pos);
            if crate::input::is_backspace_key(key, code, text) {
                if node.delete_selection() {
                    pos = node.caret_pos;
                    changed = true;
                } else if pos > 0 {
                    let prev = if self.modifiers.contains(Modifiers::META) {
                        0
                    } else if alt_or_ctrl {
                        prev_word_boundary(&node.input_value, pos)
                    } else {
                        prev_char_boundary(&node.input_value, pos)
                    };
                    node.input_value.drain(prev..pos);
                    pos = prev;
                    changed = true;
                }
            } else {
            match key {
                Key::Backspace => {}
                Key::Delete => {
                    if node.delete_selection() {
                        pos = node.caret_pos;
                        changed = true;
                    } else if pos < node.input_value.len() {
                        let next = if alt_or_ctrl {
                            next_word_boundary(&node.input_value, pos)
                        } else {
                            next_char_boundary(&node.input_value, pos)
                        };
                        node.input_value.drain(pos..next);
                        changed = true;
                    }
                }
                Key::ArrowLeft => {
                    let next_pos = if !shift && !alt_or_ctrl && !self.modifiers.contains(Modifiers::META) {
                        if let Some((lo, _)) = node.selection_range() {
                            lo
                        } else {
                            prev_char_boundary(&node.input_value, pos)
                        }
                    } else if self.modifiers.contains(Modifiers::META) {
                        0
                    } else if alt_or_ctrl {
                        prev_word_boundary(&node.input_value, pos)
                    } else {
                        prev_char_boundary(&node.input_value, pos)
                    };
                    if shift {
                        let anchor = *node.selection_anchor.get_or_insert(pos);
                        if next_pos == anchor {
                            node.clear_selection();
                        }
                    } else {
                        node.clear_selection();
                    }
                    pos = next_pos;
                }
                Key::ArrowRight => {
                    let next_pos = if !shift && !alt_or_ctrl && !self.modifiers.contains(Modifiers::META) {
                        if let Some((_, hi)) = node.selection_range() {
                            hi
                        } else {
                            next_char_boundary(&node.input_value, pos)
                        }
                    } else if self.modifiers.contains(Modifiers::META) {
                        node.input_value.len()
                    } else if alt_or_ctrl {
                        next_word_boundary(&node.input_value, pos)
                    } else {
                        next_char_boundary(&node.input_value, pos)
                    };
                    if shift {
                        let anchor = *node.selection_anchor.get_or_insert(pos);
                        if next_pos == anchor {
                            node.clear_selection();
                        }
                    } else {
                        node.clear_selection();
                    }
                    pos = next_pos;
                }
                Key::ArrowUp | Key::ArrowDown => {
                    if let Some(target) = vertical_target {
                        if shift {
                            let anchor = *node.selection_anchor.get_or_insert(pos);
                            if target == anchor {
                                node.clear_selection();
                            }
                        } else {
                            node.clear_selection();
                        }
                        pos = target;
                    }
                }
                Key::Home => {
                    if shift {
                        let anchor = *node.selection_anchor.get_or_insert(pos);
                        if anchor == 0 {
                            node.clear_selection();
                        }
                    } else {
                        node.clear_selection();
                    }
                    pos = 0;
                }
                Key::End => {
                    let end = node.input_value.len();
                    if shift {
                        let anchor = *node.selection_anchor.get_or_insert(pos);
                        if anchor == end {
                            node.clear_selection();
                        }
                    } else {
                        node.clear_selection();
                    }
                    pos = end;
                }
                Key::Enter => {
                    if is_textarea {
                        if node.delete_selection() {
                            pos = node.caret_pos;
                        }
                        node.input_value.insert(pos, '\n');
                        pos += 1;
                        changed = true;
                    } else {
                        submit = true;
                    }
                }
                Key::Character(s) if ctrl_or_meta => match s.to_ascii_lowercase().as_str() {
                    "u" if self.modifiers.contains(Modifiers::CONTROL) && pos > 0 => {
                        node.clear_selection();
                        node.input_value.drain(0..pos);
                        pos = 0;
                        changed = true;
                    }
                    "w" if self.modifiers.contains(Modifiers::CONTROL) && pos > 0 => {
                        node.clear_selection();
                        let prev = prev_word_boundary(&node.input_value, pos);
                        node.input_value.drain(prev..pos);
                        pos = prev;
                        changed = true;
                    }
                    "e" if self.modifiers.contains(Modifiers::CONTROL) => {
                        node.clear_selection();
                        pos = node.input_value.len();
                    }
                    _ => {}
                },
                _ => {
                    if !ctrl_or_meta {
                        let insert_str =
                            text.filter(|s| !s.is_empty() && !s.chars().all(|c| c.is_control()));
                        let fallback_ch = match key {
                            Key::Character(s) if !s.chars().all(|c| c.is_control()) => {
                                Some(s.as_str())
                            }
                            _ => None,
                        };
                        if let Some(s) = insert_str.or(fallback_ch) {
                            if node.delete_selection() {
                                pos = node.caret_pos;
                            }
                            node.input_value.insert_str(pos, s);
                            pos += s.len();
                            changed = true;
                        }
                    }
                }
            }
            }
            node.caret_pos = pos;
            updated_value = node.input_value.clone();
        }

        self.tree.mark_paint_dirty(node_id);
        if changed {
            self.tree.dirty_layout = true;
            vec![
                NativeEvent::Input {
                    target: node_id,
                    value: updated_value.clone(),
                },
                NativeEvent::Change {
                    target: node_id,
                    value: updated_value,
                },
            ]
        } else if submit {
            vec![
                NativeEvent::Change {
                    target: node_id,
                    value: updated_value.clone(),
                },
                NativeEvent::Submit {
                    target: node_id,
                    value: updated_value,
                },
            ]
        } else {
            Vec::new()
        }
    }

    fn is_drag_target(&self, hit: NodeId) -> bool {
        for id in self.tree.ancestors(hit) {
            let Some(node) = self.tree.get(id) else {
                continue;
            };
            if node.is_drag_region() {
                return true;
            }
            if node.is_focusable()
                || node.listeners.contains("click")
                || node.listeners.contains("mousedown")
            {
                return false;
            }
        }
        false
    }

    fn nearest_focusable(&self, hit: NodeId) -> Option<NodeId> {
        self.tree
            .ancestors(hit)
            .into_iter()
            .find(|&id| self.tree.get(id).is_some_and(NodeData::is_focusable))
    }

    fn is_in_disabled_subtree(&self, hit: NodeId) -> bool {
        self.tree
            .ancestors(hit)
            .into_iter()
            .any(|id| self.tree.get(id).is_some_and(NodeData::is_disabled))
    }

    fn share_interactive_ancestor(&self, a: NodeId, b: NodeId) -> bool {
        let anc_a = self.tree.ancestors(a);
        let anc_b = self.tree.ancestors(b);
        anc_a.into_iter().any(|id| {
            anc_b.contains(&id)
                && self
                    .tree
                    .get(id)
                    .is_some_and(|n| n.listeners.contains("click") || n.is_focusable())
        })
    }

    fn node_center(&self, id: NodeId) -> (f32, f32) {
        if let Some(c) = self.layout.get(id) {
            (
                c.abs_rect.x + c.abs_rect.width * 0.5,
                c.abs_rect.y + c.abs_rect.height * 0.5,
            )
        } else {
            (0.0, 0.0)
        }
    }

    fn global_keydown_target(&self) -> Option<NodeId> {
        let mut explicit = None;
        let mut top_listener = None;
        fn walk(
            tree: &AeonTree,
            id: NodeId,
            explicit: &mut Option<NodeId>,
            top_listener: &mut Option<NodeId>,
        ) {
            let Some(node) = tree.get(id) else {
                return;
            };
            if node.attrs.contains_key("hidden")
                || node.attrs.contains_key("inert")
                || node
                    .typed_style
                    .as_ref()
                    .is_some_and(|s| s.display == Display::None)
            {
                return;
            }
            if node.attrs.contains_key("data-aeon-global-keydown")
                && node.listeners.contains("keydown")
            {
                *explicit = Some(id);
            }
            if top_listener.is_none() && node.listeners.contains("keydown") {
                *top_listener = Some(id);
            }
            for &child in &node.children {
                walk(tree, child, explicit, top_listener);
            }
        }
        walk(&self.tree, self.tree.root, &mut explicit, &mut top_listener);
        explicit.or(top_listener)
    }
}

struct CtxFlags {
    pending_title: Option<String>,
    pending_touch_config: Option<TouchConfig>,
    pending_soft_keyboard: Option<Arc<dyn SoftKeyboardProvider>>,
    exit_requested: bool,
    rebuild_requested: bool,
    redraw_requested: bool,
}

/// Context passed to [`AeonTreeApp::init`] and [`AeonTreeApp::on_event`].
pub struct TreeAppContext<'a> {
    pub session: &'a mut AeonTreeSession,
    wake: AeonWakeHandle,
    flags: CtxFlags,
}

impl<'a> TreeAppContext<'a> {
    fn new(session: &'a mut AeonTreeSession, wake: AeonWakeHandle) -> Self {
        Self {
            session,
            wake,
            flags: CtxFlags {
                pending_title: None,
                pending_touch_config: None,
                pending_soft_keyboard: None,
                exit_requested: false,
                rebuild_requested: false,
                redraw_requested: false,
            },
        }
    }

    fn into_flags(self) -> CtxFlags {
        self.flags
    }

    /// Obtain a cloneable, thread-safe handle to wake the native event loop from background tasks.
    pub fn wake_handle(&self) -> AeonWakeHandle {
        self.wake.clone()
    }

    /// Request a rebuild (`view` + relayout) after the current callback completes.
    pub fn request_rebuild(&mut self) {
        self.flags.rebuild_requested = true;
    }

    /// Request a repaint without rebuilding the tree.
    pub fn request_redraw(&mut self) {
        self.flags.redraw_requested = true;
    }

    /// Request closing the window and exiting the event loop.
    pub fn request_exit(&mut self) {
        self.flags.exit_requested = true;
    }

    /// Update the native window title.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.flags.pending_title = Some(title.into());
    }

    pub fn tree(&self) -> &AeonTree {
        &self.session.tree
    }

    pub fn layout(&self) -> &ComputedLayout {
        &self.session.layout
    }

    pub fn viewport(&self) -> (f32, f32) {
        (self.session.viewport_width, self.session.viewport_height)
    }

    pub fn scale_factor(&self) -> f32 {
        self.session.scale_factor
    }

    pub fn viewport_insets(&self) -> ViewportInsets {
        self.session.viewport_insets()
    }

    /// Update live platform safe-area and soft-keyboard insets for this session.
    pub fn set_viewport_insets(&mut self, insets: ViewportInsets) {
        if self.session.set_viewport_insets(insets) {
            self.flags.redraw_requested = true;
        }
    }

    /// Configure touch gesture thresholds (`tap_slop_px`, `long_press_secs`, momentum decay).
    pub fn set_touch_config(&mut self, config: TouchConfig) {
        self.flags.pending_touch_config = Some(config);
    }

    /// Attach a host-specific [`SoftKeyboardProvider`] for editable focus show/hide hooks.
    pub fn set_soft_keyboard_provider(&mut self, provider: Arc<dyn SoftKeyboardProvider>) {
        self.flags.pending_soft_keyboard = Some(provider);
    }
}

/// Framework-free application trait driven directly by [`AeonTreeSession`] and Winit.
pub trait AeonTreeApp {
    /// Called once when the runtime initializes (inside the Tokio runtime context),
    /// before the initial [`Self::view`] call.
    fn init(&mut self, _ctx: &mut TreeAppContext<'_>) {}

    /// Project the current state into `AeonTree` using [`TreeBuilder`].
    /// Called once on startup and whenever an event returns [`EventResponse::rebuild()`].
    fn view(&mut self, builder: &mut TreeBuilder<'_>, root: NodeId);

    /// Handle a native input, focus, form, scroll, resize, or background wake event.
    fn on_event(&mut self, _event: NativeEvent, _ctx: &mut TreeAppContext<'_>) -> EventResponse {
        EventResponse::ignored()
    }
}

/// Headless and windowed host driving an [`AeonTreeApp`] over [`AeonTreeSession`].
///
/// Usable directly in tests without creating an OS window, with identical event semantics to
/// [`run_tree_app`].
pub struct AeonTreeHost<A: AeonTreeApp> {
    pub app: A,
    pub session: AeonTreeSession,
    wake: AeonWakeHandle,
    pending_title: Option<String>,
    exit_requested: bool,
    needs_redraw: bool,
    touch: TouchGestureController,
    soft_keyboard_provider: Option<Arc<dyn SoftKeyboardProvider>>,
    last_soft_keyboard_target: Option<NodeId>,
}

impl<A: AeonTreeApp> AeonTreeHost<A> {
    /// Create a headless host with a no-op wake handle, running `init` and the initial `view`.
    pub fn new(app: A, viewport_width: f32, viewport_height: f32) -> Self {
        Self::with_wake_handle(app, viewport_width, viewport_height, AeonWakeHandle::noop())
    }

    /// Create a host with a custom [`AeonWakeHandle`], running `init` and the initial `view`.
    pub fn with_wake_handle(
        app: A,
        viewport_width: f32,
        viewport_height: f32,
        wake: AeonWakeHandle,
    ) -> Self {
        let mut host = Self {
            app,
            session: AeonTreeSession::new(viewport_width, viewport_height),
            wake,
            pending_title: None,
            exit_requested: false,
            needs_redraw: true,
            touch: TouchGestureController::default(),
            soft_keyboard_provider: None,
            last_soft_keyboard_target: None,
        };
        let flags = {
            let mut ctx = TreeAppContext::new(&mut host.session, host.wake.clone());
            host.app.init(&mut ctx);
            ctx.into_flags()
        };
        host.apply_ctx_flags(flags);
        host.rebuild_view();
        host.session.sync();
        host
    }

    /// Rebuild the [`AeonTree`] by calling [`AeonTreeApp::view`] and laying out the new tree.
    pub fn rebuild_view(&mut self) {
        let app = &mut self.app;
        self.session.rebuild(|b, root| app.view(b, root));
        self.needs_redraw = true;
    }

    /// Sync dirty layout/paint flags. Returns `true` if a repaint occurred or was requested.
    pub fn sync(&mut self) -> bool {
        let repainted = self.session.sync();
        let redraw = repainted || self.needs_redraw;
        self.needs_redraw = false;
        redraw
    }

    pub fn take_pending_title(&mut self) -> Option<String> {
        self.pending_title.take()
    }

    pub fn exit_requested(&self) -> bool {
        self.exit_requested
    }

    fn apply_ctx_flags(&mut self, flags: CtxFlags) -> bool {
        if let Some(title) = flags.pending_title {
            self.pending_title = Some(title);
        }
        if let Some(cfg) = flags.pending_touch_config {
            self.touch.set_config(cfg);
        }
        if let Some(provider) = flags.pending_soft_keyboard {
            self.soft_keyboard_provider = Some(provider);
        }
        if flags.exit_requested {
            self.exit_requested = true;
        }
        if flags.redraw_requested {
            self.needs_redraw = true;
        }
        flags.rebuild_requested
    }

    fn send_event(&mut self, event: NativeEvent) -> (EventResponse, bool) {
        let (resp, flags) = {
            let mut ctx = TreeAppContext::new(&mut self.session, self.wake.clone());
            let resp = self.app.on_event(event, &mut ctx);
            (resp, ctx.into_flags())
        };
        let ctx_rebuild = self.apply_ctx_flags(flags);
        if resp.exit {
            self.exit_requested = true;
        }
        (resp, resp.rebuild || ctx_rebuild)
    }

    fn deliver_batch(&mut self, events: Vec<NativeEvent>) -> bool {
        let mut rebuild = false;
        for ev in events {
            let (_, want_rebuild) = self.send_event(ev);
            rebuild |= want_rebuild;
        }
        rebuild
    }

    /// Dispatch a pointer move at logical coordinates `(x, y)`.
    pub fn pointer_move(&mut self, x: f32, y: f32) -> PointerMoveOutcome {
        let outcome = self.session.dispatch_pointer_move(x, y);
        let (_, rebuild) = self.send_event(NativeEvent::PointerMove {
            hovered: outcome.hovered,
            x,
            y,
        });
        if rebuild {
            self.rebuild_view();
        }
        if outcome.changed {
            self.needs_redraw = true;
        }
        self.session.sync();
        outcome
    }

    /// Dispatch a pointer button press at logical coordinates `(x, y)`.
    pub fn pointer_down(&mut self, x: f32, y: f32, button: PointerButton) -> PointerDownOutcome {
        let (outcome, events) = self.session.dispatch_pointer_down(x, y, button);
        let rebuild = self.deliver_batch(events);
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
        outcome
    }

    /// Dispatch a pointer button release at logical coordinates `(x, y)`. Returns `true` on click.
    pub fn pointer_up(&mut self, x: f32, y: f32, button: PointerButton) -> bool {
        let (hit, is_click, up_ev) = self.session.begin_pointer_up(x, y, button);
        let (_, mut rebuild) = self.send_event(up_ev);

        if is_click {
            if let Some(hit_id) = hit {
                rebuild |= self.dispatch_click_with_defaults(hit_id, x, y);
            }
        }
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
        is_click
    }

    /// Convenience helper for tests: press and release primary button at `(x, y)`.
    pub fn click(&mut self, x: f32, y: f32) -> bool {
        self.pointer_down(x, y, PointerButton::Primary);
        self.pointer_up(x, y, PointerButton::Primary)
    }

    fn dispatch_click_with_defaults(&mut self, hit_id: NodeId, x: f32, y: f32) -> bool {
        let ancestors = self.session.tree.ancestors(hit_id);
        let (resp, mut rebuild) = self.send_event(NativeEvent::Click {
            target: hit_id,
            ancestors,
            x,
            y,
        });
        if !resp.prevent_default {
            let default_events = self.session.apply_click_default(hit_id);
            rebuild |= self.deliver_batch(default_events);
        }
        rebuild
    }

    /// Dispatch a wheel scroll at logical coordinates `(x, y)`.
    pub fn wheel(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        let (scrolled, events) = self.session.dispatch_wheel(x, y, dx, dy);
        let rebuild = self.deliver_batch(events);
        if rebuild {
            self.rebuild_view();
        }
        if scrolled {
            self.needs_redraw = true;
        }
        self.session.sync();
        scrolled
    }

    /// Dispatch a key press.
    pub fn key_down(&mut self, key: Key, code: Code, text: Option<&str>, repeat: bool) {
        let target = self.session.key_down_target();
        let (resp, mut rebuild) = self.send_event(NativeEvent::KeyDown {
            target,
            key: key.clone(),
            code,
            text: text.map(str::to_owned),
            modifiers: self.session.modifiers,
            repeat,
        });
        if !resp.prevent_default {
            let (click_target, default_events) = self.session.apply_key_down_default(&key, code, text);
            rebuild |= self.deliver_batch(default_events);
            if let Some(act_id) = click_target {
                let (cx, cy) = self.session.node_center(act_id);
                rebuild |= self.dispatch_click_with_defaults(act_id, cx, cy);
            }
        }
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
    }

    /// Dispatch a key release.
    pub fn key_up(&mut self, key: Key, code: Code) {
        let target = self.session.tree.focused.unwrap_or(self.session.tree.root);
        let (_, rebuild) = self.send_event(NativeEvent::KeyUp {
            target,
            key,
            code,
            modifiers: self.session.modifiers,
        });
        if rebuild {
            self.rebuild_view();
        }
        self.session.sync();
    }

    /// Dispatch an IME composition event.
    pub fn ime(&mut self, event: Ime) {
        let events = self.session.dispatch_ime(event);
        let rebuild = self.deliver_batch(events);
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
    }

    /// Dispatch a window focus gain/loss event.
    pub fn window_focused(&mut self, focused: bool) {
        if !focused {
            self.session.modifiers = Modifiers::empty();
            self.session.cancel_selection_drag();
            self.session.tree.set_active(None);
            self.session.cancel_ime();
        }
        let (_, rebuild) = self.send_event(NativeEvent::WindowFocused(focused));
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
    }

    /// Dispatch a viewport resize.
    pub fn resize(&mut self, width: f32, height: f32, scale_factor: f32) {
        self.session.set_scale_factor(scale_factor);
        self.session.set_viewport(width, height);
        let (_, rebuild) = self.send_event(NativeEvent::Resized {
            width: self.session.viewport_width,
            height: self.session.viewport_height,
            scale_factor: self.session.scale_factor,
        });
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
    }

    /// Deliver a background wake notification (`NativeEvent::Wake`).
    pub fn wake(&mut self) -> bool {
        let (_, rebuild) = self.send_event(NativeEvent::Wake);
        if rebuild {
            self.rebuild_view();
        }
        self.sync()
    }

    /// Current state of the closed [`TouchGestureController`] statechart.
    pub fn touch_state(&self) -> TouchState {
        self.touch.state()
    }

    /// Configure touch gesture thresholds (`tap_slop_px`, `long_press_secs`, momentum).
    pub fn set_touch_config(&mut self, config: TouchConfig) {
        self.touch.set_config(config);
    }

    /// Returns the next wake delay needed for long-press detection or momentum coasting,
    /// or `None` when idle (zero idle CPU wakeups).
    pub fn touch_next_wake_delay(&self, now_secs: f64) -> Option<std::time::Duration> {
        self.touch.next_wake_delay(now_secs)
    }

    /// Attach a host-specific [`SoftKeyboardProvider`] (overrides the process-wide provider).
    pub fn set_soft_keyboard_provider(&mut self, provider: Arc<dyn SoftKeyboardProvider>) {
        self.soft_keyboard_provider = Some(provider);
    }

    fn active_soft_keyboard_provider(&self) -> Option<Arc<dyn SoftKeyboardProvider>> {
        self.soft_keyboard_provider
            .clone()
            .or_else(crate::input::active_soft_keyboard_provider)
    }

    /// Synchronize the active [`SoftKeyboardProvider`] with the current editable focus state.
    /// Returns the active [`SoftKeyboardRequest`] if an editable control is focused.
    pub fn sync_soft_keyboard(&mut self, window_focused: bool) -> Option<SoftKeyboardRequest> {
        let req = if window_focused {
            self.session.soft_keyboard_request()
        } else {
            None
        };
        let target = req.map(|r| r.target);
        if target != self.last_soft_keyboard_target {
            self.last_soft_keyboard_target = target;
            if let Some(provider) = self.active_soft_keyboard_provider() {
                if let Some(request) = req {
                    provider.show(request);
                } else {
                    provider.hide();
                }
            }
        }
        req
    }

    /// Dispatch a touch start (`TouchPhase::Started`) at logical `(x, y)` and monotonic `now_secs`.
    pub fn touch_start(&mut self, id: u64, x: f32, y: f32, now_secs: f64) -> bool {
        let reduced = self.session.reduced_motion();
        let actions = self.touch.touch_start(id, x, y, now_secs, reduced);
        self.apply_touch_actions(actions)
    }

    /// Dispatch a touch move (`TouchPhase::Moved`) at logical `(x, y)` and monotonic `now_secs`.
    pub fn touch_move(&mut self, id: u64, x: f32, y: f32, now_secs: f64) -> bool {
        let actions = self.touch.touch_move(id, x, y, now_secs);
        self.apply_touch_actions(actions)
    }

    /// Dispatch a touch release (`TouchPhase::Ended`) at logical `(x, y)` and monotonic `now_secs`.
    pub fn touch_end(&mut self, id: u64, x: f32, y: f32, now_secs: f64) -> bool {
        let reduced = self.session.reduced_motion();
        let actions = self.touch.touch_end(id, x, y, now_secs, reduced);
        self.apply_touch_actions(actions)
    }

    /// Dispatch a touch cancel (`TouchPhase::Cancelled`).
    pub fn touch_cancel(&mut self, id: u64) -> bool {
        let actions = self.touch.touch_cancel(id);
        self.apply_touch_actions(actions)
    }

    /// Advance long-press timer and momentum scroll physics to monotonic `now_secs`.
    /// Returns `true` if any action or repaint occurred.
    pub fn tick_touch(&mut self, now_secs: f64) -> bool {
        let reduced = self.session.reduced_motion();
        let actions = self.touch.tick(now_secs, reduced);
        self.apply_touch_actions(actions)
    }

    fn apply_touch_actions(&mut self, actions: Vec<TouchAction>) -> bool {
        if actions.is_empty() {
            return false;
        }
        // Touch interactions must never leave sticky :hover state.
        if self.session.tree.hovered.is_some() {
            self.session.tree.set_hover(None);
        }
        let mut rebuild = false;
        let mut changed = false;
        for action in actions {
            match action {
                TouchAction::PressFeedback { x, y } => {
                    let hit = self.session.hit_test(x, y);
                    self.session.tree.set_active(hit);
                    changed = true;
                }
                TouchAction::CancelFeedback => {
                    if self.session.tree.active.is_some() {
                        self.session.tree.set_active(None);
                        changed = true;
                    }
                }
                TouchAction::Tap { x, y } => {
                    let (_, down_events) =
                        self.session.dispatch_pointer_down(x, y, PointerButton::Primary);
                    rebuild |= self.deliver_batch(down_events);
                    let (hit, is_click, up_ev) =
                        self.session.begin_pointer_up(x, y, PointerButton::Primary);
                    let (_, up_rebuild) = self.send_event(up_ev);
                    rebuild |= up_rebuild;
                    if is_click {
                        if let Some(hit_id) = hit {
                            rebuild |= self.dispatch_click_with_defaults(hit_id, x, y);
                        }
                    }
                    changed = true;
                }
                TouchAction::LongPress { x, y } => {
                    self.session.tree.set_active(None);
                    if let Some(hit_id) = self.session.hit_test(x, y) {
                        let ancestors = self.session.tree.ancestors(hit_id);
                        let (resp, lp_rebuild) = self.send_event(NativeEvent::LongPress {
                            target: hit_id,
                            ancestors,
                            x,
                            y,
                        });
                        rebuild |= lp_rebuild;
                        if !resp.prevent_default {
                            let focus_target = self.session.nearest_focusable(hit_id);
                            if let Some(fid) = focus_target {
                                let focus_events = self.session.update_focus_with_modality(
                                    Some(fid),
                                    crate::types::FocusModality::Pointer,
                                );
                                rebuild |= self.deliver_batch(focus_events);
                                if let Some(node) = self.session.tree.get_mut(fid) {
                                    if node.is_text_input()
                                        && !node.is_password()
                                        && !node.input_value.is_empty()
                                    {
                                        node.select_all();
                                        self.session.tree.mark_paint_dirty(fid);
                                    }
                                }
                            }
                        }
                    }
                    changed = true;
                }
                TouchAction::Scroll {
                    x,
                    y,
                    dx,
                    dy,
                    momentum,
                } => {
                    let (scrolled, events) = self.session.dispatch_touch_scroll(x, y, dx, dy);
                    if scrolled {
                        changed = true;
                    } else if momentum {
                        self.touch.notify_scroll_boundary();
                    }
                    rebuild |= self.deliver_batch(events);
                }
            }
        }
        // Guarantee touch never left hover set.
        if self.session.tree.hovered.is_some() {
            self.session.tree.set_hover(None);
        }
        if rebuild {
            self.rebuild_view();
        }
        if changed || rebuild {
            self.needs_redraw = true;
        }
        self.session.sync();
        changed || rebuild
    }

    /// Update live platform safe-area and soft-keyboard insets, re-resolving CSS `env(...)`,
    /// emitting [`NativeEvent::InsetsChanged`], and scrolling any focused editable input
    /// above the soft keyboard.
    pub fn set_viewport_insets(&mut self, insets: ViewportInsets) -> bool {
        let clean = insets.sanitized();
        if !self.session.set_viewport_insets(clean) {
            return false;
        }
        let (_, rebuild) = self.send_event(NativeEvent::InsetsChanged(clean));
        if rebuild {
            self.rebuild_view();
        }
        self.session.sync();
        if clean.keyboard.bottom > 0.0 {
            let scroll_events = self.session.scroll_focused_input_into_view();
            if !scroll_events.is_empty() {
                let scroll_rebuild = self.deliver_batch(scroll_events);
                if scroll_rebuild {
                    self.rebuild_view();
                }
            }
        }
        self.needs_redraw = true;
        self.session.sync();
        true
    }

    /// Notify the host that the mobile/OS lifecycle suspended the window surface.
    /// Cancels active touch/IME state and emits [`NativeEvent::Suspended`] without
    /// resetting [`AeonTreeApp`] state.
    pub fn suspended(&mut self) {
        let reset_actions = self.touch.reset();
        let _ = self.apply_touch_actions(reset_actions);
        self.session.modifiers = Modifiers::empty();
        self.session.tree.set_active(None);
        self.session.cancel_ime();
        self.sync_soft_keyboard(false);
        let (_, rebuild) = self.send_event(NativeEvent::Suspended);
        if rebuild {
            self.rebuild_view();
        }
        self.session.sync();
    }

    /// Notify the host that the mobile/OS lifecycle resumed with a live surface.
    /// Emits [`NativeEvent::Resumed`] while keeping [`AeonTreeApp`] state intact.
    pub fn resumed(&mut self) {
        let (_, rebuild) = self.send_event(NativeEvent::Resumed);
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
    }

    /// Paste text into the currently focused editable control and deliver input/change events.
    pub fn paste_text(&mut self, text: &str) -> bool {
        let events = self.session.paste_text(text);
        if events.is_empty() {
            return false;
        }
        let rebuild = self.deliver_batch(events);
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
        true
    }

    /// Paste from the active [`ClipboardProvider`] into the currently focused editable control.
    pub fn paste_from_clipboard(&mut self) -> bool {
        let events = self.session.paste_from_clipboard();
        if events.is_empty() {
            return false;
        }
        let rebuild = self.deliver_batch(events);
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
        true
    }

    /// Return the currently selected text in the focused non-password input or static document.
    pub fn selected_text(&self) -> Option<String> {
        self.session.selected_text()
    }

    /// Copy the currently selected text in the focused non-password input or static document to the clipboard.
    pub fn copy_selection(&mut self) -> Option<String> {
        self.session.copy_selection()
    }

    /// Cut the currently selected text from the focused non-password input to the clipboard.
    pub fn cut_selection(&mut self) -> bool {
        let events = self.session.cut_selection();
        if events.is_empty() {
            return false;
        }
        let rebuild = self.deliver_batch(events);
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
        true
    }

    /// Build an AccessKit [`accesskit::TreeUpdate`] snapshot for the current host tree.
    pub fn accessibility_tree(&mut self, title: &str) -> accesskit::TreeUpdate {
        self.session.accessibility_tree(title)
    }

    /// Dispatch an AccessKit [`accesskit::ActionRequest`] through the host app and return `true` if a redraw is needed.
    pub fn dispatch_accesskit_action(&mut self, request: &accesskit::ActionRequest) -> bool {
        let Some(action) = crate::a11y::translate_action_request(request) else {
            return false;
        };
        let rebuild = match action {
            crate::a11y::A11yAction::Click(target) => {
                if self.session.tree.get(target).is_none_or(NodeData::is_disabled) {
                    return false;
                }
                let (x, y) = self.session.node_center(target);
                self.dispatch_click_with_defaults(target, x, y)
            }
            _ => {
                let events = self.session.dispatch_accesskit_action(request);
                self.deliver_batch(events)
            }
        };
        if rebuild {
            self.rebuild_view();
        }
        self.needs_redraw = true;
        self.session.sync();
        true
    }
}

#[derive(Debug)]
enum TreeRuntimeUserEvent {
    Wake,
    InsetsChanged(ViewportInsets),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    AccessKit(accesskit_winit::Event),
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl From<accesskit_winit::Event> for TreeRuntimeUserEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::AccessKit(event)
    }
}

static ACTIVE_TREE_PROXY: std::sync::OnceLock<
    std::sync::Mutex<Option<EventLoopProxy<TreeRuntimeUserEvent>>>,
> = std::sync::OnceLock::new();

fn active_tree_proxy(
) -> &'static std::sync::Mutex<Option<EventLoopProxy<TreeRuntimeUserEvent>>> {
    ACTIVE_TREE_PROXY.get_or_init(|| std::sync::Mutex::new(None))
}

pub(crate) fn notify_viewport_insets(insets: ViewportInsets) -> bool {
    let proxy = active_tree_proxy()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    proxy.is_some_and(|p| p.send_event(TreeRuntimeUserEvent::InsetsChanged(insets)).is_ok())
}

struct ActiveTreeProxyGuard;

impl Drop for ActiveTreeProxyGuard {
    fn drop(&mut self) {
        *active_tree_proxy()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

// ---------------------------------------------------------------------------
// Winit 0.30 + wgpu 26 + Vello 0.6 Pure AeonTree Windowed Runtime
// ---------------------------------------------------------------------------

/// Launch a VirtualDom-free [`AeonTreeApp`] in a native Winit + wgpu + Vello window.
pub fn run_tree_app<A: AeonTreeApp + 'static>(app: A, config: AeonAppConfig) {
    let event_loop = EventLoop::<TreeRuntimeUserEvent>::with_user_event()
        .build()
        .expect("failed to build winit EventLoop");
    run_tree_app_with_event_loop(app, config, None, event_loop);
}

/// Launch a VirtualDom-free [`AeonTreeApp`] with a custom shared-device [`GpuRenderHook`] (e.g. `aeon-three`).
pub fn run_tree_app_with_gpu_hook<A: AeonTreeApp + 'static, H: GpuRenderHook + 'static>(
    app: A,
    config: AeonAppConfig,
    hook: H,
) {
    let event_loop = EventLoop::<TreeRuntimeUserEvent>::with_user_event()
        .build()
        .expect("failed to build winit EventLoop");
    run_tree_app_with_event_loop(app, config, Some(Box::new(hook)), event_loop);
}

/// Launch a VirtualDom-free [`AeonTreeApp`] on Android using `GameActivity`'s `AndroidApp`.
///
/// Call from `#[no_mangle] pub extern "C" fn android_main(app: AndroidApp)`.
#[cfg(target_os = "android")]
pub fn run_tree_app_android<A: AeonTreeApp + 'static>(
    app: A,
    config: AeonAppConfig,
    android_app: winit::platform::android::activity::AndroidApp,
) {
    run_tree_app_android_inner(app, config, None, android_app);
}

/// Launch a VirtualDom-free [`AeonTreeApp`] on Android with a shared-device [`GpuRenderHook`].
#[cfg(target_os = "android")]
pub fn run_tree_app_android_with_gpu_hook<
    A: AeonTreeApp + 'static,
    H: GpuRenderHook + 'static,
>(
    app: A,
    config: AeonAppConfig,
    android_app: winit::platform::android::activity::AndroidApp,
    hook: H,
) {
    run_tree_app_android_inner(app, config, Some(Box::new(hook)), android_app);
}

#[cfg(target_os = "android")]
fn run_tree_app_android_inner<A: AeonTreeApp + 'static>(
    app: A,
    config: AeonAppConfig,
    gpu_hook: Option<Box<dyn GpuRenderHook>>,
    android_app: winit::platform::android::activity::AndroidApp,
) {
    use winit::platform::android::EventLoopBuilderExtAndroid;
    let mut builder = EventLoop::<TreeRuntimeUserEvent>::with_user_event();
    builder.with_android_app(android_app.clone());
    let event_loop = builder
        .build()
        .expect("failed to build Android winit EventLoop");
    run_tree_app_with_event_loop_inner(app, config, gpu_hook, event_loop, android_app);
}

#[cfg(not(target_os = "android"))]
fn run_tree_app_with_event_loop<A: AeonTreeApp + 'static>(
    app: A,
    config: AeonAppConfig,
    gpu_hook: Option<Box<dyn GpuRenderHook>>,
    event_loop: EventLoop<TreeRuntimeUserEvent>,
) {
    run_tree_app_with_event_loop_inner(app, config, gpu_hook, event_loop);
}

#[cfg(target_os = "android")]
fn run_tree_app_with_event_loop<A: AeonTreeApp + 'static>(
    _app: A,
    _config: AeonAppConfig,
    _gpu_hook: Option<Box<dyn GpuRenderHook>>,
    _event_loop: EventLoop<TreeRuntimeUserEvent>,
) {
    panic!("On Android, call aeon_native::run_tree_app_android(app, config, android_app)");
}

fn run_tree_app_with_event_loop_inner<A: AeonTreeApp + 'static>(
    app: A,
    config: AeonAppConfig,
    gpu_hook: Option<Box<dyn GpuRenderHook>>,
    event_loop: EventLoop<TreeRuntimeUserEvent>,
    #[cfg(target_os = "android")] android_app: winit::platform::android::activity::AndroidApp,
) {
    let tokio_rt = native_runtime();
    let _rt_guard = tokio_rt.enter();

    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    *active_tree_proxy()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(proxy.clone());
    let _proxy_guard = ActiveTreeProxyGuard;

    let wake_proxy = proxy.clone();
    let wake = AeonWakeHandle::from_fn(move || {
        let _ = wake_proxy.send_event(TreeRuntimeUserEvent::Wake);
    });

    let mut host = AeonTreeHost::with_wake_handle(app, config.width, config.height, wake);
    host.session.set_default_stylesheet(config.default_stylesheet);
    let initial_insets = current_viewport_insets();
    if initial_insets != ViewportInsets::default() {
        host.session.set_viewport_insets(initial_insets);
    }
    host.session.sync();

    let a11y_title = config.title.clone();
    let mut handler = WinitTreeApp {
        config,
        host,
        gpu: None,
        gpu_hook,
        window: None,
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        proxy,
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        accesskit: None,
        #[cfg(target_os = "android")]
        android_app,
        a11y_title,
        tokio_rt,
        ime_target: None,
        ime_cursor_area: None,
        pending_resize: None,
        pending_pointer: None,
        cursor_grabbed: false,
        suspended: false,
        touch_epoch: std::time::Instant::now(),
    };
    let _ = event_loop.run_app(&mut handler);
}

struct WinitTreeApp<A: AeonTreeApp> {
    config: AeonAppConfig,
    host: AeonTreeHost<A>,
    // Drop GPU before window so surface/device tear down while window is live.
    gpu: Option<GpuState>,
    gpu_hook: Option<Box<dyn GpuRenderHook>>,
    window: Option<Arc<Window>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    proxy: EventLoopProxy<TreeRuntimeUserEvent>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    accesskit: Option<accesskit_winit::Adapter>,
    #[cfg(target_os = "android")]
    android_app: winit::platform::android::activity::AndroidApp,
    a11y_title: String,
    tokio_rt: tokio::runtime::Runtime,
    ime_target: Option<NodeId>,
    ime_cursor_area: Option<(i32, i32, i32, i32)>,
    pending_resize: Option<(u32, u32)>,
    pending_pointer: Option<(f32, f32)>,
    cursor_grabbed: bool,
    suspended: bool,
    touch_epoch: std::time::Instant,
}

impl<A: AeonTreeApp> WinitTreeApp<A> {
    fn scale_factor(&self) -> f64 {
        self.window.as_ref().map_or(1.0, |w| w.scale_factor())
    }

    fn request_redraw(&self) {
        if let Some(win) = &self.window {
            win.request_redraw();
        }
    }

    fn sync_window_title(&mut self) {
        if let Some(title) = self.host.take_pending_title() {
            self.a11y_title = title.clone();
            if let Some(win) = &self.window {
                win.set_title(&title);
            }
        }
    }

    fn sync_accessibility(&mut self) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let Some(adapter) = &mut self.accesskit else {
                return;
            };
            let host = &mut self.host;
            let title = &self.a11y_title;
            adapter.update_if_active(|| host.accessibility_tree(title));
        }
    }

    fn check_exit(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if self.host.exit_requested() {
            self.release_cursor_grab();
            self.gpu = None;
            self.window = None;
            event_loop.exit();
            return true;
        }
        false
    }

    fn sync_window_ime(&mut self) {
        let window_focused = !self.suspended && self.window.as_ref().is_some_and(|w| w.has_focus());
        let request = self.host.sync_soft_keyboard(window_focused);
        let target = request.map(|r| r.target);
        if let Some(window) = &self.window {
            if target != self.ime_target {
                self.host.session.cancel_ime();
                window.set_ime_allowed(false);
                self.ime_cursor_area = None;
                if let Some(req) = request {
                    window.set_ime_purpose(if req.input_type == crate::input::InputTypeHint::Password {
                        ImePurpose::Password
                    } else {
                        ImePurpose::Normal
                    });
                    window.set_ime_allowed(true);
                    #[cfg(target_os = "android")]
                    if self.host.active_soft_keyboard_provider().is_none() {
                        self.android_app.show_soft_input(false);
                    }
                } else {
                    #[cfg(target_os = "android")]
                    if self.host.active_soft_keyboard_provider().is_none() {
                        self.android_app.hide_soft_input(false);
                    }
                }
                self.ime_target = target;
            }
            if let Some(rect) = target.and_then(|id| self.host.session.ime_cursor_rect(id)) {
                let area = (
                    rect.x.round() as i32,
                    rect.y.round() as i32,
                    rect.width.max(1.0).round() as i32,
                    rect.height.max(1.0).round() as i32,
                );
                if self.ime_cursor_area != Some(area) {
                    self.ime_cursor_area = Some(area);
                    window.set_ime_cursor_area(
                        LogicalPosition::new(area.0 as f64, area.1 as f64),
                        LogicalSize::new(area.2 as f64, area.3 as f64),
                    );
                }
            }
        }
    }

    fn flush_resize(&mut self) -> bool {
        let Some((width, height)) = self.pending_resize.take() else {
            return false;
        };
        if let Some(gpu) = &mut self.gpu {
            gpu.resize(width, height);
        }
        if width == 0 || height == 0 {
            return false;
        }
        let scale = self.scale_factor() as f32;
        let sf = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let _guard = self.tokio_rt.enter();
        self.host.resize(width as f32 / sf, height as f32 / sf, sf);
        true
    }

    fn flush_pointer(&mut self) {
        if let Some((x, y)) = self.pending_pointer.take() {
            let _guard = self.tokio_rt.enter();
            let outcome = self.host.pointer_move(x, y);
            if outcome.changed || self.host.sync() {
                self.request_redraw();
            }
        }
    }

    fn release_cursor_grab(&mut self) {
        if let Some(window) = &self.window {
            let _ = window.set_cursor_grab(CursorGrabMode::None);
            window.set_cursor_visible(true);
        }
        if self.cursor_grabbed {
            self.cursor_grabbed = false;
            if let Some(hook) = &mut self.gpu_hook {
                hook.on_cursor_grab_changed(false);
            }
        }
    }

    fn sync_cursor_grab(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let want = window.has_focus()
            && self
                .gpu_hook
                .as_ref()
                .is_some_and(|hook| hook.wants_cursor_grab());
        if want == self.cursor_grabbed {
            return;
        }
        if want {
            let grabbed = window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
                .is_ok();
            if grabbed {
                window.set_cursor_visible(false);
                self.cursor_grabbed = true;
                if let Some(hook) = &mut self.gpu_hook {
                    hook.on_cursor_grab_changed(true);
                }
            } else if let Some(hook) = &mut self.gpu_hook {
                hook.on_cursor_grab_changed(false);
            }
        } else {
            self.release_cursor_grab();
        }
    }
}

impl<A: AeonTreeApp> ApplicationHandler<TreeRuntimeUserEvent> for WinitTreeApp<A> {
    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        self.suspended = true;
        self.release_cursor_grab();
        self.ime_target = None;
        self.ime_cursor_area = None;
        if let Some(window) = &self.window {
            window.set_ime_allowed(false);
        }
        #[cfg(target_os = "android")]
        if self.host.active_soft_keyboard_provider().is_none() {
            self.android_app.hide_soft_input(false);
        }
        {
            let _guard = self.tokio_rt.enter();
            self.host.suspended();
        }
        // Drop wgpu::Surface before the native window (e.g. Android ANativeWindow) is destroyed,
        // preserving wgpu::Device/Queue/Vello pipelines and AeonTreeApp state.
        if let Some(gpu) = &mut self.gpu {
            gpu.drop_surface();
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            self.accesskit = None;
        }
        self.window = None;
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let was_suspended = self.suspended;
        self.suspended = false;
        if self.window.is_some() && self.gpu.as_ref().is_some_and(GpuState::has_surface) {
            return;
        }
        let window = if let Some(existing) = self.window.clone() {
            existing
        } else {
            let initial_title = self
                .host
                .take_pending_title()
                .unwrap_or_else(|| self.config.title.clone());
            self.a11y_title = initial_title.clone();
            let attrs = crate::runtime::apply_window_identity_and_icon(
                WindowAttributes::default()
                    .with_title(initial_title)
                    .with_visible(false)
                    .with_decorations(self.config.decorations)
                    .with_resizable(self.config.resizable)
                    .with_inner_size(LogicalSize::new(
                        self.config.width as f64,
                        self.config.height as f64,
                    )),
                &self.config,
            );
            let win = Arc::new(
                event_loop
                    .create_window(attrs)
                    .expect("failed to create winit window"),
            );
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                let adapter = accesskit_winit::Adapter::with_event_loop_proxy(
                    event_loop,
                    &win,
                    self.proxy.clone(),
                );
                self.accesskit = Some(adapter);
            }
            win.set_visible(true);
            self.window = Some(win.clone());
            win
        };
        let phys = window.inner_size();
        let scale = window.scale_factor() as f32;
        let sf = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        {
            let _guard = self.tokio_rt.enter();
            if phys.width > 0 && phys.height > 0 {
                self.host
                    .resize(phys.width as f32 / sf, phys.height as f32 / sf, sf);
            }
            let live_insets = current_viewport_insets();
            if live_insets != self.host.session.viewport_insets() {
                self.host.set_viewport_insets(live_insets);
            }
            if was_suspended {
                self.host.resumed();
            }
        }
        let reattached = self
            .gpu
            .as_mut()
            .is_some_and(|gpu| gpu.reattach_surface(window.clone(), phys.width, phys.height));
        if !reattached {
            if let Some(old_gpu) = self.gpu.take() {
                old_gpu.dispose();
            }
            self.gpu = Some(GpuState::new(window.clone(), phys.width, phys.height));
        }
        window.request_redraw();
        self.sync_window_ime();
        self.sync_cursor_grab();
        self.check_exit(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TreeRuntimeUserEvent) {
        let _guard = self.tokio_rt.enter();
        match event {
            TreeRuntimeUserEvent::Wake => {
                if self.host.wake() {
                    self.request_redraw();
                }
            }
            TreeRuntimeUserEvent::InsetsChanged(insets) => {
                if self.host.set_viewport_insets(insets) {
                    self.request_redraw();
                }
            }
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            TreeRuntimeUserEvent::AccessKit(ak_event) => match ak_event.window_event {
                accesskit_winit::WindowEvent::InitialTreeRequested => {
                    self.sync_accessibility();
                }
                accesskit_winit::WindowEvent::ActionRequested(req) => {
                    if self.host.dispatch_accesskit_action(&req) {
                        self.sync_accessibility();
                        self.request_redraw();
                    }
                }
                accesskit_winit::WindowEvent::AccessibilityDeactivated => {}
            },
        }
        self.sync_window_title();
        self.sync_window_ime();
        self.sync_cursor_grab();
        self.check_exit(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.suspended {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        if self.flush_resize() && self.host.sync() {
            self.request_redraw();
        }
        self.flush_pointer();
        let now = self.touch_epoch.elapsed().as_secs_f64();
        {
            let _guard = self.tokio_rt.enter();
            if self.host.tick_touch(now) {
                self.request_redraw();
            }
        }
        if let Some(delay) = self.host.touch_next_wake_delay(now) {
            event_loop.set_control_flow(ControlFlow::WaitUntil(std::time::Instant::now() + delay));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
        self.sync_window_title();
        self.sync_window_ime();
        self.sync_cursor_grab();
        self.check_exit(event_loop);
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            if self.cursor_grabbed {
                if let Some(hook) = &mut self.gpu_hook {
                    hook.on_mouse_motion(dx, dy);
                }
            }
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.release_cursor_grab();
        // Tear down GPU and AccessKit before the Wayland/X11 display connection closes.
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            self.accesskit = None;
        }
        self.gpu = None;
        self.window = None;
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if let (Some(adapter), Some(window)) = (&mut self.accesskit, &self.window) {
            adapter.process_event(window, &event);
        }
        let scale = self.scale_factor() as f32;
        if !matches!(event, WindowEvent::Resized(_))
            && self.flush_resize()
            && !matches!(event, WindowEvent::RedrawRequested)
        {
            self.host.sync();
            self.request_redraw();
        }
        if !matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::Resized(_)) {
            self.flush_pointer();
        }
        match event {
            WindowEvent::CloseRequested => {
                self.release_cursor_grab();
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                {
                    self.accesskit = None;
                }
                self.gpu = None;
                self.window = None;
                event_loop.exit();
                return;
            }
            WindowEvent::Focused(false) => {
                self.release_cursor_grab();
                self.ime_target = None;
                self.ime_cursor_area = None;
                if let Some(window) = &self.window {
                    window.set_ime_allowed(false);
                }
                #[cfg(target_os = "android")]
                if self.host.active_soft_keyboard_provider().is_none() {
                    self.android_app.hide_soft_input(false);
                }
                self.host.sync_soft_keyboard(false);
                let _guard = self.tokio_rt.enter();
                self.host.window_focused(false);
                self.request_redraw();
                self.sync_window_title();
                self.check_exit(event_loop);
                return;
            }
            WindowEvent::Focused(true) => {
                let _guard = self.tokio_rt.enter();
                self.host.window_focused(true);
                self.sync_cursor_grab();
            }
            WindowEvent::Ime(ev) => {
                let _guard = self.tokio_rt.enter();
                self.host.ime(ev);
                self.request_redraw();
            }
            WindowEvent::Resized(size) => {
                self.pending_resize = Some((size.width, size.height));
                if size.width > 0 && size.height > 0 {
                    self.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(win) = &self.window {
                    let phys = win.inner_size();
                    let sf = scale_factor as f32;
                    if sf.is_finite() && sf > 0.0 {
                        self.host.session.set_scale_factor(sf);
                    }
                    if phys.width > 0 && phys.height > 0 {
                        self.pending_resize = Some((phys.width, phys.height));
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.host.session.modifiers = translate_tree_modifiers(mods.state());
            }
            WindowEvent::CursorMoved { position, .. } => {
                if !self.cursor_grabbed
                    && self.host.session.layout_engine.css_environment.hover
                    && self.host.touch_state() == TouchState::Idle
                {
                    let x = position.x as f32 / scale;
                    let y = position.y as f32 / scale;
                    self.pending_pointer = Some((x, y));
                }
            }
            WindowEvent::Touch(touch) => {
                let sf = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
                let x = touch.location.x as f32 / sf;
                let y = touch.location.y as f32 / sf;
                let now = self.touch_epoch.elapsed().as_secs_f64();
                let _guard = self.tokio_rt.enter();
                let changed = match touch.phase {
                    TouchPhase::Started => self.host.touch_start(touch.id, x, y, now),
                    TouchPhase::Moved => self.host.touch_move(touch.id, x, y, now),
                    TouchPhase::Ended => self.host.touch_end(touch.id, x, y, now),
                    TouchPhase::Cancelled => self.host.touch_cancel(touch.id),
                };
                if changed {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let btn = translate_pointer_button(button);
                let (x, y) = (self.host.session.cursor_x, self.host.session.cursor_y);
                let _guard = self.tokio_rt.enter();
                match state {
                    ElementState::Pressed => {
                        let outcome = self.host.pointer_down(x, y, btn);
                        if outcome.should_drag_window {
                            if let Some(win) = &self.window {
                                let _ = win.drag_window();
                            }
                        }
                        self.request_redraw();
                    }
                    ElementState::Released => {
                        self.host.pointer_up(x, y, btn);
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(lx, ly) => (lx * 32.0, ly * 32.0),
                    MouseScrollDelta::PixelDelta(pos) => (pos.x as f32 / scale, pos.y as f32 / scale),
                };
                let (x, y) = (self.host.session.cursor_x, self.host.session.cursor_y);
                let _guard = self.tokio_rt.enter();
                if self.host.wheel(x, y, dx, dy) || self.host.sync() {
                    self.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let key = translate_tree_key(&event.logical_key);
                let code = translate_tree_code(event.physical_key);
                let _guard = self.tokio_rt.enter();
                match event.state {
                    ElementState::Pressed => {
                        let text = event.text.as_ref().map(|s| s.as_str());
                        self.host.key_down(key, code, text, event.repeat);
                        self.request_redraw();
                    }
                    ElementState::Released => {
                        self.host.key_up(key, code);
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                if self.suspended || self.gpu.as_ref().is_none_or(|gpu| !gpu.has_surface()) {
                    return;
                }
                self.flush_resize();
                self.host.session.set_scale_factor(scale);
                if self.host.session.tree.dirty_layout {
                    self.host.session.relayout();
                }
                if let (Some(gpu), Some(hook)) = (&mut self.gpu, &mut self.gpu_hook) {
                    let mut requests = Vec::new();
                    for node in self.host.session.tree.nodes.iter().flatten() {
                        let Some(surface_id) = node.attr("data-aeon-gpu-surface") else {
                            continue;
                        };
                        let Some(computed) = self.host.session.layout.get(node.id) else {
                            continue;
                        };
                        if computed.style.display == Display::None
                            || computed.style.visibility_hidden
                            || computed.abs_rect.width <= 0.0
                            || computed.abs_rect.height <= 0.0
                        {
                            continue;
                        }
                        let pw = (computed.abs_rect.width * scale)
                            .round()
                            .clamp(1.0, gpu.max_texture_dim as f32) as u32;
                        let ph = (computed.abs_rect.height * scale)
                            .round()
                            .clamp(1.0, gpu.max_texture_dim as f32) as u32;
                        requests.push(GpuSurfaceRequest {
                            node_id: node.id,
                            surface_id: surface_id.to_string(),
                            logical_rect: computed.abs_rect,
                            physical_width: pw,
                            physical_height: ph,
                            scale_factor: scale,
                        });
                    }
                    let surface_images = gpu.sync_surfaces(hook.as_mut(), &requests);
                    self.host.session.painter.set_gpu_surfaces(surface_images);
                }
                let motion_active = if self.host.session.has_active_motion() {
                    self.host.session.advance_motion_live()
                } else {
                    false
                };
                let base_color = self.config.background.unwrap_or(self.host.session.tokens.bg);
                let scene = self.host.session.paint_scene();
                let mut needs_redraw = if let Some(gpu) = &mut self.gpu {
                    if (scale - 1.0).abs() > 0.01 {
                        let mut scaled = vello::Scene::new();
                        scaled.append(scene, Some(kurbo::Affine::scale(scale as f64)));
                        gpu.render(&scaled, base_color)
                    } else {
                        gpu.render(scene, base_color)
                    }
                } else {
                    false
                };
                if self.gpu.as_ref().is_some_and(GpuState::needs_rebuild) {
                    if let Some(old_gpu) = self.gpu.take() {
                        old_gpu.dispose();
                    }
                    if GpuState::try_begin_rebuild() {
                        if let Some(window) = self.window.clone() {
                            let phys = window.inner_size();
                            self.gpu = Some(GpuState::new(window, phys.width, phys.height));
                            needs_redraw = true;
                        }
                    } else {
                        eprintln!("[aeon-native] GPU rebuild budget exhausted; pausing renders");
                    }
                }
                let hook_wants_redraw = self
                    .gpu_hook
                    .as_ref()
                    .is_some_and(|hook| hook.wants_redraw());
                if needs_redraw || hook_wants_redraw || motion_active || self.host.session.has_active_motion() {
                    self.request_redraw();
                }
                self.sync_accessibility();
            }
            _ => {}
        }
        self.sync_window_title();
        self.sync_window_ime();
        self.sync_cursor_grab();
        self.check_exit(event_loop);
    }
}

fn translate_pointer_button(button: WinitMouseButton) -> PointerButton {
    match button {
        WinitMouseButton::Left => PointerButton::Primary,
        WinitMouseButton::Right => PointerButton::Secondary,
        WinitMouseButton::Middle => PointerButton::Auxiliary,
        WinitMouseButton::Back => PointerButton::Fourth,
        WinitMouseButton::Forward => PointerButton::Fifth,
        WinitMouseButton::Other(_) => PointerButton::Unknown,
    }
}

fn translate_tree_modifiers(state: winit::keyboard::ModifiersState) -> Modifiers {
    crate::input::translate_modifiers(state)
}

fn translate_tree_key(key: &WinitKey) -> Key {
    crate::input::translate_key(key)
}

fn translate_tree_code(physical: PhysicalKey) -> Code {
    crate::input::translate_code(physical)
}
