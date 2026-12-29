//! Browser and Desktop WebView DOM interop helpers for `aeon-dioxus`.
//!
//! Uses Dioxus's renderer-agnostic `document::eval` channel (`eval.send` / `dioxus.recv`)
//! so untrusted strings are never interpolated into JavaScript, works identically on
//! `dioxus-web` (WASM) and `dioxus-desktop` (WebView), and gracefully no-ops under `dioxus-ssr`.

use aeon_core::{LayoutMode, ViewportInsets, DEFAULT_COMPACT_MQ};
use aeon_primitives::RangeThumb;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_UID: AtomicUsize = AtomicUsize::new(1);

/// Returns `true` if `attributes` already contains an attribute with `name`.
pub fn has_attr(attributes: &[Attribute], name: &str) -> bool {
    attributes.iter().any(|attr| attr.name == name)
}

/// Extract the string value of an attribute named `name` from `attributes`, if present.
pub fn attr_str(attributes: &[Attribute], name: &str) -> Option<String> {
    attributes.iter().find_map(|attr| {
        if attr.name == name {
            match &attr.value {
                dioxus::core::AttributeValue::Text(s) => Some(s.clone()),
                _ => None,
            }
        } else {
            None
        }
    })
}

/// Merge an inline CSS prefix (such as `--aeon-inset-*` custom properties) with any existing
/// `style` attribute in `attributes`, returning `(merged_style, remaining_attributes)`.
pub fn merge_style_attr(
    prefix: Option<String>,
    mut attributes: Vec<Attribute>,
) -> (Option<String>, Vec<Attribute>) {
    let Some(prefix) = prefix else {
        return (None, attributes);
    };
    if prefix.trim().is_empty() {
        return (None, attributes);
    }
    let mut extra = Vec::new();
    attributes.retain(|attr| {
        if attr.name == "style" {
            if let dioxus::core::AttributeValue::Text(s) = &attr.value {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    extra.push(trimmed.to_string());
                }
            }
            false
        } else {
            true
        }
    });
    if extra.is_empty() {
        (Some(prefix), attributes)
    } else {
        (Some(format!("{prefix} {}", extra.join(" "))), attributes)
    }
}

/// Generate a unique DOM element id scoped to Aeon (`aeon-{prefix}-{seq}`).
pub fn next_uid(prefix: &str) -> String {
    let seq = NEXT_UID.fetch_add(1, Ordering::Relaxed);
    format!("aeon-{prefix}-{seq}")
}

/// Pure pointer-to-value math for single and range sliders.
///
/// Maps `client_x` inside `[rect_left, rect_left + rect_width]` onto `[min, max]`,
/// clamped to `[min, max]`. Returns `min` if the track has non-positive width.
pub fn slider_value_from_client_x(
    client_x: f64,
    rect_left: f64,
    rect_width: f64,
    min: f64,
    max: f64,
) -> f64 {
    if !rect_width.is_finite() || rect_width <= 0.0 || min >= max {
        return min;
    }
    let ratio = ((client_x - rect_left) / rect_width).clamp(0.0, 1.0);
    min + ratio * (max - min)
}

/// Pick the thumb (`Start` or `End`) closest to `value` on a `RangeSlider` track click.
pub fn nearest_range_thumb(value: f64, values: [f64; 2]) -> RangeThumb {
    let dist_start = (value - values[0]).abs();
    let dist_end = (value - values[1]).abs();
    if dist_start <= dist_end {
        RangeThumb::Start
    } else {
        RangeThumb::End
    }
}

/// Return the active [`dioxus_document::Document`] context if running inside a
/// live Dioxus runtime backed by a DOM/WebView document (returns `None` under
/// `aeon-native`, `dioxus-ssr`, or outside a runtime).
pub(crate) fn try_document() -> Option<std::rc::Rc<dyn dioxus_document::Document>> {
    if dioxus::core::Runtime::try_current().is_none() {
        return None;
    }
    dioxus::core::try_consume_context::<std::rc::Rc<dyn dioxus_document::Document>>()
}

