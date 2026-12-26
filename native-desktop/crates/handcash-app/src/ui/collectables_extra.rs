// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Phase 6 Collectables & Tokens extended components.
//! 1:1 port of:
//! - `src/components/FungibleTokenFace.tsx`
//! - `src/components/DeferredModelViewer.tsx`
//! - `src/components/AssetHistoryList.tsx`
//! - `src/components/CollectableSendingMark.tsx`
//! - `src/components/BntShelf.tsx`

use crate::icons::{
    CheckIcon, CloseIcon, CollectablesIcon, CopyIcon, FireIcon, ListingIcon, PayIcon,
    ReceiveIcon, SendIcon, VerifiedIcon,
};
use crate::machines::{NavChild, ToastNotice};
use crate::state::{copy_to_clipboard, truncate_mid, WalletSnapshot};
use crate::ui::primitives::{DeferredImage, LoadingSpinner};
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::{button, field};
use dioxus::prelude::*;
use handcash_machines::bnt_holdings::{
    parse_token_amount, BntAssetKind, BntAssetSummary, BntHoldingsEvent, BntHoldingsInput,
    BntHoldingsMachine, CacheState, CacheView,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use handcash_machines::model_viewer::{ModelViewerEvent, ModelViewerMachine, ModelViewerState};

pub use crate::ui_helpers::HANDCASH_MARKET_INVENTORY_URL;

/// 1:1 port of `src/components/FungibleTokenFace.tsx`.
#[component]
pub fn FungibleTokenFace(
    token_id: String,
    sym: String,
    #[props(default)] icon_url: Option<String>,
    size: u32,
    #[props(default)] class: Option<String>,
) -> Element {
    let _ = token_id;
    let icon_size = if size >= 120 { 36 } else if size <= 56 { 22 } else { 28 };
    let radius = if size >= 120 { 12 } else if size <= 56 { 6 } else { 10 };
    let cls = match class.as_deref() {
        Some(c) if !c.is_empty() => format!("fungible-avatar {c}"),
        _ => "fungible-avatar".to_string(),
    };
    let style = format!("--fungible-face: {size}px; --art-radius: {radius}px;");
    let state = if icon_url.is_some() { "icon" } else { "placeholder" };
    let is_local = icon_url
        .as_deref()
        .is_some_and(|u| u.starts_with("data:") || u.starts_with("blob:"));
    let fallback = rsx! {
        span { class: "collectable-media-fallback", aria_hidden: "true",
            CollectablesIcon { size: icon_size }
        }
    };
    rsx! {
        span { class: "{cls}", "data-aeon-state": "{state}", style: "{style}",
            if let Some(url) = icon_url {
                if is_local {
                    crate::ui::artwork::ArtworkImage {
                        class: "fungible-avatar-image".to_string(),
                        src: url,
                        alt: sym.clone(),
                        width: size,
                        height: size,
                    }
                } else {
                    DeferredImage {
                        class: Some("fungible-avatar-image".to_string()),
                        src: Some(url),
                        alt: sym,
                        width: Some(size),
                        height: Some(size),
                        fallback: Some(fallback),
                    }
                }
            } else {
                {fallback}
            }
        }
    }
}

#[derive(Clone)]
struct CachedGlbSource {
    hash: [u8; 32],
    scene: Option<std::sync::Arc<crate::handle_card_3d::ParsedGlbScene>>,
    raw_fallback: Option<std::sync::Arc<[u8]>>,
}

impl PartialEq for CachedGlbSource {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash && self.scene.is_some() == other.scene.is_some()
    }
}

#[derive(Clone)]
struct CachedModelFrame {
    key: ([u8; 32], i32, i32, u16, bool),
    shaded_uri: Option<String>,
    #[cfg(feature = "aeon")]
    shaded_image: Option<aeon_native::ImageAttr>,
    wireframe_svg_uri: Option<String>,
    wireframe_summary: Option<crate::native_media_auth::GlbSummary>,
    #[cfg(feature = "aeon")]
    wireframe_image: Option<aeon_native::ImageAttr>,
    wireframe_error: Option<String>,
}

