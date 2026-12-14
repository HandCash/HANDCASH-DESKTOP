// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Embedded Servo browser host bridging `aeon-servo` into `handcash-app` Dioxus UI
//! and `aeon-native`'s `GpuRenderHook`.

use aeon_servo::{
    create_servo_host, NavigationPolicy, ServoController, ServoGpuHook, WebViewConfig,
    WebViewEvent, WebViewKeyEvent, WebViewModifiers, WebViewPointerButton, WebViewState,
};
use base64::Engine;
use std::sync::Arc;
use tokio::sync::watch;

/// Shared handle provided as Dioxus root context for `AppBrowserPanel` and `Dashboard`.
#[derive(Clone)]
pub struct ServoBrowserHost {
    controller: ServoController,
    rev_tx: Arc<watch::Sender<u64>>,
}

impl ServoBrowserHost {
    /// Create a paired [`ServoBrowserHost`] (for Dioxus UI) and [`ServoGpuHook`] (for `aeon-native`).
    pub fn create() -> (Self, ServoGpuHook) {
        let (controller, hook) = create_servo_host();
        let (rev_tx, _) = watch::channel(0u64);
        let rev_tx = Arc::new(rev_tx);
        let tx_ev = Arc::clone(&rev_tx);
        controller.set_event_callback(move |_ev: &WebViewEvent| {
            let next = tx_ev.borrow().wrapping_add(1);
            let _ = tx_ev.send(next);
        });
        (Self { controller, rev_tx }, hook)
    }

    /// Returns `true` when compiled with the live `servo` 0.9.0 engine enabled.
    pub const fn is_servo_engine_enabled() -> bool {
        ServoController::is_servo_engine_enabled()
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.rev_tx.subscribe()
    }

    fn bump_rev(&self) {
        let next = self.rev_tx.borrow().wrapping_add(1);
        let _ = self.rev_tx.send(next);
    }

    pub fn open_tab(&self, surface_id: &str, url: &str) {
        let config = WebViewConfig::new(url)
            .with_navigation_policy(NavigationPolicy::https_and_loopback())
            .with_ipc_bridge(true);
        self.controller.open_surface(surface_id, config);
        self.bump_rev();
    }

    pub fn close_tab(&self, surface_id: &str) {
        self.controller.close_surface(surface_id);
        self.bump_rev();
    }

    pub fn set_visible(&self, surface_id: &str, visible: bool) {
        self.controller.set_visible(surface_id, visible);
    }

    pub fn set_focused(&self, surface_id: &str, focused: bool) {
        self.controller.set_focused(surface_id, focused);
    }

    pub fn load_url(&self, surface_id: &str, url: &str) {
        self.controller.load_url(surface_id, url);
        self.bump_rev();
    }

    pub fn go_back(&self, surface_id: &str) {
        self.controller.go_back(surface_id);
    }

    pub fn go_forward(&self, surface_id: &str) {
        self.controller.go_forward(surface_id);
    }

    pub fn reload(&self, surface_id: &str) {
        self.controller.reload(surface_id);
    }

    pub fn stop(&self, surface_id: &str) {
        self.controller.stop(surface_id);
    }

    pub fn pointer_move(&self, surface_id: &str, x: f32, y: f32) {
        self.controller.pointer_move(surface_id, x, y);
    }

    pub fn pointer_down(&self, surface_id: &str, button: WebViewPointerButton, x: f32, y: f32) {
        self.controller.pointer_down(surface_id, button, x, y);
    }

    pub fn pointer_up(&self, surface_id: &str, button: WebViewPointerButton, x: f32, y: f32) {
        self.controller.pointer_up(surface_id, button, x, y);
    }

    pub fn pointer_leave(&self, surface_id: &str) {
        self.controller.pointer_leave(surface_id);
    }

    pub fn wheel(
        &self,
        surface_id: &str,
        dx: f32,
        dy: f32,
        x: f32,
        y: f32,
        modifiers: WebViewModifiers,
    ) {
        self.controller.wheel(surface_id, dx, dy, x, y, modifiers);
    }

    pub fn key_down(&self, surface_id: &str, event: WebViewKeyEvent) {
        self.controller.key_down(surface_id, event);
    }

    pub fn key_up(&self, surface_id: &str, event: WebViewKeyEvent) {
        self.controller.key_up(surface_id, event);
    }

    pub fn snapshot(&self, surface_id: &str) -> Option<WebViewState> {
        self.controller.snapshot(surface_id)
    }

    /// Capture a downscaled PNG data URL for `AppBrowserTabSwitcher` preview cards.
    pub fn capture_preview_data_url(&self, surface_id: &str, max_width: u32) -> Option<String> {
        let png_bytes = self.controller.capture_preview_png(surface_id, max_width)?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
        Some(format!("data:image/png;base64,{b64}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servo_browser_host_enforces_https_and_loopback_and_tracks_history() {
        assert_eq!(
            ServoBrowserHost::is_servo_engine_enabled(),
            cfg!(feature = "servo")
        );
        let (host, mut hook) = ServoBrowserHost::create();
        let sid = "hc-browser-test";
        host.open_tab(sid, "https://market.handcash.io/");
        hook.tick();
        let snap = host.snapshot(sid).expect("tab snapshot");
        assert_eq!(snap.url, "https://market.handcash.io/");
        assert!(!snap.can_go_back);

        // The stub backend advances navigation synchronously on tick() without a GPU
        // surface; the live Servo engine creates its WebView on the first GPU render().
        if !ServoBrowserHost::is_servo_engine_enabled() {
            // Blocked scheme does not navigate and records load_error.
            host.load_url(sid, "javascript:alert(1)");
            hook.tick();
            let snap = host.snapshot(sid).unwrap();
            assert_eq!(snap.url, "https://market.handcash.io/");
            assert!(snap.load_error.is_some());

            // Loopback BRC-100 URL is allowed.
            host.load_url(sid, "http://127.0.0.1:3321/getVersion");
            hook.tick();
            let snap = host.snapshot(sid).unwrap();
            assert_eq!(snap.url, "http://127.0.0.1:3321/getVersion");
            assert!(snap.can_go_back);
            assert!(snap.load_error.is_none());

            host.go_back(sid);
            hook.tick();
            assert_eq!(
                host.snapshot(sid).unwrap().url,
                "https://market.handcash.io/"
            );
            assert!(host.snapshot(sid).unwrap().can_go_forward);
        }

        host.close_tab(sid);
        hook.tick();
        assert!(host.snapshot(sid).is_none());
    }
}
