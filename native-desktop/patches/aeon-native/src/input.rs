//! Shared native keyboard translation, IME sanitization, soft-keyboard hooks, and text caret helpers
//! used by both `runtime` (Dioxus bridge) and `tree_runtime` (pure `AeonTree`).

use std::sync::{Arc, OnceLock, RwLock};

use keyboard_types::{Code, Key, Modifiers};
use winit::keyboard::{Key as WinitKey, KeyCode as WinitKeyCode, ModifiersState, NamedKey, PhysicalKey};

use crate::runtime::clamp_char_boundary;
use crate::types::{ComputedNode, NodeData, NodeId, Rect};

/// Soft-keyboard input-type hint derived from `<input type>` / `inputmode` / `<textarea>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InputTypeHint {
    #[default]
    Text,
    Password,
    Number,
    Decimal,
    Email,
    Uri,
    Tel,
    Search,
    Multiline,
}

/// Snapshot describing an editable focus request for the platform soft keyboard / IME.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftKeyboardRequest {
    pub target: NodeId,
    pub input_type: InputTypeHint,
    pub cursor_rect: Option<Rect>,
    pub multiline: bool,
}

/// Pluggable platform soft-keyboard controller (e.g. Android `InputMethodManager` / `GameActivity`
/// JNI bridge or iOS `UITextInput` host) notified when editable focus changes.
pub trait SoftKeyboardProvider: Send + Sync {
    /// Show or update the soft keyboard for the focused editable control.
    fn show(&self, request: SoftKeyboardRequest);
    /// Hide the soft keyboard when editable focus clears or the window loses focus.
    fn hide(&self);
}

static GLOBAL_SOFT_KEYBOARD_PROVIDER: OnceLock<RwLock<Option<Arc<dyn SoftKeyboardProvider>>>> =
    OnceLock::new();

fn global_soft_keyboard_slot() -> &'static RwLock<Option<Arc<dyn SoftKeyboardProvider>>> {
    GLOBAL_SOFT_KEYBOARD_PROVIDER.get_or_init(|| RwLock::new(None))
}

/// Register a process-wide [`SoftKeyboardProvider`] for mobile soft-keyboard show/hide and input hints.
pub fn set_soft_keyboard_provider(provider: Arc<dyn SoftKeyboardProvider>) {
    if let Ok(mut slot) = global_soft_keyboard_slot().write() {
        *slot = Some(provider);
    }
}

/// Clear any previously registered process-wide [`SoftKeyboardProvider`].
pub fn clear_soft_keyboard_provider() {
    if let Ok(mut slot) = global_soft_keyboard_slot().write() {
        *slot = None;
    }
}

pub(crate) fn active_soft_keyboard_provider() -> Option<Arc<dyn SoftKeyboardProvider>> {
    global_soft_keyboard_slot()
        .read()
        .ok()
        .and_then(|slot| slot.clone())
}

/// Returns `true` for desktop or mobile soft-keyboard backspace key events
/// (including Android `GameActivity` events where `logical_key` is `Unidentified`
/// with `Code::Backspace` or ASCII BS `\u{8}`).
pub(crate) fn is_backspace_key(key: &Key, code: Code, text: Option<&str>) -> bool {
    *key == Key::Backspace
        || code == Code::Backspace
        || (*key == Key::Unidentified && matches!(text, Some("\u{8}" | "\u{7f}")))
}

/// Translate Winit's modifier flags into `keyboard_types::Modifiers`.
pub(crate) fn translate_modifiers(state: ModifiersState) -> Modifiers {
    let mut out = Modifiers::empty();
    if state.shift_key() {
        out.insert(Modifiers::SHIFT);
    }
    if state.control_key() {
        out.insert(Modifiers::CONTROL);
    }
    if state.alt_key() {
        out.insert(Modifiers::ALT);
    }
    if state.super_key() {
        out.insert(Modifiers::META);
    }
    out
}

