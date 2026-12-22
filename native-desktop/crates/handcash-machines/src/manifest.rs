// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Executable catalog of HandCash statecharts mirroring `src/machines/machineManifest.ts`.

use crate::HandCashChart;

/// All 58 manifest IDs from `src/machines/machineManifest.ts`.
pub const TS_MANIFEST_IDS: [&str; 58] = [
    "settingsPreferences",
    "actionLifecycle",
    "asyncAction",
    "publicIdentities",
    "app",
    "send",
    "unlock",
    "offer",
    "bnt",
    "coin",
    "swap",
    "swapOffers",
    "swapSettle",
    "makerTrackRecord",
    "marketPurchase",
    "marketSellerSettlement",
    "appBrowser",
    "appBrowserPage",
    "assetBurnUi",
    "deviceBackup",
    "bntHoldings",
    "historyRecovery",
    "modelViewer",
    "permissionDecision",
    "qrScanner",
    "update",
    "walletAccountMenu",
    "devKeysPanel",
    "ticker",
    "wipe",
    "assetSend",
    "legacyImport",
    "importItemBrowser",
    "importQueue",
    "walletJob",
    "chartApps",
    "notes",
    "appLauncher",
    "walletStatus",
    "collectableSend",
    "collectableSendRun",
    "authenticity",
    "itemSend",
    "brc29Send",
    "bsvSend",
    "burn",
    "serverWalletRecover",
    "txLifecycle",
    "walletCoordinator",
    "accountMove",
    "pairingCode",
    "call",
    "callView",
    "grantExpiry",
    "fiatCurrencyMenu",
    "importWriteGrant",
    "iptAcceptRequest",
    "handlePurchase",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChartEntry {
    pub manifest_id: &'static str,
    pub machine_id: &'static str,
    pub top_level_states: &'static [&'static str],
}

const fn entry<M: HandCashChart>() -> ChartEntry {
    ChartEntry {
        manifest_id: M::MANIFEST_ID,
        machine_id: M::ID,
        top_level_states: M::TOP_LEVEL_STATES,
    }
}

/// All statecharts migrated into `handcash-machines` so far.
/// Every wave appends here until all 58 entries of [`TS_MANIFEST_IDS`] are present.
pub fn migrated_charts() -> Vec<ChartEntry> {
    vec![
        // Wave 1 (15 / 15)
        entry::<crate::settings_preferences::SettingsPreferencesMachine>(),
        entry::<crate::action_lifecycle::ActionLifecycleMachine>(),
        entry::<crate::async_action::AsyncActionMachine>(),
        entry::<crate::public_identities::PublicIdentitiesMachine>(),
        entry::<crate::app::AppMachine>(),
        entry::<crate::send::SendMachine>(),
        entry::<crate::unlock::UnlockMachine>(),
        entry::<crate::wallet_account_menu::WalletAccountMenuMachine>(),
        entry::<crate::wipe::WipeMachine>(),
        entry::<crate::wallet_status::WalletStatusMachine>(),
        entry::<crate::authenticity::AuthenticityMachine>(),
        entry::<crate::tx_lifecycle::TxLifecycleMachine>(),
        entry::<crate::wallet_coordinator::WalletCoordinatorMachine>(),
        entry::<crate::account_move::AccountMoveMachine>(),
        entry::<crate::fiat_currency_menu::FiatCurrencyMenuMachine>(),
        // Wave 2 (13 / 13)
        entry::<crate::bsv_send::BsvSendMachine>(),
        entry::<crate::brc29_send::Brc29SendMachine>(),
        entry::<crate::item_send::ItemSendMachine>(),
        entry::<crate::collectable_send::CollectableSendMachine>(),
        entry::<crate::collectable_send_run::CollectableSendRunMachine>(),
        entry::<crate::burn::BurnMachine>(),
        entry::<crate::asset_burn_ui::AssetBurnUiMachine>(),
        entry::<crate::asset_send::AssetSendMachine>(),
        entry::<crate::server_wallet_recover::ServerWalletRecoverMachine>(),
        entry::<crate::history_recovery::HistoryRecoveryMachine>(),
        entry::<crate::device_backup::DeviceBackupMachine>(),
        entry::<crate::wallet_job::WalletJobMachine>(),
        entry::<crate::model_viewer::ModelViewerMachine>(),
        // Wave 3 (7 / 7)
        entry::<crate::pairing_code::PairingCodeMachine>(),
        entry::<crate::qr_scanner::QrScannerMachine>(),
        entry::<crate::permission_decision::PermissionDecisionMachine>(),
        entry::<crate::grant_expiry::GrantExpiryMachine>(),
        entry::<crate::update::UpdateMachine>(),
        entry::<crate::dev_keys_panel::DevKeysPanelMachine>(),
        entry::<crate::notes::NotesMachine>(),
        // Wave 4 (10 / 10)
        entry::<crate::legacy_import::LegacyImportMachine>(),
        entry::<crate::import_item_browser::ImportItemBrowserMachine>(),
        entry::<crate::import_queue::ImportQueueMachine>(),
        entry::<crate::import_write_grant::ImportWriteGrantMachine>(),
        entry::<crate::app_browser::AppBrowserMachine>(),
        entry::<crate::app_browser_page::AppBrowserPageMachine>(),
        entry::<crate::app_launcher::AppLauncherMachine>(),
        entry::<crate::chart_apps::ChartAppsMachine>(),
        entry::<crate::call::CallMachine>(),
        entry::<crate::call_view::CallViewMachine>(),
        // Wave 5 (13 / 13)
        entry::<crate::offer::OfferMachine>(),
        entry::<crate::market_purchase::MarketPurchaseMachine>(),
        entry::<crate::market_seller_settlement::MarketSellerSettlementMachine>(),
        entry::<crate::bnt::BntMachine>(),
        entry::<crate::bnt_holdings::BntHoldingsMachine>(),
        entry::<crate::ipt_accept_request::IptAcceptRequestMachine>(),
        entry::<crate::coin::CoinMachine>(),
        entry::<crate::swap::SwapMachine>(),
        entry::<crate::swap_offers::SwapOffersMachine>(),
        entry::<crate::swap_settle::SwapSettleMachine>(),
        entry::<crate::maker_track_record::MakerTrackRecordMachine>(),
        entry::<crate::ticker::TickerMachine>(),
        entry::<crate::handle_purchase::HandlePurchaseMachine>(),
    ]
}

