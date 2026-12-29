//! Typed Rust styling system for `aeon-native` (zero Stylo).
//!
//! [`Style`] is the single computed-style representation consumed by layout and paint.
//! Author CSS from `<style>` elements and inline `style` attributes is cascaded into it by
//! [`crate::css`]; typed [`StyleAttr`] overrides are merged last via [`Style::merge_from`].

use std::sync::Arc;

use peniko::Color as PenikoColor;

/// RGBA color in sRGB space (0..=255 per channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
            a: 255,
        }
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    pub fn parse_hex(s: &str) -> Option<Self> {
        let s = s.trim().strip_prefix('#')?;
        if !s.is_ascii() {
            return None;
        }
        match s.len() {
            3 => {
                let r = u8::from_str_radix(&s[0..1], 16).ok()?;
                let g = u8::from_str_radix(&s[1..2], 16).ok()?;
                let b = u8::from_str_radix(&s[2..3], 16).ok()?;
                Some(Self::rgb(r * 17, g * 17, b * 17))
            }
            6 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                Some(Self::rgb(r, g, b))
            }
            8 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                let a = u8::from_str_radix(&s[6..8], 16).ok()?;
                Some(Self::rgba(r, g, b, a))
            }
            _ => None,
        }
    }

    pub fn to_peniko(self) -> PenikoColor {
        PenikoColor::from_rgba8(self.r, self.g, self.b, self.a)
    }

    /// Convert sRGB channel (0..=1) to linear sRGB.
    fn srgb_to_linear(c: f32) -> f32 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    /// Convert linear sRGB channel (0..=1) to sRGB.
    fn linear_to_srgb(c: f32) -> f32 {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.0031308 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    }

    /// Convert this sRGB color to Björn Ottosson's perceptual Oklab `(L, a, b)`.
    pub fn to_oklab(self) -> (f32, f32, f32) {
        let r = f64::from(Self::srgb_to_linear(self.r as f32 / 255.0));
        let g = f64::from(Self::srgb_to_linear(self.g as f32 / 255.0));
        let b = f64::from(Self::srgb_to_linear(self.b as f32 / 255.0));

        let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
        let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
        let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;

        let l_ = l.cbrt();
        let m_ = m.cbrt();
        let s_ = s.cbrt();

        (
            (0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_) as f32,
            (1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_) as f32,
            (0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_) as f32,
        )
    }

    /// Construct an sRGB color from Oklab `(L, a, b)` and `alpha` in `0.0..=1.0`.
    pub fn from_oklab(l: f32, a: f32, b: f32, alpha: f32) -> Self {
        let (l, a, b) = (f64::from(l), f64::from(a), f64::from(b));
        let l_ = l + 0.3963377774 * a + 0.2158037573 * b;
        let m_ = l - 0.1055613458 * a - 0.0638541728 * b;
        let s_ = l - 0.0894841775 * a - 1.2914855480 * b;

        let l3 = l_ * l_ * l_;
        let m3 = m_ * m_ * m_;
        let s3 = s_ * s_ * s_;

        let r = (4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3) as f32;
        let g = (-1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3) as f32;
        let b = (-0.0041960863 * l3 - 0.7034186147 * m3 + 1.7076147010 * s3) as f32;

        Self::rgba(
            (Self::linear_to_srgb(r) * 255.0).round() as u8,
            (Self::linear_to_srgb(g) * 255.0).round() as u8,
            (Self::linear_to_srgb(b) * 255.0).round() as u8,
            (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    }

    /// Convert this sRGB color to Oklch `(L, C, H_deg)`.
    pub fn to_oklch(self) -> (f32, f32, f32) {
        let (l, a, b) = self.to_oklab();
        let c = (a * a + b * b).sqrt();
        let h = b.atan2(a).to_degrees().rem_euclid(360.0);
        (l, c, h)
    }

    /// Construct an sRGB color from Oklch `(L, C, H_deg)` and `alpha` in `0.0..=1.0`.
    pub fn from_oklch(l: f32, c: f32, h_deg: f32, alpha: f32) -> Self {
        let rad = h_deg.to_radians();
        Self::from_oklab(l, c * rad.cos(), c * rad.sin(), alpha)
    }

    /// CSS Color 5 premultiplied `color-mix(in oklab, ...)` with normalized weights `wa`, `wb` and alpha multiplier.
    pub fn mix_oklab(a: Self, b: Self, wa: f32, wb: f32, alpha_multiplier: f32) -> Self {
        let aa = (a.a as f32 / 255.0) * wa;
        let ba = (b.a as f32 / 255.0) * wb;
        let out_alpha = aa + ba;
        if out_alpha <= 1e-6 {
            return Self::TRANSPARENT;
        }
        let (la, oa, ob_a) = a.to_oklab();
        let (lb, ob, ob_b) = b.to_oklab();
        let l = (la * aa + lb * ba) / out_alpha;
        let ca = (oa * aa + ob * ba) / out_alpha;
        let cb = (ob_a * aa + ob_b * ba) / out_alpha;
        Self::from_oklab(l, ca, cb, out_alpha * alpha_multiplier)
    }

    /// CSS Color 5 premultiplied `color-mix(in oklch, ...)` with hue interpolation mode.
    pub fn mix_oklch(
        a: Self,
        b: Self,
        wa: f32,
        wb: f32,
        alpha_multiplier: f32,
        hue_mode: HueInterpolation,
    ) -> Self {
        let aa = (a.a as f32 / 255.0) * wa;
        let ba = (b.a as f32 / 255.0) * wb;
        let out_alpha = aa + ba;
        if out_alpha <= 1e-6 {
            return Self::TRANSPARENT;
        }
        let (la, ca, mut ha) = a.to_oklch();
        let (lb, cb, mut hb) = b.to_oklch();
        let l = (la * aa + lb * ba) / out_alpha;
        let c = (ca * aa + cb * ba) / out_alpha;
        // Powerless hue handling for achromatic colors.
        let h = if ca < 1e-5 && cb < 1e-5 {
            0.0
        } else if ca < 1e-5 {
            hb
        } else if cb < 1e-5 {
            ha
        } else {
            let t = wb / (wa + wb).max(1e-6);
            let diff = hb - ha;
            match hue_mode {
                HueInterpolation::Shorter => {
                    if diff > 180.0 {
                        ha += 360.0;
                    } else if diff < -180.0 {
                        hb += 360.0;
                    }
                }
                HueInterpolation::Longer => {
                    if diff > 0.0 && diff < 180.0 {
                        ha += 360.0;
                    } else if diff > -180.0 && diff <= 0.0 {
                        hb += 360.0;
                    }
                }
                HueInterpolation::Increasing => {
                    if hb < ha {
                        hb += 360.0;
                    }
                }
                HueInterpolation::Decreasing => {
                    if ha < hb {
                        ha += 360.0;
                    }
                }
            }
            (ha + (hb - ha) * t).rem_euclid(360.0)
        };
        Self::from_oklch(l, c, h, out_alpha * alpha_multiplier)
    }

    /// CSS Color 5 premultiplied `color-mix(in srgb-linear, ...)`.
    pub fn mix_srgb_linear(a: Self, b: Self, wa: f32, wb: f32, alpha_multiplier: f32) -> Self {
        let aa = (a.a as f32 / 255.0) * wa;
        let ba = (b.a as f32 / 255.0) * wb;
        let out_alpha = aa + ba;
        if out_alpha <= 1e-6 {
            return Self::TRANSPARENT;
        }
        let r = (Self::srgb_to_linear(a.r as f32 / 255.0) * aa
            + Self::srgb_to_linear(b.r as f32 / 255.0) * ba)
            / out_alpha;
        let g = (Self::srgb_to_linear(a.g as f32 / 255.0) * aa
            + Self::srgb_to_linear(b.g as f32 / 255.0) * ba)
            / out_alpha;
        let bl = (Self::srgb_to_linear(a.b as f32 / 255.0) * aa
            + Self::srgb_to_linear(b.b as f32 / 255.0) * ba)
            / out_alpha;
        Self::rgba(
            (Self::linear_to_srgb(r) * 255.0).round() as u8,
            (Self::linear_to_srgb(g) * 255.0).round() as u8,
            (Self::linear_to_srgb(bl) * 255.0).round() as u8,
            ((out_alpha * alpha_multiplier).clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    }

    /// Smooth perceptual Oklab interpolation (`t` in `0.0..=1.0`, `0.0` = `a`, `1.0` = `b`).
    pub fn lerp_oklab(a: Self, b: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return a;
        }
        if t >= 1.0 {
            return b;
        }
        Self::mix_oklab(a, b, 1.0 - t, t, 1.0)
    }
}

/// Polar hue interpolation method for `oklch` `color-mix()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HueInterpolation {
    #[default]
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Length {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
    /// Linear `calc(percent% + px)` resolved against the containing block.
    Calc { percent: f32, px: f32 },
}

impl Length {
    /// Resolve this length against a containing-block `basis` in pixels.
    pub fn resolve(self, basis: f32) -> Option<f32> {
        match self {
            Self::Auto => None,
            Self::Px(n) => Some(n),
            Self::Percent(p) => Some(p * basis / 100.0),
            Self::Calc { percent, px } => Some(percent * basis / 100.0 + px),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    pub const fn all(v: f32) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    pub const fn xy(x: f32, y: f32) -> Self {
        Self {
            top: y,
            right: x,
            bottom: y,
            left: x,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    #[default]
    Flex,
    Block,
    Grid,
    Contents,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexDirection {
    #[default]
    Row,
    Column,
    RowReverse,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
    WrapReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignItems {
    #[default]
    Stretch,
    Start,
    Center,
    End,
    Baseline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JustifyContent {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    /// `stretch` (only meaningful for `align-content`).
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Position {
    #[default]
    Relative,
    Absolute,
    /// `position: fixed` — viewport-anchored top-layer overlay (unaffected by ancestor scroll/clip).
    Fixed,
    /// `position: sticky` — pinned within its nearest scroll container and containing block.
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Scroll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontWeight {
    #[default]
    Normal,
    Medium,
    SemiBold,
    Bold,
    /// Arbitrary numeric CSS weight (1..=1000).
    Numeric(u16),
}

impl FontWeight {
    pub const fn as_f32(self) -> f32 {
        match self {
            Self::Normal => 400.0,
            Self::Medium => 500.0,
            Self::SemiBold => 600.0,
            Self::Bold => 700.0,
            Self::Numeric(n) => n as f32,
        }
    }

    /// Map a numeric weight onto the canonical variants where possible.
    pub fn from_numeric(n: f32) -> Self {
        match n.round() as i32 {
            400 => Self::Normal,
            500 => Self::Medium,
            600 => Self::SemiBold,
            700 => Self::Bold,
            other => Self::Numeric(other.clamp(1, 1000) as u16),
        }
    }
}

/// `text-transform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextTransform {
    #[default]
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

impl TextTransform {
    /// Apply the transform to `text` (borrowing when it is a no-op).
    pub fn apply<'a>(self, text: &'a str) -> std::borrow::Cow<'a, str> {
        match self {
            Self::None => std::borrow::Cow::Borrowed(text),
            Self::Uppercase => std::borrow::Cow::Owned(text.to_uppercase()),
            Self::Lowercase => std::borrow::Cow::Owned(text.to_lowercase()),
            Self::Capitalize => {
                let mut out = String::with_capacity(text.len());
                let mut at_word_start = true;
                for ch in text.chars() {
                    if at_word_start && ch.is_alphabetic() {
                        out.extend(ch.to_uppercase());
                        at_word_start = false;
                    } else {
                        if ch.is_whitespace() {
                            at_word_start = true;
                        }
                        out.push(ch);
                    }
                }
                std::borrow::Cow::Owned(out)
            }
        }
    }
}

/// `text-align` (logical `start`/`end` map to left/right in LTR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
    Justify,
}

/// One gradient colour stop (`offset` in 0..=1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    pub offset: f32,
    pub color: Color,
}

/// CSS `linear-gradient()` / `radial-gradient()` background image.
#[derive(Debug, Clone, PartialEq)]
pub enum Gradient {
    /// `angle_deg` follows CSS: 0deg points up, 90deg points right, 180deg (default) points down.
    Linear {
        angle_deg: f32,
        stops: Vec<GradientStop>,
    },
    /// Circle/ellipse centred at `(cx, cy)` (fractions of the box), farthest-corner extent.
    Radial {
        cx: f32,
        cy: f32,
        stops: Vec<GradientStop>,
    },
}

impl Gradient {
    pub fn stops(&self) -> &[GradientStop] {
        match self {
            Self::Linear { stops, .. } | Self::Radial { stops, .. } => stops,
        }
    }
}

/// Outer or inset `box-shadow` layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

/// CSS easing curve for transitions and animations.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TimingFunction {
    Linear,
    #[default]
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    /// Custom cubic-bezier(x1, y1, x2, y2).
    CubicBezier(f32, f32, f32, f32),
}

impl TimingFunction {
    /// Evaluate the easing curve at normalized time `t` in `0.0..=1.0`.
    pub fn sample(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        let (x1, y1, x2, y2) = match self {
            Self::Linear => return t,
            Self::Ease => (0.25, 0.1, 0.25, 1.0),
            Self::EaseIn => (0.42, 0.0, 1.0, 1.0),
            Self::EaseOut => (0.0, 0.0, 0.58, 1.0),
            Self::EaseInOut => (0.42, 0.0, 0.58, 1.0),
            Self::CubicBezier(a, b, c, d) => (a.clamp(0.0, 1.0), b, c.clamp(0.0, 1.0), d),
        };
        // Solve Bezier X(u) = t for u via Newton-Raphson with bisection fallback.
        let sample_x = |u: f32| -> f32 {
            let inv = 1.0 - u;
            3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u
        };
        let sample_dx = |u: f32| -> f32 {
            let inv = 1.0 - u;
            3.0 * inv * inv * x1 + 6.0 * inv * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2)
        };
        let sample_y = |u: f32| -> f32 {
            let inv = 1.0 - u;
            3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
        };
        let mut u = t;
        let mut lo = 0.0_f32;
        let mut hi = 1.0_f32;
        for _ in 0..8 {
            let err = sample_x(u) - t;
            if err.abs() < 1e-5 {
                break;
            }
            if err < 0.0 {
                lo = u;
            } else {
                hi = u;
            }
            let dx = sample_dx(u);
            if dx.abs() > 1e-5 {
                let next = u - err / dx;
                u = if next > lo && next < hi { next } else { 0.5 * (lo + hi) };
            } else {
                u = 0.5 * (lo + hi);
            }
        }
        sample_y(u)
    }
}

/// Which visual properties a CSS `transition` interpolates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransitionProperty {
    #[default]
    All,
    None,
    Colors,
    Opacity,
    Background,
    Color,
    BorderColor,
    Transform,
    BoxShadow,
    BorderRadius,
}

/// CSS `transition` specification on a node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionSpec {
    pub property: TransitionProperty,
    pub duration_ms: f32,
    pub delay_ms: f32,
    pub timing: TimingFunction,
}

impl Default for TransitionSpec {
    fn default() -> Self {
        Self {
            property: TransitionProperty::All,
            duration_ms: 150.0,
            delay_ms: 0.0,
            timing: TimingFunction::EaseOut,
        }
    }
}

/// Built-in continuous or one-shot CSS animation presets (respects `prefers-reduced-motion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnimationKind {
    #[default]
    None,
    Pulse,
    Spin,
    Bounce,
    Ping,
    Shimmer,
    /// Author-defined `@keyframes` animation (resolved via `AnimationSpec::keyframes`).
    Custom,
}

/// CSS `animation-direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnimationDirection {
    #[default]
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

/// CSS `animation-fill-mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnimationFillMode {
    #[default]
    None,
    Forwards,
    Backwards,
    Both,
}

/// One resolved `@keyframes` stop (`offset` in `0.0..=1.0`).
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframeStop {
    pub offset: f32,
    pub opacity: Option<f32>,
    pub transform: Option<Transform>,
    pub background: Option<Color>,
    pub background_gradient: Option<Gradient>,
    pub text_color: Option<Color>,
    pub border_color: Option<Color>,
    pub border_radius: Option<f32>,
    pub box_shadows: Option<Vec<BoxShadow>>,
}

/// Resolved `@keyframes` animation table.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframes {
    pub name: Arc<str>,
    pub stops: Vec<KeyframeStop>,
}

