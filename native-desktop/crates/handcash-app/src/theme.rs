// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Exact 1:1 HandCash stylesheet & Omarchy theme token parity with
//! `src/main.tsx`, `src/styles/handcash.css`, `src/styles/layout-compact.css`,
//! `src/wallet/handcashTheme.ts`, and `src/wallet/omarchyTheme.ts`.

use aeon_ui::{
    aeon_css_layers, emit_theme_tokens_css, install_native_popups, AeonMode, AeonStyleLayers,
    AeonTheme, AEON_TOKENS,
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

/// Emit base `:root`, derived `[data-aeon-theme]`, mode semantics, and HandCash palettes
/// directly from `aeon_core::tokens` without parsing unused sibling theme palettes.
fn handcash_tokens_css() -> String {
    emit_theme_tokens_css(AeonTheme::Emerald)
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
    css.push_str(&handcash_tokens_css());
    css.push('\n');
    css.push_str(&aeon_css_layers(HANDCASH_AEON_LAYERS));
    #[cfg(feature = "desktop")]
    {
        css.push('\n');
        css.push_str(&desktop_webview_css());
    }
    compact_css_lines(&css)
});

static DARK_THEME_OVERRIDE_CSS: LazyLock<std::sync::Arc<str>> = LazyLock::new(|| {
    std::sync::Arc::from(compact_css_lines(&build_theme_override_css(&ResolvedTheme::dark_handcash())))
});
static LIGHT_THEME_OVERRIDE_CSS: LazyLock<std::sync::Arc<str>> = LazyLock::new(|| {
    std::sync::Arc::from(compact_css_lines(&build_theme_override_css(&ResolvedTheme::light_handcash())))
});
static CUSTOM_THEME_OVERRIDE_CSS:
    LazyLock<std::sync::Mutex<Option<(ResolvedTheme, std::sync::Arc<str>)>>> =
    LazyLock::new(|| std::sync::Mutex::new(None));

/// Return pre-built theme override CSS without per-render formatting for dark, light, and active Omarchy themes.
pub fn cached_theme_override_css(t: &ResolvedTheme) -> std::sync::Arc<str> {
    if *t == ResolvedTheme::dark_handcash() {
        std::sync::Arc::clone(&DARK_THEME_OVERRIDE_CSS)
    } else if *t == ResolvedTheme::light_handcash() {
        std::sync::Arc::clone(&LIGHT_THEME_OVERRIDE_CSS)
    } else {
        let mut slot = CUSTOM_THEME_OVERRIDE_CSS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((cached_theme, css)) = slot.as_ref() {
            if cached_theme == t {
                return std::sync::Arc::clone(css);
            }
        }
        let built: std::sync::Arc<str> =
            std::sync::Arc::from(compact_css_lines(&build_theme_override_css(t)));
        *slot = Some((t.clone(), std::sync::Arc::clone(&built)));
        built
    }
}

/// Static `<head>` payload injected once into `dioxus/desktop` via
/// `Config::with_custom_head`, avoiding per-render VDOM diffing and IPC
/// re-transmission of ~760 KB of static CSS and fonts on every re-render.
#[cfg(feature = "desktop")]
pub fn desktop_custom_head() -> String {
    let aeon_css: &str = &HANDCASH_AEON_CSS;
    let scoped_sheets: &str = &crate::css_scope::SCOPED_SHEETS;
    let mut head = String::with_capacity(aeon_css.len() + scoped_sheets.len() + 512);
    head.push_str(
        r#"<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Archivo:wght@400;500;600;700&family=Syncopate:wght@700&display=swap">"#,
    );
    head.push('\n');
    head.push_str(r#"<style data-aeon-default-styles="included">"#);
    head.push_str(aeon_css);
    head.push_str("</style>\n<style data-hc-scoped-sheets=\"included\">");
    head.push_str(scoped_sheets);
    head.push_str("</style>\n");
    head
}

/// HandCash root theme provider backed by Aeon UI P1 modular CSS layers (`HANDCASH_AEON_LAYERS`).
#[component]
pub fn HandCashThemeProvider(mode: AeonMode, children: Element) -> Element {
    use_effect(install_native_popups);
    #[cfg(feature = "desktop")]
    use_effect(install_handcash_overlays);
    rsx! {
        if !cfg!(feature = "desktop") {
            style { "data-aeon-default-styles": "included", "{HANDCASH_AEON_CSS.as_str()}" }
        }
        div {
            "data-aeon-theme": "handcash",
            "data-aeon-mode": mode.as_str(),
            {children}
        }
    }
}

/// Desktop shell fill-height & titlebar drag chrome (tokens, chrome, layout, and component layers
/// are provided via `aeon-ui 0.5.6` `HANDCASH_AEON_LAYERS`).
pub const AEON_ELECTRON_CSS: &str =
    include_str!("../assets/styles/electron.css");

/// The real HandCash Desktop stylesheets — bundled in native-desktop assets and rendered natively by aeon-native.
pub const HANDCASH_CSS: &str = include_str!("../assets/styles/handcash.css");
pub const LAYOUT_COMPACT_CSS: &str = include_str!("../assets/styles/layout-compact.css");

/// Bundled Syncopate Bold (Apache-2.0) — the exact display typeface loaded in `index.html`
/// for `.brand-name` (`--hc-display`).
#[cfg(any(feature = "aeon", feature = "desktop"))]
const SYNCOPATE_BOLD_TTF: &[u8] = include_bytes!("../assets/fonts/Syncopate-Bold.ttf");

/// Lightweight Alignity-style overlay runtime for `handcash-desktop` WebView:
/// viewport-clamped fixed positioning for custom dropdowns/menus, focus handoff for
/// permission modals, and document-level Escape dismissal without animation lag.
pub const HANDCASH_OVERLAYS_JS: &str = r#"
(function () {
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  if (window.__handcashOverlaysInstalled) return;
  window.__handcashOverlaysInstalled = true;

  const MARGIN = 8;
  const GAP = 6;

  function findAnchor(menu) {
    const host = menu.closest(
      '.wallet-account-menu, .fiat-currency-menu, .ticker-coin-selector, .public-identities-head, .public-identity-actions, .public-identity-row'
    );
    if (host) {
      const trig = host.querySelector('[data-aeon-part="trigger"], button.public-identity-more');
      if (trig && trig !== menu) return trig;
    }
    let prev = menu.previousElementSibling;
    while (prev) {
      if (prev.tagName === 'BUTTON') return prev;
      const btn = prev.querySelector && prev.querySelector('[data-aeon-part="trigger"], button');
      if (btn) return btn;
      prev = prev.previousElementSibling;
    }
    return menu.parentElement;
  }

  function placeDropdown(menu) {
    if (!menu || !menu.isConnected) return;
    const anchor = findAnchor(menu);
    if (!anchor || !anchor.isConnected) return;
    const ar = anchor.getBoundingClientRect();
    if (ar.width === 0 && ar.height === 0) return;

    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const alignLeft =
      menu.classList.contains('fiat-currency-menu-dropdown') ||
      menu.classList.contains('ticker-coin-dropdown');
    const capH = menu.classList.contains('settings-fiat-dropdown')
      ? 220
      : alignLeft
        ? 320
        : 360;

    menu.style.position = 'fixed';
    menu.style.marginTop = '0px';
    menu.style.right = 'auto';
    menu.style.bottom = 'auto';
    menu.style.zIndex = '9001';

    const mr = menu.getBoundingClientRect();
    const naturalH = Math.min(menu.scrollHeight || mr.height || 220, capH);
    const spaceBelow = Math.max(0, vh - ar.bottom - GAP - MARGIN);
    const spaceAbove = Math.max(0, ar.top - GAP - MARGIN);
    const openAbove = naturalH > spaceBelow && spaceAbove > spaceBelow;
    const avail = Math.max(120, Math.floor(openAbove ? spaceAbove : spaceBelow));
    const finalH = Math.min(naturalH, avail);

    menu.style.maxHeight = Math.min(capH, avail) + 'px';

    let top = openAbove ? (ar.top - GAP - finalH) : (ar.bottom + GAP);
    top = Math.max(MARGIN, Math.min(top, vh - finalH - MARGIN));

    const w = Math.min(mr.width || 280, Math.max(160, vw - MARGIN * 2));
    let left = alignLeft ? ar.left : (ar.right - w);
    left = Math.max(MARGIN, Math.min(left, vw - w - MARGIN));

    menu.style.left = Math.round(left) + 'px';
    menu.style.top = Math.round(top) + 'px';
    menu.dataset.hcPlacement = openAbove ? 'top' : 'bottom';
  }

  function repositionAll() {
    const menus = document.querySelectorAll('.wallet-account-dropdown');
    for (let i = 0; i < menus.length; i++) {
      placeDropdown(menus[i]);
    }
  }

  const MODAL_SELECTOR = '.permission-modal, .update-prompt-modal, [data-aeon-scope="dialog"][data-aeon-part="content"]';
  const focusedModals = new WeakSet();
  let flushScheduled = false;

  function flushOverlays() {
    flushScheduled = false;
    repositionAll();
    const modal = document.querySelector(MODAL_SELECTOR);
    if (modal && !focusedModals.has(modal)) {
      focusedModals.add(modal);
      if (!modal.contains(document.activeElement)) {
        try { modal.focus({ preventScroll: true }); } catch (_) {}
      }
    }
  }

  function scheduleFlush() {
    if (flushScheduled) return;
    flushScheduled = true;
    requestAnimationFrame(flushOverlays);
  }

  const observer = new MutationObserver(function (records) {
    for (let i = 0; i < records.length; i++) {
      if (records[i].addedNodes.length > 0) {
        scheduleFlush();
        return;
      }
    }
  });

  if (document.body) {
    observer.observe(document.body, { childList: true, subtree: true });
  }

  window.addEventListener('resize', repositionAll, { passive: true });
  document.addEventListener('scroll', function (e) {
    const open = document.querySelectorAll('.wallet-account-dropdown');
    if (!open.length) return;
    for (let i = 0; i < open.length; i++) {
      if (e.target === open[i] || (e.target && open[i].contains(e.target))) return;
    }
    repositionAll();
  }, true);

  document.addEventListener('keydown', function (e) {
    if (e.key !== 'Escape' || e.defaultPrevented) return;
    const backdrop = document.querySelector(
      '.permission-backdrop[data-hc-dismiss="true"], [data-aeon-scope="dialog"][data-aeon-part="backdrop"][data-hc-dismiss="true"]'
    );
    if (backdrop) {
      e.preventDefault();
      e.stopPropagation();
      backdrop.click();
      return;
    }
    const openMenu = document.querySelector('.wallet-account-dropdown');
    if (openMenu) {
      const host = openMenu.closest('.wallet-account-menu, .fiat-currency-menu, .ticker-coin-selector, .public-identities-head');
      const target = host || openMenu;
      if (!document.activeElement || !target.contains(document.activeElement)) {
        target.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      }
    }
  }, false);
})();
"#;

#[cfg(feature = "desktop")]
fn install_handcash_overlays() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    spawn(async move {
        let _ = dioxus::document::eval(HANDCASH_OVERLAYS_JS);
    });
}

/// WebView shell CSS for `dioxus/desktop`: embeds Syncopate Bold, ensures full-bleed viewport height,
/// and applies Alignity-style snappy overlay positioning/transitions without WebKitGTK blur lag.
#[cfg(feature = "desktop")]
fn desktop_webview_css() -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(SYNCOPATE_BOLD_TTF);
    format!(
        "@font-face {{ font-family: 'Syncopate'; font-style: normal; font-weight: 700; font-display: swap; src: url('data:font/ttf;base64,{b64}') format('truetype'); }}\n\
         html, body, #main, #main > [data-aeon-theme], .hc-root {{ height: 100%; min-height: 100%; margin: 0; }}\n\
         body {{ overflow: hidden; }}\n\
         [data-aeon-scope=\"connect-permission\"][data-aeon-state=\"pending\"],\n\
         [data-aeon-scope=\"action-permission\"][data-aeon-state=\"pending\"],\n\
         .permission-backdrop {{ position: fixed; inset: 0; }}\n\
         .wallet-account-dropdown,\n\
         .permission-backdrop,\n\
         .permission-modal,\n\
         [data-aeon-scope=\"dialog\"][data-aeon-part=\"backdrop\"],\n\
         [data-aeon-scope=\"toast\"][data-aeon-part=\"root\"] {{ backdrop-filter: none !important; -webkit-backdrop-filter: none !important; }}\n\
         [data-aeon-scope=\"popover\"][data-aeon-part=\"positioner\"] {{ z-index: 9001; }}\n\
         .wallet-account-dropdown,\n\
         .chat-command-menu,\n\
         [data-aeon-scope=\"popover\"][data-aeon-part=\"content\"],\n\
         [data-aeon-scope=\"menu\"][data-aeon-part=\"content\"],\n\
         [data-aeon-scope=\"select\"][data-aeon-part=\"content\"],\n\
         [data-aeon-scope=\"tooltip\"][data-aeon-part=\"content\"] {{ animation: none !important; transition: none !important; overscroll-behavior: contain; }}\n\
         .wallet-account-caret {{ transition: transform 90ms ease; }}\n\
         .permission-backdrop,\n\
         [data-aeon-scope=\"dialog\"][data-aeon-part=\"backdrop\"] {{ animation: aeon-backdrop-in 75ms ease-out both; }}\n\
         .permission-modal,\n\
         .update-prompt-modal,\n\
         [data-aeon-scope=\"dialog\"][data-aeon-part=\"content\"] {{ max-height: calc(100vh - 32px); overflow-y: auto; overscroll-behavior: contain; pointer-events: auto; animation: aeon-shell-rise 90ms cubic-bezier(0.2, 0, 0, 1) both; }}\n\
         [data-aeon-scope=\"toast\"][data-aeon-part=\"root\"],\n\
         .screenshot-toast {{ animation: aeon-toast-in 110ms ease-out both; }}"
    )
}

