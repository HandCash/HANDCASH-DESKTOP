//! File-backed durable store + loopback sync HTTP for storageGetSync/SetSync.

use crate::durable_cache::DurableCache;
use crate::seal;
use directories::ProjectDirs;
use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, TryLockError};
#[allow(unused_imports)]
use std::io::{self, Read, Seek, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

const VAULT_KEY: &str = "handcash.brc100.vault.v1";
pub const OPEN_UNLOCK_SECRET_KEY: &str = "handcash.brc100.vault.openSecret.v1";
const VAULT_BACKUP_KEY: &str = "handcash.brc100.vault.backup.v1";
const VAULT_HISTORY_PREFIX: &str = "handcash.brc100.vault.history.";
const MAX_VAULT_HISTORY: usize = 10;
const VAULT_PREFIX: &str = "handcash.brc100.vault";
const VAULT_SEAL_STATUS_KEY: &str = "handcash.brc100.vaultSealStatus";
const HASHED_PREFIX: &str = "h-";
const KEY_SIDECAR: &str = ".key";
const TMP_SUFFIX: &str = ".tmp";
const MAX_PLAIN_NAME: usize = 200;
const INSTANCE_LOCK_FILE: &str = ".handcash.instance.lock";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static HISTORY_SEQ: AtomicU64 = AtomicU64::new(0);

/// Process-wide OS advisory file lock on a HandCash wallet data directory (HC-S47-01).
///
/// Prevents a second desktop instance from opening the same wallet data directory
/// concurrently (which would corrupt local stores or silently shift the BRC-100 bridge port).
/// Released automatically on drop or process exit.
pub struct InstanceLock {
    file: fs::File,
    path: PathBuf,
}

impl InstanceLock {
    /// Acquire the exclusive single-instance lock for the default wallet data directory.
    pub fn acquire_default() -> Result<Self, String> {
        Self::acquire(crate::paths::user_data_dir())
    }

    /// Acquire the exclusive single-instance lock for the default wallet data directory,
    /// retrying briefly while a relaunching predecessor exits.
    pub fn acquire_default_with_wait(max_wait: std::time::Duration) -> Result<Self, String> {
        Self::acquire_with_wait(crate::paths::user_data_dir(), max_wait)
    }

    /// Acquire an exclusive OS advisory lock inside `data_dir`, retrying with short backoff
    /// up to `max_wait` when another instance is currently releasing it (e.g. during in-place
    /// updater relaunch).
    pub fn acquire_with_wait(
        data_dir: impl AsRef<Path>,
        max_wait: std::time::Duration,
    ) -> Result<Self, String> {
        let deadline = std::time::Instant::now() + max_wait;
        loop {
            match Self::acquire(&data_dir) {
                Ok(lock) => return Ok(lock),
                Err(err) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(err);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }

    /// Acquire an exclusive non-blocking OS advisory lock inside `data_dir`.
    /// Fails cleanly with a user-facing error if another instance already holds the lock.
    pub fn acquire(data_dir: impl AsRef<Path>) -> Result<Self, String> {
        let dir = data_dir.as_ref();
        fs::create_dir_all(dir)
            .map_err(|e| format!("could not create wallet data directory {}: {e}", dir.display()))?;
        #[cfg(unix)]
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));

        let lock_path = dir.join(INSTANCE_LOCK_FILE);
        let mut opts = fs::OpenOptions::new();
        opts.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&lock_path)
            .map_err(|e| format!("could not open instance lock {}: {e}", lock_path.display()))?;
        #[cfg(unix)]
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));

        match file.try_lock() {
            Ok(()) => {
                // Record holder PID only after acquiring the lock so a failing second
                // instance never clobbers the live holder's metadata.
                let _ = file.set_len(0);
                let _ = file.seek(io::SeekFrom::Start(0));
                let pid_line = format!("pid={}\n", std::process::id());
                let _ = file.write_all(pid_line.as_bytes());
                let _ = file.flush();
                // Mirror holder PID to an unlocked sidecar so Windows (where try_lock
                // prevents other handles from reading the locked file) can still report it.
                let pid_path = dir.join(format!("{INSTANCE_LOCK_FILE}.pid"));
                let _ = fs::write(&pid_path, pid_line.as_bytes());
                Ok(Self {
                    file,
                    path: lock_path,
                })
            }
            Err(TryLockError::WouldBlock) => {
                let pid_path = dir.join(format!("{INSTANCE_LOCK_FILE}.pid"));
                let holder = fs::read_to_string(&lock_path)
                    .ok()
                    .or_else(|| fs::read_to_string(&pid_path).ok())
                    .and_then(|s| {
                    s.lines()
                        .find_map(|l| l.trim().strip_prefix("pid="))
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(ToString::to_string)
                });
                let detail = match holder {
                    Some(pid) => format!(" (pid {pid})"),
                    None => String::new(),
                };
                Err(format!(
                    "Another HandCash instance is already running for data directory {}{detail}. Close the existing instance before launching a second one.",
                    dir.display()
                ))
            }
            Err(TryLockError::Error(e)) => Err(format!(
                "could not acquire instance lock {}: {e}",
                lock_path.display()
            )),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // Unlock explicitly before closing; keep the lock file inode on disk to avoid
        // the classic Unix unlink-while-locked race between concurrent launchers.
        let _ = self.file.unlock();
    }
}

