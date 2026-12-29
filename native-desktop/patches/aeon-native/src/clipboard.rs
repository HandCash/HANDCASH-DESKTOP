//! Cross-platform clipboard reading, pluggable platform providers, and text-input paste helpers.

use std::sync::{Arc, OnceLock, RwLock};

use keyboard_types::{Code, Key, Modifiers};

/// Pluggable OS clipboard provider (for Android `ClipboardManager`, iOS `UIPasteboard`,
/// or custom desktop/test hosts).
pub trait ClipboardProvider: Send + Sync {
    /// Read UTF-8 text from the platform clipboard, returning `None` if empty or unavailable.
    fn read_text(&self) -> Option<String>;

    /// Write UTF-8 text to the platform clipboard. Returns `true` on success.
    fn write_text(&self, text: &str) -> bool;
}

static GLOBAL_CLIPBOARD_PROVIDER: OnceLock<RwLock<Option<Arc<dyn ClipboardProvider>>>> =
    OnceLock::new();

fn global_clipboard_slot() -> &'static RwLock<Option<Arc<dyn ClipboardProvider>>> {
    GLOBAL_CLIPBOARD_PROVIDER.get_or_init(|| RwLock::new(None))
}

/// Register a process-wide [`ClipboardProvider`] used when no session-specific override is set.
pub fn set_clipboard_provider(provider: Arc<dyn ClipboardProvider>) {
    if let Ok(mut slot) = global_clipboard_slot().write() {
        *slot = Some(provider);
    }
}

/// Clear any previously registered process-wide [`ClipboardProvider`].
pub fn clear_clipboard_provider() {
    if let Ok(mut slot) = global_clipboard_slot().write() {
        *slot = None;
    }
}

fn active_global_provider() -> Option<Arc<dyn ClipboardProvider>> {
    global_clipboard_slot()
        .read()
        .ok()
        .and_then(|slot| slot.clone())
}

/// Returns `true` when the key press is a standard clipboard paste shortcut:
/// `Ctrl+V` / `Ctrl+Shift+V` / `Cmd+V`, `Shift+Insert`, or the dedicated `Paste` key.
pub(crate) fn is_paste_shortcut(modifiers: Modifiers, key: &Key, code: Code) -> bool {
    let ctrl_or_meta = modifiers.contains(Modifiers::CONTROL) || modifiers.contains(Modifiers::META);
    let alt = modifiers.contains(Modifiers::ALT);
    let shift = modifiers.contains(Modifiers::SHIFT);

    if *key == Key::Paste {
        return true;
    }
    if shift && !ctrl_or_meta && !alt && (*key == Key::Insert || code == Code::Insert) {
        return true;
    }
    if ctrl_or_meta && !alt {
        if code == Code::KeyV {
            return true;
        }
        if let Key::Character(s) = key {
            if s.eq_ignore_ascii_case("v") || s == "\u{16}" {
                return true;
            }
        }
    }
    false
}

/// Normalize pasted text for single-line `<input>` (strips CR/LF) or multi-line `<textarea>` (normalizes to LF).
pub(crate) fn sanitize_pasted_text(raw: &str, is_textarea: bool) -> String {
    if is_textarea {
        raw.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        raw.replace(['\r', '\n'], "")
    }
}

/// Returns `true` when the key press is a standard clipboard copy shortcut (`Ctrl+C` / `Cmd+C` / `Copy`).
pub(crate) fn is_copy_shortcut(modifiers: Modifiers, key: &Key, code: Code) -> bool {
    let ctrl_or_meta = modifiers.contains(Modifiers::CONTROL) || modifiers.contains(Modifiers::META);
    let alt = modifiers.contains(Modifiers::ALT);
    if *key == Key::Copy {
        return true;
    }
    if ctrl_or_meta && !alt {
        if code == Code::KeyC {
            return true;
        }
        if let Key::Character(s) = key {
            if s.eq_ignore_ascii_case("c") || s == "\u{03}" {
                return true;
            }
        }
    }
    false
}

