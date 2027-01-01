// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Android Phase 2 platform adapters for `handcash-mobile-app`.
//!
//! Preserves exact upgrade continuity with `HANDCASH-MOBILE`:
//! - Vault sealing (`AndroidKeychainSealer`) uses a non-auth-bound Android Keystore
//!   AES-256-GCM wrapping key (`handcash_vault_seal_v1`, `SharedPreferences("handcash_vault_seal")`)
//!   with the `sealed:native:v1:` envelope format shared with `handcash_shell::seal`.
//!   Unseal never creates or overwrites a key when missing (fail-closed).
//! - Device unlock (`AndroidDeviceAuth`) delegates to `BiometricPrompt` + Android Keystore
//!   preserving `SharedPreferences("handcash_device_auth")` and aliases
//!   `handcash_device_unlock_v3` (fallback `v2`, `v1`).

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use handcash_platform::{Clipboard, DeviceAuth, DeviceAuthStatus, ExternalLauncher, FileDialogs, KeychainSealer};
use handcash_shell::seal::{register_seal_key_provider, SealKeyProvider, SEALED_PREFIX};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use zeroize::Zeroizing;

/// Android Keystore alias for the non-auth-bound vault seal wrapping key (matches `HandCashRustPlugin.java`).
pub const ANDROID_VAULT_SEAL_KEY_ALIAS: &str = "handcash_vault_seal_v1";
/// Android `SharedPreferences` file storing the wrapped vault seal key.
pub const ANDROID_VAULT_SEAL_PREFS: &str = "handcash_vault_seal";

/// Android `SharedPreferences` file preserving existing Capacitor `DeviceAuthPlugin` enrollment.
pub const ANDROID_DEVICE_AUTH_PREFS: &str = "handcash_device_auth";
/// Primary Android Keystore alias for biometric/device-credential DEK unlock (matches `DeviceAuthPlugin.java`).
pub const ANDROID_DEVICE_AUTH_KEY_ALIAS: &str = "handcash_device_unlock_v3";
/// Legacy fallback Android Keystore aliases preserved for in-place upgrades.
pub const ANDROID_DEVICE_AUTH_KEY_ALIASES_LEGACY: &[&str] = &[
    "handcash_device_unlock_v2",
    "handcash_device_unlock_v1",
];

/// `KeychainSealer` backed by a pluggable [`SealKeyProvider`] (Android Keystore JNI on device).
///
/// Uses the exact `sealed:native:v1:<base64(nonce12 || ciphertext || tag16)>` format from
/// `handcash_shell::seal` so vaults sealed by the shell and platform host are interoperable.
pub struct AndroidKeychainSealer {
    provider: Arc<dyn SealKeyProvider>,
}

impl AndroidKeychainSealer {
    pub fn new(provider: Arc<dyn SealKeyProvider>) -> Self {
        Self { provider }
    }

    /// Install the underlying key provider as `handcash_shell::seal`'s active provider so
    /// existing `handcash_shell::seal::{seal, unseal}` calls share the same Keystore key.
    pub fn register_with_shell_seal(&self) {
        register_seal_key_provider(self.provider.clone());
    }

    pub fn provider(&self) -> &Arc<dyn SealKeyProvider> {
        &self.provider
    }
}

impl KeychainSealer for AndroidKeychainSealer {
    fn is_available(&self) -> bool {
        self.provider.load_existing_key().is_ok()
    }

    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let key = self.provider.load_or_create_key()?;
        let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|e| e.to_string())?;
        drop(key);

        let mut nonce_bytes = [0u8; 12];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ct = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| format!("Android Keystore seal failed: {e}"))?;

        let mut packed = Vec::with_capacity(12 + ct.len());
        packed.extend_from_slice(&nonce_bytes);
        packed.extend_from_slice(&ct);
        Ok(format!("{SEALED_PREFIX}{}", B64.encode(packed)).into_bytes())
    }

    fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>, String> {
        let prefix = SEALED_PREFIX.as_bytes();
        if !sealed.starts_with(prefix) {
            return Err("Sealed payload is missing expected sealed:native:v1: prefix".into());
        }
        // Fail closed: never create or overwrite the Keystore key during unseal.
        let key = self
            .provider
            .load_existing_key()?
            .ok_or_else(|| "Android Keystore vault seal key is missing".to_string())?;
        let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|e| e.to_string())?;
        drop(key);

        let raw = B64
            .decode(&sealed[prefix.len()..])
            .map_err(|e| format!("bad sealed blob: {e}"))?;
        if raw.len() < 13 {
            return Err("sealed blob too short".into());
        }
        let (nonce_bytes, ct) = raw.split_at(12);
        let nonce = Nonce::from_slice(nonce_bytes);
        cipher
            .decrypt(nonce, ct)
            .map_err(|_| "Could not decrypt vault blob with Android Keystore key".to_string())
    }
}

