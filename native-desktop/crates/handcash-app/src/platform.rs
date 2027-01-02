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
pub(crate) static CLIPBOARD_TEST_LOCK: Mutex<()> = Mutex::new(());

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
static WINDOW_DOMINANT_HOOK: OnceLock<Mutex<Option<Arc<dyn Fn(bool) + Send + Sync>>>> =
    OnceLock::new();
static PROMPT_DOMINANT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static UNLOCK_DOMINANT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST_UNLOCK_FOCUS_MS: AtomicU64 = AtomicU64::new(0);
static DOMINANT_GEN: AtomicU64 = AtomicU64::new(0);
#[cfg(all(target_os = "linux", not(test)))]
static HYPR_PINNED_BY_US: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg(all(target_os = "linux", not(test)))]
static HYPR_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
#[cfg(all(target_os = "linux", not(test)))]
static LAST_HYPR_RAISE_MS: AtomicU64 = AtomicU64::new(0);

const UNLOCK_FOCUS_DEBOUNCE_MS: u64 = 1_500;

/// Register a custom callback invoked when the wallet requests window focus
/// (used by tests or alternate shells).
pub fn set_focus_window_hook(hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    *FOCUS_WINDOW_HOOK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Register a custom callback invoked when the wallet toggles dominant (always-on-top)
/// window state for incoming requests (used by tests or alternate shells).
pub fn set_window_dominant_hook(hook: Option<Arc<dyn Fn(bool) + Send + Sync>>) {
    *WINDOW_DOMINANT_HOOK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = hook;
}

fn is_window_dominant() -> bool {
    PROMPT_DOMINANT.load(Ordering::Acquire) || UNLOCK_DOMINANT.load(Ordering::Acquire)
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn apply_window_dominance(dominant: bool) {
    let gen = DOMINANT_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    if let Some(hook) = WINDOW_DOMINANT_HOOK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        hook(dominant);
        return;
    }
    #[cfg(all(feature = "aeon", not(test)))]
    if dominant {
        let _ = aeon_native::focus_window();
    }
    #[cfg(all(target_os = "linux", not(test)))]
    {
        raise_linux_compositor_window(Some(dominant), gen);
    }
    #[cfg(not(all(target_os = "linux", not(test))))]
    {
        let _ = gen;
    }
}

/// Mark whether an incoming BRC-100 / wallet consent prompt is currently active so
/// HandCash stays raised as the dominant top window until the user responds.
pub fn set_prompt_window_dominant(dominant: bool) {
    PROMPT_DOMINANT.store(dominant, Ordering::Release);
    apply_window_dominance(is_window_dominant());
}

/// Pop HandCash up as the dominant window when a bridge request arrives while locked
/// (debounced for concurrent startup bursts).
pub fn focus_app_window_for_unlock() {
    UNLOCK_DOMINANT.store(true, Ordering::Release);
    let now = now_unix_ms();
    let prev = LAST_UNLOCK_FOCUS_MS.load(Ordering::Acquire);
    let should_focus = prev == 0 || now.saturating_sub(prev) >= UNLOCK_FOCUS_DEBOUNCE_MS;
    if should_focus {
        LAST_UNLOCK_FOCUS_MS.store(now, Ordering::Release);
        apply_window_dominance(true);
        focus_app_window();
    }
}

/// Release locked-bridge window dominance after unlock (unless a consent prompt is open).
pub fn release_unlock_window_dominance() {
    let was_unlock_dominant = UNLOCK_DOMINANT.swap(false, Ordering::AcqRel);
    LAST_UNLOCK_FOCUS_MS.store(0, Ordering::Release);
    if was_unlock_dominant && !PROMPT_DOMINANT.load(Ordering::Acquire) {
        apply_window_dominance(false);
    }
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
        let gen = DOMINANT_GEN.load(Ordering::Acquire);
        raise_linux_compositor_window(None, gen);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HyprClientInfo {
    address: String,
    workspace_id: i64,
    floating: bool,
    pinned: bool,
}

#[cfg(any(test, target_os = "linux"))]
fn parse_hypr_active_workspace_id(json_str: &str) -> Option<i64> {
    let v: serde_json::Value = serde_json::from_str(json_str).ok()?;
    v.get("id")?.as_i64()
}

#[cfg(any(test, target_os = "linux"))]
fn parse_hypr_client_for_pid(json_str: &str, pid: u32) -> Option<HyprClientInfo> {
    let arr: Vec<serde_json::Value> = serde_json::from_str(json_str).ok()?;
    let mut fallback: Option<HyprClientInfo> = None;
    for item in arr {
        if item.get("pid").and_then(|v| v.as_u64()) != Some(u64::from(pid)) {
            continue;
        }
        let Some(address) = item.get("address").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
        else {
            continue;
        };
        let workspace_id = item
            .get("workspace")
            .and_then(|w| w.get("id"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let floating = item.get("floating").and_then(|v| v.as_bool()).unwrap_or(false);
        let pinned = item.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
        let info = HyprClientInfo {
            address: address.to_string(),
            workspace_id,
            floating,
            pinned,
        };
        let is_handcash = item
            .get("class")
            .and_then(|v| v.as_str())
            .is_some_and(|c| c.eq_ignore_ascii_case("handcash"));
        if is_handcash {
            return Some(info);
        }
        if fallback.is_none() {
            fallback = Some(info);
        }
    }
    fallback
}

/// Build a single atomic `hyprctl --batch` command that pulls HandCash onto the
/// active workspace (if floating or hidden in a special workspace), focuses it,
/// raises its z-order to the top, and pins it while dominant so nothing covers it.
#[cfg(any(test, target_os = "linux"))]
fn build_hyprland_raise_batch(
    pid: u32,
    client: Option<&HyprClientInfo>,
    active_ws_id: Option<i64>,
    dominant: bool,
) -> (String, bool) {
    let target = match client {
        Some(c) => format!("address:{}", c.address),
        None => format!("pid:{pid}"),
    };
    let mut cmds: Vec<String> = Vec::with_capacity(5);
    if let (Some(c), Some(aws)) = (client, active_ws_id) {
        if aws > 0 && c.workspace_id != aws && (c.floating || c.workspace_id < 0) {
            cmds.push(format!("dispatch movetoworkspacesilent {aws},{target}"));
        }
    }
    cmds.push(format!("dispatch focuswindow {target}"));
    cmds.push(format!("dispatch alterzorder top,{target}"));
    cmds.push("dispatch bringactivetotop".to_string());
    let mut pinned_by_us = false;
    if dominant && client.is_some_and(|c| c.floating && !c.pinned) {
        cmds.push(format!("dispatch pin {target}"));
        pinned_by_us = true;
    }
    (cmds.join(" ; "), pinned_by_us)
}

#[cfg(all(target_os = "linux", not(test)))]
fn run_hyprctl_stdout(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("hyprctl")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// Build a Hyprland 0.57+ Lua script executed via `hyprctl eval` that pulls HandCash
/// onto the active workspace (if floating or hidden in a special workspace), focuses it,
/// raises its z-order to the top, and pins it while dominant so nothing covers it.
#[cfg(any(test, target_os = "linux"))]
fn build_hyprland_raise_lua(
    pid: u32,
    client: Option<&HyprClientInfo>,
    active_ws_id: Option<i64>,
    dominant: bool,
) -> (String, bool) {
    let target = match client {
        Some(c) => format!("address:{}", c.address),
        None => format!("pid:{pid}"),
    };
    let mut cmds: Vec<String> = Vec::with_capacity(5);
    if let (Some(c), Some(aws)) = (client, active_ws_id) {
        if aws > 0 && c.workspace_id != aws && (c.floating || c.workspace_id < 0) {
            cmds.push(format!(
                "hl.dispatch(hl.dsp.window.move({{workspace=\"{aws}\",window=\"{target}\",silent=true}}))"
            ));
        }
    }
    cmds.push(format!(
        "hl.dispatch(hl.dsp.focus({{window=\"{target}\"}}))"
    ));
    cmds.push(format!(
        "hl.dispatch(hl.dsp.window.alter_zorder({{position=\"top\",window=\"{target}\"}}))"
    ));
    cmds.push("hl.dispatch(hl.dsp.window.bring_to_top())".to_string());
    let mut pinned_by_us = false;
    if dominant && client.is_some_and(|c| c.floating && !c.pinned) {
        cmds.push(format!(
            "hl.dispatch(hl.dsp.window.pin({{window=\"{target}\"}}))"
        ));
        pinned_by_us = true;
    }
    (cmds.join(" ; "), pinned_by_us)
}

#[cfg(all(target_os = "linux", not(test)))]
fn run_hyprctl_eval(lua: &str) -> bool {
    std::process::Command::new("hyprctl")
        .args(["eval", lua])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(all(target_os = "linux", not(test)))]
fn run_hyprctl_batch(batch: &str) {
    let _ = std::process::Command::new("hyprctl")
        .args(["--batch", batch])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(all(target_os = "linux", not(test)))]
fn run_hyprctl_raise(lua: &str, legacy_batch: &str) {
    // Hyprland 0.57+ replaced string `dispatch` syntax with Lua `hl.dispatch(...)`.
    // Try `hyprctl eval` first; fall back to legacy `--batch` on older Hyprland (< 0.57).
    if !run_hyprctl_eval(lua) {
        run_hyprctl_batch(legacy_batch);
    }
}

#[cfg(all(target_os = "linux", not(test)))]
fn raise_linux_compositor_window(dominant: Option<bool>, gen: u64) {
    let pid = std::process::id();
    // Wayland compositors like Hyprland (Omarchy) often treat unauthenticated
    // xdg_activation_v1 requests as urgency-only; dispatch compositor focus,
    // workspace pull, top z-order, and temporary pin on a background thread so
    // incoming prompts reliably pop up as the dominant window.
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        if dominant.is_none() {
            let now = now_unix_ms();
            let prev = LAST_HYPR_RAISE_MS.load(Ordering::Acquire);
            if prev != 0 && now.saturating_sub(prev) < 80 {
                return;
            }
        }
        let _ = std::thread::Builder::new()
            .name("hc-focus-hypr".into())
            .spawn(move || {
                let hypr_mutex = HYPR_LOCK.get_or_init(|| Mutex::new(()));
                if dominant == Some(false) {
                    let _guard = hypr_mutex.lock().unwrap_or_else(|e| e.into_inner());
                    if HYPR_PINNED_BY_US.swap(false, Ordering::AcqRel) {
                        if let Some(clients_json) = run_hyprctl_stdout(&["-j", "clients"]) {
                            if let Some(client) = parse_hypr_client_for_pid(&clients_json, pid) {
                                if client.pinned {
                                    let lua = format!(
                                        "hl.dispatch(hl.dsp.window.pin({{window=\"address:{}\"}}))",
                                        client.address
                                    );
                                    let batch = format!("dispatch pin address:{}", client.address);
                                    run_hyprctl_raise(&lua, &batch);
                                }
                            }
                        }
                    }
                    return;
                }
                let (client, want_dominant) = {
                    let _guard = hypr_mutex.lock().unwrap_or_else(|e| e.into_inner());
                    LAST_HYPR_RAISE_MS.store(now_unix_ms(), Ordering::Release);
                    let active_ws = run_hyprctl_stdout(&["-j", "activeworkspace"])
                        .and_then(|s| parse_hypr_active_workspace_id(&s));
                    let client = run_hyprctl_stdout(&["-j", "clients"])
                        .and_then(|s| parse_hypr_client_for_pid(&s, pid));
                    let want_dominant = dominant.unwrap_or(false);
                    let (lua, _) =
                        build_hyprland_raise_lua(pid, client.as_ref(), active_ws, want_dominant);
                    let (batch, pinned_by_us) =
                        build_hyprland_raise_batch(pid, client.as_ref(), active_ws, want_dominant);
                    if pinned_by_us {
                        HYPR_PINNED_BY_US.store(true, Ordering::Release);
                    }
                    run_hyprctl_raise(&lua, &batch);
                    (client, want_dominant)
                };
                // Guard against late browser focus-steal right after sending an HTTP request.
                if want_dominant {
                    std::thread::sleep(Duration::from_millis(250));
                    if DOMINANT_GEN.load(Ordering::Acquire) == gen && is_window_dominant() {
                        let _guard = hypr_mutex.lock().unwrap_or_else(|e| e.into_inner());
                        let still_active = run_hyprctl_stdout(&["-j", "activewindow"])
                            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                            .and_then(|v| v.get("pid").and_then(|p| p.as_u64()))
                            == Some(u64::from(pid));
                        if !still_active {
                            let target = match client.as_ref() {
                                Some(c) => format!("address:{}", c.address),
                                None => format!("pid:{pid}"),
                            };
                            let re_raise_lua = format!(
                                "hl.dispatch(hl.dsp.focus({{window=\"{target}\"}})) ; hl.dispatch(hl.dsp.window.alter_zorder({{position=\"top\",window=\"{target}\"}})) ; hl.dispatch(hl.dsp.window.bring_to_top())"
                            );
                            let re_raise = format!(
                                "dispatch focuswindow {target} ; dispatch alterzorder top,{target} ; dispatch bringactivetotop"
                            );
                            run_hyprctl_raise(&re_raise_lua, &re_raise);
                        }
                    }
                }
            });
        return;
    }
    if dominant == Some(false) {
        return;
    }
    if std::env::var_os("SWAYSOCK").is_some() {
        let _ = std::thread::Builder::new()
            .name("hc-focus-sway".into())
            .spawn(move || {
                let _ = std::process::Command::new("swaymsg")
                    .args([&format!("[pid={pid}] move workspace current; [pid={pid}] focus")])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            });
        return;
    }
    if std::env::var_os("DISPLAY").is_some() {
        let _ = std::thread::Builder::new()
            .name("hc-focus-x11".into())
            .spawn(move || {
                let _ = std::process::Command::new("xdotool")
                    .args(["search", "--pid", &pid.to_string(), "windowactivate", "--sync"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            });
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
static PERSISTENT_CLIPBOARD: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();

#[cfg(target_os = "linux")]
fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

#[cfg(target_os = "linux")]
fn write_linux_cli_clipboard(cmd: &str, args: &[&str], text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{cmd} unavailable: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("{cmd} write failed: {e}"))?;
    }
    let status = child
        .wait()
        .map_err(|e| format!("{cmd} wait failed: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd} exited with {status}"))
    }
}

#[cfg(target_os = "linux")]
fn write_wayland_clipboard(text: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    if text.is_empty() {
        let status = Command::new("wl-copy")
            .arg("--clear")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("wl-copy unavailable: {e}"))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("wl-copy --clear exited with {status}"))
        };
    }
    write_linux_cli_clipboard("wl-copy", &[], text)
}

#[cfg(target_os = "linux")]
fn read_wayland_clipboard() -> Result<String, String> {
    use std::process::{Command, Stdio};
    let out = Command::new("wl-paste")
        .arg("--no-newline")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("wl-paste unavailable: {e}"))?;
    if out.status.success() {
        return String::from_utf8(out.stdout)
            .map_err(|e| format!("wl-paste utf8 error: {e}"));
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("No selection") || stderr.contains("Nothing is copied") {
        return Ok(String::new());
    }
    Err(format!("wl-paste failed: {}", stderr.trim()))
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn with_persistent_arboard<T>(
    f: impl Fn(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
) -> Result<T, String> {
    let mut guard = PERSISTENT_CLIPBOARD
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(
            arboard::Clipboard::new().map_err(|e| format!("Clipboard unavailable: {e}"))?,
        );
    }
    let Some(clipboard) = guard.as_mut() else {
        return Err("Clipboard unavailable".to_string());
    };
    match f(clipboard) {
        Ok(v) => Ok(v),
        Err(_) => {
            let mut fresh =
                arboard::Clipboard::new().map_err(|e| format!("Clipboard unavailable: {e}"))?;
            let res = f(&mut fresh).map_err(|e| format!("Clipboard operation failed: {e}"));
            *guard = Some(fresh);
            res
        }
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
    #[cfg(target_os = "linux")]
    {
        // On Wayland, dropping a transient arboard::Clipboard immediately destroys
        // the selection offer. Pipe via wl-copy (stdin only, never CLI args) so
        // wl-copy serves the selection reliably across focus/process changes.
        if is_wayland_session() && write_wayland_clipboard(text).is_ok() {
            if !text.is_empty() {
                crate::sound::play(crate::sound::WalletSound::Copy);
            }
            return Ok(());
        }
        if with_persistent_arboard(|cb| cb.set_text(text.to_string())).is_ok() {
            if !text.is_empty() {
                crate::sound::play(crate::sound::WalletSound::Copy);
            }
            return Ok(());
        }
        if write_linux_cli_clipboard("xclip", &["-selection", "clipboard"], text).is_ok()
            || write_linux_cli_clipboard("xsel", &["--clipboard", "--input"], text).is_ok()
        {
            if !text.is_empty() {
                crate::sound::play(crate::sound::WalletSound::Copy);
            }
            return Ok(());
        }
        return Err("Failed to copy to clipboard.".into());
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let res = with_persistent_arboard(|cb| cb.set_text(text.to_string()));
        if res.is_ok() && !text.is_empty() {
            crate::sound::play(crate::sound::WalletSound::Copy);
        }
        res
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        if let Some(cb) = handcash_platform::registered_clipboard() {
            return cb.copy_text(text);
        }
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
    // `wl-paste --no-newline` strips a single trailing LF, so match that digest too
    // when the copied secret (e.g. a `.env` snippet) ends with `\n`.
    let expected_digest_no_nl = text
        .strip_suffix('\n')
        .map(|s| handcash_primitives::encoding::sha256(s.as_bytes()));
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
                let cur_digest = handcash_primitives::encoding::sha256(current.as_bytes());
                if cur_digest == expected_digest || expected_digest_no_nl == Some(cur_digest) {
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
    #[cfg(target_os = "linux")]
    {
        if is_wayland_session() {
            if let Ok(val) = read_wayland_clipboard() {
                return Ok(val);
            }
        }
        with_persistent_arboard(|cb| cb.get_text())
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        with_persistent_arboard(|cb| cb.get_text())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        if let Some(cb) = handcash_platform::registered_clipboard() {
            return cb.read_text();
        }
        Err("Clipboard is not available on this platform".into())
    }
}

/// Bridges HandCash's Wayland-safe platform clipboard into `aeon-native` so
/// keyboard `Ctrl+C` / `Ctrl+V` inside native inputs persist on Linux/Wayland.
#[cfg(feature = "aeon")]
pub struct PlatformClipboardProvider;

#[cfg(feature = "aeon")]
impl aeon_native::ClipboardProvider for PlatformClipboardProvider {
    fn read_text(&self) -> Option<String> {
        read_clipboard_text().ok().filter(|s| !s.is_empty())
    }

    fn write_text(&self, text: &str) -> bool {
        copy_to_clipboard(text).is_ok()
    }
}

/// True when this platform can launch external URLs in the system browser.
pub fn can_open_external_url() -> bool {
    if cfg!(any(target_os = "linux", target_os = "macos", target_os = "windows")) {
        true
    } else {
        handcash_platform::registered_external_launcher().is_some()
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
        handcash_platform::registered_external_launcher()
            .ok_or_else(|| "Opening external URLs is not available on this platform".to_string())?
            .open_url(url)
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
        handcash_platform::registered_file_dialogs()?.pick_file(filter_name, extensions)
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
        handcash_platform::registered_file_dialogs()?.save_file(
            default_name,
            filter_name,
            extensions,
        )
    }
}

/// Open an async native file picker dialog (returns `None` when cancelled or unsupported on mobile).
///
/// Uses `rfd::AsyncFileDialog` so the main UI event loop (Wayland/X11/macOS/Windows) stays
/// responsive while the OS file dialog is open.
pub async fn pick_file_async(filter_name: Option<&str>, extensions: &[&str]) -> Option<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let mut dialog = rfd::AsyncFileDialog::new();
        if let Some(name) = filter_name {
            if !extensions.is_empty() {
                dialog = dialog.add_filter(name, extensions);
            }
        }
        let handle = dialog.pick_file().await?;
        Some(handle.path().to_path_buf())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let dialogs = handcash_platform::registered_file_dialogs()?;
        let owned_filter = filter_name.map(str::to_string);
        let owned_exts: Vec<String> = extensions.iter().map(|s| (*s).to_string()).collect();
        tokio::task::spawn_blocking(move || {
            let ext_refs: Vec<&str> = owned_exts.iter().map(String::as_str).collect();
            dialogs.pick_file(owned_filter.as_deref(), &ext_refs)
        })
        .await
        .ok()
        .flatten()
    }
}

/// Open an async native save-file dialog (returns `None` when cancelled or unsupported on mobile).
///
/// Uses `rfd::AsyncFileDialog` so the main UI event loop stays responsive while the dialog is open.
pub async fn save_file_async(
    default_name: &str,
    filter_name: Option<&str>,
    extensions: &[&str],
) -> Option<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let mut dialog = rfd::AsyncFileDialog::new().set_file_name(default_name);
        if let Some(name) = filter_name {
            if !extensions.is_empty() {
                dialog = dialog.add_filter(name, extensions);
            }
        }
        let handle = dialog.save_file().await?;
        Some(handle.path().to_path_buf())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let dialogs = handcash_platform::registered_file_dialogs()?;
        let owned_name = default_name.to_string();
        let owned_filter = filter_name.map(str::to_string);
        let owned_exts: Vec<String> = extensions.iter().map(|s| (*s).to_string()).collect();
        tokio::task::spawn_blocking(move || {
            let ext_refs: Vec<&str> = owned_exts.iter().map(String::as_str).collect();
            dialogs.save_file(&owned_name, owned_filter.as_deref(), &ext_refs)
        })
        .await
        .ok()
        .flatten()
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
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

    #[test]
    fn hyprland_client_parser_prefers_handcash_class_for_matching_pid() {
        let clients = r#"[
            {"address":"0xaaa","pid":4242,"class":"handcash-webview","workspace":{"id":2},"floating":true,"pinned":false},
            {"address":"0xbbb","pid":4242,"class":"handcash","workspace":{"id":2},"floating":true,"pinned":false},
            {"address":"0xccc","pid":9999,"class":"chromium","workspace":{"id":1},"floating":true,"pinned":false}
        ]"#;
        let parsed = parse_hypr_client_for_pid(clients, 4242).expect("handcash client");
        assert_eq!(parsed.address, "0xbbb");
        assert_eq!(parsed.workspace_id, 2);
        assert!(parsed.floating);
        assert!(!parsed.pinned);
        assert_eq!(parse_hypr_active_workspace_id(r#"{"id":1,"name":"1"}"#), Some(1));
    }

    #[test]
    fn hyprland_raise_batch_pulls_cross_workspace_and_pins_floating_when_dominant() {
        let client = HyprClientInfo {
            address: "0xbbb".into(),
            workspace_id: 3,
            floating: true,
            pinned: false,
        };
        let (batch, pinned) = build_hyprland_raise_batch(4242, Some(&client), Some(1), true);
        assert!(pinned);
        assert_eq!(
            batch,
            "dispatch movetoworkspacesilent 1,address:0xbbb ; dispatch focuswindow address:0xbbb ; dispatch alterzorder top,address:0xbbb ; dispatch bringactivetotop ; dispatch pin address:0xbbb"
        );
    }

    #[test]
    fn hyprland_raise_batch_preserves_existing_pin_and_pulls_special_workspace() {
        let already_pinned = HyprClientInfo {
            address: "0x111".into(),
            workspace_id: 1,
            floating: true,
            pinned: true,
        };
        let (batch1, pinned1) = build_hyprland_raise_batch(10, Some(&already_pinned), Some(1), true);
        assert!(!pinned1, "must not toggle pin when user already pinned window");
        assert!(!batch1.contains("dispatch pin"));
        assert!(!batch1.contains("movetoworkspacesilent"));

        let special_tiled = HyprClientInfo {
            address: "0x222".into(),
            workspace_id: -98,
            floating: false,
            pinned: false,
        };
        let (batch2, pinned2) = build_hyprland_raise_batch(10, Some(&special_tiled), Some(1), true);
        assert!(!pinned2, "must not pin a tiled window");
        assert!(batch2.contains("dispatch movetoworkspacesilent 1,address:0x222"));
        assert!(batch2.contains("dispatch focuswindow address:0x222"));
        assert!(batch2.contains("dispatch alterzorder top,address:0x222"));
    }

    #[test]
    fn hyprland_raise_lua_uses_v57_dispatchers() {
        let client = HyprClientInfo {
            address: "0xbbb".into(),
            workspace_id: 3,
            floating: true,
            pinned: false,
        };
        let (lua, pinned) = build_hyprland_raise_lua(4242, Some(&client), Some(1), true);
        assert!(pinned);
        assert_eq!(
            lua,
            "hl.dispatch(hl.dsp.window.move({workspace=\"1\",window=\"address:0xbbb\",silent=true})) ; hl.dispatch(hl.dsp.focus({window=\"address:0xbbb\"})) ; hl.dispatch(hl.dsp.window.alter_zorder({position=\"top\",window=\"address:0xbbb\"})) ; hl.dispatch(hl.dsp.window.bring_to_top()) ; hl.dispatch(hl.dsp.window.pin({window=\"address:0xbbb\"}))"
        );

        let (lua_unpinned, pinned2) = build_hyprland_raise_lua(4242, None, Some(1), false);
        assert!(!pinned2);
        assert_eq!(
            lua_unpinned,
            "hl.dispatch(hl.dsp.focus({window=\"pid:4242\"})) ; hl.dispatch(hl.dsp.window.alter_zorder({position=\"top\",window=\"pid:4242\"})) ; hl.dispatch(hl.dsp.window.bring_to_top())"
        );
    }

    #[test]
    fn unlock_and_prompt_dominance_hooks_track_lifecycle() {
        let focus_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dominant_events = Arc::new(Mutex::new(Vec::<bool>::new()));
        let fc = Arc::clone(&focus_calls);
        let de = Arc::clone(&dominant_events);
        set_focus_window_hook(Some(Arc::new(move || {
            fc.fetch_add(1, Ordering::SeqCst);
        })));
        set_window_dominant_hook(Some(Arc::new(move |d| {
            de.lock().unwrap().push(d);
        })));
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                PROMPT_DOMINANT.store(false, Ordering::Release);
                UNLOCK_DOMINANT.store(false, Ordering::Release);
                LAST_UNLOCK_FOCUS_MS.store(0, Ordering::Release);
                set_focus_window_hook(None);
                set_window_dominant_hook(None);
            }
        }
        let _guard = ResetGuard;

        LAST_UNLOCK_FOCUS_MS.store(0, Ordering::Release);
        focus_app_window_for_unlock();
        focus_app_window_for_unlock(); // debounced burst
        assert_eq!(focus_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*dominant_events.lock().unwrap(), vec![true]);

        // Prompt opens while unlock dominant; releasing unlock must keep dominance until prompt closes.
        set_prompt_window_dominant(true);
        release_unlock_window_dominance();
        assert!(is_window_dominant());
        set_prompt_window_dominant(false);
        assert!(!is_window_dominant());
        assert_eq!(dominant_events.lock().unwrap().last().copied(), Some(false));
    }

    #[test]
    fn secret_clipboard_clears_trailing_newline_stripped_env_payload() {
        let _lock = CLIPBOARD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_test_clipboard(None);
            }
        }
        let _reset = Reset;
        set_test_clipboard(Some(String::new()));
        let env_secret = "SERVER_PRIVATE_KEY=1111\nBSV_NETWORK=main\n";
        copy_secret_to_clipboard_with_ttl(env_secret, Duration::from_millis(25)).unwrap();
        // Simulate wl-paste --no-newline returning the clipboard without its trailing LF.
        set_test_clipboard(Some(env_secret.strip_suffix('\n').unwrap().to_string()));
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(get_test_clipboard().as_deref(), Some(""));
    }
}
