//! # aeon-native
//!
//! Framework-free, Blitz-free native Rust renderer for Aeon UI (`UI = f(statechart)`).
//!
//! ## Architecture
//! - Plain Rust [`builder::TreeBuilder`] -> arena-backed [`tree::AeonTree`] (default, zero framework deps)
//! - Optional `dioxus` feature (`dioxus_core::VirtualDom` + `WriteMutations` bridge)
//! - Bounded native CSS cascade via [`css`] + typed Rust [`style::Style`] and [`style::ThemeTokens`]
//! - [`layout::LayoutEngine`] (Taffy 0.9 + Parley 0.6 text shaping + native scroll & hit-testing)
//! - [`paint::VelloPainter`] (Vello 0.6 GPU scene builder with damage tracking)
//! - [`tree_runtime`] / [`runtime`] (Winit 0.30 + wgpu 26 event loop, native input/selection/IME/focus)
//!
//! ## Minimal headless example
//!
//! ```rust
//! use aeon_native::{AeonTreeSession, Style};
//!
//! let mut session = AeonTreeSession::new(400.0, 200.0);
//! session.rebuild(|b, root| {
//!     let box_id = b.div(root).id("card").typed_style(Style::new().w(200.0).h(80.0)).finish();
//!     b.text(box_id, "Hello Aeon Native");
//! });
//! session.sync();
//! let card = session.tree.find_by_id("card").unwrap();
//! assert_eq!(session.layout.get(card).unwrap().abs_rect.width, 200.0);
//! ```

pub mod a11y;
pub mod builder;
mod clipboard;
pub mod css;
pub mod headless;
mod input;
pub mod layout;
pub mod media;
pub mod motion;
#[cfg(feature = "dioxus")]
pub mod mutations;
pub mod paint;
pub mod runtime;
mod selection;
pub mod style;
mod svg;
mod text_raster;
pub mod theme;
pub mod touch;
pub mod tree;
pub mod tree_runtime;
pub mod tw;
pub mod types;

pub use a11y::{
    build_tree_update, from_accesskit_id, resolve_role, to_accesskit_id,
    translate_action_request, A11yAction,
};
pub use accesskit;
pub use builder::{NodeBuilder, TreeBuilder};
pub use clipboard::{clear_clipboard_provider, set_clipboard_provider, ClipboardProvider};
pub use css::{DefaultStylesheet, InsetEdges, ViewportInsets};
pub use headless::{
    HeadlessRenderError, HeadlessRenderOptions, HeadlessRenderer, LayoutDump, NodeDump, RectDump,
    RenderedFrame, ScrollDump,
};
pub use input::{
    clear_soft_keyboard_provider, set_soft_keyboard_provider, InputTypeHint, SoftKeyboardProvider,
    SoftKeyboardRequest,
};
pub use keyboard_types::{Code, Key, Modifiers};

pub use layout::{hit_test, register_font_bytes, register_font_data, LayoutEngine};
pub use media::{ImageAttr, ImageError, ImageFit, ImagePixels};
pub use motion::MotionEngine;
#[cfg(feature = "dioxus")]
pub use mutations::TreeMutationWriter;
pub use paint::{caret_rect, paint_scene, paint_scene_scaled, CanvasPaintFn, DamageRegion, PaintStats, VelloPainter};
pub use peniko::ImageQuality;
pub use runtime::{
    current_viewport_insets, focus_window, set_viewport_insets, AeonAppConfig, AeonWindowIcon,
    GpuRenderHook, GpuSurfaceFrame, GpuSurfaceRequest, PointerDownOutcome, PointerMoveOutcome,
};
#[cfg(feature = "dioxus")]
pub use runtime::{
    run, run_virtual_dom, run_virtual_dom_with_gpu_hook, run_with_config, run_with_gpu_hook,
    run_with_props, AeonNativeSession,
};
#[cfg(all(feature = "dioxus", target_os = "android"))]
pub use runtime::{run_virtual_dom_android, run_virtual_dom_android_with_gpu_hook};
pub use theme::{active_theme_from_nodes, resolve_node_style, tokens_for};
pub use touch::{
    TouchAction, TouchConfig, TouchContext, TouchEvent, TouchGestureController,
    TouchGestureMachine, TouchState,
};
pub use tree::AeonTree;
pub use tree_runtime::{
    run_tree_app, run_tree_app_with_gpu_hook, AeonTreeApp, AeonTreeHost, AeonTreeSession,
    AeonWakeHandle, EventResponse, NativeEvent, PointerButton, TreeAppContext,
};
#[cfg(target_os = "android")]
pub use tree_runtime::{run_tree_app_android, run_tree_app_android_with_gpu_hook};
#[cfg(target_os = "android")]
pub use winit::platform::android::activity::AndroidApp;
pub use types::{ComputedLayout, ComputedNode, DocumentSelection, FocusModality, NodeData, NodeId, NodeKind, Rect, ScrollState, TextCarouselMetrics, TextPoint};

pub use aeon_core::{self, TextOverflowMode, TextOverflowSnapshot, TextOverflowState};
pub use aeon_primitives;
pub use aeon_ui::{self, aeon_css, aeon_css_layers, AeonMode, AeonStyleLayers, AeonTheme};
pub use style::{
    AlignItems, AnimationDirection, AnimationFillMode, AnimationKind, AnimationSpec, BoxShadow,
    ClipPath, Color, ContainerType, Display, Edges, FlexDirection, FlexWrap, FontWeight, Gradient,
    GradientStop, HueInterpolation, JustifyContent, KeyframeStop, Keyframes, Length, Overflow,
    Position, Style, StyleAttr, ThemeTokens, TimingFunction, Transform, TransitionProperty,
    TransitionSpec, UserSelect,
};