impl PartialEq for CachedModelFrame {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

fn render_model_frame(
    source: &CachedGlbSource,
    yaw_deg: i32,
    pitch_deg: i32,
    zoom_pct: u16,
    is_dragging: bool,
    alt: &str,
) -> CachedModelFrame {
    let key = (source.hash, yaw_deg, pitch_deg, zoom_pct, is_dragging);
    if let Some(ref scene) = source.scene {
        let (req_w, req_h, ssaa) = if is_dragging {
            (320, 240, false)
        } else {
            (480, 360, true)
        };
        let (w, h, rgba) = crate::handle_card_3d::render_parsed_glb_orbit(
            scene,
            req_w,
            req_h,
            yaw_deg as f32,
            pitch_deg as f32,
            zoom_pct as f32 / 100.0,
            ssaa,
        );
        // Skip PNG encoding + base64 during active drag on aeon-native where aeon-image renders RGBA directly.
        let skip_png = cfg!(feature = "aeon") && is_dragging;
        let shaded_uri = if skip_png {
            Some(String::new())
        } else {
            crate::handle_card_3d::encode_rgba_png(w, h, &rgba).ok().map(|png| {
                use base64::Engine as _;
                format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
            })
        };
        #[cfg(feature = "aeon")]
        let shaded_image = crate::handle_card_3d::rgba_to_image_attr(w, h, rgba);
        return CachedModelFrame {
            key,
            shaded_uri,
            #[cfg(feature = "aeon")]
            shaded_image,
            wireframe_svg_uri: None,
            wireframe_summary: None,
            #[cfg(feature = "aeon")]
            wireframe_image: None,
            wireframe_error: None,
        };
    }
    let bytes = source.raw_fallback.as_deref().unwrap_or(&[]);
    match crate::native_media_auth::render_glb_wireframe_svg(bytes, alt) {
        Ok((summary, svg)) => {
            use base64::Engine as _;
            let svg_uri = format!(
                "data:image/svg+xml;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(svg.as_bytes())
            );
            #[cfg(feature = "aeon")]
            let wireframe_image = crate::handle_card_3d::render_svg_to_image_attr(&svg, 420);
            CachedModelFrame {
                key,
                shaded_uri: None,
                #[cfg(feature = "aeon")]
                shaded_image: None,
                wireframe_svg_uri: Some(svg_uri),
                wireframe_summary: Some(summary),
                #[cfg(feature = "aeon")]
                wireframe_image,
                wireframe_error: None,
            }
        }
        Err(err) => CachedModelFrame {
            key,
            shaded_uri: None,
            #[cfg(feature = "aeon")]
            shaded_image: None,
            wireframe_svg_uri: None,
            wireframe_summary: None,
            #[cfg(feature = "aeon")]
            wireframe_image: None,
            wireframe_error: Some(err),
        },
    }
}

/// 1:1 port of `src/components/DeferredModelViewer.tsx`.
/// Renders a shaded native 3D preview with yaw rotation controls (reusing
/// `handle_card_3d::render_glb_to_rgba` + direct `aeon-image` pixels on `aeon-native`
/// and PNG `data:` URI on WebView), supporting inline `data:` URIs and safe `http(s)://`
/// GLB URLs. Falls back to an SVG wireframe rendered via `resvg`/`aeon-image` when needed.
#[component]
pub fn DeferredModelViewer(
    src: String,
    alt: String,
    #[props(default)] inline_bytes: Option<Arc<[u8]>>,
    #[props(default)] expected_sha256: Option<String>,
    #[props(default)] expected_byte_len: Option<u64>,
    #[props(default)] cache_dir: Option<std::path::PathBuf>,
    #[props(default)] fallback_icon_url: Option<String>,
    #[props(default)] on_open_external: Option<EventHandler<String>>,
) -> Element {
    let viewer = use_aeon_machine::<ModelViewerMachine>();
    let attempt = viewer.context().attempt;
    let cur_yaw = viewer.context().yaw_deg;
    let cur_pitch = viewer.context().pitch_deg;
    let cur_zoom = viewer.context().zoom_pct;
    let mut pointer_state = use_signal(|| (Option::<(f64, f64, f64, f64)>::None, 0i64));
    let has_inline_bytes = inline_bytes.is_some();
    let has_sha_commitment = expected_sha256.is_some();
    let is_remote = !has_inline_bytes
        && (has_sha_commitment || src.starts_with("http://") || src.starts_with("https://"));
    let is_allowed_remote = if !is_remote {
        false
    } else if has_sha_commitment {
        src.is_empty() || handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(&src)
    } else {
        handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(&src)
    };
    let cache_dir_for_fetch = cache_dir.unwrap_or_else(crate::media_cache::default_cache_dir);
    let remote_glb = use_resource(use_reactive(
        (&src, &expected_sha256, &expected_byte_len, &attempt),
        move |(url, sha_opt, len_opt, _attempt)| {
            let cache_dir = cache_dir_for_fetch.clone();
            async move {
                if let Some(sha) = sha_opt {
                    let base_url = reqwest::Url::parse(&url)
                        .ok()
                        .map(|u| u.origin().ascii_serialization())
                        .filter(|o| o != "null")
                        .unwrap_or_else(|| crate::health::PUBLIC_BRC_CLOUD_ORIGIN.to_string());
                    return crate::media_cache::fetch_verified_glb(
                        &cache_dir,
                        &base_url,
                        &sha,
                        len_opt,
                    )
                    .await;
                }
                if !handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(&url) {
                    return Err(crate::media_cache::MediaFetchError::InvalidUrl);
                }
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(15))
                    .build()
                    .map_err(|e| crate::media_cache::MediaFetchError::Network(e.to_string()))?;
                let resp = client
                    .get(&url)
                    .send()
                    .await
                    .map_err(|e| crate::media_cache::MediaFetchError::Network(e.to_string()))?;
                if !resp.status().is_success() {
                    return Err(crate::media_cache::MediaFetchError::Network(format!(
                        "HTTP {}",
                        resp.status().as_u16()
                    )));
                }
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|e| crate::media_cache::MediaFetchError::Network(e.to_string()))?;
                if bytes.is_empty() || bytes.len() > 20 * 1024 * 1024 {
                    return Err(crate::media_cache::MediaFetchError::TooLarge {
                        max: 20 * 1024 * 1024,
                    });
                }
                Ok(bytes.to_vec())
            }
        },
    ));
    let is_dragging = pointer_state.read().0.is_some();
    let parsed_source = use_memo(use_reactive((&src, &inline_bytes), move |(s, direct_bytes)| {
        let bytes = direct_bytes
            .as_ref()
            .map(|b| b.to_vec())
            .or_else(|| crate::native_media_auth::decode_glb_data_uri(&s))
            .or_else(|| remote_glb.read().as_ref().and_then(|r| r.as_ref().ok()).cloned())?;
        let hash = handcash_primitives::encoding::sha256(&bytes);
        match crate::handle_card_3d::parse_glb_scene(&bytes) {
            Ok(scene) => Some(CachedGlbSource {
                hash,
                scene: Some(std::sync::Arc::new(scene)),
                raw_fallback: None,
            }),
            Err(_) => Some(CachedGlbSource {
                hash,
                scene: None,
                raw_fallback: Some(std::sync::Arc::from(bytes)),
            }),
        }
    }));
    let frame_memo = use_memo(use_reactive(
        (&alt, &cur_yaw, &cur_pitch, &cur_zoom, &is_dragging),
        move |(a, yaw, pitch, zoom, dragging)| {
            let source = parsed_source.read().clone()?;
            Some(render_model_frame(&source, yaw, pitch, zoom, dragging, &a))
        },
    ));
    let frame = frame_memo.read().clone();
    let has_valid_glb = frame.as_ref().is_some_and(|f| {
        f.shaded_uri.is_some() || f.wireframe_svg_uri.is_some()
    });
    let remote_fetch_err = remote_glb
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().err().cloned());
    let still_fetching = is_allowed_remote && frame.is_none() && remote_glb.read().is_none();
    let err_msg = if is_remote && !is_allowed_remote {
        Some("Model URL must use https:// or loopback http://".to_string())
    } else if let Some(ref fetch_err) = remote_fetch_err {
        Some(fetch_err.user_message())
    } else {
        match frame.as_ref().and_then(|f| f.wireframe_error.clone()) {
            Some(e) => Some(e),
            None if !still_fetching && !has_valid_glb => {
                Some("Couldn't load GLB model data; try opening externally.".to_string())
            }
            _ => None,
        }
    };
    let is_integrity_error = remote_fetch_err
        .as_ref()
        .is_some_and(crate::media_cache::MediaFetchError::is_integrity_error);
    let pending_transition = match (viewer.state(), has_valid_glb, err_msg.clone()) {
        (ModelViewerState::Loading, true, _) => Some(ModelViewerEvent::Ready),
        (ModelViewerState::Loading, false, Some(error)) => Some(ModelViewerEvent::Fail { error }),
        _ => None,
    };
    use_effect(use_reactive((&pending_transition,), move |(ev,)| {
        if let Some(event) = ev {
            viewer.send(event);
        }
    }));
    let open_src = src.clone();
    let viewer_state_attr = viewer.state().as_str();
    rsx! {
        div {
            class: "collectable-model-viewer",
            "data-aeon-scope": "model-viewer",
            "data-aeon-state": "{viewer_state_attr}",
            if let Some(ref f) = frame {
                if let Some(ref png_uri) = f.shaded_uri {
                    div {
                        class: "collectable-model-preview",
                        style: if pointer_state.read().0.is_some() { "cursor:grabbing;user-select:none;" } else { "cursor:grab;user-select:none;" },
                        onmousedown: move |e| {
                            let primary = e
                                .trigger_button()
                                .is_none_or(|b| b == dioxus_elements::input_data::MouseButton::Primary);
                            if !primary {
                                return;
                            }
                            let now = crate::state::now_ms();
                            let prev = pointer_state.read().1;
                            if prev > 0 && now.saturating_sub(prev) < 350 {
                                pointer_state.set((None, 0));
                                viewer.send(ModelViewerEvent::ResetView);
                                return;
                            }
                            let c = e.client_coordinates();
                            pointer_state.set((Some((c.x, c.y, 0.0, 0.0)), now));
                        },
                        onmousemove: move |e| {
                            if pointer_state.read().0.is_none() {
                                return;
                            }
                            if !e
                                .held_buttons()
                                .contains(dioxus_elements::input_data::MouseButton::Primary)
                            {
                                pointer_state.write().0 = None;
                                return;
                            }
                            let mut st = pointer_state.write();
                            if let Some((lx, ly, acc_x, acc_y)) = st.0 {
                                let c = e.client_coordinates();
                                let nx = acc_x + (c.x - lx) * 0.9;
                                let ny = acc_y + (c.y - ly) * 0.7;
                                let dyaw = nx.trunc() as i32;
                                let dpitch = ny.trunc() as i32;
                                st.0 = Some((c.x, c.y, nx - dyaw as f64, ny - dpitch as f64));
                                if dyaw != 0 || dpitch != 0 {
                                    viewer.send(ModelViewerEvent::Orbit {
                                        delta_yaw_deg: dyaw,
                                        delta_pitch_deg: dpitch,
                                    });
                                }
                            }
                        },
                        onmouseup: move |_| pointer_state.write().0 = None,
                        onmouseleave: move |_| pointer_state.write().0 = None,
                        onwheel: move |e| {
                            let dy = match e.delta() {
                                dioxus_elements::geometry::WheelDelta::Pixels(p) => p.y,
                                dioxus_elements::geometry::WheelDelta::Lines(l) => l.y * 28.0,
                                dioxus_elements::geometry::WheelDelta::Pages(p) => p.y * 240.0,
                            };
                            let step = (-dy * 0.16).round().clamp(-18.0, 18.0) as i32;
                            if step != 0 {
                                viewer.send(ModelViewerEvent::Zoom { delta_pct: step });
                            }
                        },
                        ondoubleclick: move |_| {
                            pointer_state.set((None, 0));
                            viewer.send(ModelViewerEvent::ResetView);
                        },
                        img {
                            src: "{png_uri}",
                            alt: "{alt}",
                            draggable: "false",
                            style: "width:100%;height:100%;max-height:148px;object-fit:contain;border-radius:10px;display:block;pointer-events:none;",
                            "aeon-image": {
                                #[cfg(feature = "aeon")]
                                { f.shaded_image.clone().map(|img| img.into_attr_value()) }
                                #[cfg(not(feature = "aeon"))]
                                { None::<String> }
                            },
                        }
                    }
                    div { class: "collectable-model-hud",
                        span { class: "collectable-model-hint", "Drag · Scroll · 2× reset" }
                    }
                } else if let (Some(ref svg_uri), Some(ref summary)) = (f.wireframe_svg_uri.as_ref(), f.wireframe_summary.as_ref()) {
                    div { class: "collectable-model-preview",
                        img {
                            src: "{svg_uri}",
                            alt: "{alt}",
                            style: "width:100%;height:100%;object-fit:contain;border-radius:12px;",
                            "aeon-image": {
                                #[cfg(feature = "aeon")]
                                { f.wireframe_image.clone().map(|img| img.into_attr_value()) }
                                #[cfg(not(feature = "aeon"))]
                                { None::<String> }
                            },
                        }
                    }
                    div { class: "collectable-model-fallback", role: "status",
                        strong { "{alt}" }
                        span { "glTF v{summary.version} · {summary.mesh_count} meshes · {summary.vertex_count} vertices" }
                        if let Some(cb) = on_open_external {
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: move |_| { crate::sound::click(); cb.call(open_src.clone()) },
                                button::Label { "Open externally" }
                            }
                        }
                    }
                } else if still_fetching {
                    div { class: "collectable-model-fallback", role: "status",
                        LoadingSpinner { size: 22 }
                        span { "Loading 3D model…" }
                    }
                } else {
                    div { class: "collectable-model-fallback", role: "alert",
                        strong { "3D preview unavailable" }
                        span { "{viewer.context().error.clone().or_else(|| err_msg.clone()).unwrap_or_default()}" }
                        div { class: "actions",
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: move |_| { crate::sound::click(); viewer.send(ModelViewerEvent::Retry) },
                                button::Label { "Try again" }
                            }
                            if let Some(cb) = on_open_external {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click(); cb.call(open_src.clone()) },
                                    button::Label { "Open externally" }
                                }
                            }
                        }
                    }
                }
            } else if still_fetching {
                div { class: "collectable-model-fallback", role: "status",
                    LoadingSpinner { size: 22 }
                    span { "Loading 3D model…" }
                }
            } else {
                if let Some(ref icon_url) = fallback_icon_url {
                    div { class: "collectable-model-preview",
                        crate::ui::artwork::ArtworkImage {
                            class: "collectable-media-img".to_string(),
                            src: icon_url.clone(),
                            alt: alt.clone(),
                            width: 148,
                            height: 148,
                        }
                    }
                }
                div { class: "collectable-model-fallback", role: "alert",
                    strong {
                        if is_integrity_error {
                            "3D model verification failed"
                        } else {
                            "3D preview unavailable"
                        }
                    }
                    span { "{viewer.context().error.clone().or_else(|| err_msg.clone()).unwrap_or_default()}" }
                    div { class: "actions",
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click(); viewer.send(ModelViewerEvent::Retry) },
                            button::Label { "Try again" }
                        }
                        if !is_integrity_error {
                            if let Some(cb) = on_open_external {
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click(); cb.call(open_src.clone()) },
                                    button::Label { "Open externally" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Timeline entry for `AssetHistoryList`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemHistoryEventView {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub when_label: Option<String>,
    pub contact_label: Option<String>,
    pub asset_name: Option<String>,
}

/// 1:1 port of `src/components/AssetHistoryList.tsx`.
#[component]
pub fn AssetHistoryList(
    events: Vec<ItemHistoryEventView>,
    #[props(default)] on_open_event: Option<EventHandler<String>>,
    #[props(default)] on_open_contact: Option<EventHandler<String>>,
    #[props(default)] on_open_asset: Option<EventHandler<String>>,
) -> Element {
    if events.is_empty() {
        return rsx! {};
    }
    rsx! {
        section {
            class: "item-history",
            "data-aeon-part": "history",
            "data-aeon-scope": "item-history",
            h4 { class: "field-static-label", "History" }
            ol { class: "item-history-list",
                for ev in events {
                    li { key: "{ev.id}", "data-aeon-state": "{ev.kind}",
                        span { class: "item-history-node",
                            span {
                                class: "history-action-badge",
                                "data-action": "{ev.kind}",
                                aria_label: "{ev.title}",
                                title: "{ev.title}",
                                {
                                    let k = ev.kind.to_ascii_lowercase();
                                    let t = ev.title.to_ascii_lowercase();
                                    if k.contains("burn") || t.contains("burn") {
                                        rsx! { FireIcon { size: 14 } }
                                    } else if k.contains("list") || t.contains("list") {
                                        rsx! { ListingIcon { size: 14 } }
                                    } else if k.contains("cancel") || t.contains("cancel") {
                                        rsx! { CloseIcon { size: 14 } }
                                    } else if k.contains("receiv") || k.contains("buy") || k.contains("purchas") || k.contains("mint") || t.contains("receiv") || t.contains("bought") {
                                        rsx! { ReceiveIcon { size: 14 } }
                                    } else if k.contains("spent") || k.contains("send") || k.contains("sent") || k.contains("sale") || t.contains("sent") {
                                        rsx! { SendIcon { size: 14 } }
                                    } else {
                                        rsx! { CollectablesIcon { size: 14 } }
                                    }
                                }
                            }
                        }
                        div { class: "item-history-copy",
                            if let Some(cb) = on_open_event {
                                {
                                    let ev_id = ev.id.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "payment-tx-id is-link",
                                            style: "text-align:left;font-weight:700;",
                                            title: "View transaction",
                                            onclick: move |_| { crate::sound::click(); cb.call(ev_id.clone()) },
                                            "{ev.title}"
                                        }
                                    }
                                }
                            } else {
                                strong { "{ev.title}" }
                            }
                            span { "{ev.detail}" }
                            if ev.contact_label.is_some() || ev.asset_name.is_some() {
                                div { class: "item-history-links",
                                    if let Some(contact) = ev.contact_label.clone() {
                                        button {
                                            r#type: "button",
                                            class: "item-history-chip",
                                            title: "Open contact",
                                            onclick: move |_| { crate::sound::click();
                                                if let Some(cb) = on_open_contact {
                                                    cb.call(contact.clone());
                                                }
                                            },
                                            "{contact}"
                                        }
                                    }
                                    if let Some(asset) = ev.asset_name.clone() {
                                        button {
                                            r#type: "button",
                                            class: "item-history-chip",
                                            title: "Open asset",
                                            onclick: move |_| { crate::sound::click();
                                                if let Some(cb) = on_open_asset {
                                                    cb.call(asset.clone());
                                                }
                                            },
                                            "{asset}"
                                        }
                                    }
                                }
                            }
                            if let Some(when) = ev.when_label {
                                time { "{when}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

pub fn in_flight_action_for_verb(verb: &str) -> &'static str {
    let lower = verb.to_ascii_lowercase();
    if lower.starts_with("burn") {
        "burn"
    } else if lower.starts_with("list") {
        "list"
    } else if lower.starts_with("cancel") {
        "cancel"
    } else if lower.starts_with("buy") {
        "buy"
    } else {
        "send"
    }
}

/// 1:1 port of `src/components/CollectableSendingMark.tsx`.
#[component]
pub fn CollectableSendingMark(
    sending: bool,
    #[props(default = "Sending".to_string())] verb: String,
) -> Element {
    if !sending {
        return rsx! {};
    }
    let action = in_flight_action_for_verb(&verb);
    rsx! {
        span {
            class: "collectable-sending-mark",
            "data-action": "{action}",
            aria_live: "polite",
            aria_label: "{verb}",
            title: "{verb}",
            LoadingSpinner { size: "sm".to_string() }
            if action == "burn" {
                FireIcon { size: 14 }
            } else if action == "list" {
                ListingIcon { size: 14 }
            } else if action == "cancel" {
                CloseIcon { size: 14 }
            } else if action == "buy" {
                PayIcon { size: 14 }
            } else {
                SendIcon { size: 14 }
            }
        }
    }
}

/// 1:1 port of `CollectableListedMark` in `src/components/CollectableSendingMark.tsx`.
#[component]
pub fn CollectableListedMark(
    label: String,
    #[props(default = "listed".to_string())] mark: String,
) -> Element {
    rsx! {
        span {
            class: "collectable-listed-mark",
            "data-aeon-state": "{mark}",
            aria_label: "{label}",
            title: "{label}",
            "{label}"
        }
    }
}

/// Format base-unit token balances with decimal places and grouping (matching TS `formatTokenAmount`).
/// Bounds `dec` to `<= 18` to prevent OOM allocation from malicious metadata (`HC-S44-03`).
pub use crate::ui_helpers::format_token_amount_str;

fn bnt_supply_label_from_snapshot(a: &crate::bnt_native::SnapshotBntAsset) -> Option<String> {
    if a.kind == "item" {
        return None;
    }
    let lbl = a
        .sym
        .as_deref()
        .or(a.name.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(a.asset_id.as_str());
    match a.supply_policy.as_str() {
        "fixed" => Some("Fixed supply".to_string()),
        "open" => Some("Open supply, no cap".to_string()),
        "capped" => {
            let mut caps = Vec::new();
            if let Some(ref max) = a.supply_max {
                let max_fmt = format!("{} {lbl}", format_token_amount_str(max, a.dec));
                if let Some(ref issued_u) = a.supply_issued_units {
                    let iss_fmt = format!("{} {lbl}", format_token_amount_str(issued_u, a.dec));
                    caps.push(format!("{iss_fmt} of {max_fmt} minted"));
                } else {
                    caps.push(format!("capped at {max_fmt}"));
                }
            }
            if let Some(ref size) = a.supply_size {
                if let Some(ref issued_m) = a.supply_issued_members {
                    caps.push(format!("{issued_m} of {size} items"));
                } else {
                    caps.push(format!("up to {size} items"));
                }
            }
            if caps.is_empty() {
                Some("Capped supply".to_string())
            } else {
                Some(format!("Capped supply: {}", caps.join(", ")))
            }
        }
        _ => None,
    }
}

/// Convert a `SnapshotBntAsset` into a `BntAssetView` for `BntChip` / `TokenShelf` / `BntShelf`.
pub fn bnt_asset_view_from_snapshot(a: &crate::bnt_native::SnapshotBntAsset) -> BntAssetView {
    let amount_display = if a.kind == "item" {
        if a.collection.as_deref().is_some_and(|c| !c.trim().is_empty()) {
            "Collection item".to_string()
        } else {
            "Item".to_string()
        }
    } else {
        format_token_amount_str(&a.balance, a.dec)
    };
    BntAssetView {
        asset_id: a.asset_id.clone(),
        sym: a.sym.clone().unwrap_or_default(),
        name: a.name.clone().unwrap_or_default(),
        kind: a.kind.clone(),
        amount_display,
        supply_label: bnt_supply_label_from_snapshot(a),
        image_url: a.image_url.clone(),
    }
}

/// BNT asset summary for `BntShelf`, `TokenShelf`, and `BntChip`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BntAssetView {
    pub asset_id: String,
    pub sym: String,
    pub name: String,
    pub kind: String,
    pub amount_display: String,
    pub supply_label: Option<String>,
    pub image_url: Option<String>,
}

impl BntAssetView {
    pub fn display_label(&self) -> String {
        if !self.sym.is_empty() {
            self.sym.clone()
        } else if !self.name.is_empty() {
            self.name.clone()
        } else if self.asset_id.len() > 8 {
            format!("{}…", &self.asset_id[..8])
        } else {
            self.asset_id.clone()
        }
    }
}

/// 1:1 port of `BntChip` in `src/components/BntShelf.tsx`, with optional inventory selection.
#[component]
pub fn BntChip(
    asset: BntAssetView,
    #[props(default = "grid".to_string())] view: String,
    #[props(default)] composing: bool,
    #[props(default)] selected: bool,
    #[props(default)] on_select: Option<EventHandler<bool>>,
    on_open: EventHandler<String>,
) -> Element {
    let lbl = asset.display_label();
    let face_size = if view == "grid" { 72 } else { 56 };
    let title = match asset.supply_label.as_deref() {
        Some(s) => format!("{lbl} · BNT · {s}"),
        None => format!("{lbl} · BNT"),
    };
    let id = asset.asset_id.clone();
    let chip_cls = if selected {
        "token-chip is-selected"
    } else {
        "token-chip"
    };
    rsx! {
        li {
            class: "{chip_cls}",
            "data-aeon-part": "token",
            "data-aeon-state": if composing { "composing" } else if selected { "selected" } else { "idle" },
            "data-selected": if selected { Some("true") } else { None },
            if let Some(cb) = on_select {
                button {
                    r#type: "button",
                    role: "checkbox",
                    class: if selected {
                        "collect-select collect-select--token collectable-select-box is-selected"
                    } else {
                        "collect-select collect-select--token collectable-select-box"
                    },
                    aria_label: if selected { format!("Deselect {lbl}") } else { format!("Select {lbl}") },
                    aria_checked: if selected { "true" } else { "false" },
                    "data-state": if selected { "checked" } else { "unchecked" },
                    "data-checked": if selected { Some("") } else { None },
                    onclick: move |e| { crate::sound::click();
                        e.stop_propagation();
                        cb.call(!selected);
                    },
                    if selected {
                        CheckIcon { size: 12 }
                    }
                }
            }
            button {
                r#type: "button",
                class: "token-chip-main",
                title: "{title}",
                aria_label: "{lbl}, {asset.amount_display}, BNT. Open",
                onclick: move |_| { crate::sound::click(); on_open.call(id.clone()) },
                span { class: "collectable-media collectable-media-sm collectable-media-token token-chip-face",
                    FungibleTokenFace {
                        token_id: asset.asset_id.clone(),
                        sym: lbl.clone(),
                        icon_url: asset.image_url.clone(),
                        size: face_size,
                    }
                }
                strong { class: "token-chip-sym", title: "{lbl}", "{lbl}" }
                span { class: "fungible-card-amount token-chip-amount", "{asset.amount_display}" }
            }
        }
    }
}

/// 1:1 port of `TokenShelf` in `src/components/BntShelf.tsx`.
#[component]
pub fn TokenShelf(
    assets: Vec<BntAssetView>,
    #[props(default = "grid".to_string())] view: String,
    #[props(default)] composing_id: Option<String>,
    #[props(default)] selected_ids: Option<BTreeSet<String>>,
    #[props(default)] on_toggle_select: Option<EventHandler<(String, bool)>>,
    #[props(default)] label: Option<String>,
    on_open: EventHandler<String>,
) -> Element {
    rsx! {
        ul {
            class: "token-strip",
            role: "list",
            aria_label: label.unwrap_or_default(),
            "data-aeon-part": "token-strip",
            "data-aeon-state": "{view}",
            for asset in assets {
                {
                    let aid_sel = asset.asset_id.clone();
                    let is_sel = selected_ids
                        .as_ref()
                        .is_some_and(|set| set.contains(&asset.asset_id));
                    let on_select = on_toggle_select.map(move |cb| {
                        let aid = aid_sel.clone();
                        EventHandler::new(move |on: bool| cb.call((aid.clone(), on)))
                    });
                    rsx! {
                        BntChip {
                            key: "{asset.asset_id}",
                            composing: composing_id.as_deref() == Some(asset.asset_id.as_str()),
                            selected: is_sel,
                            on_select,
                            asset,
                            view: view.clone(),
                            on_open,
                        }
                    }
                }
            }
        }
    }
}

pub(crate) use crate::ui_helpers::resolve_bnt_recipient_key;

/// 1:1 port of `src/components/BntShelf.tsx`.
#[component]
pub fn BntShelf(
    assets: Vec<BntAssetView>,
    #[props(default)] all_assets: Vec<crate::bnt_native::SnapshotBntAsset>,
    #[props(default)] composing_ext: Option<Signal<Option<String>>>,
    #[props(default = "grid".to_string())] view: String,
    #[props(default)] error: Option<String>,
) -> Element {
    let services = try_use_context::<Arc<crate::state::AppServices>>();
    let holdings_chart = use_aeon_machine_with::<BntHoldingsMachine>(BntHoldingsInput {
        key: "bnt-shelf".to_string(),
    });
    let mut draft = use_signal(|| (String::new(), String::new()));
    let action_chart = use_aeon_machine::<handcash_machines::async_action::AsyncActionMachine>();

    // Keep `BntHoldingsMachine` fed with all held BNT assets so it enters `ready.browsing`
    // and validates `Open { asset_id }` / `Close` transitions.
    let chart_summaries: Vec<BntAssetSummary> = if !all_assets.is_empty() {
        all_assets
            .iter()
            .map(|a| BntAssetSummary {
                asset_id: a.asset_id.clone(),
                kind: if a.kind == "item" {
                    BntAssetKind::Item
                } else {
                    BntAssetKind::Token
                },
                mode: a.mode.clone(),
                sym: a.sym.clone(),
                dec: a.dec,
                issuers: a.issuers.clone(),
                balance: a.balance.clone(),
                outputs: a.outputs,
                authority: a.authority,
                deploy: a.deploy.clone(),
            })
            .collect()
    } else {
        assets
            .iter()
            .map(|a| BntAssetSummary {
                asset_id: a.asset_id.clone(),
                kind: if a.kind == "item" {
                    BntAssetKind::Item
                } else {
                    BntAssetKind::Token
                },
                mode: "open".to_string(),
                sym: if a.sym.is_empty() { None } else { Some(a.sym.clone()) },
                dec: 0,
                issuers: Vec::new(),
                balance: a.amount_display.clone(),
                outputs: 1,
                authority: false,
                deploy: String::new(),
            })
            .collect()
    };
    if holdings_chart.context().assets != chart_summaries
        || holdings_chart.context().cache != CacheState::Ready
    {
        holdings_chart.send(BntHoldingsEvent::CacheUpdate {
            cache: "bntHoldings".to_string(),
            key: "bnt-shelf".to_string(),
            view: CacheView {
                state: if error.is_some() {
                    CacheState::Failed
                } else {
                    CacheState::Ready
                },
                data: Some(chart_summaries),
                error: error.clone(),
                loaded_at: Some(1),
            },
        });
    }

    // Synchronize external chip click (from issuer shelves) into the chart.
    if let Some(ext) = composing_ext {
        let desired = ext.read().clone();
        let current = holdings_chart.context().composing.clone();
        if desired != current {
            match desired {
                Some(id) => {
                    holdings_chart.send(BntHoldingsEvent::Open { asset_id: id });
                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Reset);
                }
                None => {
                    holdings_chart.send(BntHoldingsEvent::Close);
                }
            }
        }
    }

    let composing_id = holdings_chart.context().composing.clone();
    let open_snapshot = composing_id
        .as_deref()
        .and_then(|id| all_assets.iter().find(|a| a.asset_id == id).cloned());
    let open_asset = composing_id.as_deref().and_then(|id| {
        open_snapshot
            .as_ref()
            .map(bnt_asset_view_from_snapshot)
            .or_else(|| assets.iter().find(|a| a.asset_id == id).cloned())
    });
    if error.is_none() && open_asset.is_none() && assets.is_empty() {
        return rsx! {};
    }
    let state = if error.is_some() { "failed" } else { "ready" };
    rsx! {
        div { "data-aeon-scope": "bnt-holdings", "data-aeon-state": "{state}",
            if let Some(err) = error {
                div { class: "settings-row", "data-aeon-part": "failed",
                    span { class: "settings-row-desc", "BNT holdings could not be read: {err}" }
                }
            }
            if !assets.is_empty() {
                section {
                    class: "collect-tokens-section",
                    aria_label: "BNT assets without an issuer",
                    "data-aeon-part": "holdings",
                    h3 { class: "collect-section-title", "BNT assets without an issuer" }
                    TokenShelf {
                        assets,
                        view,
                        composing_id: composing_id.clone(),
                        on_open: move |id: String| {
                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Reset);
                            if let Some(mut ext) = composing_ext {
                                ext.set(Some(id.clone()));
                            }
                            holdings_chart.send(BntHoldingsEvent::Open { asset_id: id });
                        },
                    }
                }
            }
            if let Some(asset) = open_asset {
                {
                    let asset_id_send = asset.asset_id.clone();
                    let asset_id_burn = asset.asset_id.clone();
                    let asset_kind_send = asset.kind.clone();
                    let asset_kind_burn = asset.kind.clone();
                    let asset_dec = open_snapshot.as_ref().map(|s| s.dec).unwrap_or(0);
                    let asset_mode = open_snapshot
                        .as_ref()
                        .map(|s| s.mode.clone())
                        .unwrap_or_else(|| "open".to_string());
                    let svc_send = services.clone();
                    let svc_burn = services.clone();
                    let is_busy = matches!(
                        action_chart.state(),
                        handcash_machines::async_action::AsyncActionState::Busy
                    );
                    let msg = if is_busy {
                        action_chart.context().action.clone()
                    } else {
                        action_chart.context().error.clone()
                    };
                    rsx! {
                        div { class: "settings-form settings-form-compact", "data-aeon-part": "bnt-send", "data-aeon-state": "composing",
                            h4 { "Send {asset.display_label()}" }
                            if let Some(ref supply) = asset.supply_label {
                                p { class: "settings-row-desc", "data-aeon-part": "supply", "{supply}" }
                            }
                            field::Root { class: "field",
                                field::Label { r#for: "bnt-recipient", "To" }
                                input {
                                    id: "bnt-recipient",
                                    class: "input",
                                    value: "{draft.read().0}",
                                    disabled: is_busy,
                                    placeholder: "$handle or identity key",
                                    oninput: move |e| draft.write().0 = e.value(),
                                }
                            }
                            if asset.kind != "item" {
                                field::Root { class: "field",
                                    field::Label { r#for: "bnt-amount", "Amount (you hold {asset.amount_display})" }
                                    input {
                                        id: "bnt-amount",
                                        class: "input",
                                        value: "{draft.read().1}",
                                        disabled: is_busy,
                                        placeholder: "0",
                                        oninput: move |e| draft.write().1 = e.value(),
                                    }
                                }
                            }
                            if let Some(ref text) = msg {
                                p { class: "settings-row-desc", "{text}" }
                            }
                            div { class: "actions",
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    disabled: is_busy,
                                    onclick: move |_| { crate::sound::click();
                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Reset);
                                        if let Some(mut ext) = composing_ext {
                                            ext.set(None);
                                        }
                                        holdings_chart.send(BntHoldingsEvent::Close);
                                    },
                                    button::Label { "Cancel" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    disabled: is_busy,
                                    onclick: move |_| { crate::sound::click();
                                        let Some(svc) = svc_burn.clone() else {
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                                                error: "Wallet service unavailable.".to_string(),
                                            });
                                            return;
                                        };
                                        let units = if asset_kind_burn == "item" {
                                            Some("1".to_string())
                                        } else {
                                            parse_token_amount(&draft.read().1, asset_dec as u32)
                                        };
                                        let Some(units) = units else {
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                                                error: "Enter a valid positive amount to burn.".to_string(),
                                            });
                                            return;
                                        };
                                        let aid = asset_id_burn.clone();
                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start {
                                            action: "Burning…".to_string(),
                                        });
                                        spawn(async move {
                                            let svc_inner = Arc::clone(&svc);
                                            let res = svc
                                                .engine
                                                .runtime_handle()
                                                .spawn_blocking(move || {
                                                    let active = {
                                                        let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                                                        let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                                                        (a.summary.clone(), a.deriver.clone())
                                                    };
                                                    let reply = crate::bnt_native::burn_bnt_asset(
                                                        &svc_inner,
                                                        &active.0,
                                                        &active.1,
                                                        &serde_json::json!({ "assetId": aid, "amount": units }),
                                                        Some("handcash".to_string()),
                                                    );
                                                    if reply.status == 200 {
                                                        Ok(())
                                                    } else {
                                                        let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                                            .ok()
                                                            .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                                            .unwrap_or_else(|| reply.body.clone());
                                                        Err(desc)
                                                    }
                                                })
                                                .await
                                                .unwrap_or_else(|e| Err(format!("Burn task failed: {e}")));
                                            match res {
                                                Ok(()) => {
                                                    draft.write().1 = String::new();
                                                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                    if let Some(mut ext) = composing_ext {
                                                        ext.set(None);
                                                    }
                                                    holdings_chart.send(BntHoldingsEvent::Close);
                                                }
                                                Err(err) => action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: err }),
                                            }
                                        });
                                    },
                                    button::Label { "Burn" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: is_busy,
                                    onclick: move |_| { crate::sound::click();
                                        let Some(svc) = svc_send.clone() else {
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                                                error: "Wallet service unavailable.".to_string(),
                                            });
                                            return;
                                        };
                                        let units = if asset_kind_send == "item" {
                                            Some("1".to_string())
                                        } else {
                                            parse_token_amount(&draft.read().1, asset_dec as u32)
                                        };
                                        let Some(units) = units else {
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail {
                                                error: "Enter a valid positive amount.".to_string(),
                                            });
                                            return;
                                        };
                                        let raw_rec = draft.read().0.clone();
                                        let aid = asset_id_send.clone();
                                        let mode = asset_mode.clone();
                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start {
                                            action: "Sending…".to_string(),
                                        });
                                        spawn(async move {
                                            let svc_inner = Arc::clone(&svc);
                                            let res = svc
                                                .engine
                                                .runtime_handle()
                                                .spawn_blocking(move || {
                                                    let active = {
                                                        let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                                                        let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                                                        (a.summary.clone(), a.deriver.clone())
                                                    };
                                                    let recipient_key = resolve_bnt_recipient_key(&svc_inner, &active.0, &raw_rec)?;
                                                    let body = serde_json::json!({
                                                        "assetId": aid,
                                                        "recipient": recipient_key,
                                                        "amount": units,
                                                    });
                                                    let reply = if mode == "countersign" {
                                                        crate::bnt_native::transfer_countersigned_asset(
                                                            &svc_inner,
                                                            &active.0,
                                                            &active.1,
                                                            &body,
                                                            Some("handcash".to_string()),
                                                        )
                                                    } else {
                                                        crate::bnt_native::transfer_bnt_asset(
                                                            &svc_inner,
                                                            &active.0,
                                                            &active.1,
                                                            &body,
                                                            Some("handcash".to_string()),
                                                        )
                                                    };
                                                    if reply.status == 200 {
                                                        Ok(())
                                                    } else {
                                                        let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                                            .ok()
                                                            .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                                            .unwrap_or_else(|| reply.body.clone());
                                                        Err(desc)
                                                    }
                                                })
                                                .await
                                                .unwrap_or_else(|e| Err(format!("Transfer task failed: {e}")));
                                            match res {
                                                Ok(()) => {
                                                    draft.set((String::new(), String::new()));
                                                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                    if let Some(mut ext) = composing_ext {
                                                        ext.set(None);
                                                    }
                                                    holdings_chart.send(BntHoldingsEvent::Close);
                                                }
                                                Err(err) => action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: err }),
                                            }
                                        });
                                    },
                                    button::Label { "Send" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn BntAssetDetailsPanel(
    asset_id: String,
    chain: String,
    snap: WalletSnapshot,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<crate::ui::chrome::DockSpec>>,
    dock_trigger: Signal<crate::ui::chrome::DockTrigger>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    use crate::ui::chrome::{
        use_wallet_action_dock, ActionIcon, ActionTone, DockActionSpec, DockSpec, WalletActionDock,
    };
    use handcash_machines::async_action::{
        AsyncActionConfirm, AsyncActionEvent, AsyncActionMachine, AsyncActionState,
    };
    let services = use_context::<Arc<crate::state::AppServices>>();
    let drop_chart = use_aeon_machine::<AsyncActionMachine>();
    let drop_confirming = matches!(
        drop_chart.state(),
        AsyncActionState::Confirming | AsyncActionState::Busy | AsyncActionState::Failure
    );
    let drop_busy = matches!(drop_chart.state(), AsyncActionState::Busy);
    let drop_err = drop_chart.context().error.clone();

    let asset_opt = snap
        .bnt_assets
        .iter()
        .find(|a| a.asset_id.eq_ignore_ascii_case(&asset_id))
        .cloned();

    let desired_dock = asset_opt.as_ref().map(|a| {
        let is_nft = a.kind == "item";
        let burn = DockActionSpec::new(
            "burn",
            if is_nft { "Burn item" } else { "Burn" },
            ActionTone::Danger,
            ActionIcon::Fire,
        )
        .short_label("Burn");
        let send = DockActionSpec::new(
            "send",
            if is_nft { "Send item" } else { "Send" },
            ActionTone::Primary,
            ActionIcon::Send,
        )
        .short_label("Send");
        if drop_confirming {
            let dropping = drop_busy;
            DockSpec {
                aria_label: "Confirm local drop",
                secondary: Some(
                    DockActionSpec::new("cancel-drop", "Cancel", ActionTone::Secondary, ActionIcon::Close)
                        .disabled(dropping),
                ),
                primary: DockActionSpec::new(
                    "confirm-drop",
                    if dropping { "Dropping…" } else { "Confirm drop" },
                    ActionTone::Danger,
                    ActionIcon::Close,
                )
                .disabled(dropping),
            }
        } else {
            let drop_local = DockActionSpec::new(
                "drop-local",
                "Drop locally",
                ActionTone::Secondary,
                ActionIcon::Close,
            )
            .short_label("Drop");
            if a.image_url.as_deref().is_some_and(|u| u.starts_with("data:")) {
                DockSpec::three(
                    if is_nft { "Collectable actions" } else { "Token actions" },
                    burn.with_tertiary(drop_local),
                    DockActionSpec::new(
                        "save-image",
                        "Save image",
                        ActionTone::Secondary,
                        ActionIcon::Download,
                    )
                    .short_label("Save"),
                    send,
                )
            } else {
                DockSpec::three(
                    if is_nft { "Collectable actions" } else { "Token actions" },
                    drop_local,
                    burn,
                    send,
                )
            }
        }
    });
    let dock = Some(WalletActionDock {
        spec: dock_spec,
        trigger: dock_trigger,
    });
    let asset_for_dock = asset_opt.clone();
    let svc_for_drop = Arc::clone(&services);
    use_wallet_action_dock(dock, desired_dock, move |action_id| {
        let Some(ref a) = asset_for_dock else {
            return;
        };
        let lbl = bnt_asset_view_from_snapshot(a).display_label();
        match action_id {
            "drop-local" => {
                drop_chart.send(AsyncActionEvent::Request {
                    action: "drop-local".into(),
                    confirm: AsyncActionConfirm {
                        title: "Drop locally".into(),
                        body: String::new(),
                        confirm_label: "Confirm drop".into(),
                        cancel_label: Some("Cancel".into()),
                        danger: true,
                    },
                });
            }
            "cancel-drop" => {
                if matches!(drop_chart.peek_snapshot().value, AsyncActionState::Busy) {
                    return;
                }
                drop_chart.send(AsyncActionEvent::Reset);
            }
            "confirm-drop" => {
                let st = drop_chart.peek_snapshot().value;
                if matches!(st, AsyncActionState::Busy) {
                    return;
                }
                if matches!(st, AsyncActionState::Confirming) {
                    drop_chart.send(AsyncActionEvent::Confirm);
                } else {
                    drop_chart.send(AsyncActionEvent::Start { action: "drop-local".into() });
                }
                let svc = Arc::clone(&svc_for_drop);
                let aid = a.asset_id.clone();
                spawn(async move {
                    let svc_inner = Arc::clone(&svc);
                    let res = svc
                        .engine
                        .runtime_handle()
                        .spawn_blocking(move || {
                            let summary = {
                                let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                                guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?.summary.clone()
                            };
                            crate::bnt_native::drop_bnt_asset(&svc_inner, &summary, &aid)
                                .map_err(|r| r.message)
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("Drop task failed: {e}")));
                    match res {
                        Ok(_) => {
                            drop_chart.send(AsyncActionEvent::Succeed);
                            toast.set(Some(ToastNotice {
                                title: format!("Dropped {lbl} locally"),
                                body: Some("Removed from this wallet only; nothing was sent on chain.".into()),
                                tone: "success",
                            }));
                            dock_spec.set(None);
                            nav_child.set(None);
                        }
                        Err(e) => {
                            drop_chart.send(AsyncActionEvent::Fail { error: e });
                        }
                    }
                });
            }
            "save-image" => {
                if let Some(ref img) = a.image_url {
                    crate::ui::collectables::save_image(img.clone(), lbl, toast);
                }
            }
            "burn" => {
                dock_spec.set(None);
                nav_child.set(Some(NavChild::BurnBnt(a.asset_id.clone())));
            }
            "send" => {
                dock_spec.set(None);
                nav_child.set(Some(NavChild::SendBnt(a.asset_id.clone())));
            }
            _ => {}
        }
    });

    let Some(asset) = asset_opt else {
        return rsx! {
            div {
                class: "nav-child-panel collectable-details",
                "data-aeon-scope": "collectable-details",
                "data-aeon-state": "missing",
                crate::ui::EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 28 } }),
                    title: "Asset unavailable",
                    body: Some("This BNT asset is no longer in the wallet or could not be loaded.".into()),
                }
            }
        };
    };

    let view = bnt_asset_view_from_snapshot(&asset);
    let label = view.display_label();
    let is_item = asset.kind == "item";
    let is_ipt = asset.mode == "countersign";
    let kind_badge = match (is_item, is_ipt) {
        (true, true) => "IPT · Countersigned NFT",
        (true, false) => "Verified · BNT NFT",
        (false, true) => "IPT · Countersigned Token",
        (false, false) => "Verified · BNT Token",
    };
    let basket_name = match (is_item, is_ipt) {
        (true, true) => "iptnft",
        (true, false) => "bntnft",
        (false, true) => "iptft",
        (false, false) => "bntft",
    };
    let issuer_view = asset
        .issuers
        .first()
        .and_then(|k| handcash_engine::collectables::normalize_issuer(k))
        .map(|k| {
            let r = services.resolve_issuer_display(&chain, &k, None, true);
            crate::ui::collectables::IssuerView {
                identity_key: r.identity_key,
                label: r.label,
                state: r.state,
                profile_id: r.profile_id,
                image_url: r.image_url,
                issuer_attested: r.issuer_attested,
            }
        });

    let asset_id_copy = asset.asset_id.clone();
    let asset_id_meta = asset.asset_id.clone();
    let id_tag_meta = format!("{basket_name}:{}", asset.asset_id);
    let id_tag_display = truncate_mid(&id_tag_meta, 16);
    let deploy_meta = asset.deploy.clone();
    let col_meta = asset.collection.clone();
    let first_issuer_meta = asset.issuers.first().cloned();
    let bnt_model_ref = {
        let svc_glb = Arc::clone(&services);
        let aid_glb = asset.asset_id.clone();
        let img_glb = asset.image_url.clone();
        use_hook(move || -> Option<(String, Option<Arc<[u8]>>, Option<String>, Option<u64>)> {
            if !is_item {
                return None;
            }
            if let Some(summary) = svc_glb.current_session_summary() {
                if let Some(model_ref) =
                    crate::bnt_native::read_bnt_model_ref(&svc_glb, &summary, &aid_glb)
                {
                    return match model_ref {
                        crate::bnt_native::BntModelRef::Inline { bytes, .. } => {
                            Some((String::new(), Some(Arc::from(bytes)), None, None))
                        }
                        crate::bnt_native::BntModelRef::OffChain {
                            sha256_hex,
                            byte_len,
                            ..
                        } => {
                            let url = crate::media_cache::brc_cloud_media_3d_url(
                                crate::health::PUBLIC_BRC_CLOUD_ORIGIN,
                                &sha256_hex,
                            );
                            Some((url, None, Some(sha256_hex), byte_len))
                        }
                    };
                }
            }
            if crate::ui::collectables::is_glb_model_item("", img_glb.as_deref()) {
                return img_glb.map(|u| (u, None, None, None));
            }
            None
        })
    };
    let is_glb_model = is_item && bnt_model_ref.is_some();
    let model_cache_dir = services.media_cache_dir();

    rsx! {
        div {
            class: "nav-child-panel collectable-details",
            "data-aeon-scope": "collectable-details",
            "data-aeon-state": "ready",

            div {
                class: if is_glb_model {
                    "collectable-details-hero is-model"
                } else {
                    "collectable-details-hero"
                },
                div {
                    class: if is_glb_model {
                        "collectable-model-stage"
                    } else {
                        "collectable-media collectable-media-md"
                    },
                    if is_glb_model {
                        if let Some((ref model_src, ref inline_bytes, ref expected_sha, expected_len)) = bnt_model_ref {
                            DeferredModelViewer {
                                src: model_src.clone(),
                                alt: label.clone(),
                                inline_bytes: inline_bytes.clone(),
                                expected_sha256: expected_sha.clone(),
                                expected_byte_len: expected_len,
                                cache_dir: Some(model_cache_dir.clone()),
                                fallback_icon_url: asset.image_url.clone(),
                                on_open_external: Some(EventHandler::new({
                                    let svc_model = try_use_context::<Arc<crate::state::AppServices>>();
                                    let model_alt = label.clone();
                                    move |u: String| {
                                        if let Some(ref svc) = svc_model {
                                            let _ = crate::ui::app_browser::open_url_with_preference(
                                                svc,
                                                &u,
                                                Some(&model_alt),
                                                None,
                                            );
                                        } else {
                                            let _ = crate::state::open_external_url(&u);
                                        }
                                    }
                                })),
                            }
                        } else {
                            FungibleTokenFace {
                                token_id: asset.asset_id.clone(),
                                sym: label.clone(),
                                icon_url: asset.image_url.clone(),
                                size: 96,
                            }
                        }
                    } else {
                        FungibleTokenFace {
                            token_id: asset.asset_id.clone(),
                            sym: label.clone(),
                            icon_url: asset.image_url.clone(),
                            size: 96,
                        }
                    }
                }
                div { class: "collectable-details-copy",
                    h3 { class: "collectable-details-name", "{label}" }
                    if let Some(iv) = issuer_view {
                        crate::ui::collectables::IssuerIdentityMark {
                            view: iv,
                            class: Some("detail-issuer-mark".to_string()),
                        }
                    }
                    p { class: "collectable-details-app",
                        if is_item {
                            "{view.amount_display}"
                        } else {
                            "Balance: {view.amount_display} {label}"
                        }
                    }
                    p { class: "collectable-authenticity collectable-authenticity-brc150",
                        VerifiedIcon { size: 14 }
                        span { "{kind_badge}" }
                    }
                    if let Some(ref supply) = view.supply_label {
                        p { class: "collectable-details-app", "{supply}" }
                    }
                    div { class: "collectable-details-media-actions",
                        button {
                            r#type: "button",
                            class: "btn btn-ghost btn-icon",
                            onclick: move |_| { crate::sound::click();
                                match copy_to_clipboard(&asset_id_copy) {
                                    Ok(()) => toast.set(Some(ToastNotice {
                                        title: "Asset ID copied".into(),
                                        body: Some(truncate_mid(&asset_id_copy, 12)),
                                        tone: "success",
                                    })),
                                    Err(e) => toast.set(Some(ToastNotice {
                                        title: "Copy failed".into(),
                                        body: Some(e),
                                        tone: "error",
                                    })),
                                }
                            },
                            CopyIcon { size: 14 }
                            span { "Copy ID" }
                        }
                    }
                    if let Some(err) = drop_err.clone() {
                        p { class: "error", role: "alert", "{err}" }
                    }
                }
            }

            AssetHistoryList {
                events: {
                    let now_ts = crate::state::now_ms();
                    let dep_tx = asset.deploy.split(['_', '.']).next().unwrap_or("");
                    snap.activity
                        .iter()
                        .filter(|row| {
                            let m = snap.activity_meta.get(&row.activity_id);
                            (!dep_tx.is_empty() && row.txid.as_deref() == Some(dep_tx))
                                || m.is_some_and(|x| {
                                    x.token_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&asset.asset_id))
                                        || x.item_origin.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&asset.asset_id))
                                })
                                || (!label.trim().is_empty() && row.title.contains(&label))
                        })
                        .take(25)
                        .map(|row| ItemHistoryEventView {
                            id: row.activity_id.clone(),
                            kind: row.kind.clone(),
                            title: crate::ui::activity::activity_row_title(row, snap.activity_meta.get(&row.activity_id)),
                            detail: row
                                .txid
                                .as_deref()
                                .map(|t| truncate_mid(t, 10))
                                .unwrap_or_default(),
                            when_label: Some(crate::ui::activity::format_activity_when(row.sort_ts_ms, now_ts)),
                            contact_label: row.counterparty.clone(),
                            asset_name: None,
                        })
                        .collect()
                },
                on_open_event: Some(EventHandler::new(move |aid: String| {
                    nav_child.set(Some(NavChild::PaymentDetails(aid)));
                })),
            }

            dl { class: "collectable-details-meta",
                dt { "Asset ID" }
                dd {
                    button {
                        r#type: "button",
                        class: "mono collectable-meta-copy",
                        title: "Click to copy asset ID\n{asset_id_meta}",
                        onclick: move |_| { crate::sound::click();
                            let _ = copy_to_clipboard(&asset_id_meta);
                            toast.set(Some(ToastNotice {
                                title: "Asset ID copied".into(),
                                body: Some(truncate_mid(&asset_id_meta, 12)),
                                tone: "success",
                            }));
                        },
                        span { class: "collectable-meta-copy-text", "{truncate_mid(&asset.asset_id, 14)}" }
                        CopyIcon { size: 12 }
                    }
                }
                dt { "Deploy" }
                dd {
                    button {
                        r#type: "button",
                        class: "mono collectable-meta-copy",
                        title: "Click to copy deploy\n{deploy_meta}",
                        onclick: move |_| { crate::sound::click();
                            let _ = copy_to_clipboard(&deploy_meta);
                            toast.set(Some(ToastNotice {
                                title: "Deploy copied".into(),
                                body: Some(truncate_mid(&deploy_meta, 12)),
                                tone: "success",
                            }));
                        },
                        span { class: "collectable-meta-copy-text", "{truncate_mid(&asset.deploy, 14)}" }
                        CopyIcon { size: 12 }
                    }
                }
                dt { "Basket" }
                dd { span { class: "mono", "{basket_name}" } }
                dt { "ID tag" }
                dd {
                    button {
                        r#type: "button",
                        class: "mono collectable-meta-copy",
                        title: "Click to copy ID tag\n{id_tag_meta}",
                        onclick: move |_| { crate::sound::click();
                            let _ = copy_to_clipboard(&id_tag_meta);
                            toast.set(Some(ToastNotice {
                                title: "ID tag copied".into(),
                                body: Some(truncate_mid(&id_tag_meta, 14)),
                                tone: "success",
                            }));
                        },
                        span { class: "collectable-meta-copy-text", "{id_tag_display}" }
                        CopyIcon { size: 12 }
                    }
                }
                if let Some(col) = col_meta {
                    {
                        let col_copy = col.clone();
                        let col_short = truncate_mid(&col, 14);
                        rsx! {
                            dt { "Collection" }
                            dd {
                                button {
                                    r#type: "button",
                                    class: "mono collectable-meta-copy",
                                    title: "Click to copy collection\n{col_copy}",
                                    onclick: move |_| { crate::sound::click();
                                        let _ = copy_to_clipboard(&col_copy);
                                        toast.set(Some(ToastNotice {
                                            title: "Collection copied".into(),
                                            body: Some(truncate_mid(&col_copy, 12)),
                                            tone: "success",
                                        }));
                                    },
                                    span { class: "collectable-meta-copy-text", "{col_short}" }
                                    CopyIcon { size: 12 }
                                }
                            }
                        }
                    }
                }
                if let Some(iss_k) = first_issuer_meta {
                    dt { "Issuer" }
                    dd {
                        button {
                            r#type: "button",
                            class: "mono collectable-meta-copy",
                            title: "Click to copy issuer key\n{iss_k}",
                            onclick: move |_| { crate::sound::click();
                                let _ = copy_to_clipboard(&iss_k);
                                toast.set(Some(ToastNotice {
                                    title: "Issuer copied".into(),
                                    body: Some(truncate_mid(&iss_k, 12)),
                                    tone: "success",
                                }));
                            },
                            span { class: "collectable-meta-copy-text", "{truncate_mid(&asset.issuers[0], 14)}" }
                            CopyIcon { size: 12 }
                        }
                    }
                }
            }
        }
    }
}

