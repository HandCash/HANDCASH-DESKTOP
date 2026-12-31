// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Display-only media bridge: Aeon consumes pixels, never fetches img src itself.
use dioxus::prelude::*;
use std::sync::Arc;

#[cfg(feature = "aeon")]
mod loader {
    use aeon_native::ImagePixels;
    use base64::Engine;
    use std::{
        collections::HashMap,
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc, Mutex, OnceLock,
        },
    };
    const MAX_ENCODED: usize = 2 * 1024 * 1024;
    const INLINE_AVATAR_SYNC_MAX_BYTES: usize = 128 * 1024;
    const CACHE_BYTES: usize = 64 * 1024 * 1024;
    const MAX_PREWARMED_BYTES: usize = 16 * 1024 * 1024;
    /// Full SHA-256 content digest + max_dim (`HC-S48-02`).
    type CacheKey = ([u8; 32], u32);
    #[derive(Clone)]
    pub struct DecodedArtwork {
        pub pixels: ImagePixels,
        pub has_transparency: bool,
    }

    pub fn rgba_has_transparency(rgba: &[u8]) -> bool {
        rgba.chunks_exact(4).any(|px| px[3] < 255)
    }

    struct CacheState {
        entries: HashMap<CacheKey, (u64, usize, DecodedArtwork)>,
        total_bytes: usize,
    }
    struct PrewarmedState {
        entries: HashMap<[u8; 32], (u64, Vec<u8>)>,
        total_bytes: usize,
    }
    static CACHE: OnceLock<Mutex<CacheState>> = OnceLock::new();
    static PREWARMED_BYTES: OnceLock<Mutex<PrewarmedState>> = OnceLock::new();
    static TICK: AtomicU64 = AtomicU64::new(1);

    fn prewarmed_store() -> &'static Mutex<PrewarmedState> {
        PREWARMED_BYTES.get_or_init(|| {
            Mutex::new(PrewarmedState {
                entries: HashMap::new(),
                total_bytes: 0,
            })
        })
    }

    fn insert_decoded_lru(state: &mut CacheState, key: CacheKey, decoded: DecodedArtwork) {
        let px_size = decoded.pixels.width() as usize * decoded.pixels.height() as usize * 4;
        if px_size > CACHE_BYTES {
            return;
        }
        if let Some((_, old_size, _)) = state.entries.remove(&key) {
            state.total_bytes = state.total_bytes.saturating_sub(old_size);
        }
        while state.total_bytes + px_size > CACHE_BYTES {
            let Some(oldest_key) = state
                .entries
                .iter()
                .min_by_key(|(_, (tick, _, _))| *tick)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some((_, evicted_size, _)) = state.entries.remove(&oldest_key) {
                state.total_bytes = state.total_bytes.saturating_sub(evicted_size);
            }
        }
        let tick = TICK.fetch_add(1, Ordering::Relaxed);
        state.entries.insert(key, (tick, px_size, decoded));
        state.total_bytes += px_size;
    }

    fn cache() -> &'static Mutex<CacheState> {
        CACHE.get_or_init(|| {
            Mutex::new(CacheState {
                entries: HashMap::new(),
                total_bytes: 0,
            })
        })
    }

    fn http_client() -> &'static reqwest::Client {
        static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
        CLIENT.get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(4))
                .timeout(std::time::Duration::from_secs(8))
                .build()
                .expect("artwork http client")
        })
    }

    fn favicon_http_client() -> &'static reqwest::Client {
        static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
        CLIENT.get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(2))
                .timeout(std::time::Duration::from_secs(4))
                .build()
                .expect("favicon http client")
        })
    }

    const MAX_FAILED_CACHE_ENTRIES: usize = 1024;
    const FAILED_TTL: std::time::Duration = std::time::Duration::from_secs(300);

    static FAILED_CACHE: OnceLock<Mutex<HashMap<CacheKey, std::time::Instant>>> = OnceLock::new();
    static INFLIGHT: OnceLock<
        Mutex<HashMap<CacheKey, tokio::sync::broadcast::Sender<Option<DecodedArtwork>>>>,
    > = OnceLock::new();

    fn failed_cache() -> &'static Mutex<HashMap<CacheKey, std::time::Instant>> {
        FAILED_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn inflight_map() -> &'static Mutex<HashMap<CacheKey, tokio::sync::broadcast::Sender<Option<DecodedArtwork>>>> {
        INFLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn is_recently_failed(key: &CacheKey) -> bool {
        let Ok(mut map) = failed_cache().lock() else {
            return false;
        };
        let Some(&failed_at) = map.get(key) else {
            return false;
        };
        if failed_at.elapsed() < FAILED_TTL {
            return true;
        }
        map.remove(key);
        false
    }

    fn record_failed(key: CacheKey) {
        let Ok(mut map) = failed_cache().lock() else {
            return;
        };
        if !map.contains_key(&key) && map.len() >= MAX_FAILED_CACHE_ENTRIES {
            map.retain(|_, ts| ts.elapsed() < FAILED_TTL);
            if map.len() >= MAX_FAILED_CACHE_ENTRIES {
                if let Some(evict) = map.iter().min_by_key(|(_, ts)| **ts).map(|(k, _)| *k) {
                    map.remove(&evict);
                }
            }
        }
        map.insert(key, std::time::Instant::now());
    }

    /// Cryptographic SHA-256 cache key over the full URI/data string (`HC-S48-02`).
    pub fn cache_key(src: &str, max_dim: u32) -> CacheKey {
        (handcash_primitives::encoding::sha256(src.as_bytes()), max_dim)
    }

    pub fn target_max_dim(width: Option<u32>, height: Option<u32>) -> u32 {
        match width.max(height) {
            Some(d) => (d.saturating_mul(2)).clamp(64, 512),
            None => 256,
        }
    }

    pub fn runtime() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .expect("artwork runtime")
        })
    }

    #[cfg(test)]
    pub fn decode(bytes: &[u8]) -> Option<ImagePixels> {
        decode_capped_meta(bytes, 512).map(|d| d.pixels)
    }

    pub fn decode_capped_meta(bytes: &[u8], max_dim: u32) -> Option<DecodedArtwork> {
        if bytes.len() > MAX_ENCODED {
            return None;
        }
        let max_dim = max_dim.clamp(64, 512);
        if std::str::from_utf8(bytes).is_ok_and(|text| text.contains("<svg")) {
            // Inscription SVG is untrusted: no filesystem/network image references.
            let mut options = resvg::usvg::Options::default();
            options.image_href_resolver.resolve_string = Box::new(|_, _| None);
            options.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
            let tree = resvg::usvg::Tree::from_data(bytes, &options).ok()?;
            let size = tree.size();
            let scale = (max_dim as f32 / size.width().max(size.height())).min(1.0);
            let width = (size.width() * scale).ceil().max(1.0) as u32;
            let height = (size.height() * scale).ceil().max(1.0) as u32;
            let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::from_scale(scale, scale),
                &mut pixmap.as_mut(),
            );
            // tiny-skia stores premultiplied RGBA; ImagePixels requires straight RGBA.
            let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
            for pixel in pixmap.pixels() {
                let p = pixel.demultiply();
                rgba.extend_from_slice(&[p.red(), p.green(), p.blue(), p.alpha()]);
            }
            if !rgba.chunks_exact(4).any(|px| px[3] > 0) {
                return None;
            }
            let has_transparency = rgba_has_transparency(&rgba);
            let pixels = ImagePixels::rgba8(width, height, rgba).ok()?;
            return Some(DecodedArtwork { pixels, has_transparency });
        }
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(2048);
        limits.max_image_height = Some(2048);
        limits.max_alloc = Some(32 * 1024 * 1024);
        reader.limits(limits);
        let mut img = reader.decode().ok()?;
        if img.width() > max_dim || img.height() > max_dim {
            img = img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle);
        }
        let rgba = img.into_rgba8();
        let (w, h) = (rgba.width(), rgba.height());
        let raw = rgba.into_raw();
        if !raw.chunks_exact(4).any(|px| px[3] > 0) {
            return None;
        }
        let has_transparency = rgba_has_transparency(&raw);
        let pixels = ImagePixels::rgba8(w, h, raw).ok()?;
        Some(DecodedArtwork { pixels, has_transparency })
    }

    pub fn get_cached(src: &str, max_dim: u32) -> Option<ImagePixels> {
        get_cached_meta(src, max_dim).map(|d| d.pixels)
    }

    pub fn get_cached_meta(src: &str, max_dim: u32) -> Option<DecodedArtwork> {
        let max_dim = max_dim.clamp(64, 512);
        let key = cache_key(src, max_dim);
        if let Ok(mut state) = cache().lock() {
            if let Some(entry) = state.entries.get_mut(&key) {
                entry.0 = TICK.fetch_add(1, Ordering::Relaxed);
                return Some(entry.2.clone());
            }
        }
        // If the URI was prewarmed (e.g. demo/bundled artwork), decode synchronously
        // at the exact requested max_dim so headless captures never miss the cache.
        let prewarmed = PREWARMED_BYTES
            .get()
            .and_then(|m| m.lock().ok())
            .and_then(|mut m| {
                let entry = m.entries.get_mut(&key.0)?;
                entry.0 = TICK.fetch_add(1, Ordering::Relaxed);
                Some(entry.1.clone())
            })?;
        let decoded = decode_capped_meta(&prewarmed, max_dim)?;
        if let Ok(mut state) = cache().lock() {
            insert_decoded_lru(&mut state, key, decoded.clone());
        }
        Some(decoded)
    }

    /// Check the decoded LRU/prewarm cache first; for small inline `data:image/*;base64,...`
    /// avatars (like cached local PFPs <= 64 KB), decode immediately without waiting on an
    /// async worker or network fetch, and cache the result for subsequent frames.
    pub fn get_cached_or_inline_data_meta(src: &str, max_dim: u32) -> Option<DecodedArtwork> {
        let max_dim = max_dim.clamp(64, 512);
        if let Some(decoded) = get_cached_meta(src, max_dim) {
            return Some(decoded);
        }
        if !src.starts_with("data:image/") || src.len() > INLINE_AVATAR_SYNC_MAX_BYTES {
            return None;
        }
        let (head, body) = src.split_once(',')?;
        if !head.ends_with(";base64") {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
        let decoded = decode_capped_meta(&bytes, max_dim)?;
        let key = cache_key(src, max_dim);
        if let Ok(mut state) = cache().lock() {
            insert_decoded_lru(&mut state, key, decoded.clone());
        }
        Some(decoded)
    }

    pub fn prewarm_bytes(src: &str, bytes: &[u8], max_dims: &[u32]) {
        let base_key = cache_key(src, 0);
        if bytes.len() <= MAX_ENCODED && bytes.len() <= MAX_PREWARMED_BYTES {
            if let Ok(mut store) = prewarmed_store().lock() {
                if let Some(entry) = store.entries.get_mut(&base_key.0) {
                    entry.0 = TICK.fetch_add(1, Ordering::Relaxed);
                } else {
                    let add_len = bytes.len();
                    while store.total_bytes + add_len > MAX_PREWARMED_BYTES {
                        let Some(oldest_key) = store
                            .entries
                            .iter()
                            .min_by_key(|(_, (tick, _))| *tick)
                            .map(|(k, _)| *k)
                        else {
                            break;
                        };
                        if let Some((_, evicted)) = store.entries.remove(&oldest_key) {
                            store.total_bytes = store.total_bytes.saturating_sub(evicted.len());
                        }
                    }
                    let tick = TICK.fetch_add(1, Ordering::Relaxed);
                    store.entries.insert(base_key.0, (tick, bytes.to_vec()));
                    store.total_bytes += add_len;
                }
            }
        }
        for &raw_dim in max_dims {
            let max_dim = raw_dim.clamp(64, 512);
            if get_cached_meta(src, max_dim).is_some() {
                continue;
            }
            let Some(decoded) = decode_capped_meta(bytes, max_dim) else {
                continue;
            };
            let key = cache_key(src, max_dim);
            if let Ok(mut state) = cache().lock() {
                insert_decoded_lru(&mut state, key, decoded);
            }
        }
    }

    #[allow(dead_code)]
    pub async fn load(src: String) -> Option<ImagePixels> {
        load_capped(src, 512).await
    }

    pub async fn load_capped(src: String, max_dim: u32) -> Option<ImagePixels> {
        load_capped_shared(Arc::<str>::from(src), max_dim).await
    }

    pub async fn load_capped_meta(src: String, max_dim: u32) -> Option<DecodedArtwork> {
        load_capped_shared_meta(Arc::<str>::from(src), max_dim).await
    }

    pub async fn load_capped_shared(src: Arc<str>, max_dim: u32) -> Option<ImagePixels> {
        load_capped_shared_meta(src, max_dim).await.map(|d| d.pixels)
    }

    fn is_allowed_artwork_url(url: &reqwest::Url) -> bool {
        match url.scheme() {
            "https" => true,
            "http" => matches!(
                url.host_str(),
                Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
            ),
            _ => false,
        }
    }

    async fn fetch_and_decode(url: reqwest::Url, max_dim: u32) -> Option<DecodedArtwork> {
        if !is_allowed_artwork_url(&url) {
            return None;
        }
        let mut response = http_client()
            .get(url)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        if response.content_length().is_some_and(|n| n > MAX_ENCODED as u64) {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > MAX_ENCODED {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        tokio::task::spawn_blocking(move || decode_capped_meta(&bytes, max_dim))
            .await
            .ok()?
    }

    fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
        let lower = tag.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let mut idx = 0;
        while let Some(found) = lower[idx..].find(name) {
            let start = idx + found;
            let before_ok = start == 0 || bytes[start - 1].is_ascii_whitespace();
            let after = start + name.len();
            idx = after;
            if !before_ok {
                continue;
            }
            let rest = &tag[after..];
            let trimmed = rest.trim_start();
            let Some(after_eq) = trimmed.strip_prefix('=') else {
                continue;
            };
            let val = after_eq.trim_start();
            if let Some(q) = val.strip_prefix('"') {
                return q.split_once('"').map(|(v, _)| v);
            }
            if let Some(q) = val.strip_prefix('\'') {
                return q.split_once('\'').map(|(v, _)| v);
            }
            let end = val
                .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
                .unwrap_or(val.len());
            return Some(&val[..end]);
        }
        None
    }

    fn extract_html_icon_urls(html: &str, base: &reqwest::Url) -> Vec<reqwest::Url> {
        let mut urls = Vec::new();
        let lower = html.to_ascii_lowercase();
        let mut pos = 0;
        while let Some(rel_idx) = lower[pos..].find("<link") {
            let start = pos + rel_idx;
            let Some(end_rel) = lower[start..].find('>') else {
                break;
            };
            let end = start + end_rel + 1;
            let tag = &html[start..end];
            let tag_lower = &lower[start..end];
            pos = end;
            let has_icon_rel = extract_attr(tag_lower, "rel")
                .is_some_and(|r| r.split_whitespace().any(|tok| tok == "icon" || tok == "apple-touch-icon"));
            if !has_icon_rel {
                continue;
            }
            if let Some(href) = extract_attr(tag, "href") {
                let href = href.trim();
                if href.is_empty() || href.starts_with("data:") {
                    continue;
                }
                if let Ok(resolved) = base.join(href) {
                    if is_allowed_artwork_url(&resolved) && !urls.contains(&resolved) {
                        urls.push(resolved);
                        if urls.len() >= 4 {
                            break;
                        }
                    }
                }
            }
        }
        urls
    }

    async fn fetch_favicon_fallback(favicon_url: &reqwest::Url, max_dim: u32) -> Option<DecodedArtwork> {
        const MAX_HTML: usize = 256 * 1024;
        let mut base = favicon_url.clone();
        base.set_path("/");
        base.set_query(None);
        base.set_fragment(None);
        let mut candidates: Vec<reqwest::Url> = Vec::new();
        if let Ok(resp) = favicon_http_client().get(base.clone()).send().await {
            if let Ok(mut resp) = resp.error_for_status() {
                let final_url = resp.url().clone();
                let mut html_bytes = Vec::new();
                while let Ok(Some(chunk)) = resp.chunk().await {
                    let take = (MAX_HTML.saturating_sub(html_bytes.len())).min(chunk.len());
                    html_bytes.extend_from_slice(&chunk[..take]);
                    if html_bytes.len() >= MAX_HTML {
                        break;
                    }
                }
                if let Ok(html) = std::str::from_utf8(&html_bytes) {
                    candidates.extend(extract_html_icon_urls(html, &final_url));
                }
            }
        }
        for path in ["/favicon.svg", "/favicon.png", "/apple-touch-icon.png"] {
            if let Ok(u) = base.join(path) {
                if !candidates.contains(&u) {
                    candidates.push(u);
                }
            }
        }
        for candidate in candidates.into_iter().take(2) {
            if candidate == *favicon_url {
                continue;
            }
            if let Some(decoded) = fetch_and_decode(candidate, max_dim).await {
                return Some(decoded);
            }
        }
        None
    }

    pub async fn load_capped_shared_meta(src: Arc<str>, max_dim: u32) -> Option<DecodedArtwork> {
        let max_dim = max_dim.clamp(64, 512);
        if let Some(decoded) = get_cached_meta(&src, max_dim) {
            return Some(decoded);
        }
        let key = cache_key(&src, max_dim);
        if is_recently_failed(&key) {
            return None;
        }
        // Singleflight deduplication: share one decode/fetch across duplicate cards/facepiles.
        let mut rx_opt = None;
        let tx_owner = {
            let mut map = inflight_map().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&key) {
                rx_opt = Some(existing.subscribe());
                None
            } else {
                let (tx, _) = tokio::sync::broadcast::channel(1);
                map.insert(key, tx.clone());
                Some(tx)
            }
        };
        if let Some(mut rx) = rx_opt {
            return rx.recv().await.ok().flatten();
        }
        struct InflightGuard(CacheKey);
        impl Drop for InflightGuard {
            fn drop(&mut self) {
                if let Ok(mut map) = inflight_map().lock() {
                    map.remove(&self.0);
                }
            }
        }
        let _inflight_guard = InflightGuard(key);

        let is_data_uri = src.starts_with("data:image/");
        // Separate local in-memory base64 decoding from slow network fetches so hanging
        // remote icons/favicons can never stall local collectable artwork.
        static LOCAL_DECODE_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
        static NET_FETCH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(6);
        let _slot = if is_data_uri {
            LOCAL_DECODE_SLOTS.acquire().await.ok()?
        } else {
            NET_FETCH_SLOTS.acquire().await.ok()?
        };
        if let Some(decoded) = get_cached_meta(&src, max_dim) {
            if let Some(tx) = tx_owner {
                let _ = tx.send(Some(decoded.clone()));
            }
            return Some(decoded);
        }
        let decoded_opt = if is_data_uri {
            let src_bg = Arc::clone(&src);
            tokio::task::spawn_blocking(move || {
                let (head, body) = src_bg.split_once(',')?;
                if !head.ends_with(";base64") || body.len() > MAX_ENCODED * 4 / 3 + 4 {
                    return None;
                }
                let bytes = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
                decode_capped_meta(&bytes, max_dim)
            })
            .await
            .ok()
            .flatten()
        } else if let Ok(url) = reqwest::Url::parse(&src) {
            if !is_allowed_artwork_url(&url) {
                None
            } else {
                match fetch_and_decode(url.clone(), max_dim).await {
                    Some(decoded) => Some(decoded),
                    None if url.path() == "/favicon.ico" => fetch_favicon_fallback(&url, max_dim).await,
                    None => None,
                }
            }
        } else {
            None
        };
        if let Some(ref decoded) = decoded_opt {
            if let Ok(mut state) = cache().lock() {
                insert_decoded_lru(&mut state, key, decoded.clone());
            }
            if let Ok(mut failed) = failed_cache().lock() {
                failed.remove(&key);
            }
        } else {
            record_failed(key);
        }
        if let Some(tx) = tx_owner {
            let _ = tx.send(decoded_opt.clone());
        }
        decoded_opt
    }
}

