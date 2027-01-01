// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust native mobile entrypoint hosting the shared Desktop `HandCashBootstrapApp`
//! (`handcash-app` VirtualDom + `aeon-native`) on Android (`GameActivity` `cdylib`) and iOS (`staticlib`, Phase 5).
//!
//! Storage invariant (upgrade-safe with `HANDCASH-MOBILE` Capacitor installs):
//! - `user_data_dir` = Android `Context.getFilesDir()`
//! - `durable_dir` = `Context.getFilesDir()/durable` (exact `DurableStorePlugin.java` layout)
//! - `brc39_archive_dir` = `Context.getNoBackupFilesDir()/brc39-archive` (exact `Brc39ArchivePlugin.java` layout)
//! Existing wallet vaults and durable records are read in place and never moved, merged, or deleted.

pub mod android_adapters;

use android_adapters::{AndroidClipboard, AndroidDeviceAuth, AndroidExternalLauncher, AndroidFileDialogs, AndroidKeychainSealer, AndroidSoftKeyboard, AndroidSoundPlayer};
use handcash_platform::{AppPaths, Clipboard, DeviceAuth, ExternalLauncher, FileDialogs, KeychainSealer, PlatformHost};
use handcash_shell::paths::{set_mobile_paths, MobilePathOverrides};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

/// Android `AppPaths` matching the existing Capacitor `HANDCASH-MOBILE` directory layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidAppPaths {
    files_dir: PathBuf,
    no_backup_dir: Option<PathBuf>,
}

impl AndroidAppPaths {
    /// Construct paths from Android `Context.getFilesDir()` and optional `Context.getNoBackupFilesDir()`.
    pub fn new(files_dir: PathBuf, no_backup_dir: Option<PathBuf>) -> Result<Self, String> {
        if files_dir.as_os_str().is_empty() {
            return Err("Android files_dir must not be empty".into());
        }
        let no_backup_dir = no_backup_dir.filter(|p| !p.as_os_str().is_empty());
        Ok(Self {
            files_dir,
            no_backup_dir,
        })
    }

    /// Local append-only BRC-39 archive root (`getNoBackupFilesDir()/brc39-archive`, falling back
    /// to `getFilesDir()/brc39-archive` if the host only supplied `getFilesDir()`).
    pub fn brc39_archive_dir(&self) -> PathBuf {
        self.no_backup_dir
            .as_ref()
            .unwrap_or(&self.files_dir)
            .join("brc39-archive")
    }
}

impl AppPaths for AndroidAppPaths {
    fn user_data_dir(&self) -> PathBuf {
        self.files_dir.clone()
    }

    fn durable_dir(&self) -> PathBuf {
        self.files_dir.join("durable")
    }
}

fn injected_paths_slot() -> &'static RwLock<Option<AndroidAppPaths>> {
    static SLOT: OnceLock<RwLock<Option<AndroidAppPaths>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

fn platform_host_slot() -> &'static RwLock<Option<PlatformHost>> {
    static SLOT: OnceLock<RwLock<Option<PlatformHost>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Record Android paths supplied by `HandCashActivity.onCreate` via JNI before `android_main`.
pub fn store_injected_android_paths(paths: AndroidAppPaths) {
    if let Ok(mut guard) = injected_paths_slot().write() {
        *guard = Some(paths);
    }
}

/// Read any Android paths previously injected via JNI.
pub fn injected_android_paths() -> Option<AndroidAppPaths> {
    injected_paths_slot().read().ok().and_then(|g| g.clone())
}

/// Lazily synthesize and cache 6x boosted WAV bytes per [`handcash_app::sound::WalletSound`]
/// so Android `SoundPool` clicks never re-synthesize PCM buffers on every tap.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn cached_mobile_wav(kind: handcash_app::sound::WalletSound) -> &'static [u8] {
    use handcash_app::sound::WalletSound;
    static CACHE: [OnceLock<Vec<u8>>; 9] = [const { OnceLock::new() }; 9];
    let idx = match kind {
        WalletSound::Success => 0,
        WalletSound::Error => 1,
        WalletSound::Copy => 2,
        WalletSound::Connect => 3,
        WalletSound::Approve => 4,
        WalletSound::Deny => 5,
        WalletSound::Unlock => 6,
        WalletSound::Receive => 7,
        WalletSound::Soft => 8,
    };
    CACHE[idx]
        .get_or_init(|| handcash_app::sound::synthesize_wav_with_gain(kind, 6.0))
        .as_slice()
}