/// Rust-native `HandCashChart`s authored directly in `handcash-machines`
/// (not mirrored from `src/machines/machineManifest.ts`).
pub fn rust_native_charts() -> Vec<ChartEntry> {
    vec![
        entry::<crate::support_assistant::SupportAssistantMachine>(),
        entry::<crate::vault_migration::VaultRotationMachine>(),
        entry::<crate::vault_migration::OutboundTransferMachine>(),
        entry::<crate::vault_migration::InboundTransferMachine>(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn ts_manifest_has_58_unique_ids() {
        let unique: BTreeSet<&str> = TS_MANIFEST_IDS.iter().copied().collect();
        assert_eq!(unique.len(), 58);
    }

    #[test]
    fn every_migrated_chart_matches_ts_manifest_and_all_58_are_present() {
        let allowed: BTreeSet<&str> = TS_MANIFEST_IDS.iter().copied().collect();
        let mut seen = BTreeSet::new();
        for chart in migrated_charts() {
            assert!(
                allowed.contains(chart.manifest_id),
                "unknown manifest id: {}",
                chart.manifest_id
            );
            assert!(
                seen.insert(chart.manifest_id),
                "duplicate manifest id: {}",
                chart.manifest_id
            );
            assert!(!chart.machine_id.is_empty());
            assert!(!chart.top_level_states.is_empty());
        }
        assert_eq!(
            seen,
            allowed,
            "all 58 TS statecharts must be registered in handcash-machines"
        );
    }

    #[test]
    fn rust_native_charts_are_unique_and_disjoint_from_ts_manifest() {
        let ts_ids: BTreeSet<&str> = TS_MANIFEST_IDS.iter().copied().collect();
        let mut seen = BTreeSet::new();
        let native = rust_native_charts();
        assert!(!native.is_empty());
        for chart in native {
            assert!(
                !ts_ids.contains(chart.manifest_id),
                "rust-native chart overlaps TS_MANIFEST_IDS: {}",
                chart.manifest_id
            );
            assert!(
                seen.insert(chart.manifest_id),
                "duplicate rust-native manifest id: {}",
                chart.manifest_id
            );
            assert!(!chart.machine_id.is_empty());
            assert!(!chart.top_level_states.is_empty());
        }
    }

}
