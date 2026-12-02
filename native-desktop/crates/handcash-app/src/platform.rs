// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Unified cross-platform OS metadata and desktop/mobile capability adapters
//! (Linux, macOS, Windows, Android, iOS).

use std::path::PathBuf;

pub use handcash_platform::{
    app_device_label, local_device_label, short_device_label, IS_DESKTOP, IS_MOBILE, PLATFORM,
};

/// Build-time target triple emitted by `build.rs`.
pub const TARGET_TRIPLE: &str = env!("HANDCASH_TARGET_TRIPLE");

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