/// CSS `animation` specification on a node.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationSpec {
    pub kind: AnimationKind,
    /// Custom `@keyframes` name when `kind == AnimationKind::Custom`.
    pub name: Option<Arc<str>>,
    /// Resolved custom `@keyframes` stops (populated during CSS cascade).
    pub keyframes: Option<Arc<Keyframes>>,
    pub duration_ms: f32,
    pub delay_ms: f32,
    pub timing: TimingFunction,
    pub infinite: bool,
    /// Finite iteration count (default `1.0` when `infinite == false`).
    pub iterations: f32,
    pub direction: AnimationDirection,
    pub fill_mode: AnimationFillMode,
    /// CSS `animation-play-state: paused`.
    pub paused: bool,
}

impl Default for AnimationSpec {
    fn default() -> Self {
        Self {
            kind: AnimationKind::None,
            name: None,
            keyframes: None,
            duration_ms: 1000.0,
            delay_ms: 0.0,
            timing: TimingFunction::EaseInOut,
            infinite: true,
            iterations: 1.0,
            direction: AnimationDirection::Normal,
            fill_mode: AnimationFillMode::None,
            paused: false,
        }
    }
}

/// Paint-only 2D transform (`translate`, `scale`, `rotate`), applied around the box centre.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub translate_x: Length,
    pub translate_y: Length,
    pub scale_x: f32,
    pub scale_y: f32,
    pub rotate_deg: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            translate_x: Length::Px(0.0),
            translate_y: Length::Px(0.0),
            scale_x: 1.0,
            scale_y: 1.0,
            rotate_deg: 0.0,
        }
    }
}

