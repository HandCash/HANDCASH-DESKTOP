//! Winit 0.30 + wgpu 26 + Vello 0.6 native runtime, headless session, and event dispatch.

use std::collections::HashMap;
use std::sync::Arc;
#[cfg(feature = "dioxus")]
use std::future::Future;
#[cfg(feature = "dioxus")]
use std::pin::pin;
#[cfg(feature = "dioxus")]
use std::rc::Rc;
#[cfg(feature = "dioxus")]
use std::sync::Once;
#[cfg(feature = "dioxus")]
use std::task::{Context, Poll, Wake, Waker};

#[cfg(feature = "dioxus")]
use dioxus_core::{Element, ElementId, VirtualDom};
#[cfg(feature = "dioxus")]
use dioxus_html::geometry::{ClientPoint, Coordinates, ElementPoint, PagePoint, ScreenPoint};
#[cfg(feature = "dioxus")]
use dioxus_html::input_data::{MouseButton, MouseButtonSet};
#[cfg(feature = "dioxus")]
use dioxus_html::point_interaction::SerializedPointInteraction;
#[cfg(feature = "dioxus")]
use dioxus_html::{
    Code, Key, Location, Modifiers, PlatformEventData, SerializedFocusData, SerializedFormData,
    SerializedHtmlEventConverter, SerializedKeyboardData, SerializedMouseData, SerializedWheelData,
};
use vello::{AaConfig, AaSupport, RenderParams, Renderer, RendererOptions};
#[cfg(feature = "dioxus")]
use winit::application::ApplicationHandler;
#[cfg(feature = "dioxus")]
use winit::dpi::{LogicalPosition, LogicalSize};
#[cfg(feature = "dioxus")]
use winit::event::{
    DeviceEvent, DeviceId, ElementState, Ime, MouseButton as WinitMouseButton, MouseScrollDelta,
    TouchPhase, WindowEvent,
};
use winit::event_loop::EventLoopProxy;
#[cfg(feature = "dioxus")]
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
#[cfg(feature = "dioxus")]
use winit::keyboard::{Key as WinitKey, PhysicalKey};
use winit::window::{Window, WindowAttributes};
#[cfg(feature = "dioxus")]
use winit::window::{CursorGrabMode, ImePurpose, UserAttentionType, WindowId};

#[cfg(feature = "dioxus")]
use crate::layout::{hit_test, LayoutEngine};
#[cfg(feature = "dioxus")]
use crate::mutations::TreeMutationWriter;
#[cfg(feature = "dioxus")]
use crate::paint::VelloPainter;
use crate::style::Color;
#[cfg(feature = "dioxus")]
use crate::style::{Display, ThemeTokens};
#[cfg(feature = "dioxus")]
use crate::theme::{active_theme_from_nodes, tokens_for};
use crate::tree::AeonTree;
use crate::types::{ComputedLayout, NodeId, Rect};
#[cfg(feature = "dioxus")]
use crate::types::{ImePreedit, NodeData};
#[cfg(feature = "dioxus")]
use crate::{AeonMode, AeonTheme};

/// IME ownership is captured at enable time, never resolved from later focus.
#[cfg(feature = "dioxus")]
#[derive(Debug, Clone, Copy, Default)]
enum ImeOwner {
    #[default]
    Disabled,
    Enabled(NodeId),
}

#[cfg(feature = "dioxus")]
static INIT_CONVERTER: Once = Once::new();

/// Ensure `dioxus-html`'s event converter is installed once per process.
#[cfg(feature = "dioxus")]
pub fn ensure_event_converter() {
    INIT_CONVERTER.call_once(|| {
        dioxus_html::set_event_converter(Box::new(SerializedHtmlEventConverter));
    });
}

/// RGBA8 window icon pixel data for [`AeonAppConfig::icon`].
#[derive(Debug, Clone)]
pub struct AeonWindowIcon {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl AeonWindowIcon {
    /// Construct an icon from tightly packed RGBA8 pixels.
    pub fn from_rgba(rgba: Vec<u8>, width: u32, height: u32) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if width == 0 || height == 0 || rgba.len() != expected {
            return None;
        }
        Some(Self { rgba, width, height })
    }

    /// Decode an embedded PNG into an RGBA8 window icon.
    pub fn from_png_bytes(bytes: &[u8]) -> Option<Self> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).ok()?;
        let raw = &buf[..info.buffer_size()];
        let rgba = match info.color_type {
            png::ColorType::Rgba => raw.to_vec(),
            png::ColorType::Rgb => {
                let mut out = Vec::with_capacity((info.width as usize) * (info.height as usize) * 4);
                for chunk in raw.chunks_exact(3) {
                    out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
                }
                out
            }
            png::ColorType::GrayscaleAlpha => {
                let mut out = Vec::with_capacity((info.width as usize) * (info.height as usize) * 4);
                for chunk in raw.chunks_exact(2) {
                    out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
                }
                out
            }
            png::ColorType::Grayscale => {
                let mut out = Vec::with_capacity((info.width as usize) * (info.height as usize) * 4);
                for &g in raw {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                out
            }
            _ => return None,
        };
        Self::from_rgba(rgba, info.width, info.height)
    }
}

/// Configuration for a native [`run_with_config`] window.
#[derive(Debug, Clone)]
pub struct AeonAppConfig {
    pub title: String,
    /// Wayland `app_id` and X11 `WM_CLASS` so desktop launchers/taskbars match the `.desktop` entry.
    pub app_id: Option<String>,
    /// Optional window icon (sets `_NET_WM_ICON` on X11 and window/taskbar icon on Windows).
    pub icon: Option<AeonWindowIcon>,
    pub width: f32,
    pub height: f32,
    pub decorations: bool,
    pub resizable: bool,
    pub background: Option<Color>,
    pub default_stylesheet: crate::css::DefaultStylesheet,
}

impl AeonAppConfig {
    /// Create a window configuration with the given title and default dimensions.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    /// Set initial logical window dimensions (`width`, `height`).
    pub fn with_size(mut self, width: f32, height: f32) -> Self {
        self.width = width;
        self.height = height;
        self
    }
}

impl Default for AeonAppConfig {
    fn default() -> Self {
        Self {
            title: "Aeon Native".to_string(),
            app_id: None,
            icon: None,
            width: 1120.0,
            height: 760.0,
            decorations: true,
            resizable: true,
            background: None,
            default_stylesheet: crate::css::DefaultStylesheet::Auto,
        }
    }
}

pub(crate) fn apply_window_identity_and_icon(
    mut attrs: WindowAttributes,
    config: &AeonAppConfig,
) -> WindowAttributes {
    #[cfg(any(
        target_os = "linux",
        target_os = "dragonfly",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
    ))]
    if let Some(ref app_id) = config.app_id {
        if !app_id.is_empty() {
            attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(
                attrs,
                app_id.as_str(),
                app_id.as_str(),
            );
            attrs = winit::platform::x11::WindowAttributesExtX11::with_name(
                attrs,
                app_id.as_str(),
                app_id.as_str(),
            );
        }
    }
    if let Some(ref icon) = config.icon {
        if let Ok(winit_icon) =
            winit::window::Icon::from_rgba(icon.rgba.clone(), icon.width, icon.height)
        {
            attrs = attrs.with_window_icon(Some(winit_icon));
        }
    }
    attrs
}

/// Outcome of dispatching a pointer-move event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PointerMoveOutcome {
    pub hovered: Option<NodeId>,
    pub changed: bool,
}

/// Outcome of dispatching a pointer-down event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PointerDownOutcome {
    pub hit: Option<NodeId>,
    pub focused: Option<NodeId>,
    pub should_drag_window: bool,
}

/// Self-contained headless + windowed renderer session driving Dioxus `VirtualDom` ->
/// `AeonTree` -> `ThemeTokens` -> `LayoutEngine` -> `VelloPainter`.
#[cfg(feature = "dioxus")]
pub struct AeonNativeSession {
    pub dom: VirtualDom,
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
    pub held_buttons: MouseButtonSet,
    click_tracker: crate::selection::ClickTracker,
    active_drag: Option<crate::selection::ActiveSelectionDrag>,
    ime_owner: ImeOwner,
    autofocused: std::collections::HashSet<NodeId>,
    clipboard_reader: Option<Box<dyn FnMut() -> Option<String>>>,
    clipboard_writer: Option<Box<dyn FnMut(String)>>,
    clipboard_provider: Option<Arc<dyn crate::clipboard::ClipboardProvider>>,
    relayout_since_paint: bool,
}

#[cfg(feature = "dioxus")]
impl AeonNativeSession {
    /// Mount a root component function and run the initial rebuild + layout pass.
    pub fn new(app: fn() -> Element, viewport_width: f32, viewport_height: f32) -> Self {
        ensure_event_converter();
        let dom = VirtualDom::new(app);
        Self::from_virtual_dom(dom, viewport_width, viewport_height)
    }