pub struct DurableStore {
    dir: PathBuf,
    cache: Mutex<DurableCache>,
    vault_open_error: Mutex<Option<String>>,
    key_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl DurableStore {
    pub fn open_default() -> Result<Arc<Self>, String> {
        if let Some(dir) = crate::paths::durable_dir_override() {
            return Self::open(dir);
        }
        if let Ok(raw) = std::env::var("HANDCASH_USER_DATA") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let dir = PathBuf::from(trimmed).join("thin-shell").join("durable");
                return Self::open(dir);
            }
        }
        let dirs = ProjectDirs::from("io", "handcash", "HandCashDesktopNative")
            .ok_or_else(|| "could not resolve user data dir".to_string())?;
        let dir = dirs.config_dir().join("thin-shell").join("durable");
        Self::open(dir)
    }

    /// Root directory backing this durable store (0700 on Unix).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// True when a vault file already exists on disk (even if sealed or unreadable).
    pub fn has_vault_file(&self) -> bool {
        self.file_path(VAULT_KEY).exists()
    }

    pub fn open(dir: PathBuf) -> Result<Arc<Self>, String> {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        Ok(Arc::new(Self {
            dir,
            cache: Mutex::new(DurableCache::default()),
            vault_open_error: Mutex::new(None),
            key_locks: Mutex::new(HashMap::new()),
        }))
    }

    fn key_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut map = self.key_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(key.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub fn vault_open_error(&self) -> Option<String> {
        if let Some(err) = self.vault_open_error.lock().ok()?.clone() {
            return Some(err);
        }
        if self.has_vault_file() {
            let _ = self.try_get(VAULT_KEY);
        }
        self.vault_open_error.lock().ok()?.clone()
    }

    pub fn safe_storage_available(&self) -> bool {
        seal::is_available()
    }

    /// Fallible get under the per-key mutex. Distinguishes missing keys (`Ok(None)`)
    /// from I/O, unseal, or vault-parse failures (`Err(...)`).
    pub fn try_get(&self, key: &str) -> Result<Option<String>, String> {
        if key.is_empty() {
            return Err("durable store key must not be empty".into());
        }
        let lock = self.key_lock(key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.try_get_unlocked(key)
    }

    pub fn get(&self, key: &str) -> Option<String> {
        if key.is_empty() {
            return None;
        }
        self.try_get(key).ok().flatten()
    }

    /// Lightweight `(byte_len, modified_unix_nanos)` fingerprint of a durable key's backing file,
    /// using a single `metadata()` stat syscall without reading or decrypting the payload.
    pub fn file_fingerprint(&self, key: &str) -> Option<(u64, u128)> {
        if key.is_empty() {
            return None;
        }
        let meta = fs::metadata(self.file_path(key)).ok()?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Some((meta.len(), mtime_ns))
    }

    fn try_get_unlocked(&self, key: &str) -> Result<Option<String>, String> {
        if let Ok(cache) = self.cache.lock() {
            if let Some(held) = cache.get(key) {
                return Ok(held.clone());
            }
        }
        let Some(raw) = self.read_file_result(key)? else {
            return Ok(None);
        };
        match self.open_if_vault(key, &raw) {
            Ok(plain) => {
                if key == VAULT_KEY {
                    if let Ok(mut e) = self.vault_open_error.lock() {
                        *e = None;
                    }
                }
                if let Ok(mut cache) = self.cache.lock() {
                    cache.insert(key.to_string(), Some(plain.clone()));
                }
                Ok(Some(plain))
            }
            Err(msg) => {
                if key == VAULT_KEY {
                    if let Ok(mut e) = self.vault_open_error.lock() {
                        *e = Some(msg.clone());
                    }
                }
                Err(msg)
            }
        }
    }

    /// Fallible atomic write under the per-key mutex, propagating all guard, sealing,
    /// temp-file, fsync, and atomic-rename errors (HC-S10-04).
    pub fn try_set(
        &self,
        key: &str,
        value: &str,
        allow_vault_identity_replace: bool,
    ) -> Result<(), String> {
        if key.is_empty() {
            return Err("durable store key must not be empty".into());
        }
        let lock = self.key_lock(key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.try_set_unlocked(key, value, allow_vault_identity_replace)
    }

    pub fn set(&self, key: &str, value: &str, allow_vault_identity_replace: bool) -> bool {
        match self.try_set(key, value, allow_vault_identity_replace) {
            Ok(()) => true,
            Err(err) => {
                eprintln!("[DurableStore] set({key}) failed: {err}");
                false
            }
        }
    }

    fn try_set_unlocked(
        &self,
        key: &str,
        value: &str,
        allow_vault_identity_replace: bool,
    ) -> Result<(), String> {
        if value.is_empty() {
            // Never allow an empty write to silently delete the vault file.
            if key == VAULT_KEY {
                return Err("refusing to delete vault with empty write".into());
            }
            return self.try_remove_unlocked(key);
        }
        let mut existing_vault_was_sealed = false;
        let mut vault_password_changed = false;
        if key == VAULT_KEY {
            if let Some(existing_raw) = self.read_file_result(key)? {
                existing_vault_was_sealed = seal::is_sealed(&existing_raw);
                match self.try_get_unlocked(key) {
                    Ok(Some(previous)) => {
                        if previous != value {
                            if !vault_replace_allowed(
                                &previous,
                                value,
                                allow_vault_identity_replace,
                            ) {
                                return Err("blocked vault identity overwrite".into());
                            }
                            if vault_password_wrap_changed(&previous, value) {
                                vault_password_changed = true;
                            } else {
                                self.archive_vault(&previous, existing_vault_was_sealed)?;
                            }
                        }
                    }
                    Ok(None) | Err(_) => {
                        // Existing vault file on disk could not be unsealed or parsed.
                        // Fail closed unless explicit recovery replacement was requested.
                        if !allow_vault_identity_replace {
                            eprintln!("[DurableStore] refused to overwrite unreadable existing vault");
                            return Err("refused to overwrite unreadable existing vault".into());
                        }
                        self.archive_vault(&existing_raw, existing_vault_was_sealed)?;
                    }
                }
            }
        } else if !key.starts_with(VAULT_PREFIX) {
            if let Ok(cache) = self.cache.lock() {
                if let Some(Some(existing)) = cache.get(key) {
                    if existing == value {
                        return Ok(());
                    }
                }
            }
        }
        // Fail closed for openSecret.v1 (never persist passwordless unlock secret unsealed)
        // and never downgrade an already-sealed vault to plaintext on keyring errors.
        let require_sealed = key == OPEN_UNLOCK_SECRET_KEY || existing_vault_was_sealed;
        let to_store = self
            .seal_if_vault(key, value, require_sealed)
            .map_err(|err| {
                eprintln!("[DurableStore] refused unsealed write for {key}: {err}");
                err
            })?;
        self.put_unlocked(key, &to_store, Some(value))?;
        if key == VAULT_KEY {
            if let Ok(mut e) = self.vault_open_error.lock() {
                *e = None;
            }
            let status = if seal::is_sealed(&to_store) {
                "sealed"
            } else {
                "unsealed"
            };
            self.put_locked(VAULT_SEAL_STATUS_KEY, status, Some(status))?;
            if vault_password_changed {
                self.rewrap_and_purge_vault_archives(value, require_sealed)?;
            }
        }
        Ok(())
    }

    /// Atomically replaces the active vault after a password change and rewraps
    /// `handcash.brc100.vault.backup.v1` while removing all
    /// `handcash.brc100.vault.history.*` entries so no archived copy can be
    /// unlocked with the old password. Preserves atomic recovery via the newly
    /// encrypted shadow backup.
    pub fn try_set_vault_after_password_change(&self, value: &str) -> Result<(), String> {
        if value.is_empty() {
            return Err("refusing to delete vault with empty write".into());
        }
        let lock = self.key_lock(VAULT_KEY);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut existing_vault_was_sealed = false;
        if let Some(existing_raw) = self.read_file_result(VAULT_KEY)? {
            existing_vault_was_sealed = seal::is_sealed(&existing_raw);
            match self.try_get_unlocked(VAULT_KEY) {
                Ok(Some(previous)) => {
                    if !vault_replace_allowed(&previous, value, false) {
                        return Err("blocked vault identity overwrite".into());
                    }
                }
                Ok(None) | Err(_) => {
                    return Err("refused to overwrite unreadable existing vault".into());
                }
            }
        }
        let require_sealed = existing_vault_was_sealed;
        let to_store = self
            .seal_if_vault(VAULT_KEY, value, require_sealed)
            .map_err(|err| {
                eprintln!("[DurableStore] refused unsealed write for {VAULT_KEY}: {err}");
                err
            })?;
        self.put_unlocked(VAULT_KEY, &to_store, Some(value))?;
        if let Ok(mut e) = self.vault_open_error.lock() {
            *e = None;
        }
        let status = if seal::is_sealed(&to_store) {
            "sealed"
        } else {
            "unsealed"
        };
        self.put_locked(VAULT_SEAL_STATUS_KEY, status, Some(status))?;
        self.rewrap_and_purge_vault_archives(value, require_sealed)?;
        Ok(())
    }

    /// Fallible removal under the per-key mutex, propagating I/O errors (other than NotFound).
    pub fn try_remove(&self, key: &str) -> Result<(), String> {
        if key.is_empty() {
            return Err("durable store key must not be empty".into());
        }
        let lock = self.key_lock(key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.try_remove_unlocked(key)
    }

    pub fn remove(&self, key: &str) -> bool {
        self.try_remove(key).is_ok()
    }

    fn try_remove_unlocked(&self, key: &str) -> Result<(), String> {
        let url = self.file_path(key);
        let side = self.sidecar_path(key);
        remove_if_exists(&url)?;
        remove_if_exists(&side)?;
        sync_dir(&self.dir)?;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(key.to_string(), None);
        }
        Ok(())
    }

    /// Atomically read-modify-write `key` under its per-key mutex (HC-S10-04).
    ///
    /// Reads the latest value, invokes `f` with `Option<String>`, and atomically writes
    /// `Some(next)` (or removes the key on `None`) before releasing the lock. All read,
    /// closure, fsync, and rename errors are propagated.
    pub fn update<F>(&self, key: &str, f: F) -> Result<Option<String>, String>
    where
        F: FnOnce(Option<String>) -> Result<Option<String>, String>,
    {
        self.update_with(key, |cur| {
            let next = f(cur)?;
            Ok((next.clone(), next))
        })
    }

    /// Atomically read-modify-write `key` under its per-key mutex, returning a caller-defined `R`.
    pub fn update_with<F, R>(&self, key: &str, f: F) -> Result<R, String>
    where
        F: FnOnce(Option<String>) -> Result<(Option<String>, R), String>,
    {
        if key.is_empty() {
            return Err("durable store key must not be empty".into());
        }
        let lock = self.key_lock(key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.try_get_unlocked(key)?;
        let (next, result) = f(current.clone())?;
        match next {
            Some(val) => {
                if current.as_deref() != Some(val.as_str()) {
                    self.try_set_unlocked(key, &val, false)?;
                }
            }
            None => {
                if key == VAULT_KEY {
                    return Err("refusing to delete vault via update".into());
                }
                if current.is_some() {
                    self.try_remove_unlocked(key)?;
                }
            }
        }
        Ok(result)
    }

    /// Atomically read, JSON-deserialize, mutate, serialize, and persist `key` under its
    /// per-key mutex. Fails closed on corrupt JSON (never silently resets to default) and
    /// propagates all I/O, parse, closure, and fsync/rename errors.
    pub fn update_json<T, F, R>(
        &self,
        key: &str,
        default_fn: impl FnOnce() -> T,
        f: F,
    ) -> Result<R, String>
    where
        T: serde::de::DeserializeOwned + serde::Serialize,
        F: FnOnce(&mut T) -> Result<R, String>,
    {
        self.update_with(key, |current| {
            let mut value: T = match current {
                Some(raw) => serde_json::from_str(&raw)
                    .map_err(|e| format!("parse durable JSON key {key}: {e}"))?,
                None => default_fn(),
            };
            let result = f(&mut value)?;
            let encoded = serde_json::to_string(&value)
                .map_err(|e| format!("serialize durable JSON key {key}: {e}"))?;
            Ok((Some(encoded), result))
        })
    }

    pub fn keys(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return vec![];
        };
        let mut out = Vec::new();
        for ent in entries.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.ends_with(TMP_SUFFIX) || name.ends_with(KEY_SIDECAR) {
                continue;
            }
            if name.starts_with(HASHED_PREFIX) {
                let side = self.dir.join(format!("{name}{KEY_SIDECAR}"));
                if let Ok(k) = fs::read_to_string(side) {
                    out.push(k);
                }
            } else {
                out.push(name);
            }
        }
        out
    }

    pub fn wipe_all(&self) -> usize {
        let keys: Vec<_> = self.keys();
        let mut n = 0;
        for k in keys {
            if self.remove(&k) {
                n += 1;
            }
        }
        n
    }

    fn seal_if_vault(
        &self,
        key: &str,
        value: &str,
        require_sealed: bool,
    ) -> Result<String, String> {
        if !key.starts_with(VAULT_PREFIX) || seal::is_sealed(value) {
            return Ok(value.to_string());
        }
        if !seal::is_available() {
            if require_sealed {
                return Err("OS credential store unavailable; refusing plaintext write.".into());
            }
            return Ok(value.to_string());
        }
        let sealed = seal::seal(value)?;
        match seal::unseal(&sealed) {
            Ok(plain) if plain == value => Ok(sealed),
            Ok(_) => Err("OS credential store seal verification mismatch.".into()),
            Err(e) => Err(format!("OS credential store seal verification failed: {e}")),
        }
    }

    fn archive_vault(&self, previous: &str, require_sealed: bool) -> Result<(), String> {
        let sealed = self.seal_if_vault(VAULT_BACKUP_KEY, previous, require_sealed)?;
        self.put_locked(VAULT_BACKUP_KEY, &sealed, Some(previous))?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = HISTORY_SEQ.fetch_add(1, Ordering::Relaxed);
        let history_key = format!("{VAULT_HISTORY_PREFIX}{stamp}.{seq}");
        let history_sealed = self.seal_if_vault(&history_key, previous, require_sealed)?;
        self.put_locked(&history_key, &history_sealed, Some(previous))?;
        let mut history: Vec<String> = self
            .keys()
            .into_iter()
            .filter(|k| k.starts_with(VAULT_HISTORY_PREFIX))
            .collect();
        history.sort();
        while history.len() > MAX_VAULT_HISTORY {
            let oldest = history.remove(0);
            let _ = self.try_remove(&oldest);
        }
        Ok(())
    }

    /// Rewraps `handcash.brc100.vault.backup.v1` with the newly encrypted vault
    /// (preserving atomic recovery) and deletes all `handcash.brc100.vault.history.*`
    /// entries so archived copies encrypted under the old password cannot remain.
    fn rewrap_and_purge_vault_archives(
        &self,
        new_vault: &str,
        require_sealed: bool,
    ) -> Result<(), String> {
        let sealed = self.seal_if_vault(VAULT_BACKUP_KEY, new_vault, require_sealed)?;
        self.put_locked(VAULT_BACKUP_KEY, &sealed, Some(new_vault))?;
        let history: Vec<String> = self
            .keys()
            .into_iter()
            .filter(|k| k.starts_with(VAULT_HISTORY_PREFIX))
            .collect();
        for key in history {
            self.try_remove(&key)?;
        }
        Ok(())
    }

    fn has_legacy_unsealed_vault(&self) -> bool {
        if self
            .read_file(VAULT_SEAL_STATUS_KEY)
            .as_deref()
            .map(str::trim)
            == Some("sealed")
        {
            return false;
        }
        let Some(vault_raw) = self.read_file(VAULT_KEY) else {
            return false;
        };
        if seal::is_sealed(&vault_raw) || vault_raw.starts_with("sealed:") {
            return false;
        }
        serde_json::from_str::<Value>(&vault_raw).is_ok()
    }

    fn open_if_vault(&self, key: &str, raw: &str) -> Result<String, String> {
        if seal::is_sealed(raw) {
            let plain = seal::unseal(raw)?;
            if key == VAULT_KEY && serde_json::from_str::<Value>(&plain).is_err() {
                return Err("Existing wallet vault data is unreadable. Refusing to overwrite keys.".into());
            }
            Ok(plain)
        } else if key.starts_with(VAULT_PREFIX) && raw.starts_with("sealed:") {
            Err("Wallet vault is sealed with an incompatible format (legacy Electron safeStorage) and cannot be opened here. Your existing vault file has been preserved.".into())
        } else if key == OPEN_UNLOCK_SECRET_KEY {
            // Existing pre-P0-1 unsealed passwordless wallets (e.g. Linux installs created
            // without an OS keyring backend) store both vault.v1 and openSecret.v1 unsealed.
            // Allow reading that existing open secret so auto-unlock keeps working without
            // modifying wallet-data files, while still failing closed on new unsealed writes
            // and refusing any unsealed openSecret when no legacy unsealed vault exists or
            // the vault itself is sealed.
            if self.has_legacy_unsealed_vault() {
                Ok(raw.to_string())
            } else {
                Err("Refusing unsealed device unlock secret on disk.".into())
            }
        } else if key == VAULT_KEY && serde_json::from_str::<Value>(raw).is_err() {
            Err("Existing wallet vault data is unreadable. Refusing to overwrite keys.".into())
        } else {
            Ok(raw.to_string())
        }
    }

    fn put_locked(&self, key: &str, stored: &str, cache_plain: Option<&str>) -> Result<(), String> {
        let lock = self.key_lock(key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.put_unlocked(key, stored, cache_plain)
    }

    fn put_unlocked(
        &self,
        key: &str,
        stored: &str,
        cache_plain: Option<&str>,
    ) -> Result<(), String> {
        let path = self.file_path(key);
        if key.len() > MAX_PLAIN_NAME || !is_plain_name(key) {
            let side = self.sidecar_path(key);
            write_file_atomic(&side, key.as_bytes())?;
        }
        write_file_atomic(&path, stored.as_bytes())?;
        // Vault keys get a full read-back check; non-vault keys already have fsync + atomic rename.
        if key.starts_with(VAULT_PREFIX) {
            let got = fs::read_to_string(&path)
                .map_err(|e| format!("read-back verify {}: {e}", path.display()))?;
            if got != stored {
                return Err(format!("read-back verification mismatch for {key}"));
            }
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(
                key.to_string(),
                cache_plain.map(|s| s.to_string()).filter(|s| !s.is_empty()),
            );
        }
        Ok(())
    }

    fn read_file(&self, key: &str) -> Option<String> {
        self.read_file_result(key).ok().flatten()
    }

    fn read_file_result(&self, key: &str) -> Result<Option<String>, String> {
        let path = self.file_path(key);
        match fs::read_to_string(&path) {
            Ok(contents) => Ok(Some(contents)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("read durable file {}: {e}", path.display())),
        }
    }

    fn file_path(&self, key: &str) -> PathBuf {
        if key.len() <= MAX_PLAIN_NAME && is_plain_name(key) {
            self.dir.join(key)
        } else {
            let mut h = Sha256::new();
            h.update(key.as_bytes());
            self.dir
                .join(format!("{HASHED_PREFIX}{}", hex::encode(h.finalize())))
        }
    }

    fn sidecar_path(&self, key: &str) -> PathBuf {
        PathBuf::from(format!("{}{KEY_SIDECAR}", self.file_path(key).display()))
    }
}

fn write_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp = PathBuf::from(format!("{}.{pid}.{seq}{TMP_SUFFIX}", path.display()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> io::Result<()> {
        let mut file = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(content)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp file {}: {err}", tmp.display()));
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "atomic rename {} -> {}: {err}",
            tmp.display(),
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove {}: {e}", path.display())),
    }
}

fn sync_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let file = fs::File::open(dir)
            .map_err(|e| format!("open dir {} for fsync: {e}", dir.display()))?;
        match file.sync_all() {
            Ok(()) => Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(format!("fsync dir {}: {e}", dir.display())),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

fn is_plain_name(key: &str) -> bool {
    !key.is_empty()
        && !key.contains('/')
        && !key.contains('\\')
        && !key.contains("..")
        && key.chars().all(|c| {
            #[cfg(windows)]
            {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
            }
            #[cfg(not(windows))]
            {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':')
            }
        })
}

/// Same identity may update (fingerprint, password rewrap); only a new or missing identity needs allow.
fn vault_replace_allowed(previous: &str, next: &str, allow: bool) -> bool {
    let (Some(before), Some(after)) = (identity_key(previous), identity_key(next)) else {
        eprintln!("[DurableStore] vault guard parse failed — refusing write");
        return false;
    };
    if !before.is_empty() && before == after {
        return true;
    }
    if !allow {
        eprintln!(
            "[DurableStore] blocked vault identity overwrite {} → {}",
            before.chars().take(12).collect::<String>(),
            after.chars().take(12).collect::<String>()
        );
        return false;
    }
    eprintln!("[DurableStore] allowing vault identity replace (recovery)");
    true
}

fn identity_key(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    match v.get("identityKey") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) | None => Some(String::new()),
    }
}

/// Returns true when two vault records share the same non-empty `identityKey`
/// and the password wrap material (`wraps.password.salt`, `wraps.password.ciphertext`,
/// or legacy top-level `salt`) changed — indicating a password change/rewrap where
/// retaining old-password archives would allow old-password unlock.
fn vault_password_wrap_changed(previous: &str, next: &str) -> bool {
    let (Ok(before), Ok(after)) = (
        serde_json::from_str::<Value>(previous),
        serde_json::from_str::<Value>(next),
    ) else {
        return false;
    };
    let before_ik = before.get("identityKey").and_then(Value::as_str).unwrap_or("");
    let after_ik = after.get("identityKey").and_then(Value::as_str).unwrap_or("");
    if before_ik.is_empty() || before_ik != after_ik {
        return false;
    }
    let before_pw = before.get("wraps").and_then(|w| w.get("password"));
    let after_pw = after.get("wraps").and_then(|w| w.get("password"));
    if let (Some(bp), Some(ap)) = (before_pw, after_pw) {
        let b_salt = bp.get("salt").and_then(Value::as_str).unwrap_or("");
        let a_salt = ap.get("salt").and_then(Value::as_str).unwrap_or("");
        if !b_salt.is_empty() && !a_salt.is_empty() && b_salt != a_salt {
            return true;
        }
        let b_ct = bp.get("ciphertext").and_then(Value::as_str).unwrap_or("");
        let a_ct = ap.get("ciphertext").and_then(Value::as_str).unwrap_or("");
        if !b_ct.is_empty() && !a_ct.is_empty() && b_ct != a_ct {
            return true;
        }
    }
    let b_legacy_salt = before.get("salt").and_then(Value::as_str).unwrap_or("");
    let a_legacy_salt = after.get("salt").and_then(Value::as_str).unwrap_or("");
    if !b_legacy_salt.is_empty() && !a_legacy_salt.is_empty() && b_legacy_salt != a_legacy_salt {
        return true;
    }
    false
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Loopback-only sync HTTP for the renderer (sync XHR). Origin and per-launch token must match.
pub fn start_sync_server(
    store: Arc<DurableStore>,
    ui_origin: String,
) -> Result<(String, String, thread::JoinHandle<()>), String> {
    // Pick an ephemeral port, then hand it to tiny_http (keeps API portable).
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    drop(listener);
    let server =
        tiny_http::Server::http(format!("127.0.0.1:{port}")).map_err(|e| e.to_string())?;
    let base = format!("http://127.0.0.1:{port}");
    let mut token_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut token_bytes);
    let token = hex::encode(token_bytes);
    let expected_token = token.clone();
    let origin = ui_origin;
    let handle = thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let req_origin = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("Origin"))
                .map(|h| h.value.as_str().to_string());
            let allowed = req_origin.as_deref() == Some(origin.as_str());
            if !allowed {
                let _ = request.respond(
                    tiny_http::Response::from_string("{\"error\":\"origin\"}").with_status_code(403),
                );
                continue;
            }
            // The page's sync XHR is cross-origin (UI origin → loopback port) and
            // carries JSON plus X-HandCash-Token, so WebKit preflights it. A 404
            // here failed every storeGet/storeSet, the renderer's probe fell back
            // to the WebView's ~5MB origin storage, and this store stayed empty.
            if *request.method() == tiny_http::Method::Options {
                let mut response = tiny_http::Response::empty(tiny_http::StatusCode(204));
                for (name, value) in [
                    ("Access-Control-Allow-Origin", origin.as_str()),
                    ("Access-Control-Allow-Methods", "POST"),
                    (
                        "Access-Control-Allow-Headers",
                        "Content-Type, X-HandCash-Origin, X-HandCash-Token",
                    ),
                    ("Access-Control-Max-Age", "600"),
                ] {
                    if let Ok(h) = tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()) {
                        response.add_header(h);
                    }
                }
                let _ = request.respond(response);
                continue;
            }
            if request.url() != "/op" || *request.method() != tiny_http::Method::Post {
                let _ = request.respond(
                    tiny_http::Response::from_string("{\"error\":\"not found\"}").with_status_code(404),
                );
                continue;
            }
            let req_token = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("X-HandCash-Token"))
                .map(|h| h.value.as_str());
            let token_ok = req_token
                .map(|t| constant_time_eq(t.as_bytes(), expected_token.as_bytes()))
                .unwrap_or(false);
            if !token_ok {
                let _ = request.respond(
                    tiny_http::Response::from_string("{\"error\":\"unauthorized\"}")
                        .with_status_code(401),
                );
                continue;
            }
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let reply = handle_op(&store, &body);
            let mut response = tiny_http::Response::from_string(reply);
            if let Ok(h) = tiny_http::Header::from_bytes(
                &b"Access-Control-Allow-Origin"[..],
                origin.as_bytes(),
            ) {
                response.add_header(h);
            }
            if let Ok(h) =
                tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
            {
                response.add_header(h);
            }
            let _ = request.respond(response);
        }
    });
    Ok((base, token, handle))
}