impl Transform {
    pub fn is_identity(&self) -> bool {
        *self == Self::default()
    }
}

/// CSS `clip-path` basic shape projected onto a Vello clip layer.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipPath {
    Inset {
        top: Length,
        right: Length,
        bottom: Length,
        left: Length,
        radius: f32,
    },
    Circle {
        radius: Option<Length>,
        cx: Length,
        cy: Length,
    },
    Ellipse {
        rx: Option<Length>,
        ry: Option<Length>,
        cx: Length,
        cy: Length,
    },
    Polygon(Vec<(Length, Length)>),
}

/// CSS `container-type` containment mode for `@container` queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContainerType {
    #[default]
    Normal,
    InlineSize,
    Size,
}

/// CSS grid container + item properties, mapped 1:1 onto Taffy grid types.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GridStyle {
    pub template_columns: Vec<taffy::GridTemplateComponent<String>>,
    pub template_rows: Vec<taffy::GridTemplateComponent<String>>,
    pub auto_columns: Vec<taffy::TrackSizingFunction>,
    pub auto_rows: Vec<taffy::TrackSizingFunction>,
    pub auto_flow: taffy::GridAutoFlow,
    pub template_areas: Vec<taffy::GridTemplateArea<String>>,
    pub column: Option<taffy::Line<taffy::GridPlacement<String>>>,
    pub row: Option<taffy::Line<taffy::GridPlacement<String>>>,
}

