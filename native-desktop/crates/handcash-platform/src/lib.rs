// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Platform-neutral OS metadata and capability traits shared across
//! Linux, macOS, Windows, Android, and iOS.
//!
//! Desktop implementations (`arboard`, `rfd`, `open`, `keyring`) and Mobile
//! implementations (Android StrongBox/TEE, CameraX, MediaStore, iOS Keychain,
//! Vision, PHPhotoLibrary) implement these traits without pulling desktop-only
//! crates into mobile builds.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

/// Canonical platform identifier shared with Aeon CSS (`data-aeon-platform`),
/// device pairing metadata, and release update checks.
pub const PLATFORM: &str = if cfg!(target_os = "windows") {
    "win32"
} else if cfg!(target_os = "macos") {
    "darwin"
} else if cfg!(target_os = "android") {
    "android"
} else if cfg!(target_os = "ios") {
    "ios"
} else {
    "linux"
};

/// True on desktop targets (Linux, macOS, Windows).
pub const IS_DESKTOP: bool = cfg!(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "windows"
));

/// True on mobile targets (Android, iOS).
pub const IS_MOBILE: bool = cfg!(any(target_os = "android", target_os = "ios"));

/// Human-readable label for the local device in settings and pairing lists.
pub fn local_device_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "This Mac"
    } else if cfg!(target_os = "windows") {
        "This Windows PC"
    } else if cfg!(target_os = "android") {
        "This Android Device"
    } else if cfg!(target_os = "ios") {
        "This iOS Device"
    } else {
        "This Linux PC"
    }
}

/// Short label used in LAN pairing QR payloads.
pub fn short_device_label() -> &'static str {
    match PLATFORM {
        "darwin" => "Mac",
        "win32" => "Windows PC",
        "android" => "Android",
        "ios" => "iOS",
        _ => "Linux PC",
    }
}

/// App-qualified device label used in scan-login handshakes.
pub fn app_device_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "HandCash (macOS)"
    } else if cfg!(target_os = "windows") {
        "HandCash (Windows)"
    } else if cfg!(target_os = "android") {
        "HandCash (Android)"
    } else if cfg!(target_os = "ios") {
        "HandCash (iOS)"
    } else {
        "HandCash (Linux)"
    }
}

/// Platform storage locations. Mobile adapters inject `Context.getFilesDir()/durable`
/// (Android) or `Application Support/durable` (iOS) to preserve existing Capacitor
/// user vaults across upgrades.
pub trait AppPaths: Send + Sync {
    fn user_data_dir(&self) -> PathBuf;
    fn durable_dir(&self) -> PathBuf;
}

/// OS-backed secret sealing (Desktop keyring, Android Keystore, iOS Keychain).
pub trait KeychainSealer: Send + Sync {
    fn is_available(&self) -> bool;
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, String>;
    fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>, String>;
}

/// Hardware-backed biometric / device credential availability.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAuthStatus {
    pub available: bool,
    pub enrolled: bool,
    pub hardware_backed: bool,
    pub strongbox_backed: bool,
    pub biometry_label: Option<String>,
}

/// Device biometric / passcode unlock adapter (Android StrongBox/TEE, iOS Face ID/Touch ID).
pub trait DeviceAuth: Send + Sync {
    fn status(&self) -> DeviceAuthStatus;
    fn enroll(&self, secret: &[u8], prompt: &str) -> Result<(), String>;
    fn unlock(&self, prompt: &str) -> Result<Vec<u8>, String>;
    fn clear(&self) -> Result<(), String>;
}