/// Register bundled HandCash display fonts with `aeon-native` so Parley resolves `'Syncopate'`
/// identically in live `handcash-aeon`, headless `handcash-rsi`, mobile Android/iOS, and unit tests.
pub fn register_bundled_fonts() {
    #[cfg(feature = "aeon")]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            aeon_native::register_font_bytes(SYNCOPATE_BOLD_TTF);
            #[cfg(target_os = "android")]
            {
                for path in [
                    "/system/fonts/Roboto-Regular.ttf",
                    "/system/fonts/Roboto-Medium.ttf",
                    "/system/fonts/Roboto-Bold.ttf",
                    "/system/fonts/Roboto-Italic.ttf",
                    "/system/fonts/DroidSansMono.ttf",
                    "/system/fonts/RobotoMono-Regular.ttf",
                ] {
                    if let Ok(bytes) = std::fs::read(path) {
                        aeon_native::register_font_data(bytes);
                    }
                }
            }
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

    /// Map a `handcash_shell::omarchy_theme::read_omarchy_theme()` snapshot onto HandCash tokens,
    /// matching `src/wallet/omarchyTheme.ts` (`omarchyPalette` + `lightSurfaces`) 1:1.
    pub fn from_omarchy_snapshot(snap: &serde_json::Value) -> Option<Self> {
        if snap.get("detected").and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        let colors = snap.get("colors")?;
        let str_or = |key: &str, fallback: &str| -> String {
            colors
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback)
                .to_string()
        };
        let is_light = colors.get("mode").and_then(|v| v.as_str()) == Some("light");
        let name = str_or("name", "Omarchy");
        let background = str_or("background", if is_light { "#fafbfa" } else { "#1a1b26" });
        let dark_bg = str_or("darkBackground", &background);
        let darker_bg = str_or("darkerBackground", &background);
        let lighter_bg = str_or("lighterBackground", &background);
        let foreground = str_or("foreground", if is_light { "#1a1f1a" } else { "#a9b1d6" });
        let dark_fg = str_or("darkForeground", "#6e7687");
        let light_fg = str_or("lightForeground", if is_light { "#403e3c" } else { "#a9b1d6" });
        let bright_fg = str_or("brightForeground", if is_light { "#1a1f1a" } else { "#c0caf5" });
        let accent = str_or("accent", if is_light { "#0c8f3e" } else { "#57ff97" });
        let muted_raw = str_or("muted", "#414868");
        let selection = str_or("selection", "#292e42");
        let red = str_or("red", "#f87171");
        let green = str_or("green", if is_light { "#40a02b" } else { "#9ece6a" });

        if is_light {
            let bg = background;
            let surface = if is_light_hex(&bg) && relative_luminance(&bg) > 0.92 {
                dark_bg.clone()
            } else {
                "#ffffff".to_string()
            };
            let surface_raised = dark_bg;
            let border = if relative_luminance(&muted_raw) < 0.45 && !selection.is_empty() {
                selection.clone()
            } else {
                muted_raw
            };
            let muted = pick_muted_ink(&bg, &[&light_fg, &foreground, &dark_fg], &bright_fg, 4.5);
            let accent_dim = format!("rgba({}, 0.14)", hex_to_rgb_channels(&accent));
            Some(Self {
                mode: AeonMode::Light,
                omarchy_name: Some(name),
                bg,
                surface,
                surface_raised,
                border,
                text: bright_fg,
                muted,
                accent,
                accent_dim,
                danger: red,
                green,
                selection,
            })
        } else {
            let bg = darker_bg;
            let muted = pick_muted_ink(&bg, &[&light_fg, &foreground, &bright_fg], &bright_fg, 4.2);
            let accent_dim = format!("rgba({}, 0.18)", hex_to_rgb_channels(&accent));
            Some(Self {
                mode: AeonMode::Dark,
                omarchy_name: Some(name),
                bg,
                surface: background,
                surface_raised: lighter_bg,
                border: selection.clone(),
                text: bright_fg,
                muted,
                accent,
                accent_dim,
                danger: red,
                green,
                selection,
            })
        }
    }
}

pub fn read_resolved_theme() -> ResolvedTheme {
    let snap = omarchy_theme::read_omarchy_theme();
    if let Some(omarchy) = ResolvedTheme::from_omarchy_snapshot(&snap) {
        return omarchy;
    }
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

fn parse_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let raw = hex.trim().trim_start_matches('#');
    match raw.len() {
        3 => {
            let dup = |i: usize| -> Option<u8> {
                let d = u8::from_str_radix(raw.get(i..i + 1)?, 16).ok()?;
                Some(d * 17)
            };
            Some((dup(0)?, dup(1)?, dup(2)?))
        }
        6 | 8 => {
            let byte = |i: usize| u8::from_str_radix(raw.get(i..i + 2)?, 16).ok();
            Some((byte(0)?, byte(2)?, byte(4)?))
        }
        _ => None,
    }
}

