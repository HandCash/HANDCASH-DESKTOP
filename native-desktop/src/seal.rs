//! Vault seal: AES-256-GCM with a key held in the OS credential store.
//! Prefix matches Mac thin shell (`sealed:native:v1:`) — keys are per-machine.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
#[cfg(not(target_os = "android"))]
use keyring::Entry;
use rand::rngs::OsRng;
use rand::RngCore;
#[cfg(test)]
use std::cell::Cell;
use std::sync::{Arc, OnceLock, RwLock};
use zeroize::Zeroizing;

pub const SEALED_PREFIX: &str = "sealed:native:v1:";
const SERVICE: &str = "io.handcash.desktop.thin-shell";
const ACCOUNT: &str = "vault-aes-key-v1";

/// Host-supplied OS credential store provider (e.g. Android Keystore JNI adapter).
/// Implementations MUST store the 32-byte key non-extractably or wrapped under a
/// device-local hardware-backed key and never overwrite an existing key during unseal.
pub trait SealKeyProvider: Send + Sync {
    fn load_existing_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String>;
    fn load_or_create_key(&self) -> Result<Zeroizing<[u8; 32]>, String>;
}

fn provider_slot() -> &'static RwLock<Option<Arc<dyn SealKeyProvider>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<dyn SealKeyProvider>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Register a platform seal key provider (used by Android/iOS mobile FFI hosts).
pub fn register_seal_key_provider(provider: Arc<dyn SealKeyProvider>) {
    if let Ok(mut guard) = provider_slot().write() {
        *guard = Some(provider);
    }
}

/// Remove any registered platform seal key provider.
pub fn clear_seal_key_provider() {
    if let Ok(mut guard) = provider_slot().write() {
        *guard = None;
    }
}

fn active_provider() -> Option<Arc<dyn SealKeyProvider>> {
    provider_slot().read().ok().and_then(|g| g.clone())
}

/// Process-lifetime cache for the desktop OS keyring seal key.
/// Avoids redundant macOS Keychain lookups (a single vault save previously triggered
/// up to a dozen `get_password` reads, re-prompting whenever the user clicked "Allow").
/// Never used when a custom `SealKeyProvider` or `TEST_OVERRIDE` is active.
fn cached_os_key_slot() -> &'static RwLock<Option<Zeroizing<[u8; 32]>>> {
    static CACHE: OnceLock<RwLock<Option<Zeroizing<[u8; 32]>>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(None))
}

#[cfg(not(target_os = "android"))]
fn read_os_key_uncached() -> Result<Option<Zeroizing<[u8; 32]>>, String> {
    let entry = Entry::new(SERVICE, ACCOUNT).map_err(|e| e.to_string())?;
    match entry.get_password() {
        Ok(existing) => {
            let existing = Zeroizing::new(existing);
            let bytes = Zeroizing::new(B64.decode(existing.as_bytes()).map_err(|e| e.to_string())?);
            if bytes.len() != 32 {
                return Err("stored seal key has wrong length".into());
            }
            let mut out = Zeroizing::new([0u8; 32]);
            out.copy_from_slice(&bytes);
            Ok(Some(out))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("OS credential store unavailable: {e}")),
    }
}

fn cache_os_key(key: &Zeroizing<[u8; 32]>) {
    if let Ok(mut guard) = cached_os_key_slot().write() {
        *guard = Some(key.clone());
    }
}

#[cfg(test)]
pub(crate) fn clear_cached_os_key_for_test() {
    if let Ok(mut guard) = cached_os_key_slot().write() {
        *guard = None;
    }
}

/// Test-only thread-local override so unit tests never touch the real OS keyring or race each other.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum TestSealOverride {
    Key([u8; 32]),
    Unavailable,
}

