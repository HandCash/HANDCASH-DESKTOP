// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Unified cross-platform OS metadata and desktop/mobile capability adapters
//! (Linux, macOS, Windows, Android, iOS).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Short TTL after which copied custody secrets (recovery phrases, root keys, BRC-140 slices)
/// are automatically cleared from the OS clipboard if unchanged (HC-S47-02).
pub const SECRET_CLIPBOARD_TTL: Duration = Duration::from_secs(60);

static SECRET_CLIPBOARD_GEN: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
static TEST_CLIPBOARD: OnceLock<Mutex<Option<String>>> = OnceLock::new();

#[cfg(test)]
pub(crate) fn set_test_clipboard(value: Option<String>) {
    *TEST_CLIPBOARD
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = value;
}

#[cfg(test)]
pub(crate) fn get_test_clipboard() -> Option<String> {
    TEST_CLIPBOARD
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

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
    #[cfg(test)]
    {
        let mut slot = TEST_CLIPBOARD
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            *slot = Some(text.to_string());
            return Ok(());
        }
    }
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

/// Copy a custody secret (recovery phrase, root key, BRC-140 slice, etc.) to the OS clipboard
/// and automatically wipe the clipboard after [`SECRET_CLIPBOARD_TTL`] if it still holds the
/// copied secret (checked by SHA-256 digest so the secret itself is never retained in memory)
/// (HC-S47-02).
pub fn copy_secret_to_clipboard(text: &str) -> Result<(), String> {
    copy_secret_to_clipboard_with_ttl(text, SECRET_CLIPBOARD_TTL)
}

/// Variant of [`copy_secret_to_clipboard`] with an explicit auto-clear TTL.
pub fn copy_secret_to_clipboard_with_ttl(text: &str, ttl: Duration) -> Result<(), String> {
    copy_to_clipboard(text)?;
    let expected_digest = handcash_primitives::encoding::sha256(text.as_bytes());
    let gen = SECRET_CLIPBOARD_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = std::thread::Builder::new()
        .name("hc-clip-clear".into())
        .spawn(move || {
            std::thread::sleep(ttl);
            // Only clear if no newer secret copy superseded us AND the current clipboard
            // still matches the copied secret's SHA-256 digest (never clobber unrelated text).
            if SECRET_CLIPBOARD_GEN.load(Ordering::Acquire) != gen {
                return;
            }
            if let Ok(current) = read_clipboard_text() {
                if handcash_primitives::encoding::sha256(current.as_bytes()) == expected_digest {
                    let _ = copy_to_clipboard("");
                }
            }
        });
    Ok(())
}

/// Read UTF-8 text from the OS clipboard.
pub fn read_clipboard_text() -> Result<String, String> {
    #[cfg(test)]
    {
        let slot = TEST_CLIPBOARD
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref val) = *slot {
            return Ok(val.clone());
        }
    }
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
/// Refuses `mailto:` URLs carrying BRC-140 Shamir share material (HC-S38-03).
pub fn open_external_url(url: &str) -> Result<(), String> {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("mailto:")
        && (lower.contains("brc140")
            || lower.contains("hc-share")
            || lower.contains("key%20slice")
            || lower.contains("key slice"))
    {
        return Err(
            "Refused to pass BRC-140 key slice material through a mailto: URL.".into(),
        );
    }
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

    #[test]
    fn copy_secret_auto_clears_after_ttl_and_preserves_newer_user_copy() {
        set_test_clipboard(Some(String::new()));
        copy_secret_to_clipboard_with_ttl("abandon ability able", Duration::from_millis(40))
            .expect("copy secret");
        assert_eq!(get_test_clipboard().as_deref(), Some("abandon ability able"));
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(
            get_test_clipboard().as_deref(),
            Some(""),
            "secret must auto-clear after TTL"
        );

        // If user copies something else before TTL fires, do not clobber it.
        copy_secret_to_clipboard_with_ttl("secret-slice-1", Duration::from_millis(60))
            .expect("copy secret 2");
        copy_to_clipboard("ordinary-public-text").expect("overwrite clipboard");
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(
            get_test_clipboard().as_deref(),
            Some("ordinary-public-text"),
            "auto-clear must not erase unrelated user clipboard content"
        );
        set_test_clipboard(None);
    }

    #[test]
    fn open_external_url_refuses_mailto_with_brc140_share() {
        let err = open_external_url(
            "mailto:?subject=HandCash%20key%20slice%201&body=brc140:v1:share",
        )
        .unwrap_err();
        assert!(err.contains("mailto"));
    }
}