    /// Mount a root component function with props and run the initial rebuild + layout pass.
    pub fn new_with_props<P: Clone + 'static>(
        app: fn(P) -> Element,
        props: P,
        viewport_width: f32,
        viewport_height: f32,
    ) -> Self {
        ensure_event_converter();
        let dom = VirtualDom::new_with_props(app, props);
        Self::from_virtual_dom(dom, viewport_width, viewport_height)
    }

    /// Construct a session around an already-created `VirtualDom`.
    pub fn from_virtual_dom(mut dom: VirtualDom, viewport_width: f32, viewport_height: f32) -> Self {
        ensure_event_converter();
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        let (theme, mode) = active_theme_from_nodes(&tree.nodes, tree.root);
        let tokens = tokens_for(theme, mode);
        let mut layout_engine = LayoutEngine::new();
        let mut layout = layout_engine.compute(
            &tree.nodes,
            tree.root,
            viewport_width,
            viewport_height,
            &tokens,
        );
        sync_scroll_bounds(&mut tree, &mut layout);
        tree.dirty_layout = false;
        let mut painter = VelloPainter::new();
        painter.paint(&tree.nodes, tree.root, &layout, &tokens);
        tree.dirty_paint = false;

        let mut session = Self {
            dom,
            tree,
            layout_engine,
            painter,
            theme,
            mode,
            tokens,
            layout,
            viewport_width,
            viewport_height,
            scale_factor: 1.0,
            cursor_x: 0.0,
            cursor_y: 0.0,
            modifiers: Modifiers::empty(),
            held_buttons: MouseButtonSet::empty(),
            click_tracker: crate::selection::ClickTracker::default(),
            active_drag: None,
            ime_owner: ImeOwner::Disabled,
            autofocused: std::collections::HashSet::new(),
            clipboard_reader: None,
            clipboard_writer: None,
            clipboard_provider: None,
            relayout_since_paint: false,
        };
        session.sync_autofocus();
        if session.tree.dirty_layout || session.tree.dirty_paint {
            session.sync();
        }
        session
    }

    /// Override OS clipboard reading (primarily for deterministic headless tests).
    pub fn set_clipboard_reader<F: FnMut() -> Option<String> + 'static>(&mut self, reader: F) {
        self.clipboard_reader = Some(Box::new(reader));
    }

    /// Override OS clipboard writing (primarily for deterministic headless tests).
    pub fn set_clipboard_writer<F: FnMut(String) + 'static>(&mut self, writer: F) {
        self.clipboard_writer = Some(Box::new(writer));
    }

    /// Attach a pluggable [`crate::clipboard::ClipboardProvider`] for this session.
    pub fn set_clipboard_provider(&mut self, provider: Arc<dyn crate::clipboard::ClipboardProvider>) {
        self.clipboard_provider = Some(provider);
    }

    /// Update live platform safe-area and soft-keyboard viewport insets, triggering
    /// CSS `env(...)` re-resolution and Taffy relayout when changed.
    pub fn set_viewport_insets(&mut self, insets: crate::css::ViewportInsets) -> bool {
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

    /// Returns the currently active platform viewport insets.
    pub fn viewport_insets(&self) -> crate::css::ViewportInsets {
        self.layout_engine.css_environment.insets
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

    /// Paste text directly into the currently focused editable text input or textarea.
    pub fn paste_text(&mut self, text: &str) -> bool {
        let Some(focused_id) = self.editable_focus() else {
            return false;
        };
        let changed = self.paste_into_node(focused_id, text);
        self.sync();
        changed
    }

    /// Configure whether the built-in Aeon UI default stylesheet is prepended before author `<style>` rules.
    pub fn set_default_stylesheet(&mut self, mode: crate::css::DefaultStylesheet) {
        if self.layout_engine.default_stylesheet() != mode {
            self.layout_engine.set_default_stylesheet(mode);
            self.tree.dirty_layout = true;
            self.tree.dirty_paint = true;
        }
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

    /// Flush pending Dioxus updates and recompute layout/scene if dirty. Returns `true` if repainted.
    pub fn sync(&mut self) -> bool {
        self.dom.process_events();
        self.dom
            .render_immediate(&mut TreeMutationWriter::new(&mut self.tree));
        if let ImeOwner::Enabled(owner) = self.ime_owner {
            if self.editable_focus() != Some(owner) {
                self.cancel_ime();
            }
        }
        self.sync_autofocus();
        if self.tree.dirty_layout {
            self.relayout();
        }
        if let Some(blurred) = self.tree.validate_focus(Some(&self.layout)) {
            self.cancel_ime();
            self.dispatch_focus_event(blurred, "blur");
            self.dispatch_focus_event(blurred, "focusout");
        }
        if self.tree.dirty_paint || self.painter.is_dirty() {
            self.paint_scene();
            return true;
        }
        false
    }

    /// Build a deterministic layout-box and interaction-state dump of the current session.
    pub fn dump_layout(&mut self) -> crate::headless::LayoutDump {
        self.sync();
        crate::headless::LayoutDump::from_session(self)
    }

    /// Serialize the current layout-box and interaction-state dump to deterministic compact JSON.
    pub fn dump_layout_json(&mut self) -> String {
        self.dump_layout().to_json()
    }

    /// Render the current session offscreen into an RGBA8 [`crate::headless::RenderedFrame`].
    pub fn render_to_rgba(
        &mut self,
    ) -> Result<crate::headless::RenderedFrame, crate::headless::HeadlessRenderError> {
        let mut renderer = crate::headless::HeadlessRenderer::new()?;
        renderer.render_session(self, crate::headless::HeadlessRenderOptions::default())
    }

    /// Render the current session offscreen and encode deterministic PNG bytes.
    pub fn render_to_png(&mut self) -> Result<Vec<u8>, crate::headless::HeadlessRenderError> {
        let mut renderer = crate::headless::HeadlessRenderer::new()?;
        renderer.render_session_png(self, crate::headless::HeadlessRenderOptions::default())
    }

    /// Render the current session offscreen and write a deterministic PNG file to `path`.
    pub fn save_png(
        &mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), crate::headless::HeadlessRenderError> {
        let bytes = self.render_to_png()?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    /// Programmatically move keyboard focus to `target` (or clear it when `None`),
    /// firing `blur`/`focusout` and `focus`/`focusin` events and placing the caret at end of text.
    pub fn focus_node(&mut self, target: Option<NodeId>) {
        let resolved = target.filter(|&id| {
            self.tree
                .get(id)
                .is_some_and(crate::types::NodeData::is_focusable)
        });
        self.update_focus(resolved);
        if let Some(fid) = resolved {
            if let Some(node) = self.tree.get_mut(fid) {
                if node.is_text_input() {
                    node.caret_pos = node.input_value.len();
                }
            }
        }
        self.sync();
    }

    /// Programmatically focus the first focusable node whose HTML `id` equals `html_id`.
    pub fn focus_by_id(&mut self, html_id: &str) -> Option<NodeId> {
        let id = self.tree.find_by_id(html_id)?;
        self.focus_node(Some(id));
        (self.tree.focused == Some(id)).then_some(id)
    }

    /// Clear keyboard focus.
    pub fn blur(&mut self) {
        self.focus_node(None);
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
            self.update_focus(Some(target));
            if let Some(node) = self.tree.get_mut(target) {
                if node.is_text_input() {
                    node.caret_pos = node.input_value.len();
                }
            }
        }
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

    /// Project the current laid-out tree and statechart attributes into an AccessKit [`accesskit::TreeUpdate`].
    pub fn accessibility_tree(&mut self, title: &str) -> accesskit::TreeUpdate {
        self.sync();
        crate::a11y::build_tree_update(&self.tree, &self.layout, title, self.scale_factor)
    }

    /// Apply an OS assistive-technology [`accesskit::ActionRequest`] directly to this Dioxus session.
    /// Returns `true` if the action was handled and the session may need a redraw.
    pub fn dispatch_accesskit_action(&mut self, request: &accesskit::ActionRequest) -> bool {
        let Some(action) = crate::a11y::translate_action_request(request) else {
            return false;
        };
        match action {
            crate::a11y::A11yAction::Focus(target) => {
                if !self.tree.is_node_effectively_focusable(target, Some(&self.layout)) {
                    return false;
                }
                self.update_focus(Some(target));
                if let Some(node) = self.tree.get_mut(target) {
                    if node.is_text_input() {
                        node.caret_pos = node.input_value.len();
                    }
                }
                self.sync();
                true
            }
            crate::a11y::A11yAction::Blur(target) => {
                if self.tree.focused != Some(target) {
                    return false;
                }
                self.update_focus(None);
                self.sync();
                true
            }
            crate::a11y::A11yAction::Click(target) => {
                if self.tree.get(target).is_none_or(NodeData::is_disabled) {
                    return false;
                }
                let (x, y) = self.layout.get(target).map_or((0.0, 0.0), |c| {
                    (
                        c.abs_rect.x + c.abs_rect.width * 0.5,
                        c.abs_rect.y + c.abs_rect.height * 0.5,
                    )
                });
                self.dispatch_click_at(target, x, y);
                self.sync();
                true
            }
            crate::a11y::A11yAction::SetValue { target, value } => {
                let editable = self
                    .tree
                    .get(target)
                    .is_some_and(|n| n.is_text_input() && !n.is_disabled() && !n.is_read_only());
                if !editable {
                    return false;
                }
                if let Some(node) = self.tree.get_mut(target) {
                    node.input_value = value.clone();
                    node.caret_pos = node.input_value.len();
                    node.preedit = None;
                }
                self.tree.dirty_layout = true;
                self.tree.mark_paint_dirty(target);
                self.dispatch_form_event(target, "input", value);
                self.sync();
                true
            }
            crate::a11y::A11yAction::Scroll { target, dx, dy } => {
                let (x, y) = self.layout.get(target).map_or((0.0, 0.0), |c| {
                    (
                        c.abs_rect.x + c.abs_rect.width * 0.5,
                        c.abs_rect.y + c.abs_rect.height * 0.5,
                    )
                });
                let scrolled = self.dispatch_wheel(x, y, dx, dy);
                self.sync();
                scrolled
            }
        }
    }

    /// Return the currently selected text from either the focused non-password input
    /// or the active static document text selection.
    pub fn selected_text(&self) -> Option<String> {
        if let Some(fid) = self.tree.focused {
            if let Some(sel) = self
                .tree
                .get(fid)
                .filter(|n| n.is_text_input() && !n.is_password())
                .and_then(|n| n.selected_text().map(str::to_owned))
            {
                return Some(sel);
            }
        }
        self.tree.selected_document_text()
    }

    /// Copy the current non-password input selection or static document text selection
    /// to the active clipboard provider.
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

    /// Dispatch a pointer movement, updating hover state and firing `mousemove`/`mouseenter`/`mouseleave`.
    pub fn dispatch_pointer_move(&mut self, x: f32, y: f32) -> PointerMoveOutcome {
        self.cursor_x = x;
        self.cursor_y = y;
        let prev = self.tree.hovered;
        let next = self.hit_test(x, y);
        let hover_changed = prev != next;
        if hover_changed {
            if let Some(old_id) = prev {
                self.dispatch_mouse_event(old_id, "mouseleave", None, x, y, false);
            }
            self.tree.set_hover(next);
            if let Some(new_id) = next {
                self.dispatch_mouse_event(new_id, "mouseenter", None, x, y, false);
            }
        }
        let selection_changed = self.update_selection_drag(x, y);
        let has_mousemove = next.is_some_and(|hit| {
            self.tree
                .ancestors(hit)
                .into_iter()
                .any(|id| self.tree.get(id).is_some_and(|n| n.listeners.contains("mousemove")))
        });
        if has_mousemove {
            if let Some(hit) = next {
                self.dispatch_mouse_event(hit, "mousemove", None, x, y, true);
            }
        }
        if hover_changed || has_mousemove {
            self.sync();
        }
        PointerMoveOutcome {
            hovered: next,
            changed: hover_changed || selection_changed,
        }
    }

    /// Dispatch a pointer button press, updating focus/active state, drag-region, selection, and `mousedown`.
    pub fn dispatch_pointer_down(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
    ) -> PointerDownOutcome {
        self.cursor_x = x;
        self.cursor_y = y;
        self.held_buttons.insert(button);
        let hit = self.hit_test(x, y);
        let should_drag_window =
            button == MouseButton::Primary && hit.is_some_and(|id| self.is_drag_target(id));

        self.tree.set_active(hit);
        let prev_focused = self.tree.focused;
        let focus_target = hit.and_then(|id| self.nearest_focusable(id));
        self.update_focus_with_modality(focus_target, crate::types::FocusModality::Pointer);

        if button != MouseButton::Primary || should_drag_window {
            self.active_drag = None;
            self.click_tracker.reset();
        } else if let Some(fid) = focus_target.filter(|&id| {
            self.tree
                .get(id)
                .is_some_and(|n| n.is_text_input() && !n.is_disabled())
        }) {
            self.tree.clear_document_selection();
            self.handle_input_pointer_down(fid, prev_focused == Some(fid), x, y);
        } else {
            self.handle_document_pointer_down(hit, x, y);
        }

        if let Some(hit_id) = hit {
            if !should_drag_window {
                self.dispatch_mouse_event(hit_id, "mousedown", Some(button), x, y, true);
            }
        }
        self.sync();
        PointerDownOutcome {
            hit,
            focused: self.tree.focused,
            should_drag_window,
        }
    }

    fn handle_input_pointer_down(&mut self, fid: NodeId, was_focused: bool, x: f32, y: f32) {
        let placed = self.caret_pos_from_point(fid, x, y);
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

    /// Dispatch a pointer button release, firing `mouseup` and `click` if released on active target.
    pub fn dispatch_pointer_up(&mut self, x: f32, y: f32, button: MouseButton) -> bool {
        self.cursor_x = x;
        self.cursor_y = y;
        self.held_buttons.remove(button);
        let suppress_click = if button == MouseButton::Primary {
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

        let mut clicked = false;
        if let Some(hit_id) = hit {
            self.dispatch_mouse_event(hit_id, "mouseup", Some(button), x, y, true);
            if button == MouseButton::Primary && !suppress_click {
                let same_branch = was_active.is_some_and(|act| {
                    act == hit_id || self.share_interactive_ancestor(act, hit_id)
                });
                if same_branch {
                    clicked = self.dispatch_click_at(hit_id, x, y);
                }
            }
        }
        self.sync();
        clicked
    }

    /// Dispatch a wheel scroll event at `(x, y)` in logical pixels.
    pub fn dispatch_wheel(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        self.cursor_x = x;
        self.cursor_y = y;
        let Some(hit) = self.hit_test(x, y) else {
            return false;
        };

        let mut scrolled = false;
        for scroller_id in self.tree.ancestors(hit) {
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
                    // Scrolling changes viewport coordinates, not layout inputs.
                    // DOM/style changes from handlers still set dirty_layout in sync().
                    let shift_x = old_x - node.scroll.scroll_x;
                    let shift_y = old_y - node.scroll.scroll_y;
                    self.layout.translate_scroll(&self.tree.nodes, scroller_id, shift_x, shift_y);
                    self.tree.mark_paint_dirty(scroller_id);
                }
            }
            if scrolled {
                self.dispatch_empty_event(scroller_id, "scroll", false);
                break;
            }
        }
        self.dispatch_wheel_event(hit, dx, dy, x, y);
        self.sync();
        scrolled
    }

    /// Dispatch a key press to the focused node (`Tab`, text input editing, button activation, `keydown`).
    pub fn dispatch_key_down(
        &mut self,
        key: Key,
        code: Code,
        text: Option<&str>,
        repeat: bool,
    ) -> bool {
        let target = self
            .tree
            .focused
            .or_else(|| self.global_keydown_target())
            .unwrap_or(self.tree.root);
        let default_enabled =
            self.dispatch_keyboard_event(target, "keydown", key.clone(), code, repeat);
        self.sync();
        if !default_enabled {
            return true;
        }

        // Native IME owns editing keys during preedit. Let Tab move focus and
        // Escape cancel composition cleanly, but never insert text via keydown.
        if self.tree.focused.and_then(|id| self.tree.get(id)).is_some_and(|node| node.preedit.is_some())
            && key != Key::Tab
        {
            if key == Key::Escape {
                self.cancel_ime();
                self.sync();
            }
            return true;
        }
        self.click_tracker.reset();
        let mut handled = false;
        let focused_is_input = self.tree.focused.is_some_and(|fid| {
            self.tree
                .get(fid)
                .is_some_and(|n| n.is_text_input() && !n.is_disabled())
        });
        let ctrl_or_meta =
            self.modifiers.contains(Modifiers::CONTROL) || self.modifiers.contains(Modifiers::META);
        if key == Key::Tab {
            let reverse = self.modifiers.contains(Modifiers::SHIFT);
            self.cycle_focus(reverse);
            handled = true;
        } else if focused_is_input {
            if let Some(focused_id) = self.tree.focused {
                handled = self.apply_text_input_key(focused_id, &key, code, text);
            }
        } else if crate::clipboard::is_copy_shortcut(self.modifiers, &key, code) {
            if let Some(sel) = self.tree.selected_document_text() {
                self.write_clipboard_text(&sel);
                handled = true;
            }
        } else if matches!(&key, Key::Character(s) if ctrl_or_meta && s.eq_ignore_ascii_case("a")) {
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
                handled = true;
            }
        } else if key == Key::Escape && self.tree.has_document_selection() {
            self.tree.clear_document_selection();
            handled = true;
        } else if let Some(focused_id) = self.tree.focused {
            if matches!(key, Key::Enter) || matches!(&key, Key::Character(ch) if ch == " ") {
                let is_activatable = self.tree.get(focused_id).is_some_and(|n| {
                    !n.is_disabled()
                        && (matches!(n.tag(), Some("button" | "a"))
                            || (n.tag() == Some("input") && matches!(n.attr("type"), Some("checkbox" | "radio")))
                            || matches!(
                                n.attr("role"),
                                Some("button" | "switch" | "checkbox" | "tab" | "option" | "menuitem")
                            ))
                });
                if is_activatable {
                    let (cx, cy) = self.node_center(focused_id);
                    self.dispatch_click_at(focused_id, cx, cy);
                    handled = true;
                }
            }
        }

        self.sync();
        handled
    }

    /// Editable native focus, used to configure the OS input method.
    pub fn editable_focus(&self) -> Option<NodeId> {
        self.tree.focused.filter(|&id| self.tree.get(id).is_some_and(|node| {
            node.is_text_input() && !node.is_disabled() && !node.is_read_only()
        }))
    }

    /// Cancel without committing, including on window blur, focus changes and
    /// node removal. A late commit cannot move into the newly focused field.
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

    /// Exact logical caret rectangle for the active editable focus, used to anchor
    /// OS IME candidate windows.
    pub fn ime_cursor_rect(&self, node_id: NodeId) -> Option<Rect> {
        let node = self.tree.get(node_id)?;
        let computed = self.layout.get(node_id)?;
        Some(crate::paint::caret_rect(
            node,
            computed,
            self.layout.text_layouts.get(&node_id),
        ))
    }

    /// Handle Winit composition without changing form values during preedit.
    /// DOM composition/beforeinput semantics and selection are separate gates.
    pub fn dispatch_ime(&mut self, event: Ime) {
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
                        if !text.is_empty() {
                            self.commit_ime_text(target, &text);
                        }
                    } else {
                        self.cancel_ime();
                    }
                }
            }
        }
        self.sync();
    }

    /// Dispatch a key release to the focused node.
    pub fn dispatch_key_up(&mut self, key: Key, code: Code) {
        let target = self.tree.focused.unwrap_or(self.tree.root);
        self.dispatch_keyboard_event(target, "keyup", key, code, false);
        self.sync();
    }

    /// Cycle keyboard focus forward (`reverse == false`) or backward (`reverse == true`).
    /// Respects any active modal focus trap (`aria-modal="true"` or `data-aeon-focus-trap="true"`).
    pub fn cycle_focus(&mut self, reverse: bool) -> Option<NodeId> {
        let scope_root = self
            .tree
            .active_focus_trap_root_with_layout(&self.layout)
            .unwrap_or(self.tree.root);
        let order = self.tree.focusable_order_with_layout(scope_root, &self.layout);
        if order.is_empty() {
            self.update_focus(None);
            return None;
        }
        let next = match self.tree.focused.and_then(|f| order.iter().position(|&id| id == f)) {
            Some(idx) if reverse => order[(idx + order.len() - 1) % order.len()],
            Some(idx) => order[(idx + 1) % order.len()],
            None if reverse => *order.last().unwrap(),
            None => order[0],
        };
        self.update_focus(Some(next));
        if let Some(node) = self.tree.get_mut(next) {
            if node.is_text_input() {
                node.caret_pos = node.input_value.len();
            }
        }
        Some(next)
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

    fn update_focus(&mut self, next: Option<NodeId>) {
        self.update_focus_with_modality(next, crate::types::FocusModality::Keyboard);
    }

    fn update_focus_with_modality(&mut self, next: Option<NodeId>, modality: crate::types::FocusModality) {
        let prev = self.tree.focused;
        if prev == next {
            self.tree.set_focus_with_modality(next, modality);
            return;
        }
        self.cancel_ime();
        if let Some(old_id) = prev {
            if let Some(node) = self.tree.get_mut(old_id) {
                node.clear_selection();
            }
            self.dispatch_focus_event(old_id, "blur");
            self.dispatch_focus_event(old_id, "focusout");
        }
        self.tree.set_focus_with_modality(next, modality);
        if let Some(new_id) = next {
            self.dispatch_focus_event(new_id, "focus");
            self.dispatch_focus_event(new_id, "focusin");
        }
    }

    fn caret_pos_from_point(&self, node_id: NodeId, x: f32, y: f32) -> Option<usize> {
        let node = self.tree.get(node_id)?;
        if !node.is_text_input() || node.input_value.is_empty() || node.preedit.is_some() {
            return None;
        }
        let computed = self.layout.get(node_id)?;
        let text_layout = self.layout.text_layouts.get(&node_id)?;
        let border = computed.style.border_edges();
        let rel_x = (x - computed.abs_rect.x - computed.style.padding.left - border.left).max(0.0);
        let rel_y = (y - computed.abs_rect.y - computed.style.padding.top - border.top).max(0.0);
        let display_idx = parley::Cursor::from_point(text_layout, rel_x, rel_y).index();
        if node.is_password() {
            let char_idx = display_idx / '•'.len_utf8();
            Some(
                node.input_value
                    .char_indices()
                    .nth(char_idx)
                    .map_or(node.input_value.len(), |(i, _)| i),
            )
        } else {
            Some(clamp_char_boundary(&node.input_value, display_idx))
        }
    }

    fn commit_ime_text(&mut self, node_id: NodeId, text: &str) -> bool {
        let Some(is_textarea) = self
            .tree
            .get(node_id)
            .filter(|node| !node.is_disabled() && !node.is_read_only())
            .map(|node| node.tag() == Some("textarea"))
        else {
            return false;
        };
        if text == "\u{8}" {
            return self.apply_text_input_key(node_id, &Key::Backspace, Code::Backspace, None);
        }
        let sanitized = crate::input::sanitize_ime_commit(text, is_textarea);
        if sanitized.is_empty() {
            return false;
        }
        let updated_value = if let Some(node) = self.tree.get_mut(node_id) {
            node.delete_selection();
            let pos = clamp_char_boundary(&node.input_value, node.caret_pos);
            node.input_value.insert_str(pos, &sanitized);
            node.caret_pos = pos + sanitized.len();
            node.input_value.clone()
        } else {
            return false;
        };
        self.tree.dirty_layout = true;
        self.tree.mark_paint_dirty(node_id);
        self.dispatch_form_event(node_id, "input", updated_value.clone());
        self.dispatch_form_event(node_id, "change", updated_value);
        true
    }

    fn paste_into_node(&mut self, node_id: NodeId, raw: &str) -> bool {
        if self.tree.get(node_id).is_none_or(|node| node.is_disabled() || node.is_read_only()) {
            return false;
        }
        let is_textarea = self
            .tree
            .get(node_id)
            .is_some_and(|n| n.tag() == Some("textarea"));
        let sanitized = crate::clipboard::sanitize_pasted_text(raw, is_textarea);
        if sanitized.is_empty() {
            return false;
        }
        let updated_value = if let Some(node) = self.tree.get_mut(node_id) {
            node.delete_selection();
            let pos = clamp_char_boundary(&node.input_value, node.caret_pos);
            node.input_value.insert_str(pos, &sanitized);
            node.caret_pos = pos + sanitized.len();
            node.input_value.clone()
        } else {
            return false;
        };
        self.tree.dirty_layout = true;
        self.tree.dirty_paint = true;
        self.dispatch_form_event(node_id, "input", updated_value.clone());
        self.dispatch_form_event(node_id, "change", updated_value);
        true
    }

    fn apply_text_input_key(&mut self, node_id: NodeId, key: &Key, code: Code, text: Option<&str>) -> bool {
        let Some((is_textarea, read_only)) = self
            .tree
            .get(node_id)
            .filter(|node| !node.is_disabled())
            .map(|node| (node.tag() == Some("textarea"), node.is_read_only()))
        else {
            return false;
        };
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
            return true;
        }

        if matches!(key, Key::Character(s) if ctrl_or_meta && s.eq_ignore_ascii_case("a")) {
            if let Some(node) = self.tree.get_mut(node_id) {
                node.select_all();
                self.tree.mark_paint_dirty(node_id);
            }
            return true;
        }

        if read_only {
            let text_layout = self.layout.text_layouts.get(&node_id);
            let next_pos = self.tree.get(node_id).and_then(|node| {
                let pos = clamp_char_boundary(&node.input_value, node.caret_pos);
                match key {
                    Key::ArrowLeft if !shift && !alt_or_ctrl && !self.modifiers.contains(Modifiers::META) => {
                        Some(node.selection_range().map_or_else(|| prev_char_boundary(&node.input_value, pos), |(lo, _)| lo))
                    }
                    Key::ArrowLeft if self.modifiers.contains(Modifiers::META) => Some(0),
                    Key::ArrowLeft if alt_or_ctrl => Some(prev_word_boundary(&node.input_value, pos)),
                    Key::ArrowLeft => Some(prev_char_boundary(&node.input_value, pos)),
                    Key::ArrowRight if !shift && !alt_or_ctrl && !self.modifiers.contains(Modifiers::META) => {
                        Some(node.selection_range().map_or_else(|| next_char_boundary(&node.input_value, pos), |(_, hi)| hi))
                    }
                    Key::ArrowRight if self.modifiers.contains(Modifiers::META) => Some(node.input_value.len()),
                    Key::ArrowRight if alt_or_ctrl => Some(next_word_boundary(&node.input_value, pos)),
                    Key::ArrowRight => Some(next_char_boundary(&node.input_value, pos)),
                    Key::ArrowUp if is_textarea => Some(crate::input::move_caret_vertical(node, text_layout, -1)),
                    Key::ArrowDown if is_textarea => Some(crate::input::move_caret_vertical(node, text_layout, 1)),
                    Key::Home => Some(0),
                    Key::End => Some(node.input_value.len()),
                    Key::Character(s) if ctrl_or_meta && s.eq_ignore_ascii_case("e") => Some(node.input_value.len()),
                    _ => None,
                }
            });
            if let Some(new_pos) = next_pos {
                if let Some(node) = self.tree.get_mut(node_id) {
                    let prev_pos = clamp_char_boundary(&node.input_value, node.caret_pos);
                    if shift {
                        let anchor = *node.selection_anchor.get_or_insert(prev_pos);
                        if new_pos == anchor {
                            node.clear_selection();
                        }
                    } else {
                        node.clear_selection();
                    }
                    node.caret_pos = new_pos;
                }
                self.tree.mark_paint_dirty(node_id);
                return true;
            }
            return false;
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
                        self.dispatch_form_event(node_id, "input", updated_value.clone());
                        self.dispatch_form_event(node_id, "change", updated_value);
                    }
                }
            }
            return true;
        }
        if crate::clipboard::is_paste_shortcut(self.modifiers, key, code) {
            if let Some(clip) = self.read_clipboard_text() {
                self.paste_into_node(node_id, &clip);
            }
            return true;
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
                        node.selection_range().map_or_else(|| prev_char_boundary(&node.input_value, pos), |(lo, _)| lo)
                    } else if self.modifiers.contains(Modifiers::META) {
                        0
                    } else if alt_or_ctrl {
                        prev_word_boundary(&node.input_value, pos)
                    } else {
                        prev_char_boundary(&node.input_value, pos)
                    };
                    move_caret_selection(node, &mut pos, next_pos, shift);
                }
                Key::ArrowRight => {
                    let next_pos = if !shift && !alt_or_ctrl && !self.modifiers.contains(Modifiers::META) {
                        node.selection_range().map_or_else(|| next_char_boundary(&node.input_value, pos), |(_, hi)| hi)
                    } else if self.modifiers.contains(Modifiers::META) {
                        node.input_value.len()
                    } else if alt_or_ctrl {
                        next_word_boundary(&node.input_value, pos)
                    } else {
                        next_char_boundary(&node.input_value, pos)
                    };
                    move_caret_selection(node, &mut pos, next_pos, shift);
                }
                Key::ArrowUp | Key::ArrowDown => {
                    if let Some(target) = vertical_target {
                        move_caret_selection(node, &mut pos, target, shift);
                    }
                }
                Key::Home => {
                    move_caret_selection(node, &mut pos, 0, shift);
                }
                Key::End => {
                    let end = node.input_value.len();
                    move_caret_selection(node, &mut pos, end, shift);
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
                Key::Character(s) if ctrl_or_meta => {
                    // Never insert printable characters when Ctrl/Meta shortcut modifiers are held.
                    match s.to_ascii_lowercase().as_str() {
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
                    }
                }
                _ => {
                    if !ctrl_or_meta {
                        let insert_str = text.filter(|s| {
                            !s.is_empty() && !s.chars().all(|c| c.is_control())
                        });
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
            self.dispatch_form_event(node_id, "input", updated_value.clone());
            self.dispatch_form_event(node_id, "change", updated_value);
        } else if submit {
            self.dispatch_form_event(node_id, "change", updated_value.clone());
            self.dispatch_form_event(node_id, "submit", updated_value);
        }
        changed || submit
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

    fn share_interactive_ancestor(&self, a: NodeId, b: NodeId) -> bool {
        let anc_a = self.tree.ancestors(a);
        let anc_b = self.tree.ancestors(b);
        anc_a.into_iter().any(|id| {
            anc_b.contains(&id)
                && self.tree.get(id).is_some_and(|n| {
                    n.listeners.contains("click") || n.is_focusable()
                })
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

    fn nearest_listener_element(&self, node_id: NodeId, event_name: &str) -> Option<ElementId> {
        let ancestors = self.tree.ancestors(node_id);
        ancestors
            .iter()
            .copied()
            .find(|&id| {
                self.tree
                    .get(id)
                    .is_some_and(|n| n.listeners.contains(event_name) && n.dioxus_id.is_some())
            })
            .and_then(|id| self.tree.get(id).and_then(|n| n.dioxus_id))
            .or_else(|| self.nearest_dioxus_element(node_id))
    }

    fn nearest_dioxus_element(&self, node_id: NodeId) -> Option<ElementId> {
        for id in self.tree.ancestors(node_id) {
            if let Some(did) = self.tree.get(id).and_then(|n| n.dioxus_id) {
                return Some(did);
            }
        }
        None
    }

    fn make_coordinates(&self, target: NodeId, x: f32, y: f32) -> Coordinates {
        let (el_x, el_y) = if let Some(c) = self.layout.get(target) {
            ((x - c.abs_rect.x) as f64, (y - c.abs_rect.y) as f64)
        } else {
            (x as f64, y as f64)
        };
        let pt = (x as f64, y as f64);
        Coordinates::new(
            ScreenPoint::new(pt.0, pt.1),
            ClientPoint::new(pt.0, pt.1),
            ElementPoint::new(el_x, el_y),
            PagePoint::new(pt.0, pt.1),
        )
    }

    fn fire_dom_event(
        &self,
        name: &str,
        data: Box<dyn std::any::Any>,
        element_id: ElementId,
        bubbles: bool,
    ) -> bool {
        let event: dioxus_core::Event<dyn std::any::Any> =
            dioxus_core::Event::new(Rc::new(PlatformEventData::new(data)), bubbles);
        self.dom.runtime().handle_event(name, event.clone(), element_id);
        event.default_action_enabled()
    }

    fn dispatch_mouse_event(
        &self,
        target: NodeId,
        name: &str,
        button: Option<MouseButton>,
        x: f32,
        y: f32,
        bubbles: bool,
    ) {
        let Some(element_id) = (if bubbles {
            self.nearest_listener_element(target, name)
        } else {
            self.nearest_dioxus_element(target)
        }) else {
            return;
        };
        let coords = self.make_coordinates(target, x, y);
        let data = SerializedMouseData::new(button, self.held_buttons, coords, self.modifiers);
        self.fire_dom_event(name, Box::new(data), element_id, bubbles);
    }

    fn dispatch_click_at(&mut self, hit: NodeId, x: f32, y: f32) -> bool {
        // Walk up to find whether any ancestor has a `click` listener (skip disabled subtrees).
        let ancestors = self.tree.ancestors(hit);
        for &id in &ancestors {
            if self.tree.get(id).is_some_and(crate::types::NodeData::is_disabled) {
                return false;
            }
        }
        let listener_node = ancestors
            .iter()
            .copied()
            .find(|&id| self.tree.get(id).is_some_and(|n| n.listeners.contains("click")));
        let has_listener = listener_node.is_some();
        let Some(element_id) = listener_node
            .and_then(|id| self.tree.get(id).and_then(|n| n.dioxus_id))
            .or_else(|| self.nearest_dioxus_element(hit))
        else {
            return false;
        };
        let coords = self.make_coordinates(hit, x, y);
        let data = SerializedMouseData::new(
            Some(MouseButton::Primary),
            self.held_buttons,
            coords,
            self.modifiers,
        );
        let default_enabled = self.fire_dom_event("click", Box::new(data), element_id, true);
        if !default_enabled {
            return has_listener;
        }
        // Labels activate their associated control, including clicks on label text.
        let label = ancestors.iter().copied().find(|&id| {
            self.tree.get(id).is_some_and(|n| n.tag() == Some("label"))
        });
        let control = ancestors.iter().copied().find(|&id| {
            self.tree.get(id).is_some_and(|n| n.tag() == Some("input"))
        }).or_else(|| label.and_then(|label| {
            let target = self.tree.get(label).and_then(|n| n.attr("for"));
            self.tree.nodes.iter().flatten().find(|n| {
                n.tag() == Some("input") && match target {
                    Some(target) => n.attr("id") == Some(target),
                    None => self.tree.ancestors(n.id).contains(&label),
                }
            }).map(|n| n.id)
        }));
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
                        self.tree.nodes.iter().flatten().filter(|n| {
                            n.tag() == Some("input") && n.attr("type") == Some("radio")
                                && n.attr("name") == name.as_deref()
                                && self.tree.ancestors(n.id).into_iter().find(|&id| {
                                    self.tree.get(id).is_some_and(|n| n.tag() == Some("form"))
                                }) == group_form
                        }).map(|n| n.id).collect()
                    } else { Vec::new() };
                    for id in peers {
                        if let Some(node) = self.tree.get_mut(id) { node.attrs.remove("checked"); }
                    }
                    if let Some(node) = self.tree.get_mut(control) {
                        if kind == "checkbox" && checked { node.attrs.remove("checked"); }
                        else { node.attrs.insert("checked".into(), "true".into()); }
                    }
                    self.tree.dirty_layout = true;
                    self.tree.dirty_paint = true;
                    self.dispatch_form_event(control, "input", value.clone());
                    self.dispatch_form_event(control, "change", value);
                }
                return true;
            }
        }
        // Native hosts have no browser to perform a submit button's default
        // action. Resolve the button from the actual hit (including its label),
        // not the nearest click listener, which may be on a surrounding node.
        let submitter = ancestors.iter().copied().find(|&id| {
            self.tree.get(id).is_some_and(|n| {
                n.tag() == Some("button") || n.tag() == Some("input")
            })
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
            self.tree.ancestors(id).into_iter().find(|&ancestor| {
                self.tree.get(ancestor).is_some_and(|n| n.tag() == Some("form"))
            })
        });
        if let Some(form) = form {
            self.dispatch_form_event(form, "submit", String::new());
        }
        has_listener || form.is_some()
    }

    fn dispatch_wheel_event(&self, target: NodeId, dx: f32, dy: f32, x: f32, y: f32) {
        let Some(element_id) = self.nearest_listener_element(target, "wheel") else {
            return;
        };
        let coords = self.make_coordinates(target, x, y);
        let data = SerializedWheelData {
            mouse: SerializedPointInteraction::new(None, self.held_buttons, coords, self.modifiers),
            delta_mode: 0,
            delta_x: -dx as f64,
            delta_y: -dy as f64,
            delta_z: 0.0,
        };
        self.fire_dom_event("wheel", Box::new(data), element_id, true);
    }

    fn dispatch_keyboard_event(
        &self,
        target: NodeId,
        name: &str,
        key: Key,
        code: Code,
        repeat: bool,
    ) -> bool {
        let Some(element_id) = self.nearest_dioxus_element(target) else {
            return true;
        };
        let data = SerializedKeyboardData::new(
            key,
            code,
            Location::Standard,
            repeat,
            self.modifiers,
            false,
        );
        self.fire_dom_event(name, Box::new(data), element_id, true)
    }

    fn dispatch_form_event(&self, target: NodeId, name: &str, value: String) {
        let Some(element_id) = self.nearest_dioxus_element(target) else {
            return;
        };
        let data = SerializedFormData::new(value, Vec::new());
        self.fire_dom_event(name, Box::new(data), element_id, true);
    }

    fn dispatch_focus_event(&self, target: NodeId, name: &str) {
        let Some(element_id) = self.nearest_dioxus_element(target) else {
            return;
        };
        let data = SerializedFocusData {};
        self.fire_dom_event(name, Box::new(data), element_id, false);
    }

    fn dispatch_empty_event(&self, target: NodeId, name: &str, bubbles: bool) {
        let Some(element_id) = self.nearest_dioxus_element(target) else {
            return;
        };
        let data = SerializedFocusData {};
        self.fire_dom_event(name, Box::new(data), element_id, bubbles);
    }
}