/// Resolve Android `AppPaths`, preferring explicit JNI `getFilesDir()` / `getNoBackupFilesDir()`
/// and falling back to `AndroidApp::internal_data_path()` (`getFilesDir()`). Fails closed when
/// neither is present so Rust never invents a desktop or external-storage path on Android.
pub fn resolve_android_app_paths(
    injected: Option<AndroidAppPaths>,
    internal_data_path: Option<PathBuf>,
) -> Result<AndroidAppPaths, String> {
    if let Some(paths) = injected {
        return Ok(paths);
    }
    let files_dir = internal_data_path
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Android Context.getFilesDir() was not injected and AndroidApp::internal_data_path() is unavailable".to_string())?;
    AndroidAppPaths::new(files_dir, None)
}

/// Inject `AndroidAppPaths` into `handcash_shell::paths` (`MobilePathOverrides`) and construct
/// the fail-closed [`PlatformHost`] bound to those paths, preserving any previously registered
/// `sealer` and `device_auth` adapters when the paths already match.
pub fn install_android_app_paths(paths: AndroidAppPaths) -> PlatformHost {
    let overrides = MobilePathOverrides {
        user_data_dir: paths.user_data_dir(),
        durable_dir: paths.durable_dir(),
        brc39_archive_dir: paths.brc39_archive_dir(),
    };
    set_mobile_paths(overrides);
    if let Ok(mut guard) = platform_host_slot().write() {
        if let Some(existing) = guard.as_mut() {
            existing.paths = Arc::new(paths);
            return existing.clone();
        }
        let host = PlatformHost::with_paths(Arc::new(paths));
        *guard = Some(host.clone());
        return host;
    }
    PlatformHost::with_paths(Arc::new(paths))
}

/// Inject `AndroidAppPaths` plus concrete Android `KeychainSealer` and `DeviceAuth` adapters
/// into [`PlatformHost`] (and register the Keystore seal key provider with `handcash_shell::seal`).
pub fn install_android_host(
    paths: AndroidAppPaths,
    sealer: Arc<AndroidKeychainSealer>,
    device_auth: Arc<AndroidDeviceAuth>,
) -> PlatformHost {
    sealer.register_with_shell_seal();
    let device_auth_dyn: Arc<dyn DeviceAuth> = device_auth;
    handcash_platform::register_device_auth(Arc::clone(&device_auth_dyn));
    let mut host = install_android_app_paths(paths);
    host.sealer = sealer as Arc<dyn KeychainSealer>;
    host.device_auth = device_auth_dyn;
    if let Ok(mut guard) = platform_host_slot().write() {
        *guard = Some(host.clone());
    }
    host
}

/// Return the installed mobile [`PlatformHost`], if initialized.
pub fn installed_platform_host() -> Option<PlatformHost> {
    platform_host_slot().read().ok().and_then(|g| g.clone())
}

#[cfg(target_os = "android")]
mod android_entry {
    use super::*;
    use dioxus::prelude::VirtualDom;
    use handcash_app::{AppServices, HandCashBootstrapApp, StartupHandle, StartupPhase};
    use jni::objects::{JClass, JString};
    use jni::sys::jfloat;
    use jni::JNIEnv;
    use std::ffi::CString;
    use std::io::Write;
    use std::os::raw::{c_char, c_int};
    use std::time::Instant;

