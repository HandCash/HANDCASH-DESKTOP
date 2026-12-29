//! Deterministic headless offscreen rendering (RGBA / PNG) and structured layout/state dump API.
//!
//! Designed for automated visual and layout oracle checks in RSI loops and CI without requiring
//! a native display server or window handle.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::path::Path;
use std::sync::mpsc;

use kurbo::Affine;
use vello::{AaConfig, AaSupport, RenderParams, Renderer, RendererOptions, Scene};

#[cfg(feature = "dioxus")]
use crate::runtime::AeonNativeSession;
use crate::tree_runtime::AeonTreeSession;
use crate::style::{Color, Display, FlexDirection, Overflow};
use crate::types::{ComputedLayout, NodeData, NodeId, NodeKind, Rect};

/// Error returned by headless offscreen rendering or PNG encoding.
#[derive(Debug)]
pub enum HeadlessRenderError {
    InvalidDimensions { width: u32, height: u32 },
    NoAdapter,
    DeviceRequest(String),
    Vello(String),
    BufferMap(String),
    PngEncode(String),
    Io(std::io::Error),
}

impl fmt::Display for HeadlessRenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid offscreen render dimensions: {width}x{height}")
            }
            Self::NoAdapter => write!(f, "no suitable headless wgpu adapter available"),
            Self::DeviceRequest(err) => write!(f, "wgpu device request failed: {err}"),
            Self::Vello(err) => write!(f, "vello render_to_texture failed: {err}"),
            Self::BufferMap(err) => write!(f, "staging buffer map failed: {err}"),
            Self::PngEncode(err) => write!(f, "PNG encoding failed: {err}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl std::error::Error for HeadlessRenderError {}

impl From<std::io::Error> for HeadlessRenderError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Options controlling a headless offscreen render.
#[derive(Debug, Clone, Copy)]
pub struct HeadlessRenderOptions {
    /// Background clear color. Defaults to `session.tokens.bg` when `None`.
    pub base_color: Option<Color>,
    /// Physical scale factor. Defaults to `session.scale_factor` when `None`.
    pub scale_factor: Option<f32>,
    /// Anti-aliasing method. Defaults to [`AaConfig::Area`] for deterministic output.
    pub antialiasing: AaConfig,
}

impl Default for HeadlessRenderOptions {
    fn default() -> Self {
        Self {
            base_color: None,
            scale_factor: None,
            antialiasing: AaConfig::Area,
        }
    }
}

/// Raw RGBA8 rendered frame produced by [`HeadlessRenderer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed row-major RGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

impl RenderedFrame {
    /// Read the `[r, g, b, a]` pixel at `(x, y)`, or `None` if out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some([
            self.rgba[idx],
            self.rgba[idx + 1],
            self.rgba[idx + 2],
            self.rgba[idx + 3],
        ])
    }

    /// Fraction of pixels differing from `other` by more than `channel_tolerance` on any channel.
    /// Returns `None` if dimensions differ or either frame is empty.
    pub fn diff_ratio(&self, other: &RenderedFrame, channel_tolerance: u8) -> Option<f32> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let total = (self.width as usize).checked_mul(self.height as usize)?;
        if total == 0 {
            return None;
        }
        let mut diff_pixels = 0usize;
        for (a, b) in self.rgba.chunks_exact(4).zip(other.rgba.chunks_exact(4)) {
            if a[0].abs_diff(b[0]) > channel_tolerance
                || a[1].abs_diff(b[1]) > channel_tolerance
                || a[2].abs_diff(b[2]) > channel_tolerance
                || a[3].abs_diff(b[3]) > channel_tolerance
            {
                diff_pixels += 1;
            }
        }
        Some(diff_pixels as f32 / total as f32)
    }

    /// Encode this RGBA8 frame into deterministic PNG bytes.
    pub fn encode_png(&self) -> Result<Vec<u8>, HeadlessRenderError> {
        if self.width == 0 || self.height == 0 {
            return Err(HeadlessRenderError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Default);
            encoder.set_filter(png::FilterType::NoFilter);
            let mut writer = encoder
                .write_header()
                .map_err(|e| HeadlessRenderError::PngEncode(e.to_string()))?;
            writer
                .write_image_data(&self.rgba)
                .map_err(|e| HeadlessRenderError::PngEncode(e.to_string()))?;
        }
        Ok(out)
    }

    /// Encode and write this frame as a PNG file at `path`.
    pub fn save_png(&self, path: impl AsRef<Path>) -> Result<(), HeadlessRenderError> {
        let bytes = self.encode_png()?;
        std::fs::write(path, bytes)?;
        Ok(())
    }
}

