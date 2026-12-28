// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Rust Aeon UI adherence ratchet mirroring `src/machines/aeonAdherence.test.ts`.
//!
//! Enforces:
//! 1. All 58 TypeScript statecharts in `src/machines/machineManifest.ts` exist in `handcash-machines`.
//! 2. Per-file `use_signal(` ceilings across `handcash-app/src/ui/*.rs` never grow (only ratchet down).
//! 3. Migrated UI panels bind directly to `aeon_dioxus::use_aeon_machine` / `handcash_machines`.
//! 4. `StatechartsPanel` SSR renders the live 58-chart catalog.

use dioxus::prelude::*;
use std::path::Path;

/// Per-file `use_signal(` ceilings across `handcash-app/src/ui/*.rs`.
/// Baseline total was 198; drive ceilings strictly downward as panels adopt `use_aeon_machine`.
const UI_USE_SIGNAL_CEILINGS: &[(&str, usize)] = &[
    ("panels.rs", 51), // ratcheted down 62 -> 58 -> 51 via FiatCurrencyMenu + Wipe + SettingsPreferences + PublicIdentities + ChartApps
    ("auth.rs", 33), // actual prod count after fixing count_use_signals to skip early #[cfg(test)] mod (lines 30..~72)
    ("friends.rs", 15),
    ("mod.rs", 12), // ratcheted down 14 -> 12 via AppMachine + WalletStatusMachine
    ("dashboard.rs", 8),
    ("apps.rs", 5), // ratcheted down 12 -> 8 -> 7 -> 5 via Notes + GrantExpiry + AppLauncher + DevKeysPanel + AsyncActionMachine
    ("collectables.rs", 7), // ratcheted down 10 -> 7 via AssetSendMachine + AssetBurnUiMachine
    ("primitives.rs", 7),
    ("import.rs", 3), // ratcheted down 8 -> 5 -> 3 via LegacyImportMachine + ImportItemBrowserMachine
    ("permissions.rs", 5), // wired to PermissionDecisionMachine
    ("send.rs", 2), // ratcheted down 7 -> 4 -> 2 via SendMachine
    ("activity.rs", 3), // ratcheted down 4 -> 3 via PairingCodeMachine
    ("collectables_extra.rs", 2), // ratcheted down 3 -> 2 via ModelViewerMachine + BntHoldingsMachine
    ("side.rs", 2), // ratcheted down 3 -> 2 via TickerMachine
    ("devices.rs", 2), // ratcheted down 5 -> 2 via DeviceBackupMachine + QrScannerMachine
    ("chrome.rs", 1), // ratcheted down 3 -> 1 via WalletAccountMenuMachine
    ("messages.rs", 1),
    ("platform_extras.rs", 0), // ratcheted down 1 -> 0 via UpdateMachine
    ("swaps.rs", 1),
    ("app_browser.rs", 0),
];

fn ui_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui")
}

fn count_use_signals(src: &str) -> usize {
    // Skip `#[cfg(test)]` blocks by brace depth so an early test module (like in `auth.rs`)
    // never hides production `use_signal(` calls appearing later in the file.
    let mut count = 0usize;
    let mut skipping_test = false;
    let mut brace_depth = 0isize;
    let mut saw_open_brace = false;
    for line in src.lines() {
        let trimmed = line.trim();
        if !skipping_test && trimmed == "#[cfg(test)]" {
            skipping_test = true;
            brace_depth = 0;
            saw_open_brace = false;
            continue;
        }
        if skipping_test {
            let opens = line.matches('{').count() as isize;
            let closes = line.matches('}').count() as isize;
            if opens > 0 {
                saw_open_brace = true;
            }
            brace_depth += opens - closes;
            if saw_open_brace && brace_depth <= 0 {
                skipping_test = false;
            }
            continue;
        }
        count += line.matches("use_signal(").count();
    }
    count
}