/// Run a registered JS cleanup hook on `window.__aeonCleanups[key]` if present.
///
/// Runs synchronously without `spawn(...)` so calling it from `use_drop` never
/// schedules an orphaned task on a scope that `dioxus-core` is tearing down,
/// and no-ops cleanly under non-WebView renderers (`aeon-native`, `dioxus-ssr`)
/// where no `dioxus_document::Document` context is registered.
pub fn cleanup_layer(key: &str) {
    let Some(doc) = try_document() else {
        return;
    };
    let eval = doc.eval(
        r#"
        const key = await dioxus.recv();
        if (typeof window !== 'undefined' && window.__aeonCleanups && window.__aeonCleanups[key]) {
            try { window.__aeonCleanups[key](); } catch (_) {}
            delete window.__aeonCleanups[key];
        }
        "#
        .to_string(),
    );
    let _ = eval.send(key);
}

/// Programmatically focus a DOM element by its `id` (no-op in SSR / native).
pub fn focus_element_by_id(id: &str) {
    let Some(doc) = try_document() else {
        return;
    };
    let eval = doc.eval(
        r#"
        const id = await dioxus.recv();
        if (typeof document !== 'undefined') {
            const el = document.getElementById(id);
            if (el && typeof el.focus === 'function') {
                el.focus();
            }
        }
        "#
        .to_string(),
    );
    let _ = eval.send(id);
}

/// Copy `text` to the system clipboard via `navigator.clipboard.writeText`.
/// Returns `false` in SSR / native or when clipboard access is unavailable/denied.
pub async fn copy_to_clipboard(text: String) -> bool {
    let Some(doc) = try_document() else {
        return false;
    };
    let eval = doc.eval(
        r#"
        const text = await dioxus.recv();
        try {
            if (typeof navigator !== 'undefined' && navigator.clipboard && navigator.clipboard.writeText) {
                await navigator.clipboard.writeText(text);
                return true;
            }
        } catch (_) {}
        return false;
        "#
        .to_string(),
    );
    if eval.send(text).is_err() {
        return false;
    }
    eval.join::<bool>().await.unwrap_or(false)
}

/// Sleep for `ms` milliseconds on interactive Web/Desktop runtimes (no-op if eval unsupported).
pub async fn sleep_ms(ms: u64) {
    let Some(doc) = try_document() else {
        return;
    };
    let eval = doc.eval(
        r#"
        const ms = await dioxus.recv();
        await new Promise((resolve) => setTimeout(resolve, ms));
        return true;
        "#
        .to_string(),
    );
    if eval.send(ms).is_ok() {
        let _ = eval.join::<bool>().await;
    }
}