/// Reusable offscreen wgpu + Vello renderer for deterministic headless screenshots.
pub struct HeadlessRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    max_texture_dim: u32,
}

impl HeadlessRenderer {
    /// Initialize a headless wgpu device and Vello renderer without creating any OS window.
    pub fn new() -> Result<Self, HeadlessRenderError> {
        let adapter = request_headless_adapter().ok_or(HeadlessRenderError::NoAdapter)?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("aeon-native-headless-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| HeadlessRenderError::DeviceRequest(e.to_string()))?;

        let max_texture_dim = device.limits().max_texture_dimension_2d.max(1);
        let renderer = Renderer::new(
            &device,
            RendererOptions {
                use_cpu: false,
                antialiasing_support: AaSupport::all(),
                num_init_threads: None,
                pipeline_cache: None,
            },
        )
        .map_err(|e| HeadlessRenderError::Vello(format!("{e:?}")))?;

        Ok(Self {
            device,
            queue,
            renderer,
            max_texture_dim,
        })
    }

    /// Render a `vello::Scene` into a tightly packed RGBA8 [`RenderedFrame`].
    pub fn render_scene(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
        base_color: Color,
        antialiasing: AaConfig,
    ) -> Result<RenderedFrame, HeadlessRenderError> {
        if width == 0 || height == 0 || width > self.max_texture_dim || height > self.max_texture_dim
        {
            return Err(HeadlessRenderError::InvalidDimensions { width, height });
        }

        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("aeon-native-headless-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let params = RenderParams {
            base_color: base_color.to_peniko(),
            width,
            height,
            antialiasing_method: antialiasing,
        };
        self.renderer
            .render_to_texture(&self.device, &self.queue, scene, &view, &params)
            .map_err(|e| HeadlessRenderError::Vello(format!("{e:?}")))?;

        let unpadded_bytes_per_row = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;
        let buffer_size = u64::from(padded_bytes_per_row) * u64::from(height);

        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("aeon-native-headless-readback"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("aeon-native-headless-copy"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv()
            .map_err(|e| HeadlessRenderError::BufferMap(e.to_string()))?
            .map_err(|e| HeadlessRenderError::BufferMap(format!("{e:?}")))?;

        let mapped = slice.get_mapped_range();
        let mut rgba = Vec::with_capacity((unpadded_bytes_per_row as usize) * (height as usize));
        for row in 0..height as usize {
            let start = row * (padded_bytes_per_row as usize);
            let end = start + (unpadded_bytes_per_row as usize);
            rgba.extend_from_slice(&mapped[start..end]);
        }
        drop(mapped);
        staging.unmap();

        Ok(RenderedFrame {
            width,
            height,
            rgba,
        })
    }

    /// Sync, paint, and render an [`AeonNativeSession`] into an RGBA8 [`RenderedFrame`].
    #[cfg(feature = "dioxus")]
    pub fn render_session(
        &mut self,
        session: &mut AeonNativeSession,
        options: HeadlessRenderOptions,
    ) -> Result<RenderedFrame, HeadlessRenderError> {
        let sf = options
            .scale_factor
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(session.scale_factor)
            .max(0.25);
        session.set_scale_factor(sf);
        session.sync();
        let base_color = options.base_color.unwrap_or(session.tokens.bg);
        let width = (session.viewport_width * sf).round().max(1.0) as u32;
        let height = (session.viewport_height * sf).round().max(1.0) as u32;
        let scene = session.paint_scene();
        if (sf - 1.0).abs() > 0.001 {
            let mut scaled = Scene::new();
            scaled.append(scene, Some(Affine::scale(f64::from(sf))));
            self.render_scene(&scaled, width, height, base_color, options.antialiasing)
        } else {
            self.render_scene(scene, width, height, base_color, options.antialiasing)
        }
    }

    /// Sync, paint, render, and encode an [`AeonNativeSession`] directly to PNG bytes.
    #[cfg(feature = "dioxus")]
    pub fn render_session_png(
        &mut self,
        session: &mut AeonNativeSession,
        options: HeadlessRenderOptions,
    ) -> Result<Vec<u8>, HeadlessRenderError> {
        self.render_session(session, options)?.encode_png()
    }

    /// Sync, paint, and render a VirtualDom-free [`AeonTreeSession`] into an RGBA8 [`RenderedFrame`].
    pub fn render_tree_session(
        &mut self,
        session: &mut AeonTreeSession,
        options: HeadlessRenderOptions,
    ) -> Result<RenderedFrame, HeadlessRenderError> {
        let sf = options
            .scale_factor
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(session.scale_factor)
            .max(0.25);
        session.set_scale_factor(sf);
        session.sync();
        let base_color = options.base_color.unwrap_or(session.tokens.bg);
        let width = (session.viewport_width * sf).round().max(1.0) as u32;
        let height = (session.viewport_height * sf).round().max(1.0) as u32;
        let scene = session.paint_scene();
        if (sf - 1.0).abs() > 0.001 {
            let mut scaled = Scene::new();
            scaled.append(scene, Some(Affine::scale(f64::from(sf))));
            self.render_scene(&scaled, width, height, base_color, options.antialiasing)
        } else {
            self.render_scene(scene, width, height, base_color, options.antialiasing)
        }
    }

    /// Sync, paint, render, and encode a VirtualDom-free [`AeonTreeSession`] directly to PNG bytes.
    pub fn render_tree_session_png(
        &mut self,
        session: &mut AeonTreeSession,
        options: HeadlessRenderOptions,
    ) -> Result<Vec<u8>, HeadlessRenderError> {
        self.render_tree_session(session, options)?.encode_png()
    }
}

fn request_headless_adapter() -> Option<wgpu::Adapter> {
    let primary = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY);
    let backend_sets = if primary == wgpu::Backends::all() {
        vec![primary]
    } else {
        vec![primary, wgpu::Backends::all()]
    };
    for force_fallback_adapter in [false, true] {
        for &backends in &backend_sets {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends,
                ..Default::default()
            });
            if let Ok(adapter) = pollster::block_on(instance.request_adapter(
                &wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter,
                },
            )) {
                return Some(adapter);
            }
        }
    }
    None
}

