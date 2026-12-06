// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Exact 1:1 HandCash stylesheet & Omarchy theme token parity with
//! `src/main.tsx`, `src/styles/handcash.css`, `src/styles/layout-compact.css`,
//! `src/wallet/handcashTheme.ts`, and `src/wallet/omarchyTheme.ts`.

use aeon_ui::{
    aeon_css_layers, install_native_popups, AeonMode, AeonStyleLayers, AeonTheme, AEON_TOKENS,
};
use dioxus::prelude::*;
use handcash_shell::omarchy_theme;
use std::sync::LazyLock;

/// Modular Aeon UI P1 stylesheet layers used by HandCash Desktop
/// (enables `motion` for dialog/toast/panel entrances; excludes unused `navigation` and `three`).
pub const HANDCASH_AEON_LAYERS: AeonStyleLayers = AeonStyleLayers {
    tokens: false,
    chrome: true,
    motion: true,
    layout: true,
    controls: true,
    navigation: false,
    overlays: true,
    feedback: true,
    data: true,
    conversation: true,
    three: false,
    brochure: false,
};

/// Extract base `:root`, derived `[data-aeon-theme]`, mode semantics, and HandCash palettes
/// from `aeon_ui::styles::TOKENS` without parsing the 11 unused sibling theme palettes.
fn handcash_tokens_css() -> &'static str {
    aeon_ui::styles::TOKENS
        .split("/* ---- Signal ---- */")
        .next()
        .unwrap_or(aeon_ui::styles::TOKENS)
}

/// Strip CSS block comments and per-line indentation/blank lines without altering selectors or values.
fn compact_css_lines(css: &str) -> String {
    let mut stripped = String::with_capacity(css.len());
    let bytes = css.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let start = i;
            while i < bytes.len() && !(i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*') {
                i += 1;
            }
            stripped.push_str(&css[start..i]);
        }
    }
    let mut out = String::with_capacity(stripped.len());
    for line in stripped.lines() {
        let t = line.trim();
        if !t.is_empty() {
            out.push_str(t);
            out.push('\n');
        }
    }
    out
}

/// Pre-composed modular Aeon UI CSS (`tokens` scoped to HandCash + `chrome`, `layout`,
/// `controls`, `overlays`, `feedback`, `data`, and `conversation`).
pub static HANDCASH_AEON_CSS: LazyLock<String> = LazyLock::new(|| {
    let mut css = String::with_capacity(32 * 1024);
    css.push_str(handcash_tokens_css());
    css.push('\n');
    css.push_str(&aeon_css_layers(HANDCASH_AEON_LAYERS));
    compact_css_lines(&css)
});

static DARK_THEME_OVERRIDE_CSS: LazyLock<String> =
    LazyLock::new(|| compact_css_lines(&build_theme_override_css(&ResolvedTheme::dark_handcash())));
static LIGHT_THEME_OVERRIDE_CSS: LazyLock<String> =
    LazyLock::new(|| compact_css_lines(&build_theme_override_css(&ResolvedTheme::light_handcash())));

/// Return pre-built theme override CSS without per-render formatting for standard dark/light themes.
pub fn cached_theme_override_css(t: &ResolvedTheme) -> std::borrow::Cow<'static, str> {
    if *t == ResolvedTheme::dark_handcash() {
        std::borrow::Cow::Borrowed(DARK_THEME_OVERRIDE_CSS.as_str())
    } else if *t == ResolvedTheme::light_handcash() {
        std::borrow::Cow::Borrowed(LIGHT_THEME_OVERRIDE_CSS.as_str())
    } else {
        std::borrow::Cow::Owned(compact_css_lines(&build_theme_override_css(t)))
    }
}

/// HandCash root theme provider backed by Aeon UI P1 modular CSS layers (`HANDCASH_AEON_LAYERS`).
#[component]
pub fn HandCashThemeProvider(mode: AeonMode, children: Element) -> Element {
    use_effect(install_native_popups);
    let aeon_css: &str = &HANDCASH_AEON_CSS;
    rsx! {
        style { "{aeon_css}" }
        div {
            "data-aeon-theme": AeonTheme::Handcash.as_str(),
            "data-aeon-mode": mode.as_str(),
            {children}
        }
    }
}

/// Desktop shell fill-height & titlebar drag chrome (tokens, chrome, layout, and component layers
/// are provided via `aeon-ui 0.5.0` `HANDCASH_AEON_LAYERS`).
pub const AEON_ELECTRON_CSS: &str =
    include_str!("../assets/styles/electron.css");

/// The real HandCash Desktop stylesheets — single-sourced from `src/styles/` and rendered natively by aeon-native.
pub const HANDCASH_CSS: &str = include_str!("../../../../src/styles/handcash.css");
pub const LAYOUT_COMPACT_CSS: &str = include_str!("../../../../src/styles/layout-compact.css");

/// Bundled Syncopate Bold (Apache-2.0) — the exact display typeface loaded in `index.html`
/// for `.brand-name` (`--hc-display`).
#[cfg(feature = "aeon")]
const SYNCOPATE_BOLD_TTF: &[u8] = include_bytes!("../assets/fonts/Syncopate-Bold.ttf");

/// Register bundled HandCash display fonts with `aeon-native` so Parley resolves `'Syncopate'`
/// identically in live `handcash-aeon`, headless `handcash-rsi`, and unit tests.
pub fn register_bundled_fonts() {
    #[cfg(feature = "aeon")]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            aeon_native::register_font_bytes(SYNCOPATE_BOLD_TTF);
        });
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppearancePreference {
    #[default]
    System,
    Dark,
    Light,
}

impl AppearancePreference {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub mode: AeonMode,
    pub omarchy_name: Option<String>,
    pub bg: String,
    pub surface: String,
    pub surface_raised: String,
    pub border: String,
    pub text: String,
    pub muted: String,
    pub accent: String,
    pub accent_dim: String,
    pub danger: String,
    pub green: String,
    pub selection: String,
}

impl Default for ResolvedTheme {
    /// Classic HandCash OLED dark sheet (`HANDCASH_DARK_PALETTE`).
    fn default() -> Self {
        Self::dark_handcash()
    }
}

impl ResolvedTheme {
    pub fn dark_handcash() -> Self {
        Self {
            mode: AeonMode::Dark,
            omarchy_name: None,
            bg: "#000000".into(),
            surface: "#000000".into(),
            surface_raised: "#0c0c0c".into(),
            border: "#262626".into(),
            text: "#f4f4f5".into(),
            muted: "#a1a1aa".into(),
            accent: "#57ff97".into(),
            accent_dim: "rgba(87, 255, 151, 0.14)".into(),
            danger: "#f87171".into(),
            green: "#57ff97".into(),
            selection: "#171717".into(),
        }
    }

    pub fn light_handcash() -> Self {
        Self {
            mode: AeonMode::Light,
            omarchy_name: None,
            bg: "#fafbfa".into(),
            surface: "#ffffff".into(),
            surface_raised: "#f3f5f3".into(),
            border: "#e4e8e4".into(),
            text: "#141814".into(),
            muted: "#4a524c".into(),
            accent: "#0a3d22".into(),
            accent_dim: "rgba(10, 61, 34, 0.14)".into(),
            danger: "#dc2626".into(),
            green: "#0a3d22".into(),
            selection: "#eef1ef".into(),
        }
    }

    pub fn with_preference(&self, pref: AppearancePreference) -> Self {
        match pref {
            AppearancePreference::System => self.clone(),
            AppearancePreference::Dark => Self::dark_handcash(),
            AppearancePreference::Light => Self::light_handcash(),
        }
    }
}

pub fn read_resolved_theme() -> ResolvedTheme {
    let snap = omarchy_theme::read_omarchy_theme();
    let is_light = snap
        .get("colors")
        .and_then(|c| c.get("mode"))
        .and_then(|v| v.as_str())
        == Some("light");
    if is_light {
        ResolvedTheme::light_handcash()
    } else {
        ResolvedTheme::dark_handcash()
    }
}

fn hex_to_hsl_channels(hex: &str) -> String {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return "0 0% 0%".into();
    }
    let r = u8::from_str_radix(&clean[0..2], 16).unwrap_or(0) as f64 / 255.0;
    let g = u8::from_str_radix(&clean[2..4], 16).unwrap_or(0) as f64 / 255.0;
    let b = u8::from_str_radix(&clean[4..6], 16).unwrap_or(0) as f64 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    let (h, s) = if d.abs() < 1e-6 {
        (0.0, 0.0)
    } else {
        let s = d / (1.0 - (2.0 * l - 1.0).abs());
        let mut h = if (max - r).abs() < 1e-6 {
            ((g - b) / d) % 6.0
        } else if (max - g).abs() < 1e-6 {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        h *= 60.0;
        if h < 0.0 {
            h += 360.0;
        }
        (h, s)
    };
    format!("{:.0} {:.1}% {:.1}%", h, s * 100.0, l * 100.0)
}

/// `"r, g, b"` channels for `rgba()`; falls back to HandCash green when `hex` is not `#rrggbb`.
fn hex_to_rgb_channels(hex: &str) -> String {
    let clean = hex.trim().trim_start_matches('#');
    let parse = |i: usize| u8::from_str_radix(clean.get(i..i + 2)?, 16).ok();
    match (clean.len(), parse(0), parse(2), parse(4)) {
        (6 | 8, Some(r), Some(g), Some(b)) => format!("{r}, {g}, {b}"),
        _ => "87, 255, 151".into(),
    }
}

/// Embossed outer shell, stage, and titlebar sheen matching `src/styles/handcash.css`
/// (`.app-shell[data-aeon-scope='app']`, `.app-shell > .stage`, `.app-shell > .titlebar.aeon-titlebar`).
/// Uses aeon-native 0.2.1 multi-stop gradients and painted inset box-shadows.
fn shell_gradient_css(t: &ResolvedTheme) -> String {
    let _ = hex_to_rgb_channels;
    let (sheen, shadow) = if t.mode == AeonMode::Light {
        (
            "linear-gradient(180deg, rgba(255, 255, 255, 0.55) 0%, rgba(255, 255, 255, 0.0) 45%, rgba(20, 24, 20, 0.04) 100%)",
            "inset 0 1px 1px rgba(255, 255, 255, 0.72), 0 1px 2px 0 rgba(20, 24, 20, 0.08)",
        )
    } else {
        (
            "linear-gradient(180deg, rgba(255, 255, 255, 0.09) 0%, rgba(255, 255, 255, 0.0) 45%, rgba(0, 0, 0, 0.12) 100%)",
            "inset 0 1px 1px rgba(255, 255, 255, 0.26), 0 1px 2px 0 rgba(0, 0, 0, 0.28)",
        )
    };
    format!(
        r#"
.app-shell[data-aeon-scope="appShell"],
.app-shell[data-aeon-scope="appShell"] > .stage,
.app-shell[data-aeon-scope="app"],
.app-shell[data-aeon-scope="app"] > .stage {{
  background-color: var(--hc-bg);
  background-image: {sheen};
  box-shadow: {shadow};
}}
.app-shell[data-aeon-scope="appShell"] > .titlebar.aeon-titlebar,
.app-shell[data-aeon-scope="app"] > .titlebar.aeon-titlebar {{
  background-color: var(--hc-bg);
  background-image: {sheen};
  border-bottom-color: hsl(var(--border));
  box-shadow: {shadow};
}}
.wallet-nav-actions-pill {{
  background-color: var(--hc-bg);
  background-image: {sheen};
  box-shadow: {shadow};
}}
"#
    )
}

