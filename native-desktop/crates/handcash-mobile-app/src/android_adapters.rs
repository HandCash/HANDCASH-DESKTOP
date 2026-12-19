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
use handcash_platform::{DeviceAuth, DeviceAuthStatus, KeychainSealer};
use handcash_shell::seal::{register_seal_key_provider, SealKeyProvider, SEALED_PREFIX};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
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
}