#[cfg(all(test, feature = "dioxus"))]
mod scroll_fast_path_tests {
    use super::*;
    use dioxus::prelude::*;

    fn scroll_fixture() -> Element {
        rsx! {
            div { style: "display: flex; flex-direction: column; width: 200px; height: 100px; overflow: auto;",
                for i in 0..40 {
                    button { key: "{i}", style: "height: 40px; flex-shrink: 0;", "Activity {i}" }
                }
            }
        }
    }

    #[test]
    fn wheel_reuses_text_layout_and_keeps_hit_testing_current() {
        let mut session = AeonNativeSession::new(scroll_fixture, 400.0, 400.0);
        let text_id = *session.layout.text_layouts.keys().next().unwrap();
        let text_layout = session.layout.text_layouts.get(&text_id).unwrap() as *const _;
        let before = session.hit_test(50.0, 20.0);
        let start = std::time::Instant::now();
        for _ in 0..10 {
            assert!(session.dispatch_wheel(50.0, 20.0, 0.0, -20.0));
            assert_eq!(session.layout.text_layouts.get(&text_id).unwrap() as *const _, text_layout,
                "wheel must not replace shaped text with a full relayout");
        }
        eprintln!("10 scroll frames, 40 rows: {:?}", start.elapsed());
        assert_ne!(session.hit_test(50.0, 20.0), before);
        // A real DOM/style change must still invalidate and produce fresh geometry.
        let scroller = session.tree.nodes.iter().flatten()
            .find(|n| n.attr("style").is_some_and(|s| s.contains("overflow: auto"))).unwrap().id;
        session.tree.get_mut(scroller).unwrap().attrs.insert("style".into(),
            "display: flex; flex-direction: column; width: 200px; height: 120px; overflow: auto;".into());
        session.tree.dirty_layout = true;
        session.sync();
        assert_eq!(session.layout.get(scroller).unwrap().abs_rect.height, 120.0);
    }