fn channel_luminance(c: u8) -> f64 {
    let s = c as f64 / 255.0;
    if s <= 0.03928 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(hex: &str) -> f64 {
    let Some((r, g, b)) = parse_rgb(hex) else {
        return 0.0;
    };
    0.2126 * channel_luminance(r) + 0.7152 * channel_luminance(g) + 0.0722 * channel_luminance(b)
}

fn contrast_ratio(a: &str, b: &str) -> f64 {
    let l1 = relative_luminance(a);
    let l2 = relative_luminance(b);
    let hi = l1.max(l2);
    let lo = l1.min(l2);
    (hi + 0.05) / (lo + 0.05)
}

fn best_on_color<'a>(on: &str, dark: &'a str, light: &'a str) -> &'a str {
    if contrast_ratio(on, dark) >= contrast_ratio(on, light) {
        dark
    } else {
        light
    }
}

fn pick_muted_ink(bg: &str, candidates: &[&str], fallback: &str, min_ratio: f64) -> String {
    for &c in candidates {
        if !c.is_empty() && contrast_ratio(c, bg) >= min_ratio {
            return c.to_string();
        }
    }
    for &c in candidates {
        if !c.is_empty() && contrast_ratio(c, bg) >= 3.0 {
            return c.to_string();
        }
    }
    fallback.to_string()
}

fn is_light_hex(hex: &str) -> bool {
    relative_luminance(hex) > 0.55
}

fn hex_to_hsl_channels(hex: &str) -> String {
    let Some((r8, g8, b8)) = parse_rgb(hex) else {
        return "0 0% 0%".into();
    };
    let r = r8 as f64 / 255.0;
    let g = g8 as f64 / 255.0;
    let b = b8 as f64 / 255.0;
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
    let accent_hsl = hex_to_hsl_channels(&t.accent);
    let is_omarchy = t.omarchy_name.is_some();

    let dropdown_bg = if is_omarchy { t.surface.as_str() } else { "#000000" };
    let dropdown_border = if is_omarchy { "var(--hc-border)" } else { "#2c2c34" };
    let light_dropdown_bg = if is_omarchy { t.surface.as_str() } else { "#ffffff" };
    let card_bg = if is_omarchy { t.surface.as_str() } else { "#141418" };
    let card_border = if is_omarchy { "var(--hc-border)" } else { "#2b2b34" };

    let dark_extra = if is_omarchy {
        let accent_ink = best_on_color(&t.accent, &t.bg, &t.text);
        format!(
            r#"
  color-scheme: dark;
  --hc-field: {surface_raised};
  --hc-deep: {bg};
  --hc-glow: {bg};
  --hc-nav-select: {selection};
  --hc-nav-unselected: {bg};
  --hc-nav-chrome: {selection};
  --wallet-nav-select: {surface};
  --wallet-nav-unselected: {bg};
  --hc-nav-selected-ink: {text};
  --hc-select-3d-bg: {surface};
  --hc-select-3d: linear-gradient(180deg, color-mix(in srgb, {surface_raised} 92%, #ffffff) 0%, {surface} 47%, {bg} 53%, {surface} 100%);
  --hc-select-3d-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), 0 1px 2px rgba(0, 0, 0, 0.55);
  --hc-select-3d-top: color-mix(in srgb, {text} 18%, {border});
  --hc-select-3d-bottom: {bg};
  --hc-unselected-plate: {bg};
  --hc-unselected-plate-hover: color-mix(in oklab, var(--hc-text) 7%, var(--hc-unselected-plate));
  --hc-unselected-ink: {muted};
  --wallet-nav-pill-radius: calc(var(--radius, 0.5rem) * 1.75);
  --hc-sunken-soft: color-mix(in srgb, #000 28%, transparent);
  --hc-sunken: color-mix(in srgb, #000 36%, transparent);
  --hc-sunken-strong: color-mix(in srgb, #000 46%, transparent);
  --hc-hover: color-mix(in srgb, #fff 5%, transparent);
  --hc-accent-ink: {accent_ink};
  --hc-positive: {green};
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
            surface = t.surface,
            surface_raised = t.surface_raised,
            border = t.border,
            text = t.text,
            muted = t.muted,
            selection = t.selection,
            green = t.green,
            accent_ink = accent_ink,
        )
    } else {
        format!(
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
        )
    };

    let (primary_hsl, primary_fg_hsl, ring_hsl, accent_deep, mode_extra) = if t.mode == AeonMode::Light {
        if is_omarchy {
            let primary_fg_hex = best_on_color(&t.text, "#0a0a0a", "#ffffff");
            let accent_ink_hex = best_on_color(&t.accent, "#0a0a0a", "#ffffff");
            (
                fg_hsl.clone(),
                hex_to_hsl_channels(primary_fg_hex),
                accent_hsl.clone(),
                "#0a3d22",
                format!(
                    r#"
  color-scheme: light;
  --hc-brand: {green_hsl};
  --hc-glow: {bg};
  --hc-nav-select: {selection};
  --hc-nav-unselected: {surface};
  --hc-nav-chrome: {selection};
  --wallet-nav-select: {selection};
  --wallet-nav-unselected: {surface};
  --hc-nav-selected-ink: {text};
  --hc-select-3d-bg: {selection};
  --hc-select-3d: linear-gradient(180deg, color-mix(in srgb, {surface} 94%, #ffffff) 0%, {surface_raised} 47%, {selection} 53%, {surface_raised} 100%);
  --hc-select-3d-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.72), 0 1px 2px rgba(20, 24, 20, 0.10);
  --hc-select-3d-top: {surface};
  --hc-select-3d-bottom: {border};
  --hc-unselected-plate: {surface};
  --hc-unselected-plate-hover: color-mix(in oklab, var(--hc-text) 4%, var(--hc-unselected-plate));
  --hc-unselected-ink: {muted};
  --wallet-nav-pill-radius: calc(var(--radius, 0.5rem) * 1.75);
  --hc-cta: #38cb7b;
  --hc-cta-ink: #0a120e;
  --hc-sunken-soft: color-mix(in srgb, var(--hc-text) 4%, transparent);
  --hc-sunken: color-mix(in srgb, var(--hc-text) 6%, transparent);
  --hc-sunken-strong: color-mix(in srgb, var(--hc-text) 9%, transparent);
  --hc-field: {surface};
  --hc-hover: color-mix(in srgb, var(--hc-text) 5%, transparent);
  --hc-deep: {surface};
  --hc-accent-deep: #0a3d22;
  --hc-accent: {accent};
  --hc-accent-2: {accent};
  --hc-accent-dim: {accent_dim};
  --hc-accent-ink: {accent_ink};
  --hc-success: {green};
  --hc-positive: {green};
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
"#,
                    green_hsl = green_hsl,
                    bg = t.bg,
                    surface = t.surface,
                    surface_raised = t.surface_raised,
                    border = t.border,
                    text = t.text,
                    muted = t.muted,
                    selection = t.selection,
                    accent = t.accent,
                    accent_dim = t.accent_dim,
                    accent_ink = accent_ink_hex,
                    green = t.green,
                ),
            )
        } else {
            (
                fg_hsl.clone(),
                "0 0% 100%".to_string(),
                fg_hsl.clone(),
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
        }
    } else {
        let dark_primary_fg = if is_omarchy {
            hex_to_hsl_channels(best_on_color(&t.accent, &t.bg, &t.text))
        } else {
            "0 0% 8%".to_string()
        };
        (
            accent_hsl.clone(),
            dark_primary_fg,
            accent_hsl,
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
  --ring: {ring_hsl};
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
/* HandCashBrandMark bundles handcash-logo-black-green.png (black rounded squircle + neon green mark),
   so avoid double-padding in Rust while giving light mode a crisp lift matching handcash.css. */
.brand-logo-mark {{
  background: transparent;
  padding: 0;
  border-radius: var(--hc-radius);
}}
[data-aeon-mode="light"] .brand-logo-mark {{
  background: transparent;
  padding: 0;
  box-shadow: 0 1px 3px rgba(20, 24, 20, 0.22);
}}
/* Inverted navigation pill & action bar: the outer pill carries the continuous sleek obsidian 3D
   bevel so the section label/crumbs and selected tab are incorporated into one surface; unselected
   tabs sit on top as flat black plates with rounded end-caps (`calc(var(--wallet-nav-pill-radius) - 2px)`). */
.wallet-nav-titlebar-pill,
.wallet-nav-bar-track {{
  box-sizing: border-box;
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
/* Aeon TextOverflow carousel (matches handcash.css [data-aeon-scope='text-overflow']) */
[data-aeon-scope="text-overflow"] {{
  display: inline-flex;
  align-items: center;
  width: 100%;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
  vertical-align: bottom;
}}
[data-aeon-scope="text-overflow"] > [data-aeon-part="viewport"] {{
  display: flex;
  align-items: center;
  flex: 1 1 0;
  min-width: 0;
  width: 100%;
  max-width: 100%;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}}
[data-aeon-scope="text-overflow"][data-aeon-state="carousel"] > [data-aeon-part="viewport"],
[data-aeon-scope="text-overflow"][data-aeon-state="paused"] > [data-aeon-part="viewport"] {{
  text-overflow: clip;
}}
[data-aeon-scope="text-overflow"] [data-aeon-part="track"] {{
  display: inline-flex;
  align-items: center;
  flex-shrink: 0;
  gap: 0;
  width: max-content;
  max-width: none;
  white-space: nowrap;
}}
[data-aeon-scope="text-overflow"] [data-aeon-part="item"] {{
  display: inline-block;
  flex-shrink: 0;
  white-space: nowrap;
}}
[data-aeon-scope="text-overflow"][data-aeon-state="carousel"] [data-aeon-part="item"],
[data-aeon-scope="text-overflow"][data-aeon-state="paused"] [data-aeon-part="item"] {{
  padding-right: 2rem;
}}
[data-aeon-scope="text-overflow"][data-aeon-state="carousel"] [data-aeon-part="track"] {{
  animation: aeon-text-overflow-carousel var(--aeon-text-overflow-duration, 9s) linear infinite;
}}
[data-aeon-scope="text-overflow"][data-aeon-state="carousel"]:hover [data-aeon-part="track"],
[data-aeon-scope="text-overflow"][data-aeon-state="paused"] [data-aeon-part="track"] {{
  animation: aeon-text-overflow-carousel var(--aeon-text-overflow-duration, 9s) linear infinite;
  animation-play-state: paused;
}}
@keyframes aeon-text-overflow-carousel {{
  from {{ transform: translateX(0%); }}
  to {{ transform: translateX(-50%); }}
}}
@media (prefers-reduced-motion: reduce) {{
  [data-aeon-scope="text-overflow"][data-aeon-state="carousel"] [data-aeon-part="track"],
  [data-aeon-scope="text-overflow"][data-aeon-state="paused"] [data-aeon-part="track"] {{
    animation: none;
  }}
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
  /* Keep aeon-native 0.3.16's built-in text_carousels painter from painting a
     duplicate ghost copy of each already-duplicated [data-aeon-part="item"] span.
     The track itself is scrolled smoothly by AnimatedTextOverflowCarousel. */
  text-overflow: ellipsis;
}}
.status-pill [data-aeon-scope="text-overflow"] > [data-aeon-part="viewport"] {{
  display: flex;
  align-items: center;
  flex: 1 1 0;
  min-width: 0;
  width: 100%;
  max-width: 100%;
  overflow: hidden;
}}
.status-pill [data-aeon-scope="text-overflow"] [data-aeon-part="track"] {{
  display: inline-flex;
  align-items: center;
  flex-shrink: 0;
  gap: 0;
  width: max-content;
  max-width: none;
  white-space: nowrap;
}}
.status-pill [data-aeon-scope="text-overflow"] [data-aeon-part="item"] {{
  display: inline-block;
  flex-shrink: 0;
  white-space: nowrap;
}}
.status-pill [data-aeon-scope="text-overflow"][data-aeon-state="carousel"] [data-aeon-part="item"],
.status-pill [data-aeon-scope="text-overflow"][data-aeon-state="paused"] [data-aeon-part="item"] {{
  padding-right: 24px;
}}
/* Constrain text inputs and textareas so they never overflow their containers */
.field,
.password-field {{
  width: 100%;
  min-width: 0;
  grid-template-columns: minmax(0, 1fr);
}}
input:not([type="checkbox"]):not([type="radio"]),
textarea,
.field-input {{
  box-sizing: border-box;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
}}
.field-input {{
  display: block;
  width: 100%;
  border-radius: var(--hc-radius);
  border: 1px solid hsl(var(--input));
  background: hsl(var(--secondary));
  color: var(--hc-text);
  padding: var(--hc-space-3) var(--hc-space-4);
  font-family: var(--hc-font);
  font-size: var(--hc-text-md);
  outline: none;
}}
.field-input:focus {{
  border-color: hsl(var(--primary) / 0.55);
  box-shadow: 0 0 0 3px hsl(var(--primary) / 0.15);
}}
.actions {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
}}
[data-aeon-scope="connected-apps"] .nav-section-scroll-body {{
  padding: 0;
}}
[data-aeon-scope="app-launcher"] {{
  margin: 0;
  padding: 0;
  align-items: start;
  justify-content: start;
  gap: 10px;
}}
[data-aeon-scope="app-launcher"] [data-aeon-part="cell"] {{
  height: 72px;
  max-height: 72px;
  overflow: hidden;
}}
[data-aeon-scope="app-launcher"] [data-aeon-part="panel"] {{
  height: 72px;
  max-height: 72px;
  min-height: 0;
  padding: 6px 10px;
}}
[data-aeon-scope="app-launcher"] [data-aeon-part="label"] {{
  display: flex;
  align-items: center;
  width: 100%;
  min-width: 0;
}}
[data-aeon-scope="app-launcher"] [data-aeon-part="tile"] {{
  margin: 0;
  padding: 0;
  overflow: hidden;
  border: 0;
  background: transparent;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0;
}}
.app-launcher-icon-frame {{
  display: flex;
  align-items: center;
  justify-content: center;
  width: 52px;
  height: 52px;
  flex: 0 0 52px;
  border-radius: var(--hc-radius);
  overflow: hidden;
}}
.app-launcher-icon-frame > .app-avatar,
.app-launcher-icon-frame > .app-launcher-glyph,
[data-aeon-scope="app-launcher"] [data-aeon-part="tile"] > .app-avatar,
[data-aeon-scope="app-launcher"] [data-aeon-part="tile"] > .app-launcher-glyph {{
  width: 100%;
  height: 100%;
  margin: 0;
  border-radius: var(--hc-radius);
  flex: 0 0 auto;
}}
.app-launcher-tile-label {{
  display: block;
  width: 100%;
  max-width: 100%;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  text-align: center;
  font-size: var(--hc-text-xs);
  font-weight: 500;
  line-height: 1.25;
}}
.app-launcher-label-text {{
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}}
.app-launcher-identity-pill {{
  align-self: flex-start;
  max-width: 100%;
}}
[data-aeon-scope="app-launcher"] [data-aeon-part="panel"] > .app-launcher-icon-frame,
[data-aeon-scope="app-launcher"] [data-aeon-part="panel"] > .app-avatar,
[data-aeon-scope="app-launcher"] [data-aeon-part="panel"] > .app-launcher-glyph {{
  width: 52px;
  height: 52px;
  margin: 0;
  border-radius: var(--hc-radius);
  justify-self: center;
  align-self: center;
}}
.app-avatar[data-aeon-state="loading"],
.app-avatar[data-aeon-state="fallback"] {{
  background: #333333;
}}
.app-avatar-fallback {{
  color: #f5f5f5;
}}
/* Docked WalletActionBar slots inside the unified pill */
.wallet-action-bar.wallet-action-bar--nav {{
  display: flex;
  flex-direction: row;
  align-items: stretch;
  width: 100%;
  height: 100%;
}}
.wallet-nav-titlebar-tabs[data-permission] .wallet-action-bar.wallet-action-bar--nav {{
  display: inline-flex;
  flex: 0 0 auto;
  width: auto;
  height: 100%;
}}
.wallet-action-slot {{
  display: flex;
  flex: 1 1 0;
  min-width: 0;
}}
.wallet-nav-titlebar-tabs[data-permission] .wallet-action-slot {{
  flex: 0 0 auto;
  width: auto;
}}
.wallet-nav-titlebar-tabs[data-permission] .wallet-nav-tab {{
  display: inline-flex;
  flex-direction: row;
  align-items: center;
  justify-content: center;
  gap: 6px;
  width: auto;
  min-width: 0;
  height: 100%;
  padding: 0 11px;
  white-space: nowrap;
}}
.wallet-nav-titlebar-tabs[data-permission] .wallet-nav-tab-icon {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: auto;
  flex-shrink: 0;
}}
.wallet-nav-titlebar-tabs[data-permission] .wallet-nav-tab-label {{
  display: none !important;
}}
.wallet-nav-titlebar-tabs[data-permission] .wallet-nav-tab-label-short {{
  display: inline !important;
  font-family: var(--hc-display);
  font-size: 9px;
  font-weight: 700;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  line-height: 1;
  white-space: nowrap;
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
  min-width: 0;
  height: 100%;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  box-sizing: border-box;
}}
/* Compact/Mobile responsive layout (`<= {compact_bp}px`, matching `shell.rs`, `css_scope.rs`, and `handcash.css`) */
@media (min-width: {wide_bp}px) {{
  .dashboard {{
    display: grid;
    grid-template-columns: minmax(0, 1fr) 320px;
  }}
  .dashboard-main {{
    min-width: 0;
  }}
  .wallet-hero-main {{
    display: flex;
    flex-direction: row;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    width: 100%;
    min-width: 0;
  }}
  .dashboard-side {{
    width: 320px;
    max-width: 320px;
    min-width: 0;
  }}
  .wallet-nav-stage .connected-panel-head:not(.nav-breadcrumb-head) {{
    display: none !important;
  }}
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
    padding: 10px 12px 0 !important;
  }}
  .dashboard {{
    display: flex !important;
    flex-direction: column !important;
    grid-template-columns: minmax(0, 1fr) !important;
    gap: 10px !important;
  }}
  .dashboard-main {{
    flex: 1 1 0 !important;
    min-height: 0 !important;
    width: 100% !important;
    display: flex !important;
    flex-direction: column !important;
    gap: 10px !important;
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
    padding: 0;
    border: 0;
    background: transparent;
  }}
  .wallet-nav-bar-track {{
    display: flex;
    flex-direction: row;
    align-items: stretch;
    box-sizing: border-box;
    width: 100%;
    min-height: 46px;
    border-radius: var(--wallet-nav-pill-radius);
    overflow: hidden;
  }}
  .wallet-nav-bar-track .wallet-nav-tab {{
    flex: 1 1 0;
    min-width: 0;
    min-height: 38px;
    display: inline-flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 2px;
    padding: 6px 2px;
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
/* Small-phone overrides (`<= 400px`, `<= 360px`, `<= 340px`) for 390px, 360px, and 320px viewports. */
@media (max-width: 400px) {{
  .stage {{
    padding: 10px 12px 0 !important;
  }}
  .app-shell[data-aeon-scope="appShell"] > .titlebar.aeon-titlebar,
  .app-shell[data-aeon-scope="app"] > .titlebar.aeon-titlebar {{
    padding-left: 8px;
    padding-right: 8px;
    gap: 6px;
  }}
  .titlebar .brand-name {{
    font-size: 12px;
    letter-spacing: 0.04em;
  }}
  .titlebar-end {{
    gap: 4px;
    min-width: 0;
  }}
  .wallet-actions {{
    gap: 6px !important;
  }}
  .wallet-actions .btn {{
    min-width: 0 !important;
    padding: 8px 6px !important;
    gap: 4px !important;
  }}
  .wallet-action-label {{
    font-size: 11px !important;
    letter-spacing: 0.03em !important;
  }}
  .identity-hero {{
    flex-direction: column;
    align-items: center;
  }}
  .identity-meta {{
    width: 100%;
    align-items: stretch;
  }}
  .identity-card {{
    padding: 10px;
    gap: 8px;
  }}
  .identity-list {{
    grid-template-columns: minmax(0, 1fr);
  }}
  .bsv-slide--compact {{
    gap: 8px !important;
  }}
  .bsv-slide--compact > .bsv-asset-row {{
    flex: 1 1 auto;
    min-width: 0;
  }}
}}
@media (max-width: 360px) {{
  .titlebar-action-btn {{
    width: 30px;
    height: 30px;
  }}
  .bsv-spark--compact {{
    display: none !important;
  }}
  .what-is-bsv--compact {{
    padding: 8px 10px 6px !important;
  }}
  [data-aeon-scope="swap"] [data-aeon-part="leg"] {{
    padding: 10px;
  }}
  [data-aeon-scope="swap"] [data-aeon-part="review"] dl,
  [data-aeon-scope="swap-offers"] [data-aeon-part="review"] dl,
  [data-aeon-scope="swap-summary"] {{
    grid-template-columns: minmax(0, 1fr);
  }}
}}
@media (max-width: 340px) {{
  .titlebar .brand-name {{
    font-size: 11px;
    letter-spacing: 0.02em;
  }}
  .wallet-actions {{
    gap: 4px !important;
  }}
  .wallet-actions .btn svg {{
    width: 16px !important;
    height: 16px !important;
  }}
  .wallet-action-label {{
    font-size: 10px !important;
    letter-spacing: 0.02em !important;
  }}
}}
/* Mobile compact ticker strip & attached coin selector inside `WhatIsBsvPanel` */
.what-is-bsv--compact {{
  padding: 10px 14px !important;
  min-height: 0 !important;
  height: auto !important;
}}
.what-is-bsv--compact .bsv-carousel-frame {{
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  width: 100%;
}}
.bsv-slide--compact {{
  display: flex !important;
  flex-direction: row !important;
  align-items: center !important;
  justify-content: space-between !important;
  gap: 10px !important;
  width: 100%;
  min-width: 0;
  cursor: pointer;
}}
.bsv-slide--compact > .bsv-asset-row {{
  flex: 0 1 auto;
  min-width: 0;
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
.bsv-logo-btn {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  overflow: visible;
  border-radius: 0;
}}
.bsv-logo-stack {{
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  flex-shrink: 0;
  overflow: visible;
  border-radius: 0;
}}
.bsv-logo {{
  display: block;
  border-radius: 0;
  object-fit: contain;
  user-select: none;
  max-width: 100%;
  max-height: 100%;
  flex-shrink: 0;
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
  overscroll-behavior: contain;
  padding: 6px;
  background-color: {dropdown_bg};
  background-image: none;
  border: 1.5px solid {dropdown_border};
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), 0 12px 32px rgba(0, 0, 0, 0.85);
  animation: none;
}}
[data-aeon-mode="light"] .wallet-account-dropdown {{
  background-color: {light_dropdown_bg};
  border-color: var(--hc-border);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.8), 0 10px 28px rgba(20, 24, 20, 0.14);
}}
.wallet-nav-titlebar {{
  position: relative;
  z-index: 20;
  overflow: visible;
}}
.wallet-nav-titlebar-actions,
.wallet-nav-actions-pill {{
  overflow: visible;
}}
.top-bar-popover,
.panel-search-popover {{
  position: relative;
  display: inline-flex;
  align-items: stretch;
  flex-shrink: 0;
}}
.wallet-nav-actions-pill .top-bar-popover,
.wallet-nav-actions-pill .panel-search-popover {{
  align-self: stretch;
  height: 100%;
}}
.wallet-nav-actions-pill .top-bar-popover > .wallet-nav-chrome-btn,
.wallet-nav-actions-pill .panel-search-popover > .wallet-nav-chrome-btn {{
  align-self: stretch;
  flex-shrink: 0;
  height: 100%;
}}
[data-aeon-scope="popover"][data-aeon-part="content"],
.panel-search-popover-content {{
  position: absolute;
  top: 100%;
  margin-top: 6px;
  right: 0;
  left: auto;
  z-index: 120;
  width: 300px;
  max-width: calc(100vw - 32px);
  padding: 10px;
  box-sizing: border-box;
  display: flex;
  flex-direction: column;
  gap: 8px;
  background-color: {dropdown_bg};
  border: 1.5px solid {dropdown_border};
  border-radius: var(--hc-radius);
  color: var(--hc-text);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), 0 12px 32px rgba(0, 0, 0, 0.85);
  overscroll-behavior: contain;
  animation: none;
}}
[data-aeon-mode="light"] [data-aeon-scope="popover"][data-aeon-part="content"],
[data-aeon-mode="light"] .panel-search-popover-content {{
  background-color: {light_dropdown_bg};
  border-color: var(--hc-border);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.8), 0 10px 28px rgba(20, 24, 20, 0.14);
}}
.panel-search-popover-content {{
  padding: 0;
  gap: 0;
  border: 1px solid {dropdown_border};
  overflow: hidden;
}}
.panel-search-popover-content:focus-within {{
  border-color: var(--hc-accent);
}}
.panel-search-popover-content .panel-filter,
.panel-search-popover-content .apps-search {{
  margin: 0;
  gap: 0;
}}
.panel-search-popover-content .search-field input {{
  height: 40px;
  min-height: 40px;
  padding: 0 36px;
  border: 0;
  border-radius: 0;
  background: transparent;
}}
.panel-search-popover-content .search-field input:focus {{
  outline: none;
  border-color: transparent;
}}
.panel-search-popover-content .panel-filter-suggestions {{
  position: static;
  margin-top: 0;
  max-height: 220px;
  overflow: auto;
  border: 0;
  border-top: 1px solid var(--hc-border);
  border-radius: 0;
  box-shadow: none;
  background: transparent;
}}
.panel-search-popover-content .apps-search-open {{
  margin-top: 0;
  border-top: 1px solid var(--hc-border);
}}
.search-field [data-aeon-part="mark"] {{
  top: 50%;
  transform: translateY(-50%);
  z-index: 1;
}}
.search-field [data-aeon-part="clear"] {{
  top: 50%;
  transform: translateY(-50%);
  z-index: 1;
}}
[data-aeon-scope="tooltip"][data-aeon-part="content"],
[data-aeon-scope="tooltip"][data-aeon-part="content"][data-aeon-native-popup="true"] {{
  background-color: {dropdown_bg};
  border: 1px solid {dropdown_border};
  border-radius: var(--hc-radius-sm, 6px);
  color: var(--hc-text);
  font-family: var(--hc-font);
  box-shadow: 0 6px 18px rgba(0, 0, 0, 0.72);
  animation: none;
}}
[data-aeon-mode="light"] [data-aeon-scope="tooltip"][data-aeon-part="content"],
[data-aeon-mode="light"] [data-aeon-scope="tooltip"][data-aeon-part="content"][data-aeon-native-popup="true"] {{
  background-color: {light_dropdown_bg};
  border-color: var(--hc-border);
  color: var(--hc-text);
  box-shadow: 0 6px 18px rgba(20, 24, 20, 0.14);
}}
[data-aeon-scope="select"][data-aeon-part="content"][data-aeon-native-popup="true"] {{
  background-color: {dropdown_bg};
  border: 1.5px solid {dropdown_border};
  border-radius: var(--hc-radius);
  color: var(--hc-text);
  font-family: var(--hc-font);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), 0 12px 32px rgba(0, 0, 0, 0.85);
  animation: none;
}}
[data-aeon-mode="light"] [data-aeon-scope="select"][data-aeon-part="content"][data-aeon-native-popup="true"] {{
  background-color: {light_dropdown_bg};
  border-color: var(--hc-border);
  color: var(--hc-text);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.8), 0 10px 28px rgba(20, 24, 20, 0.14);
}}
[data-aeon-scope="select"][data-aeon-part="item"][data-aeon-native-popup="true"]:hover,
[data-aeon-scope="select"][data-aeon-part="item"][data-aeon-native-popup="true"][data-highlighted] {{
  background-color: var(--hc-hover);
  color: var(--hc-text);
}}
[data-aeon-scope="select"][data-aeon-part="item"][data-aeon-native-popup="true"][data-aeon-state="selected"] {{
  background-color: var(--hc-select-3d-bg);
  color: var(--hc-accent);
}}
.wallet-account-dropdown.fiat-currency-menu-dropdown,
.wallet-account-dropdown.ticker-coin-dropdown {{
  left: 0;
  right: auto;
  width: min(260px, calc(100vw - 24px));
  min-width: 0;
  max-width: calc(100vw - 24px);
  max-height: min(320px, calc(100vh - 140px));
  overflow: hidden;
  display: flex;
  flex-direction: column;
  z-index: 100;
}}
.wallet-account-dropdown.fiat-currency-menu-dropdown > .wallet-account-list,
.wallet-account-dropdown.ticker-coin-dropdown > .wallet-account-list,
.wallet-account-dropdown.settings-fiat-dropdown > .wallet-account-list {{
  flex: 1 1 auto;
  min-height: 0;
  max-height: 240px;
  overflow-y: auto;
  overscroll-behavior: contain;
}}
.wallet-account-dropdown.settings-fiat-dropdown {{
  top: 100%;
  bottom: auto;
  margin-top: 6px;
  margin-bottom: 0;
  right: 0;
  left: auto;
  width: min(260px, calc(100vw - 24px));
  min-width: 0;
  max-width: calc(100vw - 24px);
  max-height: min(320px, calc(100vh - 140px));
  overflow: hidden;
  display: flex;
  flex-direction: column;
  z-index: 120;
}}
.wallet-account-dropdown.identity-more-dropdown,
.wallet-account-dropdown.identity-row-dropdown {{
  top: auto;
  bottom: 100%;
  margin-top: 0;
  margin-bottom: 6px;
  right: 0;
  left: auto;
  max-height: 260px;
  overflow-y: auto;
  z-index: 120;
}}
.wallet-account-dropdown.identity-more-dropdown,
.wallet-account-dropdown.identity-row-dropdown {{
  width: 220px;
  min-width: 220px;
  padding: 6px;
}}
.hc-root[data-hc] .wallet-account-menu.settings-fiat-menu,
.wallet-account-menu.settings-fiat-menu {{
  flex: 0 0 auto;
  width: auto;
}}
.hc-root[data-hc] .wallet-hero-identity.settings-fiat-trigger,
.settings-fiat-trigger {{
  flex: 0 0 auto;
  width: auto;
  gap: 6px;
  padding: 0 8px 0 6px;
}}
.hc-root[data-hc] .wallet-hero-identity.settings-fiat-trigger > span.settings-fiat-flag,
.settings-fiat-trigger .settings-fiat-flag {{
  flex: 0 0 auto;
  width: 20px;
  min-width: 20px;
  max-width: 20px;
  height: 20px;
}}
.hc-root[data-hc] .wallet-hero-identity.settings-fiat-trigger > span:not(.settings-fiat-flag),
.settings-fiat-trigger > span:not(.settings-fiat-flag) {{
  flex: 0 0 auto;
}}
.settings-group.is-menu-open,
.settings-fiat-row {{
  position: relative;
}}
.settings-group.is-menu-open,
.settings-fiat-row.is-menu-open {{
  z-index: 50;
}}
.settings-sfx-toggle {{
  padding: 4px 10px;
  min-width: 52px;
}}
.send-stage-edit {{
  overflow-y: auto;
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
  color: var(--hc-nav-selected-ink, #fafafa);
}}
[data-aeon-mode="light"] .wallet-account-option.is-selected,
[data-aeon-mode="light"] .wallet-account-option[aria-selected="true"],
[data-aeon-mode="light"] .wallet-account-option[data-aeon-state="selected"],
[data-aeon-mode="light"] [data-aeon-scope="ticker-coins"] [data-aeon-part="coin"][data-aeon-state="selected"],
[data-aeon-mode="light"] [data-aeon-scope="ticker-coins"] [data-aeon-part="coin"][aria-selected="true"] {{
  border-color: var(--hc-border);
  border-top-color: var(--hc-select-3d-top);
  border-bottom-color: var(--hc-select-3d-bottom);
  color: var(--hc-nav-selected-ink, #141814);
}}
.what-is-bsv[data-aeon-state="choosing"] {{
  gap: 0;
  overflow: hidden;
}}
[data-aeon-scope="ticker-coins"] {{
  width: 100%;
  height: 100%;
  max-height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  align-items: stretch;
  text-align: left;
  background-color: {dropdown_bg};
  padding: 0 10px 0 0;
  box-sizing: border-box;
  overflow-y: auto;
  scrollbar-width: thin;
  overscroll-behavior: contain;
}}
[data-aeon-mode="light"] [data-aeon-scope="ticker-coins"] {{
  background-color: {light_dropdown_bg};
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="list"] {{
  width: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin: 0;
  padding: 0;
  list-style: none;
  justify-items: stretch;
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="list"] > li {{
  width: 100%;
  flex-shrink: 0;
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="coin"] {{
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: flex-start;
  text-align: left;
  gap: 8px;
  min-height: 36px;
  padding: 5px 10px;
  box-sizing: border-box;
  border: 1px solid transparent;
  border-radius: var(--hc-ticker-select-radius, 8px);
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="copy"] {{
  display: grid;
  justify-items: start;
  text-align: left;
  gap: 0;
  flex: 1 1 auto;
  min-width: 0;
  line-height: 1.2;
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="label"] {{
  line-height: 1.2;
}}
[data-aeon-scope="ticker-coins"] [data-aeon-part="description"] {{
  line-height: 1.2;
}}
[data-aeon-scope="ticker-coins"] .wallet-account-option-check {{
  margin-left: auto;
  flex-shrink: 0;
}}
.wallet-nav-shell,
.wallet-nav,
.wallet-nav-stage,
.wallet-nav-panel,
.wallet-nav-slot,
.nav-child-stage,
.nav-section-with-scroll,
.history-embedded {{
  flex: 1 1 0;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}}
.wallet-nav-panel,
.wallet-nav-slot,
.history-embedded.history-with-filters {{
  height: auto;
  justify-content: flex-start;
}}
.wallet-nav-stage .history-with-filters > .connected-panel-head {{
  position: relative;
  top: auto;
  flex: 0 0 auto;
  margin-top: 0;
}}
.wallet-nav-slot[hidden],
.wallet-nav-panel[hidden] {{
  display: none !important;
}}
.history-with-filters .empty-state {{
  flex: 1 1 0;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
}}
.nav-child-body {{
  flex: 1 1 0;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  display: flex;
  flex-direction: column;
}}
.hc-root[data-hc] .wallet-nav-stage[data-chat] .nav-child-body,
.wallet-nav-stage[data-chat] .nav-child-body {{
  overflow-y: auto;
  overflow-x: hidden;
}}
.nav-child-panel {{
  display: flex;
  flex-direction: column;
  flex: 1 0 auto;
  min-width: 0;
  width: 100%;
  box-sizing: border-box;
  overflow: visible;
}}
.receive-panel.nav-child-panel,
.send-panel.nav-child-panel,
.nav-child-panel.payment-details {{
  flex: 1 0 auto;
  min-height: auto;
  overflow: visible;
}}
.hc-root[data-hc] .nav-child-body > .nav-section-body,
.hc-root[data-hc] .nav-child-body > .settings-scroll,
.hc-root[data-hc] .nav-child-body > .settings-detail,
.nav-child-body > .nav-section-body,
.nav-child-body > .settings-scroll,
.nav-child-body > .settings-detail {{
  display: flex;
  flex-direction: column;
  flex: 1 0 auto;
  height: auto;
  min-height: 0;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
  overflow: visible;
}}
.hc-root[data-hc] .nav-child-body > .settings-scroll,
.nav-child-body > .settings-scroll {{
  gap: var(--hc-space-4);
  padding-right: var(--hc-space-3);
}}
.nav-child-body > .settings-scroll > .settings-hint {{
  margin-bottom: 0;
}}
[data-aeon-scope="history-backup"] .settings-group {{
  gap: var(--hc-space-2);
}}
[data-aeon-scope="history-backup"] .settings-group-title {{
  padding: 0;
}}
[data-aeon-scope="history-backup"] .settings-list [data-aeon-scope="listRow"][data-aeon-part="root"] {{
  padding: 8px 0;
}}
[data-aeon-scope="history-backup"] [data-aeon-scope="button"][data-aeon-part="root"].btn.settings-action-btn {{
  min-height: 34px;
  padding: 6px 12px;
  white-space: nowrap;
}}
[data-aeon-scope="history-backup"] [data-aeon-scope="button"][data-aeon-part="root"].btn[data-disabled],
[data-aeon-scope="history-backup"] [data-aeon-scope="button"][data-aeon-part="root"].btn:disabled {{
  opacity: 0.45;
  cursor: not-allowed;
}}
.history-host-card {{
  display: grid;
  gap: 10px;
  padding: 12px;
  border-radius: var(--hc-radius);
  border: 1px solid var(--hc-border);
  background-color: var(--hc-surface-2);
  min-width: 0;
  box-sizing: border-box;
}}
[data-aeon-mode="light"] .history-host-card {{
  background-color: #f6f7f6;
}}
.history-host-head {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  min-width: 0;
}}
.history-host-meta {{
  display: grid;
  gap: 2px;
  min-width: 0;
  flex: 1 1 0;
}}
.history-host-label {{
  font-size: var(--hc-text-xs);
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--hc-text);
}}
.history-host-endpoint {{
  font-size: var(--hc-text-xs);
  color: var(--hc-muted);
  overflow-wrap: anywhere;
}}
.history-host-badge {{
  display: inline-flex;
  align-items: center;
  flex: 0 0 auto;
  padding: 3px 8px;
  border-radius: 999px;
  font-size: var(--hc-text-xs);
  font-weight: 600;
  white-space: nowrap;
  border: 1px solid var(--hc-border);
  color: var(--hc-muted);
  background-color: var(--hc-surface);
}}
.history-host-badge[data-tone="ok"] {{
  color: var(--hc-accent);
  border-color: color-mix(in srgb, var(--hc-accent) 35%, transparent);
  background-color: color-mix(in srgb, var(--hc-accent) 10%, transparent);
}}
.history-host-badge[data-tone="warn"] {{
  color: var(--hc-warn, #f5b942);
  border-color: color-mix(in srgb, var(--hc-warn, #f5b942) 35%, transparent);
  background-color: color-mix(in srgb, var(--hc-warn, #f5b942) 10%, transparent);
}}
.history-host-row {{
  display: flex;
  flex-direction: row;
  flex-wrap: nowrap;
  align-items: stretch;
  gap: 8px;
  min-width: 0;
}}
.history-host-input {{
  flex: 1 1 0;
  min-width: 0;
  height: 38px;
  min-height: 38px;
  padding: 0 12px;
  font-size: var(--hc-text-sm);
}}
[data-aeon-scope="button"][data-aeon-part="root"].btn.history-host-save {{
  flex: 0 0 auto;
  height: 38px;
  min-height: 38px;
  padding: 0 14px;
  white-space: nowrap;
}}
.history-host-presets {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  gap: 8px;
}}
[data-aeon-scope="button"][data-aeon-part="root"].btn.history-preset-btn {{
  min-height: 30px;
  padding: 4px 10px;
  font-size: var(--hc-text-xs);
  white-space: nowrap;
}}
.nav-child-panel.app-browser-panel {{
  flex: 1 1 0;
  width: 100%;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  background: var(--hc-bg);
}}
.app-browser-stage {{
  position: relative;
  display: flex;
  flex-direction: column;
  flex: 1 1 0;
  width: 100%;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  background: var(--hc-bg);
}}
.app-browser-content {{
  display: flex;
  flex: 1 1 0;
  width: 100%;
  height: 100%;
  min-width: 0;
  min-height: 0;
  background: var(--hc-bg);
}}
.nav-section-scroll-body,
.settings-scroll-body {{
  display: flex;
  flex-direction: column;
  flex: 1 1 0;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  gap: var(--hc-space-2);
  padding-bottom: var(--hc-space-4);
}}
.nav-section-scroll-body > *,
.settings-scroll-body > * {{
  flex-shrink: 0;
}}
.history-list {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  width: 100%;
  min-width: 0;
  max-width: 100%;
  padding-bottom: 28px;
  box-sizing: border-box;
  flex: 1 1 0;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  scrollbar-width: none;
}}
.history-list:hover,
.history-list.is-scrolling {{
  scrollbar-width: thin;
}}
.history-list > li {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  flex: 0 0 auto;
  width: 100%;
  min-width: 0;
  max-width: 100%;
  box-sizing: border-box;
}}
.payment-details .history-list {{
  flex: 0 0 auto;
  overflow: visible;
}}
.dashboard-side > .history-panel {{
  position: relative;
  flex: 1 1 0;
  min-height: 0;
  width: 100%;
  min-width: 0;
  max-width: 100%;
  box-sizing: border-box;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}}
.history-embedded {{
  position: relative;
}}
.history-bottom-fade {{
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  height: 28px;
  pointer-events: none;
  background-image: linear-gradient(180deg, rgba(0, 0, 0, 0) 0%, var(--hc-surface) 100%);
}}
[data-aeon-mode="light"] .history-bottom-fade {{
  background-image: linear-gradient(180deg, rgba(255, 255, 255, 0) 0%, var(--hc-surface) 100%);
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
  color: var(--hc-nav-selected-ink, #fafafa);
}}
[data-aeon-mode="light"] .wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn[aria-pressed="true"],
[data-aeon-mode="light"] .wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn[data-aeon-state="selected"],
[data-aeon-mode="light"] .wallet-actions [data-aeon-scope="button"][data-aeon-part="root"].btn:active:not([data-disabled]) {{
  border-color: var(--hc-border);
  border-top-color: var(--hc-select-3d-top);
  border-bottom-color: var(--hc-select-3d-bottom);
  color: var(--hc-nav-selected-ink, #141814);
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
.history-row {{
  display: grid;
  grid-template-columns: 36px minmax(0, 1fr) auto;
  align-items: center;
  justify-items: stretch;
  text-align: left;
  gap: var(--hc-space-3);
  width: 100%;
  min-width: 0;
  max-width: 100%;
  box-sizing: border-box;
}}
.history-list > li.history-row {{
  display: grid;
}}
.history-row > .history-icon-wrap {{
  width: 36px;
  height: 36px;
  min-width: 36px;
  flex: 0 0 36px;
  flex-shrink: 0;
}}
.history-row > .history-body {{
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  text-align: left;
  flex: 1 1 0;
  width: 100%;
  min-width: 0;
  gap: 2px;
}}
.history-row .history-progress-block {{
  width: 100%;
  min-width: 0;
}}
.history-row > .history-amount-block {{
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  justify-self: end;
  text-align: right;
  flex-shrink: 0;
  gap: 2px;
}}
.history-row .history-title-row {{
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  min-width: 0;
  max-width: 100%;
}}
.history-row .history-title-row > .history-title {{
  flex: 1 1 0;
  width: auto;
  min-width: 0;
}}
.history-row .history-title-row > .dev-wallet-badge {{
  flex-shrink: 0;
}}
.history-row .history-title,
.history-row .history-body > .history-when {{
  display: flex;
  align-items: center;
  justify-content: flex-start;
  text-align: left;
  width: 100%;
  min-width: 0;
  max-width: 100%;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
.history-row .history-amount,
.history-row .history-amount-block > .history-when {{
  text-align: right;
  white-space: nowrap;
}}
.dashboard-side > .history-panel .history-row {{
  display: grid;
  grid-template-columns: 36px minmax(0, 1fr) auto;
  align-items: center;
  justify-items: stretch;
  text-align: left;
  gap: 10px;
  width: 100%;
  min-width: 0;
  max-width: 100%;
  box-sizing: border-box;
  overflow: hidden;
}}
.dashboard-side > .history-panel .history-row > .history-icon-wrap {{
  width: 36px;
  height: 36px;
  min-width: 36px;
  flex-shrink: 0;
}}
.dashboard-side > .history-panel .history-row > .history-body {{
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  text-align: left;
  flex: 1 1 0;
  width: 100%;
  min-width: 0;
  gap: 2px;
}}
.dashboard-side > .history-panel .history-row > .history-amount-block {{
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  justify-self: end;
  text-align: right;
  flex-shrink: 0;
  gap: 2px;
}}
.dashboard-side > .history-panel .history-row .history-title {{
  color: var(--hc-text);
  font-size: var(--hc-text-sm);
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: clip;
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
  text-overflow: clip;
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
.collectable-media.collectable-media-md {{
  width: 96px;
  height: 96px;
  min-width: 96px;
  min-height: 96px;
  flex-shrink: 0;
}}
.collectable-details-hero {{
  display: flex;
  flex-direction: row;
  align-items: flex-start;
  gap: 14px;
  width: 100%;
  min-width: 0;
}}
.collectable-details-hero.is-model {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 14px;
}}
.collectable-model-stage {{
  position: relative;
  display: flex;
  flex-direction: column;
  flex: 0 0 auto;
  width: 204px;
  max-width: 100%;
  height: auto;
  min-height: 0;
  border: 1px solid color-mix(in srgb, var(--hc-accent) 24%, var(--hc-border));
  border-radius: var(--hc-radius);
  background: var(--hc-sunken-strong);
  overflow: hidden;
}}
.collectable-model-viewer {{
  position: relative;
  inset: auto;
  display: flex;
  flex-direction: column;
  align-items: stretch;
  justify-content: flex-start;
  width: 100%;
  gap: 6px;
  padding: 8px;
  box-sizing: border-box;
}}
.collectable-model-preview {{
  display: flex;
  align-items: center;
  justify-content: center;
  flex: 0 0 148px;
  width: 100%;
  height: 148px;
  min-height: 148px;
  border-radius: 10px;
  background: radial-gradient(circle at 50% 42%, rgba(28, 62, 48, 0.42), rgba(8, 16, 13, 0.92));
  overflow: hidden;
}}
.collectable-model-hud {{
  display: flex;
  align-items: center;
  justify-content: center;
  width: 100%;
  min-width: 0;
}}
.collectable-model-hint {{
  position: static;
  right: auto;
  bottom: auto;
  padding: 0;
  border: 0;
  border-radius: 0;
  background: transparent;
  box-shadow: none;
  color: var(--hc-muted);
  font-size: 10px;
  font-weight: 600;
  line-height: 1.2;
  text-align: center;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
.collectable-model-controls {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  flex: 0 0 auto;
  align-items: center;
  justify-content: center;
  gap: 8px;
  width: 100%;
  padding-top: 2px;
  position: relative;
  z-index: 1;
}}
.collectable-model-fallback {{
  position: relative;
  inset: auto;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  width: 100%;
  padding: 12px;
  box-sizing: border-box;
  text-align: center;
}}
.collectable-model-fallback .actions {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 8px;
}}
.collectable-details-copy {{
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 5px;
  flex: 1 1 0%;
  min-width: 0;
}}
.collectable-details-media-actions {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  margin-top: 6px;
}}
.collectable-details-media-actions .btn-icon {{
  display: inline-flex;
  flex-direction: row;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  font-size: var(--hc-text-xs);
}}
.collectable-authenticity {{
  display: inline-flex;
  flex-direction: row;
  align-items: center;
  gap: 5px;
  margin: 0;
  font-size: var(--hc-text-xs);
  font-weight: 600;
  color: var(--hc-muted);
}}
.collectable-authenticity-brc150 {{
  color: var(--hc-accent);
}}
.collectable-meta-copy {{
  display: inline-flex;
  flex-direction: row;
  align-items: center;
  gap: 6px;
  max-width: 100%;
}}
.collectable-meta-copy-text {{
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}}
.item-history-list .history-action-badge {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  border-radius: 999px;
  background: var(--hc-surface-2);
  border: 1px solid var(--hc-border);
  color: var(--hc-accent);
}}
[data-aeon-scope="collectables"] [data-aeon-part="token-strip"] {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 10px;
  list-style: none;
  margin: 0;
  padding: 4px 2px 6px;
  width: 100%;
}}
[data-aeon-scope="collectables"] [data-aeon-part="token"] {{
  position: relative;
  flex: 0 0 auto;
  width: 88px;
  border-radius: var(--hc-radius);
  border: 1px solid transparent;
  box-sizing: border-box;
}}
[data-aeon-scope="collectables"] .token-chip.is-selected {{
  border-color: var(--hc-accent);
  background: var(--hc-accent-dim);
}}
[data-aeon-scope="collectables"] .token-chip-main {{
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 5px;
  width: 100%;
  margin: 0;
  padding: 6px 4px;
  border: 0;
  border-radius: var(--hc-radius);
  background: transparent;
  color: inherit;
  text-align: center;
  cursor: pointer;
}}
[data-aeon-scope="collectables"] .collectable-media.token-chip-face {{
  width: 56px;
  height: 56px;
  min-width: 56px;
  min-height: 56px;
  border-radius: 999px;
}}
[data-aeon-scope="collectables"] [data-aeon-part="token-strip"][data-aeon-state="grid"] .collectable-media.token-chip-face {{
  width: 72px;
  height: 72px;
  min-width: 72px;
  min-height: 72px;
}}
.collect-select--token {{
  position: absolute;
  top: 4px;
  right: 4px;
  left: auto;
  z-index: 4;
}}
.collection-grid-name {{
  color: var(--hc-text);
  font-size: var(--hc-text-sm);
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: clip;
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
  color: var(--hc-nav-selected-ink, #fafafa);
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
  background-color: {card_bg};
  border: 1px solid {card_border};
  border-radius: var(--hc-radius);
  overflow: hidden;
}}
[data-aeon-mode="light"] .collectables-grid > .collectable-card {{
  background-color: {light_dropdown_bg};
  border-color: var(--hc-border);
}}
.collectables-grid .collectable-card .collection-grid-main {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 6px;
  padding: 8px 8px 10px;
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
  text-overflow: clip;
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
.collect-select:focus-within > span {{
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
  transition: border-color 350ms ease, background 350ms ease, box-shadow 350ms ease;
}}
.collect-collection[data-selected] {{
  border-color: color-mix(in srgb, var(--hc-accent) 65%, var(--hc-border));
}}
.collect-collection[data-populating="true"] {{
  border-color: var(--hc-accent);
  background: color-mix(in srgb, var(--hc-accent) 12%, var(--hc-surface-2, var(--hc-surface)));
  box-shadow: 0 0 0 1px color-mix(in srgb, var(--hc-accent) 45%, transparent);
}}
.collect-pending-scan-bar {{
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
  padding: 8px 12px;
  margin-bottom: 10px;
  border-radius: var(--hc-radius);
  border: var(--hc-border-w) solid color-mix(in srgb, var(--hc-accent) 40%, var(--hc-border));
  background: color-mix(in srgb, var(--hc-accent) 10%, var(--hc-surface-2, var(--hc-surface)));
  color: var(--hc-fg);
  font-size: 12px;
}}
.collect-pending-scan-text {{
  font-weight: 600;
  white-space: nowrap;
}}
.collect-pending-scan-sub {{
  opacity: 0.72;
  margin-left: auto;
  font-size: 11px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
.collect-pending-scan-dot {{
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: var(--hc-accent);
  flex-shrink: 0;
}}
.collect-collection-delta {{
  display: inline-flex;
  align-items: center;
  padding: 1px 6px;
  margin-left: 6px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--hc-accent) 18%, transparent);
  color: var(--hc-accent);
  font-size: 11px;
  font-weight: 600;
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
  padding: 12px 14px;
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
.swap-pair-mark {{
  display: inline-flex;
  align-items: center;
  flex-shrink: 0;
  position: relative;
}}
.swap-pair-mark > * {{
  border-radius: 999px;
  box-shadow: 0 0 0 2px var(--hc-surface-2, var(--hc-surface));
  flex-shrink: 0;
  display: block;
}}
.swap-pair-mark > *:last-child {{
  margin-left: -6px;
}}
[data-aeon-scope="swap-pair"] {{
  display: inline-flex;
  align-items: center;
  flex-shrink: 0;
  position: relative;
}}
[data-aeon-scope="swap-pair"] > [data-aeon-part="coin"] {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border-radius: 999px;
  box-shadow: 0 0 0 2px var(--hc-surface-2, var(--hc-surface));
  flex-shrink: 0;
}}
[data-aeon-scope="swap-pair"] > [data-aeon-part="coin"]:last-child {{
  margin-left: -6px;
}}
[data-aeon-scope="swap-offers"] .settings-list {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  list-style: none;
  margin: 0;
  padding: 0;
}}
[data-aeon-scope="swap-offers"] .settings-row {{
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 14px;
  border-radius: var(--hc-radius);
  border: 1px solid var(--hc-border);
  background-color: var(--hc-surface-2);
  min-width: 0;
  box-sizing: border-box;
}}
[data-aeon-scope="swap-offers"] .settings-row:hover {{
  background-color: var(--hc-hover);
}}
[data-aeon-scope="swap-offers"] .settings-row-copy {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1 1 auto;
  min-width: 0;
}}
[data-aeon-scope="swap-offers"] .settings-row-copy > strong {{
  font-size: var(--hc-text-md);
  font-weight: 600;
  line-height: 1.3;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}}
[data-aeon-scope="swap-offers"] .settings-row-desc {{
  font-size: var(--hc-text-sm);
  color: var(--hc-muted);
  line-height: 1.3;
}}
[data-aeon-scope="swap-offers"] .settings-row > [data-aeon-scope="button"][data-aeon-part="root"] {{
  width: auto;
  flex: 0 0 auto;
  min-height: 32px;
  padding: 6px 14px;
  white-space: nowrap;
}}
.swap-scroll-body {{
  flex: 1 1 0;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-bottom: 12px;
  box-sizing: border-box;
}}
.swap-header {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  flex-shrink: 0;
}}
.swap-header-actions {{
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}}
.swap-card {{
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px 14px;
  border-radius: var(--hc-radius);
  border: 1px solid var(--hc-border);
  background-color: var(--hc-surface-2);
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
  flex-shrink: 0;
}}
.swap-card-row {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  min-width: 0;
}}
.swap-section-label {{
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--hc-muted);
  margin: 0;
}}
.swap-chip-row {{
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  min-width: 0;
}}
.swap-action-row {{
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  min-width: 0;
}}
.swap-list {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin: 0;
  padding: 0;
  min-width: 0;
}}
.swap-row {{
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 10px 12px;
  border-radius: var(--hc-radius);
  border: 1px solid var(--hc-border);
  background-color: var(--hc-surface-2);
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
}}
.swap-row:hover {{
  background-color: var(--hc-hover);
}}
.swap-row-copy {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1 1 auto;
  min-width: 0;
}}
.swap-row-title {{
  font-size: var(--hc-text-sm);
  font-weight: 600;
  line-height: 1.3;
  color: var(--hc-text);
  overflow-wrap: anywhere;
}}
.swap-row-meta {{
  font-size: 12px;
  line-height: 1.35;
  color: var(--hc-muted);
  overflow-wrap: anywhere;
}}
.swap-kv-row {{
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  min-width: 0;
  padding: 4px 0;
  border-bottom: 1px solid var(--hc-border);
}}
.swap-kv-row:last-child {{
  border-bottom: none;
  padding-bottom: 0;
}}
.swap-kv-label {{
  font-size: 12px;
  color: var(--hc-muted);
  flex: 0 0 auto;
}}
.swap-kv-value {{
  font-size: 12px;
  color: var(--hc-text);
  text-align: right;
  min-width: 0;
  overflow-wrap: anywhere;
  word-break: break-all;
}}
.swap-status-pill {{
  display: inline-flex;
  align-items: center;
  flex-shrink: 0;
  padding: 3px 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.03em;
  white-space: nowrap;
}}
.swap-banner {{
  padding: 10px 12px;
  border-radius: var(--hc-radius);
  border: 1px solid var(--hc-border);
  background-color: var(--hc-surface-2);
  font-size: 12px;
  line-height: 1.4;
  overflow-wrap: anywhere;
  flex-shrink: 0;
}}
.swap-banner-error {{
  border-color: rgba(239, 68, 68, 0.55);
  background-color: rgba(239, 68, 68, 0.12);
}}
.swap-compact-btn [data-aeon-scope="button"][data-aeon-part="root"].btn,
.swap-header-actions [data-aeon-scope="button"][data-aeon-part="root"].btn,
.swap-chip-row [data-aeon-scope="button"][data-aeon-part="root"].btn,
.swap-action-row [data-aeon-scope="button"][data-aeon-part="root"].btn,
.swap-row > [data-aeon-scope="button"][data-aeon-part="root"].btn {{
  width: auto;
  flex: 0 0 auto;
  min-height: 32px;
  padding: 6px 12px;
  white-space: nowrap;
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
  text-overflow: clip;
  white-space: nowrap;
}}
.collect-collection-meta {{
  display: flex;
  align-items: center;
  flex-wrap: nowrap;
  gap: 4px;
  min-width: 0;
  overflow: hidden;
  text-overflow: clip;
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
  .collectables-grid .collectable-card-actions .collect-select[data-checked],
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
  text-overflow: clip;
}}
.connected-app-host {{
  color: var(--hc-muted);
  font-size: 12px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: clip;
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
  animation: aeon-backdrop-in 90ms var(--aeon-ease-out, ease-out) both;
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
  max-height: 100%;
  padding: 20px;
  border-radius: var(--hc-radius);
  background: var(--hc-surface-raised);
  border: 1px solid color-mix(in oklab, var(--hc-accent) 35%, var(--hc-border));
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.14), 0 24px 64px rgba(0, 0, 0, 0.55);
  color: var(--hc-text);
  overflow-y: auto;
  overscroll-behavior: contain;
  outline: none;
  animation: aeon-shell-rise 110ms var(--aeon-ease-out, ease-out) both;
}}
[data-aeon-scope="toast"][data-aeon-part="root"] {{
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.12), 0 12px 32px rgba(0, 0, 0, 0.45);
  animation: aeon-toast-in 120ms var(--aeon-ease-out, ease-out) both;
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
  gap: 4px;
  width: 100%;
  min-width: 0;
  flex-shrink: 0;
}}
.grant-duration [role='radiogroup'] {{
  display: flex !important;
  flex-direction: row !important;
  flex-wrap: nowrap !important;
  gap: 2px;
  padding: 3px;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
}}
.grant-duration [data-aeon-part='item'] {{
  flex: 1 1 auto !important;
  min-width: 0 !important;
  min-height: 28px !important;
  height: 28px !important;
  padding: 0 6px !important;
  display: inline-flex !important;
  align-items: center !important;
  justify-content: center !important;
  white-space: nowrap !important;
  font-size: var(--hc-text-xs) !important;
  line-height: 1 !important;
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
  gap: 8px;
  margin: 4px 0 !important;
  padding: 8px 10px !important;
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
  white-space: nowrap;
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
  align-items: center;
  gap: 8px;
  min-width: 0;
  width: 100%;
  font-size: var(--hc-text-sm);
  line-height: 1.3;
  cursor: pointer;
}}
.auto-pay-toggle > .auto-pay-check {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  min-width: 16px;
  max-width: 16px;
  height: 16px;
  min-height: 16px;
  max-height: 16px;
  flex: 0 0 16px;
  align-self: center;
  border: 1px solid color-mix(in srgb, var(--hc-muted) 65%, transparent);
  border-radius: var(--hc-radius-sm);
  background: var(--hc-surface);
  color: var(--hc-accent-ink, #060a08);
  box-sizing: border-box;
}}
.auto-pay-toggle[data-state="checked"] > .auto-pay-check,
.auto-pay-toggle[aria-checked="true"] > .auto-pay-check {{
  border-color: var(--hc-accent);
  background: var(--hc-accent);
  color: var(--hc-accent-ink, #060a08);
}}
.auto-pay-toggle:focus-visible > .auto-pay-check {{
  outline: 2px solid color-mix(in srgb, var(--hc-accent) 50%, transparent);
  outline-offset: 2px;
}}
.auto-pay-toggle > .auto-pay-label {{
  min-width: 0;
  flex: 1 1 0;
  white-space: normal;
  word-break: break-word;
}}
.auto-pay-params {{
  display: flex;
  flex-wrap: nowrap;
  align-items: center;
  gap: 6px;
  padding: 0;
  width: 100%;
  min-width: 0;
}}
.auto-pay-field {{
  display: inline-flex !important;
  align-items: center !important;
  gap: 3px !important;
  height: 28px !important;
  min-height: 28px !important;
  max-height: 28px !important;
  padding: 0 7px !important;
  box-sizing: border-box !important;
}}
.auto-pay-field input {{
  width: 40px !important;
  min-width: 32px !important;
  max-width: 56px !important;
  height: 22px !important;
  min-height: 0 !important;
  max-height: 22px !important;
  line-height: 22px !important;
  font-size: 13px !important;
  flex: 0 0 auto !important;
  padding: 0 !important;
  margin: 0 !important;
}}
.auto-pay-field-hours input {{
  width: 30px !important;
  min-width: 24px !important;
  max-width: 40px !important;
  text-align: center !important;
}}
.auto-pay-prefix,
.auto-pay-suffix,
.auto-pay-sep {{
  font-size: var(--hc-text-xs) !important;
  line-height: 1 !important;
}}
.auto-pay-unit {{
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex-shrink: 0;
}}
/* Rust ArtworkImage renders a direct <img> without TS's .deferred-image wrapper;
   size Activity row thumbnails, stack faces, and app-badge avatars within their 36px/16px frames. */
.history-icon > img,
.history-icon > img.history-item-thumb {{
  display: block;
  width: 34px;
  height: 34px;
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  border-radius: var(--hc-radius);
}}
.history-icon > img.history-asset-logo {{
  width: 32px;
  height: 32px;
  border-radius: 50%;
}}
.history-icon-stack-face {{
  overflow: hidden;
  border-radius: 8px;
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
.history-app-badge [data-aeon-part="avatar"] > img {{
  display: block;
  width: 12px;
  height: 12px;
  max-width: 100%;
  max-height: 100%;
  object-fit: cover;
  border-radius: 50%;
}}
/* aeon-native does not implement cqw/cqh container length units; bound deferred & fungible images to their frame. */
/* Hoist tab/child container queries onto always-mounted .wallet-nav-stage and disable
   per-tab / per-thumbnail container-type so tab switches and Activity scrolling never
   mutate aeon-native's container_sizes map (avoiding full-tree CSS rebuilds). */
.wallet-nav-stage {{
  container-type: normal;
  container-name: none;
}}
.wallet-hero,
[data-aeon-scope="connected-apps"],
.nav-section-body[data-aeon-scope="friends"],
.identity-nav,
.app-details-inline,
.receive-panel,
.send-panel,
[data-aeon-scope="swap"],
[data-aeon-scope="swap-offers"],
.collectable-media > .deferred-image,
.history-icon > .deferred-image,
.history-icon-stack-face > .deferred-image,
.collect-facepile-face > .deferred-image,
.fungible-avatar > .deferred-image,
.fungible-avatar[data-has-img] {{
  container-type: normal;
  container-name: none;
}}
/* Keep pointer hit-testing on the interactive button itself instead of firing redundant
   hover transitions (and full relayout/repaint cycles) across decorative child spans. */
button.history-row-btn *,
.wallet-nav-tab *,
.wallet-nav-chrome-btn *,
.wallet-account-option *,
.fiat-currency-option *,
.bsv-asset-trigger *,
button.friend-row-main *,
button.collection-grid-main *,
.wallet-actions [data-aeon-scope="button"] * {{
  pointer-events: none;
}}
/* Instant :active press feedback on touch/pointer down (aeon-native clears :hover on touch). */
[data-aeon-scope="button"][data-aeon-part="root"].btn:active:not([data-disabled]),
.wallet-nav-bar-track .wallet-nav-tab:active:not(:disabled),
.wallet-nav-titlebar-pill .wallet-nav-tab:active:not(:disabled),
.wallet-nav-chrome-btn:active:not(:disabled),
button.history-row-btn:active:not(:disabled),
button.friend-row-main:active:not(:disabled),
button.collection-grid-main:active:not(:disabled),
.wallet-account-option:active:not(:disabled),
.fiat-currency-option:active:not(:disabled),
.settings-row:active:not(:disabled),
.settings-icon-toggle-btn:active:not(:disabled),
.settings-sfx-toggle:active:not(:disabled),
.bsv-asset-trigger:active:not(:disabled),
.collectables-sort-btn:active:not(:disabled),
.collectables-search-suggestions > button:active:not(:disabled) {{
  opacity: 0.72;
}}
/* Clip Activity rows at their outer li bounds (padding 8px 12px > 4px badge overhang)
   so aeon-native culls off-screen rows in O(1) while scrolling. */
.history-list > li[data-aeon-scope="activity-row"] {{
  overflow: hidden;
}}
.fungible-avatar > .deferred-image {{
  overflow: hidden;
}}
.collectable-media > .deferred-image > img,
.history-icon > .deferred-image > img,
.history-icon-stack-face > .deferred-image > img,
.collect-facepile-face > .deferred-image > img,
.fungible-avatar > .deferred-image > img,
.fungible-avatar > img.fungible-avatar-image,
.fungible-avatar > img,
.burn-hero-media > img,
.burn-hero-image,
.burn-batch-preview img,
.send-collectable-preview .collectable-media > img {{
  display: block;
  width: 100%;
  height: 100%;
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  border-radius: var(--art-radius, 8px);
}}
.profile-avatar {{
  overflow: hidden;
}}
.profile-avatar > img {{
  display: block;
  width: 100%;
  height: 100%;
  max-width: 100%;
  max-height: 100%;
  object-fit: cover;
  border-radius: inherit;
}}
/* aeon-native does not implement CSS subgrid; lay out wallet-details cleanly at full width */
.wallet-details {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  width: 100%;
  min-width: 0;
}}
.wallet-detail {{
  display: grid;
  grid-template-columns: 6.5rem minmax(0, 1fr);
  column-gap: 12px;
  align-items: start;
  width: 100%;
  min-width: 0;
  min-height: 24px;
}}
.wallet-detail > span:first-child {{
  white-space: nowrap;
}}
.wallet-detail-value {{
  display: block;
  width: 100%;
  min-width: 0;
  overflow-wrap: anywhere;
  word-break: break-all;
}}
.qr-value {{
  display: block;
  width: 100%;
  min-width: 0;
  overflow-wrap: anywhere;
  word-break: break-all;
}}
.receive-qr-frame.qr-frame {{
  width: 180px;
  height: 180px;
  max-width: 100%;
  padding: 10px;
  box-sizing: border-box;
  display: flex;
  align-items: center;
  justify-content: center;
}}
.receive-address.qr-value {{
  display: flex;
  align-items: center;
  justify-content: flex-start;
  width: 100%;
  min-width: 0;
  height: auto;
  min-height: 40px;
  white-space: normal;
}}
.receive-address-text {{
  display: block;
  width: 100%;
  min-width: 0;
  white-space: normal;
  overflow-wrap: anywhere;
  word-break: break-all;
}}
/* Titlebar crumb truncation so Back button never overflows on narrow/medium widths */
.wallet-nav-titlebar {{
  display: flex;
  flex-direction: row;
  align-items: center;
  gap: 8px;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
}}
.wallet-nav-titlebar-pill[data-has-crumbs] {{
  flex: 0 1 auto;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
}}
.wallet-nav-titlebar-pill[data-has-crumbs] .wallet-nav-titlebar-crumbs {{
  display: inline-flex;
  flex: 0 1 auto;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
  white-space: nowrap;
}}
.wallet-nav-titlebar-pill[data-has-crumbs] .nav-breadcrumb-current {{
  display: block;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}}
.wallet-nav-titlebar-actions {{
  flex: 0 0 auto;
  margin-left: auto;
}}
/* Settings segmented icon toggles: keep horizontal over aeon-ui radioGroup column default */
.settings-icon-toggle,
[data-aeon-scope="radioGroup"][data-aeon-part="root"].settings-icon-toggle {{
  display: inline-flex;
  flex-direction: row;
  flex-wrap: nowrap;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}}
.settings-icon-toggle-item,
[data-aeon-scope="radioGroup"] .settings-icon-toggle-item {{
  display: inline-flex;
  flex: 0 0 auto;
}}
/* Friend details & Chat explicit vertical stacks for Taffy/aeon-native */
.friend-details {{
  display: flex;
  flex-direction: column;
  gap: 14px;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
}}
.friend-details .friends-add-form {{
  display: flex;
  flex-direction: column;
  gap: 14px;
  width: 100%;
  min-width: 0;
}}
.friend-details-overview > div,
.friend-copy-row > div {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1 1 auto;
  width: auto;
  min-width: 0;
  max-width: 100%;
}}
.friend-copy-row .field-static-label,
.friend-copy-row .friend-identity-bio,
.friend-copy-row .wallet-detail-value {{
  display: flex;
  width: 100%;
  min-width: 0;
}}
.friend-copy-row {{
  display: flex;
  flex-direction: row;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
}}
.friend-copy-row > button,
.friend-copy-row > .friend-identity-actions,
.friend-identity-actions {{
  flex: 0 0 auto;
  width: auto;
}}
/* Identity cards, hero & public identities layout (moved out of inline style: attrs in panels.rs) */
.id-card {{
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  align-items: stretch;
  text-align: left;
}}
.id-card.is-selected,
.id-card[aria-selected="true"],
.id-card[data-selected="true"] {{
  border: 2px solid #57ff97;
  box-shadow: 0 0 0 1px rgba(87, 255, 151, 0.32), 0 6px 18px rgba(87, 255, 151, 0.12);
}}
.id-card-default-badge {{
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.06em;
  padding: 2px 7px;
  border-radius: 999px;
  background: #57ff97;
  color: #062414;
}}
.id-card-top,
.id-card-bottom {{
  display: flex;
  flex-direction: row;
  justify-content: space-between;
  align-items: center;
  width: 100%;
  gap: 10px;
}}
.id-card-chip {{
  align-self: flex-start;
  flex-shrink: 0;
}}
.id-card-number {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  width: 100%;
  gap: 4px;
}}
.id-card-number-row {{
  display: flex;
  flex-direction: row;
  justify-content: space-between;
  align-items: center;
  width: 100%;
  gap: 8px;
}}
.id-card-mark-ipt {{
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: rgba(255, 255, 255, 0.92);
  background: none;
}}
.identity-hero {{
  display: flex;
  flex-direction: row;
  align-items: stretch;
  gap: 12px;
  width: 100%;
  min-width: 0;
}}
.identity-qr-img {{
  width: 112px;
  height: 112px;
  flex-shrink: 0;
}}
.identity-meta {{
  display: flex;
  flex-direction: column;
  justify-content: center;
  align-items: flex-start;
  gap: 8px;
  flex: 1;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
}}
.identity-profile-row {{
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
}}
.identity-profile-text {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1 1 0;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
}}
.identity-profile-name {{
  max-width: 100%;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}}
.identity-profile-bio {{
  max-width: 100%;
  overflow: hidden;
  white-space: normal;
  overflow-wrap: anywhere;
}}
.identity-compose,
.identity-compose > [data-aeon-part="actions"] {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  width: 100%;
  min-width: 0;
}}
.public-identities-head,
[data-aeon-scope="public-identities"] [data-aeon-part="record"] {{
  position: relative;
}}
.public-identities-head[data-menu-open="true"],
[data-aeon-scope="public-identities"] [data-aeon-part="record"][data-menu-open="true"] {{
  z-index: 50;
}}
.public-identity-avatar-img {{
  border-radius: 50%;
  object-fit: cover;
}}
.hc-root[data-hc] .chat-shell--nested,
.chat-shell--nested {{
  flex: 1 1 auto;
  min-height: 0;
  height: 100%;
  grid-template-rows: minmax(0, 1fr);
  overflow: hidden;
}}
.hc-root[data-hc] .chat-shell--nested .chat-thread-head,
.hc-root[data-hc] .chat-shell--nested .chat-thread-tabs,
.chat-shell--nested .chat-thread-head,
.chat-shell--nested .chat-thread-tabs {{
  position: relative;
  top: auto;
  flex: 0 0 auto;
}}
.chat-shell--nested .chat-thread,
.chat-shell--nested .chat-thread-messages {{
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}}
.chat-shell--nested .chat-sidebar {{
  min-height: 0;
  overflow: hidden;
}}
.chat-shell--nested .chat-thread-list,
.chat-peer-list {{
  display: flex;
  flex-direction: column;
  flex: 1 1 0;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
}}
.chat-sidebar-toolbar {{
  display: flex !important;
  align-items: center !important;
  justify-content: space-between !important;
  gap: 8px !important;
  padding: 8px 10px !important;
  min-height: 44px;
  box-sizing: border-box;
  min-width: 0;
}}
.chat-unread-toggle {{
  display: inline-flex !important;
  align-items: center !important;
  gap: 6px !important;
  flex: 0 0 auto !important;
  width: auto !important;
  min-height: 28px !important;
  padding: 0 8px !important;
  white-space: nowrap !important;
}}
.chat-unread-toggle input {{
  width: 14px !important;
  min-width: 14px !important;
  max-width: 14px !important;
  height: 14px !important;
  min-height: 14px !important;
  max-height: 14px !important;
  flex: 0 0 14px !important;
  padding: 0 !important;
  margin: 0 !important;
  border-radius: 3px !important;
}}
.chat-sidebar-toolbar .btn-icon {{
  width: 28px !important;
  height: 28px !important;
  min-width: 28px !important;
  min-height: 28px !important;
  flex: 0 0 28px !important;
  padding: 0 !important;
}}
.chat-search .search-field input {{
  padding: 0 12px 0 34px !important;
}}
.chat-search .search-field [data-aeon-part="mark"] {{
  left: 10px !important;
  top: 50% !important;
  transform: translateY(-50%) !important;
}}
.chat-thread-identity {{
  display: flex !important;
  align-items: center !important;
  gap: 10px !important;
  flex: 1 1 0;
  min-width: 0;
  margin-right: auto;
}}
.chat-thread-titles {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1 1 auto;
  height: auto;
}}
.chat-thread-titles strong,
.chat-thread-sub {{
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}}
.chat-composer-toolbar {{
  display: flex !important;
  align-items: center !important;
  gap: 6px !important;
  padding-bottom: 4px;
}}
.chat-thread-head .chat-call-btn {{
  margin-inline-end: 0;
  flex-shrink: 0;
}}
.chat-action-btn {{
  line-height: 1;
  font-size: 15px;
}}
.chat-shell[data-aeon-scope="messages"] .chat-msg {{
  max-width: 86%;
}}
.chat-shell[data-aeon-scope="messages"] .chat-bubble {{
  max-width: 100%;
}}
/* Settings checkboxes: fixed 16x16 square so flex rows never stretch or squish them */
.settings-check-row {{
  display: flex;
  flex-direction: row;
  align-items: flex-start;
  gap: 10px;
  cursor: pointer;
  min-width: 0;
  width: 100%;
}}
.settings-check-row > span {{
  flex: 1 1 0;
  min-width: 0;
  line-height: 1.4;
}}
.settings-scroll input[type="checkbox"],
.settings-detail input[type="checkbox"],
.settings-nav input[type="checkbox"],
.settings-check-row input[type="checkbox"],
input[type="checkbox"].settings-checkbox {{
  width: 16px !important;
  min-width: 16px !important;
  max-width: 16px !important;
  height: 16px !important;
  min-height: 16px !important;
  max-height: 16px !important;
  flex: 0 0 16px !important;
  flex-shrink: 0 !important;
  align-self: flex-start;
  margin: 2px 0 0 !important;
  padding: 0 !important;
  box-sizing: border-box;
  accent-color: var(--hc-accent);
}}
/* Tighten Settings body buttons and backup format tabs without touching the action bar */
.backup-format-tabs {{
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 4px;
}}
.backup-format-tabs > .btn {{
  min-height: 30px;
  padding: 5px 10px;
  font-size: var(--hc-text-xs);
}}
.settings-scroll [data-aeon-scope="button"][data-aeon-part="root"].btn:not(.history-host-save):not(.history-preset-btn):not(.btn-icon),
.settings-detail [data-aeon-scope="button"][data-aeon-part="root"].btn:not(.history-host-save):not(.history-preset-btn):not(.btn-icon),
.settings-nav [data-aeon-scope="button"][data-aeon-part="root"].btn:not(.history-host-save):not(.history-preset-btn):not(.btn-icon),
[data-aeon-scope="settings-recover-tx"] [data-aeon-scope="button"][data-aeon-part="root"].btn:not(.history-host-save):not(.history-preset-btn):not(.btn-icon) {{
  min-height: 32px;
  padding: 6px 12px;
  font-size: var(--hc-text-xs);
}}
/* Text-bearing Settings switches (Labs, History custom host, Sound effects): never clip to 36x36 icon square */
button[role="switch"].settings-icon-toggle-btn,
.settings-icon-toggle-btn[data-aeon-part="lab-switch"],
.settings-sfx-toggle {{
  width: auto;
  min-width: 52px;
  height: 30px;
  min-height: 30px;
  padding: 0 12px;
  font-size: var(--hc-text-xs);
  font-weight: 600;
  line-height: 1;
  white-space: nowrap;
  flex: 0 0 auto;
  border: 1px solid var(--hc-border);
  background-color: var(--hc-surface-2);
  color: var(--hc-muted);
}}
button[role="switch"].settings-icon-toggle-btn:hover,
.settings-icon-toggle-btn[data-aeon-part="lab-switch"]:hover,
.settings-sfx-toggle:hover {{
  color: var(--hc-text);
  border-color: color-mix(in srgb, var(--hc-text) 28%, transparent);
}}
button[role="switch"].settings-icon-toggle-btn[data-selected],
.settings-icon-toggle-btn[data-aeon-part="lab-switch"][data-selected],
.settings-sfx-toggle[data-selected] {{
  border-color: color-mix(in srgb, var(--hc-accent) 45%, transparent);
  background-color: color-mix(in srgb, var(--hc-accent) 14%, var(--hc-surface));
  color: var(--hc-accent);
}}
.settings-list .status-pill-compact {{
  flex-shrink: 0;
  width: auto;
  white-space: nowrap;
}}
/* Labs rows have no leading icon; give full width to label + description */
[data-aeon-scope="labs"] .settings-list [data-aeon-scope="listRow"][data-aeon-part="root"] {{
  grid-template-columns: minmax(0, 1fr) auto;
  column-gap: 12px;
  align-items: center;
  padding: 8px 10px;
  cursor: default;
}}
[data-aeon-scope="labs"] .settings-list [data-aeon-scope="listRow"][data-aeon-part="root"] > [data-aeon-part="label"],
[data-aeon-scope="labs"] .settings-list [data-aeon-scope="listRow"][data-aeon-part="root"] > [data-aeon-part="description"] {{
  grid-column: 1;
}}
[data-aeon-scope="labs"] .settings-list [data-aeon-scope="listRow"][data-aeon-part="root"] > [data-aeon-part="trailing"] {{
  grid-column: 2;
}}
/* Stacked Solana RPC setting row inside Labs */
.settings-stacked-row.solana-rpc-row {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px;
  margin: 2px 0 4px;
  border-radius: var(--hc-radius);
  border: 1px solid var(--hc-border);
  background-color: var(--hc-surface-2);
  min-width: 0;
  width: 100%;
  box-sizing: border-box;
}}
[data-aeon-mode="light"] .solana-rpc-row {{
  background-color: #f6f7f6;
}}
.solana-rpc-head {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}}
.solana-rpc-controls {{
  display: flex;
  flex-direction: row;
  flex-wrap: nowrap;
  align-items: center;
  gap: 8px;
  min-width: 0;
  width: 100%;
}}
.solana-rpc-input {{
  flex: 1 1 0;
  min-width: 0;
  width: 100%;
  height: 34px;
  min-height: 34px;
  padding: 0 10px;
  font-size: var(--hc-text-sm);
  line-height: 1.2;
  white-space: nowrap;
  overflow: hidden;
  box-sizing: border-box;
}}
.solana-rpc-btn {{
  flex: 0 0 auto;
  white-space: nowrap;
}}
/* Auth screen scrolling & footer link alignment */
.auth-shell {{
  position: relative;
  background: var(--hc-bg);
  height: 100%;
  max-height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  overflow-y: auto;
  overflow-x: hidden;
}}
[data-aeon-mode='dark'] .auth-shell-mesh {{
  opacity: 1;
}}
[data-aeon-mode='dark'] .auth-shell-scrim {{
  background: linear-gradient(90deg, color-mix(in srgb, hsl(var(--card)) 58%, transparent) 0%, color-mix(in srgb, hsl(var(--card)) 18%, transparent) 38%, transparent 72%);
}}
.auth-shell-content {{
  display: flex;
  flex-direction: column;
  width: 100%;
  max-width: 24rem;
  margin: auto;
  padding: 20px 16px;
  box-sizing: border-box;
  flex: 0 0 auto;
  max-height: none;
  overflow: visible;
}}
.auth-shell-content--wide {{
  max-width: 32rem;
}}
.auth-screen {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  justify-content: flex-start;
  width: 100%;
  height: auto;
  flex: 0 0 auto;
  gap: 20px;
}}
.auth-copy {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  flex: 0 0 auto;
}}
.auth-form {{
  display: flex;
  flex-direction: column;
  gap: 4px;
  width: 100%;
  min-width: 0;
  flex: 0 0 auto;
}}
.auth-alt {{
  display: flex;
  flex-direction: row;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 4px 6px;
  line-height: 1.4;
}}
.auth-alt-sep {{
  white-space: nowrap;
}}
.auth-error {{
  padding: 10px 12px;
  border-radius: 10px;
  background: rgba(239, 68, 68, 0.14);
  border: 1px solid rgba(248, 113, 113, 0.30);
  color: #fca5a5;
  font-size: 13px;
  line-height: 1.45;
  margin: 0;
  width: 100%;
  box-sizing: border-box;
  text-align: left;
}}
[data-aeon-mode="light"] .auth-error {{
  background: rgba(220, 38, 38, 0.10);
  border: 1px solid rgba(185, 28, 28, 0.28);
  color: #991b1b;
}}
.auth-field {{
  display: flex;
  flex-direction: column;
  gap: 6px;
  width: 100%;
  min-width: 0;
}}
.auth-field > label {{
  font-size: 12px;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--hc-muted);
}}
.auth-mode-switch {{
  display: flex;
  flex-direction: row;
  gap: 4px;
  padding: 4px;
  margin: 0;
  border-radius: var(--hc-radius);
  border: 1px solid hsl(var(--border));
  background: var(--hc-sunken-strong);
  width: 100%;
  box-sizing: border-box;
}}
.auth-mode-tab {{
  flex: 1 1 0;
  min-width: 0;
  min-height: 32px;
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
}}
.scan-login-code {{
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
  width: 100%;
  box-sizing: border-box;
  font-size: 28px;
  font-weight: 700;
  letter-spacing: 0.12em;
  padding: 14px 16px;
  border-radius: 12px;
  background: var(--hc-sunken-strong);
  border: 1px solid hsl(var(--border));
  color: var(--hc-text);
}}
.scan-login-qr-frame {{
  border: 1px solid hsl(var(--border));
}}
.recovery-phrase-grid {{
  width: 100%;
  box-sizing: border-box;
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 5px;
}}
.recovery-phrase-grid li {{
  display: flex;
  flex-direction: row;
  align-items: center;
  gap: 5px;
  padding: 4px 7px;
  border-radius: 8px;
  background: var(--hc-sunken-strong);
  border: 1px solid hsl(var(--border));
  min-width: 0;
  box-sizing: border-box;
}}
.recovery-phrase-index {{
  font-size: 10px;
  font-weight: 600;
  color: var(--hc-muted);
  min-width: 16px;
  flex-shrink: 0;
}}
.recovery-phrase-word {{
  font-size: 12px;
  font-weight: 600;
  color: var(--hc-text);
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}}
.auth-entry-tagline {{
  margin: 4px 0 0;
  text-align: center;
  font-size: 12px;
  color: var(--hc-muted);
}}
.auth-alt-btn {{
  width: 100%;
  font-size: 13px;
}}
.auth-nudge {{
  margin: 0;
  padding: 8px 12px;
  border-radius: 10px;
  background: rgba(34, 197, 94, 0.12);
  border: 1px solid rgba(34, 197, 94, 0.30);
  color: var(--hc-text);
  font-size: 13px;
  width: 100%;
  box-sizing: border-box;
}}
.auth-holding-card {{
  display: flex;
  flex-direction: column;
  gap: 12px;
  width: 100%;
  box-sizing: border-box;
}}
.onboard-services-list {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  width: 100%;
  box-sizing: border-box;
}}
.onboard-service-row {{
  display: flex;
  flex-direction: row;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 12px;
  border-radius: 10px;
  background: var(--hc-sunken-strong);
  border: 1px solid hsl(var(--border));
  width: 100%;
  box-sizing: border-box;
}}
.onboard-service-copy {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1 1 0;
  min-width: 0;
}}
.onboard-service-name {{
  font-size: 13px;
  font-weight: 600;
  color: var(--hc-text);
}}
.onboard-service-role {{
  font-size: 11px;
  color: var(--hc-muted);
  line-height: 1.35;
}}
.onboard-service-badge {{
  flex: 0 0 auto;
  padding: 3px 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 600;
  background: rgba(34, 197, 94, 0.14);
  border: 1px solid rgba(34, 197, 94, 0.35);
  color: #86efac;
}}
[data-aeon-mode="light"] .onboard-service-badge {{
  background: rgba(22, 163, 74, 0.10);
  border: 1px solid rgba(22, 163, 74, 0.30);
  color: #166534;
}}
.onboard-recommended-badge {{
  flex: 0 0 auto;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 700;
  background: var(--hc-accent, #22c55e);
  color: var(--hc-accent-ink, #060a08);
}}
.onboard-option-list {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  width: 100%;
  box-sizing: border-box;
}}
.onboard-option-card {{
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 4px;
  padding: 10px 12px;
  border-radius: 10px;
  background: var(--hc-sunken-strong);
  border: 1px solid hsl(var(--border));
  color: var(--hc-text);
  text-align: left;
  width: 100%;
  min-height: 52px;
  box-sizing: border-box;
  cursor: pointer;
}}
.onboard-option-card.is-selected {{
  border-color: var(--hc-accent, #22c55e);
  background: rgba(34, 197, 94, 0.10);
}}
[data-aeon-mode="light"] .onboard-option-card.is-selected {{
  background: rgba(22, 163, 74, 0.08);
}}
.onboard-option-card.is-disabled {{
  opacity: 0.55;
  cursor: default;
}}
.onboard-option-head {{
  display: flex;
  flex-direction: row;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
}}
.onboard-option-title {{
  font-size: 13px;
  font-weight: 700;
  color: var(--hc-text);
}}
.onboard-option-desc {{
  font-size: 12px;
  line-height: 1.4;
  color: var(--hc-muted);
}}
.onboard-warning-box {{
  padding: 10px 12px;
  border-radius: 10px;
  background: rgba(245, 158, 11, 0.14);
  border: 1px solid rgba(245, 158, 11, 0.35);
  color: #fcd34d;
  font-size: 12px;
  line-height: 1.45;
  width: 100%;
  box-sizing: border-box;
}}
[data-aeon-mode="light"] .onboard-warning-box {{
  background: rgba(217, 119, 6, 0.10);
  border: 1px solid rgba(180, 83, 9, 0.30);
  color: #92400e;
}}
.onboard-fiat-grid {{
  display: grid;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  gap: 6px;
  width: 100%;
  box-sizing: border-box;
}}
.onboard-fiat-chip {{
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 34px;
  padding: 4px 6px;
  border-radius: 8px;
  background: var(--hc-sunken-strong);
  border: 1px solid hsl(var(--border));
  color: var(--hc-text);
  font-size: 12px;
  font-weight: 600;
  box-sizing: border-box;
  cursor: pointer;
}}
.onboard-fiat-chip.is-selected {{
  border-color: var(--hc-accent, #22c55e);
  background: var(--hc-accent, #22c55e);
  color: var(--hc-accent-ink, #060a08);
}}
.key-slice-progress-block {{
  display: flex;
  flex-direction: column;
  gap: 4px;
  width: 100%;
  box-sizing: border-box;
}}
.key-slice-progress-track {{
  width: 100%;
  height: 4px;
  border-radius: 999px;
  background: rgba(128, 128, 128, 0.22);
  overflow: hidden;
}}
.key-slice-progress-fill {{
  height: 100%;
  border-radius: 999px;
  background: var(--hc-accent, #22c55e);
}}
.key-slice-card {{
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 7px 10px;
  border-radius: 8px;
  background: var(--hc-sunken-strong);
  border: 1px solid hsl(var(--border));
  width: 100%;
  box-sizing: border-box;
}}
.key-slice-header {{
  display: flex;
  flex-direction: row;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  width: 100%;
  min-height: 26px;
  padding: 0;
  border: 0;
  background: transparent;
  color: var(--hc-text);
  text-align: left;
  cursor: pointer;
}}
.key-slice-title {{
  font-size: 12px;
  font-weight: 600;
  color: var(--hc-text);
  flex: 1 1 0;
  min-width: 0;
}}
.key-slice-code {{
  font-family: var(--hc-mono, monospace);
  font-size: 11px;
  padding: 6px 8px;
  border-radius: 6px;
  background: var(--hc-surface);
  border: 1px solid hsl(var(--border));
  color: var(--hc-text);
  overflow-wrap: anywhere;
  word-break: break-all;
}}
.history-recovery-progress {{
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px;
  border-radius: 10px;
  background: var(--hc-sunken-strong);
  border: 1px solid hsl(var(--border));
  width: 100%;
  box-sizing: border-box;
}}
.history-recovery-stages {{
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}}
.history-recovery-stage {{
  display: flex;
  flex-direction: row;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--hc-muted);
}}
.history-recovery-stage[data-aeon-state="active"],
.history-recovery-stage[data-aeon-state="done"] {{
  color: var(--hc-text);
}}
.history-recovery-dot {{
  width: 8px;
  height: 8px;
  border-radius: 999px;
  border: 1.5px solid var(--hc-muted);
  flex-shrink: 0;
  box-sizing: border-box;
}}
.history-recovery-stage[data-aeon-state="active"] .history-recovery-dot,
.history-recovery-stage[data-aeon-state="done"] .history-recovery-dot {{
  border-color: var(--hc-accent, #22c55e);
  background: var(--hc-accent, #22c55e);
}}
.unlock-progress-card {{
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 14px;
  text-align: center;
  width: 100%;
  box-sizing: border-box;
}}
/* Side column WhatIsBsvPanel: keep fixed flex height and scroll inside choosing/lede */
.dashboard-side > .what-is-bsv {{
  min-height: 280px;
  overflow: hidden;
}}
.what-is-bsv-lede {{
  max-height: 180px;
  overflow-y: auto;
}}
.identity-key {{
  display: flex;
  flex-direction: row;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  width: 100%;
  min-width: 0;
}}
.identity-key > span {{
  flex: 1 1 0;
  min-width: 0;
  overflow-wrap: anywhere;
  word-break: break-all;
}}
/* Rich JS-parity notification toast cover in WhatIsBsvPanel (replaces unsupported ::before/::after & clamp()) */
.what-is-bsv {{
  position: relative;
}}
.what-is-bsv:not(.what-is-bsv--compact) .bsv-stage {{
  flex: 1 1 0;
  min-height: 56px;
}}
.bsv-stage-chart .bsv-spark {{
  flex: 1 1 0;
  min-height: 28px;
  max-height: 72px;
  height: auto;
  margin-top: 8px;
}}
.what-is-bsv[data-aeon-state^="toast-"] .bsv-market-body {{
  opacity: 0;
  pointer-events: none;
}}
.bsv-toast-cover {{
  position: absolute;
  inset: 0;
  z-index: 5;
  width: 100%;
  height: 100%;
  box-sizing: border-box;
  margin: 0;
  padding: 18px 20px;
  border: 1px solid rgba(255, 255, 255, 0.22);
  border-radius: inherit;
  display: flex;
  flex-direction: column;
  justify-content: center;
  align-items: center;
  gap: 6px;
  text-align: center;
  cursor: pointer;
  overflow: hidden;
  opacity: 1;
  pointer-events: auto;
}}
.bsv-toast-cover[data-tone="success"] {{
  background: radial-gradient(ellipse 90% 75% at 50% 25%, color-mix(in srgb, hsl(var(--hc-brand)) 62%, #d8ffea) 0%, color-mix(in srgb, hsl(var(--hc-brand)) 88%, #1d8a50) 100%);
  color: #07140d;
  border-color: rgba(255, 255, 255, 0.34);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.38), inset 0 -18px 32px rgba(0, 0, 0, 0.14);
}}
.bsv-toast-cover[data-tone="error"] {{
  background: radial-gradient(ellipse 90% 75% at 50% 25%, color-mix(in srgb, hsl(var(--destructive, 0 72% 51%)) 88%, #ff7b7b) 0%, color-mix(in srgb, hsl(var(--destructive, 0 72% 51%)) 74%, #1a0606) 100%);
  color: #ffffff;
  border-color: rgba(255, 255, 255, 0.20);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.24), inset 0 -18px 32px rgba(0, 0, 0, 0.28);
}}
.bsv-toast-cover[data-tone="neutral"] {{
  background: radial-gradient(ellipse 90% 75% at 50% 25%, color-mix(in srgb, var(--hc-surface-raised) 70%, var(--hc-accent)) 0%, color-mix(in srgb, var(--hc-surface-raised) 88%, var(--hc-accent)) 100%);
  color: var(--hc-text);
  border-color: color-mix(in srgb, var(--hc-accent) 36%, var(--hc-border));
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.20), inset 0 -16px 28px rgba(0, 0, 0, 0.18);
}}
[data-aeon-mode="light"] .bsv-toast-cover,
[data-aeon-mode="light"] .bsv-toast-cover[data-tone="success"],
[data-aeon-mode="light"] .bsv-toast-cover[data-tone="neutral"] {{
  background: radial-gradient(ellipse 90% 75% at 50% 25%, color-mix(in srgb, var(--hc-cta, #38cb7b) 72%, #d8ffea) 0%, var(--hc-cta, #38cb7b) 100%);
  color: var(--hc-cta-ink, #0a120e);
  border: 1px solid color-mix(in srgb, var(--hc-cta, #38cb7b) 70%, #0a3d22);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.42), inset 0 -14px 24px rgba(0, 0, 0, 0.08);
}}
[data-aeon-mode="light"] .bsv-toast-cover[data-tone="error"] {{
  background: radial-gradient(ellipse 90% 75% at 50% 25%, color-mix(in srgb, hsl(var(--destructive, 0 72% 51%)) 76%, #ffffff) 0%, color-mix(in srgb, hsl(var(--destructive, 0 72% 51%)) 90%, #fff0f0) 100%);
  color: #450a0a;
  border: 1px solid color-mix(in srgb, hsl(var(--destructive, 0 72% 51%)) 55%, #7f1d1d);
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.36);
}}
.bsv-toast-title {{
  display: block;
  width: 100%;
  max-width: 100%;
  min-width: 0;
  margin: 0;
  font-family: var(--hc-display);
  font-size: 16px;
  font-weight: 800;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  line-height: 1.25;
  color: inherit;
  text-align: center;
  overflow-wrap: break-word;
  word-break: normal;
}}
.bsv-toast-body {{
  display: block;
  width: 100%;
  max-width: 100%;
  min-width: 0;
  margin: 0;
  font-family: var(--hc-font);
  font-size: 13px;
  font-weight: 600;
  line-height: 1.38;
  color: inherit;
  opacity: 0.9;
  text-align: center;
  overflow-wrap: break-word;
  word-break: normal;
}}
[data-aeon-scope="what-is-bsv"][data-aeon-shell="compact"] .bsv-toast-cover {{
  padding: 8px 14px;
  gap: 2px;
}}
[data-aeon-scope="what-is-bsv"][data-aeon-shell="compact"] .bsv-toast-title {{
  font-size: 13px;
  line-height: 1.2;
}}
[data-aeon-scope="what-is-bsv"][data-aeon-shell="compact"] .bsv-toast-body {{
  font-size: 12px;
  line-height: 1.25;
}}
/* Inline explanation for issuer folder caution badges (imitation / shared-name) */
.collect-issuer-caution-hint {{
  color: var(--hc-warn, #f5b942);
  font-weight: 600;
}}
.collect-issuer-caution {{
  display: flex;
  flex-direction: row;
  align-items: flex-start;
  gap: 8px;
  width: 100%;
  box-sizing: border-box;
  margin: 0 0 8px;
  padding: 10px 12px;
  border-radius: var(--hc-radius);
  border: 1px solid color-mix(in srgb, var(--hc-warn, #f5b942) 45%, var(--hc-border));
  background: color-mix(in srgb, var(--hc-warn, #f5b942) 10%, var(--hc-sunken));
  color: var(--hc-text);
}}
.collect-issuer-caution-icon {{
  display: inline-flex;
  flex: 0 0 auto;
  margin-top: 1px;
  color: var(--hc-warn, #f5b942);
}}
.collect-issuer-caution-copy {{
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1 1 0;
  min-width: 0;
}}
.collect-issuer-caution-copy strong {{
  font-size: 12px;
  font-weight: 700;
  line-height: 1.3;
  color: var(--hc-text);
}}
.collect-issuer-caution-copy p {{
  margin: 0;
  font-size: 12px;
  line-height: 1.4;
  color: var(--hc-muted);
  overflow-wrap: break-word;
  word-break: normal;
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
        // TextOverflow carousel uses aeon-text-overflow-carousel animation and status pill keeps grid-cell width (0/100%)
        assert!(css.contains(".status-pill [data-aeon-scope=\"text-overflow\"] {\n  display: inline-flex;\n  align-items: center;\n  grid-column: 2;\n  grid-row: 1;\n  width: 0;\n  min-width: 100%;"));
        assert!(css.contains("animation: aeon-text-overflow-carousel var(--aeon-text-overflow-duration, 9s) linear infinite;"));
        assert!(css.contains("@keyframes aeon-text-overflow-carousel"));
        // BSV logo uses object-fit: contain (not cover)
        assert!(css.contains(".bsv-logo {\n  display: block;\n  border-radius: 0;\n  object-fit: contain;"));
        // Collectables tiles always have a visible surface and disable container-type in aeon-native
        assert!(css.contains("container-type: normal;"));
        assert!(css.contains(".collectable-media-fallback {\n  position: absolute;"));
        // Collectables issuer shelf triggers keep all 3 columns (avatar/facepile, body, indicator)
        assert!(css.contains(".collect-collection-trigger {\n  display: grid;\n  width: 100%;\n  align-items: center;\n  grid-template-columns: auto minmax(0, 1fr) auto;"));
        assert!(css.contains(".history-list > li {\n  display: flex;\n  flex-direction: column;\n  align-items: stretch;"));
        assert!(css.contains(".history-row {\n  display: grid;\n  grid-template-columns: 36px minmax(0, 1fr) auto;"));
        assert!(css.contains(".history-list > li.history-row {\n  display: grid;"));
        assert!(css.contains(".dashboard-side > .history-panel .history-row {\n  display: grid;\n  grid-template-columns: 36px minmax(0, 1fr) auto;"));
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
        // No slow :has() selectors in emitted HandCash CSS (benefits both WebKitGTK and aeon-native)
        assert!(!css.contains(":has("), "theme override CSS must not contain :has() selectors");
        assert!(!HANDCASH_AEON_CSS.contains(":has("), "HANDCASH_AEON_CSS must not contain :has() selectors");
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

        // No hardcoded white text on light-mode 3D selected surfaces
        assert!(!css.contains("color: #fafafa;"), "selected surfaces must use var(--hc-nav-selected-ink, #fafafa)");
        assert!(css.contains("[data-aeon-mode=\"light\"] .wallet-account-option.is-selected,"));
        // No dark-only hover fallback left on collect-collection-trigger
        assert!(!css.contains("rgb(255 255 255 / 4%)"));
        // Shared CSS light-mode parity checks
        assert!(HANDCASH_CSS.contains(".fiat-currency-flag > .deferred-image,"));
        assert!(HANDCASH_CSS.contains("html[data-aeon-mode='light'] .wallet-account-option:hover"));
        assert!(HANDCASH_CSS.contains("html[data-aeon-mode='light'] .chat-shell.chat-shell--fullscreen"));
        assert!(HANDCASH_CSS.contains("html[data-aeon-mode='light'] .chat-bubble.is-card"));
        assert!(HANDCASH_CSS.contains("html[data-aeon-mode='light'] .handle-verified-badge"));
        assert!(!HANDCASH_CSS.contains("border: 1px solid rgb(255 255 255 / 8%)"));
    }

    #[test]
    fn snappy_native_overlays_and_handcash_surface_invariants() {
        assert!(HANDCASH_OVERLAYS_JS.contains("__handcashOverlaysInstalled"));
        assert!(HANDCASH_OVERLAYS_JS.contains("placeDropdown"));
        assert!(HANDCASH_OVERLAYS_JS.contains("data-hc-dismiss"));
        let dark = build_theme_override_css(&ResolvedTheme::dark_handcash());
        assert!(dark.contains("[data-aeon-scope=\"tooltip\"][data-aeon-part=\"content\"][data-aeon-native-popup=\"true\"]"));
        assert!(dark.contains("[data-aeon-scope=\"select\"][data-aeon-part=\"content\"][data-aeon-native-popup=\"true\"]"));
        assert!(dark.contains("[data-aeon-scope=\"popover\"][data-aeon-part=\"content\"]"));
        #[cfg(feature = "desktop")]
        {
            let wv = desktop_webview_css();
            assert!(wv.contains("backdrop-filter: none !important;"));
            assert!(wv.contains(".permission-backdrop { position: fixed; inset: 0; }"));
            assert!(wv.contains("animation: aeon-shell-rise 90ms"));
            assert!(wv.contains("animation: none !important;"));
        }
    }

    #[test]
    fn omarchy_system_theme_and_light_brand_logo_parity() {
        let dark_snap = serde_json::json!({
            "ok": true,
            "detected": true,
            "colors": {
                "mode": "dark",
                "name": "Tokyo Night",
                "background": "#1a1b26",
                "darkBackground": "#16161e",
                "darkerBackground": "#13141c",
                "lighterBackground": "#24283b",
                "foreground": "#a9b1d6",
                "darkForeground": "#565f89",
                "lightForeground": "#9aa5ce",
                "brightForeground": "#c0caf5",
                "accent": "#7aa2f7",
                "muted": "#414868",
                "selection": "#292e42",
                "red": "#f7768e",
                "green": "#9ece6a",
            }
        });
        let omarchy_dark = ResolvedTheme::from_omarchy_snapshot(&dark_snap).expect("omarchy dark");
        assert_eq!(omarchy_dark.mode, AeonMode::Dark);
        assert_eq!(omarchy_dark.omarchy_name.as_deref(), Some("Tokyo Night"));
        assert_eq!(omarchy_dark.bg, "#13141c");
        assert_eq!(omarchy_dark.surface, "#1a1b26");
        assert_eq!(omarchy_dark.surface_raised, "#24283b");
        assert_eq!(omarchy_dark.border, "#292e42");
        assert_eq!(omarchy_dark.accent, "#7aa2f7");
        assert_eq!(omarchy_dark.with_preference(AppearancePreference::System), omarchy_dark);
        assert_eq!(omarchy_dark.with_preference(AppearancePreference::Dark), ResolvedTheme::dark_handcash());
        assert_eq!(omarchy_dark.with_preference(AppearancePreference::Light), ResolvedTheme::light_handcash());

        let dark_css = build_theme_override_css(&omarchy_dark);
        assert!(dark_css.contains("--hc-bg: #13141c;"));
        assert!(dark_css.contains("--hc-surface: #1a1b26;"));
        assert!(dark_css.contains("--hc-accent: #7aa2f7;"));
        assert!(dark_css.contains("--hc-accent-deep: #57ff97;"));
        assert!(dark_css.contains("background-color: #1a1b26;"));

        let light_snap = serde_json::json!({
            "ok": true,
            "detected": true,
            "colors": {
                "mode": "light",
                "name": "Rose Pine Dawn",
                "background": "#faf4ed",
                "darkBackground": "#f2e9e1",
                "darkerBackground": "#dfdad9",
                "lighterBackground": "#fffaf3",
                "foreground": "#575279",
                "darkForeground": "#9893a5",
                "lightForeground": "#797593",
                "brightForeground": "#28243d",
                "accent": "#286983",
                "muted": "#9893a5",
                "selection": "#dfdad9",
                "red": "#b4637a",
                "green": "#56949f",
            }
        });
        let omarchy_light = ResolvedTheme::from_omarchy_snapshot(&light_snap).expect("omarchy light");
        assert_eq!(omarchy_light.mode, AeonMode::Light);
        assert_eq!(omarchy_light.omarchy_name.as_deref(), Some("Rose Pine Dawn"));
        assert_eq!(omarchy_light.bg, "#faf4ed");
        assert_eq!(omarchy_light.surface, "#ffffff");
        assert_eq!(omarchy_light.surface_raised, "#f2e9e1");
        assert_eq!(omarchy_light.accent, "#286983");
        // WCAG check: muted ink must remain readable on light paper.
        assert!(contrast_ratio(&omarchy_light.muted, &omarchy_light.bg) >= 4.5);

        let light_css = build_theme_override_css(&omarchy_light);
        assert!(light_css.contains("--hc-bg: #faf4ed;"));
        assert!(light_css.contains("--hc-accent: #286983;"));
        assert!(light_css.contains("--hc-accent-deep: #0a3d22;"));
        assert!(light_css.contains("--hc-glow: #faf4ed;"));
        assert!(light_css.contains("[data-aeon-mode=\"light\"] .brand-logo-mark"));
        let normalized_css = HANDCASH_CSS.replace("\r\n", "\n");
        assert!(normalized_css.contains("html[data-aeon-mode='light'] .brand-logo-mark {\n  background: #000;"));

        // Cache returns identical Arc without recomputing.
        let c1 = cached_theme_override_css(&omarchy_light);
        let c2 = cached_theme_override_css(&omarchy_light);
        assert!(std::sync::Arc::ptr_eq(&c1, &c2));
    }
}