fn handle_op(store: &DurableStore, body: &str) -> String {
    let Ok(msg) = serde_json::from_str::<Value>(body) else {
        return json!({"error": "bad json"}).to_string();
    };
    let op = msg.get("op").and_then(|v| v.as_str()).unwrap_or("");
    let key = msg.get("key").and_then(|v| v.as_str()).unwrap_or("");
    match op {
        "get" => match store.try_get(key) {
            Ok(value) => json!({"value": value}).to_string(),
            Err(err) => json!({"value": null, "error": err}).to_string(),
        },
        "set" => {
            let value = msg.get("value").and_then(|v| v.as_str()).unwrap_or("");
            let allow = msg.get("allow").and_then(|v| v.as_bool()).unwrap_or(false);
            match store.try_set(key, value, allow) {
                Ok(()) => json!({"ok": true}).to_string(),
                Err(err) => json!({"ok": false, "error": err}).to_string(),
            }
        }
        "remove" => match store.try_remove(key) {
            Ok(()) => json!({"ok": true}).to_string(),
            Err(err) => json!({"ok": false, "error": err}).to_string(),
        },
        "keys" => json!({"keys": store.keys()}).to_string(),
        _ => json!({"error": "unknown op"}).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn get_set_remove_round_trip() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");
        assert!(store.set("plain.key", "value", false));
        assert_eq!(store.get("plain.key").as_deref(), Some("value"));
        assert!(store.remove("plain.key"));
        assert_eq!(store.get("plain.key"), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn uncached_large_values_still_round_trip_update_and_remove() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-large-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");
        assert!(store.set("journal", "old", false));
        let large = "x".repeat(2 * 1024 * 1024);
        assert!(store.set("journal", &large, false));
        assert!(store.cache.lock().unwrap().get("journal").is_none());
        assert_eq!(store.get("journal").as_deref(), Some(large.as_str()));
        assert!(store.cache.lock().unwrap().get("journal").is_none());
        let reopened = DurableStore::open(dir.clone()).expect("reopen");
        assert_eq!(reopened.get("journal").as_deref(), Some(large.as_str()));
        assert!(store.set("journal", "new", false));
        assert_eq!(store.get("journal").as_deref(), Some("new"));
        for i in 0..128 {
            assert!(store.set(&format!("small-{i}"), "value", false));
        }
        assert!(store.cache.lock().unwrap().get("journal").is_none());
        assert_eq!(store.get("journal").as_deref(), Some("new"));
        assert!(store.remove("journal"));
        assert_eq!(store.get("journal"), None);
        let _ = fs::remove_dir_all(dir);
    }

    fn raw_http(base: &str, request: &str) -> String {
        use std::io::Write;
        let addr = base.trim_start_matches("http://");
        let mut stream = std::net::TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = stream.read_to_string(&mut out);
        out
    }

    #[test]
    fn sync_server_answers_the_page_preflight_then_stores() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-cors-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");
        let ui = "http://localhost:5173";
        let (base, token, _thread) =
            start_sync_server(Arc::clone(&store), ui.to_string()).expect("server");

        let preflight = raw_http(
            &base,
            &format!(
                "OPTIONS /op HTTP/1.1\r\nHost: x\r\nOrigin: {ui}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type,x-handcash-origin,x-handcash-token\r\nConnection: close\r\n\r\n"
            ),
        );
        let head = preflight.to_ascii_lowercase();
        assert!(head.starts_with("http/1.1 204"), "{preflight}");
        assert!(head.contains(&format!("access-control-allow-origin: {ui}")), "{preflight}");
        assert!(head.contains("x-handcash-token"), "{preflight}");

        let body = r#"{"op":"set","key":"plain.key","value":"v"}"#;
        let missing_token = raw_http(
            &base,
            &format!(
                "POST /op HTTP/1.1\r\nHost: x\r\nOrigin: {ui}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        );
        assert!(missing_token.starts_with("HTTP/1.1 401"), "{missing_token}");

        let set = raw_http(
            &base,
            &format!(
                "POST /op HTTP/1.1\r\nHost: x\r\nOrigin: {ui}\r\nX-HandCash-Origin: {ui}\r\nX-HandCash-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        );
        assert!(set.contains(r#"{"ok":true}"#), "{set}");
        assert_eq!(store.get("plain.key").as_deref(), Some("v"));

        let foreign = raw_http(
            &base,
            "OPTIONS /op HTTP/1.1\r\nHost: x\r\nOrigin: http://evil.example\r\nConnection: close\r\n\r\n",
        );
        assert!(foreign.starts_with("HTTP/1.1 403"), "{foreign}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn same_identity_vault_may_update_without_allow() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-vault-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");
        let a = r#"{"identityKey":"03aaa","ciphertext":"one"}"#;
        let a2 = r#"{"identityKey":"03aaa","ciphertext":"two"}"#;
        let b = r#"{"identityKey":"03bbb","ciphertext":"other"}"#;
        assert!(store.set(VAULT_KEY, a, false), "first vault write");
        assert!(
            store.set(VAULT_KEY, a2, false),
            "same identity may update (fingerprint enroll)"
        );
        assert_eq!(store.get(VAULT_KEY).as_deref(), Some(a2));
        assert!(
            !store.set(VAULT_KEY, b, false),
            "other identity refused without allow"
        );
        assert!(store.set(VAULT_KEY, b, true), "recovery may replace identity");
        assert_eq!(store.get(VAULT_KEY).as_deref(), Some(b));
        // Previous vault must be archived before replacement.
        assert_eq!(store.get(VAULT_BACKUP_KEY).as_deref(), Some(a2));
        assert!(store
            .keys()
            .iter()
            .any(|k| k.starts_with(VAULT_HISTORY_PREFIX)));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_sealed_and_corrupt_vaults_fail_closed_and_cannot_be_overwritten() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        for (label, raw) in [
            ("electron-v1", "sealed:v1:dGVzdC1lbGVjdHJvbi1zYWZlc3RvcmFnZQ=="),
            ("electron-fallback", "sealed:fallback:v1:dGVzdC1mYWxsYmFjaw=="),
            ("corrupt-json", "{not-valid-json"),
        ] {
            let dir = std::env::temp_dir().join(format!("hc-durable-legacy-{label}-{stamp}"));
            fs::create_dir_all(&dir).unwrap();
            let vault_path = dir.join(VAULT_KEY);
            fs::write(&vault_path, raw).unwrap();

            let store = DurableStore::open(dir.clone()).expect("open");
            assert!(store.has_vault_file());
            // Cold vault_open_error() before any get() must still fail closed.
            assert!(
                store.vault_open_error().is_some(),
                "{label} must report vault_open_error on cold boot before get()"
            );
            assert_eq!(store.get(VAULT_KEY), None, "{label} must not decode");
            assert!(store.vault_open_error().is_some(), "{label} must set vault_open_error");

            // Normal writes and empty writes must fail closed and leave bytes untouched.
            let replacement = r#"{"identityKey":"03new","ciphertext":"x"}"#;
            assert!(!store.set(VAULT_KEY, replacement, false), "{label} must block overwrite");
            assert!(!store.set(VAULT_KEY, "", false), "{label} must block empty delete");
            assert_eq!(fs::read_to_string(&vault_path).unwrap(), raw);

            // Explicit recovery replace archives the raw previous bytes before replacing.
            assert!(store.set(VAULT_KEY, replacement, true));
            assert_eq!(store.get(VAULT_KEY).as_deref(), Some(replacement));
            assert_eq!(store.get(VAULT_BACKUP_KEY).as_deref(), Some(raw));
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn empty_identity_key_vault_refuses_silent_overwrite() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-empty-ik-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");
        let legacy_no_ik = r#"{"version":1,"ciphertext":"old"}"#;
        let next = r#"{"identityKey":"03new","ciphertext":"new"}"#;
        assert!(store.set(VAULT_KEY, legacy_no_ik, false));
        assert!(!store.set(VAULT_KEY, next, false));
        assert_eq!(store.get(VAULT_KEY).as_deref(), Some(legacy_no_ik));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn open_unlock_secret_fails_closed_when_keyring_unavailable() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-p0-1-open-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");

        seal::with_test_override(seal::TestSealOverride::Unavailable, || {
            assert!(!store.safe_storage_available());
            assert!(
                !store.set(OPEN_UNLOCK_SECRET_KEY, "super-secret-wrap", false),
                "openSecret.v1 must fail closed when OS keyring is unavailable"
            );
            assert!(
                !dir.join(OPEN_UNLOCK_SECRET_KEY).exists(),
                "no plaintext openSecret.v1 file may be written on disk"
            );
            assert_eq!(store.get(OPEN_UNLOCK_SECRET_KEY), None);
        });

        // Even if a tampered/legacy plaintext openSecret.v1 exists on disk, get() must refuse it.
        fs::write(dir.join(OPEN_UNLOCK_SECRET_KEY), "plaintext-secret").unwrap();
        seal::with_test_override(seal::TestSealOverride::Key([0x42; 32]), || {
            assert_eq!(store.get(OPEN_UNLOCK_SECRET_KEY), None);
            assert!(store.set(OPEN_UNLOCK_SECRET_KEY, "sealed-wrap", false));
            let raw = fs::read_to_string(dir.join(OPEN_UNLOCK_SECRET_KEY)).unwrap();
            assert!(seal::is_sealed(&raw), "openSecret.v1 must be sealed on disk: {raw}");
            assert_eq!(store.get(OPEN_UNLOCK_SECRET_KEY).as_deref(), Some("sealed-wrap"));
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sealed_vault_cannot_be_silently_downgraded_to_plaintext() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-p0-1-vault-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");
        let v1 = r#"{"identityKey":"03aaa","ciphertext":"one"}"#;
        let v2 = r#"{"identityKey":"03aaa","ciphertext":"two"}"#;

        seal::with_test_override(seal::TestSealOverride::Key([0x55; 32]), || {
            assert!(store.set(VAULT_KEY, v1, false));
            let raw = fs::read_to_string(dir.join(VAULT_KEY)).unwrap();
            assert!(seal::is_sealed(&raw), "initial vault write must be sealed");
            assert_eq!(store.get(VAULT_SEAL_STATUS_KEY).as_deref(), Some("sealed"));
        });
        let sealed_before = fs::read_to_string(dir.join(VAULT_KEY)).unwrap();

        // Simulate transient keyring outage: update must fail closed and leave sealed vault untouched.
        seal::with_test_override(seal::TestSealOverride::Unavailable, || {
            assert!(
                !store.set(VAULT_KEY, v2, false),
                "updating an existing sealed vault must fail closed when keyring is unavailable"
            );
            assert!(
                !store.set(VAULT_KEY, v2, true),
                "even recovery replace must not downgrade a sealed vault to plaintext"
            );
            let raw_after = fs::read_to_string(dir.join(VAULT_KEY)).unwrap();
            assert_eq!(raw_after, sealed_before, "sealed vault bytes must remain untouched");
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_unsealed_open_unlock_secret_reads_alongside_unsealed_vault_only() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-legacy-open-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        let vault_json = r#"{"version":3,"identityKey":"03aaa","ciphertext":"one"}"#;
        fs::write(dir.join(VAULT_KEY), vault_json).unwrap();
        fs::write(dir.join(VAULT_SEAL_STATUS_KEY), "unsealed").unwrap();
        fs::write(dir.join(OPEN_UNLOCK_SECRET_KEY), "Hc1LegacyWrapSecret1234567890").unwrap();

        let store = DurableStore::open(dir.clone()).expect("open");
        seal::with_test_override(seal::TestSealOverride::Unavailable, || {
            // Existing legacy unsealed passwordless wallet must remain readable without mutating disk.
            assert_eq!(
                store.get(OPEN_UNLOCK_SECRET_KEY).as_deref(),
                Some("Hc1LegacyWrapSecret1234567890")
            );
            assert_eq!(
                fs::read_to_string(dir.join(OPEN_UNLOCK_SECRET_KEY)).unwrap(),
                "Hc1LegacyWrapSecret1234567890"
            );
            // New unsealed writes must still fail closed when OS keyring is unavailable.
            assert!(!store.set(OPEN_UNLOCK_SECRET_KEY, "new-plaintext-wrap", false));
        });
        let _ = fs::remove_dir_all(&dir);

        // If the vault itself is sealed (or vaultSealStatus == "sealed"), an unsealed
        // openSecret.v1 on disk must still be refused.
        let dir_sealed = std::env::temp_dir().join(format!("hc-durable-sealed-open-{stamp}"));
        let store_sealed = DurableStore::open(dir_sealed.clone()).expect("open");
        seal::with_test_override(seal::TestSealOverride::Key([0x77; 32]), || {
            assert!(store_sealed.set(VAULT_KEY, vault_json, false));
            fs::write(dir_sealed.join(OPEN_UNLOCK_SECRET_KEY), "tampered-plaintext").unwrap();
            assert_eq!(
                store_sealed.get(OPEN_UNLOCK_SECRET_KEY),
                None,
                "unsealed openSecret.v1 alongside a sealed vault must be refused"
            );
        });
        let _ = fs::remove_dir_all(&dir_sealed);
    }

    #[test]
    fn instance_lock_refuses_second_instance_and_releases_on_drop() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-instance-lock-{stamp}"));
        let lock1 = InstanceLock::acquire(&dir).expect("first instance acquires lock");
        assert!(lock1.path().exists());

        let err = InstanceLock::acquire(&dir)
            .err()
            .expect("second instance must be refused while lock is held");
        assert!(
            err.contains("already running"),
            "expected clear single-instance error, got: {err}"
        );
        assert!(
            err.contains(&std::process::id().to_string()),
            "expected holder PID in error message, got: {err}"
        );

        drop(lock1);

        let lock2 = InstanceLock::acquire(&dir)
            .expect("lock must be cleanly re-acquirable after first instance drops");
        drop(lock2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_update_and_update_json_preserve_every_increment() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-contention-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");

        let threads = 8usize;
        let iters = 25usize;
        let mut handles = Vec::with_capacity(threads);
        for t in 0..threads {
            let store = Arc::clone(&store);
            handles.push(thread::spawn(move || {
                for i in 0..iters {
                    store
                        .update("counter.raw", |cur| {
                            let n: usize = match cur {
                                Some(s) => s.parse().map_err(|e| format!("bad int: {e}"))?,
                                None => 0,
                            };
                            Ok(Some((n + 1).to_string()))
                        })
                        .expect("raw update");
                    store
                        .update_json(
                            "counter.json",
                            || json!({"count": 0u64, "items": []}),
                            |state| {
                                let next = state["count"].as_u64().unwrap_or(0) + 1;
                                state["count"] = json!(next);
                                state["items"].as_array_mut().unwrap().push(json!(format!("{t}:{i}")));
                                Ok(next)
                            },
                        )
                        .expect("json update");
                }
            }));
        }
        for h in handles {
            h.join().expect("worker thread");
        }

        let expected = threads * iters;
        assert_eq!(
            store.try_get("counter.raw").unwrap().as_deref(),
            Some(expected.to_string().as_str())
        );
        let json_val: Value =
            serde_json::from_str(&store.try_get("counter.json").unwrap().unwrap()).unwrap();
        assert_eq!(json_val["count"].as_u64(), Some(expected as u64));
        assert_eq!(json_val["items"].as_array().unwrap().len(), expected);

        // No orphaned temporary files may remain in the store directory.
        let leftover_tmps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(TMP_SUFFIX))
            .collect();
        assert!(leftover_tmps.is_empty(), "leftover tmp files: {leftover_tmps:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_and_try_ops_propagate_parse_closure_and_io_errors() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-errors-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");

        // Empty key must return Err instead of silently returning false/None.
        assert!(store.try_get("").is_err());
        assert!(store.try_set("", "v", false).is_err());
        assert!(store.try_remove("").is_err());
        assert!(store.update("", |_| Ok(Some("v".into()))).is_err());

        // Corrupt JSON on disk must fail closed in update_json and leave disk untouched.
        fs::write(dir.join("corrupt.json"), "{not valid json").unwrap();
        let parse_err = store
            .update_json("corrupt.json", || json!({}), |_| Ok(()))
            .expect_err("corrupt JSON must propagate parse error");
        assert!(parse_err.contains("parse durable JSON"), "unexpected err: {parse_err}");
        assert_eq!(
            fs::read_to_string(dir.join("corrupt.json")).unwrap(),
            "{not valid json"
        );

        // Closure error must leave existing value unchanged.
        store.try_set("keep.key", "v1", false).unwrap();
        let closure_err = store
            .update("keep.key", |_| Err("abort-rmw".into()))
            .expect_err("closure error must propagate");
        assert_eq!(closure_err, "abort-rmw");
        assert_eq!(store.try_get("keep.key").unwrap().as_deref(), Some("v1"));

        // Deterministic I/O failure: a directory at the key path prevents read and atomic rename.
        fs::create_dir_all(dir.join("blocked.key")).unwrap();
        assert!(store.try_get("blocked.key").is_err());
        assert!(store.try_set("blocked.key", "val", false).is_err());
        assert!(store.update("blocked.key", |_| Ok(Some("val".into()))).is_err());

        // Hashed key sidecar writes atomically and round-trips through keys().
        let hashed_key = "weird/key with spaces";
        store.try_set(hashed_key, "ok", false).unwrap();
        assert_eq!(store.try_get(hashed_key).unwrap().as_deref(), Some("ok"));
        assert!(store.keys().iter().any(|k| k == hashed_key));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn password_change_rewraps_backup_and_purges_history_archives() {
        use handcash_primitives::vault::{
            change_vault_password, create_new_vault, unlock_vault_with_password, VaultError,
            VaultRecord,
        };

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-durable-pw-archive-{stamp}"));
        let store = DurableStore::open(dir.clone()).expect("open");

        let old_pw = "old-password-123";
        let new_pw = "new-password-456";
        let final_pw = "final-password-789";

        let created = create_new_vault("$Alice_1", old_pw, "main").unwrap();
        let old_json = serde_json::to_string(&created.record).unwrap();

        // Seed active vault plus prior backup and history copies encrypted with old_pw.
        assert!(store.set(VAULT_KEY, &old_json, false));
        assert!(store.set(VAULT_BACKUP_KEY, &old_json, false));
        let h1 = format!("{VAULT_HISTORY_PREFIX}1000.0");
        let h2 = format!("{VAULT_HISTORY_PREFIX}2000.1");
        assert!(store.set(&h1, &old_json, false));
        assert!(store.set(&h2, &old_json, false));

        // Sanity check: prior backup and history copies unlock with old_pw before rotation.
        let before_backup: VaultRecord =
            serde_json::from_str(&store.get(VAULT_BACKUP_KEY).unwrap()).unwrap();
        assert!(unlock_vault_with_password(&before_backup, old_pw).is_ok());

        // Rotate via the standard DurableStore::set path (used by state.rs::change_password).
        let rotated = change_vault_password(&created.record, old_pw, new_pw).unwrap();
        let rotated_json = serde_json::to_string(&rotated).unwrap();
        assert!(store.set(VAULT_KEY, &rotated_json, false));

        let active_after: VaultRecord =
            serde_json::from_str(&store.get(VAULT_KEY).unwrap()).unwrap();
        assert!(matches!(
            unlock_vault_with_password(&active_after, old_pw),
            Err(VaultError::WrongPassword)
        ));
        assert!(unlock_vault_with_password(&active_after, new_pw).is_ok());

        // Backup must remain for atomic recovery, rewrapped under new_pw and rejecting old_pw.
        let backup_after: VaultRecord =
            serde_json::from_str(&store.get(VAULT_BACKUP_KEY).unwrap()).unwrap();
        assert!(matches!(
            unlock_vault_with_password(&backup_after, old_pw),
            Err(VaultError::WrongPassword)
        ));
        assert!(unlock_vault_with_password(&backup_after, new_pw).is_ok());

        // All history entries must be deleted.
        let remaining_history: Vec<_> = store
            .keys()
            .into_iter()
            .filter(|k| k.starts_with(VAULT_HISTORY_PREFIX))
            .collect();
        assert!(
            remaining_history.is_empty(),
            "old history entries must be purged after password change: {remaining_history:?}"
        );

        // Explicit API with OS sealing active must keep vault + backup sealed and reject old passwords.
        let _ = fs::remove_dir_all(&dir);
        let sealed_dir = std::env::temp_dir().join(format!("hc-durable-pw-archive-sealed-{stamp}"));
        let sealed_store = DurableStore::open(sealed_dir.clone()).expect("open sealed");
        seal::with_test_override(seal::TestSealOverride::Key([0x33; 32]), || {
            assert!(sealed_store.set(VAULT_KEY, &rotated_json, false));
            assert!(sealed_store.set(&h1, &rotated_json, false));
            let rotated_final = change_vault_password(&rotated, new_pw, final_pw).unwrap();
            let final_json = serde_json::to_string(&rotated_final).unwrap();
            sealed_store
                .try_set_vault_after_password_change(&final_json)
                .expect("explicit password change persist");

            let raw_vault = fs::read_to_string(sealed_dir.join(VAULT_KEY)).unwrap();
            let raw_backup = fs::read_to_string(sealed_dir.join(VAULT_BACKUP_KEY)).unwrap();
            assert!(seal::is_sealed(&raw_vault), "active vault must stay sealed");
            assert!(seal::is_sealed(&raw_backup), "backup vault must stay sealed");

            let backup_rec: VaultRecord =
                serde_json::from_str(&sealed_store.get(VAULT_BACKUP_KEY).unwrap()).unwrap();
            assert!(matches!(
                unlock_vault_with_password(&backup_rec, new_pw),
                Err(VaultError::WrongPassword)
            ));
            assert!(unlock_vault_with_password(&backup_rec, final_pw).is_ok());
            assert!(sealed_store
                .keys()
                .into_iter()
                .all(|k| !k.starts_with(VAULT_HISTORY_PREFIX)));
        });
        let _ = fs::remove_dir_all(&sealed_dir);
    }
}