/// CSS `user-select` text selection policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum UserSelect {
    /// Default browser-like behavior: text is selectable except inside buttons/controls.
    #[default]
    Auto,
    /// Explicitly selectable even inside otherwise non-selectable ancestors.
    Text,
    /// Prevent pointer text selection.
    None,
    /// Clicking selects all text within the element as an atomic unit.
    All,
}

/// Typed Rust style for an `aeon-native` node.
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub display: Display,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub align_items: AlignItems,
    pub justify_content: JustifyContent,
    pub position: Position,
    pub inset_top: Length,
    pub inset_right: Length,
    pub inset_bottom: Length,
    pub inset_left: Length,
    pub width: Length,
    pub height: Length,
    pub min_width: Length,
    pub min_height: Length,
    pub max_width: Length,
    pub max_height: Length,
    pub padding: Edges,
    pub margin: Edges,
    pub gap_x: f32,
    pub gap_y: f32,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub background: Option<Color>,
    pub border_color: Option<Color>,
    pub border_width: f32,
    pub border_radius: f32,
    pub text_color: Option<Color>,
    pub font_size: f32,
    pub font_weight: FontWeight,
    pub line_height: f32,
    pub monospace: bool,
    pub opacity: f32,
    pub z_index: i32,

    // ---- Extended (CSS-capable) properties. Defaults are all "unset"/no-op. ----
    pub align_self: Option<AlignItems>,
    pub justify_self: Option<AlignItems>,
    pub justify_items: Option<AlignItems>,
    pub align_content: Option<JustifyContent>,
    pub flex_basis: Length,
    /// `order` (stable-sorted among siblings before layout).
    pub order: i32,
    /// `margin: auto` per side (top, right, bottom, left).
    pub margin_auto: [bool; 4],
    /// Margins given in percent per side (top, right, bottom, left); override `margin`.
    pub margin_pct: [Option<f32>; 4],
    /// Padding given in percent per side (top, right, bottom, left); override `padding`.
    pub padding_pct: [Option<f32>; 4],
    /// `box-sizing: content-box` (default is border-box, matching Aeon's reset).
    pub content_box: bool,
    pub aspect_ratio: Option<f32>,
    /// Per-side border widths; overrides `border_width` when set.
    pub border_widths: Option<Edges>,
    /// Per-side border colours (top, right, bottom, left); overrides `border_color` when set.
    pub border_colors: Option<[Option<Color>; 4]>,
    /// CSS `outline-width` in px (painted outside the border box without affecting layout).
    pub outline_width: f32,
    /// CSS `outline-color`.
    pub outline_color: Option<Color>,
    /// CSS `outline-offset` in px.
    pub outline_offset: f32,
    /// Per-corner radii (top-left, top-right, bottom-right, bottom-left); overrides `border_radius`.
    pub corner_radii: Option<[Length; 4]>,
    pub background_gradient: Option<Gradient>,
    pub box_shadows: Vec<BoxShadow>,
    /// Frosted-glass backdrop blur radius in px (`backdrop-filter: blur(...)`).
    pub backdrop_blur: f32,
    /// Optional `backdrop-filter: saturate(...)` multiplier.
    pub backdrop_saturate: Option<f32>,
    /// Smooth visual property transition specification (respects `prefers-reduced-motion`).
    pub transition: Option<TransitionSpec>,
    /// Built-in continuous animation specification (respects `prefers-reduced-motion`).
    pub animation: Option<AnimationSpec>,
    pub visibility_hidden: bool,
    pub pointer_events_none: bool,
    pub user_select: UserSelect,
    pub cursor: Option<Arc<str>>,
    pub object_fit: Option<crate::media::ImageFit>,
    pub transform: Option<Transform>,
    /// CSS `font-family` list source (e.g. `"Inter", system-ui, sans-serif`).
    pub font_family: Option<Arc<str>>,
    pub italic: bool,
    /// OpenType all-small-caps (requires font support).
    pub all_small_caps: bool,
    /// OpenType tabular figures (`font-variant-numeric: tabular-nums` -> `tnum`).
    pub tabular_nums: bool,
    pub letter_spacing: f32,
    pub text_transform: TextTransform,
    pub text_align: TextAlign,
    pub text_underline: bool,
    pub text_strikethrough: bool,
    pub white_space_nowrap: bool,
    /// Break overflowing words (`overflow-wrap: anywhere` — affects min-content).
    pub overflow_wrap_anywhere: bool,
    /// Break overflowing words on definite lines only (`overflow-wrap: break-word`).
    pub overflow_wrap_break_word: bool,
    pub word_break_all: bool,
    /// Draw an ellipsis for clipped single-line text.
    pub text_overflow_ellipsis: bool,
    /// Optional Aeon constrained text overflow mode (`Truncate | Carousel`).
    pub text_overflow_mode: Option<aeon_core::TextOverflowMode>,
    /// `width: max-content` intrinsic sizing hint (prevents block containers from clamping width).
    pub width_max_content: bool,
    /// Absolute line height in px; overrides the `line_height` multiplier when set.
    pub line_height_px: Option<f32>,
    pub container_type: ContainerType,
    pub container_name: Option<Arc<str>>,
    /// Optional CSS `clip-path` shape.
    pub clip_path: Option<ClipPath>,
    /// `scrollbar-width: none` suppresses painted native scrollbars.
    pub scrollbar_hidden: bool,
    pub grid: Option<Box<GridStyle>>,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            align_items: AlignItems::Stretch,
            justify_content: JustifyContent::Start,
            position: Position::Relative,
            inset_top: Length::Auto,
            inset_right: Length::Auto,
            inset_bottom: Length::Auto,
            inset_left: Length::Auto,
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Auto,
            min_height: Length::Auto,
            max_width: Length::Auto,
            max_height: Length::Auto,
            padding: Edges::ZERO,
            margin: Edges::ZERO,
            gap_x: 0.0,
            gap_y: 0.0,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            background: None,
            border_color: None,
            border_width: 0.0,
            border_radius: 0.0,
            text_color: None,
            font_size: 14.0,
            font_weight: FontWeight::Normal,
            line_height: 1.35,
            monospace: false,
            opacity: 1.0,
            z_index: 0,
            align_self: None,
            justify_self: None,
            justify_items: None,
            align_content: None,
            flex_basis: Length::Auto,
            order: 0,
            margin_auto: [false; 4],
            margin_pct: [None; 4],
            padding_pct: [None; 4],
            content_box: false,
            aspect_ratio: None,
            border_widths: None,
            border_colors: None,
            outline_width: 0.0,
            outline_color: None,
            outline_offset: 0.0,
            corner_radii: None,
            background_gradient: None,
            box_shadows: Vec::new(),
            backdrop_blur: 0.0,
            backdrop_saturate: None,
            transition: None,
            animation: None,
            visibility_hidden: false,
            pointer_events_none: false,
            user_select: UserSelect::Auto,
            cursor: None,
            object_fit: None,
            transform: None,
            font_family: None,
            italic: false,
            all_small_caps: false,
            tabular_nums: false,
            letter_spacing: 0.0,
            text_transform: TextTransform::None,
            text_align: TextAlign::Start,
            text_underline: false,
            text_strikethrough: false,
            white_space_nowrap: false,
            overflow_wrap_anywhere: false,
            overflow_wrap_break_word: false,
            word_break_all: false,
            text_overflow_ellipsis: false,
            text_overflow_mode: None,
            width_max_content: false,
            line_height_px: None,
            container_type: ContainerType::Normal,
            container_name: None,
            clip_path: None,
            scrollbar_hidden: false,
            grid: None,
        }
    }
}

