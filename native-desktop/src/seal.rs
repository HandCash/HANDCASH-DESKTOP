//! Vault seal: AES-256-GCM with a key held in the OS credential store.
//! Prefix matches Mac thin shell (`sealed:native:v1:`) — keys are per-machine.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
#[cfg(not(target_os = "android"))]
use keyring::Entry;
use rand::RngCore;
#[cfg(test)]
use std::cell::Cell;

pub const SEALED_PREFIX: &str = "sealed:native:v1:";
const SERVICE: &str = "io.handcash.desktop.thin-shell";
const ACCOUNT: &str = "vault-aes-key-v1";

fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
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
    let mut key = load_or_create_key()?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
    zeroize_bytes(&mut key);
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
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
    let mut key = load_existing_key()?
        .ok_or_else(|| "Wallet vault seal key is missing from OS keychain.".to_string())?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
    zeroize_bytes(&mut key);
    let raw = B64
        .decode(&value.as_bytes()[SEALED_PREFIX.len()..])
        .map_err(|e| format!("bad sealed blob: {e}"))?;
    if raw.len() < 13 {
        return Err("sealed blob too short".into());
    }
    let (nonce_bytes, ct) = raw.split_at(12);
    let nonce = Nonce::from_slice(nonce_bytes);
    let pt = cipher
        .decrypt(nonce, ct)
        .map_err(|_| "Could not decrypt wallet vault from OS keychain.".to_string())?;
    String::from_utf8(pt).map_err(|_| "vault utf8 decode failed".into())
}

/// Read an existing key from the OS keyring without ever creating or overwriting it.
/// Returns `Ok(None)` strictly on `keyring::Error::NoEntry`; all other errors fail closed.
fn load_existing_key() -> Result<Option<[u8; 32]>, String> {
    #[cfg(test)]
    if let Some(mode) = TEST_OVERRIDE.with(|slot| slot.get()) {
        return match mode {
            TestSealOverride::Key(k) => Ok(Some(k)),
            TestSealOverride::Unavailable => {
                Err("OS credential store unavailable (test override)".into())
            }
        };
    }
    #[cfg(not(target_os = "android"))]
    {
        let entry = Entry::new(SERVICE, ACCOUNT).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(existing) => {
                let bytes = B64.decode(existing.as_bytes()).map_err(|e| e.to_string())?;
                if bytes.len() != 32 {
                    return Err("stored seal key has wrong length".into());
                }
                let mut out = [0u8; 32];
                out.copy_from_slice(&bytes);
                Ok(Some(out))
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("OS credential store unavailable: {e}")),
        }
    }
    #[cfg(target_os = "android")]
    {
        Err("OS credential store requires Android Keystore adapter".into())
    }
}

fn load_or_create_key() -> Result<[u8; 32], String> {
    if let Some(existing) = load_existing_key()? {
        return Ok(existing);
    }
    #[cfg(not(target_os = "android"))]
    {
        let entry = Entry::new(SERVICE, ACCOUNT).map_err(|e| e.to_string())?;
        let mut key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut key);
        entry
            .set_password(&B64.encode(key))
            .map_err(|e| format!("OS credential store unavailable: {e}"))?;
        match load_existing_key()? {
            Some(readback) if readback == key => Ok(key),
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

    #[test]
    fn seal_round_trip() {
        let mut key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut key);
        with_test_override(TestSealOverride::Key(key), || {
            let sealed = seal("hello-vault").expect("seal");
            assert!(is_sealed(&sealed));
            assert_eq!(unseal(&sealed).expect("unseal"), "hello-vault");
        });
    }
}