    #[test]
    fn scroll_clamp_on_content_shrink_translates_children_into_view() {
        fn app() -> Element {
            let mut expanded = use_signal(|| true);
            let count = if expanded() { 24 } else { 2 };
            rsx! {
                div {
                    style: "display: flex; flex-direction: column; width: 240px; height: 140px; overflow-y: auto; overflow-x: hidden;",
                    button {
                        id: "toggle",
                        style: "flex-shrink: 0; height: 32px;",
                        onclick: move |_| expanded.toggle(),
                        "Toggle"
                    }
                    for i in 0..count {
                        div {
                            key: "{i}",
                            style: "flex-shrink: 0; height: 40px;",
                            "Row {i}"
                        }
                    }
                }
            }
        }
        let mut session = AeonNativeSession::new(app, 240.0, 140.0);
        let scroller = session.tree.nodes.iter().flatten()
            .find(|n| n.attr("style").is_some_and(|s| s.contains("overflow-y: auto")))
            .unwrap().id;
        let toggle = session.tree.nodes.iter().flatten()
            .find(|n| n.attr("id") == Some("toggle"))
            .unwrap().id;
        // Scroll far down past the 2-row collapsed height.
        for _ in 0..20 {
            session.dispatch_wheel(120.0, 70.0, 0.0, -120.0);
        }
        assert!(session.tree.get(scroller).unwrap().scroll.scroll_y > 400.0);
        assert!(session.layout.get(toggle).unwrap().abs_rect.y < -300.0);

        // Trigger collapse directly via click event on toggle (simulating collapsing a bottom shelf).
        session.dispatch_click_at(toggle, 10.0, 10.0);
        session.sync();
        let scroll_after = session.tree.get(scroller).unwrap().scroll.scroll_y;
        let toggle_rect = session.layout.get(toggle).unwrap().abs_rect;
        assert!(scroll_after <= 0.5, "scroll_y should clamp to 0, got {scroll_after}");
        assert!(
            toggle_rect.y >= -1.0 && toggle_rect.y < 40.0,
            "toggle button must translate back into view after clamp, got y={}",
            toggle_rect.y
        );
    }
}

pub(crate) fn sync_scroll_bounds(tree: &mut AeonTree, layout: &mut ComputedLayout) {
    let mut clamped = Vec::new();
    for slot in &mut tree.nodes {
        let Some(node) = slot.as_mut() else {
            continue;
        };
        if let Some(c) = layout.get(node.id) {
            let old_x = node.scroll.scroll_x;
            let old_y = node.scroll.scroll_y;
            node.scroll.viewport_width = c.abs_rect.width;
            node.scroll.viewport_height = c.abs_rect.height;
            node.scroll.content_width = if c.style.overflow_x == crate::style::Overflow::Scroll {
                c.content_width
            } else { c.abs_rect.width };
            node.scroll.content_height = if c.style.overflow_y == crate::style::Overflow::Scroll {
                c.content_height
            } else { c.abs_rect.height };
            node.scroll.clamp();
            let shift_x = old_x - node.scroll.scroll_x;
            let shift_y = old_y - node.scroll.scroll_y;
            if shift_x.abs() > f32::EPSILON || shift_y.abs() > f32::EPSILON {
                clamped.push((node.id, shift_x, shift_y));
            }
        }
    }
    for (id, shift_x, shift_y) in clamped {
        layout.translate_scroll(&tree.nodes, id, shift_x, shift_y);
    }
}

#[cfg(feature = "dioxus")]
fn move_caret_selection(node: &mut crate::NodeData, pos: &mut usize, target: usize, shift: bool) {
    if shift {
        let anchor = *node.selection_anchor.get_or_insert(*pos);
        if target == anchor {
            node.clear_selection();
        }
    } else {
        node.clear_selection();
    }
    *pos = target;
}

pub(crate) fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub(crate) fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = clamp_char_boundary(s, idx).saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub(crate) fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = clamp_char_boundary(s, idx);
    if i < s.len() {
        i += 1;
        while i < s.len() && !s.is_char_boundary(i) {
            i += 1;
        }
    }
    i
}

pub(crate) fn prev_word_boundary(s: &str, idx: usize) -> usize {
    let end = clamp_char_boundary(s, idx);
    let mut iter = s[..end].char_indices().rev().peekable();
    while let Some(&(_, ch)) = iter.peek() {
        if ch.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }
    let mut boundary = 0;
    for (i, ch) in iter {
        if ch.is_whitespace() {
            boundary = i + ch.len_utf8();
            break;
        }
    }
    boundary
}

pub(crate) fn next_word_boundary(s: &str, idx: usize) -> usize {
    let start = clamp_char_boundary(s, idx);
    let mut iter = s[start..].char_indices().peekable();
    while let Some(&(_, ch)) = iter.peek() {
        if !ch.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }
    while let Some(&(i, ch)) = iter.peek() {
        if ch.is_whitespace() {
            iter.next();
        } else {
            return start + i;
        }
    }
    s.len()
}

// ---------------------------------------------------------------------------
// Winit 0.30 + wgpu 26 + Vello 0.6 Windowed Runtime
// ---------------------------------------------------------------------------

/// Launch a Dioxus application in a native Winit + wgpu + Vello window with default configuration.
#[cfg(feature = "dioxus")]
pub fn run(app: fn() -> Element) {
    run_with_config(app, AeonAppConfig::default());
}

/// Launch a Dioxus application in a native Winit + wgpu + Vello window.
#[cfg(feature = "dioxus")]
pub fn run_with_config(app: fn() -> Element, config: AeonAppConfig) {
    let dom = VirtualDom::new(app);
    run_virtual_dom(dom, config);
}

/// Launch a Dioxus application with props in a native Winit + wgpu + Vello window.
#[cfg(feature = "dioxus")]
pub fn run_with_props<P: Clone + 'static>(
    app: fn(P) -> Element,
    props: P,
    config: AeonAppConfig,
) {
    let dom = VirtualDom::new_with_props(app, props);
    run_virtual_dom(dom, config);
}

pub(crate) fn native_runtime() -> tokio::runtime::Runtime {
    // Winit may sleep indefinitely. Entering a current-thread runtime does not
    // drive its timers or spawned tasks; a worker must drive them while idle.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("aeon-native-async")
        .enable_all()
        .build()
        .expect("failed to build tokio runtime")
}