/// Generates `:root` + `[data-aeon-theme]` token overrides matching `applyBrandPalette`
/// plus `markOmarchyTheme` and `html[data-aeon-mode='light']` so `HANDCASH_CSS` renders 1:1
/// identically to the TS/React app inside aeon-native.
pub fn build_theme_override_css(t: &ResolvedTheme) -> String {
    let bg_hsl = hex_to_hsl_channels(&t.bg);
    let fg_hsl = hex_to_hsl_channels(&t.text);
    let card_hsl = hex_to_hsl_channels(&t.surface);
    let raised_hsl = hex_to_hsl_channels(&t.surface_raised);
    let border_hsl = hex_to_hsl_channels(&t.border);
    let muted_hsl = hex_to_hsl_channels(&t.muted);
    let sel_hsl = hex_to_hsl_channels(&t.selection);
    let green_hsl = hex_to_hsl_channels(&t.green);
    let danger_hsl = hex_to_hsl_channels(&t.danger);

    let dark_extra = format!(
        r#"
  color-scheme: dark;
  --hc-field: #080808;
  --hc-deep: {bg};
  --hc-glow: {bg};
  --hc-nav-select: #1a1a1a;
  --hc-nav-unselected: #000000;
  --hc-nav-chrome: #1a1a1a;
  --wallet-nav-select: #0b0b0d;
  --wallet-nav-unselected: #000000;
  --hc-nav-selected-ink: #fafafa;
  --hc-select-3d-bg: #0b0b0d;
  --hc-select-3d: linear-gradient(180deg, #27272b 0%, #151518 47%, #060607 53%, #0e0e11 100%);
  --hc-select-3d-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.14), 0 1px 2px rgba(0, 0, 0, 0.78);
  --hc-select-3d-top: #3f3f46;
  --hc-select-3d-bottom: #000000;
  --hc-unselected-plate: #000000;
  --hc-unselected-plate-hover: color-mix(in oklab, var(--hc-text) 7%, var(--hc-unselected-plate));
  --hc-unselected-ink: #8c8c96;
  --wallet-nav-pill-radius: calc(var(--radius, 0.5rem) * 1.75);
  --hc-sunken-soft: color-mix(in oklab, var(--hc-text) 3%, var(--hc-surface));
  --hc-sunken: color-mix(in oklab, var(--hc-text) 5%, var(--hc-surface));
  --hc-sunken-strong: color-mix(in oklab, var(--hc-text) 8%, var(--hc-surface));
  --hc-hover: color-mix(in oklab, var(--hc-text) 6%, transparent);
  --hc-accent-ink: #060a08;
  --hc-positive: #3ecf8e;
  --hc-info: #b7d4ff;
  --hc-gold: #ffd983;
  --hc-gold-soft: #ffe3a0;
  --hc-claimed: #e0b35a;
  --coin-bsv: #eab300;
  --coin-ltc: #3660a3;
  --coin-bch: #0ac18e;
  --coin-btc: #f7931a;
  --coin-doge: #c2a633;
  --coin-arc-usd: #2775ca;
"#,
        bg = t.bg,
    );

    let (primary_hsl, primary_fg_hsl, accent_deep, mode_extra) = if t.mode == AeonMode::Light {
        (
            fg_hsl.clone(),
            "0 0% 100%".to_string(),
            "#0a3d22",
            r#"
  color-scheme: light;
  --hc-brand: 148 72% 14%;
  --hc-glow: radial-gradient(ellipse 70% 50% at 50% -20%, rgba(10, 61, 34, 0.08), transparent 55%), radial-gradient(ellipse 40% 30% at 90% 100%, rgba(10, 61, 34, 0.04), transparent 50%), #fafbfa;
  --hc-nav-select: #e8ece9;
  --hc-nav-unselected: #ffffff;
  --hc-nav-chrome: #e8ece9;
  --wallet-nav-select: #e8ece9;
  --wallet-nav-unselected: #ffffff;
  --hc-nav-selected-ink: #141814;
  --hc-select-3d-bg: #e6eae7;
  --hc-select-3d: linear-gradient(180deg, #f2f5f3 0%, #e9edea 47%, #dfe4e0 53%, #e6eae7 100%);
  --hc-select-3d-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.75), 0 1px 2px rgba(20, 24, 20, 0.12);
  --hc-select-3d-top: #ffffff;
  --hc-select-3d-bottom: #cfd6d1;
  --hc-unselected-plate: #ffffff;
  --hc-unselected-plate-hover: color-mix(in oklab, var(--hc-text) 4%, var(--hc-unselected-plate));
  --hc-unselected-ink: #4a524c;
  --wallet-nav-pill-radius: calc(var(--radius, 0.5rem) * 1.75);
  --hc-cta: #38cb7b;
  --hc-cta-ink: #0a120e;
  --hc-sunken-soft: color-mix(in oklab, var(--hc-text) 2.5%, transparent);
  --hc-sunken: color-mix(in oklab, var(--hc-text) 4%, transparent);
  --hc-sunken-strong: color-mix(in oklab, var(--hc-text) 6.5%, transparent);
  --hc-field: #ffffff;
  --hc-hover: color-mix(in oklab, var(--hc-text) 5%, transparent);
  --hc-deep: #ffffff;
  --hc-accent-deep: #0a3d22;
  --hc-accent: var(--hc-accent-deep);
  --hc-accent-2: var(--hc-accent-deep);
  --hc-accent-dim: color-mix(in oklab, var(--hc-accent-deep) 14%, transparent);
  --hc-accent-ink: #ffffff;
  --hc-success: var(--hc-accent-deep);
  --hc-positive: var(--hc-accent-deep);
  --hc-warn: #9a6700;
  --hc-error: #b91c1c;
  --hc-down: #dc2626;
  --hc-fail: #b91c1c;
  --hc-info: #1d4ed8;
  --hc-gold: #9a6700;
  --hc-gold-soft: #8a5b0a;
  --hc-claimed: #9a6700;
  --hc-shadow: 0 16px 36px -14px rgba(20, 24, 20, 0.1);
  --coin-bsv: #af8600;
  --coin-ltc: #345d9d;
  --coin-bch: #089f75;
  --coin-btc: #cf7507;
  --coin-doge: #a28a2b;
  --coin-arc-usd: #2775ca;
"#
            .to_string(),
        )
    } else {
        (
            hex_to_hsl_channels(&t.accent),
            "0 0% 8%".to_string(),
            "#57ff97",
            dark_extra,
        )
    };

    let shell_gradients = shell_gradient_css(t);
    let shell_reservation = crate::shell::build_shell_reservation_css(cfg!(target_os = "macos"));
    let z_modal = AEON_TOKENS.z_index.modal;
    let compact_bp = crate::shell::HANDCASH_COMPACT_BREAKPOINT_PX as u32;
    let wide_bp = compact_bp + 1;

    format!(
        r#"
:root, [data-aeon-theme] {{
  --background: {bg_hsl};
  --foreground: {fg_hsl};
  --card: {card_hsl};
  --card-foreground: {fg_hsl};
  --popover: {raised_hsl};
  --popover-foreground: {fg_hsl};
  --primary: {primary_hsl};
  --primary-foreground: {primary_fg_hsl};
  --secondary: {raised_hsl};
  --secondary-foreground: {fg_hsl};
  --muted: {sel_hsl};
  --muted-foreground: {muted_hsl};
  --accent: {sel_hsl};
  --accent-foreground: {fg_hsl};
  --destructive: {danger_hsl};
  --border: {border_hsl};
  --input: {border_hsl};
  --ring: {primary_hsl};
  --hc-brand: {green_hsl};
  --hc-success: hsl(var(--hc-brand));
  --hc-accent-deep: {accent_deep};
  --hc-bg: {bg};
  --hc-bg-elevated: {surface_raised};
  --hc-surface: {surface};
  --hc-surface-2: {surface_raised};
  --hc-surface-raised: {surface_raised};
  --hc-border: {border};
  --hc-text: {text};
  --hc-muted: {muted};
  --hc-accent: {accent};
  --hc-accent-2: {accent};
  --hc-accent-dim: {accent_dim};
  --hc-danger: {danger};
  --colors-aeon-bg: {bg};
  --colors-aeon-surface: {surface};
  --colors-aeon-surface-raised: {surface_raised};
  --colors-aeon-border: {border};
  --colors-aeon-text: {text};
  --colors-aeon-muted: {muted};
  --colors-aeon-accent: {accent};
  --colors-aeon-accent-dim: {accent_dim};
  --colors-aeon-danger: {danger};
  --aeon-bg: {bg};
  --aeon-surface: {surface};
  --aeon-surface-raised: {surface_raised};
  --aeon-border: {border};
  --aeon-text: {text};
  --aeon-muted: {muted};
  --aeon-accent: {accent};
  --aeon-accent-dim: {accent_dim};
  --aeon-danger: {danger};
  --aeon-font: 'Archivo', ui-sans-serif, system-ui, sans-serif;
  --aeon-font-display: 'Syncopate', 'Archivo', ui-sans-serif, sans-serif;
{mode_extra}
}}
html, body {{
  margin: 0;
  padding: 0;
  width: 100%;
  height: 100%;
  background: var(--hc-glow, var(--hc-bg));
  color: var(--hc-text);
  font-family: var(--hc-font);
  overflow: hidden;
}}
[data-aeon-theme] {{
  width: 100%;
  height: 100vh;
  min-height: 100%;
  background: var(--hc-glow, var(--hc-bg));
  color: var(--hc-text);
  overflow: hidden;
}}
.hc-root[data-hc] {{
  width: 100%;
  height: 100%;
  max-height: 100vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}}
/* True panel surfaces matching TS handcash.css (solid surface card + 2px border, no fake tint gradients) */
.panel {{
  background-color: var(--hc-surface);
  background-image: none;
  border: var(--hc-border-w, 2px) solid var(--hc-border);
  border-radius: var(--hc-radius);
}}
.panel.wallet-hero {{
  background-color: var(--hc-bg);
  background-image: none;
}}
/* Per-chain balance tint matching TS handcash.css */
.balance-primary[data-chain="bsv"] {{ --coin-color: var(--hc-accent-deep); }}
.balance-primary[data-chain="btc"] {{ --coin-color: var(--coin-btc); }}
.balance-primary[data-chain="bch"] {{ --coin-color: var(--coin-bch); }}
.balance-primary[data-chain="ltc"] {{ --coin-color: var(--coin-ltc); }}
.balance-primary[data-chain="doge"] {{ --coin-color: var(--coin-doge); }}
.balance-primary[data-chain="arc_usd"],
.balance-primary[data-chain="arc-usd"] {{ --coin-color: var(--coin-arc-usd); }}
.brand-wordmark-svg {{
  display: block;
  color: var(--hc-text);
}}
/* Inverted navigation pill & action bar: the outer pill carries the continuous sleek obsidian 3D
   bevel so the section label/crumbs and selected tab are incorporated into one surface; unselected
   tabs sit on top as flat black plates with rounded end-caps (`calc(var(--wallet-nav-pill-radius) - 2px)`). */
.wallet-nav-titlebar-pill,
.wallet-nav-bar-track {{
  padding: 2px;
  border: var(--hc-border-w, 2px) solid var(--hc-border);
  border-top-color: var(--hc-select-3d-top);
  border-radius: var(--wallet-nav-pill-radius);
  background-color: var(--hc-select-3d-bg);
  background-image: var(--hc-select-3d);
  box-shadow: var(--hc-select-3d-shadow);
  overflow: hidden;
}}
/* Size the section label zone consistently to the widest label in the main section subset. */
.wallet-nav-titlebar-label {{
  display: inline-grid;
  grid-template-columns: max-content;
  align-items: center;
  flex: 0 0 auto;
  width: auto;
  min-width: 0;
  max-width: none;
}}
.wallet-nav-titlebar-label-text {{
  grid-column: 1;
  grid-row: 1;
}}
.wallet-nav-titlebar-label-sizer {{
  grid-column: 1;
  grid-row: 1;
  visibility: hidden;
  height: 0;
  overflow: hidden;
  pointer-events: none;
  user-select: none;
}}
.wallet-nav-titlebar-pill[data-has-crumbs] .wallet-nav-titlebar-label-sizer {{
  display: none;
}}
.wallet-nav-titlebar-label,
.wallet-nav-titlebar-pill .wallet-nav-titlebar-crumbs {{
  align-self: stretch;
  height: 100%;
  box-sizing: border-box;
  align-items: center;
  background: transparent;
  background-image: none;
  border: 0;
  box-shadow: none;
  color: var(--hc-nav-selected-ink, #fafafa);
}}
.wallet-nav-titlebar-pill .wallet-nav-titlebar-crumbs {{
  display: inline-flex;
}}
.wallet-nav-titlebar-tabs {{
  display: inline-flex;
  flex-wrap: nowrap;
  align-items: stretch;
  height: 100%;
}}
.wallet-nav-titlebar-pill .wallet-nav-tab,
.wallet-nav-bar-track .wallet-nav-tab {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  align-self: stretch;
  height: 100%;
  min-width: 39px;
  padding: 0 10px;
  margin: 0;
  box-sizing: border-box;
  border: 0;
  border-radius: 0;
  cursor: pointer;
}}
.wallet-nav-titlebar-pill .wallet-nav-tab > svg,
.wallet-nav-titlebar-pill .wallet-nav-tab > span,
.wallet-nav-bar-track .wallet-nav-tab > svg,
.wallet-nav-bar-track .wallet-nav-tab > span {{
  pointer-events: none;
}}
.wallet-nav-titlebar-pill .wallet-nav-tab:not([data-selected]):not([aria-selected="true"]),
.wallet-nav-bar-track .wallet-nav-tab:not([data-selected]):not([aria-selected="true"]) {{
  background-color: var(--hc-unselected-plate);
  background-image: none;
  color: var(--hc-unselected-ink);
  box-shadow: none;
}}
.wallet-nav-titlebar-pill .wallet-nav-tab:not([data-selected]):not([aria-selected="true"]):hover,
.wallet-nav-bar-track .wallet-nav-tab:not([data-selected]):not([aria-selected="true"]):hover {{
  background-color: var(--hc-unselected-plate-hover);
  background-image: none;
  color: var(--hc-text);
}}
/* Preserve the original inverted-pill cap radii on unselected runs (selected stays flush/transparent). */
.wallet-nav-titlebar-tabs .wallet-nav-tab:not([aria-selected="true"]):not([data-selected]):first-child,
.wallet-nav-titlebar-tabs .wallet-nav-tab[data-selected] + .wallet-nav-tab:not([aria-selected="true"]):not([data-selected]),
.wallet-nav-titlebar-tabs .wallet-nav-tab[aria-selected="true"] + .wallet-nav-tab:not([aria-selected="true"]):not([data-selected]),
.wallet-nav-bar-track .wallet-nav-tab:not([aria-selected="true"]):not([data-selected]):first-child,
.wallet-nav-bar-track .wallet-nav-tab[data-selected] + .wallet-nav-tab:not([aria-selected="true"]):not([data-selected]),
.wallet-nav-bar-track .wallet-nav-tab[aria-selected="true"] + .wallet-nav-tab:not([aria-selected="true"]):not([data-selected]) {{
  border-top-left-radius: calc(var(--wallet-nav-pill-radius) - 2px);
  border-bottom-left-radius: calc(var(--wallet-nav-pill-radius) - 2px);
}}
.wallet-nav-titlebar-tabs .wallet-nav-tab:not([aria-selected="true"]):not([data-selected]):last-child,
.wallet-nav-titlebar-tabs .wallet-nav-tab[data-before-selected]:not([aria-selected="true"]):not([data-selected]),
.wallet-nav-bar-track .wallet-nav-tab:not([aria-selected="true"]):not([data-selected]):last-child,
.wallet-nav-bar-track .wallet-nav-tab[data-before-selected]:not([aria-selected="true"]):not([data-selected]) {{
  border-top-right-radius: calc(var(--wallet-nav-pill-radius) - 2px);
  border-bottom-right-radius: calc(var(--wallet-nav-pill-radius) - 2px);
}}
.wallet-nav-titlebar-pill .wallet-nav-tab[data-selected],
.wallet-nav-titlebar-pill .wallet-nav-tab[aria-selected="true"],
.wallet-nav-titlebar-pill .wallet-nav-tab[data-selected]:hover,
.wallet-nav-titlebar-pill .wallet-nav-tab[aria-selected="true"]:hover,
.wallet-nav-bar-track .wallet-nav-tab[data-selected],
.wallet-nav-bar-track .wallet-nav-tab[aria-selected="true"],
.wallet-nav-bar-track .wallet-nav-tab[data-selected]:hover,
.wallet-nav-bar-track .wallet-nav-tab[aria-selected="true"]:hover {{
  background-color: transparent;
  background-image: none;
  border: 0;
  box-shadow: none;
  border-radius: 0;
  color: var(--hc-nav-selected-ink, #fafafa);
}}
.wallet-nav-titlebar-pill .wallet-nav-tab[data-selected] > svg,
.wallet-nav-titlebar-pill .wallet-nav-tab[aria-selected="true"] > svg,
.wallet-nav-bar-track .wallet-nav-tab[data-selected] > svg,
.wallet-nav-bar-track .wallet-nav-tab[aria-selected="true"] > svg {{
  color: inherit;
}}
/* Real sizer for the Synced column so renderers without ::before (aeon-native)
   keep the exact width of "Synced" without clipping the status label to 0px. */
.status-pill::before {{
  content: none;
  display: none;
}}
.status-pill > .status-pill-sizer {{
  visibility: hidden;
  grid-column: 2;
  grid-row: 1;
  white-space: nowrap;
  pointer-events: none;
}}
/* Status pill carousel (TS TextOverflow mode="carousel") */
.status-pill [data-aeon-scope="text-overflow"] {{
  display: inline-flex;
  align-items: center;
  grid-column: 2;
  grid-row: 1;
  width: 0;
  min-width: 100%;
  max-width: 100%;
  overflow: hidden;
}}
.status-pill [data-aeon-scope="text-overflow"] > [data-aeon-part="viewport"] {{
  display: block;
  min-width: 0;
  width: 100%;
  max-width: 100%;
  overflow: hidden;
}}
.status-pill [data-aeon-scope="text-overflow"] [data-aeon-part="track"] {{
  display: inline-flex;
  align-items: center;
  gap: 24px;
  width: max-content;
  max-width: none;
  white-space: nowrap;
  animation: none;
}}
.status-pill [data-aeon-scope="text-overflow"] [data-aeon-part="item"] {{
  display: inline-block;
  flex-shrink: 0;
  white-space: nowrap;
}}
/* Docked WalletActionBar slots inside the unified pill */
.wallet-action-bar.wallet-action-bar--nav {{
  display: flex;
  flex-direction: row;
  align-items: stretch;
  width: 100%;
  height: 100%;
}}
.wallet-action-slot {{
  display: flex;
  flex: 1 1 0;
  min-width: 0;
}}
.wallet-action-slot--neutral > .wallet-nav-tab {{
  background-color: var(--hc-unselected-plate);
  background-image: none;
  border-color: transparent;
  color: var(--hc-unselected-ink);
}}
.wallet-action-slot--primary[data-highlighted] > .wallet-nav-tab {{
  background-color: var(--hc-cta, var(--hc-accent));
  background-image: none;
  border-color: transparent;
  color: var(--hc-cta-ink, #060a08);
}}
.wallet-action-slot--danger[data-highlighted] > .wallet-nav-tab {{
  background-color: var(--hc-danger);
  background-image: none;
  border-color: transparent;
  color: #ffffff;
}}
.wallet-nav-action-badge {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 16px;
  height: 16px;
  padding: 0 4px;
  margin-left: 4px;
  border-radius: 999px;
  background: var(--hc-accent);
  color: var(--hc-accent-ink, #060a08);
  font-size: 10px;
  font-weight: 700;
  line-height: 1;
}}
/* Isolated fixture fallback; live shell uses Aeon UI P2 Grid-first AppShell (`appShell`). */
.app-shell:not([data-aeon-scope="appShell"]) {{
  position: relative;
  width: 100%;
  height: 100%;
  max-height: 100vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}}
.stage {{
  flex: 1 1 0;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}}
.dashboard {{
  flex: 1 1 0;
  min-height: 0;
  height: 100%;
  overflow: hidden;
}}
.dashboard-main {{
  min-height: 0;
  height: 100%;
  overflow: visible;
  display: flex;
  flex-direction: column;
}}
/* Base default: desktop mode (top action bar active; bottom mobile action bar & mobile ticker strip hidden) */
.wallet-nav-bar {{
  display: none;
}}
.compact-only-ticker {{
  display: none;
}}
.compact-only-permission {{
  display: none;
}}
.dashboard-side {{
  min-height: 0;
  height: 100%;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}}
/* Compact/Mobile responsive layout (`<= {compact_bp}px`, matching `shell.rs`, `css_scope.rs`, and `handcash.css`) */
@media (min-width: {wide_bp}px) {{
  .wallet-nav-bar {{
    display: none !important;
  }}
  .compact-only-ticker {{
    display: none !important;
  }}
  .compact-only-permission {{
    display: none !important;
  }}
}}
@media (max-width: {compact_bp}px) {{
  .stage {{
    padding: 8px 10px 10px !important;
  }}
  .dashboard {{
    display: flex !important;
    flex-direction: column !important;
    grid-template-columns: minmax(0, 1fr) !important;
    gap: 8px !important;
  }}
  .dashboard-main {{
    flex: 1 1 0 !important;
    min-height: 0 !important;
    width: 100% !important;
    display: flex !important;
    flex-direction: column !important;
    gap: 8px !important;
  }}
  .dashboard-side {{
    display: none !important;
  }}
  .wallet-hero {{
    order: 1;
  }}
  .wallet-nav-shell {{
    order: 3;
  }}
  .compact-only-ticker {{
    display: block !important;
    order: 2;
    flex: 0 0 auto;
    width: 100%;
  }}
  .compact-only-permission {{
    display: flex !important;
    flex-direction: column;
    flex: 1 1 auto;
    min-height: 0;
    overflow-y: auto;
  }}
  .wallet-nav-stage[data-compact-permission] > .wallet-nav-panel {{
    display: none !important;
  }}
  .wallet-hero-main {{
    flex-direction: column !important;
    align-items: stretch !important;
    gap: 8px !important;
  }}
  .wallet-actions {{
    width: 100% !important;
    display: flex !important;
    flex-direction: row !important;
    justify-content: center !important;
    gap: var(--hc-space-2) !important;
  }}
  .wallet-actions .btn {{
    flex: 1 1 0 !important;
    min-height: 40px !important;
    padding: var(--hc-space-2) var(--hc-space-2) !important;
  }}
  .wallet-actions .btn.wallet-action--swap {{
    flex-grow: 1 !important;
  }}
  .wallet-nav-titlebar:not([data-has-crumbs]) {{
    display: none !important;
  }}
  .wallet-nav-titlebar-tabs {{
    display: none !important;
  }}
  .nav-child-body .connected-panel-head:not(.nav-breadcrumb-head) > h2 {{
    display: none;
  }}
  .wallet-nav-bar {{
    display: flex !important;
    flex: 0 0 auto;
    width: auto;
    margin: 0 8px 8px;
  }}
  .wallet-nav-bar-track {{
    display: flex;
    flex-direction: row;
    align-items: stretch;
    width: 100%;
    min-height: 40px;
    border-radius: var(--wallet-nav-pill-radius);
    overflow: hidden;
  }}
  .wallet-nav-bar-track .wallet-nav-tab {{
    flex: 1 1 0;
    min-width: 0;
    display: inline-flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 2px;
    padding: 4px 2px;
    border: 0;
    font-size: 11px;
    font-weight: 600;
  }}
  .wallet-nav-bar-track .wallet-nav-tab-label,
  .wallet-nav-bar-track .wallet-nav-tab-label-short {{
    display: none;
  }}
  .wallet-nav-bar-track[data-permission] .wallet-nav-tab-label-short {{
    display: block;
    font-size: 9px;
    line-height: 1.1;
  }}
}}
/* Mobile compact ticker strip & attached coin selector inside `WhatIsBsvPanel` */
.what-is-bsv--compact {{
  padding: 10px 14px 8px !important;
  min-height: 0 !important;
  height: auto !important;
}}
.bsv-slide--compact {{
  display: flex !important;
  flex-direction: row !important;
  align-items: center !important;
  justify-content: space-between !important;
  gap: 12px !important;
  width: 100%;
  cursor: pointer;
}}
.bsv-slide--compact > .bsv-asset-row {{
  flex: 0 0 auto;
}}
.bsv-spark--compact {{
  flex: 1 1 0;
  max-width: 168px;
  height: 24px !important;
  margin: 0 auto !important;
}}
.bsv-compact-quote {{
  flex: 0 0 auto;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 2px;
}}
.bsv-compact-quote > .bsv-price {{
  font-size: var(--hc-text-lg);
  line-height: 1.15;
}}
.bsv-compact-quote > .bsv-change {{
  font-size: var(--hc-text-2xs);
  line-height: 1.15;
}}
.bsv-carousel-dots {{
  display: flex;
  flex-direction: row;
  align-items: center;
  justify-content: center;
  gap: 5px;
  margin-top: 6px;
}}
[data-aeon-scope="what-is-bsv"][data-aeon-shell="compact"] .bsv-carousel-dots {{
  position: static;
  margin-top: 6px;
}}
.bsv-carousel-dots > button {{
  appearance: none;
  width: 6px;
  height: 6px;
  border-radius: 999px;
  border: 0;
  padding: 0;
  background: var(--hc-border);
  cursor: pointer;
  transition: width 140ms ease, background-color 140ms ease;
}}
.bsv-carousel-dots > button[aria-current="true"] {{
  width: 14px;
  background: var(--hc-accent);
}}
.wallet-hero {{
  position: relative;
  z-index: 20;
  overflow: visible;
}}
.wallet-hero[data-menu-open="true"] {{
  z-index: 80;
  overflow: visible;
}}
.wallet-hero > .wallet-hero-head.connected-panel-head {{
  display: flex;
  flex-direction: row;
  align-items: center;
  justify-content: flex-start;
  gap: 8px;
  width: 100%;
  overflow: visible;
}}
.wallet-hero[data-menu-open="true"] > .wallet-hero-head.connected-panel-head {{
  z-index: 80;
  overflow: visible;
}}
.wallet-hero[data-menu-open="true"] .wallet-hero-main {{
  pointer-events: none;
}}
.wallet-hero-identity-chrome {{
  margin-left: auto;
  overflow: visible;
}}
.bsv-logo-stack {{
  overflow: visible;
  border-radius: 0;
}}
.bsv-logo {{
  display: block;
  border-radius: 0;
  object-fit: contain;
  user-select: none;
}}
[data-aeon-scope="what-is-bsv"] button.bsv-asset-trigger[data-aeon-part="coin-trigger"],
.bsv-asset-trigger {{
  appearance: none;
  position: relative;
  inset: auto;
  z-index: 2;
  display: inline-flex;
  align-items: center;
  justify-content: flex-start;
  gap: 10px;
  width: auto;
  height: auto;
  margin: 0 -8px;
  padding: 2px 8px;
  border: 0;
  border-radius: var(--hc-ticker-select-radius, 10px);
  background: transparent;
  color: inherit;
  font: inherit;
  text-align: left;
  cursor: pointer;
}}
[data-aeon-scope="what-is-bsv"] button.bsv-asset-trigger[data-aeon-part="coin-trigger"]:hover,
.bsv-asset-trigger:hover {{
  background: var(--hc-hover);
}}
.bsv-asset-trigger > * {{
  pointer-events: none;
}}
.fiat-currency-trigger > *,
.wallet-hero-identity > *,
.wallet-hero-identity-copy > *,
.wallet-account-option > *,
[data-aeon-scope="ticker-coins"] [data-aeon-part="coin"] > * {{
  pointer-events: none;
}}
.fiat-currency-menu,
.ticker-coin-selector {{
  position: relative;
  overflow: visible;
}}
.ticker-coin-trigger {{
  appearance: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 10px;
  border: 0;
  border-radius: 999px;
  background: transparent;
  color: var(--hc-text);
  font-family: var(--hc-font);
  font-size: var(--hc-text-xs);
  font-weight: 650;
  letter-spacing: 0.04em;
  cursor: pointer;
}}
.ticker-coin-trigger-mark,
.ticker-coin-option-mark {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}}
.ticker-coin-option-balance {{
  margin-left: auto;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 1px;
  font-family: var(--hc-mono);
  font-size: 11px;
}}
.ticker-coin-option-balance strong {{
  color: var(--hc-text);
  font-weight: 600;
}}
.ticker-coin-option-balance span {{
  color: var(--hc-muted);
  font-size: 10px;
}}
.wallet-account-dropdown {{
  position: absolute;
  top: 100%;
  margin-top: 6px;
  right: 0;
  left: auto;
  z-index: 100;
  max-height: 360px;
  overflow-y: auto;
  padding: 6px;
  background-color: #000000;
  background-image: none;
  backdrop-filter: blur(10px);
  border: 1.5px solid #2c2c34;
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), 0 12px 32px rgba(0, 0, 0, 0.85);
  animation: aeon-popover-in var(--aeon-duration-fast, 120ms) var(--aeon-ease-out, ease-out) both;
}}
[data-aeon-mode="light"] .wallet-account-dropdown {{
  background-color: #ffffff;
  backdrop-filter: blur(10px);
  border-color: var(--hc-border);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.8), 0 10px 28px rgba(20, 24, 20, 0.14);
}}
.wallet-account-dropdown.fiat-currency-menu-dropdown,
.wallet-account-dropdown.ticker-coin-dropdown {{
  left: 0;
  right: auto;
  width: 260px;
  min-width: 240px;
  max-height: 320px;
  overflow-y: auto;
  z-index: 100;
}}
.wallet-account-dropdown.settings-fiat-dropdown {{
  max-height: 220px;
  overflow-y: auto;
  z-index: 100;
}}
.wallet-account-list {{
  gap: 2px;
}}
.wallet-account-option {{
  min-height: 44px;
  padding: 8px 12px;
  box-sizing: border-box;
  border: 1px solid transparent;
  border-radius: var(--hc-radius);
  background-color: transparent;
  background-image: none;
}}
.wallet-account-option:hover {{
  background-color: var(--hc-hover);
  background-image: none;
}}
[data-aeon-mode="light"] .wallet-account-option:hover {{
  background-color: var(--hc-hover);
}}
.wallet-account-option.is-selected,
.wallet-account-option[aria-selected="true"],
.wallet-account-option[data-aeon-state="selected"],
[data-aeon-scope="ticker-coins"] [data-aeon-part="coin"][data-aeon-state="selected"],
[data-aeon-scope="ticker-coins"] [data-aeon-part="coin"][aria-selected="true"] {{
  background-color: var(--hc-select-3d-bg);
  background-image: var(--hc-select-3d);
  border: 1px solid #000000;
  border-top-color: var(--hc-select-3d-top);
  border-bottom-color: var(--hc-select-3d-bottom);
  box-shadow: var(--hc-select-3d-shadow);
  color: #fafafa;
}}
[data-aeon-scope="ticker-coins"] {{
  width: 100%;
  display: grid;
  justify-items: stretch;
  text-align: left;
  background-color: #000000;
  padding: 6px;
  box-sizing: border-box;
}}
[data-aeon-mode="light"] [data-aeon-scope="ticker-coins"] {{
  background-color: #ffffff;
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="list"] {{
  width: 100%;
  justify-items: stretch;
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="list"] > li {{
  width: 100%;
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="coin"] {{
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: flex-start;
  text-align: left;
  min-height: 44px;
  padding: 8px 12px;
  box-sizing: border-box;
  border: 1px solid transparent;
  border-radius: var(--hc-ticker-select-radius, 10px);
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="copy"] {{
  display: grid;
  justify-items: start;
  text-align: left;
}}
.wallet-nav-shell,
.wallet-nav,
.wallet-nav-stage,
.wallet-nav-panel,
.nav-child-stage,
.nav-child-body,
.nav-section-with-scroll,
.history-embedded {{
  flex: 1 1 0;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}}
.nav-section-scroll-body,
.settings-scroll-body,
.history-list {{
  flex: 1 1 0;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
}}
.dashboard-side > .history-panel {{
  flex: 1 1 0;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}}
/* Keep HandCash `.btn` / `.activity-row` spacing & palette authoritative over generic aeon-ui defaults */
[data-aeon-scope="button"][data-aeon-part="root"].btn {{
  font-family: var(--hc-font);
  border-radius: var(--hc-radius);
  padding: 10px 16px;
  min-height: 40px;
  font-size: var(--hc-text-sm);
  font-weight: 600;
  letter-spacing: 0.02em;
}}
[data-aeon-scope="button"][data-aeon-part="root"].btn.btn-primary {{
  background-color: var(--hc-cta, var(--hc-accent));
  color: var(--hc-cta-ink, #060a08);
  border-color: transparent;
}}
[data-aeon-scope="button"][data-aeon-part="root"].btn.btn-ghost {{
  background-color: var(--hc-surface-2);
  color: var(--hc-text);
  border: 1px solid var(--hc-border);
}}
.wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn {{
  display: inline-flex;
  flex: 0 1 auto;
  align-items: center;
  justify-content: center;
  gap: 6px;
  min-height: 40px;
  padding: var(--hc-space-2) var(--hc-space-3);
  box-sizing: border-box;
  background-color: var(--hc-unselected-plate);
  background-image: none;
  color: var(--hc-text);
  border: 1px solid #2b2b34;
  border-radius: var(--hc-radius);
  box-shadow: none;
  cursor: pointer;
}}
.wallet-action-label {{
  font-family: var(--hc-display);
  font-size: var(--hc-text-sm);
  font-weight: 700;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  line-height: 1.1;
}}
.wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn > * {{
  pointer-events: none;
}}
.wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn:hover:not([data-disabled]):not([aria-pressed="true"]):not([data-aeon-state="selected"]) {{
  background-color: var(--hc-unselected-plate-hover);
  background-image: none;
  border-color: color-mix(in oklab, var(--hc-text) 22%, var(--hc-border));
}}
[data-aeon-mode="light"] .wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn {{
  border-color: var(--hc-border);
}}
[data-aeon-mode="light"] .wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn:hover:not([data-disabled]):not([aria-pressed="true"]):not([data-aeon-state="selected"]) {{
  border-color: color-mix(in oklab, var(--hc-text) 22%, var(--hc-border));
}}
.wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn[aria-pressed="true"],
.wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn[data-aeon-state="selected"],
.wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn:active:not([data-disabled]) {{
  background-color: var(--hc-select-3d-bg);
  background-image: var(--hc-select-3d);
  border: 1px solid #000000;
  border-top-color: var(--hc-select-3d-top);
  border-bottom-color: var(--hc-select-3d-bottom);
  box-shadow: var(--hc-select-3d-shadow);
  border-radius: var(--hc-radius);
  color: #fafafa;
}}
[data-aeon-scope="button"][data-aeon-part="root"].btn.btn-ghost:hover:not([data-disabled]) {{
  background-color: var(--hc-hover);
  border-color: var(--hc-accent);
}}
[data-aeon-scope="listRow"][data-aeon-part="root"].activity-row {{
  border: 0;
  border-bottom: 1px solid var(--hc-border);
  border-radius: 0;
  background-color: transparent;
  padding: 10px 12px;
}}
/* Taffy compatibility: replace `display: contents` with explicit flex layout so
   side-column activity rows and wallet-nav slots never collapse or disappear. */
.wallet-nav-slot {{
  display: flex;
  flex-direction: column;
  flex: 1 1 0;
  min-height: 0;
  width: 100%;
}}
.dashboard-side > .history-panel .history-row {{
  display: flex;
  flex-direction: row;
  align-items: center;
  gap: 10px;
  width: 100%;
}}
.dashboard-side > .history-panel .history-row > .history-icon-wrap {{
  flex-shrink: 0;
}}
.dashboard-side > .history-panel .history-row > .history-body {{
  display: flex;
  flex-direction: column;
  flex: 1 1 0;
  min-width: 0;
  gap: 2px;
}}
.dashboard-side > .history-panel .history-row > .history-amount-block {{
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  flex-shrink: 0;
  gap: 2px;
}}
.dashboard-side > .history-panel .history-row .history-title {{
  color: var(--hc-text);
  font-size: var(--hc-text-sm);
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
.dashboard-side > .history-panel .history-row .history-amount {{
  color: var(--hc-text);
  font-size: var(--hc-text-sm);
  font-weight: 600;
  white-space: nowrap;
}}
.dashboard-side > .history-panel .history-row .history-when {{
  color: var(--hc-muted);
  font-size: 11px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
/* Collectables / Items page toolbar, issuer groups, selection boxes & details showcase */
.collectables-search-field {{
  margin-bottom: 0;
  min-width: 0;
  flex: 1 1 180px;
}}
.collectables-search-suggestions {{
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 6px;
}}
.collectables-search-suggestions > button {{
  appearance: none;
  border: 1px solid var(--hc-border);
  border-radius: 999px;
  background: var(--hc-surface-2);
  color: var(--hc-text);
  padding: 3px 10px;
  font-family: var(--hc-font);
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
}}
.collectables-search-suggestions > button:hover {{
  border-color: var(--hc-accent);
}}
.collect-load-more {{
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 8px 0 4px;
  flex-shrink: 0;
}}
.middle-ellipsis {{
  display: flex;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
}}
.middle-ellipsis-head {{
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}}
.middle-ellipsis-tail {{
  flex: none;
  white-space: nowrap;
}}
.collectables-filter-pills {{
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}}
.collect-items-section {{
  display: flex;
  flex-direction: column;
  gap: var(--hc-gap-stack);
}}
.collect-issuer-group {{
  display: flex;
  flex-direction: column;
  gap: var(--hc-space-2);
}}
.collect-issuer-head {{
  display: flex;
  flex-direction: row;
  align-items: center;
  justify-content: space-between;
  gap: var(--hc-space-2);
  padding: 2px var(--hc-space-1);
}}
.collect-issuer-copy {{
  display: flex;
  align-items: baseline;
  gap: var(--hc-space-2);
  min-width: 0;
}}
.collect-issuer-title {{
  color: var(--hc-text);
  font-size: var(--hc-text-sm);
  font-weight: 650;
}}
.collect-issuer-meta {{
  color: var(--hc-muted);
  font-size: 11px;
}}
.collect-issuer-select-btn {{
  appearance: none;
  border: 1px solid var(--hc-border);
  border-radius: 999px;
  background: var(--hc-surface-2);
  color: var(--hc-muted);
  padding: 2px 10px;
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}}
.collect-issuer-select-btn:hover {{
  color: var(--hc-text);
  border-color: var(--hc-accent);
}}
.collectable-card-inner {{
  position: relative;
  display: flex;
  flex-direction: column;
  width: 100%;
}}
.collectable-row-inner {{
  display: flex;
  flex-direction: row;
  align-items: center;
  width: 100%;
  padding-left: 10px;
}}
.collectable-select-box {{
  position: absolute;
  top: 8px;
  left: 8px;
  z-index: 4;
  width: 20px;
  height: 20px;
  border-radius: 6px;
  border: 1.5px solid var(--hc-border);
  background: rgba(0, 0, 0, 0.65);
  color: var(--hc-accent-ink, #060a08);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0;
  cursor: pointer;
}}
[data-aeon-mode="light"] .collectable-select-box {{
  background: rgba(255, 255, 255, 0.88);
  color: var(--hc-text);
}}
.collectable-select-box--row {{
  position: static;
  flex-shrink: 0;
}}
.collectable-select-box.is-selected {{
  background: var(--hc-accent);
  border-color: var(--hc-accent);
  color: var(--hc-accent-ink, #060a08);
}}
.collectable-card.is-selected,
.collectable-row.is-selected {{
  border-color: var(--hc-accent);
}}
.collectable-details-showcase {{
  display: flex;
  justify-content: center;
  margin-bottom: 12px;
}}
.collectable-details-media {{
  width: min(240px, 100%);
  max-height: 240px;
  aspect-ratio: 1 / 1;
  border: 1px solid var(--hc-border);
  border-radius: var(--hc-radius);
}}
.collectable-details-subrow {{
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  margin-top: 4px;
}}
.collectable-auth-pill {{
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 650;
  border: 1px solid var(--hc-border);
  background: var(--hc-surface-2);
  color: var(--hc-muted);
}}
.collectable-auth-pill[data-tone="brc150"] {{
  border-color: var(--hc-accent);
  color: var(--hc-accent);
  background: var(--hc-accent-dim);
}}
.collection-grid {{
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(136px, 1fr));
  gap: 12px;
}}
.collection-grid-card {{
  list-style: none;
  background: var(--hc-surface-2);
  border: 1px solid var(--hc-border);
  border-radius: var(--hc-radius);
  overflow: hidden;
}}
.collection-grid-main {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 6px;
  width: 100%;
  padding: 10px;
  background: transparent;
  border: 0;
  color: var(--hc-text);
  text-align: left;
  cursor: pointer;
}}
.collectable-media {{
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 100%;
  aspect-ratio: 1 / 1;
  min-height: 72px;
  border-radius: 8px;
  background-color: #1c1c23;
  color: var(--hc-muted);
  overflow: hidden;
}}
[data-aeon-mode="light"] .collectable-media {{
  background-color: #edf0ee;
}}
.collectable-media-fallback {{
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 100%;
  height: 100%;
  border-radius: 8px;
  background: #1c1c23;
  border: 1px solid #2b2b34;
  box-sizing: border-box;
  color: #9898a4;
}}
[data-aeon-mode="light"] .collectable-media-fallback {{
  background: #edf0ee;
  border-color: var(--hc-border);
  color: var(--hc-muted);
}}
.collectable-img {{
  position: absolute;
  inset: 0;
  z-index: 1;
  width: 100%;
  height: 100%;
  object-fit: contain;
  border-radius: 8px;
  display: block;
}}
.collectable-media.collectable-media-sm {{
  width: 44px;
  height: 44px;
  min-height: 44px;
  flex-shrink: 0;
}}
.collection-grid-name {{
  color: var(--hc-text);
  font-size: var(--hc-text-sm);
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 100%;
}}
[data-aeon-scope="collectables"] {{
  container-type: normal;
  container-name: none;
}}
.collectables-sort-group {{
  display: inline-flex;
  align-items: stretch;
  border: 1px solid #2e2e36;
  border-radius: 8px;
  overflow: hidden;
  background: var(--hc-unselected-plate);
  flex-shrink: 0;
}}
[data-aeon-mode="light"] .collectables-sort-group {{
  border-color: var(--hc-border);
}}
.collectables-sort-btn {{
  appearance: none;
  border: 0;
  margin: 0;
  padding: 5px 10px;
  background: transparent;
  color: var(--hc-unselected-ink);
  font-family: var(--hc-font);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}}
.collectables-sort-btn:hover {{
  background: var(--hc-unselected-plate-hover);
  color: var(--hc-text);
}}
.collectables-sort-btn[aria-pressed="true"] {{
  background-color: var(--hc-select-3d-bg);
  background-image: var(--hc-select-3d);
  border-top: 1px solid var(--hc-select-3d-top);
  border-bottom: 1px solid var(--hc-select-3d-bottom);
  color: #fafafa;
}}
.collectables-toolbar {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  margin-bottom: 0;
  flex-shrink: 0;
}}
[data-aeon-scope="collectables"] .collection-grid.collectables-grid,
.collectables-grid {{
  width: 100%;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(112px, 1fr));
  justify-content: start;
  gap: 10px;
}}
.collectables-grid > .collectable-card {{
  position: relative;
  min-width: 0;
  background-color: #141418;
  border: 1px solid #2b2b34;
  border-radius: var(--hc-radius);
  overflow: hidden;
}}
[data-aeon-mode="light"] .collectables-grid > .collectable-card {{
  background-color: #ffffff;
  border-color: var(--hc-border);
}}
.collectables-grid .collectable-card .collection-grid-main {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 6px;
  padding: 6px 6px 8px;
  width: 100%;
  box-sizing: border-box;
  text-align: center;
}}
.collectables-grid .collectable-card .collectable-media {{
  width: 100%;
  aspect-ratio: 1 / 1;
  min-height: 92px;
}}
.collectables-grid .collectable-card .collection-grid-name {{
  font-size: 11px;
  display: flex;
  justify-content: center;
  width: 100%;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}}
.collectables-grid .collectable-card .collect-select {{
  position: relative;
  display: inline-grid;
  width: 32px;
  height: 32px;
  place-items: center;
  flex: 0 0 auto;
  cursor: pointer;
  z-index: 2;
}}
.collect-select input {{
  position: absolute;
  width: 1px;
  height: 1px;
  opacity: 0;
  pointer-events: none;
}}
.collect-select > span {{
  display: inline-flex;
  width: 17px;
  height: 17px;
  align-items: center;
  justify-content: center;
  border: 1px solid color-mix(in srgb, var(--hc-muted) 65%, transparent);
  border-radius: var(--hc-radius-sm);
  background: var(--hc-surface);
  color: var(--hc-accent-ink, #060a08);
  font-size: 12px;
  font-weight: 900;
  line-height: 1;
  transition: 120ms ease;
}}
.collect-select[data-state="checked"] > span,
.collect-select[data-state="indeterminate"] > span,
.collect-select input:checked + span {{
  border-color: var(--hc-accent);
  background: var(--hc-accent);
  color: var(--hc-accent-ink, #060a08);
}}
.collect-select input:checked + span::after,
.collect-select input:indeterminate + span::after {{
  content: none;
}}
.collect-select input:focus-visible + span {{
  outline: 2px solid color-mix(in srgb, var(--hc-accent) 50%, transparent);
  outline-offset: 2px;
}}
.collect-select input:disabled + span {{
  opacity: 0.4;
  cursor: not-allowed;
}}
.collect-select--group {{
  margin-right: 6px;
}}
.collect-select--row {{
  margin: 0;
}}
.collectable-row-actions {{
  display: flex;
  align-items: center;
  gap: 4px;
  padding-right: 4px;
}}
.collect-nested-collection:first-child .collect-section-title {{
  margin-top: var(--hc-space-1);
}}
.collect-section-title {{
  margin: var(--hc-space-3) 0 var(--hc-space-2);
  padding: 0 var(--hc-space-1);
  font-size: var(--hc-text-xs);
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--hc-muted);
}}
/* These are vertical content stacks, not constrained grid tracks: nested
   aspect-ratio cards must contribute their full height to every open shelf. */
.collect-items-section,
.collect-collections {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  flex-shrink: 0;
  gap: var(--hc-space-2);
}}
.collect-collections,
.collect-collection-body-content,
.collectables-grid,
.collectables-list {{
  flex-shrink: 0;
}}
.collect-collection {{
  display: flex;
  flex-direction: column;
  flex-shrink: 0;
  border: var(--hc-border-w) solid var(--hc-border);
  border-radius: var(--hc-radius);
  background: var(--hc-surface-2, var(--hc-surface));
  overflow: hidden;
}}
.collect-collection[data-selected] {{
  border-color: color-mix(in srgb, var(--hc-accent) 65%, var(--hc-border));
}}
.collect-collection-head {{
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  align-items: center;
}}
.collect-collection-trigger {{
  display: grid;
  width: 100%;
  align-items: center;
  grid-template-columns: auto minmax(0, 1fr) auto;
  gap: 10px;
  padding: 10px var(--hc-space-3);
  border: 0;
  background: none;
  color: inherit;
  cursor: pointer;
  text-align: left;
}}
.collect-issuer-icon {{
  display: block;
  width: 40px;
  height: 40px;
  min-width: 40px;
  max-width: 40px;
  min-height: 40px;
  max-height: 40px;
  object-fit: cover;
  border-radius: var(--hc-radius);
  flex-shrink: 0;
}}
.collect-facepile {{
  display: flex;
  align-items: center;
  flex-shrink: 0;
  box-sizing: border-box;
  padding: 2px;
  overflow: hidden;
}}
.collect-facepile-face {{
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 36px;
  height: 36px;
  min-width: 36px;
  min-height: 36px;
  border-radius: 8px;
  background: #1c1c23;
  box-shadow: 0 0 0 2px var(--hc-surface-2, var(--hc-surface));
  overflow: hidden;
  flex-shrink: 0;
  margin-left: -20px;
}}
[data-aeon-mode="light"] .collect-facepile-face {{
  background: #edf0ee;
}}
.collect-facepile-face:first-child {{
  margin-left: 0;
}}
.collect-facepile-face > img {{
  display: block;
  width: 36px;
  height: 36px;
  object-fit: cover;
  border-radius: 8px;
}}
.collect-collection-trigger:hover {{
  background: var(--hc-hover);
}}
.collect-collection-body {{
  display: grid;
  min-width: 0;
  gap: 2px;
}}
.collect-collection-name {{
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
  overflow: hidden;
  font-size: var(--hc-text-md);
}}
.collect-collection-name-text {{
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}}
.collect-collection-meta {{
  display: flex;
  align-items: center;
  flex-wrap: nowrap;
  gap: 4px;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--hc-muted);
  font-size: var(--hc-text-xs);
}}
.collect-collection-indicator {{
  display: grid;
  place-items: center;
  color: var(--hc-muted);
  transition: transform 120ms ease;
}}
.collect-collection-trigger[aria-expanded='true'] .collect-collection-indicator {{
  transform: rotate(180deg);
}}
.collect-collection-body-content,
.collect-nested-collection {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  min-width: 0;
  flex-shrink: 0;
}}
.collect-collection-body-content {{
  width: 100%;
  padding: 0 10px 10px;
}}
.collection-grid-host {{
  display: none;
}}
.collectables-grid .collectable-card-actions {{
  position: absolute;
  top: 8px;
  left: 8px;
  right: 8px;
  z-index: 4;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0;
  pointer-events: none;
}}
.collectables-grid .collectable-card-actions > * {{
  pointer-events: auto;
}}
.collectables-grid .collectable-card-actions .collectable-send-btn {{
  order: 2;
  flex: 0 0 auto;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  padding: 0;
  border: 1px solid transparent;
  border-radius: 8px;
  background: rgba(0, 0, 0, 0.65);
  color: var(--hc-text);
  cursor: pointer;
}}
[data-aeon-mode="light"] .collectables-grid .collectable-card-actions .collectable-send-btn {{
  background: rgba(255, 255, 255, 0.9);
  border-color: var(--hc-border);
  color: var(--hc-text);
}}
.collectables-grid .collectable-card-actions .collectable-send-btn:disabled {{
  opacity: 0.5;
  cursor: default;
}}
.collectables-grid .collectable-send-label {{
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}}
.collectables-grid .collectable-card-actions .collect-select {{
  width: 26px;
  height: 26px;
}}
@media (hover: hover) and (pointer: fine) {{
  .collectables-grid .collectable-card-actions > * {{
    opacity: 0;
  }}
  .collectables-grid .collectable-card:hover .collectable-card-actions > *,
  .collectables-grid .collectable-card:focus-within .collectable-card-actions > *,
  .collectables-grid .collectable-card.is-selected .collectable-card-actions > *,
  .collectables-grid .collectable-card-actions .collect-select[data-state="checked"],
  .collectables-grid .collectable-card-actions .collect-select:has(input:checked),
  .collectables-grid .collectable-card-actions .collectable-send-btn:disabled {{
    opacity: 1;
  }}
}}
.connected-app-list {{
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}}
.connected-app-row {{
  list-style: none;
  background: var(--hc-surface-2);
  border: 1px solid var(--hc-border);
  border-radius: var(--hc-radius);
}}
.connected-app-main {{
  display: flex;
  flex-direction: row;
  align-items: center;
  gap: 12px;
  width: 100%;
  padding: 8px 12px;
  background: transparent;
  border: 0;
  color: var(--hc-text);
  text-align: left;
  cursor: pointer;
}}
.connected-app-body {{
  display: flex;
  flex-direction: column;
  flex: 1 1 0;
  min-width: 0;
  gap: 2px;
}}
.connected-app-name {{
  color: var(--hc-text);
  font-size: var(--hc-text-sm);
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
.connected-app-host {{
  color: var(--hc-muted);
  font-size: 12px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
[data-aeon-scope="connect-permission"][data-aeon-state="pending"],
[data-aeon-scope="action-permission"][data-aeon-state="pending"] {{
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  left: 0;
  width: 100%;
  height: 100%;
  z-index: var(--aeon-z-modal, {z_modal});
}}
.permission-backdrop {{
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  left: 0;
  width: 100%;
  height: 100%;
  z-index: var(--aeon-z-modal, {z_modal});
  display: flex;
  align-items: center;
  justify-content: center;
  padding: calc(var(--aeon-inset-top, 0px) + var(--aeon-space-4, 16px)) calc(var(--aeon-inset-right, 0px) + var(--aeon-space-4, 16px)) calc(var(--aeon-inset-bottom, 0px) + var(--aeon-space-4, 16px)) calc(var(--aeon-inset-left, 0px) + var(--aeon-space-4, 16px));
  box-sizing: border-box;
  background: rgba(0, 0, 0, 0.78);
  backdrop-filter: blur(8px);
  animation: aeon-backdrop-in var(--aeon-duration-normal, 180ms) var(--aeon-ease-out, ease-out) both;
}}
[data-aeon-mode="light"] .permission-backdrop {{
  background: rgba(20, 24, 20, 0.42);
  backdrop-filter: blur(8px);
}}
.permission-modal {{
  position: relative;
  display: flex;
  flex-direction: column;
  width: 460px;
  max-width: 100%;
  max-height: 680px;
  padding: 20px;
  border-radius: var(--hc-radius);
  background: var(--hc-surface-raised);
  backdrop-filter: blur(12px);
  border: 1px solid color-mix(in oklab, var(--hc-accent) 35%, var(--hc-border));
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.14), 0 24px 64px rgba(0, 0, 0, 0.55);
  color: var(--hc-text);
  overflow-y: auto;
  animation: aeon-shell-rise var(--aeon-duration-slow, 240ms) var(--aeon-ease-out, ease-out) both;
}}
[data-aeon-scope="toast"][data-aeon-part="root"] {{
  backdrop-filter: blur(10px);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), 0 12px 32px rgba(0, 0, 0, 0.45);
  animation: aeon-toast-in var(--aeon-duration-normal, 220ms) var(--aeon-ease-out, ease-out) both;
}}
.nav-child-panel {{
  animation: aeon-shell-rise var(--aeon-duration-fast, 160ms) var(--aeon-ease-out, ease-out) both;
}}
.wallet-nav-tab:focus-visible,
.wallet-account-option:focus-visible,
.wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn:focus-visible,
[data-aeon-scope="ticker-coins"] [data-aeon-part="coin"]:focus-visible,
.history-row:focus-visible,
button.history-row-btn:focus-visible,
a.history-row-link:focus-visible,
.payment-details-woc:focus-visible,
.collect-collection-trigger:focus-visible,
.collectables-sort-btn:focus-visible {{
  outline: 2px solid color-mix(in oklab, var(--hc-accent) 65%, transparent);
  outline-offset: -2px;
}}
.permission-request-panel--column {{
  display: flex;
  flex-direction: column;
  gap: 14px;
  width: 100%;
  min-width: 0;
}}
.permission-request-scroll {{
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-height: 0;
  min-width: 0;
  width: 100%;
  overflow-y: auto;
}}
.grant-duration {{
  display: flex !important;
  flex-direction: column !important;
  gap: 6px;
  width: 100%;
  min-width: 0;
  flex-shrink: 0;
}}
.scope-list {{
  display: flex !important;
  flex-direction: column !important;
  gap: 6px;
  width: 100%;
  min-width: 0;
  flex-shrink: 0;
}}
.scope-row {{
  display: flex !important;
  flex-direction: row !important;
  align-items: center;
  gap: 8px;
  min-width: 0;
}}
.permission-meta {{
  display: flex !important;
  flex-direction: column !important;
  gap: 8px;
  width: 100%;
  min-width: 0;
  flex-shrink: 0;
  box-sizing: border-box;
}}
.permission-meta > div {{
  display: flex !important;
  flex-direction: column !important;
  align-items: flex-start !important;
  gap: 2px;
  width: 100%;
  min-width: 0;
}}
.permission-meta dt,
.permission-meta dd {{
  margin: 0;
  width: 100%;
  min-width: 0;
  text-align: left;
  white-space: normal;
  word-break: break-word;
}}
.action-amount {{
  display: flex !important;
  flex-direction: column !important;
  align-items: flex-start;
  gap: 2px;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
  flex-shrink: 0;
}}
.permission-item-preview {{
  display: flex !important;
  flex-direction: row !important;
  align-items: center;
  gap: 10px;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
  flex-shrink: 0;
}}
.permission-item-preview-copy {{
  display: flex !important;
  flex-direction: column !important;
  align-items: flex-start;
  gap: 3px;
  flex: 1 1 0;
  min-width: 0;
}}
.auto-pay {{
  display: flex !important;
  flex-direction: column !important;
  gap: 10px;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
  flex-shrink: 0;
}}
.permission-connect-lede {{
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 8px;
  width: 100%;
  min-width: 0;
}}
.permission-connect-lede .permission-lede-compact {{
  margin: 0;
  width: auto;
}}
.permission-visit-link {{
  padding: 0;
  margin: 0;
  flex-shrink: 0;
}}
.permission-origin {{
  margin: 0;
  font-size: var(--hc-text-md);
  line-height: 1.35;
  width: 100%;
  min-width: 0;
  white-space: normal;
  word-break: break-word;
}}
.permission-request-actions {{
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 10px;
  padding-top: 8px;
}}
.permission-modal .wallet-action-bar,
.permission-modal .permission-request-actions {{
  margin: 4px 0 0 !important;
  padding: 12px 0 0 !important;
  width: 100%;
  box-sizing: border-box;
  border-top: 1px solid color-mix(in srgb, var(--hc-accent) 22%, transparent);
  justify-content: stretch;
  gap: 10px;
}}
.permission-modal .permission-request-actions .btn {{
  flex: 1 1 0;
  min-width: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
}}
.dashboard-side[data-aeon-state="permission"] {{
  gap: 0;
}}
.dashboard-side > .permission-side-panel {{
  flex: 1 1 auto;
  width: 100%;
  height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  box-sizing: border-box;
  border: 1px solid color-mix(in srgb, var(--hc-accent) 35%, transparent);
}}
.dashboard-side > .permission-side-panel .permission-request-panel--column {{
  flex: 1 1 auto;
  min-height: 0;
  height: 100%;
  padding: 0;
  gap: 0;
  overflow: hidden;
}}
.dashboard-side > .permission-side-panel .permission-request-scroll {{
  flex: 1 1 auto;
  min-height: 0;
  overflow-y: auto;
  padding: 14px 14px 10px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}}
.dashboard-side > .permission-side-panel .permission-request-actions {{
  flex: 0 0 auto;
  margin: 0;
  padding: 12px 14px;
  border-top: 1px solid color-mix(in srgb, var(--hc-accent) 22%, transparent);
  justify-content: stretch;
  gap: 8px;
}}
.dashboard-side > .permission-side-panel .permission-request-actions .btn {{
  flex: 1 1 0;
  min-width: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  padding: 8px 8px;
  font-size: 13px;
}}
.connect-app-hero {{
  display: flex;
  align-items: flex-start;
  gap: 12px;
  width: 100%;
  min-width: 0;
}}
.connect-app-hero-copy {{
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  min-width: 0;
  flex: 1 1 0;
  width: 0;
  max-width: 100%;
}}
.permission-request-title,
.connect-app-host,
.permission-lede-compact {{
  white-space: normal;
  word-break: break-word;
  min-width: 0;
  max-width: 100%;
}}
.dashboard-side > .permission-side-panel .permission-request-title {{
  font-size: 14px;
  line-height: 1.25;
  width: 100%;
}}
.auto-pay-toggle {{
  display: flex;
  align-items: flex-start;
  gap: 10px;
  min-width: 0;
  width: 100%;
}}
.auto-pay-toggle input {{
  width: 18px !important;
  min-width: 18px !important;
  max-width: 18px !important;
  height: 18px !important;
  flex: 0 0 18px !important;
  padding: 0 !important;
  margin: 2px 0 0 !important;
}}
.auto-pay-toggle span {{
  min-width: 0;
  flex: 1 1 0;
  white-space: normal;
  word-break: break-word;
}}
.auto-pay-params {{
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  padding: 2px 0 2px 26px;
}}
.auto-pay-field input {{
  width: 56px !important;
  min-width: 44px !important;
  max-width: 72px !important;
  flex: 0 0 auto !important;
  padding: 0 !important;
}}
.auto-pay-field-hours input {{
  width: 44px !important;
  min-width: 36px !important;
  max-width: 56px !important;
}}
/* Activity icon 4-corner subscripts: explicit px offsets because aeon-native does not evaluate calc(). */
.history-icon-wrap {{
  position: relative;
  width: 36px;
  height: 36px;
  flex: 0 0 36px;
  overflow: visible;
}}
.history-icon {{
  position: relative;
  z-index: 2;
  width: 36px;
  height: 36px;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  border-radius: var(--hc-radius);
  background: var(--hc-sunken);
  border: var(--hc-border-w) solid var(--hc-border);
}}
.history-icon > img.history-item-thumb {{
  display: block;
  width: 34px;
  height: 34px;
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  border-radius: var(--hc-radius);
}}
.history-icon-stack {{
  position: absolute;
  top: 0;
  left: 0;
  width: 36px;
  height: 36px;
  z-index: 0;
  pointer-events: none;
}}
.history-icon-stack-face {{
  position: absolute;
  top: -4px;
  left: 4px;
  width: 32px;
  height: 32px;
  border-radius: 8px;
  overflow: hidden;
  opacity: 0.7;
}}
.history-icon-stack-face > img {{
  display: block;
  width: 32px;
  height: 32px;
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  border-radius: 8px;
}}
.history-action-badge {{
  position: absolute;
  right: -4px;
  bottom: -4px;
  z-index: 8;
  box-sizing: border-box;
  width: 16px;
  height: 16px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: 2px solid hsl(var(--background));
  border-radius: 50%;
  color: #ffffff;
  pointer-events: none;
}}
.history-action-badge--inline {{
  position: static;
  right: auto;
  bottom: auto;
  pointer-events: auto;
}}
.history-app-badge {{
  position: absolute;
  left: -4px;
  bottom: -4px;
  z-index: 8;
  box-sizing: border-box;
  width: 16px;
  height: 16px;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  border: 2px solid hsl(var(--background));
  border-radius: 50%;
  background: var(--hc-sunken);
  pointer-events: none;
}}
.history-app-badge [data-aeon-part="avatar"] {{
  width: 12px;
  height: 12px;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: 50%;
  overflow: hidden;
  font-size: 8px;
  font-weight: 700;
  line-height: 1;
}}
.history-app-badge [data-aeon-part="avatar"] > img {{
  display: block;
  width: 12px;
  height: 12px;
  object-fit: cover;
  border-radius: 50%;
}}
.history-icon-wrap > .collectable-verify-mark,
.history-icon-wrap > .history-pending-mark {{
  position: absolute;
  top: -4px;
  right: -4px;
  bottom: auto;
  left: auto;
  z-index: 8;
  box-sizing: border-box;
  width: 16px;
  height: 16px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: 2px solid hsl(var(--background));
  border-radius: 50%;
  background: hsl(var(--background));
  pointer-events: none;
}}
.history-batch-count {{
  position: absolute;
  left: -4px;
  top: -4px;
  z-index: 8;
  box-sizing: border-box;
  min-width: 16px;
  max-width: 26px;
  height: 16px;
  padding: 0 3px;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  white-space: nowrap;
  border: 2px solid hsl(var(--background));
  border-radius: 999px;
  background: var(--hc-accent);
  color: #0a120e;
  font-size: 9px;
  font-weight: 700;
  line-height: 1;
  pointer-events: none;
}}
[data-aeon-mode="light"] .history-batch-count {{
  color: #ffffff;
}}
{shell_gradients}
{shell_reservation}
"#,
        bg = t.bg,
        surface = t.surface,
        surface_raised = t.surface_raised,
        border = t.border,
        text = t.text,
        muted = t.muted,
        accent = t.accent,
        accent_dim = t.accent_dim,
        danger = t.danger,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_and_titlebar_carry_brand_gradients() {
        assert!(HANDCASH_AEON_LAYERS.motion, "Aeon motion layer should be enabled");
        let css = build_theme_override_css(&ResolvedTheme::dark_handcash());
        assert!(css.contains("> .titlebar.aeon-titlebar {\n  background-color: var(--hc-bg);\n  background-image: linear-gradient(180deg, rgba(255, 255, 255, 0.09) 0%, rgba(255, 255, 255, 0.0) 45%, rgba(0, 0, 0, 0.12) 100%);"));
        assert!(css.contains(
            ".app-shell[data-aeon-scope=\"app\"] > .stage {\n  background-color: var(--hc-bg);"
        ));
        assert!(css.contains("inset 0 1px 1px rgba(255, 255, 255, 0.26)"));
        assert!(css.contains("backdrop-filter: blur(8px);"));
        assert!(css.contains("color-mix(in oklab, var(--hc-text) 6%, transparent)"));
        assert!(css.contains(":focus-visible"));
        assert!(css.contains("animation: aeon-shell-rise"));
        assert!(css.contains("animation: aeon-toast-in"));
        assert_eq!(hex_to_rgb_channels("#0a3d22"), "10, 61, 34");
        assert_eq!(hex_to_rgb_channels("oops"), "87, 255, 151");
    }

    #[test]
    fn action_bar_dropdowns_logos_and_collectables_theme_invariants() {
        let css = build_theme_override_css(&ResolvedTheme::dark_handcash());
        // Multi-stop obsidian 3D gradient + painted inset rim highlight via aeon-native 0.2.1
        assert!(css.contains("--hc-select-3d: linear-gradient(180deg, #27272b"));
        assert!(css.contains("inset 0 1px 0 rgba(255, 255, 255, 0.14)"));
        // Inverted action bar pill: outer pill carries 3D track, label+selected transparent, unselected caps rounded
        assert!(css.contains("--wallet-nav-pill-radius: calc(var(--radius, 0.5rem) * 1.75);"));
        assert!(css.contains("--hc-unselected-plate: #000000;"));
        assert!(css.contains("--hc-nav-unselected: #000000;"));
        assert!(css.contains("--wallet-nav-unselected: #000000;"));
        assert!(HANDCASH_CSS.contains("--hc-unselected-plate: #000000;"));
        assert!(!LAYOUT_COMPACT_CSS.contains(".wallet-nav-tab:not([data-selected]):not([aria-selected='true']):not(.is-active),\nhtml[data-aeon-mode='dark']"));
        assert!(css.contains("border-top-left-radius: calc(var(--wallet-nav-pill-radius) - 2px);"));
        assert!(css.contains("border-top-right-radius: calc(var(--wallet-nav-pill-radius) - 2px);"));
        assert!(css.contains(".wallet-nav-titlebar-label,\n.wallet-nav-titlebar-pill .wallet-nav-titlebar-crumbs"));
        // Dropdowns are pure black and preserve existing option border-radius (no border-radius: 0 !important)
        assert!(css.contains("background-color: #000000;"));
        assert!(!css.contains("border-radius: 0 !important;"));
        // Ticker coin-trigger stays in normal flow (overrides handcash.css position:absolute)
        assert!(css.contains("[data-aeon-scope=\"what-is-bsv\"] button.bsv-asset-trigger[data-aeon-part=\"coin-trigger\"]"));
        assert!(css.contains("position: relative;\n  inset: auto;"));
        // Status pill uses a real hidden sizer span (so aeon-native without ::before never collapses to 0px)
        assert!(css.contains(".status-pill > .status-pill-sizer {\n  visibility: hidden;\n  grid-column: 2;\n  grid-row: 1;"));
        // Status pill carousel keeps grid-cell width (0/100%) and disables CSS keyframes collision
        assert!(css.contains(".status-pill [data-aeon-scope=\"text-overflow\"] {\n  display: inline-flex;\n  align-items: center;\n  grid-column: 2;\n  grid-row: 1;\n  width: 0;\n  min-width: 100%;"));
        assert!(css.contains("animation: none;"));
        // BSV logo uses object-fit: contain (not cover)
        assert!(css.contains(".bsv-logo {\n  display: block;\n  border-radius: 0;\n  object-fit: contain;"));
        // Collectables tiles always have a visible surface and disable container-type in aeon-native
        assert!(css.contains("container-type: normal;"));
        assert!(css.contains(".collectable-media-fallback {\n  position: absolute;"));
        // Collectables issuer shelf triggers keep all 3 columns (avatar/facepile, body, indicator)
        assert!(css.contains(".collect-collection-trigger {\n  display: grid;\n  width: 100%;\n  align-items: center;\n  grid-template-columns: auto minmax(0, 1fr) auto;"));
        assert!(css.contains(".collect-issuer-icon {\n  display: block;\n  width: 40px;\n  height: 40px;"));
        assert!(css.contains(".collect-facepile-face > img {\n  display: block;\n  width: 36px;\n  height: 36px;"));
        assert!(css.contains("[data-aeon-scope=\"collectables\"] .collection-grid.collectables-grid,"));
        // UI/layout fixes: left-aligned ticker dropdown, consistent section label zone, compact ticker between hero and nav, no duplicate mobile heading
        assert!(css.contains("[data-aeon-scope=\"ticker-coins\"] [data-aeon-part=\"coin\"] {\n  width: 100%;\n  display: flex;\n  align-items: center;\n  justify-content: flex-start;\n  text-align: left;"));
        assert!(css.contains("[data-aeon-scope=\"ticker-coins\"] [data-aeon-part=\"copy\"] {\n  display: grid;\n  justify-items: start;\n  text-align: left;"));
        assert!(css.contains(".wallet-nav-titlebar-label-sizer {"));
        assert!(css.contains(".wallet-hero {\n    order: 1;"));
        assert!(css.contains(".wallet-nav-shell {\n    order: 3;\n  }\n  .compact-only-ticker {\n    display: block !important;\n    order: 2;"));
        assert!(css.contains(".wallet-nav-titlebar:not([data-has-crumbs]) {\n    display: none !important;\n  }"));
        assert!(css.contains(".nav-child-body .connected-panel-head:not(.nav-breadcrumb-head) > h2 {\n    display: none;\n  }"));
        // Shared TS CSS (mobile + compact): ticker in middle row (order: 2), wallet-nav-shell in bottom row (order: 3)
        let ticker_block = HANDCASH_CSS
            .split("[data-aeon-scope='what-is-bsv'][data-aeon-shell='compact'] {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("compact ticker block in handcash.css");
        assert!(ticker_block.contains("order: 2;"), "mobile/compact ticker must sit in middle row (order: 2)");
        let nav_block = LAYOUT_COMPACT_CSS
            .split("html:is(.platform-mobile, .layout-compact) .wallet-nav-shell {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("compact wallet-nav-shell block in layout-compact.css");
        assert!(nav_block.contains("order: 3;"), "mobile/compact wallet-nav-shell must sit in bottom row (order: 3)");
        // Rust DOM order also places compact-only-ticker between hero and wallet-nav-shell
        let dash_rs = include_str!("ui/dashboard.rs");
        let ticker_pos = dash_rs.find("class: \"compact-only-ticker\"").expect("compact-only-ticker in dashboard.rs");
        let nav_pos = dash_rs.find("class: \"wallet-nav-shell panel\"").expect("wallet-nav-shell in dashboard.rs");
        assert!(ticker_pos < nav_pos, "compact-only-ticker must precede wallet-nav-shell in DOM order");
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn brand_name_matches_ts_syncopate_wordmark_parity() {
        use dioxus::prelude::*;
        register_bundled_fonts();

        fn brand_fixture() -> Element {
            let css = crate::css_scope::scope_html_css(&format!(
                "{AEON_ELECTRON_CSS}\n{HANDCASH_CSS}\n{LAYOUT_COMPACT_CSS}"
            ));
            let ov = build_theme_override_css(&ResolvedTheme::dark_handcash());
            rsx! {
                style { "{css}" }
                style { "{ov}" }
                div { class: "hc-root", "data-hc": "", "data-aeon-theme": "handcash", "data-aeon-mode": "dark",
                    header { class: "titlebar aeon-titlebar",
                        crate::ui::BrandLogo { size: 28, show_wordmark: true }
                    }
                }
            }
        }

        let session = aeon_native::AeonNativeSession::new(brand_fixture, 1120.0, 200.0);
        let node = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == "brand-name")))
            .expect("brand-name node");
        let ln = session.layout.nodes.get(&node.id).expect("brand-name layout");
        let s = &ln.style;
        assert!(
            s.font_family.as_deref().is_some_and(|f| f.contains("Syncopate")),
            "expected Syncopate font-family, got {:?}",
            s.font_family
        );
        assert!((s.font_size - 16.0).abs() < 0.1, "expected 16px, got {}", s.font_size);
        assert!((s.font_weight.as_f32() - 700.0).abs() < 1.0, "expected weight 700, got {}", s.font_weight.as_f32());
        assert_eq!(s.text_transform, aeon_native::style::TextTransform::Uppercase);
        assert!(
            (s.letter_spacing - 0.96).abs() < 0.05,
            "expected 0.06em (0.96px) letter-spacing, got {}",
            s.letter_spacing
        );
        // Syncopate Bold uppercase HANDCASH at 16px + 0.06em tracking is wide (~140-175px vs ~85px system sans).
        assert!(
            ln.abs_rect.width > 125.0,
            "expected wide Syncopate Bold wordmark (>125px), got {}px",
            ln.abs_rect.width
        );
    }

    #[test]
    fn light_mode_theme_parity_invariants() {
        let light = ResolvedTheme::light_handcash();
        assert_eq!(light.border, "#e4e8e4");
        let css = build_theme_override_css(&light);

        // Complete light-mode token parity with src/styles/handcash.css & HANDCASH_LIGHT_PALETTE
        for token in [
            "--hc-surface-raised: #f3f5f3;",
            "--hc-nav-selected-ink: #141814;",
            "--hc-select-3d-bg: #e6eae7;",
            "--hc-accent-ink: #ffffff;",
            "--hc-positive: var(--hc-accent-deep);",
            "--hc-fail: #b91c1c;",
            "--hc-info: #1d4ed8;",
            "--hc-gold: #9a6700;",
            "--hc-gold-soft: #8a5b0a;",
            "--hc-claimed: #9a6700;",
        ] {
            assert!(css.contains(token), "light theme override missing token: {token}");
        }

        // Soft paper shadow instead of dark-mode shadow
        assert!(css.contains("0 1px 2px 0 rgba(20, 24, 20, 0.08)"));

        // Light-mode component overrides for borders, surfaces, and contrast inks
        for rule in [
            "color: var(--hc-accent-ink, #060a08);",
            "[data-aeon-mode=\"light\"] .wallet-actions [data-aeon-scope=\"button\"][data-aeon-part=\"root\"].btn {",
            "[data-aeon-mode=\"light\"] .collectable-select-box {",
            "[data-aeon-mode=\"light\"] .collectables-sort-group {",
            "[data-aeon-mode=\"light\"] .collect-facepile-face {",
            "[data-aeon-mode=\"light\"] .collectables-grid .collectable-card-actions .collectable-send-btn {",
            "[data-aeon-mode=\"light\"] .permission-backdrop {",
        ] {
            assert!(css.contains(rule), "light theme override missing rule: {rule}");
        }

        // No dark-only hover fallback left on collect-collection-trigger
        assert!(!css.contains("rgb(255 255 255 / 4%)"));
        // Shared CSS light-mode parity checks
        assert!(HANDCASH_CSS.contains("html[data-aeon-mode='light'] .wallet-account-option:hover"));
        assert!(HANDCASH_CSS.contains("html[data-aeon-mode='light'] .chat-shell.chat-shell--fullscreen"));
        assert!(HANDCASH_CSS.contains("html[data-aeon-mode='light'] .chat-bubble.is-card"));
        assert!(HANDCASH_CSS.contains("html[data-aeon-mode='light'] .handle-verified-badge"));
        assert!(!HANDCASH_CSS.contains("border: 1px solid rgb(255 255 255 / 8%)"));
    }
}