/// Modal focus trap + document-level Escape dismissal + ref-counted body scroll lock.
///
/// While `active` is `true`:
/// - Saves `document.activeElement` and focuses the first visible focusable element inside
///   `#container_id` (falling back to `#container_id` itself).
/// - Cycles `Tab` / `Shift+Tab` inside `#container_id`, skipping hidden, disabled, or `inert` nodes.
/// - Dispatches `on_escape` on document-level `Escape`.
/// - Locks `document.body.style.overflow = "hidden"` using a reference counter so nested dialogs
///   don't prematurely unlock scroll.
/// - Restores focus and scroll lock cleanly when `active` turns `false` or the component drops.
pub fn use_focus_trap(container_id: String, active: bool, on_escape: Callback<()>) {
    let cleanup_key = format!("trap:{container_id}");
    let drop_key = cleanup_key.clone();

    use_effect(use_reactive(
        (&container_id, &active),
        move |(container_id, active)| {
            let key = format!("trap:{container_id}");
            if !active {
                cleanup_layer(&key);
                return;
            }
            let Some(doc) = try_document() else {
                return;
            };
            spawn(async move {
                let mut eval = doc.eval(
                    r#"
                    const [key, containerId] = await dioxus.recv();
                    if (typeof document === 'undefined') return;
                    window.__aeonCleanups = window.__aeonCleanups || {};
                    if (window.__aeonCleanups[key]) {
                        try { window.__aeonCleanups[key](); } catch (_) {}
                    }
                    const prevFocus = document.activeElement;
                    const FOCUSABLE = 'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';
                    const isVisible = (el) => {
                        if (!el || el.hasAttribute('disabled') || el.closest('[inert]')) return false;
                        const style = window.getComputedStyle(el);
                        return style.display !== 'none' && style.visibility !== 'hidden';
                    };
                    const getFocusables = (root) => Array.from(root.querySelectorAll(FOCUSABLE)).filter(isVisible);

                    // Focus after current microtask so freshly mounted content is in DOM.
                    queueMicrotask(() => {
                        const root = document.getElementById(containerId);
                        if (!root) return;
                        const nodes = getFocusables(root);
                        if (nodes.length > 0) {
                            nodes[0].focus();
                        } else if (typeof root.focus === 'function') {
                            root.focus();
                        }
                    });

                    // Ref-counted body scroll lock.
                    window.__aeonScrollLocks = (window.__aeonScrollLocks || 0) + 1;
                    if (window.__aeonScrollLocks === 1) {
                        window.__aeonPrevOverflow = document.body.style.overflow;
                        document.body.style.overflow = 'hidden';
                    }

                    const onKeyDown = (e) => {
                        const root = document.getElementById(containerId);
                        if (!root) return;
                        if (e.key === 'Escape') {
                            e.preventDefault();
                            dioxus.send('escape');
                            return;
                        }
                        if (e.key !== 'Tab') return;
                        const nodes = getFocusables(root);
                        if (nodes.length === 0) {
                            e.preventDefault();
                            root.focus();
                            return;
                        }
                        const first = nodes[0];
                        const last = nodes[nodes.length - 1];
                        const current = document.activeElement;
                        if (e.shiftKey) {
                            if (current === first || !root.contains(current)) {
                                e.preventDefault();
                                last.focus();
                            }
                        } else if (current === last || !root.contains(current)) {
                            e.preventDefault();
                            first.focus();
                        }
                    };

                    document.addEventListener('keydown', onKeyDown, true);
                    window.__aeonCleanups[key] = () => {
                        document.removeEventListener('keydown', onKeyDown, true);
                        window.__aeonScrollLocks = Math.max(0, (window.__aeonScrollLocks || 1) - 1);
                        if (window.__aeonScrollLocks === 0) {
                            document.body.style.overflow = window.__aeonPrevOverflow || '';
                        }
                        if (prevFocus && typeof prevFocus.focus === 'function' && document.contains(prevFocus)) {
                            prevFocus.focus();
                        }
                    };
                    "#
                    .to_string(),
                );
                if eval.send((key, container_id)).is_err() {
                    return;
                }
                while let Ok(msg) = eval.recv::<String>().await {
                    if msg == "escape" {
                        on_escape.call(());
                    }
                }
            });
        },
    ));

    use_drop(move || {
        cleanup_layer(&drop_key);
    });
}