fn device_auth_slot() -> &'static RwLock<Option<Arc<dyn DeviceAuth>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<dyn DeviceAuth>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Register the host platform's concrete [`DeviceAuth`] adapter (e.g. Android BiometricPrompt
/// or iOS LocalAuthentication) so shared app layers can query and invoke biometric unlock.
pub fn register_device_auth(auth: Arc<dyn DeviceAuth>) {
    if let Ok(mut guard) = device_auth_slot().write() {
        *guard = Some(auth);
    }
}

/// Clear any registered [`DeviceAuth`] adapter (primarily for unit tests).
pub fn clear_registered_device_auth() {
    if let Ok(mut guard) = device_auth_slot().write() {
        *guard = None;
    }
}

/// Return the registered [`DeviceAuth`] adapter, if the host shell wired one.
pub fn registered_device_auth() -> Option<Arc<dyn DeviceAuth>> {
    device_auth_slot().read().ok().and_then(|g| g.clone())
}

/// OS clipboard access.
pub trait Clipboard: Send + Sync {
    fn copy_text(&self, text: &str) -> Result<(), String>;
    fn read_text(&self) -> Result<String, String>;
}

fn clipboard_slot() -> &'static RwLock<Option<Arc<dyn Clipboard>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<dyn Clipboard>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Register the host platform's concrete [`Clipboard`] adapter (e.g. Android `ClipboardManager`
/// or iOS `UIPasteboard`) so shared app layers can read and write the system clipboard.
pub fn register_clipboard(clipboard: Arc<dyn Clipboard>) {
    if let Ok(mut guard) = clipboard_slot().write() {
        *guard = Some(clipboard);
    }
}

/// Clear any registered [`Clipboard`] adapter (primarily for unit tests).
pub fn clear_registered_clipboard() {
    if let Ok(mut guard) = clipboard_slot().write() {
        *guard = None;
    }
}

/// Return the registered [`Clipboard`] adapter, if the host shell wired one.
pub fn registered_clipboard() -> Option<Arc<dyn Clipboard>> {
    clipboard_slot().read().ok().and_then(|g| g.clone())
}

/// Opening external URLs in the system browser.
pub trait ExternalLauncher: Send + Sync {
    fn open_url(&self, url: &str) -> Result<(), String>;
}

fn external_launcher_slot() -> &'static RwLock<Option<Arc<dyn ExternalLauncher>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<dyn ExternalLauncher>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Register the host platform's concrete [`ExternalLauncher`] adapter (e.g. Android
/// `Intent.ACTION_VIEW` or iOS `UIApplication.openURL`) so shared app layers can open links.
pub fn register_external_launcher(launcher: Arc<dyn ExternalLauncher>) {
    if let Ok(mut guard) = external_launcher_slot().write() {
        *guard = Some(launcher);
    }
}

/// Clear any registered [`ExternalLauncher`] adapter (primarily for unit tests).
pub fn clear_registered_external_launcher() {
    if let Ok(mut guard) = external_launcher_slot().write() {
        *guard = None;
    }
}

/// Return the registered [`ExternalLauncher`] adapter, if the host shell wired one.
pub fn registered_external_launcher() -> Option<Arc<dyn ExternalLauncher>> {
    external_launcher_slot().read().ok().and_then(|g| g.clone())
}

/// Native file open/save dialogs (desktop-focused; mobile adapters return `None`).
pub trait FileDialogs: Send + Sync {
    fn pick_file(&self, filter_name: Option<&str>, extensions: &[&str]) -> Option<PathBuf>;
    fn save_file(
        &self,
        default_name: &str,
        filter_name: Option<&str>,
        extensions: &[&str],
    ) -> Option<PathBuf>;
}

fn file_dialogs_slot() -> &'static RwLock<Option<Arc<dyn FileDialogs>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<dyn FileDialogs>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Register the host platform's concrete [`FileDialogs`] adapter (e.g. Android SAF
/// `ACTION_OPEN_DOCUMENT` picker) so shared app layers can open native file pickers.
pub fn register_file_dialogs(dialogs: Arc<dyn FileDialogs>) {
    if let Ok(mut guard) = file_dialogs_slot().write() {
        *guard = Some(dialogs);
    }
}

/// Clear any registered [`FileDialogs`] adapter (primarily for unit tests).
pub fn clear_registered_file_dialogs() {
    if let Ok(mut guard) = file_dialogs_slot().write() {
        *guard = None;
    }
}

/// Return the registered [`FileDialogs`] adapter, if the host shell wired one.
pub fn registered_file_dialogs() -> Option<Arc<dyn FileDialogs>> {
    file_dialogs_slot().read().ok().and_then(|g| g.clone())
}

/// Mobile/OS native share sheet and photo library saving.
pub trait ShareAndMedia: Send + Sync {
    fn share_text(
        &self,
        title: Option<&str>,
        text: &str,
        url: Option<&str>,
    ) -> Result<(), String>;
    fn save_image(&self, bytes: &[u8], mime: &str, filename: &str) -> Result<String, String>;
}

/// Native camera QR code scanner.
pub trait QrScanner: Send + Sync {
    fn is_available(&self) -> bool;
    fn scan_qr(&self) -> Result<Option<String>, String>;
}

/// Fail-closed default adapter used when a platform does not provide a capability.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedPlatform;

impl KeychainSealer for UnsupportedPlatform {
    fn is_available(&self) -> bool {
        false
    }
    fn seal(&self, _plaintext: &[u8]) -> Result<Vec<u8>, String> {
        Err("OS keychain sealing is not available on this platform".into())
    }
    fn unseal(&self, _sealed: &[u8]) -> Result<Vec<u8>, String> {
        Err("OS keychain unsealing is not available on this platform".into())
    }
}

impl DeviceAuth for UnsupportedPlatform {
    fn status(&self) -> DeviceAuthStatus {
        DeviceAuthStatus::default()
    }
    fn enroll(&self, _secret: &[u8], _prompt: &str) -> Result<(), String> {
        Err("Device biometric unlock is not available on this platform".into())
    }
    fn unlock(&self, _prompt: &str) -> Result<Vec<u8>, String> {
        Err("Device biometric unlock is not available on this platform".into())
    }
    fn clear(&self) -> Result<(), String> {
        Ok(())
    }
}

impl Clipboard for UnsupportedPlatform {
    fn copy_text(&self, _text: &str) -> Result<(), String> {
        Err("Clipboard is not available on this platform".into())
    }
    fn read_text(&self) -> Result<String, String> {
        Err("Clipboard is not available on this platform".into())
    }
}

impl ExternalLauncher for UnsupportedPlatform {
    fn open_url(&self, _url: &str) -> Result<(), String> {
        Err("Opening external URLs is not available on this platform".into())
    }
}

impl FileDialogs for UnsupportedPlatform {
    fn pick_file(&self, _filter_name: Option<&str>, _extensions: &[&str]) -> Option<PathBuf> {
        None
    }
    fn save_file(
        &self,
        _default_name: &str,
        _filter_name: Option<&str>,
        _extensions: &[&str],
    ) -> Option<PathBuf> {
        None
    }
}

impl ShareAndMedia for UnsupportedPlatform {
    fn share_text(
        &self,
        _title: Option<&str>,
        _text: &str,
        _url: Option<&str>,
    ) -> Result<(), String> {
        Err("Native share sheet is not available on this platform".into())
    }
    fn save_image(&self, _bytes: &[u8], _mime: &str, _filename: &str) -> Result<String, String> {
        Err("Saving images to photo library is not available on this platform".into())
    }
}

impl QrScanner for UnsupportedPlatform {
    fn is_available(&self) -> bool {
        false
    }
    fn scan_qr(&self) -> Result<Option<String>, String> {
        Err("Camera QR scanning is not available on this platform".into())
    }
}

/// Injected platform capability bundle passed into the shared app/host layer.
#[derive(Clone)]
pub struct PlatformHost {
    pub paths: Arc<dyn AppPaths>,
    pub sealer: Arc<dyn KeychainSealer>,
    pub device_auth: Arc<dyn DeviceAuth>,
    pub clipboard: Arc<dyn Clipboard>,
    pub launcher: Arc<dyn ExternalLauncher>,
    pub file_dialogs: Arc<dyn FileDialogs>,
    pub share_and_media: Arc<dyn ShareAndMedia>,
    pub qr_scanner: Arc<dyn QrScanner>,
}

impl PlatformHost {
    /// Construct a host with explicit `AppPaths` and fail-closed defaults for
    /// optional OS adapters until a target shell wires its native bindings.
    pub fn with_paths(paths: Arc<dyn AppPaths>) -> Self {
        let unsupported = Arc::new(UnsupportedPlatform);
        Self {
            paths,
            sealer: unsupported.clone(),
            device_auth: unsupported.clone(),
            clipboard: unsupported.clone(),
            launcher: unsupported.clone(),
            file_dialogs: unsupported.clone(),
            share_and_media: unsupported.clone(),
            qr_scanner: unsupported,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedPaths(PathBuf);
    impl AppPaths for FixedPaths {
        fn user_data_dir(&self) -> PathBuf {
            self.0.clone()
        }
        fn durable_dir(&self) -> PathBuf {
            self.0.join("durable")
        }
    }

    #[test]
    fn platform_constants_and_labels_are_consistent() {
        assert!(matches!(
            PLATFORM,
            "win32" | "darwin" | "android" | "ios" | "linux"
        ));
        assert_ne!(IS_DESKTOP, IS_MOBILE);
        assert!(!local_device_label().is_empty());
        assert!(!short_device_label().is_empty());
        assert!(app_device_label().starts_with("HandCash ("));
    }

    #[test]
    fn unsupported_defaults_fail_closed() {
        let host = PlatformHost::with_paths(Arc::new(FixedPaths(PathBuf::from("/tmp/hc-test"))));
        assert_eq!(host.paths.user_data_dir(), PathBuf::from("/tmp/hc-test"));
        assert_eq!(host.paths.durable_dir(), PathBuf::from("/tmp/hc-test/durable"));
        assert!(!host.sealer.is_available());
        assert!(host.sealer.seal(b"secret").is_err());
        assert!(host.sealer.unseal(b"sealed").is_err());
        assert!(!host.device_auth.status().available);
        assert!(host.device_auth.enroll(b"k", "unlock").is_err());
        assert!(host.device_auth.unlock("unlock").is_err());
        assert!(host.clipboard.copy_text("hi").is_err());
        assert!(host.clipboard.read_text().is_err());
        assert!(host.launcher.open_url("https://handcash.io").is_err());
        assert!(host.file_dialogs.pick_file(None, &[]).is_none());
        assert!(host.file_dialogs.save_file("a.txt", None, &[]).is_none());
        assert!(host.share_and_media.share_text(None, "hi", None).is_err());
        assert!(host.share_and_media.save_image(&[], "image/png", "a.png").is_err());
        assert!(!host.qr_scanner.is_available());
        assert!(host.qr_scanner.scan_qr().is_err());
    }

    #[test]
    fn register_clipboard_and_file_dialogs_round_trip() {
        struct MemClip;
        impl Clipboard for MemClip {
            fn copy_text(&self, _text: &str) -> Result<(), String> {
                Ok(())
            }
            fn read_text(&self) -> Result<String, String> {
                Ok("pasted".into())
            }
        }
        struct MemDialogs;
        impl FileDialogs for MemDialogs {
            fn pick_file(&self, _filter_name: Option<&str>, _extensions: &[&str]) -> Option<PathBuf> {
                Some(PathBuf::from("/tmp/picked.bin"))
            }
            fn save_file(
                &self,
                _default_name: &str,
                _filter_name: Option<&str>,
                _extensions: &[&str],
            ) -> Option<PathBuf> {
                None
            }
        }
        clear_registered_clipboard();
        clear_registered_file_dialogs();
        clear_registered_external_launcher();
        assert!(registered_clipboard().is_none());
        assert!(registered_file_dialogs().is_none());
        assert!(registered_external_launcher().is_none());
        struct MemLauncher;
        impl ExternalLauncher for MemLauncher {
            fn open_url(&self, url: &str) -> Result<(), String> {
                if url.starts_with("https://") {
                    Ok(())
                } else {
                    Err("unsupported".into())
                }
            }
        }
        register_clipboard(Arc::new(MemClip));
        register_file_dialogs(Arc::new(MemDialogs));
        register_external_launcher(Arc::new(MemLauncher));
        assert_eq!(
            registered_clipboard().unwrap().read_text().unwrap(),
            "pasted"
        );
        assert_eq!(
            registered_file_dialogs().unwrap().pick_file(None, &[]),
            Some(PathBuf::from("/tmp/picked.bin"))
        );
        assert!(registered_external_launcher()
            .unwrap()
            .open_url("https://handcash.io/migrate")
            .is_ok());
        clear_registered_clipboard();
        clear_registered_file_dialogs();
        clear_registered_external_launcher();
    }
}