/// Copy every field of `$src` that differs from `$def` into `$dst`.
macro_rules! merge_fields {
    ($dst:ident, $src:ident, $def:ident; $($f:ident),* $(,)?) => {
        $( if $src.$f != $def.$f { $dst.$f = $src.$f.clone(); } )*
    };
}

impl Style {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn row(mut self) -> Self {
        self.display = Display::Flex;
        self.flex_direction = FlexDirection::Row;
        self
    }
    pub fn col(mut self) -> Self {
        self.display = Display::Flex;
        self.flex_direction = FlexDirection::Column;
        self
    }
    pub fn hidden(mut self) -> Self {
        self.display = Display::None;
        self
    }
    pub fn grow(mut self, g: f32) -> Self {
        self.flex_grow = g;
        self
    }
    pub fn shrink(mut self, s: f32) -> Self {
        self.flex_shrink = s;
        self
    }
    pub fn wrap(mut self) -> Self {
        self.flex_wrap = FlexWrap::Wrap;
        self
    }
    pub fn items(mut self, a: AlignItems) -> Self {
        self.align_items = a;
        self
    }
    pub fn justify(mut self, j: JustifyContent) -> Self {
        self.justify_content = j;
        self
    }
    pub fn gap(mut self, px: f32) -> Self {
        self.gap_x = px;
        self.gap_y = px;
        self
    }
    pub fn p(mut self, px: f32) -> Self {
        self.padding = Edges::all(px);
        self
    }
    pub fn pxy(mut self, x: f32, y: f32) -> Self {
        self.padding = Edges::xy(x, y);
        self
    }
    pub fn m(mut self, px: f32) -> Self {
        self.margin = Edges::all(px);
        self
    }
    pub fn w(mut self, px: f32) -> Self {
        self.width = Length::Px(px);
        self
    }
    pub fn w_pct(mut self, pct: f32) -> Self {
        self.width = Length::Percent(pct);
        self
    }
    pub fn h(mut self, px: f32) -> Self {
        self.height = Length::Px(px);
        self
    }
    pub fn h_pct(mut self, pct: f32) -> Self {
        self.height = Length::Percent(pct);
        self
    }
    pub fn min_w(mut self, px: f32) -> Self {
        self.min_width = Length::Px(px);
        self
    }
    pub fn min_h(mut self, px: f32) -> Self {
        self.min_height = Length::Px(px);
        self
    }
    pub fn bg(mut self, c: Color) -> Self {
        self.background = Some(c);
        self
    }
    pub fn border(mut self, w: f32, c: Color) -> Self {
        self.border_width = w;
        self.border_color = Some(c);
        self
    }
    pub fn rounded(mut self, r: f32) -> Self {
        self.border_radius = r;
        self
    }
    pub fn color(mut self, c: Color) -> Self {
        self.text_color = Some(c);
        self
    }
    pub fn font_size(mut self, px: f32) -> Self {
        self.font_size = px;
        self
    }
    pub fn weight(mut self, w: FontWeight) -> Self {
        self.font_weight = w;
        self
    }
    pub fn mono(mut self) -> Self {
        self.monospace = true;
        self
    }
    pub fn scroll_y(mut self) -> Self {
        self.overflow_y = Overflow::Scroll;
        self
    }
    pub fn clip(mut self) -> Self {
        self.overflow_x = Overflow::Hidden;
        self.overflow_y = Overflow::Hidden;
        self
    }
    pub fn absolute(mut self) -> Self {
        self.position = Position::Absolute;
        self
    }
    pub fn opacity(mut self, o: f32) -> Self {
        self.opacity = o.clamp(0.0, 1.0);
        self
    }
    pub fn z(mut self, z: i32) -> Self {
        self.z_index = z;
        self
    }
    pub fn gradient(mut self, g: Gradient) -> Self {
        self.background_gradient = Some(g);
        self
    }
    pub fn shadow(mut self, s: BoxShadow) -> Self {
        self.box_shadows.push(s);
        self
    }
    pub fn backdrop_blur(mut self, px: f32) -> Self {
        self.backdrop_blur = px.max(0.0);
        self
    }
    pub fn transition(mut self, spec: TransitionSpec) -> Self {
        self.transition = Some(spec);
        self
    }
    pub fn animation(mut self, spec: AnimationSpec) -> Self {
        self.animation = Some(spec);
        self
    }
    pub fn text_overflow_mode(mut self, mode: aeon_core::TextOverflowMode) -> Self {
        self.text_overflow_mode = Some(mode);
        self.white_space_nowrap = true;
        self.text_overflow_ellipsis = mode == aeon_core::TextOverflowMode::Truncate;
        self
    }
    pub fn text_overflow_carousel(self) -> Self {
        self.text_overflow_mode(aeon_core::TextOverflowMode::Carousel)
    }
    pub fn text_overflow_truncate(self) -> Self {
        self.text_overflow_mode(aeon_core::TextOverflowMode::Truncate)
    }
    pub fn user_select(mut self, user_select: UserSelect) -> Self {
        self.user_select = user_select;
        self
    }