/// Document-level click-outside + Escape dismiss listener for floating surfaces
/// (`Popover`, `Menu`, `Select`).
pub fn use_dismissable_layer(
    root_id: String,
    active: bool,
    on_outside: Callback<()>,
    on_escape: Callback<()>,
) {
    let drop_key = format!("dismiss:{root_id}");

    use_effect(use_reactive((&root_id, &active), move |(root_id, active)| {
        let key = format!("dismiss:{root_id}");
        if !active {
            cleanup_layer(&key);
            return;
        }
        let Some(doc) = try_document() else {
            return;
        };
        spawn(async move {
            let mut eval = doc.eval(
                r#"
                const [key, rootId] = await dioxus.recv();
                if (typeof document === 'undefined') return;
                window.__aeonCleanups = window.__aeonCleanups || {};
                if (window.__aeonCleanups[key]) {
                    try { window.__aeonCleanups[key](); } catch (_) {}
                }
                const onPointerDown = (e) => {
                    const root = document.getElementById(rootId);
                    if (root && !root.contains(e.target)) {
                        dioxus.send('outside');
                    }
                };
                const onKeyDown = (e) => {
                    if (e.key === 'Escape') {
                        dioxus.send('escape');
                    }
                };
                document.addEventListener('pointerdown', onPointerDown, true);
                document.addEventListener('keydown', onKeyDown, true);
                window.__aeonCleanups[key] = () => {
                    document.removeEventListener('pointerdown', onPointerDown, true);
                    document.removeEventListener('keydown', onKeyDown, true);
                };
                "#
                .to_string(),
            );
            if eval.send((key, root_id)).is_err() {
                return;
            }
            while let Ok(msg) = eval.recv::<String>().await {
                match msg.as_str() {
                    "outside" => on_outside.call(()),
                    "escape" => on_escape.call(()),
                    _ => {}
                }
            }
        });
    }));

    use_drop(move || {
        cleanup_layer(&drop_key);
    });
}

/// Programmatically click a DOM element by its `id` (no-op in SSR / native).
pub fn click_element_by_id(id: &str) {
    let Some(doc) = try_document() else {
        return;
    };
    let eval = doc.eval(
        r#"
        const id = await dioxus.recv();
        if (typeof document !== 'undefined') {
            const el = document.getElementById(id);
            if (el && typeof el.click === 'function') {
                el.click();
            }
        }
        "#
        .to_string(),
    );
    let _ = eval.send(id);
}

/// Preferred placement for an anchored floating surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AnchorPlacement {
    #[default]
    BottomStart,
    BottomEnd,
    Bottom,
    TopStart,
    TopEnd,
    Top,
}

impl AnchorPlacement {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BottomStart => "bottom-start",
            Self::BottomEnd => "bottom-end",
            Self::Bottom => "bottom",
            Self::TopStart => "top-start",
            Self::TopEnd => "top-end",
            Self::Top => "top",
        }
    }
}

/// Observe real DOM scroll & resize geometry for `#viewport_id` and emit [`aeon_core::ScrollMetrics`].
///
/// No-ops cleanly under `dioxus-ssr`.
pub fn use_scroll_observer(viewport_id: String, on_metrics: Callback<aeon_core::ScrollMetrics>) {
    let drop_key = format!("scroll:{viewport_id}");

    use_effect(use_reactive((&viewport_id,), move |(viewport_id,)| {
        let key = format!("scroll:{viewport_id}");
        let Some(doc) = try_document() else {
            return;
        };
        spawn(async move {
            let mut eval = doc.eval(
                r#"
                const [key, viewportId] = await dioxus.recv();
                if (typeof window === 'undefined' || typeof document === 'undefined') return;
                window.__aeonCleanups = window.__aeonCleanups || {};
                if (window.__aeonCleanups[key]) {
                    try { window.__aeonCleanups[key](); } catch (_) {}
                }
                const emit = () => {
                    const el = document.getElementById(viewportId);
                    if (!el) return;
                    dioxus.send([
                        el.scrollTop || 0,
                        el.scrollHeight || 0,
                        el.clientHeight || 0,
                        el.scrollLeft || 0,
                        el.scrollWidth || 0,
                        el.clientWidth || 0,
                    ]);
                };
                const bind = () => {
                    const el = document.getElementById(viewportId);
                    if (!el) return;
                    emit();
                    const onScroll = () => emit();
                    el.addEventListener('scroll', onScroll, { passive: true });
                    let ro = null;
                    if (typeof ResizeObserver !== 'undefined') {
                        ro = new ResizeObserver(() => emit());
                        ro.observe(el);
                    }
                    window.addEventListener('resize', onScroll, { passive: true });
                    window.__aeonCleanups[key] = () => {
                        el.removeEventListener('scroll', onScroll);
                        window.removeEventListener('resize', onScroll);
                        if (ro) ro.disconnect();
                    };
                };
                queueMicrotask(bind);
                requestAnimationFrame(emit);
                "#
                .to_string(),
            );
            if eval.send((key, viewport_id)).is_err() {
                return;
            }
            while let Ok(vals) = eval.recv::<[f64; 6]>().await {
                on_metrics.call(aeon_core::ScrollMetrics {
                    scroll_top: vals[0],
                    scroll_height: vals[1],
                    client_height: vals[2],
                    scroll_left: vals[3],
                    scroll_width: vals[4],
                    client_width: vals[5],
                });
            }
        });
    }));

    use_drop(move || {
        cleanup_layer(&drop_key);
    });
}