/// Translate Winit's logical key into `keyboard_types::Key` (covering named keys,
/// function keys, modifiers, media/navigation keys, and dead keys).
pub(crate) fn translate_key(key: &WinitKey) -> Key {
    match key {
        WinitKey::Character(s) => Key::Character(s.to_string()),
        WinitKey::Dead(_) => Key::Dead,
        WinitKey::Named(named) => match named {
            NamedKey::Enter => Key::Enter,
            NamedKey::Tab => Key::Tab,
            NamedKey::Space => Key::Character(" ".to_string()),
            NamedKey::Backspace => Key::Backspace,
            NamedKey::Delete => Key::Delete,
            NamedKey::Escape => Key::Escape,
            NamedKey::ArrowLeft => Key::ArrowLeft,
            NamedKey::ArrowRight => Key::ArrowRight,
            NamedKey::ArrowUp => Key::ArrowUp,
            NamedKey::ArrowDown => Key::ArrowDown,
            NamedKey::Home => Key::Home,
            NamedKey::End => Key::End,
            NamedKey::PageUp => Key::PageUp,
            NamedKey::PageDown => Key::PageDown,
            NamedKey::Insert => Key::Insert,
            NamedKey::Paste => Key::Paste,
            NamedKey::Copy => Key::Copy,
            NamedKey::Cut => Key::Cut,
            NamedKey::Shift => Key::Shift,
            NamedKey::Control => Key::Control,
            NamedKey::Alt => Key::Alt,
            NamedKey::AltGraph => Key::AltGraph,
            NamedKey::Super | NamedKey::Meta => Key::Meta,
            NamedKey::CapsLock => Key::CapsLock,
            NamedKey::NumLock => Key::NumLock,
            NamedKey::ScrollLock => Key::ScrollLock,
            NamedKey::ContextMenu => Key::ContextMenu,
            NamedKey::BrowserBack => Key::BrowserBack,
            NamedKey::BrowserForward => Key::BrowserForward,
            NamedKey::F1 => Key::F1,
            NamedKey::F2 => Key::F2,
            NamedKey::F3 => Key::F3,
            NamedKey::F4 => Key::F4,
            NamedKey::F5 => Key::F5,
            NamedKey::F6 => Key::F6,
            NamedKey::F7 => Key::F7,
            NamedKey::F8 => Key::F8,
            NamedKey::F9 => Key::F9,
            NamedKey::F10 => Key::F10,
            NamedKey::F11 => Key::F11,
            NamedKey::F12 => Key::F12,
            _ => Key::Unidentified,
        },
        WinitKey::Unidentified(_) => Key::Unidentified,
    }
}

