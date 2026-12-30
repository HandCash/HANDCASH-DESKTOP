// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Declarative screen real estate reservation for HandCash Desktop.
//!
//! Models HandCash's chrome regions (`titlebar`, `compact-dock`, `stage`, `overlays`)
//! via `aeon_core::screen` (`RegionSpec`, `ScreenLayoutInput`, `resolve_screen_layout`,
//! `ViewportInsets`, `clamp_floating_rect`) so the Grid-first `aeon_ui::app_shell` and
//! inset-aware overlays (`toast::Viewport`, `dialog::Positioner`, `CallDock`, permission
//! modals) share one deterministic source of truth for viewport reservation.

use aeon_ui::aeon_core::layout::ClientRect;
use aeon_ui::{
    clamp_floating_rect, layout_mode_for_width, resolve_screen_layout, LayoutMode, RegionSize,
    RegionSlot, RegionSpec, ReservationMode, ScreenLayout, ScreenLayoutInput, ViewportInsets,
    AEON_TOKENS,
};

/// Width threshold (px) at or below which HandCash Desktop switches to compact/mobile layout.
/// Matches `css_scope::COMPACT_MEDIA` (`(max-width: 900px)`), `src/wallet/layoutViewport.ts`
/// (`COMPACT_MAX_WIDTH_PX = 900`), and `src/styles/handcash.css` (`@media (max-width: 900px)`).
pub const HANDCASH_COMPACT_BREAKPOINT_PX: f64 = 900.0;

/// Height (px) reserved by the unlocked desktop top titlebar (`12px` top/bottom + `34px` rail).
pub const HANDCASH_TITLEBAR_HEIGHT_PX: f64 = 58.0;

/// Extra top inset (px) for macOS `hiddenInset` window traffic lights (`36px - 12px`).
pub const HANDCASH_DARWIN_SAFE_TOP_PX: f64 = 24.0;

/// Height (px) reserved by the compact bottom navigation / action bar (`5rem`).
pub const HANDCASH_COMPACT_DOCK_HEIGHT_PX: f64 = 80.0;

/// Default desktop window width/height used for canonical wide layout resolution.
pub const HANDCASH_DEFAULT_WIDE_WIDTH_PX: f64 = 1120.0;
pub const HANDCASH_DEFAULT_WIDE_HEIGHT_PX: f64 = 760.0;

/// Canonical compact reference width used for compact breakpoint reservation resolution.
pub const HANDCASH_DEFAULT_COMPACT_WIDTH_PX: f64 = 420.0;

/// Declarative screen regions when the wallet is unlocked (`AppState::Ready`).
pub const HANDCASH_READY_REGIONS: &[RegionSpec] = &[
    RegionSpec::new("titlebar", RegionSlot::Top, RegionSize::Fixed(HANDCASH_TITLEBAR_HEIGHT_PX))
        .with_priority(0),
    RegionSpec::new("compact-dock", RegionSlot::Bottom, RegionSize::Fixed(0.0))
        .with_mode(ReservationMode::Collapsed)
        .with_compact_mode(ReservationMode::Reserve)
        .with_compact_size(RegionSize::Fixed(HANDCASH_COMPACT_DOCK_HEIGHT_PX))
        .with_priority(1),
    RegionSpec::new("stage", RegionSlot::Main, RegionSize::Auto).with_priority(2),
    RegionSpec::new("overlays", RegionSlot::Overlay, RegionSize::Auto)
        .with_mode(ReservationMode::Overlay)
        .with_priority(3),
];

/// Declarative screen regions while booting, onboarding, locked, or failed.
/// Both titlebar and compact dock collapse so the auth canvas runs full-bleed.
pub const HANDCASH_AUTH_REGIONS: &[RegionSpec] = &[
    RegionSpec::new("titlebar", RegionSlot::Top, RegionSize::Fixed(0.0))
        .with_mode(ReservationMode::Collapsed)
        .with_priority(0),
    RegionSpec::new("compact-dock", RegionSlot::Bottom, RegionSize::Fixed(0.0))
        .with_mode(ReservationMode::Collapsed)
        .with_priority(1),
    RegionSpec::new("stage", RegionSlot::Main, RegionSize::Auto).with_priority(2),
    RegionSpec::new("overlays", RegionSlot::Overlay, RegionSize::Auto)
        .with_mode(ReservationMode::Overlay)
        .with_priority(3),
];