/// Observe a responsive CSS media query (default [`DEFAULT_COMPACT_MQ`]) and emit
/// [`LayoutMode::Compact`] / [`LayoutMode::Wide`] whenever the viewport crosses the breakpoint.
///
/// Cleanly no-ops under `dioxus-ssr` or when `active` is `false`.
pub fn use_layout_mode_observer(
    compact_query: Option<String>,
    active: bool,
    on_mode: Callback<LayoutMode>,
) {
    let observer_id = use_hook(|| next_uid("layout-mode"));
    let drop_key = format!("layout-mode:{observer_id}");
    let query = compact_query.unwrap_or_else(|| DEFAULT_COMPACT_MQ.to_string());

    use_effect(use_reactive(
        (&observer_id, &query, &active),
        move |(observer_id, query, active)| {
            let key = format!("layout-mode:{observer_id}");
            if !active {
                cleanup_layer(&key);
                return;
            }
            let Some(doc) = try_document() else {
                return;
            };
            spawn(async move {
                let mut eval = doc.eval(
                    r#"
                    const [key, query] = await dioxus.recv();
                    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
                    window.__aeonCleanups = window.__aeonCleanups || {};
                    if (window.__aeonCleanups[key]) {
                        try { window.__aeonCleanups[key](); } catch (_) {}
                    }
                    const mql = window.matchMedia(query);
                    const emit = () => {
                        dioxus.send(mql.matches ? 'compact' : 'wide');
                    };
                    emit();
                    const onChange = () => emit();
                    if (typeof mql.addEventListener === 'function') {
                        mql.addEventListener('change', onChange);
                    } else if (typeof mql.addListener === 'function') {
                        mql.addListener(onChange);
                    }
                    window.__aeonCleanups[key] = () => {
                        if (typeof mql.removeEventListener === 'function') {
                            mql.removeEventListener('change', onChange);
                        } else if (typeof mql.removeListener === 'function') {
                            mql.removeListener(onChange);
                        }
                    };
                    "#
                    .to_string(),
                );
                if eval.send((key, query)).is_err() {
                    return;
                }
                while let Ok(msg) = eval.recv::<String>().await {
                    let mode = match msg.as_str() {
                        "compact" => LayoutMode::Compact,
                        _ => LayoutMode::Wide,
                    };
                    on_mode.call(mode);
                }
            });
        },
    ));

    use_drop(move || {
        cleanup_layer(&drop_key);
    });
}

/// Anchor a floating positioner (`#positioner_id`) to `#trigger_id` with inset-aware viewport
/// clamping and automatic bottom/top flip. Updates on scroll and resize while `active`.
pub fn use_anchor_position(
    trigger_id: String,
    positioner_id: String,
    active: bool,
    match_width: bool,
) {
    use_anchor_position_with(
        trigger_id,
        positioner_id,
        active,
        match_width,
        AnchorPlacement::BottomStart,
    );
}