/// Serializable axis-aligned rectangle in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectDump {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl From<Rect> for RectDump {
    fn from(r: Rect) -> Self {
        Self {
            x: normalize_zero(r.x),
            y: normalize_zero(r.y),
            width: normalize_zero(r.width),
            height: normalize_zero(r.height),
        }
    }
}

impl RectDump {
    /// Returns `true` if `self` and `other` have a positive-area intersection.
    pub fn intersects(&self, other: &RectDump) -> bool {
        self.width > 0.0
            && self.height > 0.0
            && other.width > 0.0
            && other.height > 0.0
            && self.x < other.x + other.width
            && self.x + self.width > other.x
            && self.y < other.y + other.height
            && self.y + self.height > other.y
    }
}

/// Serializable scroll metrics for a node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollDump {
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub max_scroll_x: f32,
    pub max_scroll_y: f32,
}

/// Deterministic layout-box + state snapshot of a single node in the native tree.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeDump {
    pub id: usize,
    pub kind: &'static str,
    pub tag: Option<String>,
    pub text: Option<String>,
    pub scope: Option<String>,
    pub part: Option<String>,
    pub state: Option<String>,
    pub attrs: BTreeMap<String, String>,
    pub local_rect: Option<RectDump>,
    pub abs_rect: Option<RectDump>,
    pub content_width: f32,
    pub content_height: f32,
    pub scroll: ScrollDump,
    pub display: &'static str,
    pub box_sizing: &'static str,
    pub flex_direction: &'static str,
    pub overflow_x: &'static str,
    pub overflow_y: &'static str,
    pub visibility_hidden: bool,
    pub opacity: f32,
    pub z_index: i32,
    pub focused: bool,
    pub hovered: bool,
    pub active: bool,
    pub children: Vec<NodeDump>,
}

impl NodeDump {
    /// Recursively find the first node whose `id` HTML attribute equals `html_id`.
    pub fn find_by_id(&self, html_id: &str) -> Option<&NodeDump> {
        if self.attrs.get("id").map(String::as_str) == Some(html_id) {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find_by_id(html_id))
    }

