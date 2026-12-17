# Rust Mobile HandCash Plan (Android First, Then iOS)

**Status:** Scoped (plan only — no source changes)  
**Target:** Pure-Rust `handcash-app` (`aeon-native`: Taffy + Parley + Vello/wgpu, `AeonTreeApp` / `native_ui`) replacing the Capacitor + TypeScript/React shell in `HANDCASH-MOBILE`, Android first, then iOS.  
**Branch / Guardrail:** All Rust work lives on `rust`; `HANDCASH-MOBILE` stays the shipping mobile shell until Rust mobile achieves upgrade-safe parity and passes hardware + crypto sign-off.

---

## 1. What Already Exists in `native-desktop/`

Verified directly in the current `rust` branch:

| Area | Path | Current State |
|---|---|---|
| Mobile feature flag | `native-desktop/crates/handcash-app/Cargo.toml` | Empty opt-in feature `mobile = []`; default `aeon` feature currently pulls `dep:aeon-servo` unconditionally. Desktop-only deps (`arboard`, `open`, `rfd`) are already gated to `any(target_os = "linux", target_os = "macos", target_os = "windows")`. |
| Mobile release profile | `native-desktop/Cargo.toml` | `[profile.mobile-release]` inherits `release` with `opt-level = "z"`, `lto = "thin"`, `codegen-units = 1`, `strip = true`. |
| Target-gated OS deps | `native-desktop/Cargo.toml` | `ctrlc` and `open` gated to desktop; `keyring` gated to Linux, Windows (`windows-native`), and `any(target_os = "macos", target_os = "ios")` (`apple-native`). Android has no `keyring` dep. |
| Platform paths | `native-desktop/src/paths.rs` | Has `#[cfg(any(target_os = "macos", target_os = "ios"))]` (`$HOME/Library/Application Support/HandCashDesktopNative`) and `#[cfg(target_os = "android")]` (`$HOME/HandCashDesktopNative`). **Gap:** neither matches Capacitor's existing mobile durable directory (Section 4). |
| Vault sealing | `native-desktop/src/seal.rs` | `keyring::Entry` gated by `#[cfg(not(target_os = "android"))]`. `#[cfg(target_os = "android")]` stubs return `Err("OS credential store requires Android Keystore adapter")`. |
| Platform capability traits | `native-desktop/crates/handcash-platform/src/lib.rs` | Already defines `PLATFORM` (`"android"` / `"ios"`), `IS_DESKTOP`, `IS_MOBILE`, device labels, and traits `AppPaths`, `KeychainSealer`, `DeviceAuth`, `Clipboard`, `ExternalLauncher`, `FileDialogs`, `ShareAndMedia`, `QrScanner`, plus fail-closed `UnsupportedPlatform`. |
| Pure-Rust UI shell | `native-desktop/crates/handcash-app/src/native_ui/` | Pure `aeon-native` (`AeonTreeApp` + `run_tree_app`, zero Dioxus / zero WebView) exists across 6 modules (`mod.rs`, `auth.rs`, `bootstrap.rs`, `dashboard.rs`, `panels.rs`, `permissions.rs`). |
| Statecharts & wallet core | `handcash-machines`, `handcash-engine`, `handcash-storage`, `handcash-shell` | 62 / 62 TS statecharts ported (`handcash-machines`, 297 tests); SQLite WAL toolbox + BRC-38/39 + BRC-249 account-holding (`ensure_holding_fresh`, displaced-holder `handover`, `HCX1` sealing) + in-process `brc100_server` (`:3321`/`:2121`/`:3340`) exist in Rust. |

---

## 2. `HANDCASH-MOBILE` Native Feature Inventory (Replacements Required)

From `../HANDCASH-MOBILE` (`package.json`, `vite.config.ts`, `capacitor.config.ts`, `src/bridge.ts`, `native-android/*.java`, `native-ios/*.swift`):