/// Anchor a floating positioner (`#positioner_id`) to `#trigger_id` with explicit [`AnchorPlacement`],
/// automatically honoring reserved `--aeon-inset-*` custom properties and any enclosing `AppShell` insets.
pub fn use_anchor_position_with(
    trigger_id: String,
    positioner_id: String,
    active: bool,
    match_width: bool,
    placement: AnchorPlacement,
) {
    let shell_insets = crate::app_shell::try_use_app_shell_context()
        .and_then(|s| s.insets())
        .unwrap_or(ViewportInsets::ZERO);
    use_anchor_position_with_insets(
        trigger_id,
        positioner_id,
        active,
        match_width,
        placement,
        shell_insets,
    );
}

/// Anchor a floating positioner (`#positioner_id`) to `#trigger_id` with explicit [`AnchorPlacement`]
/// and minimum [`ViewportInsets`] (composed via `max` with live CSS `--aeon-inset-*` tokens).
pub fn use_anchor_position_with_insets(
    trigger_id: String,
    positioner_id: String,
    active: bool,
    match_width: bool,
    placement: AnchorPlacement,
    insets: ViewportInsets,
) {
    let drop_key = format!("pos:{positioner_id}");
    let placement_str = placement.as_str().to_string();
    let clean_insets = insets.sanitized();
    let inset_tuple = [
        clean_insets.top,
        clean_insets.right,
        clean_insets.bottom,
        clean_insets.left,
    ];

    use_effect(use_reactive(
        (
            &trigger_id,
            &positioner_id,
            &active,
            &match_width,
            &placement_str,
            &inset_tuple,
        ),
        move |(trigger_id, positioner_id, active, match_width, placement_str, inset_tuple)| {
            let key = format!("pos:{positioner_id}");
            if !active {
                cleanup_layer(&key);
                return;
            }
            let Some(doc) = try_document() else {
                return;
            };
            let eval = doc.eval(
                r#"
                const [key, triggerId, posId, matchWidth, placement, minInsets] = await dioxus.recv();
                    if (typeof window === 'undefined' || typeof document === 'undefined') return;
                    window.__aeonCleanups = window.__aeonCleanups || {};
                    if (window.__aeonCleanups[key]) {
                        try { window.__aeonCleanups[key](); } catch (_) {}
                    }
                    const gutter = 6;
                    const pad = 8;
                    const readInsets = (anchorEl) => {
                        const host =
                            (anchorEl && anchorEl.closest('[data-aeon-scope="appShell"][data-aeon-part="root"]')) ||
                            document.documentElement;
                        let top = minInsets[0] || 0;
                        let right = minInsets[1] || 0;
                        let bottom = minInsets[2] || 0;
                        let left = minInsets[3] || 0;
                        if (host) {
                            let probe = host.__aeonInsetProbe;
                            if (!probe || !host.contains(probe)) {
                                probe = document.createElement('div');
                                probe.setAttribute('aria-hidden', 'true');
                                probe.style.cssText = 'position:fixed;visibility:hidden;pointer-events:none;top:var(--aeon-inset-top,0px);right:var(--aeon-inset-right,0px);bottom:var(--aeon-inset-bottom,0px);left:var(--aeon-inset-left,0px);';
                                host.appendChild(probe);
                                host.__aeonInsetProbe = probe;
                            }
                            const pr = probe.getBoundingClientRect();
                            top = Math.max(top, pr.top || 0);
                            right = Math.max(right, window.innerWidth - (pr.right || window.innerWidth));
                            bottom = Math.max(bottom, window.innerHeight - (pr.bottom || window.innerHeight));
                            left = Math.max(left, pr.left || 0);
                        }
                        return { top, right, bottom, left };
                    };
                    const update = () => {
                        const trigger = document.getElementById(triggerId);
                        const pos = document.getElementById(posId);
                        if (!trigger || !pos) return;
                        const tr = trigger.getBoundingClientRect();
                        pos.style.position = 'fixed';
                        pos.style.zIndex = 'calc(var(--aeon-z-overlay, 100) + 10)';
                        if (matchWidth) {
                            pos.style.minWidth = `${Math.round(tr.width)}px`;
                        }
                        const pr = pos.getBoundingClientRect();
                        const vw = window.innerWidth;
                        const vh = window.innerHeight;
                        const ins = readInsets(trigger);
                        const minTop = ins.top + pad;
                        const maxBottom = Math.max(minTop, vh - ins.bottom - pad);
                        const minLeft = ins.left + pad;
                        const maxRight = Math.max(minLeft, vw - ins.right - pad);

                        const preferTop = placement.startsWith('top');
                        let top = preferTop ? (tr.top - gutter - pr.height) : (tr.bottom + gutter);
                        if (preferTop) {
                            if (top < minTop && tr.bottom + gutter + pr.height <= maxBottom) {
                                top = tr.bottom + gutter;
                            }
                        } else if (top + pr.height > maxBottom && tr.top - gutter - pr.height >= minTop) {
                            top = tr.top - gutter - pr.height;
                        }
                        top = Math.max(minTop, Math.min(top, Math.max(minTop, maxBottom - pr.height)));

                        let left = tr.left;
                        if (placement.endsWith('-end')) {
                            left = tr.right - pr.width;
                        } else if (placement === 'top' || placement === 'bottom') {
                            left = tr.left + (tr.width - pr.width) / 2;
                        }
                        if (left + pr.width > maxRight) {
                            left = maxRight - pr.width;
                        }
                        left = Math.max(minLeft, left);
                        pos.style.top = `${Math.round(top)}px`;
                        pos.style.left = `${Math.round(left)}px`;
                    };
                    queueMicrotask(update);
                    requestAnimationFrame(update);
                    window.addEventListener('resize', update, { passive: true });
                    window.addEventListener('scroll', update, { passive: true, capture: true });
                    window.__aeonCleanups[key] = () => {
                        window.removeEventListener('resize', update);
                        window.removeEventListener('scroll', update, true);
                    };
                    "#
                    .to_string(),
                );
                let _ = eval.send((
                    key,
                    trigger_id,
                    positioner_id,
                    match_width,
                    placement_str,
                    inset_tuple,
                ));
        },
    ));

    use_drop(move || {
        cleanup_layer(&drop_key);
    });
}