    /// Merge a typed override: every field of `other` that differs from [`Style::default`]
    /// replaces the corresponding field of `self` (fields left at their default are kept).
    pub fn merge_from(&mut self, other: &Style) {
        let def = Style::default();
        merge_fields!(self, other, def;
            display, flex_direction, flex_wrap, flex_grow, flex_shrink, align_items,
            justify_content, position, inset_top, inset_right, inset_bottom, inset_left, width,
            height, min_width, min_height, max_width, max_height, padding, margin, gap_x, gap_y,
            overflow_x, overflow_y, background, border_color, border_width, border_radius,
            text_color, font_size, font_weight, line_height, monospace, opacity, z_index,
            align_self, justify_self, justify_items, align_content, flex_basis, order,
            margin_auto, margin_pct, padding_pct, content_box, aspect_ratio, border_widths,
            border_colors, outline_width, outline_color, outline_offset, corner_radii, background_gradient, box_shadows, backdrop_blur,
            backdrop_saturate, transition, animation, visibility_hidden,
            pointer_events_none, user_select, cursor, object_fit, transform, font_family, italic, all_small_caps, tabular_nums,
            letter_spacing, text_transform, text_align, text_underline, text_strikethrough, white_space_nowrap,
            overflow_wrap_anywhere, overflow_wrap_break_word, word_break_all, text_overflow_ellipsis, text_overflow_mode, width_max_content, line_height_px, container_type, container_name, clip_path, scrollbar_hidden, grid,
        );
    }