/// Resolve HandCash Desktop's screen layout and cumulative [`ViewportInsets`] for a given
/// viewport size, unlock state, and macOS titlebar safe-area flag.
pub fn resolve_handcash_shell_layout(
    viewport_width: f64,
    viewport_height: f64,
    unlocked: bool,
    darwin_titlebar_inset: bool,
) -> ScreenLayout {
    let safe_area = if darwin_titlebar_inset && unlocked {
        ViewportInsets::new(HANDCASH_DARWIN_SAFE_TOP_PX, 0.0, 0.0, 0.0)
    } else {
        ViewportInsets::ZERO
    };
    let regions = if unlocked {
        HANDCASH_READY_REGIONS
    } else {
        HANDCASH_AUTH_REGIONS
    };
    resolve_screen_layout(
        &ScreenLayoutInput::new(
            ClientRect {
                left: 0.0,
                top: 0.0,
                width: viewport_width,
                height: viewport_height,
            },
            regions,
        )
        .with_safe_area(safe_area)
        .with_compact_breakpoint(HANDCASH_COMPACT_BREAKPOINT_PX),
    )
}

/// Classify a HandCash Desktop viewport width into [`LayoutMode::Wide`] or [`LayoutMode::Compact`].
pub fn handcash_layout_mode(viewport_width: f64) -> LayoutMode {
    layout_mode_for_width(viewport_width, HANDCASH_COMPACT_BREAKPOINT_PX)
}

/// Position and clamp an anchored floating surface (popover, account/fiat menu, tooltip)
/// strictly inside the unreserved main canvas of a resolved [`ScreenLayout`].
#[allow(clippy::too_many_arguments)]
pub fn clamp_handcash_popover(
    anchor: ClientRect,
    floating_w: f64,
    floating_h: f64,
    layout: &ScreenLayout,
    prefer_top: bool,
    align: &str,
    gutter: f64,
    pad: f64,
) -> (f64, f64) {
    clamp_floating_rect(
        anchor,
        floating_w,
        floating_h,
        layout.viewport,
        layout.insets,
        prefer_top,
        align,
        gutter,
        pad,
    )
}