/// Window-level pointermove / pointerup tracker while dragging a `Slider` or `RangeSlider`.
///
/// Tracks the pointer smoothly even when it moves outside the narrow slider track.
pub fn use_window_pointer_drag(
    drag_id: String,
    active: bool,
    on_move: Callback<f64>,
    on_up: Callback<()>,
) {
    let drop_key = format!("drag:{drag_id}");

    use_effect(use_reactive((&drag_id, &active), move |(drag_id, active)| {
        let key = format!("drag:{drag_id}");
        if !active {
            cleanup_layer(&key);
            return;
        }
        let Some(doc) = try_document() else {
            return;
        };
        spawn(async move {
            let mut eval = doc.eval(
                r#"
                const [key] = await dioxus.recv();
                if (typeof window === 'undefined') return;
                window.__aeonCleanups = window.__aeonCleanups || {};
                if (window.__aeonCleanups[key]) {
                    try { window.__aeonCleanups[key](); } catch (_) {}
                }
                const onMove = (e) => {
                    dioxus.send(e.clientX);
                };
                const onUp = () => {
                    dioxus.send(null);
                };
                window.addEventListener('pointermove', onMove, { passive: true });
                window.addEventListener('pointerup', onUp, { passive: true });
                window.addEventListener('pointercancel', onUp, { passive: true });
                window.__aeonCleanups[key] = () => {
                    window.removeEventListener('pointermove', onMove);
                    window.removeEventListener('pointerup', onUp);
                    window.removeEventListener('pointercancel', onUp);
                };
                "#
                .to_string(),
            );
            if eval.send((key,)).is_err() {
                return;
            }
            while let Ok(msg) = eval.recv::<Option<f64>>().await {
                match msg {
                    Some(x) => on_move.call(x),
                    None => {
                        on_up.call(());
                        break;
                    }
                }
            }
        });
    }));

    use_drop(move || {
        cleanup_layer(&drop_key);
    });
}