/// Dedicated action-bar Send flow for BNT/IPT tokens and NFTs (`NavChild::SendBnt`),
/// matching `SendCollectablePanel` (`editing` → `confirming` → `handoff` / `failure`).
#[component]
pub fn SendBntPanel(
    asset_id: String,
    #[props(default = "main".to_string())] chain: String,
    snap: WalletSnapshot,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<crate::ui::chrome::DockSpec>>,
    dock_trigger: Signal<crate::ui::chrome::DockTrigger>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    use crate::ui::chrome::{
        use_wallet_action_dock, ActionIcon, ActionTone, DockActionSpec, DockSpec, WalletActionDock,
    };
    use handcash_machines::asset_send::{
        AssetSendEvent, AssetSendInput, AssetSendMachine, AssetSendState,
    };
    use handcash_machines::async_action::{AsyncActionEvent, AsyncActionMachine, AsyncActionState};

    let services = use_context::<Arc<crate::state::AppServices>>();
    let asset_opt = snap
        .bnt_assets
        .iter()
        .find(|a| a.asset_id.eq_ignore_ascii_case(&asset_id))
        .cloned();
    let is_item = asset_opt.as_ref().is_some_and(|a| a.kind == "item");
    let send_chart = use_aeon_machine_with::<AssetSendMachine>(AssetSendInput {
        needs_quantity: !is_item,
    });
    struct ContactSuggestDisclosure;
    impl aeon_primitives::Statechart for ContactSuggestDisclosure {
        type State = bool;
        type Context = ();
        type Event = bool;
        type Input = ();
        const ID: &'static str = "contactSuggestDisclosure";
        fn initial(_input: Self::Input) -> aeon_primitives::Snapshot<Self::State, Self::Context> {
            aeon_primitives::Snapshot::new(false, ())
        }
        fn transition(
            _snapshot: &aeon_primitives::Snapshot<Self::State, Self::Context>,
            event: Self::Event,
        ) -> aeon_primitives::Snapshot<Self::State, Self::Context> {
            aeon_primitives::Snapshot::new(event, ())
        }
        fn state_value(state: &Self::State) -> aeon_core::StateValue {
            aeon_core::StateValue::leaf(if *state { "open" } else { "closed" })
        }
    }
    let exec_chart = use_aeon_machine::<AsyncActionMachine>();
    let show_contacts = use_aeon_machine::<ContactSuggestDisclosure>();

    let send_state = send_chart.state();
    let send_ctx = send_chart.context();
    let is_sending = matches!(exec_chart.state(), AsyncActionState::Busy);
    let is_failure = matches!(send_state, AssetSendState::Failure);
    let is_confirming = matches!(send_state, AssetSendState::Confirming | AssetSendState::Handoff) || is_sending;
    let state_attr = if is_sending {
        "sending".to_string()
    } else {
        send_chart.state_attr()
    };

    let raw_to = send_ctx.to.clone();
    let raw_qty = send_ctx.quantity.clone();
    let recipient_ok = !raw_to.trim().is_empty();
    let parsed_units: Option<String> = asset_opt.as_ref().and_then(|a| {
        if a.kind == "item" {
            Some("1".to_string())
        } else {
            parse_token_amount(&raw_qty, a.dec as u32)
        }
    });
    let available_u128 = asset_opt
        .as_ref()
        .and_then(|a| a.balance.parse::<u128>().ok())
        .unwrap_or(0);
    let over_balance = parsed_units
        .as_deref()
        .and_then(|u| u.parse::<u128>().ok())
        .is_some_and(|u| u > available_u128);
    let can_review = asset_opt.is_some() && recipient_ok && parsed_units.is_some() && !over_balance;

    let desired_dock = asset_opt.as_ref().map(|_| {
        if is_failure {
            DockSpec {
                aria_label: "Asset send failure actions",
                secondary: Some(DockActionSpec::new(
                    "cancel",
                    "Close",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "back",
                    "Edit",
                    ActionTone::Primary,
                    ActionIcon::Back,
                ),
            }
        } else if is_confirming {
            DockSpec {
                aria_label: "Confirm asset transfer",
                secondary: Some(
                    DockActionSpec::new("back", "Back", ActionTone::Secondary, ActionIcon::Back)
                        .disabled(is_sending),
                ),
                primary: DockActionSpec::new(
                    "confirm",
                    if is_sending { "Sending…" } else { "Confirm" },
                    ActionTone::Primary,
                    ActionIcon::Check,
                )
                .disabled(is_sending),
            }
        } else {
            DockSpec {
                aria_label: "Asset send actions",
                secondary: Some(DockActionSpec::new(
                    "cancel",
                    "Cancel",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "review",
                    "Review",
                    ActionTone::Primary,
                    ActionIcon::Check,
                )
                .disabled(!can_review),
            }
        }
    });

    let dock = Some(WalletActionDock {
        spec: dock_spec,
        trigger: dock_trigger,
    });
    let svc_dock = Arc::clone(&services);
    let asset_dock = asset_opt.clone();
    let units_dock = parsed_units.clone();
    use_wallet_action_dock(dock, desired_dock, move |action_id| match action_id {
        "cancel" => {
            if matches!(exec_chart.peek_snapshot().value, AsyncActionState::Busy) {
                return;
            }
            dock_spec.set(None);
            if let Some(ref a) = asset_dock {
                nav_child.set(Some(NavChild::BntAssetDetails(a.asset_id.clone())));
            } else {
                nav_child.set(None);
            }
        }
        "review" => {
            if can_review {
                send_chart.send(AssetSendEvent::Review);
            }
        }
        "back" => {
            if matches!(exec_chart.peek_snapshot().value, AsyncActionState::Busy) {
                return;
            }
            exec_chart.send(AsyncActionEvent::Reset);
            send_chart.send(AssetSendEvent::Back);
        }
        "confirm" => {
            if matches!(exec_chart.peek_snapshot().value, AsyncActionState::Busy)
                || !matches!(send_chart.peek_snapshot().value, AssetSendState::Confirming)
            {
                return;
            }
            let Some(ref a) = asset_dock else { return; };
            let Some(units) = units_dock.clone() else {
                send_chart.send(AssetSendEvent::Fail {
                    error: "Enter a valid positive amount.".into(),
                });
                return;
            };
            let raw_rec = send_chart.peek_snapshot().context.to.trim().to_string();
            if raw_rec.is_empty() {
                send_chart.send(AssetSendEvent::Fail {
                    error: "Enter a recipient first.".into(),
                });
                return;
            }
            let lbl = bnt_asset_view_from_snapshot(a).display_label();
            let aid = a.asset_id.clone();
            let mode = a.mode.clone();
            let svc = Arc::clone(&svc_dock);
            exec_chart.send(AsyncActionEvent::Start {
                action: "Sending…".into(),
            });
            spawn(async move {
                let svc_inner = Arc::clone(&svc);
                let rec_copy = raw_rec.clone();
                let res = svc
                    .engine
                    .runtime_handle()
                    .spawn_blocking(move || {
                        let active = {
                            let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                            let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                            (a.summary.clone(), a.deriver.clone())
                        };
                        let recipient_key = resolve_bnt_recipient_key(&svc_inner, &active.0, &rec_copy)?;
                        let body = serde_json::json!({
                            "assetId": aid,
                            "recipient": recipient_key,
                            "amount": units,
                        });
                        let reply = if mode == "countersign" {
                            crate::bnt_native::transfer_countersigned_asset(
                                &svc_inner,
                                &active.0,
                                &active.1,
                                &body,
                                Some("handcash".to_string()),
                            )
                        } else {
                            crate::bnt_native::transfer_bnt_asset(
                                &svc_inner,
                                &active.0,
                                &active.1,
                                &body,
                                Some("handcash".to_string()),
                            )
                        };
                        if reply.status == 200 {
                            Ok(())
                        } else {
                            let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                .ok()
                                .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                .unwrap_or_else(|| reply.body.clone());
                            Err(desc)
                        }
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("Transfer task failed: {e}")));
                match res {
                    Ok(()) => {
                        exec_chart.send(AsyncActionEvent::Succeed);
                        send_chart.send(AssetSendEvent::Confirm);
                        toast.set(Some(ToastNotice {
                            title: format!("Sent {lbl}"),
                            body: Some(format!("To {raw_rec}")),
                            tone: "success",
                        }));
                        dock_spec.set(None);
                        nav_child.set(None);
                    }
                    Err(error) => {
                        exec_chart.send(AsyncActionEvent::Fail { error: error.clone() });
                        send_chart.send(AssetSendEvent::Fail { error });
                    }
                }
            });
        }
        _ => {}
    });

    let Some(asset) = asset_opt else {
        return rsx! {
            div {
                class: "nav-child-panel send-panel send-collectable-panel",
                "data-aeon-scope": "send-bnt",
                "data-aeon-state": "missing",
                crate::ui::EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 22 } }),
                    title: "Asset unavailable",
                    body: Some("This asset is no longer in the wallet or could not be loaded.".into()),
                }
            }
        };
    };

    let view = bnt_asset_view_from_snapshot(&asset);
    let label = view.display_label();
    let _ = chain;
    let friends = services.list_friends();
    let matching_friends = if !is_confirming && !is_failure {
        crate::ui_helpers::match_send_friends(&friends, &raw_to, show_contacts.state(), 5)
    } else {
        Vec::new()
    };
    let qty_display = if is_item {
        label.clone()
    } else {
        format!("{} {label}", raw_qty.trim())
    };
    let max_display = view.amount_display.clone();
    let send_err = send_ctx.error.clone();

    rsx! {
        div {
            class: "nav-child-panel send-panel send-collectable-panel",
            "data-aeon-scope": "send-bnt",
            "data-aeon-state": "{state_attr}",
            if is_failure {
                div { class: "send-stage send-stage-failure",
                    div { class: "send-stage-body send-stage-body-center",
                        p { class: "send-status-title", "Couldn’t send" }
                        p { class: "error send-failure-error", role: "alert",
                            "{send_err.as_deref().unwrap_or(\"The transfer was refused.\")}"
                        }
                    }
                }
            } else if !is_confirming {
                div { class: "send-stage send-stage-edit",
                    div { class: "send-layout",
                        div { class: "send-amount-hero send-collectable-hero",
                            div { class: "send-collectable-preview",
                                FungibleTokenFace {
                                    token_id: asset.asset_id.clone(),
                                    sym: label.clone(),
                                    icon_url: asset.image_url.clone(),
                                    size: 72,
                                }
                                div {
                                    p { class: "send-eyebrow",
                                        if is_item { "Send collectable" } else { "Send token" }
                                    }
                                    strong { class: "collectable-details-name", "{label}" }
                                    if !is_item {
                                        p { class: "collectable-details-app", "Balance: {view.amount_display} {label}" }
                                    }
                                }
                            }
                        }
                        div { class: "send-side",
                            div { class: "field friend-recipient-field send-to-field",
                                label { r#for: "bnt-send-to", "To" }
                                div { class: "send-to-input",
                                    input {
                                        id: "bnt-send-to",
                                        placeholder: "$handle or 66-hex identity key",
                                        autocomplete: "off",
                                        spellcheck: false,
                                        value: "{raw_to}",
                                        onfocus: move |_| show_contacts.send(true),
                                        onclick: move |_| { crate::sound::click(); show_contacts.send(true) },
                                        oninput: move |e| {
                                            send_chart.send(AssetSendEvent::Edit {
                                                to: Some(e.value()),
                                                quantity: None,
                                                friend_label: Some(None),
                                                payee_identity_key: Some(None),
                                            });
                                        },
                                    }
                                }
                                if !matching_friends.is_empty() {
                                    ul { class: "friend-suggest-list send-friend-suggest", role: "listbox",
                                        for friend in matching_friends {
                                            {
                                                let target = crate::ui_helpers::send_friend_target(&friend);
                                                let subtitle = crate::ui_helpers::send_friend_subtitle(&friend);
                                                let flabel = friend.label.clone();
                                                let fik = friend.identity_key.clone();
                                                rsx! {
                                                    li { key: "{friend.id}",
                                                        button {
                                                            r#type: "button",
                                                            class: "friend-suggest-item",
                                                            onclick: move |_| { crate::sound::click();
                                                                show_contacts.send(false);
                                                                send_chart.send(AssetSendEvent::Edit {
                                                                    to: Some(target.clone()),
                                                                    quantity: None,
                                                                    friend_label: Some(Some(flabel.clone())),
                                                                    payee_identity_key: Some(Some(fik.clone())),
                                                                });
                                                            },
                                                            span { class: "friend-suggest-copy",
                                                                strong { "{friend.label}" }
                                                                span { class: "mono", "{subtitle}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if !is_item {
                                div { class: "field",
                                    div { style: "display:flex;justify-content:space-between;align-items:center;gap:8px;",
                                        label { r#for: "bnt-send-amount", "Amount" }
                                        button {
                                            r#type: "button",
                                            class: "link-btn",
                                            onclick: move |_| { crate::sound::click();
                                                send_chart.send(AssetSendEvent::Edit {
                                                    to: None,
                                                    quantity: Some(max_display.clone()),
                                                    friend_label: None,
                                                    payee_identity_key: None,
                                                });
                                            },
                                            "Max: {view.amount_display}"
                                        }
                                    }
                                    input {
                                        id: "bnt-send-amount",
                                        placeholder: "0",
                                        value: "{raw_qty}",
                                        oninput: move |e| {
                                            send_chart.send(AssetSendEvent::Edit {
                                                to: None,
                                                quantity: Some(e.value()),
                                                friend_label: None,
                                                payee_identity_key: None,
                                            });
                                        },
                                    }
                                    if over_balance {
                                        p { class: "error", role: "status", "More than you hold." }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "send-stage send-stage-confirm",
                    div { class: "send-layout send-layout-confirm",
                        div { class: "send-amount-hero send-collectable-hero",
                            div { class: "send-collectable-preview",
                                FungibleTokenFace {
                                    token_id: asset.asset_id.clone(),
                                    sym: label.clone(),
                                    icon_url: asset.image_url.clone(),
                                    size: 72,
                                }
                                div {
                                    p { class: "send-eyebrow", "You’re sending" }
                                    strong { class: "collectable-details-name", "{qty_display}" }
                                }
                            }
                        }
                        div { class: "send-side",
                            p { class: "send-confirm-to",
                                "to "
                                strong { "{raw_to.trim()}" }
                            }
                            p {
                                class: "send-confirm-note",
                                "data-aeon-state": if is_sending { "sending" } else { "ready" },
                                if is_sending {
                                    "Signing and broadcasting asset transfer…"
                                } else {
                                    "The proof travels with it so their wallet checks it without an indexer. Confirm in the action bar above."
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Dedicated action-bar Burn flow for BNT/IPT tokens and NFTs (`NavChild::BurnBnt`),
/// matching `BurnAssetPanel` (`editing` → `confirming` → `burning` / `failure`).
#[component]
pub fn BurnBntPanel(
    asset_id: String,
    #[props(default = "main".to_string())] chain: String,
    snap: WalletSnapshot,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<crate::ui::chrome::DockSpec>>,
    dock_trigger: Signal<crate::ui::chrome::DockTrigger>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    use crate::ui::chrome::{
        use_wallet_action_dock, ActionIcon, ActionTone, DockActionSpec, DockSpec, WalletActionDock,
    };
    use handcash_machines::asset_burn_ui::{
        AssetBurnUiEvent, AssetBurnUiMachine, AssetBurnUiState,
    };

    use handcash_machines::async_action::{
        AsyncActionConfirm, AsyncActionEvent, AsyncActionMachine, AsyncActionState,
    };
    let services = use_context::<Arc<crate::state::AppServices>>();
    let drop_chart = use_aeon_machine::<AsyncActionMachine>();
    let drop_confirming = matches!(
        drop_chart.state(),
        AsyncActionState::Confirming | AsyncActionState::Busy | AsyncActionState::Failure
    );
    let drop_busy = matches!(drop_chart.state(), AsyncActionState::Busy);
    let drop_err = drop_chart.context().error.clone();
    let asset_opt = snap
        .bnt_assets
        .iter()
        .find(|a| a.asset_id.eq_ignore_ascii_case(&asset_id))
        .cloned();
    let is_item = asset_opt.as_ref().is_some_and(|a| a.kind == "item");
    let burn_chart = use_aeon_machine::<AssetBurnUiMachine>();
    let init_amount = asset_opt.as_ref().map(|a| {
        if a.kind == "item" {
            "1".to_string()
        } else {
            bnt_asset_view_from_snapshot(a).amount_display
        }
    });
    use_hook(move || {
        burn_chart.send(AssetBurnUiEvent::Open { amount: init_amount });
    });

    let burn_state = burn_chart.state();
    let burn_ctx = burn_chart.context();
    let is_burning = matches!(burn_state, AssetBurnUiState::Burning | AssetBurnUiState::Done);
    let is_failure = matches!(burn_state, AssetBurnUiState::Failure);
    let is_confirming = matches!(burn_state, AssetBurnUiState::Confirming) || is_burning;
    let state_attr = burn_chart.state_attr();
    let raw_amount = burn_ctx.amount.clone();
    let parsed_units: Option<String> = asset_opt.as_ref().and_then(|a| {
        if a.kind == "item" {
            Some("1".to_string())
        } else {
            parse_token_amount(&raw_amount, a.dec as u32)
        }
    });
    let available_u128 = asset_opt
        .as_ref()
        .and_then(|a| a.balance.parse::<u128>().ok())
        .unwrap_or(0);
    let over_balance = parsed_units
        .as_deref()
        .and_then(|u| u.parse::<u128>().ok())
        .is_some_and(|u| u > available_u128);
    let can_review = asset_opt.is_some() && parsed_units.is_some() && !over_balance;

    let desired_dock = asset_opt.as_ref().map(|_| {
        if drop_confirming {
            let dropping = drop_busy;
            DockSpec {
                aria_label: "Confirm local drop",
                secondary: Some(
                    DockActionSpec::new("cancel-drop", "Cancel", ActionTone::Secondary, ActionIcon::Close)
                        .disabled(dropping),
                ),
                primary: DockActionSpec::new(
                    "confirm-drop",
                    if dropping { "Dropping…" } else { "Confirm drop" },
                    ActionTone::Danger,
                    ActionIcon::Close,
                )
                .disabled(dropping),
            }
        } else if is_failure {
            DockSpec::three(
                "Burn failure actions",
                DockActionSpec::new(
                    "cancel",
                    "Close",
                    ActionTone::Secondary,
                    ActionIcon::Close,
                ),
                DockActionSpec::new(
                    "drop-local",
                    "Drop locally",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )
                .short_label("Drop"),
                DockActionSpec::new(
                    "back",
                    "Edit",
                    ActionTone::Primary,
                    ActionIcon::Check,
                ),
            )
        } else if is_confirming {
            DockSpec {
                aria_label: "Confirm permanent burn",
                secondary: Some(
                    DockActionSpec::new("back", "Back", ActionTone::Secondary, ActionIcon::Back)
                        .disabled(is_burning),
                ),
                primary: DockActionSpec::new(
                    "confirm-burn",
                    if is_burning { "Burning…" } else { "Confirm burn" },
                    ActionTone::Danger,
                    ActionIcon::Fire,
                )
                .disabled(is_burning),
            }
        } else {
            DockSpec {
                aria_label: "Review burn",
                secondary: Some(DockActionSpec::new(
                    "cancel",
                    "Cancel",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "review",
                    "Review",
                    ActionTone::Danger,
                    ActionIcon::Check,
                )
                .disabled(!can_review),
            }
        }
    });

    let dock = Some(WalletActionDock {
        spec: dock_spec,
        trigger: dock_trigger,
    });
    let svc_dock = Arc::clone(&services);
    let svc_drop_dock = Arc::clone(&services);
    let asset_dock = asset_opt.clone();
    let units_dock = parsed_units.clone();
    use_wallet_action_dock(dock, desired_dock, move |action_id| match action_id {
        "drop-local" => {
            drop_chart.send(AsyncActionEvent::Request {
                action: "drop-local".into(),
                confirm: AsyncActionConfirm {
                    title: "Drop locally".into(),
                    body: String::new(),
                    confirm_label: "Confirm drop".into(),
                    cancel_label: Some("Cancel".into()),
                    danger: true,
                },
            });
        }
        "cancel-drop" => {
            if matches!(drop_chart.peek_snapshot().value, AsyncActionState::Busy) {
                return;
            }
            drop_chart.send(AsyncActionEvent::Reset);
        }
        "confirm-drop" => {
            let st = drop_chart.peek_snapshot().value;
            if matches!(st, AsyncActionState::Busy) {
                return;
            }
            let Some(ref a) = asset_dock else { return; };
            if matches!(st, AsyncActionState::Confirming) {
                drop_chart.send(AsyncActionEvent::Confirm);
            } else {
                drop_chart.send(AsyncActionEvent::Start { action: "drop-local".into() });
            }
            let svc = Arc::clone(&svc_drop_dock);
            let aid = a.asset_id.clone();
            let lbl = bnt_asset_view_from_snapshot(a).display_label();
            spawn(async move {
                let svc_inner = Arc::clone(&svc);
                let res = svc
                    .engine
                    .runtime_handle()
                    .spawn_blocking(move || {
                        let summary = {
                            let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                            guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?.summary.clone()
                        };
                        crate::bnt_native::drop_bnt_asset(&svc_inner, &summary, &aid)
                            .map_err(|r| r.message)
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("Drop task failed: {e}")));
                match res {
                    Ok(_) => {
                        drop_chart.send(AsyncActionEvent::Succeed);
                        toast.set(Some(ToastNotice {
                            title: format!("Dropped {lbl} locally"),
                            body: Some("Removed from this wallet only; nothing was sent on chain.".into()),
                            tone: "success",
                        }));
                        dock_spec.set(None);
                        nav_child.set(None);
                    }
                    Err(e) => {
                        drop_chart.send(AsyncActionEvent::Fail { error: e });
                    }
                }
            });
        }
        "cancel" => {
            if matches!(burn_chart.peek_snapshot().value, AssetBurnUiState::Burning | AssetBurnUiState::Done) {
                return;
            }
            dock_spec.set(None);
            if let Some(ref a) = asset_dock {
                nav_child.set(Some(NavChild::BntAssetDetails(a.asset_id.clone())));
            } else {
                nav_child.set(None);
            }
        }
        "review" => {
            if can_review {
                burn_chart.send(AssetBurnUiEvent::Review);
            }
        }
        "back" => {
            if matches!(burn_chart.peek_snapshot().value, AssetBurnUiState::Burning | AssetBurnUiState::Done) {
                return;
            }
            burn_chart.send(AssetBurnUiEvent::Back);
        }
        "confirm-burn" => {
            // Irreversible burn requires explicit Confirming state and transition into Burning (`HC-S33-02`).
            if burn_chart.peek_snapshot().value != AssetBurnUiState::Confirming {
                return;
            }
            let Some(ref a) = asset_dock else { return; };
            let Some(units) = units_dock.clone() else {
                burn_chart.send(AssetBurnUiEvent::Fail {
                    error: "Enter a valid positive amount to burn.".into(),
                });
                return;
            };
            let lbl = bnt_asset_view_from_snapshot(a).display_label();
            let aid = a.asset_id.clone();
            let svc = Arc::clone(&svc_dock);
            burn_chart.send(AssetBurnUiEvent::Confirm);
            if burn_chart.peek_snapshot().value != AssetBurnUiState::Burning {
                return;
            }
            spawn(async move {
                let svc_inner = Arc::clone(&svc);
                let res = svc
                    .engine
                    .runtime_handle()
                    .spawn_blocking(move || {
                        let active = {
                            let guard = svc_inner.session.lock().map_err(|_| "Session locked.".to_string())?;
                            let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                            (a.summary.clone(), a.deriver.clone())
                        };
                        let reply = crate::bnt_native::burn_bnt_asset(
                            &svc_inner,
                            &active.0,
                            &active.1,
                            &serde_json::json!({ "assetId": aid, "amount": units }),
                            Some("handcash".to_string()),
                        );
                        if reply.status == 200 {
                            let parsed = serde_json::from_str::<serde_json::Value>(&reply.body).ok();
                            let is_proposal = parsed
                                .as_ref()
                                .and_then(|v| v.get("status").and_then(|s| s.as_str()))
                                == Some("proposal");
                            let txid = parsed
                                .as_ref()
                                .and_then(|v| {
                                    v.get("txid")
                                        .or_else(|| v.get("requestId"))
                                        .and_then(|s| s.as_str())
                                })
                                .unwrap_or_default()
                                .to_string();
                            let submitted = parsed
                                .as_ref()
                                .and_then(|v| v.get("submitted").and_then(|b| b.as_bool()))
                                .unwrap_or(false);
                            Ok((txid, is_proposal, submitted))
                        } else {
                            let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                .ok()
                                .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                .unwrap_or_else(|| reply.body.clone());
                            Err(desc)
                        }
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("Burn task failed: {e}")));
                match res {
                    Ok((txid, is_proposal, submitted)) => {
                        burn_chart.send(AssetBurnUiEvent::Success {
                            txid,
                            recovered_satoshis: 0,
                        });
                        toast.set(Some(if is_proposal {
                            ToastNotice {
                                title: format!("Burn proposal sent for {lbl}"),
                                body: Some(
                                    if submitted {
                                        "Waiting for the issuer to countersign before these units are burned."
                                    } else {
                                        "Saved locally. Waiting for issuer countersignature to finalize the burn."
                                    }
                                    .into(),
                                ),
                                tone: "success",
                            }
                        } else {
                            ToastNotice {
                                title: format!("Burned {lbl}"),
                                body: Some("It can never move again.".into()),
                                tone: "success",
                            }
                        }));
                        dock_spec.set(None);
                        nav_child.set(None);
                    }
                    Err(error) => burn_chart.send(AssetBurnUiEvent::Fail { error }),
                }
            });
        }
        _ => {}
    });

    let Some(asset) = asset_opt else {
        return rsx! {
            div {
                class: "nav-child-panel send-panel burn-panel",
                "data-aeon-scope": "asset-burn",
                "data-aeon-state": "missing",
                crate::ui::EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 22 } }),
                    title: "Asset unavailable",
                    body: Some("This asset is no longer in the wallet or could not be loaded.".into()),
                }
            }
        };
    };

    let view = bnt_asset_view_from_snapshot(&asset);
    let label = view.display_label();
    let _ = chain;
    let qty_display = if is_item {
        label.clone()
    } else {
        format!("{} {label}", raw_amount.trim())
    };
    let max_display = view.amount_display.clone();
    let burn_err = burn_ctx.error.clone();

    rsx! {
        div {
            class: "nav-child-panel send-panel burn-panel",
            "data-aeon-scope": "asset-burn",
            "data-aeon-state": "{state_attr}",
            if is_failure {
                div { class: "send-stage send-stage-failure",
                    div { class: "send-stage-body send-stage-body-center",
                        p { class: "send-status-title", "Couldn’t burn" }
                        p { class: "error send-failure-error", role: "alert",
                            "{burn_err.as_deref().unwrap_or(\"The burn was refused.\")}"
                        }
                        p { class: "burn-note",
                            "Old or invalid format? Drop it from this wallet locally — nothing is sent on chain."
                        }
                        if let Some(err) = drop_err.clone() {
                            p { class: "error", role: "alert", "{err}" }
                        }
                    }
                }
            } else if is_confirming {
                div { class: "send-stage send-stage-confirm",
                    div { class: "send-layout send-layout-confirm",
                        div { class: "send-amount-hero send-collectable-hero burn-hero",
                            div { class: "send-collectable-preview",
                                div { class: "burn-hero-media",
                                    FungibleTokenFace {
                                        token_id: asset.asset_id.clone(),
                                        sym: label.clone(),
                                        icon_url: asset.image_url.clone(),
                                        size: 48,
                                    }
                                }
                                div {
                                    p { class: "send-eyebrow burn-eyebrow", "Permanent burn" }
                                    strong { class: "collectable-details-name", "{qty_display}" }
                                }
                            }
                        }
                        div { class: "send-side",
                            p { class: "send-confirm-to",
                                "Permanently destroy {qty_display}?"
                            }
                            p { class: "burn-note",
                                if asset.mode == "countersign" && !asset.ipt_is_issuer && asset.ipt_phase.as_deref() != Some("released") {
                                    "Countersigned IPT asset — confirming submits a burn proposal for issuer countersignature. Once accepted on chain, it cannot be undone."
                                } else {
                                    "Destroyed on chain for good — no undo, and History backup cannot bring it back."
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "send-stage send-stage-edit",
                    div { class: "send-layout",
                        div { class: "send-amount-hero send-collectable-hero burn-hero",
                            div { class: "send-collectable-preview",
                                div { class: "burn-hero-media",
                                    FungibleTokenFace {
                                        token_id: asset.asset_id.clone(),
                                        sym: label.clone(),
                                        icon_url: asset.image_url.clone(),
                                        size: 48,
                                    }
                                }
                                div {
                                    p { class: "send-eyebrow burn-eyebrow",
                                        if is_item { "Burn collectable" } else { "Burn token" }
                                    }
                                    strong { class: "collectable-details-name", "{label}" }
                                    if !is_item {
                                        p { class: "collectable-details-app", "Balance: {view.amount_display} {label}" }
                                    }
                                }
                            }
                        }
                        div { class: "send-side",
                            if !is_item {
                                div { class: "field",
                                    div { style: "display:flex;justify-content:space-between;align-items:center;gap:8px;",
                                        label { r#for: "bnt-burn-amount", "Amount to burn" }
                                        button {
                                            r#type: "button",
                                            class: "link-btn",
                                            onclick: move |_| { crate::sound::click();
                                                burn_chart.send(AssetBurnUiEvent::SetAmount {
                                                    amount: max_display.clone(),
                                                });
                                            },
                                            "Max: {view.amount_display}"
                                        }
                                    }
                                    input {
                                        id: "bnt-burn-amount",
                                        placeholder: "0",
                                        value: "{raw_amount}",
                                        oninput: move |e| {
                                            burn_chart.send(AssetBurnUiEvent::SetAmount {
                                                amount: e.value(),
                                            });
                                        },
                                    }
                                    if over_balance {
                                        p { class: "error", role: "status", "More than you hold." }
                                    }
                                }
                            }
                            p { class: "burn-note",
                                "Goes to a key nobody holds and can never move again. Review and confirm in the action bar above."
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn IptAcceptRequestPanel(
    #[props(default)] sender: String,
    #[props(default)] request_id: Option<String>,
    #[props(default)] asset_label: String,
    #[props(default)] recipients: Vec<String>,
    #[props(default)] ef_hex: String,
    #[props(default)] on_cancel: Option<EventHandler<()>>,
) -> Element {
    use handcash_machines::ipt_accept_request::{
        IptAcceptRequest, IptAcceptRequestEvent, IptAcceptRequestMachine, IptAcceptRequestState,
        IptReservationResult,
    };
    let services = try_use_context::<Arc<crate::state::AppServices>>();
    let ipt_chart = use_aeon_machine::<IptAcceptRequestMachine>();
    let state_attr = ipt_chart.state().as_str();
    let err_msg = ipt_chart.context().error.as_ref().map(|e| e.message.clone());
    let busy = matches!(ipt_chart.state(), IptAcceptRequestState::Accepting | IptAcceptRequestState::Replaying);
    let is_held = matches!(ipt_chart.state(), IptAcceptRequestState::Held);
    let is_done = matches!(ipt_chart.state(), IptAcceptRequestState::Signed);
    let title_label = if asset_label.trim().is_empty() { "Issuer-accepted transfer".to_string() } else { asset_label.clone() };
    let sender_submit = sender.clone();
    let recipients_submit = recipients.clone();
    let ef_submit = ef_hex.clone();
    let req_id_fallback = request_id.clone().unwrap_or_else(|| "ipt-req".to_string());

    rsx! {
        section {
            class: "nav-child-panel ipt-accept-request",
            "data-aeon-scope": "ipt-accept-request",
            "data-aeon-state": "{state_attr}",
            h3 { "{title_label}" }
            if !sender.is_empty() {
                p { class: "settings-row-desc mono", "Sender: {sender}" }
            }
            if !recipients.is_empty() {
                p { class: "settings-row-desc", "Recipients: {recipients.len()}" }
            }
            if let Some(err) = err_msg {
                p { class: "error", role: "alert", "{err}" }
            }
            if is_done {
                p { class: "settings-hint", "Countersigned and ready to broadcast." }
            }
            div { class: "actions",
                if !is_done {
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary",
                        disabled: busy,
                        onclick: move |_| { crate::sound::click();
                            let ef_bytes = hex::decode(ef_submit.trim()).unwrap_or_default();
                            let req = IptAcceptRequest {
                                sender: sender_submit.clone(),
                                ef: ef_bytes.clone(),
                                recipients: recipients_submit.clone(),
                            };
                            if is_held {
                                ipt_chart.send(IptAcceptRequestEvent::Replay);
                            } else {
                                ipt_chart.send(IptAcceptRequestEvent::Submit { request: req });
                            }
                            let Some(svc) = services.clone() else {
                                ipt_chart.send(IptAcceptRequestEvent::AcceptError {
                                    message: "Wallet service unavailable.".into(),
                                    held: false,
                                });
                                return;
                            };
                            let req_id = req_id_fallback.clone();
                            let recip = recipients_submit.first().cloned().unwrap_or_default();
                            spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let active = {
                                        let guard = svc.session.lock().map_err(|_| ("Session locked.".to_string(), false))?;
                                        let a = guard.as_ref().ok_or_else(|| ("Unlock your wallet first.".to_string(), false))?;
                                        (a.summary.clone(), a.deriver.clone())
                                    };
                                    if ef_bytes.is_empty() {
                                        return Err(("Missing countersign proposal payload.".to_string(), false));
                                    }
                                    let body = serde_json::json!({
                                        "requestId": req_id,
                                        "recipient": recip,
                                        "efHex": hex::encode(&ef_bytes),
                                    });
                                    let reply = crate::bnt_native::transfer_countersigned_asset(
                                        &svc,
                                        &active.0,
                                        &active.1,
                                        &body,
                                        Some("handcash".to_string()),
                                    );
                                    if reply.status == 200 {
                                        Ok(IptReservationResult::Signed {
                                            request_id: req_id,
                                            signed_ef: ef_bytes,
                                        })
                                    } else {
                                        let desc = serde_json::from_str::<serde_json::Value>(&reply.body)
                                            .ok()
                                            .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(ToString::to_string))
                                            .unwrap_or(reply.body);
                                        Err((desc, reply.status == 423 || reply.status == 409))
                                    }
                                })
                                .await
                                .unwrap_or_else(|e| Err((format!("Countersign task failed: {e}"), false)));
                                match res {
                                    Ok(output) => ipt_chart.send(IptAcceptRequestEvent::AcceptDone { output }),
                                    Err((message, held)) => ipt_chart.send(IptAcceptRequestEvent::AcceptError { message, held }),
                                }
                            });
                        },
                        button::Label { if is_held { "Retry countersign" } else { "Accept & countersign" } }
                    }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    onclick: move |_| { crate::sound::click();
                        ipt_chart.send(IptAcceptRequestEvent::Cancel);
                        if let Some(cb) = on_cancel {
                            cb.call(());
                        }
                    },
                    button::Label { "Cancel" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sending_mark_action_classification_matches_ts() {
        assert_eq!(in_flight_action_for_verb("Sending"), "send");
        assert_eq!(in_flight_action_for_verb("Burning item"), "burn");
        assert_eq!(in_flight_action_for_verb("Listing on market"), "list");
        assert_eq!(in_flight_action_for_verb("Cancelling listing"), "cancel");
        assert_eq!(in_flight_action_for_verb("Buying item"), "buy");
    }

    #[test]
    fn ipt_accept_request_panel_ssr_binds_machine() {
        let mut dom = VirtualDom::new(|| {
            rsx! {
                IptAcceptRequestPanel {
                    sender: "02aabb".to_string(),
                    asset_label: "USDH".to_string(),
                    recipients: vec!["03ccdd".to_string()],
                }
            }
        });
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("data-aeon-scope=\"ipt-accept-request\""));
        assert!(html.contains("data-aeon-state=\"idle\""));
        assert!(html.contains("USDH"));
    }

    #[test]
    fn resolve_bnt_recipient_rejects_mutable_label_handle_spoof_and_unverified_keys() {
        let dir = std::env::temp_dir().join(format!("hc-bnt-recip-{}-{}", std::process::id(), crate::state::now_ms()));
        let svc = crate::state::AppServices::open_in(dir.clone(), true).unwrap();
        let (summary, _) = svc.create_vault("bntrecip", "Pass1234!", "test").unwrap();
        let real_ik = handcash_primitives::keys::SecretKeyBytes::random()
            .public_key_hex()
            .unwrap()
            .to_ascii_lowercase();

        // Contact whose mutable label is set to `$alice` (not a verified handle binding) MUST NOT resolve for `$alice`.
        let _ = svc.add_friend(&real_ik, Some("$alice")).unwrap();
        assert!(
            resolve_bnt_recipient_key(&svc, &summary, "$alice").is_err(),
            "mutable label '$alice' must not spoof verified $handle"
        );
        // Direct 66-hex identity key still resolves.
        assert_eq!(resolve_bnt_recipient_key(&svc, &summary, &real_ik).unwrap(), real_ik);

        // Legacy unverified handle contact stored with non-66-hex identity_key (`$bob`) MUST be rejected.
        let _ = svc.add_friend("$bob", None).unwrap();
        assert!(
            resolve_bnt_recipient_key(&svc, &summary, "$bob").is_err(),
            "unverified handle contact with non-66-hex identity_key must be rejected"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deferred_model_viewer_renders_inline_glb_and_rejects_invalid_or_disallowed_src() {
        use base64::Engine as _;
        let glb = crate::handle_card_3d::build_minimal_card_glb();
        let data_uri = format!(
            "data:model/gltf-binary;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&glb)
        );
        let mut dom = VirtualDom::new_with_props(
            |(src, alt): (String, String)| rsx! { DeferredModelViewer { src, alt } },
            (data_uri, "Test Card 3D".to_string()),
        );
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("data-aeon-scope=\"model-viewer\""));
        assert!(html.contains("collectable-model-preview"));
        assert!(html.contains("data:image/png;base64,"));
        assert!(html.contains("collectable-model-hud"));
        assert!(html.contains("Drag"));
        assert!(!html.contains("collectable-model-reset"));
        assert!(!html.contains("Open externally"));
        assert!(!html.contains("Rotate left"));
        assert!(!html.contains("Rotate right"));

        let mut bad_dom = VirtualDom::new_with_props(
            |(src, alt): (String, String)| rsx! { DeferredModelViewer { src, alt } },
            ("data:model/gltf-binary;base64,bm90Z2xi".to_string(), "Bad".to_string()),
        );
        bad_dom.rebuild_in_place();
        let bad_html = dioxus_ssr::render(&bad_dom);
        assert!(bad_html.contains("3D preview unavailable"));
        assert!(bad_html.contains("Try again"));

        let mut unsafe_dom = VirtualDom::new_with_props(
            |(src, alt): (String, String)| rsx! { DeferredModelViewer { src, alt } },
            ("http://169.254.169.254/latest/meta-data/".to_string(), "Unsafe".to_string()),
        );
        unsafe_dom.rebuild_in_place();
        let unsafe_html = dioxus_ssr::render(&unsafe_dom);
        assert!(unsafe_html.contains("3D preview unavailable"));
        assert!(unsafe_html.contains("https:// or loopback http://"));
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn deferred_model_viewer_drags_and_sizes_compactly_in_aeon_native() {
        use base64::Engine as _;
        use dioxus_elements::input_data::MouseButton;
        let glb = crate::handle_card_3d::build_minimal_card_glb();
        let data_uri = format!(
            "data:model/gltf-binary;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&glb)
        );
        let mut session = aeon_native::AeonNativeSession::new_with_props(
            |(src, alt): (String, String)| {
                let css = crate::css_scope::scope_html_css(&format!(
                    "{}\n{}\n{}",
                    crate::theme::AEON_ELECTRON_CSS,
                    crate::theme::HANDCASH_CSS,
                    crate::theme::LAYOUT_COMPACT_CSS
                ));
                let ov = crate::theme::build_theme_override_css(
                    &crate::theme::ResolvedTheme::dark_handcash(),
                );
                rsx! {
                    style { "{css}" }
                    style { "{ov}" }
                    div { class: "hc-root", "data-hc": "", "data-aeon-theme": "handcash", "data-aeon-mode": "dark",
                        div { class: "collectable-details-hero is-model",
                            div { class: "collectable-model-stage",
                                DeferredModelViewer { src, alt }
                            }
                            div { class: "collectable-details-copy", h3 { "Card" } }
                        }
                    }
                }
            },
            (data_uri, "Test Card 3D".to_string()),
            720.0,
            480.0,
        );
        let find_class = |s: &aeon_native::AeonNativeSession, cls: &str| {
            s.tree
                .nodes
                .iter()
                .flatten()
                .find(|n| n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == cls)))
                .map(|n| n.id)
        };
        let stage_id = find_class(&session, "collectable-model-stage").expect("stage node");
        let stage_rect = session.layout.nodes.get(&stage_id).expect("stage layout").abs_rect;
        assert!(
            stage_rect.width <= 210.0,
            "expected compact stage width <= 210px, got {}",
            stage_rect.width
        );
        assert!(
            stage_rect.height <= 200.0,
            "expected compact stage height <= 200px, got {}",
            stage_rect.height
        );
        let preview_id = find_class(&session, "collectable-model-preview").expect("preview node");
        let preview_rect = session.layout.nodes.get(&preview_id).expect("preview layout").abs_rect;
        let img_src_before = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.tag() == Some("img"))
            .and_then(|n| n.attr("src").map(str::to_owned))
            .expect("initial img src");
        let x0 = preview_rect.x + preview_rect.width * 0.35;
        let y0 = preview_rect.y + preview_rect.height * 0.5;
        session.dispatch_pointer_down(x0, y0, MouseButton::Primary);
        let down_style = find_class(&session, "collectable-model-preview")
            .and_then(|id| session.tree.get(id))
            .and_then(|n| n.attr("style"))
            .unwrap_or_default()
            .to_string();
        assert!(down_style.contains("cursor:grabbing"), "expected grabbing on mousedown, got {down_style}");
        session.dispatch_pointer_move(x0 + 42.0, y0 + 18.0);
        session.dispatch_pointer_up(x0 + 42.0, y0 + 18.0, MouseButton::Primary);
        let up_style = find_class(&session, "collectable-model-preview")
            .and_then(|id| session.tree.get(id))
            .and_then(|n| n.attr("style"))
            .unwrap_or_default()
            .to_string();
        assert!(up_style.contains("cursor:grab;"), "expected grab after mouseup, got {up_style}");
        let img_src_after = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.tag() == Some("img"))
            .and_then(|n| n.attr("src").map(str::to_owned))
            .expect("after drag img src");
        assert_ne!(img_src_before, img_src_after, "expected GLB preview to rotate after mouse drag");
    }
}