/// Returns `true` when the key press is a standard clipboard cut shortcut (`Ctrl+X` / `Cmd+X` / `Cut`).
pub(crate) fn is_cut_shortcut(modifiers: Modifiers, key: &Key, code: Code) -> bool {
    let ctrl_or_meta = modifiers.contains(Modifiers::CONTROL) || modifiers.contains(Modifiers::META);
    let alt = modifiers.contains(Modifiers::ALT);
    if *key == Key::Cut {
        return true;
    }
    if ctrl_or_meta && !alt {
        if code == Code::KeyX {
            return true;
        }
        if let Key::Character(s) = key {
            if s.eq_ignore_ascii_case("x") || s == "\u{18}" {
                return true;
            }
        }
    }
    false
}

/// Write UTF-8 text to the OS clipboard (consulting any registered [`ClipboardProvider`] first).
pub(crate) fn write_os_clipboard_text(text: &str) -> bool {
    if let Some(provider) = active_global_provider() {
        return provider.write_text(text);
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        if arboard::Clipboard::new()
            .and_then(|mut cb| cb.set_text(text.to_string()))
            .is_ok()
        {
            return true;
        }
    }
    let _ = text;
    false
}

/// Read UTF-8 text from the OS clipboard (consulting any registered [`ClipboardProvider`] first).
pub(crate) fn read_os_clipboard_text() -> Option<String> {
    if let Some(provider) = active_global_provider() {
        return provider.read_text().filter(|s| !s.is_empty());
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        match arboard::Clipboard::new().and_then(|mut cb| cb.get_text()) {
            Ok(text) => return (!text.is_empty()).then_some(text),
            Err(arboard::Error::ContentNotAvailable) => return None,
            Err(_) => {
                #[cfg(target_os = "linux")]
                {
                    return read_linux_cli_clipboard_fallback();
                }
            }
        }
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(target_os = "linux")]
fn read_linux_cli_clipboard_fallback() -> Option<String> {
    let run = |cmd: &str, args: &[&str]| -> Option<String> {
        let out = std::process::Command::new(cmd)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8(out.stdout).ok()?;
        (!s.is_empty()).then_some(s)
    };
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        if let Some(text) = run("wl-paste", &["--no-newline"]) {
            return Some(text);
        }
    }
    if std::env::var_os("DISPLAY").is_some() {
        if let Some(text) = run("xclip", &["-o", "-selection", "clipboard"]) {
            return Some(text);
        }
        if let Some(text) = run("xsel", &["--clipboard", "--output"]) {
            return Some(text);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_paste_shortcuts_across_platforms() {
        assert!(is_paste_shortcut(
            Modifiers::CONTROL,
            &Key::Character("v".into()),
            Code::KeyV
        ));
        assert!(is_paste_shortcut(
            Modifiers::CONTROL | Modifiers::SHIFT,
            &Key::Character("V".into()),
            Code::KeyV
        ));
        assert!(is_paste_shortcut(
            Modifiers::CONTROL,
            &Key::Character("\u{16}".into()),
            Code::Unidentified
        ));
        assert!(is_paste_shortcut(
            Modifiers::META,
            &Key::Character("v".into()),
            Code::KeyV
        ));
        assert!(is_paste_shortcut(
            Modifiers::SHIFT,
            &Key::Insert,
            Code::Insert
        ));
        assert!(is_paste_shortcut(
            Modifiers::SHIFT,
            &Key::Unidentified,
            Code::Insert
        ));
        assert!(is_paste_shortcut(
            Modifiers::empty(),
            &Key::Paste,
            Code::Unidentified
        ));

        assert!(!is_paste_shortcut(
            Modifiers::empty(),
            &Key::Character("v".into()),
            Code::KeyV
        ));
        assert!(!is_paste_shortcut(
            Modifiers::CONTROL | Modifiers::ALT,
            &Key::Character("v".into()),
            Code::KeyV
        ));
        assert!(!is_paste_shortcut(
            Modifiers::empty(),
            &Key::Insert,
            Code::Insert
        ));
    }

    #[test]
    fn sanitizes_single_line_and_textarea_paste() {
        assert_eq!(sanitize_pasted_text("abc\r\ndef\nghi\r", false), "abcdefghi");
        assert_eq!(sanitize_pasted_text("abc\r\ndef\nghi\r", true), "abc\ndef\nghi\n");
    }
}