/// Translate Winit's physical key code into `keyboard_types::Code`.
pub(crate) fn translate_code(physical: PhysicalKey) -> Code {
    match physical {
        PhysicalKey::Code(code) => match code {
            WinitKeyCode::Enter => Code::Enter,
            WinitKeyCode::Tab => Code::Tab,
            WinitKeyCode::Space => Code::Space,
            WinitKeyCode::Backspace => Code::Backspace,
            WinitKeyCode::Delete => Code::Delete,
            WinitKeyCode::Escape => Code::Escape,
            WinitKeyCode::ArrowLeft => Code::ArrowLeft,
            WinitKeyCode::ArrowRight => Code::ArrowRight,
            WinitKeyCode::ArrowUp => Code::ArrowUp,
            WinitKeyCode::ArrowDown => Code::ArrowDown,
            WinitKeyCode::Home => Code::Home,
            WinitKeyCode::End => Code::End,
            WinitKeyCode::PageUp => Code::PageUp,
            WinitKeyCode::PageDown => Code::PageDown,
            WinitKeyCode::Insert => Code::Insert,
            WinitKeyCode::ShiftLeft => Code::ShiftLeft,
            WinitKeyCode::ShiftRight => Code::ShiftRight,
            WinitKeyCode::ControlLeft => Code::ControlLeft,
            WinitKeyCode::ControlRight => Code::ControlRight,
            WinitKeyCode::AltLeft => Code::AltLeft,
            WinitKeyCode::AltRight => Code::AltRight,
            WinitKeyCode::SuperLeft => Code::MetaLeft,
            WinitKeyCode::SuperRight => Code::MetaRight,
            WinitKeyCode::CapsLock => Code::CapsLock,
            WinitKeyCode::ContextMenu => Code::ContextMenu,
            WinitKeyCode::KeyA => Code::KeyA,
            WinitKeyCode::KeyB => Code::KeyB,
            WinitKeyCode::KeyC => Code::KeyC,
            WinitKeyCode::KeyD => Code::KeyD,
            WinitKeyCode::KeyE => Code::KeyE,
            WinitKeyCode::KeyF => Code::KeyF,
            WinitKeyCode::KeyG => Code::KeyG,
            WinitKeyCode::KeyH => Code::KeyH,
            WinitKeyCode::KeyI => Code::KeyI,
            WinitKeyCode::KeyJ => Code::KeyJ,
            WinitKeyCode::KeyK => Code::KeyK,
            WinitKeyCode::KeyL => Code::KeyL,
            WinitKeyCode::KeyM => Code::KeyM,
            WinitKeyCode::KeyN => Code::KeyN,
            WinitKeyCode::KeyO => Code::KeyO,
            WinitKeyCode::KeyP => Code::KeyP,
            WinitKeyCode::KeyQ => Code::KeyQ,
            WinitKeyCode::KeyR => Code::KeyR,
            WinitKeyCode::KeyS => Code::KeyS,
            WinitKeyCode::KeyT => Code::KeyT,
            WinitKeyCode::KeyU => Code::KeyU,
            WinitKeyCode::KeyV => Code::KeyV,
            WinitKeyCode::KeyW => Code::KeyW,
            WinitKeyCode::KeyX => Code::KeyX,
            WinitKeyCode::KeyY => Code::KeyY,
            WinitKeyCode::KeyZ => Code::KeyZ,
            WinitKeyCode::Digit0 => Code::Digit0,
            WinitKeyCode::Digit1 => Code::Digit1,
            WinitKeyCode::Digit2 => Code::Digit2,
            WinitKeyCode::Digit3 => Code::Digit3,
            WinitKeyCode::Digit4 => Code::Digit4,
            WinitKeyCode::Digit5 => Code::Digit5,
            WinitKeyCode::Digit6 => Code::Digit6,
            WinitKeyCode::Digit7 => Code::Digit7,
            WinitKeyCode::Digit8 => Code::Digit8,
            WinitKeyCode::Digit9 => Code::Digit9,
            WinitKeyCode::Minus => Code::Minus,
            WinitKeyCode::Equal => Code::Equal,
            WinitKeyCode::BracketLeft => Code::BracketLeft,
            WinitKeyCode::BracketRight => Code::BracketRight,
            WinitKeyCode::Backslash => Code::Backslash,
            WinitKeyCode::Semicolon => Code::Semicolon,
            WinitKeyCode::Quote => Code::Quote,
            WinitKeyCode::Backquote => Code::Backquote,
            WinitKeyCode::Comma => Code::Comma,
            WinitKeyCode::Period => Code::Period,
            WinitKeyCode::Slash => Code::Slash,
            WinitKeyCode::F1 => Code::F1,
            WinitKeyCode::F2 => Code::F2,
            WinitKeyCode::F3 => Code::F3,
            WinitKeyCode::F4 => Code::F4,
            WinitKeyCode::F5 => Code::F5,
            WinitKeyCode::F6 => Code::F6,
            WinitKeyCode::F7 => Code::F7,
            WinitKeyCode::F8 => Code::F8,
            WinitKeyCode::F9 => Code::F9,
            WinitKeyCode::F10 => Code::F10,
            WinitKeyCode::F11 => Code::F11,
            WinitKeyCode::F12 => Code::F12,
            WinitKeyCode::Numpad0 => Code::Numpad0,
            WinitKeyCode::Numpad1 => Code::Numpad1,
            WinitKeyCode::Numpad2 => Code::Numpad2,
            WinitKeyCode::Numpad3 => Code::Numpad3,
            WinitKeyCode::Numpad4 => Code::Numpad4,
            WinitKeyCode::Numpad5 => Code::Numpad5,
            WinitKeyCode::Numpad6 => Code::Numpad6,
            WinitKeyCode::Numpad7 => Code::Numpad7,
            WinitKeyCode::Numpad8 => Code::Numpad8,
            WinitKeyCode::Numpad9 => Code::Numpad9,
            WinitKeyCode::NumpadEnter => Code::NumpadEnter,
            WinitKeyCode::NumpadAdd => Code::NumpadAdd,
            WinitKeyCode::NumpadSubtract => Code::NumpadSubtract,
            WinitKeyCode::NumpadMultiply => Code::NumpadMultiply,
            WinitKeyCode::NumpadDivide => Code::NumpadDivide,
            WinitKeyCode::NumpadDecimal => Code::NumpadDecimal,
            _ => Code::Unidentified,
        },
        PhysicalKey::Unidentified(_) => Code::Unidentified,
    }
}

/// Sanitize an IME commit payload: strip control characters and newlines for
/// single-line `<input>` controls; normalize CR/CRLF to LF for `<textarea>`.
pub(crate) fn sanitize_ime_commit(text: &str, is_textarea: bool) -> String {
    if is_textarea {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        normalized
            .chars()
            .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
            .collect()
    } else {
        text.chars()
            .filter(|&c| c != '\r' && c != '\n' && !c.is_control())
            .collect()
    }
}