/// JavaScript runtime that replaces oversized WebKitGTK native `<select>` menus and `title`
/// tooltips with compact Aeon-styled popovers keyed on `[data-aeon-native-popup="true"]`.
pub const NATIVE_POPUPS_JS: &str = include_str!("native_popups.js");

/// Install compact Aeon-styled popovers for native HTML `<select>` controls and `title` tooltips
/// in browser and WebKitGTK WebView shells.
///
/// Idempotent per window (`window.__aeonNativePopupsInstalled`) and a safe no-op under SSR or
/// outside a live Dioxus runtime.
pub fn install_native_popups() {
    let Some(doc) = try_document() else {
        return;
    };
    let _ = doc.eval(NATIVE_POPUPS_JS.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_native_popups_is_noop_outside_runtime() {
        install_native_popups();
        assert!(NATIVE_POPUPS_JS.contains("__aeonNativePopupsInstalled"));
        assert!(NATIVE_POPUPS_JS.contains("data-aeon-native-popup"));
    }

    #[test]
    fn cleanup_layer_in_use_drop_does_not_panic_on_unmount() {
        use dioxus::core::{NoOpMutations, VirtualDom};
        use std::cell::Cell;
        use std::rc::Rc;

        #[component]
        fn LayerChild() -> Element {
            use_drop(|| {
                cleanup_layer("dismiss:test-layer");
            });
            rsx! { div { "layer" } }
        }

        #[component]
        fn Root() -> Element {
            let show = use_context::<Rc<Cell<bool>>>();
            if show.get() {
                rsx! { LayerChild {} }
            } else {
                rsx! { div { "closed" } }
            }
        }

        let show = Rc::new(Cell::new(true));
        let mut dom = VirtualDom::new(Root);
        dom.provide_root_context(show.clone());
        dom.rebuild_in_place();

        // Unmount LayerChild so use_drop -> cleanup_layer runs, then render again
        // to verify no orphaned task wakes up on the dropped scope and panics.
        show.set(false);
        dom.mark_dirty(dioxus::core::ScopeId::ROOT);
        dom.render_immediate(&mut NoOpMutations);
        dom.render_immediate(&mut NoOpMutations);
    }

    #[test]
    fn slider_pointer_math_clamps_and_interpolates() {
        assert_eq!(slider_value_from_client_x(100.0, 100.0, 200.0, 0.0, 100.0), 0.0);
        assert_eq!(slider_value_from_client_x(200.0, 100.0, 200.0, 0.0, 100.0), 50.0);
        assert_eq!(slider_value_from_client_x(300.0, 100.0, 200.0, 0.0, 100.0), 100.0);
        // Out-of-bounds pointer clamps cleanly.
        assert_eq!(slider_value_from_client_x(50.0, 100.0, 200.0, 10.0, 20.0), 10.0);
        assert_eq!(slider_value_from_client_x(500.0, 100.0, 200.0, 10.0, 20.0), 20.0);
        // Degenerate zero-width track returns min.
        assert_eq!(slider_value_from_client_x(150.0, 100.0, 0.0, 5.0, 50.0), 5.0);
    }

    #[test]
    fn nearest_range_thumb_picks_closer_handle() {
        assert_eq!(nearest_range_thumb(15.0, [20.0, 80.0]), RangeThumb::Start);
        assert_eq!(nearest_range_thumb(50.0, [20.0, 80.0]), RangeThumb::Start);
        assert_eq!(nearest_range_thumb(51.0, [20.0, 80.0]), RangeThumb::End);
        assert_eq!(nearest_range_thumb(95.0, [20.0, 80.0]), RangeThumb::End);
    }
}