/// Raw status returned by the Android `DeviceAuth` bridge (mirrors `DeviceAuthPlugin.java`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawAndroidDeviceAuthStatus {
    pub available: bool,
    pub enrolled: bool,
    #[serde(default)]
    pub strong_box: bool,
    #[serde(default)]
    pub hardware_backed: bool,
    #[serde(default)]
    pub label: Option<String>,
}

/// Low-level Android `DeviceAuth` bridge implemented by JNI on device and mocks in unit tests.
pub trait DeviceAuthBackend: Send + Sync {
    fn raw_status(&self) -> Result<RawAndroidDeviceAuthStatus, String>;
    fn enroll(&self, secret: &[u8], prompt: &str) -> Result<(), String>;
    fn unlock(&self, prompt: &str) -> Result<Vec<u8>, String>;
    fn clear(&self) -> Result<(), String>;
}

/// `DeviceAuth` implementation preserving `HANDCASH-MOBILE`'s Keystore/BiometricPrompt contract.
pub struct AndroidDeviceAuth {
    backend: Arc<dyn DeviceAuthBackend>,
}

impl AndroidDeviceAuth {
    pub fn new(backend: Arc<dyn DeviceAuthBackend>) -> Self {
        Self { backend }
    }
}

impl DeviceAuth for AndroidDeviceAuth {
    fn status(&self) -> DeviceAuthStatus {
        let Ok(raw) = self.backend.raw_status() else {
            return DeviceAuthStatus::default();
        };
        let enrolled = raw.available && raw.enrolled;
        let strongbox_backed = raw.strong_box;
        let hardware_backed = raw.hardware_backed || strongbox_backed;
        let label = raw
            .label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if strongbox_backed {
                    "Fingerprint / device lock".to_string()
                } else {
                    "Device unlock".to_string()
                }
            });
        DeviceAuthStatus {
            available: raw.available,
            enrolled,
            hardware_backed,
            strongbox_backed,
            biometry_label: Some(label),
        }
    }

    fn enroll(&self, secret: &[u8], prompt: &str) -> Result<(), String> {
        if secret.is_empty() {
            return Err("Unlock material required".into());
        }
        let st = self.status();
        if !st.available {
            return Err("Device unlock is not available on this device".into());
        }
        let reason = if prompt.trim().is_empty() {
            "Enable device unlock"
        } else {
            prompt
        };
        self.backend.enroll(secret, reason)
    }

    fn unlock(&self, prompt: &str) -> Result<Vec<u8>, String> {
        let st = self.status();
        if !st.available {
            return Err("Device unlock is not available".into());
        }
        if !st.enrolled {
            return Err("Device unlock is not enabled".into());
        }
        let reason = if prompt.trim().is_empty() {
            "Unlock HandCash"
        } else {
            prompt
        };
        let secret = Zeroizing::new(self.backend.unlock(reason)?);
        if secret.is_empty() {
            return Err("No unlock material returned".into());
        }
        Ok(secret.to_vec())
    }

    fn clear(&self) -> Result<(), String> {
        self.backend.clear()
    }
}

/// Low-level Android clipboard bridge implemented by JNI on device and mocks in unit tests.
pub trait ClipboardBackend: Send + Sync {
    fn set_text(&self, text: &str) -> Result<(), String>;
    fn get_text(&self) -> Result<String, String>;
}

/// `Clipboard` implementation delegating to Android `ClipboardManager` via JNI.
pub struct AndroidClipboard {
    backend: Arc<dyn ClipboardBackend>,
}

impl AndroidClipboard {
    pub fn new(backend: Arc<dyn ClipboardBackend>) -> Self {
        Self { backend }
    }
}

impl Clipboard for AndroidClipboard {
    fn copy_text(&self, text: &str) -> Result<(), String> {
        self.backend.set_text(text)
    }

    fn read_text(&self) -> Result<String, String> {
        self.backend.get_text()
    }
}

/// Low-level Android external URL launcher bridge implemented by JNI on device and mocks in unit tests.
pub trait ExternalLauncherBackend: Send + Sync {
    fn open_url(&self, url: &str) -> Result<(), String>;
}