    /// Collect all nodes matching `data-aeon-scope == scope` and `data-aeon-part == part`.
    pub fn find_by_aeon_part<'a>(&'a self, scope: &str, part: &str, out: &mut Vec<&'a NodeDump>) {
        if self.scope.as_deref() == Some(scope) && self.part.as_deref() == Some(part) {
            out.push(self);
        }
        for child in &self.children {
            child.find_by_aeon_part(scope, part, out);
        }
    }

    /// Collect all nodes with attribute `key == value`.
    pub fn find_by_attr<'a>(&'a self, key: &str, value: &str, out: &mut Vec<&'a NodeDump>) {
        if self.attrs.get(key).map(String::as_str) == Some(value) {
            out.push(self);
        }
        for child in &self.children {
            child.find_by_attr(key, value, out);
        }
    }

    /// Flatten this subtree in pre-order.
    pub fn collect_all<'a>(&'a self, out: &mut Vec<&'a NodeDump>) {
        out.push(self);
        for child in &self.children {
            child.collect_all(out);
        }
    }
}

/// Full deterministic layout-box and interaction-state dump of an [`AeonNativeSession`].
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutDump {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub scale_factor: f32,
    pub theme: String,
    pub mode: String,
    pub focused: Option<usize>,
    pub hovered: Option<usize>,
    pub active: Option<usize>,
    pub root: NodeDump,
}

impl LayoutDump {
    /// Build a deterministic layout/state dump from a laid-out session.
    #[cfg(feature = "dioxus")]
    pub fn from_session(session: &AeonNativeSession) -> Self {
        let root = dump_node(&session.tree.nodes, &session.layout, session.tree.root)
            .unwrap_or_else(|| empty_root_dump(session.tree.root));
        Self {
            viewport_width: normalize_zero(session.viewport_width),
            viewport_height: normalize_zero(session.viewport_height),
            scale_factor: normalize_zero(session.scale_factor),
            theme: session.theme.as_str().to_owned(),
            mode: session.mode.as_str().to_owned(),
            focused: session.tree.focused.map(|id| id.0),
            hovered: session.tree.hovered.map(|id| id.0),
            active: session.tree.active.map(|id| id.0),
            root,
        }
    }

    /// Build a deterministic layout/state dump from a VirtualDom-free [`AeonTreeSession`].
    pub fn from_tree_session(session: &AeonTreeSession) -> Self {
        let root = dump_node(&session.tree.nodes, &session.layout, session.tree.root)
            .unwrap_or_else(|| empty_root_dump(session.tree.root));
        Self {
            viewport_width: normalize_zero(session.viewport_width),
            viewport_height: normalize_zero(session.viewport_height),
            scale_factor: normalize_zero(session.scale_factor),
            theme: session.theme.as_str().to_owned(),
            mode: session.mode.as_str().to_owned(),
            focused: session.tree.focused.map(|id| id.0),
            hovered: session.tree.hovered.map(|id| id.0),
            active: session.tree.active.map(|id| id.0),
            root,
        }
    }

    /// Find the first node with HTML `id == html_id`.
    pub fn find_by_id(&self, html_id: &str) -> Option<&NodeDump> {
        self.root.find_by_id(html_id)
    }

    /// Find all nodes matching `data-aeon-scope == scope` and `data-aeon-part == part`.
    pub fn find_by_aeon_part(&self, scope: &str, part: &str) -> Vec<&NodeDump> {
        let mut out = Vec::new();
        self.root.find_by_aeon_part(scope, part, &mut out);
        out
    }

    /// Find all nodes with attribute `key == value`.
    pub fn find_by_attr(&self, key: &str, value: &str) -> Vec<&NodeDump> {
        let mut out = Vec::new();
        self.root.find_by_attr(key, value, &mut out);
        out
    }

    /// Return all nodes in pre-order traversal.
    pub fn all_nodes(&self) -> Vec<&NodeDump> {
        let mut out = Vec::new();
        self.root.collect_all(&mut out);
        out
    }