/// Layout and physical pixel dimensions for a `data-aeon-gpu-surface` element.
#[derive(Debug, Clone)]
pub struct GpuSurfaceRequest {
    pub node_id: NodeId,
    pub surface_id: String,
    pub logical_rect: Rect,
    pub physical_width: u32,
    pub physical_height: u32,
    pub scale_factor: f32,
}

/// Rendered `Rgba8Unorm` (`COPY_SRC`) texture returned by a [`GpuRenderHook`].
/// Increment `texture_id` whenever a new `wgpu::Texture` is allocated (e.g. on resize).
pub struct GpuSurfaceFrame {
    pub texture: wgpu::Texture,
    pub texture_id: u64,
}

/// Hook invoked on the shared `aeon-native` wgpu 26 device before Vello paints each frame.
pub trait GpuRenderHook {
    fn render_surface(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        req: &GpuSurfaceRequest,
    ) -> Option<GpuSurfaceFrame>;

    /// Return `true` to schedule another redraw immediately (for continuous 3D animation).
    fn wants_redraw(&self) -> bool {
        false
    }

    /// Return `true` while the app wants pointer lock / cursor capture (e.g. 3D aiming).
    /// The runtime automatically releases capture when the window loses focus.
    fn wants_cursor_grab(&self) -> bool {
        false
    }

    /// Called when the runtime's actual cursor-grab state changes (acquired, released, or failed).
    fn on_cursor_grab_changed(&mut self, _captured: bool) {}

    /// Raw relative mouse motion delta `(dx, dy)` in pixels while cursor grab is active.
    fn on_mouse_motion(&mut self, _dx: f64, _dy: f64) {}
}

/// Launch a Dioxus application with a custom shared-device [`GpuRenderHook`] (e.g. `aeon-three`).
#[cfg(feature = "dioxus")]
pub fn run_with_gpu_hook<H: GpuRenderHook + 'static>(
    app: fn() -> Element,
    config: AeonAppConfig,
    hook: H,
) {
    let dom = VirtualDom::new(app);
    run_virtual_dom_with_gpu_hook(dom, config, hook);
}

/// Launch a preconfigured VirtualDom with a custom shared-device [`GpuRenderHook`].
#[cfg(feature = "dioxus")]
pub fn run_virtual_dom_with_gpu_hook<H: GpuRenderHook + 'static>(
    dom: VirtualDom,
    config: AeonAppConfig,
    hook: H,
) {
    run_virtual_dom_inner(dom, config, Some(Box::new(hook)));
}

/// Launch a preconfigured VirtualDom on Android using `GameActivity`'s `AndroidApp`.
///
/// Call from `#[no_mangle] pub fn android_main(app: AndroidApp)`.
#[cfg(all(feature = "dioxus", target_os = "android"))]
pub fn run_virtual_dom_android(
    dom: VirtualDom,
    config: AeonAppConfig,
    android_app: winit::platform::android::activity::AndroidApp,
) {
    run_virtual_dom_android_inner(dom, config, None, android_app);
}

/// Launch a preconfigured VirtualDom on Android with a shared-device [`GpuRenderHook`].
#[cfg(all(feature = "dioxus", target_os = "android"))]
pub fn run_virtual_dom_android_with_gpu_hook<H: GpuRenderHook + 'static>(
    dom: VirtualDom,
    config: AeonAppConfig,
    android_app: winit::platform::android::activity::AndroidApp,
    hook: H,
) {
    run_virtual_dom_android_inner(dom, config, Some(Box::new(hook)), android_app);
}

#[cfg(all(feature = "dioxus", target_os = "android"))]
fn run_virtual_dom_android_inner(
    dom: VirtualDom,
    config: AeonAppConfig,
    gpu_hook: Option<Box<dyn GpuRenderHook>>,
    android_app: winit::platform::android::activity::AndroidApp,
) {
    use winit::platform::android::EventLoopBuilderExtAndroid;
    let mut builder = EventLoop::<RuntimeUserEvent>::with_user_event();
    builder.with_android_app(android_app.clone());
    let event_loop = builder
        .build()
        .expect("failed to build Android winit EventLoop");
    run_virtual_dom_with_event_loop_inner(dom, config, gpu_hook, event_loop, android_app);
}

/// Launch a preconfigured VirtualDom, preserving its root contexts.
/// Service creation remains the application's responsibility; this function
/// does not recreate contexts, start bridges or change storage ownership.
#[cfg(feature = "dioxus")]
pub fn run_virtual_dom(dom: VirtualDom, config: AeonAppConfig) {
    run_virtual_dom_inner(dom, config, None);
}

#[derive(Debug)]
enum RuntimeUserEvent {
    #[cfg(feature = "dioxus")]
    Wake,
    FocusWindow,
    #[cfg_attr(not(feature = "dioxus"), allow(dead_code))]
    InsetsChanged(crate::css::ViewportInsets),
    #[cfg(all(feature = "dioxus", not(any(target_os = "android", target_os = "ios"))))]
    AccessKit(accesskit_winit::Event),
}

#[cfg(all(feature = "dioxus", not(any(target_os = "android", target_os = "ios"))))]
impl From<accesskit_winit::Event> for RuntimeUserEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::AccessKit(event)
    }
}

static ACTIVE_WINDOW_PROXY: std::sync::OnceLock<std::sync::Mutex<Option<EventLoopProxy<RuntimeUserEvent>>>> =
    std::sync::OnceLock::new();

static ACTIVE_VIEWPORT_INSETS: std::sync::OnceLock<std::sync::Mutex<crate::css::ViewportInsets>> =
    std::sync::OnceLock::new();

fn active_window_proxy() -> &'static std::sync::Mutex<Option<EventLoopProxy<RuntimeUserEvent>>> {
    ACTIVE_WINDOW_PROXY.get_or_init(|| std::sync::Mutex::new(None))
}

fn active_viewport_insets() -> &'static std::sync::Mutex<crate::css::ViewportInsets> {
    ACTIVE_VIEWPORT_INSETS.get_or_init(|| std::sync::Mutex::new(crate::css::ViewportInsets::default()))
}

/// Return the most recently pushed platform [`crate::css::ViewportInsets`].
pub fn current_viewport_insets() -> crate::css::ViewportInsets {
    *active_viewport_insets()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Push live platform safe-area and soft-keyboard insets from any thread (e.g. Android
/// `OnApplyWindowInsetsListener` JNI or iOS `UIKeyboardWillChangeFrameNotification`),
/// waking the active windowed runtime to re-resolve CSS `env(...)` and relayout.
///
/// Safe to call before the event loop starts; the latest value is applied on startup.
/// Returns `true` if an active windowed event loop was notified.
pub fn set_viewport_insets(insets: crate::css::ViewportInsets) -> bool {
    let clean = insets.sanitized();
    *active_viewport_insets()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = clean;
    let mut notified = false;
    if let Some(proxy) = active_window_proxy()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        if proxy.send_event(RuntimeUserEvent::InsetsChanged(clean)).is_ok() {
            notified = true;
        }
    }
    if crate::tree_runtime::notify_viewport_insets(clean) {
        notified = true;
    }
    notified
}

/// Request the active native window to unminimize, raise, focus, and alert the user.
/// Safe to call from any thread; returns `true` if a windowed runtime is active.
pub fn focus_window() -> bool {
    let proxy = active_window_proxy()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    proxy.is_some_and(|p| p.send_event(RuntimeUserEvent::FocusWindow).is_ok())
}

#[cfg(feature = "dioxus")]
struct ActiveWindowProxyGuard;

#[cfg(feature = "dioxus")]
impl Drop for ActiveWindowProxyGuard {
    fn drop(&mut self) {
        *active_window_proxy()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(all(feature = "dioxus", not(target_os = "android")))]
fn run_virtual_dom_inner(
    dom: VirtualDom,
    config: AeonAppConfig,
    gpu_hook: Option<Box<dyn GpuRenderHook>>,
) {
    let event_loop = EventLoop::<RuntimeUserEvent>::with_user_event()
        .build()
        .expect("failed to build winit EventLoop");
    run_virtual_dom_with_event_loop_inner(dom, config, gpu_hook, event_loop);
}

#[cfg(all(feature = "dioxus", target_os = "android"))]
fn run_virtual_dom_inner(
    _dom: VirtualDom,
    _config: AeonAppConfig,
    _gpu_hook: Option<Box<dyn GpuRenderHook>>,
) {
    panic!("On Android, call aeon_native::run_virtual_dom_android(dom, config, android_app)");
}

#[cfg(feature = "dioxus")]
fn run_virtual_dom_with_event_loop_inner(
    dom: VirtualDom,
    config: AeonAppConfig,
    gpu_hook: Option<Box<dyn GpuRenderHook>>,
    event_loop: EventLoop<RuntimeUserEvent>,
    #[cfg(target_os = "android")] android_app: winit::platform::android::activity::AndroidApp,
) {
    let tokio_rt = native_runtime();
    let _rt_guard = tokio_rt.enter();

    let mut session = AeonNativeSession::from_virtual_dom(dom, config.width, config.height);
    session.set_default_stylesheet(config.default_stylesheet);
    let initial_insets = current_viewport_insets();
    if initial_insets != crate::css::ViewportInsets::default() {
        session.set_viewport_insets(initial_insets);
    }
    session.sync();
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    *active_window_proxy()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(proxy.clone());
    let _proxy_guard = ActiveWindowProxyGuard;
    let waker = Arc::new(ProxyWaker(proxy.clone())).into();

    let mut handler = WinitApp {
        config,
        session,
        gpu: None,
        gpu_hook,
        window: None,
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        proxy,
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        accesskit: None,
        #[cfg(target_os = "android")]
        android_app,
        tokio_rt,
        waker,
        ime_target: None,
        ime_cursor_area: None,
        pending_resize: None,
        pending_pointer: None,
        cursor_grabbed: false,
        suspended: false,
        touch: crate::touch::TouchGestureController::default(),
        touch_epoch: std::time::Instant::now(),
    };
    let _ = event_loop.run_app(&mut handler);
}

#[cfg(feature = "dioxus")]
struct ProxyWaker(EventLoopProxy<RuntimeUserEvent>);

#[cfg(feature = "dioxus")]
impl Wake for ProxyWaker {
    fn wake(self: Arc<Self>) {
        let _ = self.0.send_event(RuntimeUserEvent::Wake);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let _ = self.0.send_event(RuntimeUserEvent::Wake);
    }
}

fn vello_gpu_limits_supported(limits: &wgpu::Limits) -> bool {
    limits.max_storage_buffers_per_shader_stage >= 8
        && limits.max_storage_textures_per_shader_stage >= 1
        && limits.max_uniform_buffers_per_shader_stage >= 1
        && limits.max_sampled_textures_per_shader_stage >= 2
        && limits.max_compute_invocations_per_workgroup >= 256
        && limits.max_compute_workgroup_size_x >= 256
        && limits.max_compute_workgroup_storage_size >= 16384
}

fn vello_init_threads() -> Option<std::num::NonZeroUsize> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Some(std::num::NonZeroUsize::MIN)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        None
    }
}

static FORCE_CPU_RENDERER: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static FORCE_GL_BACKEND: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static GPU_REBUILD_COUNT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
const MAX_GPU_REBUILDS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuModeOverride {
    Auto,
    VulkanCpu,
    VulkanGpu,
    GlCpu,
    GlGpu,
}

fn parse_gpu_mode_override(raw: &str) -> GpuModeOverride {
    match raw.trim().to_ascii_lowercase().as_str() {
        "vulkan-cpu" | "vk-cpu" | "cpu" => GpuModeOverride::VulkanCpu,
        "vulkan-gpu" | "vk-gpu" | "gpu" => GpuModeOverride::VulkanGpu,
        "gl-cpu" | "gles-cpu" | "gl" | "gles" => GpuModeOverride::GlCpu,
        "gl-gpu" | "gles-gpu" => GpuModeOverride::GlGpu,
        _ => GpuModeOverride::Auto,
    }
}

#[cfg(target_os = "android")]
fn read_android_system_property(name: &str) -> Option<String> {
    extern "C" {
        fn __system_property_get(
            name: *const std::os::raw::c_char,
            value: *mut std::os::raw::c_char,
        ) -> std::os::raw::c_int;
    }
    let cname = std::ffi::CString::new(name).ok()?;
    let mut buf = [0u8; 92];
    let len = unsafe {
        __system_property_get(
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut std::os::raw::c_char,
        )
    };
    if len <= 0 {
        return None;
    }
    let s = std::str::from_utf8(&buf[..(len as usize).min(buf.len())])
        .ok()?
        .trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(s.to_string())
    }
}

fn active_gpu_mode_override() -> GpuModeOverride {
    if let Ok(val) = std::env::var("AEON_GPU_MODE") {
        let mode = parse_gpu_mode_override(&val);
        if mode != GpuModeOverride::Auto {
            return mode;
        }
    }
    #[cfg(target_os = "android")]
    for prop in ["debug.handcash.gpu", "debug.aeon.gpu"] {
        if let Some(val) = read_android_system_property(prop) {
            let mode = parse_gpu_mode_override(&val);
            if mode != GpuModeOverride::Auto {
                return mode;
            }
        }
    }
    GpuModeOverride::Auto
}

fn is_mali_adapter(info: &wgpu::AdapterInfo) -> bool {
    if info.vendor == 0x13B5 {
        return true;
    }
    let lower = info.name.to_ascii_lowercase();
    lower.contains("mali") || lower.contains("immortalis")
}

fn should_prefer_vello_cpu(info: &wgpu::AdapterInfo, mode: GpuModeOverride) -> bool {
    match mode {
        GpuModeOverride::VulkanCpu | GpuModeOverride::GlCpu => true,
        GpuModeOverride::VulkanGpu | GpuModeOverride::GlGpu => false,
        GpuModeOverride::Auto => {
            cfg!(target_os = "android")
                || FORCE_CPU_RENDERER.load(std::sync::atomic::Ordering::Acquire)
                || is_mali_adapter(info)
        }
    }
}