#[test]
fn all_58_ts_statecharts_are_present_in_handcash_machines() {
    let migrated = handcash_machines::manifest::migrated_charts();
    assert_eq!(
        migrated.len(),
        handcash_machines::manifest::TS_MANIFEST_IDS.len(),
        "handcash-machines must cover all 58 TS statecharts"
    );
    assert_eq!(migrated.len(), 58);
}

#[test]
fn ui_use_signal_counts_never_exceed_ratchet_ceilings() {
    let dir = ui_dir();
    let mut seen_files = std::collections::BTreeSet::new();
    let mut total = 0usize;
    for &(file, ceiling) in UI_USE_SIGNAL_CEILINGS {
        seen_files.insert(file.to_string());
        let path = dir.join(file);
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let count = count_use_signals(&raw);
        total += count;
        assert!(
            count <= ceiling,
            "Aeon adherence ratchet regression in ui/{file}: {count} use_signal( calls exceeds ceiling {ceiling}. Move flow state into handcash-machines + use_aeon_machine instead."
        );
    }
    // Any new file under src/ui/*.rs must either stay at 0 use_signal( or be explicitly ratcheted.
    for entry in std::fs::read_dir(&dir).expect("read src/ui") {
        let entry = entry.expect("ui dir entry");
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".rs") && !seen_files.contains(&name) {
            let raw = std::fs::read_to_string(entry.path()).expect("read new ui file");
            let count = count_use_signals(&raw);
            assert_eq!(
                count, 0,
                "New UI file ui/{name} introduced {count} ad-hoc use_signal( calls; drive flow via use_aeon_machine."
            );
        }
    }
    assert!(
        total <= 160,
        "Total UI use_signal( count ({total}) regressed above current ratchet ceiling (160, down from 198 baseline)"
    );
}