    /// Serialize to deterministic compact JSON (stable key ordering, normalized zeros).
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(1024);
        self.write_json(&mut out, None, 0);
        out
    }

    /// Serialize to deterministic pretty-printed JSON (2-space indentation).
    pub fn to_json_pretty(&self) -> String {
        let mut out = String::with_capacity(2048);
        self.write_json(&mut out, Some(2), 0);
        out
    }

    fn write_json(&self, out: &mut String, indent: Option<usize>, depth: usize) {
        out.push('{');
        let next = depth + 1;
        write_sep(out, indent, next, true);
        write_kv_f32(out, "viewport_width", self.viewport_width);
        write_sep(out, indent, next, false);
        write_kv_f32(out, "viewport_height", self.viewport_height);
        write_sep(out, indent, next, false);
        write_kv_f32(out, "scale_factor", self.scale_factor);
        write_sep(out, indent, next, false);
        write_kv_str(out, "theme", &self.theme);
        write_sep(out, indent, next, false);
        write_kv_str(out, "mode", &self.mode);
        write_sep(out, indent, next, false);
        write_kv_opt_usize(out, "focused", self.focused);
        write_sep(out, indent, next, false);
        write_kv_opt_usize(out, "hovered", self.hovered);
        write_sep(out, indent, next, false);
        write_kv_opt_usize(out, "active", self.active);
        write_sep(out, indent, next, false);
        write_json_str(out, "root");
        out.push(':');
        if indent.is_some() {
            out.push(' ');
        }
        self.root.write_json(out, indent, next);
        if indent.is_some() {
            out.push('\n');
            push_indent(out, indent, depth);
        }
        out.push('}');
    }
}

impl NodeDump {
    fn write_json(&self, out: &mut String, indent: Option<usize>, depth: usize) {
        out.push('{');
        let next = depth + 1;
        write_sep(out, indent, next, true);
        write_json_str(out, "id");
        let _ = write!(out, ":{}", self.id);
        write_sep(out, indent, next, false);
        write_kv_str(out, "kind", self.kind);
        write_sep(out, indent, next, false);
        write_kv_opt_str(out, "tag", self.tag.as_deref());
        write_sep(out, indent, next, false);
        write_kv_opt_str(out, "text", self.text.as_deref());
        write_sep(out, indent, next, false);
        write_kv_opt_str(out, "scope", self.scope.as_deref());
        write_sep(out, indent, next, false);
        write_kv_opt_str(out, "part", self.part.as_deref());
        write_sep(out, indent, next, false);
        write_kv_opt_str(out, "state", self.state.as_deref());
        write_sep(out, indent, next, false);
        write_json_str(out, "attrs");
        out.push(':');
        if indent.is_some() {
            out.push(' ');
        }
        out.push('{');
        for (i, (k, v)) in self.attrs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_str(out, k);
            out.push(':');
            write_json_str(out, v);
        }
        out.push('}');
        write_sep(out, indent, next, false);
        write_kv_opt_rect(out, "local_rect", self.local_rect);
        write_sep(out, indent, next, false);
        write_kv_opt_rect(out, "abs_rect", self.abs_rect);
        write_sep(out, indent, next, false);
        write_kv_f32(out, "content_width", self.content_width);
        write_sep(out, indent, next, false);
        write_kv_f32(out, "content_height", self.content_height);
        write_sep(out, indent, next, false);
        write_json_str(out, "scroll");
        out.push_str(":{");
        write_kv_f32(out, "scroll_x", self.scroll.scroll_x);
        out.push(',');
        write_kv_f32(out, "scroll_y", self.scroll.scroll_y);
        out.push(',');
        write_kv_f32(out, "max_scroll_x", self.scroll.max_scroll_x);
        out.push(',');
        write_kv_f32(out, "max_scroll_y", self.scroll.max_scroll_y);
        out.push('}');
        write_sep(out, indent, next, false);
        write_kv_str(out, "display", self.display);
        write_sep(out, indent, next, false);
        write_kv_str(out, "box_sizing", self.box_sizing);
        write_sep(out, indent, next, false);
        write_kv_str(out, "flex_direction", self.flex_direction);
        write_sep(out, indent, next, false);
        write_kv_str(out, "overflow_x", self.overflow_x);
        write_sep(out, indent, next, false);
        write_kv_str(out, "overflow_y", self.overflow_y);
        write_sep(out, indent, next, false);
        write_kv_bool(out, "visibility_hidden", self.visibility_hidden);
        write_sep(out, indent, next, false);
        write_kv_f32(out, "opacity", self.opacity);
        write_sep(out, indent, next, false);
        write_json_str(out, "z_index");
        let _ = write!(out, ":{}", self.z_index);
        write_sep(out, indent, next, false);
        write_kv_bool(out, "focused", self.focused);
        write_sep(out, indent, next, false);
        write_kv_bool(out, "hovered", self.hovered);
        write_sep(out, indent, next, false);
        write_kv_bool(out, "active", self.active);
        write_sep(out, indent, next, false);
        write_json_str(out, "children");
        out.push(':');
        if indent.is_some() {
            out.push(' ');
        }
        out.push('[');
        for (i, child) in self.children.iter().enumerate() {
            write_sep(out, indent, next + 1, i == 0);
            child.write_json(out, indent, next + 1);
        }
        if !self.children.is_empty() && indent.is_some() {
            out.push('\n');
            push_indent(out, indent, next);
        }
        out.push(']');
        if indent.is_some() {
            out.push('\n');
            push_indent(out, indent, depth);
        }
        out.push('}');
    }
}