| Existing Capacitor / Native Piece | Where Used in `HANDCASH-MOBILE` | Rust Mobile Replacement |
|---|---|---|
| `@capacitor/app` | Lifecycle (`appStateChange`), `appUrlOpen`, `getLaunchUrl`, Android back button | `GameActivity` / `UIApplicationDelegate` lifecycle callbacks + `peerpay:`/`brc29:` intent/URL forwarding into Rust `decideWalletDeepLink` + Android `OnBackPressedCallback` -> Aeon nav event. |
| `@capacitor/keyboard` (`resize: 'none'`) | `src/capacitorKeyboard.ts` | Android `WindowInsetsCompat.Type.ime()` + `InputMethodManager` (with `adjustNothing` / non-shrinking layout + scroll-into-view); iOS `UIKeyboardWillChangeFrameNotification` feeding `aeon-native` keyboard insets. |
| `@capacitor/status-bar` (`overlaysWebView: false`) | `src/mobileChromeTheme.ts` | Android `WindowInsetsControllerCompat` (edge-to-edge + light/dark bars synced to `AeonMode`); iOS `preferredStatusBarStyle` + safe-area insets. |
| `@capacitor/local-notifications` | `src/backgroundRuntime.ts` (channels `handcash-sync`, `handcash-receive-v2`, `handcash-permission-v2`, `handcash-update-v2`) | Android `NotificationManagerCompat` + channel setup + `POST_NOTIFICATIONS` runtime permission; iOS `UNUserNotificationCenter`. |
| `@capawesome-team/capacitor-android-foreground-service` | `src/backgroundRuntime.ts` (`FOREGROUND_SERVICE_SPECIAL_USE`, `WAKE_LOCK`) | Dedicated Kotlin/Java Android `Service` bound to Rust runtime for active `:3321` BRC-100 bridge, calls, and handover/sync draining. (Android-only; iOS forbids persistent background HTTP.) |
| `@zxing/browser` | WebView `<video>` / `getUserMedia` QR scan (unavailable without WebView) | `handcash_platform::QrScanner`: Android CameraX YUV analyzer -> pure-Rust decoder (`rqrr`/`rxing`, zero Play Services required) or ML Kit; iOS `AVCaptureSession` + `AVCaptureMetadataOutput` (`.qr`). |
| `DurableStorePlugin.java` / `DurableStore.swift` | `window.handcash.storageGetSync` / `SetSync` (`getFilesDir()/durable` on Android; `Application Support/durable` + `isExcludedFromBackup` on iOS) | Rust `handcash_shell::durable::DurableStore` directly pointed at the exact same directory via `AppPaths` (filename/hash/sidecar layout already matches 1:1). |
| `DeviceAuthPlugin.java` / `DeviceAuthPlugin.swift` | Biometric/passcode DEK unlock (`StrongBox`/TEE + `BiometricPrompt`; iOS Keychain + `LAContext`) + Android `bringToFront` / `releasePromptFocus` | Thin JNI / Swift `handcash_platform::DeviceAuth` adapter preserving exact Android Keystore aliases (`handcash_device_unlock_v3/v2/v1` + `SharedPreferences("handcash_device_auth")`) and iOS Keychain item (`io.handcash.mobile.device-unlock` / `vault-dek-v1`), plus `Activity` focus handoff. |
| `Brc100LocalBridgePlugin.java` + `BoundedHttpRequest.java` | Android localhost `:3321` BRC-100 server + BRC-219 prompt deadline hold | Pure-Rust `handcash_shell::brc100_server` in-process (already implements `:3321`/`:2121`, BRC-185, CORS, BRC-219 deadline hold). Keep Android `network_security_config.xml` scoping cleartext HTTP to loopback only. |
| `AppBrowserGuestPlugin.java` + `appBrowserBridgeShim.ts` | In-app dApp tabs laid over the wallet panel (`channel: 'in-app'`, hidden on permission prompt) | Native Android `WebView` / iOS `WKWebView` overlay sized to the `AeonTree` browser panel rect, injecting the JS bridge shim and taking authentic origin from native `WebView`/`WKFrameInfo` (never page-supplied). Must drop/hide immediately on `setPromptOpen(true)`. |
| `Brc39ArchivePlugin.java` / `Brc39ArchivePlugin.swift` | Local BRC-39 archive read/write/list | Rust `handcash_shell::brc39_archive` pointed at the existing mobile archive path + native share/SAF export if requested. |
| `BackgroundHealthPlugin.java` | Battery optimization exemption + standby/Doze telemetry | Thin Android JNI helper (`PowerManager.isIgnoringBatteryOptimizations`, `UsageStatsManager.getAppStandbyBucket`). |
| `CrashReportPlugin.java` / `CrashReportPlugin.swift` + `RendererRecovery.java` | Previous-run crash capture into log ring | Rust panic hook + Android `UncaughtExceptionHandler` / iOS crash file drained into `host_log` (strictly adhering to `logs-carry-no-identity` redaction). |
| `SaveImagePlugin`, `ShareTextPlugin`, `SystemBrowserPlugin` | Gallery save, OS share sheet, external browser (`openExternal`) | `handcash_platform::{ShareAndMedia, ExternalLauncher}` via Android `MediaStore`, `Intent.ACTION_SEND`, `Intent.ACTION_VIEW`; iOS `PHPhotoLibrary`, `UIActivityViewController`, `UIApplication.open`. |
| WebView `navigator.clipboard` | Copy/paste in UI & 60s secret auto-clear | `handcash_platform::Clipboard` + `aeon-native` clipboard hook: Android `ClipboardManager` (`ClipDescription.EXTRA_IS_SENSITIVE` on API 33+ for secrets); iOS `UIPasteboard.setItems` (`localOnly`, `expirationDate`). |
| `src/mobileUpdate.ts` | Android sideload GitHub Releases check + APK download | Port check/status flow to Rust `release_update.rs` + Android `ExternalLauncher` / `FileProvider` APK install intent (iOS stays App Store / TestFlight only). |

---

## 3. Technical Gap Analysis

### 3.1 `aeon-native` (Taffy + Parley + Vello / wgpu) on Android & iOS

Inspected `~/.cargo/registry/src/*/aeon-native-0.2.8/`:

- **What already works / cross-compiles:** `taffy 0.9`, `parley 0.6`, `kurbo 0.12`, `peniko 0.5`, `cssparser 0.35`, `selectors 0.32`, `aeon-core`, `aeon-primitives`, `aeon-ui`. `arboard` is already target-gated to desktop in `aeon-native/Cargo.toml`.
- **GPU backend (`vello 0.6` + `wgpu 26`):**
  - **Android:** Vello requires compute shaders -> **Vulkan 1.1+** via `wgpu` (GLES does not run Vello's compute pipeline). Supported on modern Android (API 29+/30+ with Vulkan drivers), but buggy drivers on older Mali/PowerVR/Adreno GPUs and some emulators are a real compatibility risk (see Section 7).
  - **iOS:** Metal compute shaders via `wgpu` on iOS 15+ (A12+); mature and well-supported.
- **Hard blockers inside `aeon-native 0.2.8` that MUST be fixed upstream (or patched) before mobile runs:**
  1. **Unconditional `accesskit_unix`:** `aeon-native/Cargo.toml` depends unconditionally on `accesskit_winit = { version = "0.34", features = ["accesskit_unix", "tokio", "rwh_06"] }` and `tree_runtime.rs` constructs `accesskit_winit::Adapter` unconditionally. On Android/iOS this must be target-gated (disabled initially, then wired to `accesskit_android` / UIAccessibility).
  2. **Android `EventLoop` wiring:** `winit = "0.30"` has neither `android-game-activity` nor `android-native-activity` enabled, and `run_tree_app` calls `EventLoop::with_user_event().build()` without accepting `AndroidApp` via `EventLoopBuilderExtAndroid::with_android_app`.
  3. **No `ApplicationHandler::suspended` / `wgpu::Surface` rebuild:** `WinitTreeApp` does not implement `suspended()` and `resumed()` returns early if `self.window.is_some()`. On Android, backgrounding destroys `ANativeWindow`; `aeon-native` MUST drop `wgpu::Surface` (keeping `wgpu::Device`/`Queue` or cleanly recreating `GpuState` + `Window`) on `suspended` and recreate the surface on `resumed` without resetting `AeonTreeApp` state. On iOS, rendering must pause in background to avoid watchdog / background Metal kills.
  4. **Zero touch handling:** `tree_runtime.rs` and `runtime.rs` only match `CursorMoved`, `MouseInput`, `MouseWheel`, `KeyboardInput`, and `Ime` — **`WindowEvent::Touch` is not matched at all.** `aeon-native` needs a touch controller: tap -> pointer press/click, vertical/horizontal drag -> smooth touch scrolling with momentum/overscroll and tap-cancel slop, long-press (selection/copy), and suppression of sticky `:hover` states on touch devices.
  5. **Soft keyboard & IME gaps:** `tree_runtime.rs` already tracks `ImeOwner`, `WindowEvent::Ime(Enabled|Disabled|Preedit|Commit)`, `set_ime_allowed`, `set_ime_purpose(Normal|Password)`, and `set_ime_cursor_area`, **but** mobile needs: explicit Android `showSoftInput`/`hideSoftInput` on editable focus via `GameActivity` JNI, input-type hints (numeric/decimal for amount pads, email/URI), backspace handling when preedit is empty, and focused-input scroll-into-view when the soft keyboard covers the lower viewport.
  6. **Safe areas hardcoded to zero:** `aeon-native-0.2.8/src/css/values.rs:354-370` evaluates `env(safe-area-inset-top|right|bottom|left)` and `env(keyboard-inset-*)` to `0.0px` (`is_desktop_zero`). Must be replaced with live platform-supplied `ViewportInsets` injected from `WindowInsetsCompat` (Android) / `UIWindow.safeAreaInsets` + keyboard frame (iOS), triggering CSS re-resolution + Taffy relayout.
  7. **Pluggable clipboard & fonts:** `aeon-native/src/clipboard.rs` returns `None` on non-desktop targets -> expose a `ClipboardProvider` trait so paste inside text fields uses Android `ClipboardManager` / iOS `UIPasteboard`. Bundle primary UI + emoji/symbol fallback fonts via `register_font_bytes` and ensure `yeslogic-fontconfig-sys` is never pulled on Android/iOS.
  8. **Decouple `aeon-servo` from `handcash-app`'s `aeon` feature:** `handcash-app/Cargo.toml` currently ties `dep:aeon-servo` to `aeon`. Mobile must compile `aeon-native` without `aeon-servo` (and use native Android `WebView` / iOS `WKWebView` for dApp guest tabs; Apple forbids non-WebKit engines on iOS anyway).

### 3.2 App Entry Point, Lifecycle & Wallet-Layer / Account-Holding Rules

- **Android entry point:** Rust compiles as `cdylib` (`libhandcash_mobile.so`) loaded by a thin Kotlin/Java `HandCashActivity : GameActivity()` (`AppCompatActivity` base is mandatory for `BiometricPrompt`, `WindowInsetsCompat`, CameraX, and `ActivityResultLauncher`). Entry point: `#[no_mangle] pub extern "C" fn android_main(app: AndroidApp)`.
- **iOS entry point:** Rust compiles as `staticlib` (`libhandcash_mobile.a` packaged in `HandCashMobile.xcframework`) linked into a thin Swift UIKit host (`UIApplicationDelegate` / `UISceneDelegate`), bridging `winit` iOS lifecycle, `openURL`, `LAContext`, `AVFoundation`, `WKWebView`, and `UNUserNotificationCenter`.
- **Mandatory `AGENTS.md` wallet-layer & BRC-249 invariants on mobile:**
  - **Five-layer separation unchanged:** `custody` (`vault`), `localState` (SQLite Toolbox + durable store), `chainIngest` (`refreshFromChain` — Dashboard Refresh only), `historyReplica` (BRC-39 backup/restore), `balanceView` (spendable from `localState`). Recompose (`recomposeWallet`: history then chain) runs ONLY on Unlock, History restore, Pair Sync, or one-time Capacitor-to-Rust migration — never on Dashboard Refresh. Settings restore is merge-only.
  - **Cooperative account holding (BRC-208/BRC-249):** Zero prompts, zero Take-over confirm, zero manual Move button. Selecting an account held elsewhere opens view-only (`VIEW`, cached balance, no Toolbox). Only a spend runs `takeViewedAccountForSpend` (`accountMoveMachine`: `dialing` -> `requestingDirect` -> `requestingBox` -> forced take on offline timeout).
  - **Suspension gap check (`ensure_holding_fresh`):** Every mobile `onPause`/`onStop` (Android) or `didEnterBackground` (iOS) must flush `DurableStore` + SQLite WAL and mark a suspend timestamp; any resume after a gap `> 15 s` (as well as start, lock, switch, or network `online`) MUST trip `holdingFreshness` so `spendGuard` performs its single `ensure_holding_fresh` check before spending (host unreachable -> keep local holding and spend).
  - **Displaced-holder handover:** If a mobile install wakes and discovers an account was taken elsewhere, it MUST immediately halt background broadcast/monitor, refuse `uploadBrc39Backup`, tombstone BRC-29 notices, push the notice journal, void unbroadcast txs, and enqueue/retry `HCX1`/BRC-78 sealed `handover` parts on each serve tick.
  - **Custody data durability:** Spend recipes, `custodyJournal`, signed cheques, outboxes, and UTXO locks stay in append-only durable store / WAL SQLite — never ephemeral caches.

### 3.3 Storage Paths, Sealing & Keeping Existing Capacitor Wallet Data

Preserving existing `HANDCASH-MOBILE` user vaults across an in-place upgrade is non-negotiable:

| Platform | Existing Capacitor Durable Dir | Current Rust `paths.rs` / `durable.rs` | Required Mobile `AppPaths` |
|---|---|---|---|
| Android | `Context.getFilesDir()/durable` | `$HOME/HandCashDesktopNative` & `ProjectDirs(...)/thin-shell/durable` (**mismatch**) | Inject `Context.getFilesDir()` as `user_data_dir`, `Context.getFilesDir()/durable` as `durable_dir` |
| iOS | `Application Support/durable` (`isExcludedFromBackup = true`) | `$HOME/Library/Application Support/HandCashDesktopNative` & `ProjectDirs(...)/thin-shell/durable` (**mismatch**) | Inject `Application Support` as `user_data_dir`, `Application Support/durable` (backup-excluded) as `durable_dir` |

- **File naming compatibility:** `DurableStorePlugin.java` and `DurableStore.swift` ALREADY use the exact same filename layout as `native-desktop/src/durable.rs` (plain name up to 200 chars, else `h-<sha256>` + `.key` sidecar, atomic `.tmp` rename, `handcash.brc100.vault.v1` + `.backup.v1` + 10 `.history.*` archives).
- **Vault sealing & biometrics continuity:**
  - **Android:** Keep `SharedPreferences("handcash_device_auth")` (`cipher_b64`, `iv_b64`, `strongbox`) and Android Keystore aliases `handcash_device_unlock_v3` (fallback `v2`, `v1`) in the JNI `DeviceAuth` adapter so existing enrolled users unlock with biometrics immediately. For `seal.rs` (`KeychainSealer`, `sealed:native:v1:`), add an Android Keystore AES-256-GCM wrapping key (distinct alias, e.g., `handcash_vault_seal_v1`, non-auth-bound so background handover/boot checks work) while allowing read of existing Capacitor vaults (which are already encrypted at the vault-DEK JSON layer) and sealing on next write without ever downgrading a sealed vault.
  - **iOS:** Keep Keychain `service = "io.handcash.mobile.device-unlock"`, `account = "vault-dek-v1"`, and `UserDefaults` marker `handcash.deviceAuth.installed.v1` in the Swift `DeviceAuth` adapter. For `seal.rs` (`KeychainSealer`), use Security.framework / `keyring` (`apple-native`) with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` (never iCloud-synced).
- **Toolbox state migration (WebView IndexedDB -> Rust SQLite):**
  - Capacitor stores Wallet Toolbox rows in Chromium/WebKit IndexedDB, while Rust `handcash-storage` uses SQLite (`toolbox_db`).
  - **Safe upgrade strategy:** Do NOT delete WebView storage on upgrade. On first Rust launch over an existing Capacitor vault (`handcash.brc100.vault.v1` present, Rust SQLite absent): (1) preserve existing `durable/` & local `Brc39Archive` untouched, (2) run `recomposeWallet` (pull local BRC-39 archive and/or configured BRC-39 cloud backup -> `importBRC38` merge -> `refreshFromChain`) into Rust SQLite, and (3) require identity-scoped history restore success before allowing move/handover (`history-before-handover`). If the user opted out of cloud BRC-39 and has no local archive, provide a fallback one-time read-only WebView/IndexedDB export shim (Android) or prompt them to export a BRC-39 archive before upgrading so P2P/managed-change history is never lost.

### 3.4 BRC-100 Bridge, Origin Permissions, Deep Links & QR Scanning

- **BRC-100 on Android:** Run `handcash_shell::brc100_server` in-process on `127.0.0.1:3321` (and `:2121`/`:3340`). Pair with Android `ForegroundService` (`FOREGROUND_SERVICE_SPECIAL_USE`, `WAKE_LOCK`), `network_security_config.xml` (loopback-only cleartext), notification channel `handcash-permission-v2`, `bringToFront`/`releasePromptFocus`, and `AppBrowserGuest` native `WebView` overlay (`channel = "in-app"`, authentic URL origin, hidden whenever a permission prompt opens).
- **BRC-100 on iOS:** Keep localhost `:3321` off on iOS (Apple suspends background sockets). Serve BRC-100 to in-app dApps via `WKWebView` guest overlay + `WKScriptMessageHandler` directly into Rust `brc100_native` using `WKFrameInfo.securityOrigin` as the verified origin. External Safari dApp handoff (Universal Links / Safari Web Extension) is explicitly deferred past initial iOS parity.
- **Origin permissions:** Reuse Rust `brc100_native.rs`, `PermissionDecisionMachine`, and `GrantExpiryMachine` directly.
- **Deep links:** Register `peerpay:` (BRC-125) and `brc29:` (BRC-29) in `AndroidManifest.xml` (`singleTask` + `onNewIntent`) and iOS `Info.plist` (`CFBundleURLTypes`), feeding URLs into Rust `decideWalletDeepLink` (fail-closed -> opens Send with prefilled URI; never auto-spends).
- **QR scanning:** Implement `handcash_platform::QrScanner` (Android CameraX + pure-Rust `rqrr`/`rxing` decoder; iOS `AVCaptureSession` + `.qr` metadata) and wire `QrScannerMachine` in `native_ui` (replacing the desktop-only file/clipboard fallback on mobile).

### 3.5 TypeScript-to-Rust Feature Parity Gaps (`task-1795578830842`)

Checked `task-1795578830842` and `docs/rust-statechart-migration-plan.md`:

- **Already done in Rust:** All **62 / 62** statecharts in `handcash-machines` (297 tests, including `walletAccountMenu` `VIEW` semantics); 453+ passing tests across the 7 non-UI crates; BRC-249 account-holding/handover/freshness + BRC-100 server + SQLite Toolbox + multi-coin/swap/BNT core services.
- **Still not ported / incomplete in Rust (blocks full mobile cutover):**
  1. **Pure `AeonTree` (`native_ui`) screen & responsive mobile parity:** `native_ui/` has 6 modules vs 23 files in Dioxus `ui/`; 9 Dioxus UI files and ~41 statecharts still need full `native_ui` projection, including mobile-width responsive layouts (compact dashboard order: balance hero -> ticker -> main wallet panel), bottom nav/drawer ergonomically sized for touch, and all secondary panels (Collectables, Swaps, BNT/IPT, Messages/Calls, Import, Devices, Settings, App Browser, Permissions).
  2. **Remaining TS unit test & domain parity waves (T1–T6 in `task-1795578830842`):**
     - Wave T1 (`handcash-primitives`): `bsvBoundary`, `deviceAuth`, `keySliceShare`
     - Wave T2 (`handcash-bitcoin`/`handcash-engine`): `beefSubset`, `oneSatProvenance` edge cases
     - Wave T3 (`handcash-storage`/`handcash-engine`): `custodyJournal`, `writtenOffItemFate`, `inputCertainty`
     - Wave T4 (`handcash-net`/`handcash-app`): `directHandover`, `directSession/*`, `accountHolding` pure rules, plus verifying BRC-246 v2 `vaultLink` direct data-channel parity (not just LAN HTTP + messagebox fallback)
     - Wave T5 (`handcash-engine`): remaining domain tests for `arcUsdc/*`, `ltc/*`, `bch/*`, `btc/*`, `doge/*`, `calls/*`, `marketOffer/*`, `notes/*`, `compute/*`, `import/*`
     - Wave T6 (`handcash-machines`/`handcash-app`): remaining component/feature/contract parity tests
  3. **Native mobile WebRTC/audio calls & 3D collectable viewer:** WebView-backed calls/3D previews need explicit scope decisions (native WebRTC / `aeon-three` vs deferred/WebView fallback).
  4. **External security/crypto sign-off gate:** Tracked on `543f8547-6f82-48f7-bd29-eae4dbb8f5c4` (required before cutting over production user custody to Rust).

### 3.6 Build Toolchain, Packaging, Signing & CI

- **Current local host state (verified):** Only `aarch64-unknown-linux-gnu` and `wasm32-unknown-unknown` Rust targets installed; `cargo-ndk`, `xbuild`, `adb`, `sdkmanager`, `gradle`, `java`, `keytool`, and `ANDROID_HOME` are all currently missing on this workstation.
- **Android build toolchain:**
  - **Recommended:** `cargo-ndk` + standard Gradle Android project (`mobile-android/` or inside `HANDCASH-MOBILE` once cut over), NOT `xbuild` (Gradle is needed anyway for `GameActivity`, `androidx.biometric`, CameraX, `ForegroundService`, `AndroidManifest.xml`, ProGuard, adaptive icons, and v3 APK signing).
  - Targets: `aarch64-linux-android` (primary arm64-v8a), `x86_64-linux-android` (CI x86_64 emulator), optional `armv7-linux-androideabi`.
  - Linker flag: `-C link-arg=-Wl,-z,max-page-size=16384` (mandatory 16 KB ELF page alignment for Android 15+ / Google Play).
  - Build profile: `--profile mobile-release` (`opt-level = "z"`, thin LTO, stripped).
  - Portable JDK 21 + Android cmdline-tools + NDK r27+ bootstrap script (mirroring `HANDCASH-MOBILE/scripts/build-apk.sh`).
- **Android packaging & signing:**
  - Preserve `applicationId = "io.handcash.mobile"`, monotonic `versionCode`, and exact **v3 signing lineage** (`native-android/signing-lineage.bin`, `HANDCASH_ANDROID_KEYSTORE_BASE64` + `HANDCASH_ANDROID_NEXT_KEYSTORE_BASE64`, verified cert SHA-256) so Rust APKs upgrade Capacitor `0.1.x` installs in place. Never ship lab/debug keys to users.
- **iOS build toolchain, packaging & signing:**
  - `rustup target add aarch64-apple-ios aarch64-apple-ios-sim` on macOS (`macos-latest`), `xcodebuild -create-xcframework` -> `HandCashMobile.xcframework`, linked into a thin Swift/Xcode shell (preserving bundle ID `io.handcash.mobile`).
  - Automatic signing via App Store Connect API key (`HANDCASH_IOS_TEAM_ID`, `HANDCASH_ASC_KEY_ID`, `HANDCASH_ASC_ISSUER_ID`, `.p8`) + TestFlight upload, reusing the exact flow in `HANDCASH-MOBILE/scripts/build-ios.sh`.
- **CI plan:**
  - PR CI (`ubuntu-latest`): `cargo check --target aarch64-linux-android -p handcash-app --no-default-features --features aeon,mobile`, host unit tests, `cargo-ndk` + Gradle debug APK smoke build.
  - PR CI (`macos-latest`): `cargo check --target aarch64-apple-ios-sim` + Swift shell build + native unit tests (`DurableStore` & `DeviceAuth`).
  - Emulator smoke test: boot Android AVD (Vulkan/SwiftShader), install debug APK, verify first frame + zero fatal crash in `adb logcat`.
  - Release workflows: `release-android-rust.yml` (v3 lineage signed APK + `.sha256` + provenance, prerelease opt-in before replacing Capacitor) and `release-ios-rust.yml` (TestFlight).

---

## 4. Phased Delivery Plan

### Phase 0 — Smallest Useful First Step: Hello-World `aeon-native` Window on Android Emulator
- **Rough size:** **S (3–5 days)**
- **Goal:** Prove end-to-end Rust -> `cargo-ndk` -> `GameActivity` -> `winit` -> `wgpu`/Vulkan -> Vello -> `aeon-native` `AeonTreeApp` rendering on an Android emulator (and one physical Android device if available), with zero HandCash wallet logic coupled yet.
- **Deliverables:**
  - Minimal upstream/patched `aeon-native` changes: feature/target-gate `accesskit_unix`, enable `winit` `android-game-activity`, accept `AndroidApp` in `run_tree_app`, implement `ApplicationHandler::suspended` to drop/recreate `wgpu::Surface` on `resumed`.
  - Minimal Gradle + `GameActivity` prototype project + `cargo-ndk` build script (with 16 KB page alignment) rendering a static themed `AeonTree` card with bundled font (`register_font_bytes`) and FPS/GPU adapter diagnostic readout.
  - Verified on Android emulator: cold launch, background -> foreground resume without surface panic, screen rotation resize.
- **Exit gate:** Reproducible script builds APK, installs on AVD via `adb`, renders non-blank Vello frame, survives suspend/resume and rotation with zero fatal exceptions.

### Phase 1 — `aeon-native` Mobile Input, IME, Safe Areas & `handcash-app` Cross-Compile
- **Rough size:** **M (1.5–2 weeks)**
- **Depends on:** Phase 0
- **Goal:** Make `aeon-native` genuinely usable by touch and make `handcash-app` compile cleanly for Android (`--no-default-features --features aeon,mobile`).
- **Deliverables:**
  - `WindowEvent::Touch` support in `aeon-native`: tap, drag-to-scroll with inertia/overscroll, tap-slop vs scroll disambiguation, long-press, touch hover suppression.
  - Mobile IME + soft keyboard bridge: `showSoftInput`/`hideSoftInput` on focus, numeric/email/password input hints, empty-preedit backspace, keyboard-height inset + focused-field scroll-into-view.
  - Dynamic `env(safe-area-inset-*)` and `env(keyboard-inset-*)` in `aeon-native` CSS evaluator fed by Android `WindowInsetsCompat` (and designed identically for iOS `safeAreaInsets`).
  - Pluggable clipboard provider in `aeon-native`; decouple `aeon-servo` from `handcash-app`'s `aeon` feature; fix any remaining non-mobile compile assumptions (`handcash-shell`, `handcash-net`, `rusqlite` bundled cross-compile, `ring`/`rustls` Android cert roots via `rustls-platform-verifier` or `webpki-roots`).
- **Exit gate:** `cargo check --target aarch64-linux-android -p handcash-app --no-default-features --features aeon,mobile` exits 0; interactive touch + text input + safe-area demo verified on Android emulator.

### Phase 2 — Android Platform Adapters, Keystore/Biometrics & Upgrade-Safe Storage
- **Rough size:** **M (2 weeks)**
- **Depends on:** Phase 1
- **Goal:** Wire all `handcash-platform` traits on Android while preserving existing Capacitor user vaults, biometric enrollment, and BRC-249 invariants.
- **Deliverables:**
  - JNI implementations of `AppPaths` (`getFilesDir()/durable`), `KeychainSealer` (Android Keystore AES-256-GCM in `seal.rs`), `DeviceAuth` (preserving `handcash_device_auth` / `handcash_device_unlock_v3/v2/v1` + StrongBox/TEE + `BiometricPrompt`), `Clipboard` (`EXTRA_IS_SENSITIVE` + 60s clear), `ExternalLauncher`, `ShareAndMedia`, `QrScanner` (CameraX + `rqrr`/`rxing`), `BackgroundHealth`, `CrashReport`, and status-bar `AeonMode` sync.
  - Upgrade-safe migration path from Capacitor (`durable/` read-in-place + BRC-39 `recomposeWallet` into Rust SQLite with `history-before-handover` guard; fail-closed if vault unreadable; never wipe WebView data before verified restore).
  - Lifecycle wiring: flush `DurableStore`/SQLite WAL on `onPause`/`onStop`; trip `holdingFreshness` after suspend `> 15 s` / lock / reconnect so `spendGuard` runs `ensure_holding_fresh` before any spend.
- **Exit gate:** Can unlock an existing Capacitor-created vault on Android with existing biometrics, scan a QR code natively, survive suspend/resume with gap-freshness verification, and pass unit + instrumented tests.

### Phase 3 — Android Wallet UI Parity, BRC-100 Bridge & Deep Links
- **Rough size:** **L (2–3 weeks)**
- **Depends on:** Phase 2 (and `native_ui` / `task-1795578830842` parity progress)
- **Goal:** Feature-complete Rust Android wallet matching `HANDCASH-MOBILE`.
- **Deliverables:**
  - Mobile-responsive `native_ui` (`AeonTree`) screens: compact dashboard (balance hero -> ticker -> main wallet panel), Send/Receive, Activity, Collectables, Settings, Devices/Pairing, Swaps, Permissions, Onboarding/Auth.
  - In-process `brc100_server` (`:3321`) + Android `ForegroundService` (`FOREGROUND_SERVICE_SPECIAL_USE`, `WAKE_LOCK`) + notification channels (`handcash-sync`, `handcash-receive-v2`, `handcash-permission-v2`, `handcash-update-v2`) + `bringToFront`/`releasePromptFocus` + `network_security_config.xml`.
  - Native Android `WebView` guest overlay (`AppBrowserGuest`) bound to `AeonTree` panel rect with `APP_BROWSER_BRIDGE_SHIM`, authentic origin verification, and prompt-open hiding.
  - `peerpay:` and `brc29:` deep links (`singleTask` + `onNewIntent`) routed through `decideWalletDeepLink`.
  - Sideload APK update checker (`release_update.rs` + Android install intent) and closure of remaining mobile-relevant parity items from `task-1795578830842` (including BRC-246 v2 `vaultLink` verification).
- **Exit gate:** Full manual & automated E2E pass on physical Android devices covering auth, BSV/item send & receive, BRC-100 from Chrome + in-app browser, deep links, QR scan, and multi-device BRC-249 account holding/handover.

### Phase 4 — Android Packaging, v3 Lineage Signing, Hardware Matrix & CI
- **Rough size:** **S–M (1 week)**
- **Depends on:** Phase 3
- **Goal:** Production-grade, upgrade-safe Android release pipeline and hardware GPU verification.
- **Deliverables:**
  - `build-android-rust.sh` + GitHub Actions CI (`ci-mobile-rust.yml` compile + emulator smoke) and release workflow (`release-android-rust.yml`) using `mobile-release` profile, 16 KB ELF alignment, and existing v3 signing lineage (`signing-lineage.bin` + secret fingerprints).
  - Physical device test matrix (Adreno, Mali, Tensor/Immortalis, Xclipse; Android 11–16) validating Vello Vulkan rendering, APK size budget, cold-start time, and live in-place upgrade over a Capacitor `0.1.x` APK.
  - Opt-in beta prerelease track before retiring Capacitor Android builds (blocked on crypto/security sign-off `543f8547-6f82-48f7-bd29-eae4dbb8f5c4`).
- **Exit gate:** Signed Rust APK upgrades a Capacitor install in place with zero vault/history loss and passes hardware GPU + CI gates.

### Phase 5 — iOS Shell, Metal/Vello, Keychain/Biometrics & TestFlight
- **Rough size:** **L (2–3 weeks)**
- **Depends on:** Phase 1, Phase 3 (shares mobile `aeon-native` + responsive `native_ui`)
- **Goal:** Pure-Rust `aeon-native` iOS build via Metal + thin Swift UIKit host replacing Capacitor iOS.
- **Deliverables:**
  - `aarch64-apple-ios` & `aarch64-apple-ios-sim` `staticlib` -> `HandCashMobile.xcframework` + Swift UIKit shell (bundle ID `io.handcash.mobile`), `winit` iOS Metal surface pause/resume on backgrounding.
  - Swift adapters for `AppPaths` (`Application Support/durable`, `isExcludedFromBackup = true`), `DeviceAuth` (preserving `io.handcash.mobile.device-unlock` / `vault-dek-v1` + `LAContext` Face ID/Touch ID/passcode), `KeychainSealer` (`AfterFirstUnlockThisDeviceOnly`), `Clipboard` (`localOnly` + TTL), `ExternalLauncher`, `ShareAndMedia` (`PHPhotoLibrary`, `UIActivityViewController`), `QrScanner` (`AVCaptureSession`), `UNUserNotificationCenter`, and `CrashReport`.
  - In-app `WKWebView` guest browser overlay using `WKScriptMessageHandler` + `WKFrameInfo.securityOrigin` -> Rust `brc100_native` (no localhost `:3321` on iOS).
  - `peerpay:` / `brc29:` `CFBundleURLTypes` deep links.
  - macOS CI (`macos-latest`) + `release-ios-rust.yml` with App Store Connect API key signing & TestFlight upload + live upgrade test over Capacitor iOS TestFlight build.
- **Exit gate:** TestFlight build passes App Review guidelines (WebKit-only guest browser, proper usage descriptions, no private APIs), upgrades Capacitor iOS vault in place, and passes physical iPhone verification.

---

## 5. Key Risks & Mitigations

| Risk | Severity | Impact | Mitigation |
|---|---|---|---|
| **Vello Vulkan compute failures on older/budget Android GPUs** (Mali/PowerVR driver bugs, GLES-only devices) | **High** | Blank screen or crash on subset of Android install base | Validate early in Phase 0/4 on a real GPU matrix (Adreno, Mali, Tensor); pin minSdk >= 29 (Vulkan 1.1); track `vello`/`wgpu` driver workarounds; keep Capacitor APK available as fallback until crash-free rate is proven. |
| **Upstream `aeon-native` mobile churn** (`accesskit_unix`, `winit` Android loop, `suspended` surface drop, `Touch`, `safe-area-inset-*`) | **High** | Blocks all mobile progress if `aeon-native` remains desktop-only | Land clean minimal PRs upstream in `aeon-ui` (`aeon-native` 0.3.x) starting in Phase 0; keep mobile patches isolated and tested with headless + emulator harness. |
| **Capacitor IndexedDB -> Rust SQLite upgrade loss** for users without cloud BRC-39 backup | **High** | Could lose P2P/managed-change history if upgraded blindly (Refresh cannot restore it) | Never wipe WebView data on upgrade; require verified `recomposeWallet` (`history-before-handover`) from local BRC-39 archive or cloud BRC-39; provide pre-upgrade archive export prompt or read-only migration helper for backup-opted-out installs. |
| **Android signing lineage or storage-path mismatch** | **High** | Play/sideload refuses in-place upgrade or app fails to find existing vault | Enforce `io.handcash.mobile` + `signing-lineage.bin` + `getFilesDir()/durable` + `handcash_device_unlock_v3` parity in automated preflight & upgrade tests. |
| **Android soft keyboard / IME quirks under `GameActivity` + `winit`** | **Medium–High** | Broken text input, missing numeric pad, or covered Send inputs | Prototype IME in Phase 1 on Gboard & Samsung Keyboard; implement `WindowInsetsCompat.Type.ime()` scroll-into-view and keep `KeyboardResize.None` discipline. |
| **Binary / APK size bloat** (`vello`, `wgpu`, `rusqlite`, `ring`, `resvg`, bundled fonts) | **Medium** | Slow downloads or Play limits | Use `[profile.mobile-release]` (`opt-level = "z"`, thin LTO, `strip = true`), decouple `aeon-servo`, ship per-ABI APKs or AAB (`arm64-v8a` primary), monitor size budget in CI. |
| **Android TLS root certificates & native calls/3D parity** | **Medium** | `reqwest`+`rustls` missing user/OS CAs on Android; WebRTC calls & 3D viewer have no WebView | Use `rustls-platform-verifier` (Android `TrustManager`) / `webpki-roots`; explicitly scope WebRTC calls & 3D viewer (native vs guest-overlay fallback) before Phase 3 exit. |
| **Incomplete `native_ui` parity & external crypto sign-off (`543f8547-...`)** | **Medium** | Delays production cutover even after mobile shell works | Track `native_ui` screen parity and `task-1795578830842` waves in parallel; ship Rust Android as opt-in prerelease until sign-off completes. |