/// `ExternalLauncher` implementation delegating to Android `Intent.ACTION_VIEW` via JNI.
pub struct AndroidExternalLauncher {
    backend: Arc<dyn ExternalLauncherBackend>,
}

impl AndroidExternalLauncher {
    pub fn new(backend: Arc<dyn ExternalLauncherBackend>) -> Self {
        Self { backend }
    }
}

impl ExternalLauncher for AndroidExternalLauncher {
    fn open_url(&self, url: &str) -> Result<(), String> {
        self.backend.open_url(url)
    }
}

/// Low-level Android soft-keyboard bridge implemented by JNI on device and mocks in unit tests.
pub trait SoftKeyboardBackend: Send + Sync {
    fn show(&self, input_type: &str, multiline: bool);
    fn hide(&self);
}

/// `aeon_native::SoftKeyboardProvider` delegating to Android `InputMethodManager` via JNI.
pub struct AndroidSoftKeyboard {
    backend: Arc<dyn SoftKeyboardBackend>,
}

impl AndroidSoftKeyboard {
    pub fn new(backend: Arc<dyn SoftKeyboardBackend>) -> Self {
        Self { backend }
    }
}

fn input_type_hint_str(hint: aeon_native::InputTypeHint) -> &'static str {
    match hint {
        aeon_native::InputTypeHint::Text => "text",
        aeon_native::InputTypeHint::Password => "password",
        aeon_native::InputTypeHint::Number => "number",
        aeon_native::InputTypeHint::Decimal => "decimal",
        aeon_native::InputTypeHint::Email => "email",
        aeon_native::InputTypeHint::Uri => "uri",
        aeon_native::InputTypeHint::Tel => "tel",
        aeon_native::InputTypeHint::Search => "search",
        aeon_native::InputTypeHint::Multiline => "multiline",
    }
}

impl aeon_native::SoftKeyboardProvider for AndroidSoftKeyboard {
    fn show(&self, request: aeon_native::SoftKeyboardRequest) {
        self.backend
            .show(input_type_hint_str(request.input_type), request.multiline);
    }

    fn hide(&self) {
        self.backend.hide();
    }
}

/// Low-level Android SAF file-picker bridge implemented by JNI on device and mocks in unit tests.
pub trait FilePickerBackend: Send + Sync {
    fn pick_file(&self, filter_name: Option<&str>, extensions: &[&str]) -> Option<PathBuf>;
}

/// `FileDialogs` implementation delegating `pick_file` to Android SAF `ACTION_OPEN_DOCUMENT`.
/// `save_file` returns `None` until an explicit write-back API exists for `content://` URIs.
pub struct AndroidFileDialogs {
    backend: Arc<dyn FilePickerBackend>,
}

impl AndroidFileDialogs {
    pub fn new(backend: Arc<dyn FilePickerBackend>) -> Self {
        Self { backend }
    }
}

impl FileDialogs for AndroidFileDialogs {
    fn pick_file(&self, filter_name: Option<&str>, extensions: &[&str]) -> Option<PathBuf> {
        self.backend.pick_file(filter_name, extensions)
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

/// Low-level Android sound-effect bridge implemented by JNI on device and mocks in unit tests.
pub trait SoundBackend: Send + Sync {
    fn play_wav(&self, slug: &str, wav_bytes: &[u8]);
}

/// Plays synthesized wallet SFX via Android `SoundPool` on `HandCashActivity`.
pub struct AndroidSoundPlayer {
    backend: Arc<dyn SoundBackend>,
}

impl AndroidSoundPlayer {
    pub fn new(backend: Arc<dyn SoundBackend>) -> Self {
        Self { backend }
    }

    pub fn play(&self, slug: &str, wav_bytes: &[u8]) {
        if slug.is_empty() || wav_bytes.is_empty() {
            return;
        }
        self.backend.play_wav(slug, wav_bytes);
    }
}

#[cfg(target_os = "android")]
pub mod jni_bridge {
    use super::*;
    use jni::objects::{GlobalRef, JByteArray, JValue};
    use jni::JavaVM;

    /// Calls `byte[] getOrCreateVaultSealKey(boolean createIfMissing)` on the Android host object.
    pub struct JniSealKeyProvider {
        vm: JavaVM,
        host_ref: GlobalRef,
    }

    impl JniSealKeyProvider {
        pub fn new(vm: JavaVM, host_ref: GlobalRef) -> Self {
            Self { vm, host_ref }
        }

        fn fetch_key(&self, create_if_missing: bool) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
            let mut env = self
                .vm
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let val = env
                .call_method(
                    self.host_ref.as_obj(),
                    "getOrCreateVaultSealKey",
                    "(Z)[B",
                    &[JValue::Bool(if create_if_missing { 1 } else { 0 })],
                )
                .map_err(|e| format!("Android Keystore JNI call failed: {e}"))?;
            let obj = val
                .l()
                .map_err(|e| format!("Android Keystore JNI return error: {e}"))?;
            if obj.is_null() {
                return Ok(None);
            }
            let bytes = env
                .convert_byte_array(JByteArray::from(obj))
                .map_err(|e| format!("Android Keystore byte array read failed: {e}"))?;
            if bytes.len() != 32 {
                return Err("Android Keystore seal key has wrong length".into());
            }
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&bytes);
            Ok(Some(key))
        }
    }