#[cfg(test)]
thread_local! {
    static TEST_OVERRIDE: Cell<Option<TestSealOverride>> = const { Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_test_override<F, R>(mode: TestSealOverride, f: F) -> R
where
    F: FnOnce() -> R,
{
    let prev = TEST_OVERRIDE.with(|slot| slot.replace(Some(mode)));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    TEST_OVERRIDE.with(|slot| slot.set(prev));
    match res {
        Ok(v) => v,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

pub fn is_available() -> bool {
    load_or_create_key().is_ok()
}

pub fn is_sealed(value: &str) -> bool {
    value.starts_with(SEALED_PREFIX)
}

pub fn seal(plain: &str) -> Result<String, String> {
    let key = load_or_create_key()?;
    let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|e| e.to_string())?;
    drop(key);
    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, plain.as_bytes())
        .map_err(|e| format!("seal failed: {e}"))?;
    let mut packed = Vec::with_capacity(12 + ct.len());
    packed.extend_from_slice(&nonce_bytes);
    packed.extend_from_slice(&ct);
    Ok(format!("{}{}", SEALED_PREFIX, B64.encode(packed)))
}

pub fn unseal(value: &str) -> Result<String, String> {
    if !is_sealed(value) {
        return Ok(value.to_string());
    }
    // Never create or overwrite the OS keyring entry while attempting to unseal an existing vault.
    let key = load_existing_key()?
        .ok_or_else(|| "Wallet vault seal key is missing from OS keychain.".to_string())?;
    let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|e| e.to_string())?;
    drop(key);
    let raw = B64
        .decode(&value.as_bytes()[SEALED_PREFIX.len()..])
        .map_err(|e| format!("bad sealed blob: {e}"))?;
    if raw.len() < 13 {
        return Err("sealed blob too short".into());
    }
    let (nonce_bytes, ct) = raw.split_at(12);
    let nonce = Nonce::from_slice(nonce_bytes);
    let pt = Zeroizing::new(
        cipher
            .decrypt(nonce, ct)
            .map_err(|_| "Could not decrypt wallet vault from OS keychain.".to_string())?,
    );
    String::from_utf8(pt.to_vec()).map_err(|_| "vault utf8 decode failed".into())
}

/// Read an existing key from the OS keyring without ever creating or overwriting it.
/// Returns `Ok(None)` strictly on `keyring::Error::NoEntry`; all other errors fail closed.
fn load_existing_key() -> Result<Option<Zeroizing<[u8; 32]>>, String> {
    #[cfg(test)]
    if let Some(mode) = TEST_OVERRIDE.with(|slot| slot.get()) {
        return match mode {
            TestSealOverride::Key(k) => Ok(Some(Zeroizing::new(k))),
            TestSealOverride::Unavailable => {
                Err("OS credential store unavailable (test override)".into())
            }
        };
    }
    if let Some(provider) = active_provider() {
        return provider.load_existing_key();
    }
    #[cfg(not(target_os = "android"))]
    {
        if let Ok(guard) = cached_os_key_slot().read() {
            if let Some(cached) = guard.as_ref() {
                return Ok(Some(cached.clone()));
            }
        }
        let loaded = read_os_key_uncached()?;
        if let Some(ref key) = loaded {
            cache_os_key(key);
        }
        Ok(loaded)
    }
    #[cfg(target_os = "android")]
    {
        Err("OS credential store requires Android Keystore adapter".into())
    }
}

fn load_or_create_key() -> Result<Zeroizing<[u8; 32]>, String> {
    #[cfg(test)]
    if let Some(mode) = TEST_OVERRIDE.with(|slot| slot.get()) {
        return match mode {
            TestSealOverride::Key(k) => Ok(Zeroizing::new(k)),
            TestSealOverride::Unavailable => {
                Err("OS credential store unavailable (test override)".into())
            }
        };
    }
    if let Some(provider) = active_provider() {
        return provider.load_or_create_key();
    }
    if let Some(existing) = load_existing_key()? {
        return Ok(existing);
    }
    #[cfg(not(target_os = "android"))]
    {
        let entry = Entry::new(SERVICE, ACCOUNT).map_err(|e| e.to_string())?;
        let mut key = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut *key);
        let encoded = Zeroizing::new(B64.encode(*key));
        entry
            .set_password(&encoded)
            .map_err(|e| format!("OS credential store unavailable: {e}"))?;
        match read_os_key_uncached()? {
            Some(readback) if *readback == *key => {
                cache_os_key(&key);
                Ok(key)
            }
            _ => Err("OS credential store did not persist seal key".into()),
        }
    }
    #[cfg(target_os = "android")]
    {
        Err("OS credential store requires Android Keystore adapter".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MemoryKeyProvider {
        key: Mutex<Option<[u8; 32]>>,
        fail: bool,
    }

    impl SealKeyProvider for MemoryKeyProvider {
        fn load_existing_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
            if self.fail {
                return Err("keystore unavailable".into());
            }
            Ok(self.key.lock().unwrap().map(Zeroizing::new))
        }

        fn load_or_create_key(&self) -> Result<Zeroizing<[u8; 32]>, String> {
            if self.fail {
                return Err("keystore unavailable".into());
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

    #[test]
    fn seal_round_trip() {
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        with_test_override(TestSealOverride::Key(key), || {
            let sealed = seal("hello-vault").expect("seal");
            assert!(is_sealed(&sealed));
            assert_eq!(unseal(&sealed).expect("unseal"), "hello-vault");
        });
    }

    #[test]
    fn pluggable_provider_round_trip_and_fail_closed_unseal() {
        let provider = Arc::new(MemoryKeyProvider {
            key: Mutex::new(None),
            fail: false,
        });
        register_seal_key_provider(provider.clone());

        // Unsealing with no existing key must fail closed and never create a key.
        let bogus = format!("{SEALED_PREFIX}AAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        assert!(unseal(&bogus).is_err());
        assert!(provider.key.lock().unwrap().is_none());

        // Sealing creates the key once and unseal recovers plaintext.
        let sealed = seal("mobile-vault-json").expect("seal via provider");
        assert!(is_sealed(&sealed));
        assert_eq!(unseal(&sealed).expect("unseal via provider"), "mobile-vault-json");

        // Unavailable provider fails closed on both seal and unseal.
        register_seal_key_provider(Arc::new(MemoryKeyProvider {
            key: Mutex::new(None),
            fail: true,
        }));
        assert!(seal("x").is_err());
        assert!(unseal(&sealed).is_err());

        clear_seal_key_provider();
    }

    #[test]
    fn cached_os_key_is_used_and_isolated_from_overrides() {
        clear_cached_os_key_for_test();
        clear_seal_key_provider();

        let cached = Zeroizing::new([0xAB; 32]);
        cache_os_key(&cached);

        // Cached key serves seal/unseal without hitting OS keyring again.
        let sealed = seal("cached-vault").expect("seal from cache");
        assert_eq!(unseal(&sealed).expect("unseal from cache"), "cached-vault");

        // Test override takes precedence over cached OS key.
        with_test_override(TestSealOverride::Unavailable, || {
            assert!(seal("x").is_err());
            assert!(unseal(&sealed).is_err());
        });

        clear_cached_os_key_for_test();
    }
}