fn dump_node(
    nodes: &[Option<NodeData>],
    layout: &ComputedLayout,
    id: NodeId,
) -> Option<NodeDump> {
    let node = nodes.get(id.0)?.as_ref()?;
    let computed = layout.get(id);

    let (kind, tag, text) = match &node.kind {
        NodeKind::Root => ("root", None, None),
        NodeKind::Element { tag } => {
            let text = if node.is_text_input() {
                Some(node.input_display_value().into_owned())
            } else {
                None
            };
            ("element", Some(tag.clone()), text)
        }
        NodeKind::Text { content } => ("text", None, Some(content.clone())),
        NodeKind::Placeholder => ("placeholder", None, None),
    };

    let mut attrs: BTreeMap<String, String> = node
        .attrs
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if node.is_password() {
        if let Some(val) = attrs.get_mut("value") {
            *val = "•".repeat(val.chars().count());
        }
    }

    let (
        local_rect,
        abs_rect,
        content_width,
        content_height,
        display,
        box_sizing,
        flex_direction,
        overflow_x,
        overflow_y,
        visibility_hidden,
        opacity,
        z_index,
    ) = if let Some(c) = computed {
        (
            Some(RectDump::from(c.local_rect)),
            Some(RectDump::from(c.abs_rect)),
            normalize_zero(c.content_width),
            normalize_zero(c.content_height),
            display_str(c.style.display),
            if c.style.content_box {
                "content-box"
            } else {
                "border-box"
            },
            flex_direction_str(c.style.flex_direction),
            overflow_str(c.style.overflow_x),
            overflow_str(c.style.overflow_y),
            c.style.visibility_hidden,
            normalize_zero(c.style.opacity),
            c.style.z_index,
        )
    } else {
        (
            None,
            None,
            0.0,
            0.0,
            "none",
            "border-box",
            "row",
            "visible",
            "visible",
            false,
            1.0,
            0,
        )
    };

    let children = node
        .children
        .iter()
        .filter_map(|&cid| dump_node(nodes, layout, cid))
        .collect();

    Some(NodeDump {
        id: id.0,
        kind,
        tag,
        text,
        scope: node.attr("data-aeon-scope").map(str::to_owned),
        part: node.attr("data-aeon-part").map(str::to_owned),
        state: node.attr("data-aeon-state").map(str::to_owned),
        attrs,
        local_rect,
        abs_rect,
        content_width,
        content_height,
        scroll: ScrollDump {
            scroll_x: normalize_zero(node.scroll.scroll_x),
            scroll_y: normalize_zero(node.scroll.scroll_y),
            max_scroll_x: normalize_zero(node.scroll.max_scroll_x()),
            max_scroll_y: normalize_zero(node.scroll.max_scroll_y()),
        },
        display,
        box_sizing,
        flex_direction,
        overflow_x,
        overflow_y,
        visibility_hidden,
        opacity,
        z_index,
        focused: node.focused,
        hovered: node.hovered,
        active: node.active,
        children,
    })
}