    impl SealKeyProvider for JniSealKeyProvider {
        fn load_existing_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
            self.fetch_key(false)
        }

        fn load_or_create_key(&self) -> Result<Zeroizing<[u8; 32]>, String> {
            self.fetch_key(true)?
                .ok_or_else(|| "Android Keystore did not return a vault seal key".to_string())
        }
    }

    /// Calls `DeviceAuth` bridge methods on the Android host `AppCompatActivity`/`GameActivity`.
    ///
    /// Expected Java/Kotlin signatures:
    /// - `String deviceAuthStatusJson()`
    /// - `String deviceAuthEnroll(byte[] secret, String reason)` (returns `null` on success, error message otherwise)
    /// - `byte[] deviceAuthUnlock(String reason)` (returns `null` on failure/cancel)
    /// - `void deviceAuthClear()`
    pub struct JniDeviceAuthBackend {
        vm: JavaVM,
        host_ref: GlobalRef,
    }

    impl JniDeviceAuthBackend {
        pub fn new(vm: JavaVM, host_ref: GlobalRef) -> Self {
            Self { vm, host_ref }
        }
    }

    impl DeviceAuthBackend for JniDeviceAuthBackend {
        fn raw_status(&self) -> Result<RawAndroidDeviceAuthStatus, String> {
            let mut env = self
                .vm
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let val = env
                .call_method(
                    self.host_ref.as_obj(),
                    "deviceAuthStatusJson",
                    "()Ljava/lang/String;",
                    &[],
                )
                .map_err(|e| format!("deviceAuthStatusJson JNI call failed: {e}"))?;
            let obj = val
                .l()
                .map_err(|e| format!("deviceAuthStatusJson return error: {e}"))?;
            if obj.is_null() {
                return Err("deviceAuthStatusJson returned null".into());
            }
            let json: String = env
                .get_string(&obj.into())
                .map_err(|e| format!("deviceAuthStatusJson string read failed: {e}"))?
                .into();
            serde_json::from_str(&json)
                .map_err(|e| format!("deviceAuthStatusJson parse failed: {e}"))
        }

        fn enroll(&self, secret: &[u8], prompt: &str) -> Result<(), String> {
            let mut env = self
                .vm
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jsecret = env
                .byte_array_from_slice(secret)
                .map_err(|e| format!("deviceAuthEnroll byte array alloc failed: {e}"))?;
            let jprompt = env
                .new_string(prompt)
                .map_err(|e| format!("deviceAuthEnroll prompt alloc failed: {e}"))?;
            let val = env
                .call_method(
                    self.host_ref.as_obj(),
                    "deviceAuthEnroll",
                    "([BLjava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&jsecret), JValue::Object(&jprompt)],
                )
                .map_err(|e| format!("deviceAuthEnroll JNI call failed: {e}"))?;
            let obj = val
                .l()
                .map_err(|e| format!("deviceAuthEnroll return error: {e}"))?;
            if obj.is_null() {
                return Ok(());
            }
            let err_msg: String = env
                .get_string(&obj.into())
                .map_err(|e| format!("deviceAuthEnroll error read failed: {e}"))?
                .into();
            Err(err_msg)
        }

        fn unlock(&self, prompt: &str) -> Result<Vec<u8>, String> {
            let mut env = self
                .vm
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jprompt = env
                .new_string(prompt)
                .map_err(|e| format!("deviceAuthUnlock prompt alloc failed: {e}"))?;
            let val = env
                .call_method(
                    self.host_ref.as_obj(),
                    "deviceAuthUnlock",
                    "(Ljava/lang/String;)[B",
                    &[JValue::Object(&jprompt)],
                )
                .map_err(|e| format!("deviceAuthUnlock JNI call failed: {e}"))?;
            let obj = val
                .l()
                .map_err(|e| format!("deviceAuthUnlock return error: {e}"))?;
            if obj.is_null() {
                return Err("Device unlock cancelled or failed".into());
            }
            env.convert_byte_array(JByteArray::from(obj))
                .map_err(|e| format!("deviceAuthUnlock byte array read failed: {e}"))
        }

        fn clear(&self) -> Result<(), String> {
            let mut env = self
                .vm
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            env.call_method(self.host_ref.as_obj(), "deviceAuthClear", "()V", &[])
                .map_err(|e| format!("deviceAuthClear JNI call failed: {e}"))?;
            Ok(())
        }
    }

    /// Calls `clipboardSetText(String)` and `clipboardGetText()` on `HandCashActivity`.
    pub struct JniClipboardBackend {
        vm: JavaVM,
        host_ref: GlobalRef,
    }

    impl JniClipboardBackend {
        pub fn new(vm: JavaVM, host_ref: GlobalRef) -> Self {
            Self { vm, host_ref }
        }
    }

    impl ClipboardBackend for JniClipboardBackend {
        fn set_text(&self, text: &str) -> Result<(), String> {
            let mut env = self
                .vm
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jtext = env
                .new_string(text)
                .map_err(|e| format!("clipboardSetText string alloc failed: {e}"))?;
            let val = env
                .call_method(
                    self.host_ref.as_obj(),
                    "clipboardSetText",
                    "(Ljava/lang/String;)Z",
                    &[JValue::Object(&jtext)],
                )
                .map_err(|e| format!("clipboardSetText JNI call failed: {e}"))?;
            if val.z().unwrap_or(false) {
                Ok(())
            } else {
                Err("Android clipboard write failed".into())
            }
        }

        fn get_text(&self) -> Result<String, String> {
            let mut env = self
                .vm
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let val = env
                .call_method(
                    self.host_ref.as_obj(),
                    "clipboardGetText",
                    "()Ljava/lang/String;",
                    &[],
                )
                .map_err(|e| format!("clipboardGetText JNI call failed: {e}"))?;
            let obj = val
                .l()
                .map_err(|e| format!("clipboardGetText return error: {e}"))?;
            if obj.is_null() {
                return Ok(String::new());
            }
            let s: String = env
                .get_string(&obj.into())
                .map_err(|e| format!("clipboardGetText string read failed: {e}"))?
                .into();
            Ok(s)
        }
    }

    /// Calls `openExternalUrl(String)Z` on `HandCashActivity`.
    pub struct JniExternalLauncherBackend {
        vm: JavaVM,
        host_ref: GlobalRef,
    }

    impl JniExternalLauncherBackend {
        pub fn new(vm: JavaVM, host_ref: GlobalRef) -> Self {
            Self { vm, host_ref }
        }
    }

    impl ExternalLauncherBackend for JniExternalLauncherBackend {
        fn open_url(&self, url: &str) -> Result<(), String> {
            let mut env = self
                .vm
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jurl = env
                .new_string(url)
                .map_err(|e| format!("openExternalUrl string alloc failed: {e}"))?;
            let val = match env.call_method(
                self.host_ref.as_obj(),
                "openExternalUrl",
                "(Ljava/lang/String;)Z",
                &[JValue::Object(&jurl)],
            ) {
                Ok(v) => v,
                Err(e) => {
                    if env.exception_check().unwrap_or(false) {
                        let _ = env.exception_clear();
                    }
                    return Err(format!("openExternalUrl JNI call failed: {e}"));
                }
            };
            if val.z().unwrap_or(false) {
                Ok(())
            } else {
                Err("Android could not open URL".into())
            }
        }
    }

    /// Calls `showSoftInput(String, boolean)` and `hideSoftInput()` on `HandCashActivity`.
    pub struct JniSoftKeyboardBackend {
        vm: JavaVM,
        host_ref: GlobalRef,
    }

    impl JniSoftKeyboardBackend {
        pub fn new(vm: JavaVM, host_ref: GlobalRef) -> Self {
            Self { vm, host_ref }
        }
    }

    impl SoftKeyboardBackend for JniSoftKeyboardBackend {
        fn show(&self, input_type: &str, multiline: bool) {
            let Ok(mut env) = self.vm.attach_current_thread() else {
                return;
            };
            let Ok(jtype) = env.new_string(input_type) else {
                return;
            };
            let _ = env.call_method(
                self.host_ref.as_obj(),
                "showSoftInput",
                "(Ljava/lang/String;Z)V",
                &[JValue::Object(&jtype), JValue::Bool(if multiline { 1 } else { 0 })],
            );
        }

        fn hide(&self) {
            let Ok(mut env) = self.vm.attach_current_thread() else {
                return;
            };
            let _ = env.call_method(self.host_ref.as_obj(), "hideSoftInput", "()V", &[]);
        }
    }

    /// Calls `pickFile(String, String[])` on `HandCashActivity` (SAF `ACTION_OPEN_DOCUMENT`).
    pub struct JniFilePickerBackend {
        vm: JavaVM,
        host_ref: GlobalRef,
    }

    impl JniFilePickerBackend {
        pub fn new(vm: JavaVM, host_ref: GlobalRef) -> Self {
            Self { vm, host_ref }
        }
    }

    impl FilePickerBackend for JniFilePickerBackend {
        fn pick_file(&self, filter_name: Option<&str>, extensions: &[&str]) -> Option<PathBuf> {
            let mut env = self.vm.attach_current_thread().ok()?;
            let jfilter = match filter_name {
                Some(name) => env.new_string(name).ok()?.into(),
                None => jni::objects::JObject::null(),
            };
            let string_class = env.find_class("java/lang/String").ok()?;
            let jexts = env
                .new_object_array(extensions.len() as i32, string_class, jni::objects::JObject::null())
                .ok()?;
            for (i, ext) in extensions.iter().enumerate() {
                let s = env.new_string(*ext).ok()?;
                env.set_object_array_element(&jexts, i as i32, s).ok()?;
            }
            let val = env
                .call_method(
                    self.host_ref.as_obj(),
                    "pickFile",
                    "(Ljava/lang/String;[Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&jfilter), JValue::Object(&jexts.into())],
                )
                .ok()?;
            let obj = val.l().ok()?;
            if obj.is_null() {
                return None;
            }
            let path_str: String = env.get_string(&obj.into()).ok()?.into();
            if path_str.is_empty() {
                None
            } else {
                Some(PathBuf::from(path_str))
            }
        }
    }
    /// Calls `playSfx(String slug, byte[] wavBytes)` on `HandCashActivity` (`SoundPool`).
    pub struct JniSoundBackend {
        vm: JavaVM,
        host_ref: GlobalRef,
    }

    impl JniSoundBackend {
        pub fn new(vm: JavaVM, host_ref: GlobalRef) -> Self {
            Self { vm, host_ref }
        }
    }

    impl SoundBackend for JniSoundBackend {
        fn play_wav(&self, slug: &str, wav_bytes: &[u8]) {
            let Ok(mut env) = self.vm.attach_current_thread() else {
                return;
            };
            let Ok(jslug) = env.new_string(slug) else {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                return;
            };
            let Ok(jwav) = env.byte_array_from_slice(wav_bytes) else {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                return;
            };
            let res = env.call_method(
                self.host_ref.as_obj(),
                "playSfx",
                "(Ljava/lang/String;[B)V",
                &[JValue::Object(&jslug), JValue::Object(&jwav)],
            );
            if res.is_err() || env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MemorySealProvider {
        key: Mutex<Option<[u8; 32]>>,
        fail: bool,
    }

    impl SealKeyProvider for MemorySealProvider {
        fn load_existing_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
            if self.fail {
                return Err("Android Keystore unavailable".into());
            }
            Ok(self.key.lock().unwrap().map(Zeroizing::new))
        }

        fn load_or_create_key(&self) -> Result<Zeroizing<[u8; 32]>, String> {
            if self.fail {
                return Err("Android Keystore unavailable".into());
            }
            let mut g = self.key.lock().unwrap();
            if let Some(k) = *g {
                return Ok(Zeroizing::new(k));
            }
            let mut fresh = [0u8; 32];
            OsRng.fill_bytes(&mut fresh);
            *g = Some(fresh);
            Ok(Zeroizing::new(fresh))
        }
    }

    #[derive(Default)]
    struct MockDeviceAuthBackend {
        available: bool,
        strong_box: bool,
        secret: Mutex<Option<Vec<u8>>>,
        return_empty_on_unlock: bool,
    }

    impl DeviceAuthBackend for MockDeviceAuthBackend {
        fn raw_status(&self) -> Result<RawAndroidDeviceAuthStatus, String> {
            Ok(RawAndroidDeviceAuthStatus {
                available: self.available,
                enrolled: self.secret.lock().unwrap().is_some(),
                strong_box: self.strong_box,
                hardware_backed: self.strong_box,
                label: None,
            })
        }

        fn enroll(&self, secret: &[u8], _prompt: &str) -> Result<(), String> {
            *self.secret.lock().unwrap() = Some(secret.to_vec());
            Ok(())
        }

        fn unlock(&self, _prompt: &str) -> Result<Vec<u8>, String> {
            if self.return_empty_on_unlock {
                return Ok(Vec::new());
            }
            self.secret
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "not enrolled".into())
        }

        fn clear(&self) -> Result<(), String> {
            *self.secret.lock().unwrap() = None;
            Ok(())
        }
    }

    #[test]
    fn android_keychain_sealer_round_trip_and_fail_closed() {
        let provider = Arc::new(MemorySealProvider {
            key: Mutex::new(None),
            fail: false,
        });
        let sealer = AndroidKeychainSealer::new(provider.clone());
        assert!(sealer.is_available());

        // Unsealing with no existing key must fail closed and never create a key.
        let bogus = format!("{SEALED_PREFIX}AAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        assert!(sealer.unseal(bogus.as_bytes()).is_err());
        assert!(provider.key.lock().unwrap().is_none());

        // Non-prefixed data is rejected (never silently passed through).
        assert!(sealer.unseal(b"plain-json").is_err());

        // Seal creates the key once and produces the exact sealed:native:v1: format.
        let sealed = sealer.seal(br#"{"vault":1}"#).expect("seal");
        assert!(sealed.starts_with(SEALED_PREFIX.as_bytes()));
        assert_eq!(sealer.unseal(&sealed).expect("unseal"), br#"{"vault":1}"#);

        // Tampered ciphertext is rejected.
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(sealer.unseal(&tampered).is_err());

        // Cross-compatibility with handcash_shell::seal::unseal via registered provider.
        sealer.register_with_shell_seal();
        let shell_plain = handcash_shell::seal::unseal(std::str::from_utf8(&sealed).unwrap())
            .expect("shell unseal");
        assert_eq!(shell_plain, r#"{"vault":1}"#);
        handcash_shell::seal::clear_seal_key_provider();

        // Unavailable Keystore fails closed on is_available, seal, and unseal.
        let unavailable = AndroidKeychainSealer::new(Arc::new(MemorySealProvider {
            key: Mutex::new(None),
            fail: true,
        }));
        assert!(!unavailable.is_available());
        assert!(unavailable.seal(b"secret").is_err());
        assert!(unavailable.unseal(&sealed).is_err());
    }

    #[test]
    fn android_device_auth_preserves_contract_and_fails_closed() {
        // Unavailable device fails closed.
        let unavailable = AndroidDeviceAuth::new(Arc::new(MockDeviceAuthBackend {
            available: false,
            ..Default::default()
        }));
        assert!(!unavailable.status().available);
        assert!(!unavailable.status().enrolled);
        assert!(unavailable.enroll(b"dek-32-bytes", "Enable").is_err());
        assert!(unavailable.unlock("Unlock").is_err());

        // StrongBox-backed available device.
        let auth = AndroidDeviceAuth::new(Arc::new(MockDeviceAuthBackend {
            available: true,
            strong_box: true,
            ..Default::default()
        }));
        let st = auth.status();
        assert!(st.available);
        assert!(!st.enrolled);
        assert!(st.strongbox_backed);
        assert!(st.hardware_backed);
        assert_eq!(st.biometry_label.as_deref(), Some("Fingerprint / device lock"));

        // Empty secret rejected; unlock before enroll rejected.
        assert!(auth.enroll(b"", "Enable").is_err());
        assert!(auth.unlock("Unlock").is_err());

        // Enroll + unlock round-trip + idempotent clear.
        auth.enroll(b"vault-dek-v1", "Enable HandCash unlock")
            .expect("enroll");
        assert!(auth.status().enrolled);
        assert_eq!(auth.unlock("Unlock HandCash").expect("unlock"), b"vault-dek-v1");
        auth.clear().expect("clear");
        auth.clear().expect("idempotent clear");
        assert!(!auth.status().enrolled);

        // Empty secret returned by backend fails closed.
        let bad_backend = Arc::new(MockDeviceAuthBackend {
            available: true,
            strong_box: false,
            secret: Mutex::new(Some(b"dek".to_vec())),
            return_empty_on_unlock: true,
        });
        let bad_auth = AndroidDeviceAuth::new(bad_backend);
        assert_eq!(bad_auth.status().biometry_label.as_deref(), Some("Device unlock"));
        assert!(bad_auth.unlock("Unlock").is_err());
    }

    #[test]
    fn android_clipboard_keyboard_and_file_picker_adapters() {
        use aeon_native::{InputTypeHint, SoftKeyboardProvider, SoftKeyboardRequest};
        use handcash_platform::Clipboard;

        struct MockClip(Mutex<String>);
        impl ClipboardBackend for MockClip {
            fn set_text(&self, text: &str) -> Result<(), String> {
                *self.0.lock().unwrap() = text.to_string();
                Ok(())
            }
            fn get_text(&self) -> Result<String, String> {
                Ok(self.0.lock().unwrap().clone())
            }
        }

        let clip = AndroidClipboard::new(Arc::new(MockClip(Mutex::new(String::new()))));
        clip.copy_text("1BoatSLRHtKNngkdXEeobR76b53LETtpyT").expect("copy");
        assert_eq!(
            clip.read_text().expect("read"),
            "1BoatSLRHtKNngkdXEeobR76b53LETtpyT"
        );
        clip.copy_text("").expect("clear");
        assert_eq!(clip.read_text().expect("read empty"), "");

        struct MockKb(Mutex<Vec<String>>);
        impl SoftKeyboardBackend for MockKb {
            fn show(&self, input_type: &str, multiline: bool) {
                self.0.lock().unwrap().push(format!("show:{input_type}:{multiline}"));
            }
            fn hide(&self) {
                self.0.lock().unwrap().push("hide".to_string());
            }
        }

        let kb_log = Arc::new(MockKb(Mutex::new(Vec::new())));
        let kb = AndroidSoftKeyboard::new(kb_log.clone());
        kb.show(SoftKeyboardRequest {
            target: aeon_native::NodeId::default(),
            input_type: InputTypeHint::Decimal,
            cursor_rect: None,
            multiline: false,
        });
        kb.hide();
        assert_eq!(
            *kb_log.0.lock().unwrap(),
            vec!["show:decimal:false", "hide"]
        );

        struct MockPicker;
        impl FilePickerBackend for MockPicker {
            fn pick_file(&self, _filter_name: Option<&str>, extensions: &[&str]) -> Option<PathBuf> {
                extensions.first().map(|e| PathBuf::from(format!("/cache/test.{e}")))
            }
        }
        let dialogs = AndroidFileDialogs::new(Arc::new(MockPicker));
        assert_eq!(
            dialogs.pick_file(Some("Images"), &["png"]),
            Some(PathBuf::from("/cache/test.png"))
        );
        assert_eq!(dialogs.save_file("out.png", Some("Images"), &["png"]), None);

        struct MockSound(Mutex<Vec<(String, usize)>>);
        impl SoundBackend for MockSound {
            fn play_wav(&self, slug: &str, wav_bytes: &[u8]) {
                self.0.lock().unwrap().push((slug.to_string(), wav_bytes.len()));
            }
        }
        let sound_log = Arc::new(MockSound(Mutex::new(Vec::new())));
        let sfx = AndroidSoundPlayer::new(sound_log.clone());
        sfx.play("", b"RIFF");
        sfx.play("soft", b"");
        sfx.play("soft", b"RIFFWAVE");
        assert_eq!(*sound_log.0.lock().unwrap(), vec![("soft".to_string(), 8)]);

        struct MockLauncher(Mutex<Vec<String>>);
        impl ExternalLauncherBackend for MockLauncher {
            fn open_url(&self, url: &str) -> Result<(), String> {
                if url.starts_with("https://") {
                    self.0.lock().unwrap().push(url.to_string());
                    Ok(())
                } else {
                    Err("unsupported".into())
                }
            }
        }
        let launch_log = Arc::new(MockLauncher(Mutex::new(Vec::new())));
        let launcher = AndroidExternalLauncher::new(launch_log.clone());
        launcher.open_url("https://handcash.io/migrate").expect("launch");
        assert!(launcher.open_url("javascript:alert(1)").is_err());
        assert_eq!(
            *launch_log.0.lock().unwrap(),
            vec!["https://handcash.io/migrate".to_string()]
        );
    }
}