/// Emit declarative shell reservation CSS custom properties and inset-aware overlay rules
/// derived directly from [`resolve_handcash_shell_layout`] and [`AEON_TOKENS`].
///
/// Concrete scalar `--aeon-inset-*` values are emitted per state and breakpoint so
/// `aeon-native`'s CSS `calc()` evaluator resolves two-term overlay offsets (such as
/// `calc(var(--aeon-inset-bottom, 0px) + var(--aeon-space-5))`) identically across wide
/// and compact viewports.
pub fn build_shell_reservation_css(darwin_titlebar_inset: bool) -> String {
    let wide = resolve_handcash_shell_layout(
        HANDCASH_DEFAULT_WIDE_WIDTH_PX,
        HANDCASH_DEFAULT_WIDE_HEIGHT_PX,
        true,
        darwin_titlebar_inset,
    );
    let compact = resolve_handcash_shell_layout(
        HANDCASH_DEFAULT_COMPACT_WIDTH_PX,
        HANDCASH_DEFAULT_WIDE_HEIGHT_PX,
        true,
        darwin_titlebar_inset,
    );
    let auth = resolve_handcash_shell_layout(
        HANDCASH_DEFAULT_WIDE_WIDTH_PX,
        HANDCASH_DEFAULT_WIDE_HEIGHT_PX,
        false,
        darwin_titlebar_inset,
    );

    let wide_insets = wide.to_css_vars();
    let compact_insets = compact.to_css_vars();
    let auth_insets = auth.to_css_vars();
    let wide_header_px = wide.insets.top.round() as i64;
    let compact_dock_px = compact.insets.bottom.round() as i64;
    let z_modal = AEON_TOKENS.z_index.modal;
    let z_overlay = AEON_TOKENS.z_index.overlay;
    let z_toast = AEON_TOKENS.z_index.toast;
    let compact_bp = HANDCASH_COMPACT_BREAKPOINT_PX as u32;

    format!(
        r#"
/* ── Aeon UI P2 Grid-first AppShell & declarative screen reservation ── */
[data-aeon-scope="appShell"][data-aeon-part="root"].app-shell {{
  width: 100%;
  height: 100%;
  max-height: 100vh;
  overflow: hidden;
  --aeon-shell-header: {wide_header_px}px;
  --aeon-shell-subheader: 0px;
  --aeon-shell-footer: 0px;
  --aeon-shell-dock: 0px;
  --aeon-shell-aside: 0px;
  {wide_insets}
}}
[data-aeon-scope="appShell"][data-aeon-part="root"].app-shell:not([data-app-state="ready"]) {{
  grid-template-columns: minmax(0, 1fr);
  grid-template-rows: minmax(0, 1fr);
  grid-template-areas: "body";
  --aeon-shell-header: 0px;
  --aeon-shell-dock: 0px;
  {auth_insets}
}}
[data-aeon-scope="appShell"][data-aeon-part="root"].app-shell > [data-aeon-part="header"].titlebar.aeon-titlebar {{
  min-height: 0;
  padding-top: calc(12px + env(safe-area-inset-top, 0px));
  padding-right: calc(20px + env(safe-area-inset-right, 0px));
  padding-bottom: 12px;
  padding-left: calc(20px + env(safe-area-inset-left, 0px));
}}
[data-aeon-scope="appShell"][data-aeon-part="root"].app-shell:not([data-app-state="ready"]) > [data-aeon-part="content"].stage {{
  padding-top: env(safe-area-inset-top, 0px);
  padding-right: env(safe-area-inset-right, 0px);
  padding-bottom: env(safe-area-inset-bottom, 0px);
  padding-left: env(safe-area-inset-left, 0px);
}}
[data-aeon-scope="appShell"][data-aeon-part="root"].app-shell > [data-aeon-part="content"].stage {{
  min-height: 0;
  height: 100%;
  overflow: hidden;
}}
@media (max-width: {compact_bp}px) {{
  [data-aeon-scope="appShell"][data-aeon-part="root"].app-shell[data-app-state="ready"] {{
    --aeon-shell-dock: {compact_dock_px}px;
    {compact_insets}
  }}
  [data-aeon-scope="appShell"][data-aeon-part="root"].app-shell[data-app-state="ready"] > [data-aeon-part="content"].stage {{
    padding-left: calc(10px + env(safe-area-inset-left, 0px)) !important;
    padding-right: calc(10px + env(safe-area-inset-right, 0px)) !important;
    padding-bottom: 0 !important;
  }}
  [data-aeon-scope="appShell"][data-aeon-part="root"].app-shell .wallet-nav-bar {{
    width: 100%;
    margin: 0 !important;
    padding-top: 0;
    padding-right: env(safe-area-inset-right, 0px);
    padding-bottom: env(safe-area-inset-bottom, 0px);
    padding-left: env(safe-area-inset-left, 0px);
    box-sizing: border-box;
  }}
  [data-aeon-scope="toast"][data-aeon-part="viewport"].update-toast-viewport,
  [data-aeon-scope="toast"][data-aeon-part="viewport"].screenshot-toast-viewport {{
    left: calc(var(--aeon-inset-left, 0px) + var(--aeon-space-4, 16px));
    right: calc(var(--aeon-inset-right, 0px) + var(--aeon-space-4, 16px));
    align-items: stretch;
  }}
  [data-aeon-scope="toast"][data-aeon-part="viewport"].update-toast-viewport > .aeonToast__root,
  [data-aeon-scope="toast"][data-aeon-part="viewport"].screenshot-toast-viewport > .aeonToast__root {{
    min-width: 0;
    width: 100%;
    max-width: none;
  }}
}}

/* Inset-aware floating overlays (toasts, call dock, permission positioner) */
[data-aeon-scope="toast"][data-aeon-part="viewport"].update-toast-viewport,
[data-aeon-scope="toast"][data-aeon-part="viewport"].screenshot-toast-viewport {{
  z-index: var(--aeon-z-toast, {z_toast});
  bottom: calc(var(--aeon-inset-bottom, 0px) + var(--aeon-space-4, 16px));
  right: calc(var(--aeon-inset-right, 0px) + var(--aeon-space-4, 16px));
}}
[data-aeon-scope="call-dock"] {{
  z-index: var(--aeon-z-overlay, {z_overlay});
  right: calc(var(--aeon-inset-right, 0px) + var(--aeon-space-4, 16px));
  bottom: calc(var(--aeon-inset-bottom, 0px) + var(--aeon-space-4, 16px));
}}
[data-aeon-scope="dialog"][data-aeon-part="positioner"].permission-positioner,
.permission-positioner {{
  z-index: calc(var(--aeon-z-modal, {z_modal}) + 1);
  top: var(--aeon-inset-top, 0px);
  right: var(--aeon-inset-right, 0px);
  bottom: var(--aeon-inset-bottom, 0px);
  left: var(--aeon-inset-left, 0px);
}}
.permission-positioner > .modal,
.permission-positioner > .permission-modal {{
  pointer-events: auto;
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_wide_compact_darwin_and_auth_shell_reservations() {
        let wide = resolve_handcash_shell_layout(1120.0, 760.0, true, false);
        assert_eq!(wide.layout_mode, LayoutMode::Wide);
        assert_eq!(wide.insets, ViewportInsets::new(58.0, 0.0, 0.0, 0.0));
        assert_eq!(wide.main.top, 58.0);
        assert_eq!(wide.main.height, 702.0);
        assert_eq!(wide.main.width, 1120.0);
        assert!(wide.region("titlebar").unwrap().visible);
        assert!(!wide.region("compact-dock").unwrap().visible);

        let compact = resolve_handcash_shell_layout(420.0, 760.0, true, false);
        assert_eq!(compact.layout_mode, LayoutMode::Compact);
        assert_eq!(compact.insets, ViewportInsets::new(58.0, 0.0, 80.0, 0.0));
        assert_eq!(compact.main.top, 58.0);
        assert_eq!(compact.main.height, 622.0);
        assert!(compact.region("compact-dock").unwrap().visible);

        let darwin = resolve_handcash_shell_layout(1120.0, 760.0, true, true);
        assert_eq!(darwin.insets, ViewportInsets::new(82.0, 0.0, 0.0, 0.0));

        let auth = resolve_handcash_shell_layout(420.0, 760.0, false, true);
        assert_eq!(auth.insets, ViewportInsets::ZERO);
        assert_eq!(auth.main.top, 0.0);
        assert_eq!(auth.main.height, 760.0);
        assert!(!auth.region("titlebar").unwrap().visible);
    }

    #[test]
    fn floating_overlay_clamps_inside_unreserved_compact_canvas() {
        let compact = resolve_handcash_shell_layout(420.0, 760.0, true, false);
        // Anchor near the bottom of the compact viewport where opening downward would overlap the 80px dock.
        let (left, top) = clamp_handcash_popover(
            ClientRect {
                left: 140.0,
                top: 640.0,
                width: 120.0,
                height: 36.0,
            },
            260.0,
            120.0,
            &compact,
            false,
            "start",
            6.0,
            16.0,
        );
        // Must flip/clamp above 760 - 80 (dock) - 16 (pad) = 664 and below 58 (titlebar) + 16 = 74
        assert!(top + 120.0 <= 664.0 + 1e-6, "top={top}");
        assert!(top >= 74.0 - 1e-6, "top={top}");
        assert!(left >= 16.0 - 1e-6 && left + 260.0 <= 404.0 + 1e-6, "left={left}");
    }

    #[test]
    fn reservation_css_emits_scalar_insets_and_token_z_indices() {
        let css = build_shell_reservation_css(false);
        assert!(css.contains("@media (max-width: 900px)"));
        assert!(css.contains("--aeon-inset-top: 58px;"));
        assert!(css.contains("--aeon-inset-bottom: 0px;"));
        assert!(css.contains("--aeon-inset-bottom: 80px;"));
        assert!(css.contains("var(--aeon-z-toast"));
        assert!(css.contains("var(--aeon-z-overlay"));
        assert!(css.contains("var(--aeon-z-modal"));
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn grid_app_shell_and_inset_toast_resolve_in_aeon_native() {
        use aeon_ui::{app_shell, toast, AeonMode};
        use aeon_ui::aeon_primitives::AsideState;
        use dioxus::prelude::*;

        fn shell_fixture() -> Element {
            let css = crate::theme::HANDCASH_AEON_CSS.as_str();
            let ov = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
            rsx! {
                style { "data-aeon-default-styles": "included", "{css}" }
                style { "{ov}" }
                div {
                    class: "hc-root",
                    "data-hc": "",
                    "data-aeon-theme": "handcash",
                    "data-aeon-mode": AeonMode::Dark.as_str(),
                    app_shell::Root {
                        aside: AsideState::Collapsed,
                        dock_visible: false,
                        observe_layout_mode: false,
                        class: "app-shell",
                        "data-app-state": "ready",
                        app_shell::Header {
                            class: "titlebar aeon-titlebar",
                            style: "height: 58px;",
                            span { "HandCash" }
                        }
                        app_shell::Content {
                            class: "stage",
                            div { class: "stage-body", "Main content" }
                        }
                        toast::Viewport {
                            placement: toast::ToastPlacement::BottomEnd,
                            class: "aeonToast__viewport update-toast-viewport",
                            div { style: "width: 240px; height: 48px;", "Update ready" }
                        }
                    }
                }
            }
        }

        // Wide 1120x760: header at top (58px), stage occupies remaining 702px, toast clears bottom by 16px.
        let wide = aeon_native::AeonNativeSession::new(shell_fixture, 1120.0, 760.0);
        let header = wide.tree.nodes.iter().flatten().find(|n| n.attr("data-aeon-part") == Some("header")).expect("header");
        let content = wide.tree.nodes.iter().flatten().find(|n| n.attr("data-aeon-part") == Some("content")).expect("content");
        let toast_vp = wide.tree.nodes.iter().flatten().find(|n| n.attr("data-aeon-scope") == Some("toast") && n.attr("data-aeon-part") == Some("viewport")).expect("toast viewport");
        let h_rect = wide.layout.get(header.id).expect("header layout").abs_rect;
        let c_rect = wide.layout.get(content.id).expect("content layout").abs_rect;
        let t_rect = wide.layout.get(toast_vp.id).expect("toast layout").abs_rect;
        assert!((h_rect.height - 58.0).abs() < 2.0, "wide header height={}", h_rect.height);
        assert!((c_rect.y - h_rect.height).abs() < 2.0, "wide content y={} header={}", c_rect.y, h_rect.height);
        assert!((c_rect.height - (760.0 - h_rect.height)).abs() < 2.0, "wide content h={}", c_rect.height);
        assert!(t_rect.y + t_rect.height <= 760.0 - 15.0, "wide toast rect={t_rect:?}");

        // Compact 420x760: toast viewport lifts above the 80px compact dock (+ 16px = 96px from bottom).
        let compact = aeon_native::AeonNativeSession::new(shell_fixture, 420.0, 760.0);
        let ct_vp = compact.tree.nodes.iter().flatten().find(|n| n.attr("data-aeon-scope") == Some("toast") && n.attr("data-aeon-part") == Some("viewport")).expect("compact toast viewport");
        let ct_rect = compact.layout.get(ct_vp.id).expect("compact toast layout").abs_rect;
        assert!(ct_rect.y + ct_rect.height <= 760.0 - 95.0, "compact toast must clear 80px dock + 16px margin, got {ct_rect:?}");
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn mobile_safe_area_insets_clear_android_status_bar() {
        use aeon_ui::aeon_primitives::AsideState;
        use aeon_ui::{app_shell, AeonMode};
        use dioxus::prelude::*;

        fn mobile_shell_fixture() -> Element {
            let css = crate::theme::HANDCASH_AEON_CSS.as_str();
            let ov = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
            rsx! {
                style { "data-aeon-default-styles": "included", "{css}" }
                style { "{ov}" }
                div {
                    class: "hc-root",
                    "data-hc": "",
                    "data-aeon-theme": "handcash",
                    "data-aeon-mode": AeonMode::Dark.as_str(),
                    app_shell::Root {
                        aside: AsideState::Collapsed,
                        dock_visible: false,
                        observe_layout_mode: false,
                        class: "app-shell",
                        "data-app-state": "ready",
                        app_shell::Header {
                            class: "titlebar aeon-titlebar",
                            span { class: "brand-name", "HandCash" }
                        }
                        app_shell::Content {
                            class: "stage",
                            div { class: "stage-body", "Main content" }
                        }
                    }
                }
            }
        }

        let mut session = aeon_native::AeonNativeSession::new(mobile_shell_fixture, 390.0, 844.0);
        let safe = aeon_native::InsetEdges::new(48.0, 0.0, 24.0, 0.0);
        session.set_viewport_insets(aeon_native::ViewportInsets::new(safe, aeon_native::InsetEdges::default()));
        session.sync();

        let header = session.tree.nodes.iter().flatten().find(|n| n.attr("data-aeon-part") == Some("header")).expect("header");
        let brand = session.tree.nodes.iter().flatten().find(|n| n.attr("class") == Some("brand-name")).expect("brand");
        let content = session.tree.nodes.iter().flatten().find(|n| n.attr("data-aeon-part") == Some("content")).expect("content");
        let h_rect = session.layout.get(header.id).expect("header layout").abs_rect;
        let b_rect = session.layout.get(brand.id).expect("brand layout").abs_rect;
        let c_rect = session.layout.get(content.id).expect("content layout").abs_rect;

        assert!(b_rect.y >= 58.0, "brand content must clear 48px status bar + 12px padding, got y={}", b_rect.y);
        assert!(h_rect.height >= 72.0, "header must expand for 48px top safe-area inset, got h={}", h_rect.height);
        assert!(c_rect.y >= h_rect.height - 1.0, "stage must sit below expanded header: c_y={} h={}", c_rect.y, h_rect.height);
    }
}