fn backend_candidates_for_mode(mode: GpuModeOverride, force_gl: bool) -> Vec<wgpu::Backends> {
    match mode {
        GpuModeOverride::VulkanCpu | GpuModeOverride::VulkanGpu => {
            vec![wgpu::Backends::VULKAN, wgpu::Backends::all()]
        }
        GpuModeOverride::GlCpu | GpuModeOverride::GlGpu => {
            vec![wgpu::Backends::GL, wgpu::Backends::all()]
        }
        GpuModeOverride::Auto => {
            if force_gl {
                vec![
                    wgpu::Backends::GL,
                    wgpu::Backends::PRIMARY,
                    wgpu::Backends::all(),
                ]
            } else {
                let primary = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY);
                if primary == wgpu::Backends::all() {
                    vec![primary]
                } else {
                    vec![primary, wgpu::Backends::all()]
                }
            }
        }
    }
}

fn create_vello_cpu_renderer(device: &wgpu::Device) -> Result<Renderer, vello::Error> {
    Renderer::new(
        device,
        RendererOptions {
            use_cpu: true,
            antialiasing_support: AaSupport::area_only(),
            num_init_threads: vello_init_threads(),
            pipeline_cache: None,
        },
    )
}

fn create_vello_renderer(device: &wgpu::Device, prefer_cpu: bool) -> (Renderer, bool) {
    if prefer_cpu {
        let cpu = create_vello_cpu_renderer(device).expect("failed to initialize Vello CPU renderer");
        return (cpu, true);
    }
    let num_init_threads = vello_init_threads();
    let limits = device.limits();
    if vello_gpu_limits_supported(&limits) {
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        device.push_error_scope(wgpu::ErrorFilter::Internal);
        device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let gpu_res = Renderer::new(
            device,
            RendererOptions {
                use_cpu: false,
                antialiasing_support: AaSupport::area_only(),
                num_init_threads,
                pipeline_cache: None,
            },
        );
        let oom_err = pollster::block_on(device.pop_error_scope());
        let internal_err = pollster::block_on(device.pop_error_scope());
        let validation_err = pollster::block_on(device.pop_error_scope());
        match (gpu_res, oom_err, internal_err, validation_err) {
            (Ok(renderer), None, None, None) => return (renderer, false),
            (res, oom_err, internal_err, validation_err) => {
                eprintln!(
                    "[aeon-native] Vello GPU pipeline init failed (err={:?}, validation={validation_err:?}, internal={internal_err:?}, oom={oom_err:?}); falling back to CPU coarse pipeline",
                    res.err()
                );
            }
        }
    } else {
        eprintln!(
            "[aeon-native] Device limits below Vello GPU requirements (storage_buffers={}, storage_textures={}, workgroup_storage={}, invocations={}); using Vello CPU coarse pipeline",
            limits.max_storage_buffers_per_shader_stage,
            limits.max_storage_textures_per_shader_stage,
            limits.max_compute_workgroup_storage_size,
            limits.max_compute_invocations_per_workgroup,
        );
    }
    let cpu = create_vello_cpu_renderer(device).expect("failed to initialize Vello renderer");
    (cpu, true)
}

fn clamp_surface_size(width: u32, height: u32, max_dim: u32) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let limit = max_dim.max(1);
    Some((width.min(limit), height.min(limit)))
}

fn create_surface_and_adapter(
    window: Arc<Window>,
    mode: GpuModeOverride,
) -> (wgpu::Instance, wgpu::Surface<'static>, wgpu::Adapter) {
    // Prefer PRIMARY backends (Vulkan/Metal/DX12) because Vello requires compute
    // shaders; avoiding unused GL/EGL initialization also prevents Mesa Wayland
    // eglTerminate SIGSEGVs during teardown. Escalate to GL when a previous Vulkan
    // device was lost under CPU coarse mode or when explicitly requested.
    let force_gl = FORCE_GL_BACKEND.load(std::sync::atomic::Ordering::Acquire);
    let candidates = backend_candidates_for_mode(mode, force_gl);
    for force_fallback_adapter in [false, true] {
        for &backends in &candidates {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends,
                ..Default::default()
            });
            let Ok(surface) = instance.create_surface(window.clone()) else {
                continue;
            };
            if let Ok(adapter) = pollster::block_on(instance.request_adapter(
                &wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: Some(&surface),
                    force_fallback_adapter,
                },
            )) {
                let caps = surface.get_capabilities(&adapter);
                if !caps.formats.is_empty() && !caps.alpha_modes.is_empty() {
                    return (instance, surface, adapter);
                }
            }
        }
    }
    panic!("failed to find suitable wgpu adapter");
}

pub(crate) struct GpuState {
    blitter: wgpu::util::TextureBlitter,
    target_view: wgpu::TextureView,
    target_texture: wgpu::Texture,
    registered_surfaces: HashMap<NodeId, (u64, peniko::ImageData)>,
    renderer: Renderer,
    backend: wgpu::Backend,
    using_cpu_renderer: bool,
    first_frame_verified: bool,
    device_lost: Arc<std::sync::atomic::AtomicBool>,
    surface_texture_stranded: bool,
    queue: wgpu::Queue,
    device: wgpu::Device,
    config: wgpu::SurfaceConfiguration,
    pub(crate) max_texture_dim: u32,
    surface_configured: bool,
    // Drop surface after device/queue/renderer so the native window stays alive
    // until every wgpu resource and backend handle has been released.
    surface: Option<wgpu::Surface<'static>>,
    adapter: wgpu::Adapter,
    instance: wgpu::Instance,
}

impl Drop for GpuState {
    fn drop(&mut self) {
        // If a SurfaceTexture could not be presented or discarded (e.g. a panic
        // occurred while acquired or the GPU device was lost before present),
        // wgpu-core 26's Surface::drop() calls unconfigure() before releasing
        // acquired_texture, tripping a Vulkan Swapchain semaphore panic inside
        // a destructor (double-panic abort). Leak the doomed Surface handle
        // instead of aborting cleanup.
        if self.surface_texture_stranded || self.is_device_lost() {
            if let Some(surface) = self.surface.take() {
                std::mem::forget(surface);
            }
        }
    }
}

impl GpuState {
    pub(crate) fn new(window: Arc<Window>, width: u32, height: u32) -> Self {
        let t0 = std::time::Instant::now();
        let mode = active_gpu_mode_override();
        let (instance, surface, adapter) = create_surface_and_adapter(window, mode);
        let info = adapter.get_info();
        let backend = info.backend;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("aeon-native-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .or_else(|_| {
            // Real mobile Vulkan/GLES drivers (Adreno, Mali, PowerVR) often report
            // individual limits below WebGPU desktop defaults (e.g. max_color_attachments
            // or max_storage_buffers_per_shader_stage). Fall back to adapter.limits()
            // so device creation never panics on launch.
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("aeon-native-device"),
                required_features: wgpu::Features::empty(),
                required_limits: adapter.limits(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            }))
        })
        .expect("failed to create wgpu device");

        let device_lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let device_lost_cb = Arc::clone(&device_lost);
        device.set_device_lost_callback(move |reason, message| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                device_lost_cb.store(true, std::sync::atomic::Ordering::Release);
                eprintln!(
                    "[aeon-native] wgpu device lost ({reason:?}, backend={backend:?}): {message}"
                );
            }
        });
        device.on_uncaptured_error(Box::new(|err| {
            eprintln!("[aeon-native] wgpu uncaptured error: {err}");
        }));

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let alpha_mode = caps.alpha_modes[0];
        let max_texture_dim = device.limits().max_texture_dimension_2d.max(1);
        let (cfg_w, cfg_h, surface_configured) =
            match clamp_surface_size(width, height, max_texture_dim) {
                Some((w, h)) => (w, h, true),
                None => (1, 1, false),
            };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: cfg_w,
            height: cfg_h,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        if surface_configured {
            surface.configure(&device, &config);
        }

        let prefer_cpu = should_prefer_vello_cpu(&info, mode);
        let (renderer, using_cpu_renderer) = create_vello_renderer(&device, prefer_cpu);

        let (target_texture, target_view) =
            create_vello_target(&device, config.width, config.height);
        let blitter = wgpu::util::TextureBlitter::new(&device, format);

        eprintln!(
            "[aeon-native] gpu init: mode={mode:?} backend={:?} adapter=\"{}\" vendor=0x{:04x} driver=\"{}\" vello_cpu={} format={:?} size={}x{} ({}ms)",
            info.backend,
            info.name,
            info.vendor,
            info.driver,
            using_cpu_renderer,
            format,
            config.width,
            config.height,
            t0.elapsed().as_millis(),
        );

        Self {
            blitter,
            target_view,
            target_texture,
            registered_surfaces: HashMap::new(),
            renderer,
            backend,
            using_cpu_renderer,
            first_frame_verified: false,
            device_lost,
            surface_texture_stranded: false,
            queue,
            device,
            config,
            max_texture_dim,
            surface_configured,
            surface: Some(surface),
            adapter,
            instance,
        }
    }

    pub(crate) fn try_begin_rebuild() -> bool {
        GPU_REBUILD_COUNT.fetch_add(1, std::sync::atomic::Ordering::AcqRel) < MAX_GPU_REBUILDS
    }

    fn record_device_loss_escalation(&self) {
        if !self.using_cpu_renderer {
            FORCE_CPU_RENDERER.store(true, std::sync::atomic::Ordering::Release);
        } else if self.backend == wgpu::Backend::Vulkan {
            FORCE_GL_BACKEND.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    /// Safely dispose of a doomed `GpuState` before rebuilding. On Android, dropping
    /// a lost Mali Vulkan `wgpu::Device` (`vkDestroyDevice`) races `mali-event-hand`
    /// CQS teardown and triggers SIGSEGV in `libGLES_mali.so (basep_cqs_update)`;
    /// leak the faulted device handles instead so escalation to CPU/GL survives.
    pub(crate) fn dispose(self) {
        if self.is_device_lost() {
            self.record_device_loss_escalation();
            #[cfg(target_os = "android")]
            {
                std::mem::forget(self);
                return;
            }
        }
        drop(self);
    }

    pub(crate) fn has_surface(&self) -> bool {
        self.surface.is_some()
    }

    pub(crate) fn is_device_lost(&self) -> bool {
        self.device_lost.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn needs_rebuild(&self) -> bool {
        self.is_device_lost() || self.surface_texture_stranded
    }

    /// Drop the swapchain surface while keeping the wgpu `Device`, `Queue`, and compiled
    /// Vello compute pipelines alive across Android/iOS `suspended()` -> `resumed()`.
    pub(crate) fn drop_surface(&mut self) {
        if !self.is_device_lost() {
            let _ = self.device.poll(wgpu::PollType::Wait);
        }
        if self.surface_texture_stranded || self.is_device_lost() {
            if let Some(surface) = self.surface.take() {
                std::mem::forget(surface);
            }
        } else {
            self.surface = None;
        }
        self.surface_configured = false;
    }

    /// Recreate and reconfigure the `wgpu::Surface` for a newly resumed native window.
    /// Returns `false` if the cached adapter cannot drive the new surface (caller should
    /// rebuild [`GpuState::new`] as a fallback).
    pub(crate) fn reattach_surface(&mut self, window: Arc<Window>, width: u32, height: u32) -> bool {
        if self.needs_rebuild() {
            self.drop_surface();
            return false;
        }
        self.drop_surface();
        let Ok(surface) = self.instance.create_surface(window) else {
            return false;
        };
        if !self.adapter.is_surface_supported(&surface) {
            return false;
        }
        let caps = surface.get_capabilities(&self.adapter);
        if caps.formats.is_empty() || caps.alpha_modes.is_empty() {
            return false;
        }
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let alpha_mode = caps.alpha_modes[0];
        if format != self.config.format {
            self.config.format = format;
            self.blitter = wgpu::util::TextureBlitter::new(&self.device, format);
        }
        self.config.alpha_mode = alpha_mode;
        let (cfg_w, cfg_h, configured) =
            match clamp_surface_size(width, height, self.max_texture_dim) {
                Some((w, h)) => (w, h, true),
                None => (1, 1, false),
            };
        if cfg_w != self.config.width || cfg_h != self.config.height {
            self.config.width = cfg_w;
            self.config.height = cfg_h;
            let (tex, view) = create_vello_target(&self.device, cfg_w, cfg_h);
            self.target_texture = tex;
            self.target_view = view;
        }
        if configured {
            surface.configure(&self.device, &self.config);
        }
        self.surface = Some(surface);
        self.surface_configured = configured;
        true
    }

    pub(crate) fn sync_surfaces(
        &mut self,
        hook: &mut dyn GpuRenderHook,
        requests: &[GpuSurfaceRequest],
    ) -> HashMap<NodeId, peniko::ImageData> {
        let active_ids: std::collections::HashSet<NodeId> =
            requests.iter().map(|r| r.node_id).collect();
        let stale: Vec<NodeId> = self
            .registered_surfaces
            .keys()
            .copied()
            .filter(|id| !active_ids.contains(id))
            .collect();
        for id in stale {
            if let Some((_, img)) = self.registered_surfaces.remove(&id) {
                self.renderer.unregister_texture(img);
            }
        }

        let mut out = HashMap::with_capacity(requests.len());
        for req in requests {
            let Some(frame) = hook.render_surface(&self.device, &self.queue, req) else {
                if let Some((_, img)) = self.registered_surfaces.remove(&req.node_id) {
                    self.renderer.unregister_texture(img);
                }
                continue;
            };
            let needs_register = self
                .registered_surfaces
                .get(&req.node_id)
                .is_none_or(|(cached_id, _)| *cached_id != frame.texture_id);
            if needs_register {
                if let Some((_, old_img)) = self.registered_surfaces.remove(&req.node_id) {
                    self.renderer.unregister_texture(old_img);
                }
                let img = self.renderer.register_texture(frame.texture);
                self.registered_surfaces
                    .insert(req.node_id, (frame.texture_id, img.clone()));
                out.insert(req.node_id, img);
            } else if let Some((_, img)) = self.registered_surfaces.get(&req.node_id) {
                out.insert(req.node_id, img.clone());
            }
        }
        out
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        if self.needs_rebuild() {
            return;
        }
        let Some(surface) = self.surface.as_ref() else {
            self.surface_configured = false;
            return;
        };
        let Some((w, h)) = clamp_surface_size(width, height, self.max_texture_dim) else {
            self.surface_configured = false;
            return;
        };
        if self.surface_configured && self.config.width == w && self.config.height == h {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        surface.configure(&self.device, &self.config);
        let (tex, view) = create_vello_target(&self.device, w, h);
        self.target_texture = tex;
        self.target_view = view;
        self.surface_configured = true;
    }

    fn render_vello_target(&mut self, scene: &vello::Scene, params: &RenderParams) -> bool {
        if !self.first_frame_verified {
            let t0 = std::time::Instant::now();
            self.device.push_error_scope(wgpu::ErrorFilter::Validation);
            self.device.push_error_scope(wgpu::ErrorFilter::Internal);
            self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let res = self.renderer.render_to_texture(
                &self.device,
                &self.queue,
                scene,
                &self.target_view,
                params,
            );
            if res.is_ok() && !self.is_device_lost() {
                let _ = self.device.poll(wgpu::PollType::Wait);
            }
            let oom_err = pollster::block_on(self.device.pop_error_scope());
            let internal_err = pollster::block_on(self.device.pop_error_scope());
            let validation_err = pollster::block_on(self.device.pop_error_scope());
            if res.is_ok()
                && oom_err.is_none()
                && internal_err.is_none()
                && validation_err.is_none()
                && !self.is_device_lost()
            {
                self.first_frame_verified = true;
                GPU_REBUILD_COUNT.store(0, std::sync::atomic::Ordering::Release);
                eprintln!(
                    "[aeon-native] first frame rendered ok (backend={:?}, vello_cpu={}, {}ms)",
                    self.backend,
                    self.using_cpu_renderer,
                    t0.elapsed().as_millis(),
                );
                return true;
            }
            eprintln!(
                "[aeon-native] First Vello render failed (backend={:?}, vello_cpu={}, err={:?}, validation={validation_err:?}, internal={internal_err:?}, oom={oom_err:?}, lost={})",
                self.backend,
                self.using_cpu_renderer,
                res.err(),
                self.is_device_lost(),
            );
            self.record_device_loss_escalation();
            if self.is_device_lost() {
                return false;
            }
            if !self.using_cpu_renderer {
                match create_vello_cpu_renderer(&self.device) {
                    Ok(cpu_renderer) => {
                        self.renderer = cpu_renderer;
                        self.using_cpu_renderer = true;
                        let retry = self.renderer.render_to_texture(
                            &self.device,
                            &self.queue,
                            scene,
                            &self.target_view,
                            params,
                        );
                        if retry.is_ok() && !self.is_device_lost() {
                            let _ = self.device.poll(wgpu::PollType::Wait);
                        }
                        if let Err(err) = retry {
                            eprintln!("[aeon-native] Vello CPU fallback render failed: {err}");
                            self.device_lost.store(true, std::sync::atomic::Ordering::Release);
                            return false;
                        }
                        if !self.is_device_lost() {
                            self.first_frame_verified = true;
                            GPU_REBUILD_COUNT.store(0, std::sync::atomic::Ordering::Release);
                            eprintln!(
                                "[aeon-native] first frame rendered ok after CPU fallback (backend={:?}, {}ms)",
                                self.backend,
                                t0.elapsed().as_millis(),
                            );
                            return true;
                        }
                        return false;
                    }
                    Err(err) => {
                        eprintln!("[aeon-native] Vello CPU fallback init failed: {err}");
                        self.device_lost.store(true, std::sync::atomic::Ordering::Release);
                        return false;
                    }
                }
            }
            self.device_lost.store(true, std::sync::atomic::Ordering::Release);
            return false;
        }

        if let Err(err) = self.renderer.render_to_texture(
            &self.device,
            &self.queue,
            scene,
            &self.target_view,
            params,
        ) {
            eprintln!("[aeon-native] Vello render_to_texture failed: {err}");
            return false;
        }
        !self.is_device_lost()
    }

    /// Render `scene` to the swapchain. Returns `true` when the caller should
    /// request a follow-up redraw (e.g. after reconfiguring a lost/outdated/suboptimal surface).
    pub(crate) fn render(&mut self, scene: &vello::Scene, base_color: Color) -> bool {
        if !self.surface_configured || self.surface.is_none() || self.needs_rebuild() {
            return false;
        }

        let params = RenderParams {
            base_color: base_color.to_peniko(),
            width: self.config.width,
            height: self.config.height,
            antialiasing_method: AaConfig::Area,
        };

        // Render Vello to the offscreen target BEFORE acquiring a swapchain
        // texture so any Vello/driver failure never leaves an unpresented
        // SurfaceTexture stranded on the Vulkan swapchain.
        if !self.render_vello_target(scene, &params) {
            return false;
        }

        let Some(surface) = self.surface.as_ref() else {
            return false;
        };
        let frame = match surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                if !self.is_device_lost() {
                    surface.configure(&self.device, &self.config);
                    return true;
                }
                return false;
            }
            Err(_) => return false,
        };
        self.surface_texture_stranded = true;
        let suboptimal = frame.suboptimal;

        let frame_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("aeon-native-blit"),
            });
        self.blitter
            .copy(&self.device, &mut encoder, &self.target_view, &frame_view);
        self.queue.submit(Some(encoder.finish()));

        if self.is_device_lost() {
            // Calling present() or dropping into texture_discard() on a lost
            // device triggers wgpu::handle_error_fatal panic; leak the handle
            // and let the caller rebuild GpuState cleanly.
            std::mem::forget(frame);
            return false;
        }

        frame.present();
        self.surface_texture_stranded = false;
        if suboptimal && !self.is_device_lost() {
            if let Some(surface) = self.surface.as_ref() {
                surface.configure(&self.device, &self.config);
            }
            return true;
        }
        false
    }
}