/// Map a viewport pointer coordinate `(x, y)` to a UTF-8 byte caret offset inside a text input.
pub(crate) fn caret_pos_from_point(
    node: &NodeData,
    computed: &ComputedNode,
    text_layout: &parley::Layout<[u8; 4]>,
    x: f32,
    y: f32,
) -> Option<usize> {
    if !node.is_text_input() || node.input_value.is_empty() || node.preedit.is_some() {
        return None;
    }
    let border = computed.style.border_edges();
    let rel_x = (x - computed.abs_rect.x - computed.style.padding.left - border.left).max(0.0);
    let rel_y = (y - computed.abs_rect.y - computed.style.padding.top - border.top).max(0.0);
    let display_idx = parley::Cursor::from_point(text_layout, rel_x, rel_y).index();
    if node.is_password() {
        let char_idx = display_idx / '•'.len_utf8();
        Some(
            node.input_value
                .char_indices()
                .nth(char_idx)
                .map_or(node.input_value.len(), |(i, _)| i),
        )
    } else {
        Some(clamp_char_boundary(&node.input_value, display_idx))
    }
}

/// Move the caret vertically by one line (`direction < 0` for up, `direction > 0` for down)
/// inside a `<textarea>`, preserving horizontal column where possible.
pub(crate) fn move_caret_vertical(
    node: &NodeData,
    text_layout: Option<&parley::Layout<[u8; 4]>>,
    direction: i32,
) -> usize {
    let pos = clamp_char_boundary(&node.input_value, node.caret_pos);
    if let Some(layout) = text_layout {
        let display_idx = node.input_display_caret();
        let cursor = parley::Cursor::from_byte_index(layout, display_idx, parley::Affinity::Downstream);
        let bb = cursor.geometry(layout, 1.5);
        let line_h = (bb.y1 - bb.y0).max(12.0) as f32;
        let target_x = bb.x0 as f32;
        let target_y = if direction < 0 {
            (bb.y0 as f32 - line_h * 0.5).max(0.0)
        } else {
            bb.y1 as f32 + line_h * 0.5
        };
        let next_display = parley::Cursor::from_point(layout, target_x, target_y).index();
        if next_display != display_idx {
            return clamp_char_boundary(&node.input_value, next_display);
        }
    }
    // Fallback on raw LF line breaks when layout is unavailable or at boundary.
    let before = &node.input_value[..pos];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let col_chars = node.input_value[line_start..pos].chars().count();
    if direction < 0 {
        if line_start == 0 {
            return 0;
        }
        let prev_end = line_start - 1;
        let prev_start = node.input_value[..prev_end].rfind('\n').map_or(0, |i| i + 1);
        node.input_value[prev_start..prev_end]
            .char_indices()
            .nth(col_chars)
            .map_or(prev_end, |(i, _)| prev_start + i)
    } else {
        let Some(rel_nl) = node.input_value[pos..].find('\n') else {
            return node.input_value.len();
        };
        let next_start = pos + rel_nl + 1;
        let next_end = node.input_value[next_start..]
            .find('\n')
            .map_or(node.input_value.len(), |i| next_start + i);
        node.input_value[next_start..next_end]
            .char_indices()
            .nth(col_chars)
            .map_or(next_end, |(i, _)| next_start + i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_full_keyboard_codes_function_keys_and_dead_keys() {
        assert_eq!(translate_key(&WinitKey::Dead(Some('^'))), Key::Dead);
        assert_eq!(translate_key(&WinitKey::Named(NamedKey::F1)), Key::F1);
        assert_eq!(translate_key(&WinitKey::Named(NamedKey::F12)), Key::F12);
        assert_eq!(translate_key(&WinitKey::Named(NamedKey::Shift)), Key::Shift);
        assert_eq!(translate_code(PhysicalKey::Code(WinitKeyCode::Digit0)), Code::Digit0);
        assert_eq!(translate_code(PhysicalKey::Code(WinitKeyCode::KeyZ)), Code::KeyZ);
        assert_eq!(translate_code(PhysicalKey::Code(WinitKeyCode::F12)), Code::F12);
        assert_eq!(translate_code(PhysicalKey::Code(WinitKeyCode::NumpadEnter)), Code::NumpadEnter);
        assert_eq!(translate_code(PhysicalKey::Code(WinitKeyCode::BracketLeft)), Code::BracketLeft);
    }

    #[test]
    fn sanitizes_ime_commit_for_single_line_and_textarea() {
        assert_eq!(sanitize_ime_commit("abc\r\ndef\u{0000}", false), "abcdef");
        assert_eq!(sanitize_ime_commit("abc\r\ndef\rghi\t!", true), "abc\ndef\nghi\t!");
    }
}