/// Synchronously pre-decode a bundled image into the Aeon artwork LRU cache
/// so headless captures paint decoded pixels on the first frame.
#[cfg(feature = "aeon")]
pub fn prewarm_png_bytes(src: &str, bytes: &[u8], max_dims: &[u32]) {
    loader::prewarm_bytes(src, bytes, max_dims);
}

/// Arc-shared artwork URI so Dioxus prop diffing is O(1) pointer equality and
/// large base64 data URIs are never cloned on the UI thread.
#[derive(Clone, Debug)]
pub struct SharedArtworkSrc(pub Arc<str>);

impl SharedArtworkSrc {
    pub fn new(src: impl Into<Arc<str>>) -> Self {
        Self(src.into())
    }
}

impl PartialEq for SharedArtworkSrc {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

/// Zero-clone variant of `ArtworkImage` for large inventory lists and facepiles.
#[component]
pub fn SharedArtworkImage(
    src: SharedArtworkSrc,
    #[props(default)] alt: String,
    #[props(default)] class: Option<String>,
    #[props(default)] width: Option<u32>,
    #[props(default)] height: Option<u32>,
) -> Element {
    #[cfg(feature = "aeon")]
    {
        let max_dim = loader::target_max_dim(width, height);
        let key = loader::cache_key(&src.0, max_dim);
        let cached = loader::get_cached(&src.0, max_dim);
        let src_for_load = if cached.is_some() { None } else { Some(Arc::clone(&src.0)) };
        let result = use_resource(use_reactive((&key,), move |(key,)| {
            let src_opt = src_for_load.clone();
            async move {
                let Some(src) = src_opt else {
                    return (key, None);
                };
                if let Some(pixels) = loader::get_cached(&src, key.1) {
                    return (key, Some(pixels));
                }
                let pixels = loader::runtime()
                    .spawn(loader::load_capped_shared(src, key.1))
                    .await
                    .ok()
                    .flatten();
                (key, pixels)
            }
        }));
        let resolved = result.read();
        let current = resolved.as_ref().filter(|(k, _)| *k == key);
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
    rsx! { img { src: src.0.as_ref(), alt, class, width: width.map(|n| n.to_string()), height: height.map(|n| n.to_string()) } }
}

/// Load state for a profile, peer, or app avatar on the Aeon renderer.
#[cfg(feature = "aeon")]
pub enum AvatarLoadState {
    Loading,
    Ready {
        image: dioxus::dioxus_core::AttributeValue,
        has_transparency: bool,
    },
    Fallback,
}

/// Decode/cache a profile, peer, or app avatar into `aeon-image` pixels on the Aeon renderer,
/// preserving the distinction between loading, ready (with transparency detection), and failed/empty fallback.
#[cfg(feature = "aeon")]
pub fn use_avatar_load_state(src: Option<String>, max_dim: u32) -> AvatarLoadState {
    let max_dim = max_dim.clamp(64, 512);
    let key = src.as_deref().map(|s| loader::cache_key(s, max_dim));
    let cached = src
        .as_deref()
        .and_then(|s| loader::get_cached_or_inline_data_meta(s, max_dim));
    let src_for_load = if cached.is_some() { None } else { src };
    let result = use_resource(use_reactive((&key,), move |(key,)| {
        let src_opt = src_for_load.clone();
        async move {
            let (Some(k), Some(s)) = (key, src_opt) else {
                return (key, None);
            };
            if let Some(decoded) = loader::get_cached_meta(&s, k.1) {
                return (Some(k), Some(decoded));
            }
            let decoded = loader::runtime()
                .spawn(loader::load_capped_meta(s, k.1))
                .await
                .ok()
                .flatten();
            (Some(k), decoded)
        }
    }));
    if key.is_none() {
        return AvatarLoadState::Fallback;
    }
    let resolved = result.read();
    let current = resolved.as_ref().filter(|(k, _)| *k == key);
    let decoded = cached.or_else(|| current.and_then(|(_, d)| d.clone()));
    if let Some(d) = decoded {
        AvatarLoadState::Ready {
            image: aeon_native::ImageAttr::new(d.pixels).into_attr_value(),
            has_transparency: d.has_transparency,
        }
    } else if current.is_some() {
        AvatarLoadState::Fallback
    } else {
        AvatarLoadState::Loading
    }
}

/// Decode/cache a profile or peer avatar into `aeon-image` pixels on the Aeon renderer.
/// Returns `Some(ImageAttr)` once decoded (synchronously from LRU cache on subsequent frames),
/// or `None` while loading / unavailable so callers can show an identicon or initial fallback.
#[cfg(feature = "aeon")]
pub fn use_avatar_pixels(
    src: Option<String>,
    max_dim: u32,
) -> Option<dioxus::dioxus_core::AttributeValue> {
    match use_avatar_load_state(src, max_dim) {
        AvatarLoadState::Ready { image, .. } => Some(image),
        AvatarLoadState::Loading | AvatarLoadState::Fallback => None,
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
        let max_dim = loader::target_max_dim(width, height);
        let key = loader::cache_key(&src, max_dim);
        let cached = loader::get_cached(&src, max_dim);
        let src_for_load = if cached.is_some() { None } else { Some(src.clone()) };
        let result = use_resource(use_reactive((&key,), move |(key,)| {
            let src_opt = src_for_load.clone();
            async move {
                let Some(src) = src_opt else {
                    return (key, None);
                };
                if let Some(pixels) = loader::get_cached(&src, key.1) {
                    return (key, Some(pixels));
                }
                let pixels = loader::runtime()
                    .spawn(loader::load_capped(src, key.1))
                    .await
                    .ok()
                    .flatten();
                (key, pixels)
            }
        }));
        // A recycled card must never paint the previous source while a new one loads.
        let resolved = result.read();
        let current = resolved.as_ref().filter(|(k, _)| *k == key);
        let pixels = cached.or_else(|| current.and_then(|(_, pixels)| pixels.clone()));
        let state = if pixels.is_some() { "ready" } else if current.is_some() { "unavailable" } else { "loading" };
        if let Some(p) = pixels {
            return rsx! {
                img {
                    class,
                    alt,
                    width: width.map(|n| n.to_string()),
                    height: height.map(|n| n.to_string()),
                    "data-aeon-state": state,
                    "aeon-image": aeon_native::ImageAttr::new(p).into_attr_value(),
                }
            };
        }
        return rsx! {
            span {
                class: "collectable-media-fallback",
                "data-aeon-state": state,
                "aria-hidden": "true",
                crate::icons::CollectablesIcon { size: 22 }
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
        let max_dim = loader::target_max_dim(width, height);
        let key = loader::cache_key(&src, max_dim);
        let cached = loader::get_cached(&src, max_dim);
        let src_for_load = if cached.is_some() { None } else { Some(src.clone()) };
        let result = use_resource(use_reactive((&key,), move |(key,)| {
            let src_opt = src_for_load.clone();
            async move {
                let Some(src) = src_opt else {
                    return (key, None);
                };
                if let Some(pixels) = loader::get_cached(&src, key.1) {
                    return (key, Some(pixels));
                }
                let pixels = loader::runtime()
                    .spawn(loader::load_capped(src, key.1))
                    .await
                    .ok()
                    .flatten();
                (key, pixels)
            }
        }));
        let resolved = result.read();
        let current = resolved.as_ref().filter(|(k, _)| *k == key);
        let pixels = cached.or_else(|| current.and_then(|(_, pixels)| pixels.clone()));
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
        let _ = (ready, skeleton_class);
        rsx! {
            span {
                class: "deferred-image",
                "data-aeon-state": "ready",
                img {
                    src,
                    alt,
                    class,
                    width: width.map(|n| n.to_string()),
                    height: height.map(|n| n.to_string()),
                }
            }
        }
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

        // Transparency detection distinguishes opaque vs transparent icons.
        let mut opaque_buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255])))
            .write_to(&mut opaque_buf, image::ImageFormat::Png).unwrap();
        let opaque = loader::decode_capped_meta(&opaque_buf.into_inner(), 64).unwrap();
        assert!(!opaque.has_transparency, "opaque PNG must report has_transparency = false");

        let mut trans_img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
        trans_img.put_pixel(0, 0, image::Rgba([10, 20, 30, 0]));
        let mut trans_buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(trans_img)
            .write_to(&mut trans_buf, image::ImageFormat::Png).unwrap();
        let trans = loader::decode_capped_meta(&trans_buf.into_inner(), 64).unwrap();
        assert!(trans.has_transparency, "transparent PNG must report has_transparency = true");

        let trans_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><circle cx="8" cy="8" r="6" fill="white"/></svg>"##;
        let svg_decoded = loader::decode_capped_meta(trans_svg, 64).unwrap();
        assert!(svg_decoded.has_transparency, "SVG with transparent corners must report has_transparency = true");

        let mut ico_buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(16, 16, image::Rgba([40, 120, 240, 255])))
            .write_to(&mut ico_buf, image::ImageFormat::Ico)
            .unwrap();
        let ico_decoded = loader::decode_capped_meta(&ico_buf.into_inner(), 64).unwrap();
        assert_eq!((ico_decoded.pixels.width(), ico_decoded.pixels.height()), (16, 16));
    }

    #[test]
    fn favicon_loader_decodes_ico_and_html_link_icon_fallback() {
        let mut ico_buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 200, 80, 255])))
            .write_to(&mut ico_buf, image::ImageFormat::Ico)
            .unwrap();
        let ico_bytes = ico_buf.into_inner();

        let mut png_buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(24, 24, image::Rgba([200, 60, 180, 255])))
            .write_to(&mut png_buf, image::ImageFormat::Png)
            .unwrap();
        let png_bytes = png_buf.into_inner();

        let ico_server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let ico_addr = ico_server.server_addr().to_ip().unwrap();
        let ico_handle = std::thread::spawn(move || {
            if let Ok(req) = ico_server.recv() {
                let _ = req.respond(tiny_http::Response::from_data(ico_bytes));
            }
        });
        let ico_url = format!("http://{ico_addr}/favicon.ico");
        let loaded_ico = loader::runtime()
            .block_on(loader::load_capped_meta(ico_url, 96))
            .expect("ICO favicon must load and decode");
        assert_eq!((loaded_ico.pixels.width(), loaded_ico.pixels.height()), (16, 16));
        let _ = ico_handle.join();

        let html_server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let html_addr = html_server.server_addr().to_ip().unwrap();
        let html_handle = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok(req) = html_server.recv() else { break };
                match req.url() {
                    "/favicon.ico" => {
                        let _ = req.respond(tiny_http::Response::empty(404));
                    }
                    "/" => {
                        let body = "<!doctype html><html><head><link rel='icon' href='/brand.png'></head></html>";
                        let _ = req.respond(tiny_http::Response::from_string(body));
                    }
                    "/brand.png" => {
                        let _ = req.respond(tiny_http::Response::from_data(png_bytes.clone()));
                        break;
                    }
                    _ => {
                        let _ = req.respond(tiny_http::Response::empty(404));
                    }
                }
            }
        });
        let fallback_url = format!("http://{html_addr}/favicon.ico");
        let loaded_html_icon = loader::runtime()
            .block_on(loader::load_capped_meta(fallback_url, 96))
            .expect("HTML link icon fallback must load and decode");
        assert_eq!((loaded_html_icon.pixels.width(), loaded_html_icon.pixels.height()), (24, 24));
        let _ = html_handle.join();
    }

    #[test]
    fn shared_artwork_src_uses_arc_and_decodes_pixels() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="blue"/></svg>"##;
        let uri = format!(
            "data:image/svg+xml;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(svg)
        );
        let a = super::SharedArtworkSrc::new(uri.as_str());
        let b = a.clone();
        assert_eq!(a, b);
        assert!(std::sync::Arc::ptr_eq(&a.0, &b.0));
        let p = loader::runtime()
            .block_on(loader::load_capped_shared(std::sync::Arc::clone(&a.0), 64))
            .unwrap();
        assert_eq!((p.width(), p.height()), (16, 16));
    }

    #[test]
    fn w5_2_security_guards_regression() {
        // HC-S48-02: full SHA-256 cache key distinguishes strings with identical head/mid/tail 128B.
        let a = vec![b'A'; 600];
        let mut b = a.clone();
        b[150] = b'B';
        let ka = loader::cache_key(std::str::from_utf8(&a).unwrap(), 128);
        let kb = loader::cache_key(std::str::from_utf8(&b).unwrap(), 128);
        assert_ne!(ka, kb, "HC-S48-02: SHA-256 artwork cache key must detect interior byte diff");

        // HC-S44-03: token formatting bounds extreme decimals without panic or OOM.
        let tok = crate::ui::collectables_extra::format_token_amount_str("1", u8::MAX);
        assert!(tok.len() <= 32, "HC-S44-03: dec must be bounded, got len={}", tok.len());
        assert_eq!(crate::solana::format_units(1, u32::MAX), "0.000000000000000001");
        assert!(!crate::solana::format_units_short(1, u32::MAX).is_empty());

        // HC-S36-01: builtin chart apps pass real ECDSA verification, tampered payload fails.
        let apps = crate::state::load_builtin_chart_apps();
        assert_eq!(apps.len(), 5);
        assert!(apps.iter().all(|app| app.verified), "all 5 builtin charts must ECDSA-verify");
        let mut tampered = apps[0].raw_json.clone();
        tampered["name"] = serde_json::Value::String("Evil Chart".into());
        assert!(!crate::state::verify_chart_app_signature(&tampered, None));

        // HC-S29-04: stale FX rates are refused for fiat-denominated sends.
        let now = 1_750_000_000_000i64;
        let mut fx = crate::state::FxRates {
            per_bsv: std::collections::HashMap::from([("usd".into(), 50.0)]),
            usd_per_bsv: 50.0,
            fetched_at_ms: now - (crate::state::FX_SEND_MAX_AGE_MS + 1_000),
            coin_usd_prices: std::collections::HashMap::new(),
        };
        assert!(!fx.is_fresh_for_send(now));
        assert!(fx.fiat_to_coin_units_fresh(crate::machines::MarketCoin::Bsv, 10.0, crate::machines::FiatCode::Usd, now).is_err());
        fx.fetched_at_ms = now - 10_000;
        assert!(fx.is_fresh_for_send(now));
        assert!(fx.fiat_to_coin_units_fresh(crate::machines::MarketCoin::Bsv, 10.0, crate::machines::FiatCode::Usd, now).is_ok());

        // HC-S02-01: BRC-140 verified recovery rejects mismatched expected_identity_key.
        let root_hex = "11".repeat(32);
        let set = handcash_primitives::brc140::create_brc140_shares(&root_hex, 2, 3).unwrap();
        let rec = handcash_primitives::brc140::recover_root_key_from_brc140_shares(&set.shares[..2]).unwrap();
        assert!(handcash_primitives::brc140::recover_root_key_from_brc140_shares_verified(
            &set.shares[..2],
            Some(&rec.identity_key),
        ).is_ok());
        let mismatch = handcash_primitives::brc140::recover_root_key_from_brc140_shares_verified(
            &set.shares[..2],
            Some(&format!("02{}", "ff".repeat(32))),
        );
        assert_eq!(
            mismatch.unwrap_err().reason,
            handcash_primitives::brc140::Brc140RecoveryFailure::IdentityMismatch
        );
    }

    #[test]
    fn inline_data_avatar_renders_preemptively_without_prewarm() {
        // 1x1 PNG data URL (never prewarmed, never fetched from network).
        let data_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        // First lookup decodes inline immediately and populates LRU cache.
        let first = loader::get_cached_or_inline_data_meta(data_url, 96)
            .expect("cached data URL avatar must decode synchronously on first render");
        assert_eq!((first.pixels.width(), first.pixels.height()), (1, 1));
        // Subsequent lookup hits the LRU cache directly.
        assert!(loader::get_cached_meta(data_url, 96).is_some());
        // Remote HTTPS URLs must never block the UI thread synchronously.
        assert!(loader::get_cached_or_inline_data_meta("https://example.com/pfp.png", 96).is_none());
    }
}
