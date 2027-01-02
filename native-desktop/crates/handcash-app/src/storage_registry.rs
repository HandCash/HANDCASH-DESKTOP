// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Mandatory Rust durable storage classification registry and ratchet tests,
//! mirroring `src/storage/registry.ts` and `src/storage/persistenceRatchet.test.ts`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistenceScope {
    Vault,
    Account,
    Device,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalletLayer {
    Custody,
    LocalState,
    ChainIngest,
    HistoryReplica,
    BalanceView,
    Health,
    Coordinator,
    Runtime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReplicationBucket {
    Brc39History,
    CustodyJournal,
    NoticeJournal,
    AccountMeta,
    VaultMeta,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplicationClass {
    Replicated(ReplicationBucket),
    Rederivable(&'static str),
    DeviceOnly(&'static str),
}

#[derive(Clone, Copy, Debug)]
pub struct RustStorageEntry {
    pub key: &'static str,
    pub scope: PersistenceScope,
    pub layer: WalletLayer,
    pub replication: ReplicationClass,
}

const fn entry(
    key: &'static str,
    scope: PersistenceScope,
    layer: WalletLayer,
    replication: ReplicationClass,
) -> RustStorageEntry {
    RustStorageEntry { key, scope, layer, replication }
}

use PersistenceScope::*;
use ReplicationBucket::*;
use ReplicationClass::*;
use WalletLayer::*;

/// Complete classification of every Rust durable key, SQLite database, and native state file.
pub const RUST_STORAGE_REGISTRY: &[RustStorageEntry] = &[
    // Replicated: brc39-history (SQLite WAL / ToolboxDb)
    entry("sqlite:account-store.sqlite3", Account, LocalState, Replicated(Brc39History)),
    entry("sqlite:toolbox-sqlite", Account, LocalState, Replicated(Brc39History)),

    // Replicated: custody-journal & notice-journal
    entry("handcash.custody-journal.v1.", Account, Custody, Replicated(CustodyJournal)),
    entry("handcash.notice-journal.v1.", Account, LocalState, Replicated(NoticeJournal)),

    // Replicated: account-meta
    entry("handcash.serverWallet.ledger.v1", Account, Custody, Replicated(AccountMeta)),
    entry("handcash.devKeys.v1", Account, Custody, Replicated(AccountMeta)),
    entry("handcash.accountMeta.tombstones.v1", Account, HistoryReplica, Replicated(AccountMeta)),
    entry("handcash.notes.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.brc100.friends", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.blockedSenders.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.brc100.appActivity", Account, BalanceView, Replicated(AccountMeta)),
    entry("handcash.brc100.connectedApps", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.brc100.autoPay", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.spendingAuthorization.v1:wallet:", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.publicIdentities.v1", Account, Custody, Replicated(AccountMeta)),
    entry("handcash.brc169.claimedHandles.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.brc169.claimedHandle.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.brc100.claimedHandle", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.cloudHandle.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.handleMarket.purchases.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.messages.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.calls.history.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.bsvReceiveAddresses.v1", Account, Custody, Replicated(AccountMeta)),
    entry("handcash.import.sources.v1", Account, Custody, Replicated(AccountMeta)),
    entry("handcash.brc100.vault.legacy_imports", Account, Custody, Replicated(AccountMeta)),
    entry("handcash.market.listingAuths.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.market.settlementReceipts.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.directOffers.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.swap.custody.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.swap.exolix.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.swap.settle.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.swapTrackRecord.v1", Account, LocalState, Rederivable("Local observations derive from swapSettle; peer attestations and maker bundles re-fetch from offer-book relays and box swap-record")),
    entry("handcash.arcUsdcWrap.v1", Account, LocalState, Replicated(AccountMeta)),
    entry("handcash.brc100.walletConfig.v1", Account, HistoryReplica, Replicated(AccountMeta)),
    entry("handcash.walletConfig.v1", Account, HistoryReplica, Replicated(AccountMeta)),
    entry("handcash.brc100.certificates.v1.", Account, Custody, Replicated(AccountMeta)),
    entry("handcash.brc100.relinquished.", Account, LocalState, Replicated(AccountMeta)),

    // Replicated: vault-meta
    entry("handcash.vault-accounts.v1:", Vault, Custody, Replicated(VaultMeta)),
    entry("handcash.account-send.gifted.v1", Vault, Custody, Replicated(VaultMeta)),
    entry("handcash.brc100.backupConfirmed", Vault, Custody, Replicated(VaultMeta)),
    entry("handcash.brc100.historyBackupConfirmed", Vault, HistoryReplica, Replicated(VaultMeta)),
    entry("handcash.backup.formatsSaved.v1", Vault, Custody, Replicated(VaultMeta)),
    entry("handcash.brc100.backupDeferred", Vault, Custody, Replicated(VaultMeta)),
    entry("handcash.brc250.emailRecovery.v1", Vault, Custody, Replicated(VaultMeta)),
    entry("handcash.brc250.enrollment.v1", Vault, Custody, Replicated(VaultMeta)),
    entry("handcash.acceptedCoins.v1", Vault, BalanceView, Replicated(VaultMeta)),
    entry("handcash.vaultMeta.tombstones.v1", Vault, HistoryReplica, Replicated(VaultMeta)),

    // Re-derivable (from chain, seed, Toolbox, or trust root)
    entry("handcash.issuerIdentities.v1",Device, ChainIngest, Rederivable("BAP / BRC-248 on-chain identity records and peer packages")),
    entry("handcash.identityProfiles.v1", Device, ChainIngest, Rederivable("Signed BRC-248 identity profiles fetched from peers or chain")),
    entry("handcash.identityCards.v1:", Device, ChainIngest, Rederivable("Peer-exchanged identity cards re-fetched over messagebox/vault link")),
    entry("handcash.verifiedIssuers.v1", Device, ChainIngest, Rederivable("Signed verified-issuer directory fetched from trust root")),
    entry("handcash.serviceDirectory.v1", Device, Health, Rederivable("Signed HandCash service directory fetched from trust root")),
    entry("handcash.servicesOverlayCache.v1", Device, Health, Rederivable("Services overlay endpoint map re-fetched from configured overlay URL")),
    entry("handcash.reachabilityManifests.v1", Device, Health, Rederivable("BRC-211 signed reachability manifests cached per service identity")),
    entry("handcash.collectables.list.v1:wallet:", Account, BalanceView, Rederivable("UI collectable list projection rebuilt from SQLite 1sat basket")),
    entry("handcash.collectables.proven.v2", Device, ChainIngest, Rederivable("BRC-150 v2 provenance verified from 1sat customInstructions and chain")),
    entry("handcash.collectables.proven.v1", Device, ChainIngest, Rederivable("Legacy BRC-150 verification cache rebuilt into v2")),
    entry("handcash.inscriptionResolution.v1", Device, ChainIngest, Rederivable("Inscription metadata resolution cache rebuilt from chain/indexer")),
    entry("handcash.itemArt.v1", Device, BalanceView, Rederivable("Item art thumbnail cache re-fetched from inscription bytes/UHRP")),
    entry("handcash.balance.lastTrusted", Account, BalanceView, Rederivable("Cached last trusted balance snapshot rebuilt from localState")),
    entry("handcash.ltc.v1", Account, BalanceView, Rederivable("Native LTC UTXOs derived from seed BIP-84 + custody.journal + Electrum")),
    entry("handcash.wltc.v1", Account, BalanceView, Rederivable("Legacy wLTC record derived from seed BIP-84 + custody.journal")),
    entry("handcash.bch.v1", Account, BalanceView, Rederivable("Native BCH UTXOs derived from seed BIP-44 + custody.journal + Electrum")),
    entry("handcash.btc.v1", Account, BalanceView, Rederivable("Native BTC UTXOs derived from seed BIP-84 + custody.journal + Electrum")),
    entry("handcash.doge.v1", Account, BalanceView, Rederivable("Native DOGE UTXOs derived from seed BIP-44 + custody.journal + Electrum")),
    entry("handcash.arcUsd.v1", Account, BalanceView, Rederivable("Arc USDC EVM balance derived from BIP-44 address via Arc RPC")),
    entry("handcash.solana.v1", Account, BalanceView, Rederivable("Solana SOL + SPL balance derived from SLIP-0010 key via Solana RPC")),
    entry("handcash.bnt.nativeLedger.v1", Account, ChainIngest, Rederivable("Native BNT ledger rebuilt from BRC-255 chain facts and custody.journal")),
    entry("handcash.ipt.beacons.v1", Account, ChainIngest, Rederivable("BRC-253 on-chain issuer beacons discovered from chain")),
    entry("handcash.brc29.notices.v1", Account, LocalState, Rederivable("Reopened from notice-journal owed entries and SQLite transactions")),
    entry("handcash.brc29.item-notices.v1", Account, LocalState, Rederivable("Rebuilt from 1sat basket remittance and inbound messagebox deliveries")),
    entry("handcash.asset-notices.v1", Account, LocalState, Rederivable("Outbound BNT/IPT/coin notice queue with durable retry and recipient ACK state")),
    entry("handcash.brc100.originSpendLedger.v1:", Account, LocalState, Rederivable("Rebuilt from SQLite transaction records and app origin spend history")),
    entry("handcash.evidence.certificates.v1", Account, BalanceView, Rederivable("Evidence export projection derived from SQLite certificates")),
    entry("handcash.evidence.holdings.v1", Account, BalanceView, Rederivable("Evidence export projection derived from SQLite UTXOs and items")),
    entry("handcash.evidence.receipts.v1", Account, BalanceView, Rederivable("Evidence export projection derived from SQLite transactions")),
    entry("handcash.evidence.summary.v1", Account, BalanceView, Rederivable("Evidence summary projection derived from SQLite localState")),
    entry("handcash.viewed-snapshot.v1:", Account, BalanceView, Rederivable("Read-only viewed-account balance cache rebuilt from backup + chain")),

    // Device-only (keys, holding freshness, caches, UI prefs, native files)
    entry("handcash.brc100.vault.v1", Device, Custody, DeviceOnly("Device-encrypted local vault keystore; seed backed up only via explicit custody backup")),
    entry("handcash.brc100.vault.migration-target.v1", Device, Custody, DeviceOnly("Staged new vault master during root key rotation; never replaces active vault until promoted")),
    entry("handcash.brc100.vault.retired.v1:", Device, Custody, DeviceOnly("Retired read-only vault snapshot kept indefinitely for audit and recovery")),
    entry("handcash.brc100.vault.retired.index.v1", Device, Custody, DeviceOnly("Ordered index of retired read-only vault identity keys")),
    entry("handcash.vault.migrationJournal.v1", Device, Custody, DeviceOnly("Device-local vault root key rotation progress journal for crash resume")),
    entry("handcash.vault.pendingTransfers.v1", Device, Custody, DeviceOnly("Device-local pending approval-gated incoming and outgoing account transfers")),
    entry("handcash.brc100.vault.backup.v1", Device, Custody, DeviceOnly("Device-local shadow backup of encrypted vault keystore for atomic recovery")),
    entry("handcash.brc100.vault.history.", Device, Custody, DeviceOnly("Device-local rolling shadow history of encrypted vault files")),
    entry("handcash.brc100.vault.openSecret.v1", Device, Custody, DeviceOnly("OS-sealed open-unlock secret bound to this device keychain")),
    entry("handcash.brc100.vault.onboardPending.v1", Device, Custody, DeviceOnly("Ephemeral onboarding marker cleared once Protect step persists a real unlock factor")),
    entry("handcash.brc100.vaultSealStatus", Device, Custody, DeviceOnly("Device-local OS safeStorage/keychain seal status marker")),
    entry("handcash.brc100.deviceLock.mode", Device, Custody, DeviceOnly("Device-local unlock mode preference")),
    entry("handcash.brc100.deviceId.v1", Device, Custody, DeviceOnly("Unique physical install identifier used for BRC-249 holding and vault links")),
    entry("handcash.brc100.deviceWallets.v1", Device, Custody, DeviceOnly("Device-local paired device-wallet peer list")),
    entry("handcash.brc100.revokedDevices.v1", Device, Custody, DeviceOnly("Device-local bounded BRC-278 revocation tombstones for removed paired device-wallet peers")),
    entry("handcash.deviceWallets.v1", Device, Custody, DeviceOnly("Legacy device-local paired device-wallet peer key")),
    entry("handcash.brc140.issuedSet.v1:", Device, Custody, DeviceOnly("Device-local BRC-140 split-backup issued share-set metadata")),
    entry("handcash.holding.v1.", Device, Custody, DeviceOnly("Device-local BRC-249 holding freshness timestamp cache; holder.json is remote SSoT")),
    entry("handcash.account-handover.pending.v1", Device, HistoryReplica, DeviceOnly("Device-local BRC-249 displaced-holder handover queue specific to this install")),
    entry("handcash.account-hydrated.v1:", Device, HistoryReplica, DeviceOnly("Device-local marker recording initial BRC-39 hydration on this install")),
    entry("handcash.brc100.historyBackup.v1", Device, HistoryReplica, DeviceOnly("Device-local backup host URL and upload preferences; host changes go through changeHistoryHost")),
    entry("handcash.history-backup.meta.v1.", Device, HistoryReplica, DeviceOnly("Device-local BRC-39 upload high-water and ETag tracking metadata")),
    entry("handcash.toolboxDatabasePointer.v1:", Device, LocalState, DeviceOnly("Device-local active Toolbox database pointer after restore/migration")),
    entry("handcash.toolbox.dbPointer.", Device, LocalState, DeviceOnly("Device-local native SQLite Toolbox database pointer")),
    entry("handcash.ipt.acceptor.v1", Device, Custody, DeviceOnly("Single-writer device-local BRC-253 IPT acceptor state")),
    entry("handcash.ipt.pendingProposals.v1", Device, Custody, DeviceOnly("Device-local pending BRC-253 IPT proposals awaiting countersignature")),
    entry("handcash.identityCardReq.v1", Device, Runtime, DeviceOnly("Device-local pending peer identity-card request deduplication cache")),
    entry("handcash.bridge.unlockRequestedAt", Device, Runtime, DeviceOnly("Device-local BRC-100 bridge unlock-prompt timestamp")),
    entry("handcash.appearance", Device, Runtime, DeviceOnly("Device-local theme / appearance preference")),
    entry("handcash.browser.inApp",Device, Runtime, DeviceOnly("Device-local embedded browser preference")),
    entry("handcash.collectables.view", Device, Runtime, DeviceOnly("Device-local collectables grid/list layout preference")),
    entry("handcash.brc100.fiatCurrency", Device, BalanceView, DeviceOnly("Device-local fiat display currency preference")),
    entry("handcash.sfx.enabled", Device, Runtime, DeviceOnly("Device-local UI sound effects preference")),
    entry("handcash.labs.v1", Device, Runtime, DeviceOnly("Device-local experimental feature flags")),
    entry("handcash.update.mode", Device, Runtime, DeviceOnly("Device-local auto-update channel preference")),
    entry("handcash.network.disabled", Device, Runtime, DeviceOnly("Device-local offline / airplane mode toggle")),
    entry("handcash.solana.rpcUrl.v1", Device, Runtime, DeviceOnly("Device-local custom Solana JSON-RPC endpoint setting")),
    entry("handcash.servicesOverlayUrl.v1", Device, Health, DeviceOnly("Device-local custom services overlay endpoint URL override")),
    entry("handcash.services.messageboxUrl.v1", Device, Runtime, DeviceOnly("Device-local custom messagebox endpoint URL override")),
    entry("handcash.services.walletStorage.v1", Device, HistoryReplica, DeviceOnly("Device-local custom wallet storage endpoint URL override")),
    entry("handcash.logs.uploadUrl", Device, Health, DeviceOnly("Device-local diagnostic log upload endpoint URL override")),
    entry("handcash.cloud.migrationIntent.v1", Device, Runtime, DeviceOnly("Device-local one-time cloud-login onboarding checkpoint")),
    entry("handcash.brc100.bsvUsd", Device, BalanceView, DeviceOnly("Ephemeral BSV/USD FX rate cache")),
    entry("handcash.brc100.bsvMarket", Device, BalanceView, DeviceOnly("Ephemeral BSV market stats cache")),
    entry("handcash.brc100.arcUsdMarket", Device, BalanceView, DeviceOnly("Ephemeral Arc USDC market stats cache")),
    entry("handcash.brc100.ltcMarket", Device, BalanceView, DeviceOnly("Ephemeral LTC market stats cache")),
    entry("handcash.brc100.bchMarket", Device, BalanceView, DeviceOnly("Ephemeral BCH market stats cache")),
    entry("handcash.brc100.btcMarket", Device, BalanceView, DeviceOnly("Ephemeral BTC market stats cache")),
    entry("handcash.brc100.dogeMarket", Device, BalanceView, DeviceOnly("Ephemeral DOGE market stats cache")),
    entry("handcash.brc100.solMarket", Device, BalanceView, DeviceOnly("Ephemeral SOL market stats cache")),
    entry("handcash.messagebox.bntQuarantine.v1", Account, LocalState, DeviceOnly("Local quarantine of rejected/undigestable inbound BNT/handle-delivery messagebox messages with error metadata")),
    entry("file:brc39-archive", Device, HistoryReplica, DeviceOnly("Write-once on-device BRC-39 snapshot safety archive under userData/brc39-archive")),
    entry("file:logs", Device, Health, DeviceOnly("Device-local rotating diagnostic host logs under userData/logs")),
    entry("file:tls-cert", Device, Runtime, DeviceOnly("Device-local self-signed TLS certificate for loopback BRC-100 bridge (127.0.0.1:2121)")),
    entry("file:instance-lock", Device, Runtime, DeviceOnly("OS advisory single-instance file lock (.handcash.instance.lock)")),
    entry("file:cli-config", Device, Runtime, DeviceOnly("Device-local handcash-cli trust/endpoint configuration file")),
];

/// Match a concrete Rust durable key against `RUST_STORAGE_REGISTRY` (exact or prefix).
pub fn classify_rust_key(key: &str) -> Option<&'static RustStorageEntry> {
    if let Some(exact) = RUST_STORAGE_REGISTRY.iter().find(|e| e.key == key) {
        return Some(exact);
    }
    RUST_STORAGE_REGISTRY
        .iter()
        .filter(|e| {
            let is_prefix = e.key.ends_with(':') || e.key.ends_with('.');
            (is_prefix && key.starts_with(e.key))
                || key.starts_with(&format!("{}:", e.key))
                || key.starts_with(&format!("{}.", e.key))
        })
        .max_by_key(|e| e.key.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_metadata::{RUST_ACCOUNT_META_KEYS, RUST_VAULT_META_KEYS};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "target") {
                    continue;
                }
                collect_rs_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !name.contains("test") && name != "storage_registry.rs" {
                    out.push(path);
                }
            }
        }
    }

    fn extract_handcash_literals(src: &str) -> Vec<String> {
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let bytes = prod.as_bytes();
        let mut found = Vec::new();
        let mut i = 0usize;
        while i + 9 < bytes.len() {
            if &bytes[i..i + 9] == b"handcash." {
                let preceded_by_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                if !preceded_by_ident {
                    let mut j = i + 9;
                    while j < bytes.len() {
                        let b = bytes[j];
                        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-') {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    if let Ok(tok) = std::str::from_utf8(&bytes[i..j]) {
                        found.push(tok.to_string());
                    }
                    i = j;
                    continue;
                }
            }
            i += 1;
        }
        found
    }

    #[test]
    fn every_rust_storage_entry_has_valid_classification() {
        let mut seen = BTreeSet::new();
        for e in RUST_STORAGE_REGISTRY {
            assert!(seen.insert(e.key), "duplicate Rust storage key: {}", e.key);
            match e.replication {
                Replicated(_) => {}
                Rederivable(src) => assert!(src.trim().len() >= 10, "empty source for {}", e.key),
                DeviceOnly(reason) => assert!(reason.trim().len() >= 10, "empty reason for {}", e.key),
            }
        }
    }

    #[test]
    fn every_rust_production_handcash_key_is_classified() {
        let non_storage: BTreeSet<&str> = [
            "handcash.io",
            "handcash.dev",
            "handcash.app",
            "handcash.com",
            "handcash.css",
            "handcash.css.",
            "handcash.len",
            "handcash.desktop",
            "handcash.desktop.thin-shell",
            "handcash.mobile",
            "handcash.mobile.HandCashActivity",
            "handcash.mobile.HandCashActivity.onCreate",
            "handcash.mobile.HandCashActivity.onResume",
            "handcash.mobile.HandCashRustPlugin",
            "handcash.brc39.v2",
            "handcash.backup-log.v1",
            "handcash.brc100.",
            "handcash.brc100.vault",
            "handcash.http.brc105.v1",
            "handcash.instance.lock",
            "handcash.identityProfiles",
            "handcash.evidence.",
            "handcash.io:3340",
            "handcash.",
            "handcash.devKey.v1",
        ]
        .into_iter()
        .collect();
        let root = repo_root().join("native-desktop");
        let mut files = Vec::new();
        collect_rs_files(&root.join("src"), &mut files);
        collect_rs_files(&root.join("crates"), &mut files);
        let mut unclassified = BTreeSet::new();
        for file in files {
            let Ok(src) = std::fs::read_to_string(&file) else { continue };
            for key in extract_handcash_literals(&src) {
                if non_storage.contains(key.as_str()) || key.starts_with("handcash.io") {
                    continue;
                }
                if classify_rust_key(&key).is_none() {
                    unclassified.insert(key);
                }
            }
        }
        assert!(
            unclassified.is_empty(),
            "Unclassified Rust durable keys found (add to RUST_STORAGE_REGISTRY): {unclassified:?}"
        );
    }

    #[test]
    fn every_replicated_rust_key_is_covered_by_buckets_and_lifecycle() {
        let reg_account_meta: BTreeSet<&str> = RUST_STORAGE_REGISTRY
            .iter()
            .filter(|e| e.replication == Replicated(AccountMeta))
            .map(|e| e.key)
            .collect();
        let covered_account_meta: BTreeSet<&str> = RUST_ACCOUNT_META_KEYS.iter().copied().collect();
        assert_eq!(covered_account_meta, reg_account_meta, "RUST_ACCOUNT_META_KEYS drift");

        let reg_vault_meta: BTreeSet<&str> = RUST_STORAGE_REGISTRY
            .iter()
            .filter(|e| e.replication == Replicated(VaultMeta))
            .map(|e| e.key)
            .collect();
        let covered_vault_meta: BTreeSet<&str> = RUST_VAULT_META_KEYS.iter().copied().collect();
        assert_eq!(covered_vault_meta, reg_vault_meta, "RUST_VAULT_META_KEYS drift");

        let meta_src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/account_metadata.rs")).unwrap();
        for key in reg_account_meta.iter().chain(reg_vault_meta.iter()) {
            assert!(meta_src.contains(key), "account_metadata.rs missing replicated key {key}");
        }
        assert!(meta_src.contains("export_account_metadata"));
        assert!(meta_src.contains("import_account_metadata"));
        assert!(meta_src.contains("merge_account_metadata_documents"));
        assert!(meta_src.contains("export_vault_metadata"));
        assert!(meta_src.contains("import_vault_metadata"));
        assert!(meta_src.contains("merge_vault_metadata_documents"));
        assert!(meta_src.contains("export_handover_metadata_json"));
        assert!(meta_src.contains("merge_handover_metadata_json"));
        assert!(meta_src.contains("sync_account_metadata_with_base"));
        assert!(meta_src.contains("sync_vault_metadata_with_base"));

        let ns_src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/native_services.rs")).unwrap();
        assert!(ns_src.contains("sync_account_metadata_with_base"), "native_services.rs must wire account-meta into recompose/release/arrival");
        assert!(ns_src.contains("sync_vault_metadata_with_base"), "native_services.rs must wire vault-meta into recompose/arrival");
        assert!(ns_src.contains("export_handover_metadata_json"), "native_services.rs must export metadata parts on handover");
        assert!(ns_src.contains("merge_handover_metadata_json"), "native_services.rs must merge metadata parts on handover receive");
    }

    #[test]
    fn shared_ts_and_rust_keys_agree_on_replication_bucket() {
        let ts_path = repo_root().join("src/storage/registry.ts");
        if !ts_path.exists() {
            // Legacy TS registry was removed in the pure-Rust migration (28989276).
            return;
        }
        let ts_src = std::fs::read_to_string(&ts_path).unwrap();
        let quote = 39u8 as char;
        let mut ts_buckets: BTreeMap<String, String> = BTreeMap::new();
        for block in ts_src.split("defineStorage({").skip(1) {
            let Some(body) = block.split("})").next() else { continue };
            let marker = format!("key: {quote}");
            let Some(k_start) = body.find(&marker) else { continue };
            let rest = &body[k_start + marker.len()..];
            let Some(k_end) = rest.find(quote) else { continue };
            let key = &rest[..k_end];
            let rep_marker = format!("rep({quote}");
            if let Some(r_start) = body.find(&rep_marker) {
                let r_rest = &body[r_start + rep_marker.len()..];
                if let Some(r_end) = r_rest.find(quote) {
                    ts_buckets.insert(key.to_string(), r_rest[..r_end].to_string());
                }
            }
        }
        for e in RUST_STORAGE_REGISTRY {
            if let Some(ts_bucket) = ts_buckets.get(e.key) {
                let rust_bucket = match e.replication {
                    Replicated(Brc39History) => "brc39-history",
                    Replicated(CustodyJournal) => "custody-journal",
                    Replicated(NoticeJournal) => "notice-journal",
                    Replicated(AccountMeta) => "account-meta",
                    Replicated(VaultMeta) => "vault-meta",
                    _ => "non-replicated",
                };
                assert_eq!(
                    rust_bucket,
                    ts_bucket.as_str(),
                    "Bucket mismatch between TS and Rust for shared key {}",
                    e.key
                );
            }
        }
    }
}
