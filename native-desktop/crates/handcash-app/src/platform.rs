// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Unified cross-platform OS metadata and desktop/mobile capability adapters
//! (Linux, macOS, Windows, Android, iOS).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

pub use handcash_platform::{
    app_device_label, local_device_label, short_device_label, IS_DESKTOP, IS_MOBILE, PLATFORM,
};

/// Build-time target triple emitted by `build.rs`.
pub const TARGET_TRIPLE: &str = env!("HANDCASH_TARGET_TRIPLE");

static FOCUS_WINDOW_HOOK: OnceLock<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> = OnceLock::new();

/// Register a custom callback invoked when the wallet requests window focus
/// (used by tests or alternate shells).
pub fn set_focus_window_hook(hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    *FOCUS_WINDOW_HOOK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Bring the HandCash Desktop window to the front and request user attention
/// (e.g. when an incoming BRC-100 permission prompt arrives).
pub fn focus_app_window() {
    if let Some(hook) = FOCUS_WINDOW_HOOK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        hook();
        return;
    }
    #[cfg(all(feature = "aeon", not(test)))]
    {
        let _ = aeon_native::focus_window();
    }
    #[cfg(all(target_os = "linux", not(test)))]
    {
        raise_linux_compositor_window();
    }
}

#[cfg(all(target_os = "linux", not(test)))]
fn raise_linux_compositor_window() {
    let pid = std::process::id();
    // Wayland compositors like Hyprland (Omarchy) often treat unauthenticated
    // xdg_activation_v1 requests as urgency-only; dispatch a compositor focus
    // request by PID on a background thread so prompts reliably pop up.
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        let _ = std::thread::Builder::new()
            .name("hc-focus-hypr".into())
            .spawn(move || {
                let _ = std::process::Command::new("hyprctl")
                    .args(["dispatch", "focuswindow", &format!("pid:{pid}")])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            });
        return;
    }
    if std::env::var_os("SWAYSOCK").is_some() {
        let _ = std::thread::Builder::new()
            .name("hc-focus-sway".into())
            .spawn(move || {
                let _ = std::process::Command::new("swaymsg")
                    .args([&format!("[pid={pid}]"), "focus"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            });
    }
}

/// Copy UTF-8 text to the OS clipboard.
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let mut cb =
            arboard::Clipboard::new().map_err(|e| format!("Clipboard unavailable: {e}"))?;
        cb.set_text(text.to_string())
            .map_err(|e| format!("Failed to copy: {e}"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = text;
        Err("Clipboard is not available on this platform".into())
    }
}

/// Read UTF-8 text from the OS clipboard.
pub fn read_clipboard_text() -> Result<String, String> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let mut cb = arboard::Clipboard::new().map_err(|e| format!("Clipboard error: {e}"))?;
        cb.get_text()
            .map_err(|e| format!("Clipboard read failed: {e}"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err("Clipboard is not available on this platform".into())
    }
}

/// Open an external URL in the OS default browser.
pub fn open_external_url(url: &str) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        open::that(url).map_err(|e| format!("Could not open browser: {e}"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = url;
        Err("Opening external URLs is not available on this platform".into())
    }
}

/// Open a native file picker dialog (returns `None` when cancelled or unsupported on mobile).
pub fn pick_file(filter_name: Option<&str>, extensions: &[&str]) -> Option<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let mut dialog = rfd::FileDialog::new();
        if let Some(name) = filter_name {
            if !extensions.is_empty() {
                dialog = dialog.add_filter(name, extensions);
            }
        }
        dialog.pick_file()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (filter_name, extensions);
        None
    }
}

/// Open a native save-file dialog (returns `None` when cancelled or unsupported on mobile).
pub fn save_file(
    default_name: &str,
    filter_name: Option<&str>,
    extensions: &[&str],
) -> Option<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let mut dialog = rfd::FileDialog::new().set_file_name(default_name);
        if let Some(name) = filter_name {
            if !extensions.is_empty() {
                dialog = dialog.add_filter(name, extensions);
            }
        }
        dialog.save_file()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (default_name, filter_name, extensions);
        None
    }
}

/// Open an async native save-file dialog (returns `None` when cancelled or unsupported on mobile).
pub async fn save_file_async(
    default_name: &str,
    filter_name: &str,
    extensions: &[&str],
) -> Option<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let handle = rfd::AsyncFileDialog::new()
            .add_filter(filter_name, extensions)
            .set_file_name(default_name)
            .save_file()
            .await?;
        Some(handle.path().to_path_buf())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (default_name, filter_name, extensions);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_constants_are_consistent() {
        assert!(matches!(
            PLATFORM,
            "win32" | "darwin" | "android" | "ios" | "linux"
        ));
        assert_ne!(IS_DESKTOP, IS_MOBILE);
        assert!(!TARGET_TRIPLE.is_empty());
        assert!(!local_device_label().is_empty());
        assert!(!short_device_label().is_empty());
        assert!(app_device_label().starts_with("HandCash ("));
    }
}