    const ANDROID_LOG_INFO: c_int = 4;
    const ANDROID_LOG_ERROR: c_int = 6;
    const LOG_TAG: &str = "HandCashMobile";
    const MAX_LOGCAT_CHUNK: usize = 3500;

    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }

    fn logcat_write(prio: c_int, msg: &str) {
        let Ok(tag) = CString::new(LOG_TAG) else {
            return;
        };
        let bytes = msg.as_bytes();
        if bytes.is_empty() {
            return;
        }
        for chunk in bytes.chunks(MAX_LOGCAT_CHUNK) {
            let safe = String::from_utf8_lossy(chunk).replace('\0', " ");
            if let Ok(text) = CString::new(safe) {
                unsafe {
                    __android_log_write(prio, tag.as_ptr(), text.as_ptr());
                }
            }
        }
    }

    fn log_info(msg: &str) {
        eprintln!("{msg}");
        logcat_write(ANDROID_LOG_INFO, msg);
    }

    fn log_error(msg: &str) {
        eprintln!("{msg}");
        logcat_write(ANDROID_LOG_ERROR, msg);
    }

    fn install_mobile_crash_log(user_data_dir: Option<PathBuf>) {
        static HOOK_INSTALLED: std::sync::Once = std::sync::Once::new();
        static LOG_DIR: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();
        let slot = LOG_DIR.get_or_init(|| RwLock::new(None));
        if let Some(dir) = user_data_dir {
            if let Ok(mut guard) = slot.write() {
                *guard = Some(dir);
            }
        }
        HOOK_INSTALLED.call_once(|| {
            let default_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                let bt = std::backtrace::Backtrace::force_capture();
                let payload = format!("PANIC: {info}\n{bt}");
                logcat_write(ANDROID_LOG_ERROR, &payload);
                if let Some(user_data_dir) = slot.read().ok().and_then(|g| g.clone()) {
                    let dir = user_data_dir.join("logs");
                    let _ = std::fs::create_dir_all(&dir);
                    if let Ok(mut file) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(dir.join("handcash-mobile-crash.log"))
                    {
                        let _ = writeln!(file, "{payload}");
                    }
                }
                default_hook(info);
            }));
        });
    }

    /// Called by `io.handcash.mobile.HandCashActivity.onCreate()` before `super.onCreate()`
    /// to inject `Context.getFilesDir()` and `Context.getNoBackupFilesDir()`.
    #[no_mangle]
    pub extern "system" fn Java_io_handcash_mobile_HandCashActivity_nativeSetAppPaths(
        mut env: JNIEnv,
        _class: JClass,
        files_dir: JString,
        no_backup_dir: JString,
    ) {
        let files: String = match env.get_string(&files_dir) {
            Ok(s) => s.into(),
            Err(_) => return,
        };
        let no_backup: Option<PathBuf> = if no_backup_dir.is_null() {
            None
        } else {
            env.get_string(&no_backup_dir)
                .ok()
                .map(|s| PathBuf::from(String::from(s)))
        };
        if let Ok(paths) = AndroidAppPaths::new(PathBuf::from(files), no_backup) {
            store_injected_android_paths(paths.clone());
            let _ = install_android_app_paths(paths);
        }
    }

    /// Called by `io.handcash.mobile.HandCashActivity.onCreate()` to wire the Android Keystore
    /// vault sealer (`handcash_vault_seal_v1`) and `DeviceAuth` (`handcash_device_unlock_v3/v2/v1`)
    /// JNI adapters onto the installed [`PlatformHost`] and `handcash_shell::seal`.
    #[no_mangle]
    pub extern "system" fn Java_io_handcash_mobile_HandCashActivity_nativeRegisterAdapters(
        env: JNIEnv,
        _class: JClass,
        host_obj: jni::objects::JObject,
    ) {
        let Ok(seal_vm) = env.get_java_vm() else { return };
        let Ok(auth_vm) = env.get_java_vm() else { return };
        let Ok(clip_vm) = env.get_java_vm() else { return };
        let Ok(kb_vm) = env.get_java_vm() else { return };
        let Ok(pick_vm) = env.get_java_vm() else { return };
        let Ok(sound_vm) = env.get_java_vm() else { return };
        let Ok(launch_vm) = env.get_java_vm() else { return };
        let Ok(seal_ref) = env.new_global_ref(&host_obj) else { return };
        let Ok(auth_ref) = env.new_global_ref(&host_obj) else { return };
        let Ok(clip_ref) = env.new_global_ref(&host_obj) else { return };
        let Ok(kb_ref) = env.new_global_ref(&host_obj) else { return };
        let Ok(pick_ref) = env.new_global_ref(&host_obj) else { return };
        let Ok(sound_ref) = env.new_global_ref(&host_obj) else { return };
        let Ok(launch_ref) = env.new_global_ref(&host_obj) else { return };

        let sealer = Arc::new(AndroidKeychainSealer::new(Arc::new(
            android_adapters::jni_bridge::JniSealKeyProvider::new(seal_vm, seal_ref),
        )));
        let device_auth = Arc::new(AndroidDeviceAuth::new(Arc::new(
            android_adapters::jni_bridge::JniDeviceAuthBackend::new(auth_vm, auth_ref),
        )));
        let clipboard = Arc::new(AndroidClipboard::new(Arc::new(
            android_adapters::jni_bridge::JniClipboardBackend::new(clip_vm, clip_ref),
        )));
        let soft_keyboard = Arc::new(AndroidSoftKeyboard::new(Arc::new(
            android_adapters::jni_bridge::JniSoftKeyboardBackend::new(kb_vm, kb_ref),
        )));
        let file_dialogs = Arc::new(AndroidFileDialogs::new(Arc::new(
            android_adapters::jni_bridge::JniFilePickerBackend::new(pick_vm, pick_ref),
        )));
        let sound_player = Arc::new(AndroidSoundPlayer::new(Arc::new(
            android_adapters::jni_bridge::JniSoundBackend::new(sound_vm, sound_ref),
        )));
        let external_launcher = Arc::new(AndroidExternalLauncher::new(Arc::new(
            android_adapters::jni_bridge::JniExternalLauncherBackend::new(launch_vm, launch_ref),
        )));
        sealer.register_with_shell_seal();
        handcash_platform::register_device_auth(device_auth.clone() as Arc<dyn DeviceAuth>);
        handcash_platform::register_clipboard(clipboard.clone() as Arc<dyn Clipboard>);
        handcash_platform::register_file_dialogs(file_dialogs.clone() as Arc<dyn FileDialogs>);
        handcash_platform::register_external_launcher(external_launcher.clone() as Arc<dyn ExternalLauncher>);
        handcash_app::sound::register_platform_player(Arc::new(move |kind| {
            // Boost subtle desktop SFX (-28 dBFS) so SoundPool playback is clearly audible on phone speakers.
            let wav = crate::cached_mobile_wav(kind);
            sound_player.play(kind.slug(), wav);
        }));
        log_info("[handcash-mobile] registered Android SoundPool SFX player");
        aeon_native::set_clipboard_provider(Arc::new(
            handcash_app::platform::PlatformClipboardProvider,
        ));
        aeon_native::set_soft_keyboard_provider(soft_keyboard);

        if let Some(paths) = injected_android_paths() {
            let mut host = install_android_host(paths, sealer, device_auth);
            host.clipboard = clipboard as Arc<dyn Clipboard>;
            host.file_dialogs = file_dialogs as Arc<dyn FileDialogs>;
            host.launcher = external_launcher as Arc<dyn ExternalLauncher>;
            if let Ok(mut guard) = platform_host_slot().write() {
                *guard = Some(host);
            }
        }
    }

    /// Called by `io.handcash.mobile.HandCashActivity` when Android `WindowInsetsCompat`
    /// (system bars, display cutout, or IME soft keyboard) changes, in logical dp.
    #[no_mangle]
    pub extern "system" fn Java_io_handcash_mobile_HandCashActivity_nativeSetViewportInsets(
        _env: JNIEnv,
        _class: JClass,
        safe_top: jfloat,
        safe_right: jfloat,
        safe_bottom: jfloat,
        safe_left: jfloat,
        ime_bottom: jfloat,
    ) {
        let safe = aeon_native::InsetEdges::new(
            safe_top.max(0.0),
            safe_right.max(0.0),
            safe_bottom.max(0.0),
            safe_left.max(0.0),
        );
        let keyboard = aeon_native::InsetEdges::new(0.0, 0.0, ime_bottom.max(0.0), 0.0);
        aeon_native::set_viewport_insets(aeon_native::ViewportInsets::new(safe, keyboard));
    }

    fn active_services_slot() -> &'static RwLock<Option<Arc<AppServices>>> {
        static SLOT: OnceLock<RwLock<Option<Arc<AppServices>>>> = OnceLock::new();
        SLOT.get_or_init(|| RwLock::new(None))
    }

    /// Called by `io.handcash.mobile.HandCashActivity.onResume()` when the Android app
    /// returns to foreground so holding freshness and fast catch-up sync run immediately.
    #[no_mangle]
    pub extern "system" fn Java_io_handcash_mobile_HandCashActivity_nativeOnResume(
        _env: JNIEnv,
        _class: JClass,
    ) {
        if let Some(svc) = active_services_slot().read().ok().and_then(|g| g.clone()) {
            svc.on_app_resumed();
        }
    }

    /// Android `GameActivity` native entrypoint launched by `android-activity`.
    #[no_mangle]
    pub fn android_main(app: aeon_native::AndroidApp) {
        let paths = match resolve_android_app_paths(
            injected_android_paths(),
            app.internal_data_path(),
        ) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("[handcash-mobile] fatal: {err}");
                panic!("HandCash mobile storage initialization failed: {err}");
            }
        };
        let host = install_android_app_paths(paths);
        install_mobile_crash_log(Some(host.paths.user_data_dir()));
        handcash_app::theme::register_bundled_fonts();

        let t0 = Instant::now();
        let (tx, rx) = tokio::sync::watch::channel(StartupPhase::Loading {
            label: "Starting HandCash…",
            step: 0,
            total: 3,
        });

        std::thread::Builder::new()
            .name("handcash-mobile-bootstrap".into())
            .spawn(move || {
                let res = AppServices::open_default_with_progress(|label, step, total| {
                    eprintln!(
                        "[mobile-startup] phase {step}/{total}: {label} ({}ms)",
                        t0.elapsed().as_millis()
                    );
                    let _ = tx.send(StartupPhase::Loading { label, step, total });
                });
                match res {
                    Ok(services) => {
                        services.start_bridge();
                        eprintln!("[mobile-startup] ready ({}ms)", t0.elapsed().as_millis());
                        if let Ok(mut guard) = active_services_slot().write() {
                            *guard = Some(Arc::clone(&services));
                        }
                        let _ = tx.send(StartupPhase::Ready(services));
                    }
                    Err(err) => {
                        eprintln!("[mobile-startup] failed ({}ms): {err}", t0.elapsed().as_millis());
                        let _ = tx.send(StartupPhase::Failed(err));
                    }
                }
            })
            .expect("spawn HandCash mobile bootstrap thread");

        let config = aeon_native::AeonAppConfig {
            title: "HandCash".to_string(),
            app_id: Some("io.handcash.mobile".to_string()),
            icon: None,
            width: 390.0,
            height: 844.0,
            background: Some(aeon_native::Color::BLACK),
            ..Default::default()
        };

        let dom = VirtualDom::new(HandCashBootstrapApp);
        dom.provide_root_context(StartupHandle { rx });
        aeon_native::run_virtual_dom_android(dom, config, app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_shell::durable::DurableStore;
    use handcash_shell::paths::{brc39_archive_dir, clear_mobile_paths, durable_dir_override, user_data_dir};
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    static PATH_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-mobile-app-{tag}-{nanos}"))
    }

    #[test]
    fn android_app_paths_match_capacitor_layout() {
        let files = PathBuf::from("/data/user/0/io.handcash.mobile/files");
        let no_backup = PathBuf::from("/data/user/0/io.handcash.mobile/no_backup");
        let paths = AndroidAppPaths::new(files.clone(), Some(no_backup.clone())).unwrap();

        assert_eq!(paths.user_data_dir(), files);
        assert_eq!(paths.durable_dir(), files.join("durable"));
        assert_eq!(paths.brc39_archive_dir(), no_backup.join("brc39-archive"));

        let fallback = AndroidAppPaths::new(files.clone(), None).unwrap();
        assert_eq!(fallback.durable_dir(), files.join("durable"));
        assert_eq!(fallback.brc39_archive_dir(), files.join("brc39-archive"));

        assert!(AndroidAppPaths::new(PathBuf::new(), None).is_err());
    }

    #[test]
    fn resolve_android_app_paths_prefers_jni_falls_back_and_fails_closed() {
        let jni_files = PathBuf::from("/data/user/0/io.handcash.mobile/files");
        let jni_no_backup = PathBuf::from("/data/user/0/io.handcash.mobile/no_backup");
        let jni = AndroidAppPaths::new(jni_files.clone(), Some(jni_no_backup.clone())).unwrap();
        let resolved = resolve_android_app_paths(
            Some(jni.clone()),
            Some(PathBuf::from("/fallback/files")),
        )
        .unwrap();
        assert_eq!(resolved, jni);

        let fallback = resolve_android_app_paths(None, Some(jni_files.clone())).unwrap();
        assert_eq!(fallback.user_data_dir(), jni_files);
        assert_eq!(fallback.durable_dir(), jni_files.join("durable"));

        assert!(resolve_android_app_paths(None, None).is_err());
        assert!(resolve_android_app_paths(None, Some(PathBuf::new())).is_err());
    }

    #[test]
    fn install_android_app_paths_redirects_shell_and_preserves_capacitor_vault() {
        let _guard = PATH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_mobile_paths();

        let root = temp_root("capacitor-preserve");
        let files_dir = root.join("files");
        let durable_dir = files_dir.join("durable");
        let no_backup_dir = root.join("no_backup");
        std::fs::create_dir_all(&durable_dir).unwrap();

        // Simulate an existing Capacitor DurableStorePlugin vault file on disk.
        let vault_sentinel = r#"{"version":1,"sentinel":"capacitor-existing"}"#;
        std::fs::write(durable_dir.join("handcash.brc100.vault.v1"), vault_sentinel).unwrap();

        let paths = AndroidAppPaths::new(files_dir.clone(), Some(no_backup_dir.clone())).unwrap();
        let host = install_android_app_paths(paths);
        assert_eq!(host.paths.user_data_dir(), files_dir);
        assert_eq!(host.paths.durable_dir(), durable_dir);
        assert_eq!(user_data_dir(), files_dir);
        assert_eq!(durable_dir_override(), Some(durable_dir.clone()));
        assert_eq!(brc39_archive_dir(), no_backup_dir.join("brc39-archive"));

        // Opening DurableStore::open_default() reads the existing Capacitor vault in place
        // without moving, merging, or modifying it.
        let store = DurableStore::open_default().unwrap();
        assert_eq!(store.dir(), durable_dir.as_path());
        assert!(store.has_vault_file());
        assert_eq!(store.get("handcash.brc100.vault.v1").as_deref(), Some(vault_sentinel));

        // Re-installing paths (as android_main does after nativeRegisterAdapters) keeps
        // previously installed sealer/device_auth adapters instead of resetting to defaults.
        struct DummySealProvider;
        impl handcash_shell::seal::SealKeyProvider for DummySealProvider {
            fn load_existing_key(&self) -> Result<Option<zeroize::Zeroizing<[u8; 32]>>, String> {
                Ok(Some(zeroize::Zeroizing::new([7u8; 32])))
            }
            fn load_or_create_key(&self) -> Result<zeroize::Zeroizing<[u8; 32]>, String> {
                Ok(zeroize::Zeroizing::new([7u8; 32]))
            }
        }
        struct DummyAuthBackend;
        impl android_adapters::DeviceAuthBackend for DummyAuthBackend {
            fn raw_status(&self) -> Result<android_adapters::RawAndroidDeviceAuthStatus, String> {
                Ok(android_adapters::RawAndroidDeviceAuthStatus {
                    available: true,
                    enrolled: true,
                    strong_box: true,
                    hardware_backed: true,
                    label: None,
                })
            }
            fn enroll(&self, _secret: &[u8], _prompt: &str) -> Result<(), String> { Ok(()) }
            fn unlock(&self, _prompt: &str) -> Result<Vec<u8>, String> { Ok(vec![1]) }
            fn clear(&self) -> Result<(), String> { Ok(()) }
        }
        let paths2 = AndroidAppPaths::new(files_dir.clone(), Some(no_backup_dir.clone())).unwrap();
        let sealer = Arc::new(AndroidKeychainSealer::new(Arc::new(DummySealProvider)));
        let device_auth = Arc::new(AndroidDeviceAuth::new(Arc::new(DummyAuthBackend)));
        let _ = install_android_host(paths2.clone(), sealer, device_auth);
        let after = install_android_app_paths(paths2);
        assert!(after.sealer.is_available());
        assert!(after.device_auth.status().available);
        assert!(after.device_auth.status().enrolled);
        handcash_shell::seal::clear_seal_key_provider();

        clear_mobile_paths();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cached_mobile_wav_reuses_boosted_buffers_for_all_sounds() {
        for kind in handcash_app::sound::WalletSound::ALL {
            let first = cached_mobile_wav(kind);
            let second = cached_mobile_wav(kind);
            assert!(std::ptr::eq(first.as_ptr(), second.as_ptr()));
            assert_eq!(first.len(), second.len());
            assert_eq!(&first[0..4], b"RIFF");
            assert_eq!(first, handcash_app::sound::synthesize_wav_with_gain(kind, 6.0).as_slice());
        }
    }
}