#[test]
fn migrated_panels_bind_to_handcash_machines_and_aeon_dioxus() {
    let dir = ui_dir();
    let send_src = std::fs::read_to_string(dir.join("send.rs")).expect("read send.rs");
    assert!(
        send_src.contains("use_aeon_machine::<SendMachine>()"),
        "ui/send.rs must drive SendPanel from handcash_machines::send::SendMachine"
    );
    assert!(
        !send_src.contains("SendStage"),
        "ui/send.rs must not regress to hand-rolled SendStage enum"
    );

    let panels_src = std::fs::read_to_string(dir.join("panels.rs")).expect("read panels.rs");
    assert!(
        panels_src.contains("handcash_machines::manifest::migrated_charts()"),
        "StatechartsPanel must project the live handcash-machines manifest"
    );
    assert!(
        panels_src.contains("use_aeon_machine::<FiatCurrencyMenuMachine>()"),
        "ui/panels.rs must drive SettingsFiatDropdown from FiatCurrencyMenuMachine"
    );
    assert!(
        panels_src.contains("use_aeon_machine::<WipeMachine>()"),
        "ui/panels.rs must drive WipeWalletPanel from WipeMachine"
    );
    assert!(
        panels_src.contains("use_aeon_machine::<SettingsPreferencesMachine>()"),
        "ui/panels.rs must drive SettingsPanel preferences from SettingsPreferencesMachine"
    );
    assert!(
        panels_src.contains("use_aeon_machine::<PublicIdentitiesMachine>()"),
        "ui/panels.rs must drive PublicIdentitiesPanel from PublicIdentitiesMachine"
    );
    assert!(
        panels_src.contains("use_aeon_machine_with::<ChartAppsMachine>"),
        "ui/panels.rs must drive ChartAppsPanel from ChartAppsMachine"
    );

    let mod_src = std::fs::read_to_string(dir.join("mod.rs")).expect("read mod.rs");
    assert!(
        mod_src.contains("use_aeon_machine::<AppMachine>()"),
        "ui/mod.rs must drive App from handcash_machines::app::AppMachine"
    );
    let support_src = std::fs::read_to_string(dir.join("support.rs")).expect("read support.rs");
    assert!(
        support_src.contains("use_aeon_machine::<SupportAssistantMachine>()"),
        "ui/support.rs must drive SupportAssistantPanel from SupportAssistantMachine"
    );
    assert!(
        mod_src.contains("use_aeon_machine_with::<WalletStatusMachine>"),
        "ui/mod.rs must drive wallet status from WalletStatusMachine"
    );

    let auth_src = std::fs::read_to_string(dir.join("auth.rs")).expect("read auth.rs");
    assert!(
        auth_src.contains("use_aeon_machine::<UnlockMachine>()"),
        "ui/auth.rs must drive AuthScreen from handcash_machines::unlock::UnlockMachine"
    );
    let machines_src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/machines.rs"))
        .expect("read src/machines.rs");
    assert!(
        !machines_src.contains("pub enum UnlockState"),
        "src/machines.rs must not reintroduce hand-rolled UnlockState enum"
    );
    assert!(
        !machines_src.contains("pub enum AppSessionState"),
        "src/machines.rs must not reintroduce hand-rolled AppSessionState enum"
    );
    assert!(
        !machines_src.contains("pub struct AppSessionMachine"),
        "src/machines.rs must not reintroduce hand-rolled AppSessionMachine"
    );

    let chrome_src = std::fs::read_to_string(dir.join("chrome.rs")).expect("read chrome.rs");
    assert!(
        chrome_src.contains("use_aeon_machine::<WalletAccountMenuMachine>()"),
        "ui/chrome.rs must drive WalletAccountMenu from WalletAccountMenuMachine"
    );

    let devices_src = std::fs::read_to_string(dir.join("devices.rs")).expect("read devices.rs");
    assert!(
        devices_src.contains("use_aeon_machine::<DeviceBackupMachine>()"),
        "ui/devices.rs must drive PairDevicePanel from DeviceBackupMachine"
    );
    assert!(
        devices_src.contains("use_aeon_machine::<QrScannerMachine>()"),
        "ui/devices.rs must drive QrScanner from QrScannerMachine"
    );

    let apps_src = std::fs::read_to_string(dir.join("apps.rs")).expect("read apps.rs");
    assert!(
        apps_src.contains("use_aeon_machine::<NotesMachine>()"),
        "ui/apps.rs must drive NotesPanel from NotesMachine"
    );
    assert!(
        apps_src.contains("use_aeon_machine_with::<GrantExpiryMachine>"),
        "ui/apps.rs must drive AppDetailsPanel grant expiry from GrantExpiryMachine"
    );
    assert!(
        apps_src.contains("use_aeon_machine::<AppLauncherMachine>()"),
        "ui/apps.rs must drive AppsPanel from AppLauncherMachine"
    );
    assert!(
        apps_src.contains("use_aeon_machine::<DevKeysPanelMachine>()"),
        "ui/apps.rs must drive DevKeysPanel from DevKeysPanelMachine"
    );

    let import_src = std::fs::read_to_string(dir.join("import.rs")).expect("read import.rs");
    assert!(
        import_src.contains("use_aeon_machine::<LegacyImportMachine>()"),
        "ui/import.rs must drive ImportPanel from LegacyImportMachine"
    );

    let permissions_src =
        std::fs::read_to_string(dir.join("permissions.rs")).expect("read permissions.rs");
    assert!(
        permissions_src.contains("use_aeon_machine::<PermissionDecisionMachine>()"),
        "ui/permissions.rs must drive PermissionRequestPanel from PermissionDecisionMachine"
    );

    let activity_src =
        std::fs::read_to_string(dir.join("activity.rs")).expect("read activity.rs");
    assert!(
        activity_src.contains("use_aeon_machine_with::<PairingCodeMachine>"),
        "ui/activity.rs must drive PairingCodeEntry from PairingCodeMachine"
    );

    let collectables_src =
        std::fs::read_to_string(dir.join("collectables.rs")).expect("read collectables.rs");
    assert!(
        collectables_src.contains("use_aeon_machine::<AssetSendMachine>()"),
        "ui/collectables.rs must drive SendCollectablePanel from AssetSendMachine"
    );
    assert!(
        collectables_src.contains("use_aeon_machine::<AssetBurnUiMachine>()"),
        "ui/collectables.rs must drive BurnAssetPanel from AssetBurnUiMachine"
    );

    let side_src = std::fs::read_to_string(dir.join("side.rs")).expect("read side.rs");
    assert!(
        side_src.contains("use_aeon_machine_with::<TickerMachine>"),
        "ui/side.rs must drive WhatIsBsvPanel coin chooser from TickerMachine"
    );

    let platform_src =
        std::fs::read_to_string(dir.join("platform_extras.rs")).expect("read platform_extras.rs");
    assert!(
        platform_src.contains("use_aeon_machine::<UpdateMachine>()"),
        "ui/platform_extras.rs must drive UpdatePrompt from UpdateMachine"
    );
    assert!(
        platform_src.contains("use_aeon_machine::<CallMachine>()"),
        "ui/platform_extras.rs must drive CallDock from CallMachine"
    );
    assert!(
        platform_src.contains("use_aeon_machine::<CallViewMachine>()"),
        "ui/platform_extras.rs must drive CallDock view layout from CallViewMachine"
    );

    let collectables_extra_src = std::fs::read_to_string(dir.join("collectables_extra.rs"))
        .expect("read collectables_extra.rs");
    assert!(
        collectables_extra_src.contains("use_aeon_machine::<ModelViewerMachine>()"),
        "ui/collectables_extra.rs must drive DeferredModelViewer from ModelViewerMachine"
    );
    assert!(
        collectables_extra_src.contains("use_aeon_machine_with::<BntHoldingsMachine>"),
        "ui/collectables_extra.rs must drive BntShelf from BntHoldingsMachine"
    );

    let app_browser_src =
        std::fs::read_to_string(dir.join("app_browser.rs")).expect("read app_browser.rs");
    assert!(
        app_browser_src.contains("use_aeon_machine::<AppBrowserMachine>()"),
        "ui/app_browser.rs must drive AppBrowserPanel from AppBrowserMachine"
    );
    assert!(
        app_browser_src.contains("use_aeon_machine_with::<AppBrowserPageMachine>"),
        "ui/app_browser.rs must drive AppBrowserPanel page state from AppBrowserPageMachine"
    );

    assert!(
        import_src.contains("use_aeon_machine_with::<ImportItemBrowserMachine>"),
        "ui/import.rs must drive ImportItemBrowser from ImportItemBrowserMachine"
    );
    assert!(
        devices_src.contains("use_aeon_machine::<AsyncActionMachine>()"),
        "ui/devices.rs must drive GoogleLoginPanel from AsyncActionMachine"
    );
    let swaps_src = std::fs::read_to_string(dir.join("swaps.rs")).expect("read swaps.rs");
    assert!(
        swaps_src.contains("use_aeon_machine::<SwapMachine>()"),
        "ui/swaps.rs must drive SwapPanel from SwapMachine"
    );
    assert!(
        swaps_src.contains("use_aeon_machine_with::<SwapOffersMachine>"),
        "ui/swaps.rs must drive SwapOffersPanel from SwapOffersMachine"
    );
    assert!(
        swaps_src.contains("use_aeon_machine::<MakerTrackRecordMachine>()"),
        "ui/swaps.rs must drive SwapOffersPanel track records from MakerTrackRecordMachine"
    );
    assert!(
        collectables_extra_src.contains("use_aeon_machine::<IptAcceptRequestMachine>()"),
        "ui/collectables_extra.rs must drive IptAcceptRequestPanel from IptAcceptRequestMachine"
    );
    assert!(
        collectables_extra_src.contains("use_aeon_machine_with::<AssetSendMachine>"),
        "ui/collectables_extra.rs must drive BntAssetSendPanel from AssetSendMachine"
    );
    assert!(
        collectables_extra_src.contains("use_aeon_machine::<AssetBurnUiMachine>()"),
        "ui/collectables_extra.rs must drive BntAssetBurnPanel from AssetBurnUiMachine"
    );

    let dashboard_src =
        std::fs::read_to_string(dir.join("dashboard.rs")).expect("read dashboard.rs");
    assert!(
        dashboard_src.contains("use_aeon_machine::<WalletAccountMenuMachine>()"),
        "ui/dashboard.rs must drive account menu from WalletAccountMenuMachine"
    );

    let solana_src = std::fs::read_to_string(dir.join("solana.rs")).expect("read solana.rs");
    assert!(
        solana_src.contains("use_aeon_machine_with::<SolanaRpcFormMachine>"),
        "ui/solana.rs must drive RPC settings form from SolanaRpcFormMachine"
    );
    assert!(
        solana_src.contains("use_aeon_machine::<SolanaSendMachine>()"),
        "ui/solana.rs must drive Solana send flow from SolanaSendMachine"
    );

    // Pure-Rust native_ui/ MachineHost bindings
    let native_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/native_ui");
    let native_mod = std::fs::read_to_string(native_dir.join("mod.rs")).expect("read native_ui/mod.rs");
    assert!(
        native_mod.contains("MachineHost<handcash_machines::app::AppMachine>"),
        "native_ui/mod.rs must host AppMachine"
    );
    assert!(
        native_mod.contains("MachineHost<handcash_machines::unlock::UnlockMachine>"),
        "native_ui/mod.rs must host UnlockMachine"
    );
    let native_auth = std::fs::read_to_string(native_dir.join("auth.rs")).expect("read native_ui/auth.rs");
    assert!(
        native_auth.contains("HistoryRecoveryMachine"),
        "native_ui/auth.rs must render HistoryRecoveryMachine state"
    );
    let native_panels = std::fs::read_to_string(native_dir.join("panels.rs")).expect("read native_ui/panels.rs");
    assert!(
        native_panels.contains("MachineHost<DevKeysPanelMachine>"),
        "native_ui/panels.rs must host DevKeysPanelMachine"
    );
    assert!(
        native_panels.contains("MachineHost<AsyncActionMachine>"),
        "native_ui/panels.rs must host AsyncActionMachine"
    );
    let native_dashboard = std::fs::read_to_string(native_dir.join("dashboard.rs")).expect("read native_ui/dashboard.rs");
    assert!(
        native_dashboard.contains("MachineHost<handcash_machines::send::SendMachine>"),
        "native_ui/dashboard.rs must host SendMachine"
    );
}

#[test]
fn statecharts_panel_ssr_renders_all_58_migrated_charts() {
    fn host() -> Element {
        let profile = crate::state::SessionSummary {
            handle: "alice".to_string(),
            chain: "main".to_string(),
            address: "1111111111111111111114oLvT2".to_string(),
            identity_key: format!("02{}", "a".repeat(64)),
            account_id: "acct-0".to_string(),
            account_index: 0,
            toolbox_db_name: "handcash-toolbox-0".to_string(),
            generation: 1,
            has_mnemonic: true,
            derivation: "brc100".to_string(),
        };
        let snap = crate::state::WalletSnapshot::default();
        rsx! {
            crate::ui::panels::StatechartsPanel { profile, snap }
        }
    }
    let mut dom = VirtualDom::new(host);
    dom.rebuild_in_place();
    let html = dioxus_ssr::render(&dom);
    assert!(html.contains("58 / 58"), "expected 58 / 58 badge in StatechartsPanel HTML");
    for id in handcash_machines::manifest::TS_MANIFEST_IDS {
        assert!(
            html.contains(id),
            "StatechartsPanel HTML missing manifest chart id `{id}`"
        );
    }
}