fn create_vello_target(device: &wgpu::Device, width: u32, height: u32) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("aeon-native-vello-target"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

#[cfg(feature = "dioxus")]
struct WinitApp {
    config: AeonAppConfig,
    session: AeonNativeSession,
    // Drop GPU before window so surface/device tear down while window is live.
    gpu: Option<GpuState>,
    gpu_hook: Option<Box<dyn GpuRenderHook>>,
    window: Option<Arc<Window>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    proxy: EventLoopProxy<RuntimeUserEvent>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    accesskit: Option<accesskit_winit::Adapter>,
    #[cfg(target_os = "android")]
    android_app: winit::platform::android::activity::AndroidApp,
    tokio_rt: tokio::runtime::Runtime,
    waker: Waker,
    ime_target: Option<NodeId>,
    ime_cursor_area: Option<(i32, i32, i32, i32)>,
    /// Latest physical window size not yet applied; resize bursts are coalesced
    /// so compositor configure storms cannot stall swapchain reconfigure and layout.
    pending_resize: Option<(u32, u32)>,
    /// Latest cursor position not yet dispatched; moves are coalesced so a slow
    /// restyle cannot build an unbounded backlog that starves clicks.
    pending_pointer: Option<(f32, f32)>,
    cursor_grabbed: bool,
    suspended: bool,
    touch: crate::touch::TouchGestureController,
    touch_epoch: std::time::Instant,
}

#[cfg(feature = "dioxus")]
impl WinitApp {
    fn scale_factor(&self) -> f64 {
        self.window
            .as_ref()
            .map_or(1.0, |w| w.scale_factor())
    }

    fn sync_window_ime(&mut self) {
        let target = self.session.editable_focus()
            .filter(|_| self.window.as_ref().is_some_and(|window| window.has_focus()));
        if let Some(window) = &self.window {
            if target != self.ime_target {
                self.session.cancel_ime();
                window.set_ime_allowed(false);
                self.ime_cursor_area = None;
                if let Some(id) = target {
                    let (password, input_type, multiline) = self
                        .session
                        .tree
                        .get(id)
                        .map_or((false, crate::input::InputTypeHint::Text, false), |n| {
                            (n.is_password(), n.input_type_hint(), n.tag() == Some("textarea"))
                        });
                    window.set_ime_purpose(if password { ImePurpose::Password } else { ImePurpose::Normal });
                    window.set_ime_allowed(true);
                    #[cfg(target_os = "android")]
                    {
                        self.android_app.show_soft_input(false);
                    }
                    if let Some(provider) = crate::input::active_soft_keyboard_provider() {
                        provider.show(crate::input::SoftKeyboardRequest {
                            target: id,
                            input_type,
                            cursor_rect: self.session.ime_cursor_rect(id),
                            multiline,
                        });
                    }
                } else {
                    #[cfg(target_os = "android")]
                    {
                        self.android_app.hide_soft_input(false);
                    }
                    if let Some(provider) = crate::input::active_soft_keyboard_provider() {
                        provider.hide();
                    }
                }
                self.ime_target = target;
            }
            if let Some(rect) = target.and_then(|id| self.session.ime_cursor_rect(id)) {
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

    fn request_redraw(&self) {
        if let Some(win) = &self.window {
            win.request_redraw();
        }
    }

    fn sync_accessibility(&mut self) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let Some(adapter) = &mut self.accesskit else {
                return;
            };
            let session = &mut self.session;
            let title = &self.config.title;
            adapter.update_if_active(|| session.accessibility_tree(title));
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
        self.session.set_scale_factor(sf);
        self.session
            .set_viewport(width as f32 / sf, height as f32 / sf);
        true
    }

    fn flush_pointer(&mut self) {
        if let Some((x, y)) = self.pending_pointer.take() {
            if self.session.dispatch_pointer_move(x, y).changed {
                self.request_redraw();
            }
        }
    }

    fn apply_touch_actions(&mut self, actions: Vec<crate::touch::TouchAction>) -> bool {
        if actions.is_empty() {
            return false;
        }
        if self.session.tree.hovered.is_some() {
            self.session.tree.set_hover(None);
        }
        let mut changed = false;
        for action in actions {
            match action {
                crate::touch::TouchAction::PressFeedback { x, y } => {
                    let hit = self.session.hit_test(x, y);
                    self.session.tree.set_active(hit);
                    changed = true;
                }
                crate::touch::TouchAction::CancelFeedback => {
                    if self.session.tree.active.is_some() {
                        self.session.tree.set_active(None);
                        changed = true;
                    }
                }
                crate::touch::TouchAction::Tap { x, y } => {
                    let _ = self.session.dispatch_pointer_down(x, y, MouseButton::Primary);
                    let _ = self.session.dispatch_pointer_up(x, y, MouseButton::Primary);
                    changed = true;
                }
                crate::touch::TouchAction::LongPress { x, y } => {
                    self.session.tree.set_active(None);
                    if let Some(hit_id) = self.session.hit_test(x, y) {
                        let focus_target = self
                            .session
                            .tree
                            .ancestors(hit_id)
                            .into_iter()
                            .find(|&id| {
                                self.session
                                    .tree
                                    .get(id)
                                    .is_some_and(|n| n.is_focusable())
                            });
                        if let Some(fid) = focus_target {
                            self.session.tree.set_focus(Some(fid));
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
                    changed = true;
                }
                crate::touch::TouchAction::Scroll {
                    x,
                    y,
                    dx,
                    dy,
                    momentum,
                } => {
                    let scrolled = self.session.dispatch_wheel(x, y, dx, dy);
                    if scrolled {
                        changed = true;
                    } else if momentum {
                        self.touch.notify_scroll_boundary();
                    }
                }
            }
        }
        if self.session.tree.hovered.is_some() {
            self.session.tree.set_hover(None);
        }
        if changed {
            self.session.sync();
        }
        changed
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

#[cfg(feature = "dioxus")]
impl ApplicationHandler<RuntimeUserEvent> for WinitApp {
    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        self.suspended = true;
        self.release_cursor_grab();
        let reset_actions = self.touch.reset();
        let _ = self.apply_touch_actions(reset_actions);
        self.ime_target = None;
        self.ime_cursor_area = None;
        #[cfg(target_os = "android")]
        {
            self.android_app.hide_soft_input(false);
        }
        if let Some(provider) = crate::input::active_soft_keyboard_provider() {
            provider.hide();
        }
        self.session.cancel_ime();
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
        self.suspended = false;
        if self.window.is_some() && self.gpu.as_ref().is_some_and(GpuState::has_surface) {
            return;
        }
        let window = if let Some(existing) = self.window.clone() {
            existing
        } else {
            let attrs = apply_window_identity_and_icon(
                WindowAttributes::default()
                    .with_title(self.config.title.clone())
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
        self.session.set_scale_factor(sf);
        if phys.width > 0 && phys.height > 0 {
            self.session
                .set_viewport(phys.width as f32 / sf, phys.height as f32 / sf);
        }
        let live_insets = current_viewport_insets();
        if live_insets != self.session.viewport_insets() {
            self.session.set_viewport_insets(live_insets);
        }
        self.session.relayout();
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
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: RuntimeUserEvent) {
        let _guard = self.tokio_rt.enter();
        match event {
            RuntimeUserEvent::Wake => {
                if self.session.sync() {
                    self.request_redraw();
                }
                self.sync_window_ime();
            }
            RuntimeUserEvent::FocusWindow => {
                if let Some(window) = &self.window {
                    window.set_visible(true);
                    window.set_minimized(false);
                    window.focus_window();
                    window.request_user_attention(Some(UserAttentionType::Critical));
                }
                if self.session.sync() {
                    self.request_redraw();
                }
                self.sync_window_ime();
                self.request_redraw();
            }
            RuntimeUserEvent::InsetsChanged(insets) => {
                if self.session.set_viewport_insets(insets) {
                    self.session.sync();
                    self.request_redraw();
                }
            }
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            RuntimeUserEvent::AccessKit(ak_event) => match ak_event.window_event {
                accesskit_winit::WindowEvent::InitialTreeRequested => {
                    self.sync_accessibility();
                }
                accesskit_winit::WindowEvent::ActionRequested(req) => {
                    if self.session.dispatch_accesskit_action(&req) {
                        self.sync_accessibility();
                        self.sync_window_ime();
                        self.request_redraw();
                    }
                }
                accesskit_winit::WindowEvent::AccessibilityDeactivated => {}
            },
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.flush_resize() && self.session.sync() {
            self.request_redraw();
        }
        self.flush_pointer();
        let _guard = self.tokio_rt.enter();
        let now = self.touch_epoch.elapsed().as_secs_f64();
        let reduced = self.session.layout_engine.css_environment.reduced_motion;
        let touch_actions = self.touch.tick(now, reduced);
        if self.apply_touch_actions(touch_actions) {
            self.request_redraw();
        }
        if let Some(delay) = self.touch.next_wake_delay(now) {
            event_loop.set_control_flow(ControlFlow::WaitUntil(std::time::Instant::now() + delay));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
        let mut cx = Context::from_waker(&self.waker);
        let ready = {
            let mut fut = pin!(self.session.dom.wait_for_work());
            matches!(fut.as_mut().poll(&mut cx), Poll::Ready(()))
        };
        if ready && self.session.sync() {
            self.request_redraw();
        }
        self.sync_window_ime();
        self.sync_cursor_grab();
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
        let _guard = self.tokio_rt.enter();
        if !matches!(event, WindowEvent::Resized(_))
            && self.flush_resize()
            && !matches!(event, WindowEvent::RedrawRequested)
        {
            self.session.sync();
            self.request_redraw();
        }
        if !matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::Resized(_)) {
            self.flush_pointer();
        }
        match event {
            WindowEvent::CloseRequested => {
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                {
                    self.accesskit = None;
                }
                self.gpu = None;
                self.window = None;
                event_loop.exit();
            }
            WindowEvent::Focused(false) => {
                self.release_cursor_grab();
                let reset_actions = self.touch.reset();
                let _ = self.apply_touch_actions(reset_actions);
                self.session.modifiers = Modifiers::empty();
                self.session.held_buttons = MouseButtonSet::empty();
                self.session.cancel_selection_drag();
                self.session.tree.set_active(None);
                self.session.cancel_ime();
                self.ime_target = None;
                self.ime_cursor_area = None;
                #[cfg(target_os = "android")]
                {
                    self.android_app.hide_soft_input(false);
                }
                if let Some(window) = &self.window { window.set_ime_allowed(false); }
                self.session.sync();
                self.request_redraw();
                return;
            }
            WindowEvent::Focused(true) => {
                if let Some(window) = &self.window {
                    window.request_user_attention(None);
                }
                self.sync_cursor_grab();
            }
            WindowEvent::Ime(event) => {
                self.session.dispatch_ime(event);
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
                        self.session.set_scale_factor(sf);
                    }
                    if phys.width > 0 && phys.height > 0 {
                        self.pending_resize = Some((phys.width, phys.height));
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.session.modifiers = translate_modifiers(mods.state());
            }
            WindowEvent::CursorMoved { position, .. } => {
                if !self.cursor_grabbed {
                    let x = position.x as f32 / scale;
                    let y = position.y as f32 / scale;
                    self.pending_pointer = Some((x, y));
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let btn = translate_mouse_button(button);
                let (x, y) = (self.session.cursor_x, self.session.cursor_y);
                match state {
                    ElementState::Pressed => {
                        let outcome = self.session.dispatch_pointer_down(x, y, btn);
                        if outcome.should_drag_window {
                            if let Some(win) = &self.window {
                                let _ = win.drag_window();
                            }
                        }
                        self.request_redraw();
                    }
                    ElementState::Released => {
                        self.session.dispatch_pointer_up(x, y, btn);
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::Touch(touch) => {
                let sf = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
                let x = touch.location.x as f32 / sf;
                let y = touch.location.y as f32 / sf;
                let now = self.touch_epoch.elapsed().as_secs_f64();
                let reduced = self.session.layout_engine.css_environment.reduced_motion;
                let actions = match touch.phase {
                    TouchPhase::Started => self.touch.touch_start(touch.id, x, y, now, reduced),
                    TouchPhase::Moved => self.touch.touch_move(touch.id, x, y, now),
                    TouchPhase::Ended => self.touch.touch_end(touch.id, x, y, now, reduced),
                    TouchPhase::Cancelled => self.touch.touch_cancel(touch.id),
                };
                if self.apply_touch_actions(actions) {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(lx, ly) => (lx * 32.0, ly * 32.0),
                    MouseScrollDelta::PixelDelta(pos) => (pos.x as f32 / scale, pos.y as f32 / scale),
                };
                let (x, y) = (self.session.cursor_x, self.session.cursor_y);
                if self.session.dispatch_wheel(x, y, dx, dy) {
                    self.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let key = translate_key(&event.logical_key);
                let code = translate_code(event.physical_key);
                match event.state {
                    ElementState::Pressed => {
                        let text = event.text.as_ref().map(|s| s.as_str());
                        self.session
                            .dispatch_key_down(key, code, text, event.repeat);
                        self.request_redraw();
                    }
                    ElementState::Released => {
                        self.session.dispatch_key_up(key, code);
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                if self.suspended || self.gpu.as_ref().is_none_or(|gpu| !gpu.has_surface()) {
                    return;
                }
                self.flush_resize();
                self.session.set_scale_factor(scale);
                if self.session.tree.dirty_layout {
                    self.session.relayout();
                }
                if let (Some(gpu), Some(hook)) = (&mut self.gpu, &mut self.gpu_hook) {
                    let mut requests = Vec::new();
                    for node in self.session.tree.nodes.iter().flatten() {
                        let Some(surface_id) = node.attr("data-aeon-gpu-surface") else {
                            continue;
                        };
                        let Some(computed) = self.session.layout.get(node.id) else {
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
                    self.session.painter.set_gpu_surfaces(surface_images);
                }
                let base_color = self.config.background.unwrap_or(self.session.tokens.bg);
                let scene = self.session.paint_scene();
                let mut needs_redraw = if let Some(gpu) = &mut self.gpu {
                    // Render scaled scene into the physical viewport if HiDPI scale != 1.0.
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
                if needs_redraw || hook_wants_redraw {
                    self.request_redraw();
                }
                self.sync_accessibility();
            }
            _ => {}
        }
        self.sync_window_ime();
        self.sync_cursor_grab();
    }
}

#[cfg(feature = "dioxus")]
fn translate_mouse_button(button: WinitMouseButton) -> MouseButton {
    match button {
        WinitMouseButton::Left => MouseButton::Primary,
        WinitMouseButton::Right => MouseButton::Secondary,
        WinitMouseButton::Middle => MouseButton::Auxiliary,
        WinitMouseButton::Back => MouseButton::Fourth,
        WinitMouseButton::Forward => MouseButton::Fifth,
        WinitMouseButton::Other(_) => MouseButton::Unknown,
    }
}

#[cfg(feature = "dioxus")]
fn translate_modifiers(state: winit::keyboard::ModifiersState) -> Modifiers {
    crate::input::translate_modifiers(state)
}

#[cfg(feature = "dioxus")]
fn translate_key(key: &WinitKey) -> Key {
    crate::input::translate_key(key)
}

#[cfg(feature = "dioxus")]
fn translate_code(physical: PhysicalKey) -> Code {
    crate::input::translate_code(physical)
}

#[cfg(test)]
mod runtime_tests {
    #[test]
    fn timers_and_spawned_work_progress_without_block_on() {
        let runtime = super::native_runtime();
        let (tx, rx) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            tx.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("native runtime must drive async work while Winit is idle");
    }

    #[test]
    fn clamp_surface_size_skips_zero_and_caps_max_texture_dim() {
        assert_eq!(super::clamp_surface_size(0, 800, 8192), None);
        assert_eq!(super::clamp_surface_size(800, 0, 8192), None);
        assert_eq!(super::clamp_surface_size(0, 0, 8192), None);
        assert_eq!(super::clamp_surface_size(1230, 815, 8192), Some((1230, 815)));
        assert_eq!(super::clamp_surface_size(16384, 9000, 8192), Some((8192, 8192)));
    }

    #[test]
    fn vello_gpu_limits_check_detects_mobile_storage_buffer_and_workgroup_caps() {
        assert!(super::vello_gpu_limits_supported(&wgpu::Limits::default()));

        let mut low_storage = wgpu::Limits::default();
        low_storage.max_storage_buffers_per_shader_stage = 4;
        assert!(!super::vello_gpu_limits_supported(&low_storage));

        let mut low_workgroup = wgpu::Limits::default();
        low_workgroup.max_compute_workgroup_storage_size = 8192;
        assert!(!super::vello_gpu_limits_supported(&low_workgroup));

        let mut no_storage_tex = wgpu::Limits::default();
        no_storage_tex.max_storage_textures_per_shader_stage = 0;
        assert!(!super::vello_gpu_limits_supported(&no_storage_tex));
    }

    #[test]
    fn gpu_mode_override_and_mali_detection_work() {
        use super::{backend_candidates_for_mode, is_mali_adapter, parse_gpu_mode_override, GpuModeOverride};
        assert_eq!(parse_gpu_mode_override("cpu"), GpuModeOverride::VulkanCpu);
        assert_eq!(parse_gpu_mode_override("vulkan-gpu"), GpuModeOverride::VulkanGpu);
        assert_eq!(parse_gpu_mode_override("gl"), GpuModeOverride::GlCpu);
        assert_eq!(parse_gpu_mode_override("gl-gpu"), GpuModeOverride::GlGpu);
        assert_eq!(parse_gpu_mode_override("auto"), GpuModeOverride::Auto);
        assert_eq!(backend_candidates_for_mode(GpuModeOverride::GlCpu, false)[0], wgpu::Backends::GL);
        assert_eq!(backend_candidates_for_mode(GpuModeOverride::Auto, true)[0], wgpu::Backends::GL);

        let mali = wgpu::AdapterInfo {
            name: "Mali-G715".to_string(),
            vendor: 0x13B5,
            device: 0,
            device_type: wgpu::DeviceType::IntegratedGpu,
            driver: "Mali".to_string(),
            driver_info: String::new(),
            backend: wgpu::Backend::Vulkan,
        };
        assert!(is_mali_adapter(&mali));
    }

    #[cfg(feature = "dioxus")]
    #[test]
    fn set_viewport_ignores_non_finite_dimensions() {
        use dioxus::prelude::*;
        fn app() -> Element {
            rsx! { div { "ok" } }
        }
        let mut session = super::AeonNativeSession::new(app, 640.0, 480.0);
        session.set_viewport(f32::NAN, 480.0);
        assert_eq!((session.viewport_width, session.viewport_height), (640.0, 480.0));
        session.set_viewport(f32::INFINITY, 480.0);
        assert_eq!((session.viewport_width, session.viewport_height), (640.0, 480.0));
        session.set_viewport(0.0, -10.0);
        assert_eq!((session.viewport_width, session.viewport_height), (1.0, 1.0));
    }

    #[cfg(feature = "dioxus")]
    #[test]
    fn clipboard_paste_ctrl_v_and_shift_insert_into_inputs() {
        use dioxus::prelude::*;
        use keyboard_types::{Code, Key, Modifiers};
        use std::sync::{Arc, Mutex};

        fn app() -> Element {
            let mut single = use_signal(String::new);
            let mut multi = use_signal(String::new);
            rsx! {
                div {
                    input {
                        id: "single",
                        r#type: "text",
                        value: "{single}",
                        oninput: move |ev| single.set(ev.value()),
                    }
                    textarea {
                        id: "multi",
                        value: "{multi}",
                        oninput: move |ev| multi.set(ev.value()),
                    }
                }
            }
        }

        let mut session = super::AeonNativeSession::new(app, 640.0, 480.0);
        let clip = Arc::new(Mutex::new(Some("hello\r\nworld".to_string())));
        let clip_reader = Arc::clone(&clip);
        session.set_clipboard_reader(move || clip_reader.lock().unwrap().clone());

        let single_id = session.tree.find_by_id("single").expect("single input");
        let multi_id = session.tree.find_by_id("multi").expect("multi textarea");

        // Ctrl+V into single-line input strips newlines.
        session.tree.set_focus(Some(single_id));
        session.modifiers = Modifiers::CONTROL;
        assert!(session.dispatch_key_down(Key::Character("v".into()), Code::KeyV, None, false));
        assert_eq!(session.tree.get(single_id).unwrap().input_value, "helloworld");

        // Shift+Insert appends at caret (including X11/Wayland Insert key).
        *clip.lock().unwrap() = Some("123".to_string());
        session.modifiers = Modifiers::SHIFT;
        assert!(session.dispatch_key_down(Key::Insert, Code::Insert, None, false));
        assert_eq!(session.tree.get(single_id).unwrap().input_value, "helloworld123");

        // Ctrl+V with control character \u{16} into textarea preserves normalized newlines.
        *clip.lock().unwrap() = Some("line1\r\nline2".to_string());
        session.tree.set_focus(Some(multi_id));
        session.modifiers = Modifiers::CONTROL;
        assert!(session.dispatch_key_down(Key::Character("\u{16}".into()), Code::KeyV, None, false));
        assert_eq!(session.tree.get(multi_id).unwrap().input_value, "line1\nline2");
    }

    #[cfg(feature = "dioxus")]
    #[test]
    fn translates_insert_paste_and_shortcut_keycodes() {
        use keyboard_types::{Code, Key};
        use winit::keyboard::{Key as WinitKey, KeyCode as WinitKeyCode, NamedKey, PhysicalKey};
        assert_eq!(super::translate_key(&WinitKey::Named(NamedKey::Insert)), Key::Insert);
        assert_eq!(super::translate_key(&WinitKey::Named(NamedKey::Paste)), Key::Paste);
        assert_eq!(super::translate_code(PhysicalKey::Code(WinitKeyCode::Insert)), Code::Insert);
        assert_eq!(super::translate_code(PhysicalKey::Code(WinitKeyCode::KeyV)), Code::KeyV);
    }
}
