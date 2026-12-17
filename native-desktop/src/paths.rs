//! Shared user-data path resolution for native-desktop host services
//! (logs, BRC-39 archive, call recordings, app browser storage, sidecar).
//!
//! Note: `durable.rs` keeps its own `ProjectDirs` path (`thin-shell/durable`)
//! untouched so existing user vaults remain accessible across upgrades.

use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

/// Explicit OS-supplied directory roots injected by mobile hosts (Android/iOS)
/// so Rust reuses Capacitor's exact existing storage directories on upgrade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MobilePathOverrides {
    pub user_data_dir: PathBuf,
    pub durable_dir: PathBuf,
    pub brc39_archive_dir: PathBuf,
}

fn overrides_slot() -> &'static RwLock<Option<MobilePathOverrides>> {
    static SLOT: OnceLock<RwLock<Option<MobilePathOverrides>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Install process-wide mobile directory overrides (no-op on Desktop unless called).
pub fn set_mobile_paths(overrides: MobilePathOverrides) {
    if let Ok(mut guard) = overrides_slot().write() {
        *guard = Some(overrides);
    }
}

/// Clear mobile directory overrides (primarily for tests).
pub fn clear_mobile_paths() {
    if let Ok(mut guard) = overrides_slot().write() {
        *guard = None;
    }
}

/// Explicit durable store directory when injected by a mobile host.
pub fn durable_dir_override() -> Option<PathBuf> {
    overrides_slot()
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|o| o.durable_dir.clone()))
}

/// Root directory for the local BRC-39 snapshot archive.
pub fn brc39_archive_dir() -> PathBuf {
    if let Ok(guard) = overrides_slot().read() {
        if let Some(ref o) = *guard {
            return o.brc39_archive_dir.clone();
        }
    }
    user_data_dir().join("brc39-archive")
}

/// Root user-data directory matching `electron/bridgeSidecar.ts`:
/// mobile override if injected, else `HANDCASH_USER_DATA` if set, otherwise:
/// - Windows: `%APPDATA%\HandCashDesktopNative`
/// - Linux: `$XDG_CONFIG_HOME/HandCashDesktopNative` or `~/.config/HandCashDesktopNative`
pub fn user_data_dir() -> PathBuf {
    if let Ok(guard) = overrides_slot().read() {
        if let Some(ref o) = *guard {
            return o.user_data_dir.clone();
        }
    }
    if let Ok(raw) = std::env::var("HANDCASH_USER_DATA") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("HandCashDesktopNative");
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join("Library/Application Support/HandCashDesktopNative");
        }
    }

    #[cfg(target_os = "android")]
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join("HandCashDesktopNative");
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("HandCashDesktopNative");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".config")
                    .join("HandCashDesktopNative");
            }
        }
    }

    if let Some(dirs) = directories::ProjectDirs::from("io", "handcash", "HandCashDesktopNative") {
        return dirs.config_dir().to_path_buf();
    }

    std::env::temp_dir().join("HandCashDesktopNative")
}

/// True when running from a packaged release bundle rather than Vite dev mode.
pub fn is_packaged() -> bool {
    if std::env::var_os("HANDCASH_UI_ROOT").is_some() {
        return true;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("app").join("index.html").is_file() {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_path_overrides_redirect_all_roots_and_clear_cleanly() {
        clear_mobile_paths();
        assert!(durable_dir_override().is_none());
        let base = std::env::temp_dir().join("hc-mobile-paths-test");
        set_mobile_paths(MobilePathOverrides {
            user_data_dir: base.clone(),
            durable_dir: base.join("durable"),
            brc39_archive_dir: base.join("no_backup").join("brc39-archive"),
        });
        assert_eq!(user_data_dir(), base);
        assert_eq!(durable_dir_override(), Some(base.join("durable")));
        assert_eq!(brc39_archive_dir(), base.join("no_backup").join("brc39-archive"));
        clear_mobile_paths();
        assert!(durable_dir_override().is_none());
    }
}
