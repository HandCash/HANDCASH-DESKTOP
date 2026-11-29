// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Display-only media bridge: Aeon consumes pixels, never fetches img src itself.
use dioxus::prelude::*;

#[cfg(feature = "aeon")]
mod loader {
    use aeon_native::ImagePixels;
    use base64::Engine;
    use std::{collections::VecDeque, sync::{Mutex, OnceLock}};
    const MAX_ENCODED: usize = 2 * 1024 * 1024;
    const CACHE_BYTES: usize = 32 * 1024 * 1024;
    static CACHE: Mutex<VecDeque<(String, ImagePixels)>> = Mutex::new(VecDeque::new());
    pub fn runtime() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2)
            .enable_all().build().expect("artwork runtime"))
    }
    pub fn decode(bytes: &[u8]) -> Option<ImagePixels> {
        if bytes.len() > MAX_ENCODED { return None; }
        if std::str::from_utf8(bytes).is_ok_and(|text| text.contains("<svg")) {
            // Inscription SVG is untrusted: no filesystem/network image references.
            let mut options = resvg::usvg::Options::default();
            options.image_href_resolver.resolve_string = Box::new(|_, _| None);
            options.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
            let tree = resvg::usvg::Tree::from_data(bytes, &options).ok()?;
            let size = tree.size();
            let scale = (512.0 / size.width().max(size.height())).min(1.0);
            let width = (size.width() * scale).ceil().max(1.0) as u32;
            let height = (size.height() * scale).ceil().max(1.0) as u32;
            let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
            resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
            // tiny-skia stores premultiplied RGBA; ImagePixels requires straight RGBA.
            let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
            for pixel in pixmap.pixels() {
                let p = pixel.demultiply();
                rgba.extend_from_slice(&[p.red(), p.green(), p.blue(), p.alpha()]);
            }
            return ImagePixels::rgba8(width, height, rgba).ok();
        }
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(2048);
        limits.max_image_height = Some(2048);
        limits.max_alloc = Some(32 * 1024 * 1024);
        reader.limits(limits);
        let mut img = reader.decode().ok()?;
        // Cap decoded raster artwork to 512px on the longest side (matching SVG
        // rasterization) so high-res cards do not thrash the 32 MB cache or GPU.
        const MAX_DIM: u32 = 512;
        if img.width() > MAX_DIM || img.height() > MAX_DIM {
            img = img.resize(MAX_DIM, MAX_DIM, image::imageops::FilterType::Triangle);
        }
        let rgba = img.into_rgba8();
        ImagePixels::rgba8(rgba.width(), rgba.height(), rgba.into_raw()).ok()
    }
    pub fn get_cached(src: &str) -> Option<ImagePixels> {
        use sha2::{Digest, Sha256};
        let key = hex::encode(Sha256::digest(src.as_bytes()));
        CACHE.lock().ok()?.iter().find(|(k, _)| k == &key).map(|(_, p)| p.clone())
    }
    pub async fn load(src: String) -> Option<ImagePixels> {
        use sha2::{Digest, Sha256};
        let key = hex::encode(Sha256::digest(src.as_bytes()));
        if let Some(pixels) = CACHE.lock().ok()?.iter().find(|(k, _)| k == &key).map(|(_, p)| p.clone()) {
            return Some(pixels);
        }
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
        let _slot = SLOTS.acquire().await.ok()?;
        let bytes = if src.starts_with("data:image/") {
            let (head, body) = src.split_once(',')?;
            if !head.ends_with(";base64") || body.len() > MAX_ENCODED * 4 / 3 + 4 { return None; }
            base64::engine::general_purpose::STANDARD.decode(body).ok()?
        } else {
            let url = reqwest::Url::parse(&src).ok()?;
            if url.scheme() != "https" { return None; }
            let mut response = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10))
                .build().ok()?.get(url).send().await.ok()?.error_for_status().ok()?;
            if response.content_length().is_some_and(|n| n > MAX_ENCODED as u64) { return None; }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.ok()? {
                if bytes.len() + chunk.len() > MAX_ENCODED { return None; }
                bytes.extend_from_slice(&chunk);
            }
            bytes
        };
        let pixels = tokio::task::spawn_blocking(move || decode(&bytes)).await.ok()??;
        if let Ok(mut cache) = CACHE.lock() {
            let size = |p: &ImagePixels| p.width() as usize * p.height() as usize * 4;
            let px_size = size(&pixels);
            if px_size <= CACHE_BYTES {
                while cache.iter().map(|(_, p)| size(p)).sum::<usize>() + px_size > CACHE_BYTES {
                    if cache.pop_front().is_none() {
                        break;
                    }
                }
                cache.push_back((key, pixels.clone()));
            }
        }
        Some(pixels)
    }
}