fn empty_root_dump(id: NodeId) -> NodeDump {
    NodeDump {
        id: id.0,
        kind: "root",
        tag: None,
        text: None,
        scope: None,
        part: None,
        state: None,
        attrs: BTreeMap::new(),
        local_rect: None,
        abs_rect: None,
        content_width: 0.0,
        content_height: 0.0,
        scroll: ScrollDump {
            scroll_x: 0.0,
            scroll_y: 0.0,
            max_scroll_x: 0.0,
            max_scroll_y: 0.0,
        },
        display: "flex",
        box_sizing: "border-box",
        flex_direction: "column",
        overflow_x: "visible",
        overflow_y: "visible",
        visibility_hidden: false,
        opacity: 1.0,
        z_index: 0,
        focused: false,
        hovered: false,
        active: false,
        children: Vec::new(),
    }
}

fn normalize_zero(v: f32) -> f32 {
    if !v.is_finite() || v == 0.0 {
        0.0
    } else {
        v
    }
}

fn display_str(d: Display) -> &'static str {
    match d {
        Display::Flex => "flex",
        Display::Block => "block",
        Display::Grid => "grid",
        Display::Contents => "contents",
        Display::None => "none",
    }
}

fn flex_direction_str(d: FlexDirection) -> &'static str {
    match d {
        FlexDirection::Row => "row",
        FlexDirection::Column => "column",
        FlexDirection::RowReverse => "row-reverse",
        FlexDirection::ColumnReverse => "column-reverse",
    }
}

fn overflow_str(o: Overflow) -> &'static str {
    match o {
        Overflow::Visible => "visible",
        Overflow::Hidden => "hidden",
        Overflow::Scroll => "scroll",
    }
}

fn push_indent(out: &mut String, indent: Option<usize>, depth: usize) {
    if let Some(spaces) = indent {
        for _ in 0..(spaces * depth) {
            out.push(' ');
        }
    }
}

fn write_sep(out: &mut String, indent: Option<usize>, depth: usize, first: bool) {
    if !first {
        out.push(',');
    }
    if indent.is_some() {
        out.push('\n');
        push_indent(out, indent, depth);
    }
}

fn write_json_str(out: &mut String, s: &str) {
    out.push('\x22');
    for ch in s.chars() {
        match ch {
            '\x22' => {
                out.push('\x5c');
                out.push('\x22');
            }
            '\x5c' => {
                out.push('\x5c');
                out.push('\x5c');
            }
            '\n' => {
                out.push('\x5c');
                out.push('n');
            }
            '\r' => {
                out.push('\x5c');
                out.push('r');
            }
            '\t' => {
                out.push('\x5c');
                out.push('t');
            }
            c if (c as u32) < 0x20 => {
                out.push('\x5c');
                let _ = write!(out, "u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('\x22');
}

fn write_kv_str(out: &mut String, k: &str, v: &str) {
    write_json_str(out, k);
    out.push(':');
    write_json_str(out, v);
}

fn write_kv_bool(out: &mut String, k: &str, v: bool) {
    write_json_str(out, k);
    let _ = write!(out, ":{v}");
}

fn write_kv_opt_str(out: &mut String, k: &str, v: Option<&str>) {
    write_json_str(out, k);
    out.push(':');
    match v {
        Some(s) => write_json_str(out, s),
        None => out.push_str("null"),
    }
}

fn write_kv_opt_usize(out: &mut String, k: &str, v: Option<usize>) {
    write_json_str(out, k);
    out.push(':');
    match v {
        Some(n) => {
            let _ = write!(out, "{n}");
        }
        None => out.push_str("null"),
    }
}

fn write_kv_f32(out: &mut String, k: &str, v: f32) {
    write_json_str(out, k);
    out.push(':');
    let n = normalize_zero(v);
    if n.fract() == 0.0 {
        let _ = write!(out, "{n:.1}");
    } else {
        let _ = write!(out, "{n}");
    }
}

fn write_kv_opt_rect(out: &mut String, k: &str, rect: Option<RectDump>) {
    write_json_str(out, k);
    out.push(':');
    match rect {
        Some(r) => {
            out.push('{');
            write_kv_f32(out, "x", r.x);
            out.push(',');
            write_kv_f32(out, "y", r.y);
            out.push(',');
            write_kv_f32(out, "width", r.width);
            out.push(',');
            write_kv_f32(out, "height", r.height);
            out.push('}');
        }
        None => out.push_str("null"),
    }
}