    /// Effective per-side border widths (top, right, bottom, left).
    pub fn border_edges(&self) -> Edges {
        self.border_widths.unwrap_or(Edges::all(self.border_width))
    }

    /// Effective line height in px.
    pub fn line_height_px_value(&self) -> f32 {
        self.line_height_px
            .unwrap_or(self.line_height * self.font_size)
    }

    /// Apply an inline `style: "..."` declaration block through the full CSS value parser
    /// (no `var()` context, viewport-relative units resolved against a 1280x800 window).
    pub fn apply_inline(&mut self, raw: &str) {
        crate::css::apply_inline_standalone(self, raw);
    }
}

/// Semantic design tokens for a theme + mode pair (projected from [`aeon_core::ResolvedTokens`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeTokens {
    pub resolved: aeon_core::ResolvedTokens,
    pub bg: Color,
    pub surface: Color,
    pub surface_sunken: Color,
    pub surface_raised: Color,
    pub surface_overlay: Color,
    pub surface_subtle: Color,
    pub border: Color,
    pub border_subtle: Color,
    pub border_strong: Color,
    pub text: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_fg: Color,
    pub success: Color,
    pub warning: Color,
    pub info: Color,
    pub danger: Color,
    pub on_success: Color,
    pub on_warning: Color,
    pub on_info: Color,
    pub on_danger: Color,
    pub focus_ring: Color,
    pub backdrop: Color,
    pub elevation_1: BoxShadow,
    pub elevation_2: BoxShadow,
    pub elevation_3: BoxShadow,
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub font_size_sm: f32,
    pub font_size_md: f32,
    pub font_size_lg: f32,
}

/// Dioxus `AttributeValue::Any` wrapper so components can pass typed [`Style`] directly
/// without stringifying to CSS (`dioxus_core::AnyValue` is blanket-implemented for `PartialEq + 'static`).
#[derive(Debug, Clone, PartialEq)]
pub struct StyleAttr(pub Style);

#[cfg(feature = "dioxus")]
impl StyleAttr {
    pub fn into_attr_value(self) -> dioxus_core::AttributeValue {
        dioxus_core::AttributeValue::any_value(self)
    }
}