/// Uses the derived/cached source selected by the wallet, never custody metadata.
#[component]
pub fn ArtworkImage(
    src: String,
    #[props(default)] alt: String,
    #[props(default)] class: Option<String>,
    #[props(default)] width: Option<u32>,
    #[props(default)] height: Option<u32>,
) -> Element {
    #[cfg(feature = "aeon")]
    {
        let cached = loader::get_cached(&src);
        let result = use_resource(use_reactive((&src,), |(src,)| async move {
            if let Some(pixels) = loader::get_cached(&src) {
                return (src, Some(pixels));
            }
            let pixels = loader::runtime().spawn(loader::load(src.clone())).await.ok().flatten();
            (src, pixels)
        }));
        // A recycled card must never paint the previous source while a new one loads.
        let resolved = result.read();
        let current = resolved.as_ref().filter(|(source, _)| source == &src);
        let pixels = cached.or_else(|| current.and_then(|(_, pixels)| pixels.clone()));
        let state = if pixels.is_some() { "ready" } else if current.is_some() { "unavailable" } else { "loading" };
        return rsx! {
            img {
                class,
                alt,
                width: width.map(|n| n.to_string()),
                height: height.map(|n| n.to_string()),
                "data-aeon-state": state,
                "aeon-image": pixels.map(|p| aeon_native::ImageAttr::new(p).into_attr_value()),
            }
        };
    }
    #[cfg(not(feature = "aeon"))]
    rsx! { img { src, alt, class, width: width.map(|n| n.to_string()), height: height.map(|n| n.to_string()) } }
}

/// Deferred-image wrapper for Aeon that preserves TS DOM parity while loading
/// and swaps in decoded pixels when ready.
#[component]
pub fn DeferredArtworkImage(
    src: String,
    #[props(default)] alt: String,
    #[props(default)] class: Option<String>,
    #[props(default)] width: Option<u32>,
    #[props(default)] height: Option<u32>,
    #[props(default)] ready: bool,
    #[props(default)] skeleton_class: Option<String>,
) -> Element {
    #[cfg(feature = "aeon")]
    {
        let result = use_resource(use_reactive((&src,), |(src,)| async move {
            let pixels = loader::runtime().spawn(loader::load(src.clone())).await.ok().flatten();
            (src, pixels)
        }));
        let resolved = result.read();
        let current = resolved.as_ref().filter(|(source, _)| source == &src);
        let pixels = current.and_then(|(_, pixels)| pixels.clone());
        let is_ready = ready || pixels.is_some();
        let state = if is_ready { "ready" } else if current.is_some() { "error" } else { "loading" };
        return rsx! {
            span {
                class: "deferred-image",
                "data-aeon-state": state,
                if !is_ready {
                    crate::ui::primitives::Skeleton { class: skeleton_class.unwrap_or_default() }
                }
                img {
                    class,
                    alt,
                    width: width.map(|n| n.to_string()),
                    height: height.map(|n| n.to_string()),
                    hidden: !is_ready,
                    "aeon-image": pixels.map(|p| aeon_native::ImageAttr::new(p).into_attr_value()),
                }
            }
        };
    }
    #[cfg(not(feature = "aeon"))]
    {
        let _ = (src, alt, class, width, height, ready, skeleton_class);
        rsx! {}
    }
}

#[cfg(all(test, feature = "aeon"))]
mod tests {
    use super::loader;
    use base64::Engine;
    fn derived_art_fixture() -> dioxus::prelude::Element {
        use dioxus::prelude::*;
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12"><rect width="24" height="12" fill="red"/></svg>"##;
        let src = format!("data:image/svg+xml;base64,{}", base64::engine::general_purpose::STANDARD.encode(svg));
        rsx! {
            div {
                super::ArtworkImage { src: src.clone(), width: 48, height: 48 }
                crate::ui::collectables_extra::FungibleTokenFace {
                    token_id: "derived-bnt-deploy", sym: "BNT", icon_url: src, size: 48,
                }
            }
        }
    }

    #[test]
    fn derived_1sat_and_bnt_art_reach_native_paint() {
        let mut session = aeon_native::AeonNativeSession::new(derived_art_fixture, 320.0, 240.0);
        for _ in 0..200 {
            session.sync();
            if session.painted_images().len() == 2 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("derived 1Sat and BNT artwork did not reach native paint");
    }

    #[test]
    fn artwork_decodes_actual_pixels_and_rejects_bad_bytes() {
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 3, image::Rgba([255, 0, 0, 255])))
            .write_to(&mut encoded, image::ImageFormat::Png).unwrap();
        let uri = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(encoded.into_inner()));
        let p = loader::runtime().block_on(loader::load(uri)).unwrap();
        assert_eq!((p.width(), p.height()), (2, 3));
        let mut big = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(1024, 512, image::Rgba([0, 255, 0, 255])))
            .write_to(&mut big, image::ImageFormat::Png).unwrap();
        let resized = loader::decode(&big.into_inner()).unwrap();
        assert_eq!((resized.width(), resized.height()), (512, 256));
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12"><rect width="24" height="12" fill="red"/></svg>"##;
        let vector = loader::decode(svg).unwrap();
        assert_eq!((vector.width(), vector.height()), (24, 12));
        assert!(loader::decode(b"not an image").is_none());
        assert!(loader::runtime().block_on(loader::load("file:///etc/passwd".into())).is_none());
    }
}
